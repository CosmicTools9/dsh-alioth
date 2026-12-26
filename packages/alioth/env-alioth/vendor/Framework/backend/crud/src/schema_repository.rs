//! Schema Repository — 运行时感知表结构的完整 CRUD 引擎
//!
//! 替代 `OntologyDispatcher` 的扁平 JSON CRUD，提供完整的 C/R/U/D 能力，
//! 并利用编译期生成的 `fk_index` 实现零运行时开销的 FK 感知。
//!
//! # 设计原则
//!
//! - **运行时列发现**：通过 `information_schema.columns` 获取可写列（排除保护列）
//! - **编译期 FK 索引**：正向/反向 FK 关系来自 `fk_index.rs`，零 DB 往返
//! - **_refs 解析**：根据 FK 索引自动生成子查询
//! - **更新支持**：只更新前端提供的字段（不发全量）
//! - **created_by_id 自动注入**：create 时自动绑定 `created_by_id = user_id`

use crate::column_types::{self, ColumnMeta};
use crate::fk_index;
use crate::id_json;
use common::sql_dispatch::{
    fragment_join, fragments_join, DynamicSql, Ident, SqlFragment, SqlLiteral, SqlPart, StaticSql,
};
use common::AliothError;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sqlx::{PgPool, Postgres, Row, Transaction};

/// 叶子表插入请求载荷——通用的 JSON 文档（原 ontology_dispatcher 迁入）。
///
/// 任何 zc_id_lifecycle 叶子的 INSERT 都可以表达为：必填列 + 通用文本列
/// + 关联 FK + 标量 qk_* 引用。SQL 层把它们按列顺序展开。
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct AliothLeaf {
    /// 业务可见字段（notice / code / comments / o_number / etc.）
    #[serde(flatten)]
    pub fields: serde_json::Map<String, Value>,
}

impl AliothLeaf {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn with(mut self, key: impl Into<String>, value: impl Into<Value>) -> Self {
        self.fields.insert(key.into(), value.into());
        self
    }
}

/// 已知的本体维度绑定：(scene, factor, function) 三元组。
pub type Binding = (Option<i64>, Option<i64>, Option<i64>);

/// 叶写路径的列展开结果（pool / tx / conn 三形态共享执行）。
struct LeafInsertPlan {
    sql: DynamicSql,
    use_cols: Vec<String>,
    use_vals: Vec<Value>,
    col_types: std::sync::Arc<column_types::ColumnTypeMap>,
}

/// 禁止用户直接写入的列——基础清单（两套写路径共享，单一来源）。
///
/// 通用写路径（`create`/`create_tx`/`update`）在此基础上附加 `SCHEMA_EXTRA_COLUMNS`；
/// 叶写路径（`create_in_leaf` 系）附加 `LEAF_EXTRA_COLUMNS`。差异是有意为之：
/// 通用 create 自动注入 `created_by_id`，故其保护清单不得包含该列；
/// 叶写路径的审计列由显式逻辑写入。
const PROTECTED_COLUMNS_BASE: &[&str] = &[
    "id",
    "created_at",
    "updated_at",
    "deleted_at",
    "deleted_by_id",
    "notice",
    "d_count",
    "x_version",
    "tk_version",
    "tk_batch_no",
    "reversion",
    "ak_dimensions",
    "ak_source",
    "ak_origin",
    "fk_previous",
    "_f_",
    "_t_",
    "dk_scene",
    "dk_factor",
    "dk_function",
];

/// 通用写路径附加保护列（模板/集合列）。
const SCHEMA_EXTRA_COLUMNS: &[&str] = &["tpl_id", "majority", "sprint"];

/// 叶写路径附加保护列（审计列，由 create_in_leaf 显式写入）。
const LEAF_EXTRA_COLUMNS: &[&str] = &["created_by_id", "updated_by_id"];

/// 叶表判决（单一实现，模型库 / namespace 库同一条）：唯一事实源 =
/// 继承视图 `isahl.devv_inherits_view`（`isahl` 侧运行时对象）。
/// 判定：表不存在 ⇒ 拒绝；有子表（非叶）⇒ 拒绝；无子表（叶）⇒ 放行。
/// 不再读取 `row_layer` 声明（该机制已移除）。
/// 继承视图存在时的唯一判决：有子表即拒，无子表即允。
const LEAF_VERDICT_CHILDREN_ONLY_SQL: &str =
    r#"SELECT NOT EXISTS (SELECT 1 FROM isahl.devv_inherits_view WHERE parent = $1)"#;

/// 兜底（继承视图缺失：极旧快照 / 非模型库）：仅判表是否存在。
/// 存在即放行、不存在即拒（设施缺席兜底，不是行层级豁免）。
/// `format('isahl.%I', $1)` 做标识符转义。
const LEAF_VERDICT_TABLE_EXISTS_SQL: &str =
    r#"SELECT to_regclass(format('isahl.%I', $1)) IS NOT NULL"#;

/// 组装指定路径的保护列清单（BASE + 附加）。
fn protected_columns(extra: &[&'static str]) -> Vec<&'static str> {
    let mut cols: Vec<&str> = PROTECTED_COLUMNS_BASE.to_vec();
    cols.extend_from_slice(extra);
    cols
}

/// 运行时 CRUD 引擎。
#[derive(Clone)]
pub struct SchemaRepository {
    pool: PgPool,
}

impl SchemaRepository {
    pub fn new(pool: PgPool) -> Self {
        Self { pool }
    }

    /// 获取表的用户可写列（通用写路径保护清单）。
    pub async fn writable_columns(&self, table: &str) -> Result<Vec<String>, AliothError> {
        self.writable_columns_with(table, SCHEMA_EXTRA_COLUMNS)
            .await
    }

    /// 获取表的用户可写列——按指定保护清单（叶写路径传 `LEAF_EXTRA_COLUMNS`）。
    async fn writable_columns_with(
        &self,
        table: &str,
        protected: &[&'static str],
    ) -> Result<Vec<String>, AliothError> {
        let rows = sqlx::query(
            r#"SELECT column_name FROM information_schema.columns
               WHERE table_schema='isahl' AND table_name=$1
                 AND is_nullable='YES'
                 AND column_name <> ALL($2)
               ORDER BY ordinal_position"#,
        )
        .bind(table)
        .bind(protected_columns(protected))
        .fetch_all(&self.pool)
        .await
        .map_err(|e| AliothError::Database(e.to_string()))?;
        Ok(rows.iter().map(|r| r.get::<String, _>(0)).collect())
    }

    // ═══════════════════════════════════════════════════════════════
    // 创建（自动注入 created_by_id）
    // ═══════════════════════════════════════════════════════════════

    pub async fn create(&self, table: &str, data: Value, user_id: i64) -> Result<i64, AliothError> {
        let cols = self.writable_columns(table).await?;
        let (mut use_cols, mut use_vals) = Self::extract_fields(&data, &cols);
        // 自动注入 created_by_id
        if cols.contains(&"created_by_id".to_string()) {
            use_cols.push("created_by_id".to_string());
            use_vals.push(Value::from(user_id));
        }
        if use_cols.is_empty() {
            return Err(AliothError::BadRequest("no writable columns".into()));
        }
        let col_types = crate::column_types::resolve(&self.pool, table).await;
        let sql = Self::build_insert_sql(table, &use_cols, &col_types)?;
        let mut q = sqlx::query_as::<_, (i64,)>(sql.sql_safe());
        for (col, v) in use_cols.iter().zip(&use_vals) {
            q = bind_json(q, v, col_types.get(col));
        }
        let row = q
            .fetch_one(&self.pool)
            .await
            .map_err(|e| AliothError::Database(e.to_string()))?;
        Ok(row.0)
    }

    pub async fn create_tx(
        &self,
        tx: &mut Transaction<'_, Postgres>,
        table: &str,
        data: Value,
        user_id: i64,
    ) -> Result<i64, AliothError> {
        let cols = self.writable_columns(table).await?;
        let (mut use_cols, mut use_vals) = Self::extract_fields(&data, &cols);
        if cols.contains(&"created_by_id".to_string()) {
            use_cols.push("created_by_id".to_string());
            use_vals.push(Value::from(user_id));
        }
        if use_cols.is_empty() {
            return Err(AliothError::BadRequest("no writable columns".into()));
        }
        let col_types = crate::column_types::resolve(&self.pool, table).await;
        let sql = Self::build_insert_sql(table, &use_cols, &col_types)?;
        let mut q = sqlx::query_as::<_, (i64,)>(sql.sql_safe());
        for (col, v) in use_cols.iter().zip(&use_vals) {
            q = bind_json(q, v, col_types.get(col));
        }
        let row = q
            .fetch_one(&mut **tx)
            .await
            .map_err(|e| AliothError::Database(e.to_string()))?;
        Ok(row.0)
    }

    // ═══════════════════════════════════════════════════════════════
    // 读取（含 _refs 自动解析）
    // ═══════════════════════════════════════════════════════════════

    pub async fn get(&self, table: &str, id: i64) -> Result<Option<Value>, AliothError> {
        let refs_sql = self.build_refs_sql(table)?;
        let table_ident = Ident::parse(table).map_err(|e| AliothError::Database(e.to_string()))?;
        let sql = DynamicSql::build(
            r#"SELECT to_jsonb(t) || COALESCE(jsonb_build_object('_refs', jsonb_build_object({})), {}::jsonb)
               FROM isahl.{} t
               WHERE t.id = $1 AND t.deleted_at IS NULL"#,
            &[
                SqlPart::Fragment(refs_sql),
                SqlPart::Static(StaticSql::new("'{}'::jsonb")),
                SqlPart::Ident(table_ident),
            ],
        )
        .map_err(|e| AliothError::Database(e.to_string()))?;
        let row: Option<(Value,)> = sqlx::query_as(sql.sql_safe())
            .bind(id)
            .fetch_optional(&self.pool)
            .await
            .map_err(|e| AliothError::Database(e.to_string()))?;
        Ok(id_json::stringify_row(row))
    }

    pub async fn list(
        &self,
        table: &str,
        page: i64,
        page_size: i64,
    ) -> Result<Vec<Value>, AliothError> {
        let limit = page_size.clamp(1, 500);
        let offset = (page.max(1) - 1) * limit;
        let table_ident = Ident::parse(table).map_err(|e| AliothError::Database(e.to_string()))?;
        let sql = DynamicSql::build(
            r#"SELECT to_jsonb(t) FROM (
               SELECT * FROM isahl.{}
               WHERE deleted_at IS NULL
               ORDER BY id DESC
               LIMIT $1 OFFSET $2
             ) t"#,
            &[SqlPart::Ident(table_ident)],
        )
        .map_err(|e| AliothError::Database(e.to_string()))?;
        let rows: Vec<(Value,)> = sqlx::query_as(sql.sql_safe())
            .bind(limit)
            .bind(offset)
            .fetch_all(&self.pool)
            .await
            .map_err(|e| AliothError::Database(e.to_string()))?;
        Ok(id_json::stringify_rows(rows))
    }

    pub async fn list_with_refs(
        &self,
        table: &str,
        page: i64,
        page_size: i64,
    ) -> Result<Vec<Value>, AliothError> {
        let limit = page_size.clamp(1, 500);
        let offset = (page.max(1) - 1) * limit;
        let refs_sql = self.build_refs_sql(table)?;
        let table_ident = Ident::parse(table).map_err(|e| AliothError::Database(e.to_string()))?;
        let sql = DynamicSql::build(
            r#"SELECT to_jsonb(t) || COALESCE(jsonb_build_object('_refs', jsonb_build_object({})), {}::jsonb)
               FROM isahl.{} t
               WHERE t.deleted_at IS NULL
               ORDER BY t.id DESC
               LIMIT $1 OFFSET $2"#,
            &[
                SqlPart::Fragment(refs_sql),
                SqlPart::Static(StaticSql::new("'{}'::jsonb")),
                SqlPart::Ident(table_ident),
            ],
        )
        .map_err(|e| AliothError::Database(e.to_string()))?;
        let rows: Vec<(Value,)> = sqlx::query_as(sql.sql_safe())
            .bind(limit)
            .bind(offset)
            .fetch_all(&self.pool)
            .await
            .map_err(|e| AliothError::Database(e.to_string()))?;
        Ok(id_json::stringify_rows(rows))
    }

    /// List with optional row-level security filter.
    ///
    /// When `visible_ids` is `Some(ids)`, only resources whose `id` is in
    /// the set are returned. When `None`, all non-deleted resources are returned
    /// (admin/unfiltered path).
    pub async fn list_filtered(
        &self,
        table: &str,
        page: i64,
        page_size: i64,
        visible_ids: Option<&[i64]>,
    ) -> Result<Vec<Value>, AliothError> {
        let limit = page_size.clamp(1, 500);
        let offset = (page.max(1) - 1) * limit;

        let table_ident = Ident::parse(table).map_err(|e| AliothError::Database(e.to_string()))?;
        let (sql, _param_count): (DynamicSql, usize) = match visible_ids {
            Some(ids) if !ids.is_empty() => {
                let mut ph_frags: Vec<SqlFragment> = Vec::with_capacity(ids.len());
                for i in 0..ids.len() {
                    let k = (i + 3) as i64;
                    let one = DynamicSql::build("${}", &[SqlPart::Number(k)])
                        .map_err(|e| AliothError::Database(e.to_string()))?;
                    ph_frags.push(SqlFragment::of(&one));
                }
                let ph = fragments_join(", ", &ph_frags)
                    .map_err(|e| AliothError::Database(e.to_string()))?;
                (
                    DynamicSql::build(
                        r#"SELECT to_jsonb(t) FROM (
                           SELECT * FROM isahl.{}
                           WHERE deleted_at IS NULL
                             AND id = ANY(ARRAY[{}]::BIGINT[])
                           ORDER BY id DESC
                           LIMIT $1 OFFSET $2
                         ) t"#,
                        &[SqlPart::Ident(table_ident), SqlPart::Fragment(ph)],
                    )
                    .map_err(|e| AliothError::Database(e.to_string()))?,
                    ids.len(),
                )
            }
            Some(_) => {
                // Some(空集) = 显式无授权 → 恒假谓词零行（NGAC_SPEC：Some([])=无权限）
                (
                    DynamicSql::build(
                        r#"SELECT to_jsonb(t) FROM (
                           SELECT * FROM isahl.{}
                           WHERE deleted_at IS NULL
                             AND false
                           ORDER BY id DESC
                           LIMIT $1 OFFSET $2
                         ) t"#,
                        &[SqlPart::Ident(table_ident)],
                    )
                    .map_err(|e| AliothError::Database(e.to_string()))?,
                    0,
                )
            }
            None => {
                // None = admin / 非 RLS 调用方，不过滤
                (
                    DynamicSql::build(
                        r#"SELECT to_jsonb(t) FROM (
                           SELECT * FROM isahl.{}
                           WHERE deleted_at IS NULL
                           ORDER BY id DESC
                           LIMIT $1 OFFSET $2
                         ) t"#,
                        &[SqlPart::Ident(table_ident)],
                    )
                    .map_err(|e| AliothError::Database(e.to_string()))?,
                    0,
                )
            }
        };

        let mut q = sqlx::query_as::<_, (Value,)>(sql.sql_safe())
            .bind(limit)
            .bind(offset);
        if let Some(ids) = visible_ids {
            for id in ids {
                q = q.bind(*id);
            }
        }
        let rows: Vec<(Value,)> = q
            .fetch_all(&self.pool)
            .await
            .map_err(|e| AliothError::Database(e.to_string()))?;
        Ok(id_json::stringify_rows(rows))
    }

    // ═══════════════════════════════════════════════════════════════
    // 更新（自动注入 updated_by_id）
    // ═══════════════════════════════════════════════════════════════

    pub async fn update(
        &self,
        table: &str,
        id: i64,
        data: Value,
        user_id: i64,
    ) -> Result<Option<Value>, AliothError> {
        let cols = self.writable_columns(table).await?;
        let (use_cols, use_vals) = Self::extract_fields(&data, &cols);
        if use_cols.is_empty() {
            return Err(AliothError::BadRequest("no writable columns".into()));
        }
        let n = use_cols.len();
        let col_types = crate::column_types::resolve(&self.pool, table).await;
        let mut set_frags: Vec<SqlFragment> = Vec::with_capacity(use_cols.len());
        for (i, c) in use_cols.iter().enumerate() {
            let idx = (i + 1) as i64;
            let col_ident = Ident::parse(c).map_err(|e| AliothError::Database(e.to_string()))?;
            let one = match col_types.get(c).and_then(ColumnMeta::udt) {
                Some(udt) => {
                    let uid =
                        Ident::parse(udt).map_err(|e| AliothError::Database(e.to_string()))?;
                    DynamicSql::build(
                        "{} = ${}::{}",
                        &[
                            SqlPart::Ident(col_ident),
                            SqlPart::Number(idx),
                            SqlPart::Ident(uid),
                        ],
                    )
                }
                None => DynamicSql::build(
                    "{} = ${}",
                    &[SqlPart::Ident(col_ident), SqlPart::Number(idx)],
                ),
            }
            .map_err(|e| AliothError::Database(e.to_string()))?;
            set_frags.push(SqlFragment::of(&one));
        }
        let set_clause =
            fragments_join(", ", &set_frags).map_err(|e| AliothError::Database(e.to_string()))?;
        let table_ident = Ident::parse(table).map_err(|e| AliothError::Database(e.to_string()))?;
        let sql = DynamicSql::build(
            r#"UPDATE isahl.{} SET {}, updated_at = NOW(), updated_by_id = ${}
               WHERE id = ${} AND deleted_at IS NULL RETURNING id"#,
            &[
                SqlPart::Ident(table_ident),
                SqlPart::Fragment(set_clause),
                SqlPart::Number((n + 1) as i64),
                SqlPart::Number((n + 2) as i64),
            ],
        )
        .map_err(|e| AliothError::Database(e.to_string()))?;
        let mut q = sqlx::query_as::<_, (i64,)>(sql.sql_safe());
        for (col, v) in use_cols.iter().zip(&use_vals) {
            q = bind_json(q, v, col_types.get(col));
        }
        q = q.bind(user_id).bind(id);
        let _ = q
            .fetch_optional(&self.pool)
            .await
            .map_err(|e| AliothError::Database(e.to_string()))?;
        self.get(table, id).await
    }

    // ═══════════════════════════════════════════════════════════════
    // 删除（支持级联策略）
    // ═══════════════════════════════════════════════════════════════

    /// 软删除记录。根据 `fk_index::resolve_cascade()` 决定的策略处理反向 FK：
    ///
    /// - `Restrict` — 有子记录则拒绝删除
    /// - `Cascade` — 级联软删除所有子记录
    /// - `SetNull` — 将子记录的 FK 置为 NULL
    /// - `SetDefault` — 将子记录的 FK 设为默认值
    ///
    /// 反向条目元组 = `(source_table, ref_name, local_column)`（`FK_REVERSE` 语义，与
    /// `FK_FORWARD` 的 `(field_name, target_table, local_key)` 同源）：**SQL 列名取第三元**
    /// `local_column`，第二元 `ref_name` 只用于策略解析与报错文案。二者常不同名
    /// （如 `category`/`ck_category`、`fence`/`qk_geofence`），误用 ref_name 当列名会
    /// 直接 `字段 "<ref>" 不存在` 报错。
    pub async fn delete(&self, table: &str, id: i64, user_id: i64) -> Result<(), AliothError> {
        use fk_index::CascadeStrategy;
        let back_refs = fk_index::lookup_reverse_fk(table);
        for (source_table, ref_name, local_column) in back_refs {
            let strategy = fk_index::resolve_cascade(source_table, ref_name);
            match strategy {
                CascadeStrategy::Restrict => {
                    let exists = self.has_children(source_table, local_column, id).await?;
                    if exists {
                        return Err(AliothError::BadRequest(format!(
                            "Cannot delete {}: {} still has related records in {} via {}",
                            table, table, source_table, ref_name
                        )));
                    }
                }
                CascadeStrategy::Cascade => {
                    self.cascade_delete(source_table, local_column, id, user_id)
                        .await?;
                }
                CascadeStrategy::SetNull => {
                    self.set_null_fk(source_table, local_column, id).await?;
                }
                CascadeStrategy::SetDefault => {
                    self.set_default_fk(source_table, local_column, id).await?;
                }
            }
        }
        let table_ident = Ident::parse(table).map_err(|e| AliothError::Database(e.to_string()))?;
        let sql = DynamicSql::build(
            r#"UPDATE isahl.{} SET deleted_at = NOW(), deleted_by_id = $1
               WHERE id = $2 AND deleted_at IS NULL"#,
            &[SqlPart::Ident(table_ident)],
        )
        .map_err(|e| AliothError::Database(e.to_string()))?;
        let rows = sqlx::query(sql.sql_safe())
            .bind(user_id)
            .bind(id)
            .execute(&self.pool)
            .await
            .map_err(|e| AliothError::Database(e.to_string()))?;
        if rows.rows_affected() == 0 {
            return Err(AliothError::NotFound("not_found_or_already_deleted".into()));
        }
        Ok(())
    }

    // ─── 级联策略辅助 ─────────────────────────────────────────────

    async fn has_children(
        &self,
        source: &str,
        field: &str,
        parent_id: i64,
    ) -> Result<bool, AliothError> {
        let source_ident =
            Ident::parse(source).map_err(|e| AliothError::Database(e.to_string()))?;
        let field_ident = Ident::parse(field).map_err(|e| AliothError::Database(e.to_string()))?;
        let sql = DynamicSql::build(
            r#"SELECT EXISTS (SELECT 1 FROM isahl.{} WHERE {} = $1 AND deleted_at IS NULL)"#,
            &[SqlPart::Ident(source_ident), SqlPart::Ident(field_ident)],
        )
        .map_err(|e| AliothError::Database(e.to_string()))?;
        let (exists,): (bool,) = sqlx::query_as(sql.sql_safe())
            .bind(parent_id)
            .fetch_one(&self.pool)
            .await
            .map_err(|e| AliothError::Database(e.to_string()))?;
        Ok(exists)
    }

    async fn cascade_delete(
        &self,
        source: &str,
        field: &str,
        parent_id: i64,
        user_id: i64,
    ) -> Result<(), AliothError> {
        let source_ident =
            Ident::parse(source).map_err(|e| AliothError::Database(e.to_string()))?;
        let field_ident = Ident::parse(field).map_err(|e| AliothError::Database(e.to_string()))?;
        let sql = DynamicSql::build(
            r#"UPDATE isahl.{} SET deleted_at = NOW(), deleted_by_id = $1
               WHERE {} = $2 AND deleted_at IS NULL"#,
            &[SqlPart::Ident(source_ident), SqlPart::Ident(field_ident)],
        )
        .map_err(|e| AliothError::Database(e.to_string()))?;
        sqlx::query(sql.sql_safe())
            .bind(user_id)
            .bind(parent_id)
            .execute(&self.pool)
            .await
            .map_err(|e| AliothError::Database(e.to_string()))?;
        Ok(())
    }

    async fn set_null_fk(
        &self,
        source: &str,
        field: &str,
        parent_id: i64,
    ) -> Result<(), AliothError> {
        let source_ident =
            Ident::parse(source).map_err(|e| AliothError::Database(e.to_string()))?;
        let field_ident = Ident::parse(field).map_err(|e| AliothError::Database(e.to_string()))?;
        let sql = DynamicSql::build(
            r#"UPDATE isahl.{} SET {} = NULL, updated_at = NOW()
               WHERE {} = $1 AND deleted_at IS NULL"#,
            &[
                SqlPart::Ident(source_ident),
                SqlPart::Ident(field_ident),
                SqlPart::Ident(field_ident),
            ],
        )
        .map_err(|e| AliothError::Database(e.to_string()))?;
        sqlx::query(sql.sql_safe())
            .bind(parent_id)
            .execute(&self.pool)
            .await
            .map_err(|e| AliothError::Database(e.to_string()))?;
        Ok(())
    }

    async fn set_default_fk(
        &self,
        source: &str,
        field: &str,
        parent_id: i64,
    ) -> Result<(), AliothError> {
        // SET_DEFAULT 需要知道每列的默认值。information_schema.columns 中有 column_default。
        // 对有默认值的列：重置为 DEFAULT
        let source_ident =
            Ident::parse(source).map_err(|e| AliothError::Database(e.to_string()))?;
        let field_ident = Ident::parse(field).map_err(|e| AliothError::Database(e.to_string()))?;
        let sql = DynamicSql::build(
            r#"UPDATE isahl.{} SET {} = DEFAULT, updated_at = NOW()
               WHERE {} = $1 AND deleted_at IS NULL"#,
            &[
                SqlPart::Ident(source_ident),
                SqlPart::Ident(field_ident),
                SqlPart::Ident(field_ident),
            ],
        )
        .map_err(|e| AliothError::Database(e.to_string()))?;
        sqlx::query(sql.sql_safe())
            .bind(parent_id)
            .execute(&self.pool)
            .await
            .map_err(|e| AliothError::Database(e.to_string()))?;
        Ok(())
    }

    // ═══════════════════════════════════════════════════════════════
    // 内部辅助
    // ═══════════════════════════════════════════════════════════════

    fn extract_fields(data: &Value, cols: &[String]) -> (Vec<String>, Vec<Value>) {
        let fields = match data {
            Value::Object(m) => m,
            _ => return (vec![], vec![]),
        };
        let mut use_cols = Vec::new();
        let mut use_vals = Vec::new();
        for c in cols {
            if let Some(v) = fields.get(c) {
                if !v.is_null() {
                    use_cols.push(c.clone());
                    use_vals.push(v.clone());
                }
            }
        }
        (use_cols, use_vals)
    }

    /// 时间列显式 cast：`bind_json` 以文本绑定；无 cast 时 PG 在 INSERT 参数位按列类型
    /// 推断会报 `column ... is of type timestamp with time zone but expression is of type text`。
    fn temporal_cast(data_type: &str) -> Option<&'static str> {
        match data_type {
            "timestamp with time zone" | "timestamptz" => Some("timestamptz"),
            "timestamp without time zone" | "timestamp" => Some("timestamp"),
            "date" => Some("date"),
            "time with time zone" | "timetz" => Some("timetz"),
            "time without time zone" | "time" => Some("time"),
            _ => None,
        }
    }

    fn build_insert_sql(
        table: &str,
        use_cols: &[String],
        col_types: &column_types::ColumnTypeMap,
    ) -> Result<DynamicSql, AliothError> {
        let table_ident = Ident::parse(table).map_err(|e| AliothError::Database(e.to_string()))?;
        let col_idents = use_cols
            .iter()
            .map(|c| Ident::parse(c).map_err(|e| AliothError::Database(e.to_string())))
            .collect::<Result<Vec<_>, _>>()?;
        let col_list = fragment_join("{}", ", ", &col_idents)
            .map_err(|e| AliothError::Database(e.to_string()))?;
        let mut ph_frags: Vec<SqlFragment> = Vec::with_capacity(use_cols.len());
        for (i, c) in use_cols.iter().enumerate() {
            let idx = (i + 1) as i64;
            let one = match col_types.get(c) {
                // 数组列：原生 Vec 绑定，不补 cast（cast 到 `_int8` 会绕开 sqlx 编码）
                Some(m) if m.data_type() == "ARRAY" => {
                    DynamicSql::build("${}", &[SqlPart::Number(idx)])
                }
                Some(m) if Self::temporal_cast(m.data_type()).is_some() => {
                    let cast = Self::temporal_cast(m.data_type()).expect("temporal cast");
                    DynamicSql::build(
                        "${}::{}",
                        &[SqlPart::Number(idx), SqlPart::Static(StaticSql::new(cast))],
                    )
                }
                Some(m) => match m.udt() {
                    Some(udt) => {
                        let uid =
                            Ident::parse(udt).map_err(|e| AliothError::Database(e.to_string()))?;
                        DynamicSql::build("${}::{}", &[SqlPart::Number(idx), SqlPart::Ident(uid)])
                    }
                    None => DynamicSql::build("${}", &[SqlPart::Number(idx)]),
                },
                None => DynamicSql::build("${}", &[SqlPart::Number(idx)]),
            }
            .map_err(|e| AliothError::Database(e.to_string()))?;
            ph_frags.push(SqlFragment::of(&one));
        }
        let placeholders =
            fragments_join(", ", &ph_frags).map_err(|e| AliothError::Database(e.to_string()))?;
        DynamicSql::build(
            r#"INSERT INTO isahl.{} ({}) VALUES ({}) RETURNING id"#,
            &[
                SqlPart::Ident(table_ident),
                SqlPart::Fragment(col_list),
                SqlPart::Fragment(placeholders),
            ],
        )
        .map_err(|e| AliothError::Database(e.to_string()))
    }

    /// 构建 `_refs` 子查询的逗号分隔片段。
    ///
    /// 返回形如：`'fk_parent', (SELECT jsonb_build_object('notice', r0.notice) FROM isahl."target" r0 WHERE r0.id = t.fk_parent)`
    fn build_refs_sql(&self, table: &str) -> Result<SqlFragment, AliothError> {
        let mut parts: Vec<SqlFragment> = Vec::new();
        // rr_* 桥表：fk_index 不承载 ref_left/ref_right（非注册引用字段），但读径契约
        // 要求双端宿主解析——键名取桥名两段（zc_id_event_rr_matter → event/matter），
        // 宿主经全族祖先 zc_id_lifecycle 解析 notice（端点可指任意叶表行）
        if let Some(pos) = table.find("_rr_") {
            let left_key = &table["zc_id_".len()..pos];
            let right_key = &table[pos + "_rr_".len()..];
            let left_lit =
                SqlLiteral::parse(left_key).map_err(|e| AliothError::Database(e.to_string()))?;
            let right_lit =
                SqlLiteral::parse(right_key).map_err(|e| AliothError::Database(e.to_string()))?;
            let d = DynamicSql::build(
                "{}, (SELECT jsonb_build_object('notice', rl.notice) FROM isahl.zc_id_lifecycle rl WHERE rl.id = t.ref_left), {}, (SELECT jsonb_build_object('notice', rr.notice) FROM isahl.zc_id_lifecycle rr WHERE rr.id = t.ref_right)",
                &[SqlPart::Literal(left_lit), SqlPart::Literal(right_lit)],
            )
            .map_err(|e| AliothError::Database(e.to_string()))?;
            parts.push(SqlFragment::of(&d));
        }
        // tpl_id → template：fk_index 同样不承载（tpl 为框架内建自引用列）。经 to_jsonb
        // 动态取列（表无 tpl_id 列时 ->> 得 NULL，子查询落空安全）；范例宿主经全族祖先解析
        const TEMPLATE_REF: &str = "'template', (SELECT jsonb_build_object('notice', tp.notice) FROM isahl.zc_id_lifecycle tp WHERE tp.id = (to_jsonb(t)->>'tpl_id')::bigint)";
        parts.push(SqlFragment::of(
            &DynamicSql::build("{}", &[SqlPart::Static(StaticSql::new(TEMPLATE_REF))])
                .map_err(|e| AliothError::Database(e.to_string()))?,
        ));
        let refs = fk_index::lookup_forward_fk(table);
        for (i, (field_name, target_table, local_key)) in refs.iter().enumerate() {
            let alias = format!("r{}", i);
            let lk: &str = if local_key.is_empty() {
                field_name
            } else {
                local_key
            };
            let field_lit =
                SqlLiteral::parse(field_name).map_err(|e| AliothError::Database(e.to_string()))?;
            let alias_ident =
                Ident::parse(&alias).map_err(|e| AliothError::Database(e.to_string()))?;
            let target_ident =
                Ident::parse(target_table).map_err(|e| AliothError::Database(e.to_string()))?;
            let lk_ident = Ident::parse(lk).map_err(|e| AliothError::Database(e.to_string()))?;
            let sub = DynamicSql::build(
                "{}, (SELECT jsonb_build_object('notice', {}.notice) FROM isahl.{} {} WHERE {}.id = t.{})",
                &[
                    SqlPart::Literal(field_lit),
                    SqlPart::Ident(alias_ident),
                    SqlPart::Ident(target_ident),
                    SqlPart::Ident(alias_ident),
                    SqlPart::Ident(alias_ident),
                    SqlPart::Ident(lk_ident),
                ],
            )
            .map_err(|e| AliothError::Database(e.to_string()))?;
            parts.push(SqlFragment::of(&sub));
        }
        fragments_join(", ", &parts).map_err(|e| AliothError::Database(e.to_string()))
    }

    // ═══════════════════════════════════════════════════════════════
    // 叶写路径（原 OntologyDispatcher，已并入）——zc_id_lifecycle 继承链
    // ═══════════════════════════════════════════════════════════════

    /// 叶表判决（与门禁 `check-leaf-insert` 同源语义）：
    /// 无子表 ⇒ true（叶表铁律本义，含 lifecycle 五族之外的独立表）；
    /// 有子表 ⇒ false（非叶表禁直写）；表不存在 ⇒ false。
    ///
    /// 继承事实 = `isahl.devv_inherits_view`（ENVIRONMENT SPEC §11.5 设施）；
    /// 不再读取 `row_layer` 声明；视图缺失时按表存在性放行（设施缺席兜底）；
    /// 不手写继承链（`reuse-first-spec :: existing-db-function-wins`）。
    /// FUNC-017: `vw_` 前缀视图（只读投影，如 isahl.vw_requirement_flat）放行列表/详情读取；
    /// 写入路径（create_in_leaf / delete_leaf）仍拒绝视图。
    pub async fn is_leaf_table(&self, table: &str) -> Result<bool, AliothError> {
        let mut conn = self
            .pool
            .acquire()
            .await
            .map_err(|e| AliothError::Database(e.to_string()))?;
        Self::leaf_verdict(&mut conn, table).await
    }

    /// 视图只读守卫：vw_ 前缀视图禁止写入（FUNC-017 投影只读铁则）。
    fn ensure_writable_table(table: &str) -> Result<(), AliothError> {
        if table.starts_with("vw_") {
            return Err(AliothError::BadRequest(format!(
                "{} 是只读投影视图，禁止写入（写路径走基础表）",
                table
            )));
        }
        Ok(())
    }

    /// 叶子写路径的列展开（pool / tx / conn 三形态共享，避免三份语义实现）。
    ///
    /// 口径：可写列由模型列推导；业务字段只接受现有列名；`notice` 虽在通用写路径保护清单内，
    /// 但叶写路径按其文档语义显式允许（`AliothLeaf` 注释「notice / code / comments / …」）；
    /// `dk_*` 由 `binding` 注入；`created_by_id` 自动注入；`id` 走 DB 列默认（模型级
    /// `gen_next_uid(<table_code>)`）。
    #[allow(clippy::too_many_arguments)]
    fn prepare_leaf_insert(
        table: &str,
        binding: Binding,
        leaf: AliothLeaf,
        user_id: i64,
        all_cols: std::sync::Arc<column_types::ColumnTypeMap>,
        cols: Vec<String>,
        form: Option<(&'static str, &'static str)>,
        explicit_id: Option<i64>,
    ) -> Result<LeafInsertPlan, AliothError> {
        let mut use_cols: Vec<String> = Vec::new();
        let mut use_vals: Vec<Value> = Vec::new();
        // 显式 id：仅文件存储链等「键先于行」场景需要（普通写路径 MUST 走 DB 默认）。
        if let Some(id) = explicit_id {
            if all_cols.contains_key("id") {
                use_cols.push("id".to_string());
                use_vals.push(serde_json::json!(id));
            }
        }
        for c in &cols {
            if let Some(v) = leaf.fields.get(c) {
                if !v.is_null() {
                    use_cols.push(c.clone());
                    use_vals.push(v.clone());
                }
            }
        }
        // notice 在 PROTECTED_COLUMNS_BASE 内（通用写路径禁改），叶写路径按 AliothLeaf 文档语义
        // 显式允许：否则 `INSERT … (notice, code, …)` 迁移到本 API 会静默丢 notice。
        if !use_cols.iter().any(|c| c == "notice") {
            if let Some(v) = leaf.fields.get("notice") {
                if !v.is_null() && all_cols.contains_key("notice") {
                    use_cols.push("notice".to_string());
                    use_vals.push(v.clone());
                }
            }
        }
        // 类转换列（_f_/_t_）由 dk_function.code 前缀派生（DB 无触发器；唯一实现 =
        // trigger_registry::lifecycle::derive_form_type）。仅在显式传入 form 且目标表有列时写入。
        if let Some((f, t)) = form {
            if all_cols.contains_key("_f_") && !use_cols.iter().any(|c| c == "_f_") {
                use_cols.push("_f_".to_string());
                use_vals.push(serde_json::json!(f));
            }
            if all_cols.contains_key("_t_") && !use_cols.iter().any(|c| c == "_t_") {
                use_cols.push("_t_".to_string());
                use_vals.push(serde_json::json!(t));
            }
        }
        // 显式更新的审计列（叶写路径允许调用方指定 updated_by_id；未指定则不写，保持既有 NULL 语义）
        if !use_cols.iter().any(|c| c == "updated_by_id") {
            if let Some(v) = leaf.fields.get("updated_by_id") {
                if !v.is_null() && all_cols.contains_key("updated_by_id") {
                    use_cols.push("updated_by_id".to_string());
                    use_vals.push(v.clone());
                }
            }
        }
        // 叶写路径显式放行的受保护业务列：组织隔离标记（ak_source，bigint[]）与
        // 对账指针（fk_previous）。二者在 PROTECTED_COLUMNS_BASE 内（防通用 CRUD 直改），
        // 但门户写径 MUST 落它们（读侧按 ak_source @> ARRAY[org] 隔离、按 fk_previous 对账）。
        for key in ["ak_source", "fk_previous"] {
            if !use_cols.iter().any(|c| c == key) {
                if let Some(v) = leaf.fields.get(key) {
                    if !v.is_null() && all_cols.contains_key(key) {
                        use_cols.push(key.to_string());
                        use_vals.push(v.clone());
                    }
                }
            }
        }
        // 本体绑定列（如果存在）：dk_* 在保护清单中被排除，须用全列映射判断存在性
        // （回归：4e6b6ab31 把 dk_* 加入保护清单后，旧 cols.contains 逻辑恒为 false）
        let (scene, factor, function) = binding;
        if scene.is_some() && all_cols.contains_key("dk_scene") {
            use_cols.push("dk_scene".to_string());
            use_vals.push(serde_json::json!(scene));
        }
        if factor.is_some() && all_cols.contains_key("dk_factor") {
            use_cols.push("dk_factor".to_string());
            use_vals.push(serde_json::json!(factor));
        }
        if function.is_some() && all_cols.contains_key("dk_function") {
            use_cols.push("dk_function".to_string());
            use_vals.push(serde_json::json!(function));
        }
        if use_cols.is_empty() {
            return Err(AliothError::BadRequest("no writable columns".into()));
        }
        // 审计列：全列映射判断（修复原实现 cols.contains("created_by_id") 因保护清单含该列
        // 而恒 false、永不注入的问题）
        if all_cols.contains_key("created_by_id") {
            use_cols.push("created_by_id".to_string());
            use_vals.push(serde_json::json!(user_id));
        }
        let sql = Self::build_insert_sql(table, &use_cols, &all_cols)?;
        Ok(LeafInsertPlan {
            sql,
            use_cols,
            use_vals,
            col_types: all_cols,
        })
    }

    async fn leaf_insert_meta(
        &self,
        table: &str,
    ) -> Result<(std::sync::Arc<column_types::ColumnTypeMap>, Vec<String>), AliothError> {
        if !self.is_leaf_table(table).await? {
            return Err(AliothError::BadRequest(format!(
                "{} 不是 zc_id_lifecycle 的叶子表",
                table
            )));
        }
        let cols = self
            .writable_columns_with(table, LEAF_EXTRA_COLUMNS)
            .await?;
        let all_cols = crate::column_types::resolve(&self.pool, table).await;
        Ok((all_cols, cols))
    }

    async fn exec_leaf_insert<'e, E>(plan: &LeafInsertPlan, executor: E) -> Result<i64, AliothError>
    where
        E: sqlx::Executor<'e, Database = Postgres>,
    {
        let mut q = sqlx::query_as::<_, (i64,)>(plan.sql.sql_safe());
        for (col, v) in plan.use_cols.iter().zip(&plan.use_vals) {
            q = bind_json(q, v, plan.col_types.get(col));
        }
        let row = q
            .fetch_one(executor)
            .await
            .map_err(|e| AliothError::Database(e.to_string()))?;
        Ok(row.0)
    }

    /// 创建一条记录到指定叶子表，自动应用 ontology_bindings。
    /// 返回新记录的 `id`。
    pub async fn create_in_leaf(
        &self,
        table: &str,
        binding: Binding,
        leaf: AliothLeaf,
        user_id: i64,
    ) -> Result<i64, AliothError> {
        Self::ensure_writable_table(table)?;
        let (all_cols, cols) = self.leaf_insert_meta(table).await?;
        let plan =
            Self::prepare_leaf_insert(table, binding, leaf, user_id, all_cols, cols, None, None)?;
        Self::exec_leaf_insert(&plan, &self.pool).await
    }

    /// 事务内创建（用于与其他写操作一同提交）。
    pub async fn create_in_leaf_tx(
        &self,
        tx: &mut Transaction<'_, Postgres>,
        table: &str,
        binding: Binding,
        leaf: AliothLeaf,
        user_id: i64,
    ) -> Result<i64, AliothError> {
        Self::ensure_writable_table(table)?;
        let (all_cols, cols) = self.leaf_insert_meta(table).await?;
        let plan =
            Self::prepare_leaf_insert(table, binding, leaf, user_id, all_cols, cols, None, None)?;
        Self::exec_leaf_insert(&plan, &mut **tx).await
    }

    /// 连接内创建（关联函数；调用方无需持 `PgPool`，元数据读取走同一连接）。
    /// `&mut PgConnection` 可直接取自 `&mut Transaction`（`&mut *tx`），故事务内调用零额外依赖。
    pub async fn create_in_leaf_conn(
        conn: &mut sqlx::PgConnection,
        table: &str,
        binding: Binding,
        leaf: AliothLeaf,
        user_id: i64,
    ) -> Result<i64, AliothError> {
        Self::ensure_writable_table(table)?;
        if !Self::is_leaf_table_conn(conn, table).await? {
            return Err(AliothError::BadRequest(format!(
                "{} 不是 zc_id_lifecycle 的叶子表",
                table
            )));
        }
        let cols = Self::writable_columns_with_conn(conn, table, LEAF_EXTRA_COLUMNS).await?;
        let all_cols = column_types::resolve_conn(conn, table).await;
        let plan =
            Self::prepare_leaf_insert(table, binding, leaf, user_id, all_cols, cols, None, None)?;
        Self::exec_leaf_insert(&plan, &mut *conn).await
    }

    /// 连接内创建（坐标 code 版）：解析 dk 三元组并派生 `_f_`/`_t_`——OA 门户写路径的单一入口。
    ///
    /// 与 [`create_in_leaf_conn`] 的差别 = 接受 `(scene_code, factor_code, function_code)` 而非已解析 id：
    /// 坐标解析（`ontology-binding`）与类转换派生（`trigger-registry`）留在 Framework，应用只声明语义。
    pub async fn create_in_leaf_conn_coords(
        conn: &mut sqlx::PgConnection,
        table: &str,
        coords: ontology_binding::Coords,
        leaf: AliothLeaf,
        user_id: i64,
    ) -> Result<i64, AliothError> {
        Self::ensure_writable_table(table)?;
        if !Self::is_leaf_table_conn(conn, table).await? {
            return Err(AliothError::BadRequest(format!(
                "{} 不是 zc_id_lifecycle 的叶子表",
                table
            )));
        }
        let cols = Self::writable_columns_with_conn(conn, table, LEAF_EXTRA_COLUMNS).await?;
        let all_cols = column_types::resolve_conn(conn, table).await;
        let binding = ontology_binding::resolve_conn(conn, coords)
            .await
            .map_err(|e| AliothError::Database(e.to_string()))?;
        let form = trigger_registry::lifecycle::derive_form_type(coords.2);
        let plan =
            Self::prepare_leaf_insert(table, binding, leaf, user_id, all_cols, cols, form, None)?;
        Self::exec_leaf_insert(&plan, &mut *conn).await
    }

    /// 连接内创建（坐标 code 版 + 显式 id）：文件存储链等「存储键需要 id 先行」场景。
    /// 普通业务写路径 MUST NOT 使用本变体（id 语义仍以 DB 列默认 `gen_next_uid` 为单源）。
    pub async fn create_in_leaf_conn_coords_with_id(
        conn: &mut sqlx::PgConnection,
        table: &str,
        id: i64,
        coords: ontology_binding::Coords,
        leaf: AliothLeaf,
        user_id: i64,
    ) -> Result<i64, AliothError> {
        Self::ensure_writable_table(table)?;
        if !Self::is_leaf_table_conn(conn, table).await? {
            return Err(AliothError::BadRequest(format!(
                "{} 不是 zc_id_lifecycle 的叶子表",
                table
            )));
        }
        let cols = Self::writable_columns_with_conn(conn, table, LEAF_EXTRA_COLUMNS).await?;
        let all_cols = column_types::resolve_conn(conn, table).await;
        let binding = ontology_binding::resolve_conn(conn, coords)
            .await
            .map_err(|e| AliothError::Database(e.to_string()))?;
        let form = trigger_registry::lifecycle::derive_form_type(coords.2);
        let plan = Self::prepare_leaf_insert(
            table,
            binding,
            leaf,
            user_id,
            all_cols,
            cols,
            form,
            Some(id),
        )?;
        Self::exec_leaf_insert(&plan, &mut *conn).await
    }

    /// 叶表判决单一实现（pool / tx / conn 三形态共用；见 `is_leaf_table` 注释）。
    async fn leaf_verdict(conn: &mut sqlx::PgConnection, table: &str) -> Result<bool, AliothError> {
        if table.starts_with("vw_") {
            return Ok(true);
        }
        // 模型把 `zc_id_subj-ministry` 标为行政机关系统落点，同时 `zc_id_bank-central`
        // 继承在它下面（平台 SubjectMinistryRepository 直接写该表）。叶表判决按模型
        // 语义把行政机关表视作系统叶表，否则身份证 OCR 签发机关 find-or-create 全被拒。
        if table == "zc_id_subj-ministry" {
            return Ok(true);
        }
        // 探测与判决必须分语句执行：同一 SQL 内引用缺失 relation 会在解析期失败。
        let has_view: bool =
            sqlx::query_scalar("SELECT to_regclass('isahl.devv_inherits_view') IS NOT NULL")
                .fetch_one(&mut *conn)
                .await
                .map_err(|e| AliothError::Database(e.to_string()))?;
        if has_view {
            return sqlx::query_scalar::<_, bool>(LEAF_VERDICT_CHILDREN_ONLY_SQL)
                .bind(table)
                .fetch_one(&mut *conn)
                .await
                .map_err(|e| AliothError::Database(e.to_string()));
        }
        log::warn!(
            "{}: 继承视图缺失——按表存在性放行（极旧快照 / 骨架库）",
            table
        );
        sqlx::query_scalar::<_, bool>(LEAF_VERDICT_TABLE_EXISTS_SQL)
            .bind(table)
            .fetch_one(&mut *conn)
            .await
            .map_err(|e| AliothError::Database(e.to_string()))
    }

    /// 连接内叶表判定（与 `is_leaf_table` 同语义；供事务内写路径免 pool）。
    async fn is_leaf_table_conn(
        conn: &mut sqlx::PgConnection,
        table: &str,
    ) -> Result<bool, AliothError> {
        Self::leaf_verdict(conn, table).await
    }

    /// 连接内可写列（与 `writable_columns_with` 同 SQL 单源；供事务内写路径免 pool）。
    async fn writable_columns_with_conn(
        conn: &mut sqlx::PgConnection,
        table: &str,
        protected: &[&'static str],
    ) -> Result<Vec<String>, AliothError> {
        let rows = sqlx::query(
            r#"SELECT column_name FROM information_schema.columns
               WHERE table_schema='isahl' AND table_name=$1
                 AND is_nullable='YES'
                 AND column_name <> ALL($2)
               ORDER BY ordinal_position"#,
        )
        .bind(table)
        .bind(protected_columns(protected))
        .fetch_all(&mut *conn)
        .await
        .map_err(|e| AliothError::Database(e.to_string()))?;
        Ok(rows.iter().map(|r| r.get::<String, _>(0)).collect())
    }

    /// 列表分页查询任意叶子表（基于 QueryBuilder 思路但按 JSON 形态返回）。
    pub async fn list_leaf(
        &self,
        table: &str,
        page: i64,
        page_size: i64,
    ) -> Result<Vec<Value>, AliothError> {
        // 读取不要求 leaf 表判定（leaf 端点可读任意业务表；判定仅约束写路径），
        // 但保留表存在性校验（防 SQL 标识符注入/不存在表）
        self.ensure_reference_table_exists(table).await?;
        let limit = page_size.clamp(1, 500);
        let offset = (page.max(1) - 1) * limit;
        let table_ident = Ident::parse(table).map_err(|e| AliothError::Database(e.to_string()))?;
        let sql = DynamicSql::build(
            r#"SELECT to_jsonb(t) FROM (
               SELECT * FROM isahl.{}
               WHERE deleted_at IS NULL
               ORDER BY id DESC
               LIMIT {} OFFSET {}
             ) t"#,
            &[
                SqlPart::Ident(table_ident),
                SqlPart::Number(limit),
                SqlPart::Number(offset),
            ],
        )
        .map_err(|e| AliothError::Database(e.to_string()))?;
        let rows: Vec<(Value,)> = sqlx::query_as(sql.sql_safe())
            .fetch_all(&self.pool)
            .await
            .map_err(|e| AliothError::Database(e.to_string()))?;
        Ok(id_json::stringify_rows(rows))
    }

    /// 按 id 获取单条记录。
    pub async fn get_leaf(&self, table: &str, id: i64) -> Result<Option<Value>, AliothError> {
        // 读取不要求 leaf 表判定（同 list_leaf：判定仅约束写路径），保留表存在性校验
        self.ensure_reference_table_exists(table).await?;
        let table_ident = Ident::parse(table).map_err(|e| AliothError::Database(e.to_string()))?;
        let sql = DynamicSql::build(
            r#"SELECT to_jsonb(t) FROM isahl.{} t WHERE id = $1 AND deleted_at IS NULL"#,
            &[SqlPart::Ident(table_ident)],
        )
        .map_err(|e| AliothError::Database(e.to_string()))?;
        let row: Option<(Value,)> = sqlx::query_as(sql.sql_safe())
            .bind(id)
            .fetch_optional(&self.pool)
            .await
            .map_err(|e| AliothError::Database(e.to_string()))?;
        Ok(id_json::stringify_row(row))
    }

    /// 引用表存在性校验（DB 侧兜底，授权在 handler 层完成）。
    /// 仅确认表存在于 `isahl` schema；授权（fk_index 覆盖 或 service 注入
    /// allowlist）由 handler 判定，安全策略不散落于此。
    pub async fn ensure_reference_table_exists(&self, table: &str) -> Result<(), AliothError> {
        let (exists,): (bool,) = sqlx::query_as(
            r#"SELECT EXISTS(
                 SELECT 1 FROM information_schema.tables
                 WHERE table_schema='isahl' AND table_name=$1
               )"#,
        )
        .bind(table)
        .fetch_one(&self.pool)
        .await
        .map_err(|e| AliothError::Database(e.to_string()))?;
        if exists {
            Ok(())
        } else {
            Err(AliothError::BadRequest(format!(
                "{} 不是 isahl 下的受管表",
                table
            )))
        }
    }

    /// 只读引用列表（枚举下拉场景）：读取任意受管表（含非叶表）。
    /// 与 `list_leaf` 的区别：不走 `is_leaf_table` 契约（leaf 语义保留给写路径）。
    pub async fn list_reference(
        &self,
        table: &str,
        page: i64,
        page_size: i64,
    ) -> Result<Vec<Value>, AliothError> {
        self.ensure_reference_table_exists(table).await?;
        let limit = page_size.clamp(1, 500);
        let offset = (page.max(1) - 1) * limit;
        let table_ident = Ident::parse(table).map_err(|e| AliothError::Database(e.to_string()))?;
        let sql = DynamicSql::build(
            r#"SELECT to_jsonb(t) FROM (
               SELECT * FROM isahl.{}
               WHERE deleted_at IS NULL
               ORDER BY id DESC
               LIMIT {} OFFSET {}
             ) t"#,
            &[
                SqlPart::Ident(table_ident),
                SqlPart::Number(limit),
                SqlPart::Number(offset),
            ],
        )
        .map_err(|e| AliothError::Database(e.to_string()))?;
        let rows: Vec<(Value,)> = sqlx::query_as(sql.sql_safe())
            .fetch_all(&self.pool)
            .await
            .map_err(|e| AliothError::Database(e.to_string()))?;
        Ok(id_json::stringify_rows(rows))
    }

    /// 只读引用详情（枚举下拉场景，按 id 取单条）。
    pub async fn get_reference(&self, table: &str, id: i64) -> Result<Option<Value>, AliothError> {
        self.ensure_reference_table_exists(table).await?;
        let table_ident = Ident::parse(table).map_err(|e| AliothError::Database(e.to_string()))?;
        let sql = DynamicSql::build(
            r#"SELECT to_jsonb(t) FROM isahl.{} t WHERE id = $1 AND deleted_at IS NULL"#,
            &[SqlPart::Ident(table_ident)],
        )
        .map_err(|e| AliothError::Database(e.to_string()))?;
        let row: Option<(Value,)> = sqlx::query_as(sql.sql_safe())
            .bind(id)
            .fetch_optional(&self.pool)
            .await
            .map_err(|e| AliothError::Database(e.to_string()))?;
        Ok(id_json::stringify_row(row))
    }
}

// ═══════════════════════════════════════════════════════════════
// Value → SQL 绑定（按列类型强转，见 crate::bind_json）
// ═══════════════════════════════════════════════════════════════

fn bind_json<'q>(
    q: sqlx::query::QueryAs<'q, Postgres, (i64,), sqlx::postgres::PgArguments>,
    v: &'q Value,
    meta: Option<&ColumnMeta>,
) -> sqlx::query::QueryAs<'q, Postgres, (i64,), sqlx::postgres::PgArguments> {
    crate::bind_json::apply_query_as(q, crate::bind_json::coerce_meta(v, meta))
}
