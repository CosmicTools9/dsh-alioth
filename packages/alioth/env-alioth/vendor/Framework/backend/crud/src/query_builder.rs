//! QueryBuilder — 深度 SQL 组合模块
//!
//! 从 AliothDbEntity 元数据生成标准 CRUD SQL，处理：
//! - 显式字段列表
//! - 软删除过滤
//! - 审计列注入
//! - 参数索引管理
//! - 分页 + 计数
//! - 引用解析（当 E: HasReferenceJoins 时可用 `fetch_refs` / `get_refs`）

use std::marker::PhantomData;

use common::sql_dispatch::{
    fragments_join, placeholders, DynamicSql, SqlFragment, SqlPart, StaticSql,
};
use common::AliothError;
use sqlx::{PgPool, Postgres, Row};

/// 编译期常量 SQL → 受控片段（`SqlFragment` 无直接常量构造口，经单槽 `StaticSql` 包裹）。
fn static_fragment(text: &'static str) -> SqlFragment {
    SqlFragment::of(
        &DynamicSql::build("{}", &[SqlPart::Static(StaticSql::new(text))])
            .expect("单槽静态片段构造恒不失败"),
    )
}

use crate::cascade::CascadeConfig;
use crate::column_types::{self, ColumnMeta};
use crate::entity::AliothDbEntity;
use crate::filter::Filter;
use crate::pagination::{ListQuery, ListQueryExt, PaginatedResponse};
use crate::reference::{build_refs_select_suffix, build_sensitive_suffix, HasReferenceJoins};
use crate::sort::Sort;

/// 列表字段不在实体声明面的 400（`VALIDATION_ERROR`）：点名 wire 键与请求字段；不罗列可用字段
/// （避免泄露表结构、消息过长）。
fn invalid_list_field<E: AliothDbEntity>(wire_key: &str, field: &str) -> AliothError {
    AliothError::Validation {
        field: wire_key.to_string(),
        message: format!(
            "`{field}` 不是实体 {} 的可过滤 / 可排序字段（须为表的物理列名，或实体声明的读面字段名）",
            E::ENTITY_NAME
        ),
    }
}

/// 查询构建器
///
/// 泛型参数 `E` 为实体类型，必须实现 `AliothDbEntity`。
pub struct QueryBuilder<'a, E: AliothDbEntity> {
    pool: &'a PgPool,
    filters: Vec<Filter>,
    raw_filters: Vec<String>,
    sorts: Vec<Sort>,
    /// RLS visible_ids — 列表查询仅返回 id 在此数组内的行
    visible_ids: Option<Vec<i64>>,
    /// 列级授权（NGAC X-Authorized-Columns）——敏感列投影裁剪；None=未启用列控
    authorized_columns: Option<Vec<String>>,
    /// COORDINATE_FILTER code 子查询预解析的 dk 三元组 id（参数化，避免每查询子查询开销）
    dk_binds: Vec<i64>,
    /// COORDINATE_FILTER 三码 → dk 三元组 id 的解析结果（每实例一次；items 与 count
    /// 复用同一解析，消除同请求内的重复往返）。`None` = 尚未解析；`Some(None)` = 解析
    /// 失败（维度缺失，走原样子查询 fallback）。
    dk_resolved: Option<Option<(i64, i64, i64)>>,
    /// 条件来自 `ListQuery`（查询方输入）⇒ 列表执行前校验过滤 / 排序字段属于实体声明面；
    /// 代码内经 `new().filter()/.sort()` 自建的条件不受校验（字段错误属代码缺陷）。
    user_query: bool,
    _phantom: PhantomData<E>,
}

/// 预解析 COORDINATE_FILTER 的三元组 code → 维度表 id（scene/factor/function）。
///
/// 形态不符（任意自定义 SQL）或维度缺失（任一 id 为空）→ `None`，调用方回退原样子查询。
async fn resolve_dk_ids(pool: &PgPool, coordinate_filter: &str) -> Option<(i64, i64, i64)> {
    let (s, f, fn_) = extract_dk_codes(coordinate_filter)?;
    // code → id 内联解析（Coords 为 &'static str，不适用运行时 String——直接查维度表）
    let row = sqlx::query(
        r#"SELECT
            (SELECT id FROM "isahl"."zc_id_scene" WHERE code = $1 AND deleted_at IS NULL LIMIT 1),
            (SELECT id FROM "isahl"."zc_id_factor" WHERE code = $2 AND deleted_at IS NULL LIMIT 1),
            (SELECT id FROM "isahl"."zc_id_function" WHERE code = $3 AND deleted_at IS NULL LIMIT 1)"#,
    )
    .bind(&s)
    .bind(&f)
    .bind(&fn_)
    .fetch_one(pool)
    .await
    .ok()?;
    let si: Option<i64> = row.try_get(0).ok().flatten();
    let fi: Option<i64> = row.try_get(1).ok().flatten();
    let ki: Option<i64> = row.try_get(2).ok().flatten();
    match (si, fi, ki) {
        (Some(si), Some(fi), Some(ki)) => Some((si, fi, ki)),
        _ => None,
    }
}

/// 从 COORDINATE_FILTER 提取 code 子查询形态的三元组 code（scene/factor/function）。
/// 形态：`dk_scene = (SELECT id FROM isahl."zc_id_scene" WHERE code = 'JE' ...) AND dk_factor = ... AND dk_function = ...`
/// 非此形态（任意自定义 SQL）→ None（fallback 原样）。
fn extract_dk_codes(filter: &str) -> Option<(String, String, String)> {
    if !(filter.contains("zc_id_scene")
        && filter.contains("zc_id_factor")
        && filter.contains("zc_id_function"))
    {
        return None;
    }
    let marker = "WHERE code = '";
    let mut codes: Vec<String> = Vec::new();
    let mut rest = filter;
    for _ in 0..3 {
        let idx = rest.find(marker)?;
        let start = idx + marker.len();
        let end_rel = rest[start..].find('\'')?;
        codes.push(rest[start..start + end_rel].to_string());
        rest = &rest[start + end_rel..];
    }
    Some((codes[0].clone(), codes[1].clone(), codes[2].clone()))
}

impl<'a, E: AliothDbEntity> QueryBuilder<'a, E> {
    /// 构建 WHERE 子句（SOFT_DELETE + COORDINATE_FILTER + filters + raw_filters + visible_ids）。
    /// 递增 `param_idx`；返回以 " WHERE " 开头的 SQL 片段。
    async fn build_where_sql(&mut self, param_idx: &mut usize) -> Result<SqlFragment, AliothError> {
        let mut parts: Vec<SqlFragment> = Vec::new();
        parts.push(static_fragment(if E::SOFT_DELETE {
            " WHERE deleted_at IS NULL"
        } else {
            " WHERE 1 = 1"
        }));

        // Append coordinate discriminator filter for shared-table entities
        // COORDINATE_FILTER code 子查询形态（BACKEND_FRAMEWORK §7.3.3 生成的
        // `dk_scene = (SELECT id FROM isahl."zc_id_scene" WHERE code = 'X' ...)`）：
        // 预解析 code → 参数化 bind（避免每查询 3 次子查询的 NFR 退化，NFR-001 实测
        // 983ms vs 阈值 500ms）；解析失败（维度缺失）→ fallback 原样子查询（行为一致）。
        // 解析结果在本实例内缓存——items/count 两次构建同源复用，不再重复查维度表。
        if !E::COORDINATE_FILTER.is_empty() {
            let resolved = match self.dk_resolved {
                Some(resolved) => resolved,
                None => {
                    let resolved = resolve_dk_ids(self.pool, E::COORDINATE_FILTER).await;
                    self.dk_resolved = Some(resolved);
                    resolved
                }
            };
            match resolved {
                Some((si, fi, ki)) => {
                    let d = DynamicSql::build(
                        " AND dk_scene = ${} AND dk_factor = ${} AND dk_function = ${}",
                        &[
                            SqlPart::Number(*param_idx as i64),
                            SqlPart::Number((*param_idx + 1) as i64),
                            SqlPart::Number((*param_idx + 2) as i64),
                        ],
                    )
                    .map_err(|e| AliothError::Internal(e.to_string()))?;
                    parts.push(SqlFragment::of(&d));
                    self.dk_binds.extend([si, fi, ki]);
                    *param_idx += 3;
                }
                None => {
                    parts.push(static_fragment(" AND "));
                    parts.push(static_fragment(E::COORDINATE_FILTER));
                }
            }
        }

        // 实体行作用域谓词（ROW_FILTER）：坐标之外的判别（系统事实行排除等），恒原文拼接。
        // 无占位符 → 不影响 param_idx 与 visible_ids 绑定顺序（NGAC_SPEC 行级过滤条款）。
        if !E::ROW_FILTER.is_empty() {
            parts.push(static_fragment(" AND "));
            parts.push(static_fragment(E::ROW_FILTER));
        }

        // 列类型映射仅在存在过滤条件时参与 SQL 生成（无过滤时跳过进程级缓存锁）
        let col_types = if self.filters.is_empty() {
            None
        } else {
            Some(self.column_types().await)
        };
        for filter in &self.filters {
            if let Ok(()) = filter.validate() {
                if let Some(condition) = filter.to_sql_with_type(
                    *param_idx,
                    col_types
                        .as_ref()
                        .and_then(|m| m.get(&filter.field))
                        .map(ColumnMeta::data_type),
                ) {
                    parts.push(static_fragment(" AND "));
                    parts.push(SqlFragment::runtime(condition));
                    *param_idx += 1;
                }
            }
        }

        for raw in &self.raw_filters {
            parts.push(static_fragment(" AND "));
            parts.push(SqlFragment::runtime(raw.as_str()));
        }

        // RLS: visible_ids 行级安全过滤
        // Some(空集) = 显式无授权（`none` header）→ 恒假谓词（fail-closed 零行）；
        // Some(非空) = 仅返回授权 id 行；None = 无 RLS 约束（兼容非 RLS 调用方）。
        if let Some(ids) = &self.visible_ids {
            if ids.is_empty() {
                parts.push(static_fragment(" AND false"));
            } else {
                let d =
                    DynamicSql::build(" AND id = ANY(${})", &[SqlPart::Number(*param_idx as i64)])
                        .map_err(|e| AliothError::Internal(e.to_string()))?;
                parts.push(SqlFragment::of(&d));
                *param_idx += 1;
            }
        }

        fragments_join("", &parts).map_err(|e| AliothError::Internal(e.to_string()))
    }

    /// 构建 ORDER BY 子句（无排序时按 id DESC）。
    fn build_order_sql(&self) -> Result<SqlFragment, AliothError> {
        if !self.sorts.is_empty() {
            let sort_clauses: Vec<String> = self
                .sorts
                .iter()
                .filter_map(|s| {
                    if s.validate().is_ok() {
                        Some(s.to_sql())
                    } else {
                        None
                    }
                })
                .collect();
            if sort_clauses.is_empty() {
                Ok(static_fragment(" ORDER BY id DESC"))
            } else {
                // 运行期来源：sort 子句（列名经 Sort::validate 白名单校验，非用户原始输入）
                Ok(SqlFragment::runtime(format!(
                    " ORDER BY {}",
                    sort_clauses.join(", ")
                )))
            }
        } else {
            Ok(static_fragment(" ORDER BY id DESC"))
        }
    }

    /// 解析实体表列 → data_type 映射（共享 column_types 模块的进程级缓存）。
    ///
    /// 失败时返回空表，过滤逻辑退化为列 `::text`（历史行为，不报错）。
    async fn column_types(&self) -> std::sync::Arc<column_types::ColumnTypeMap> {
        column_types::resolve(self.pool, E::table_name()).await
    }

    /// 列表字段校验（change `fix-crud-list-field-validation`）：查询方提供的过滤 / 排序字段 MUST
    /// 属于实体声明面，否则在构造任何 SQL 之前以 400 拒绝——不把客户端参数错误下推成 PG
    /// 「列不存在」⇒ 500 + `[crud] list 失败` 错误日志。
    ///
    /// 合法集合 = 物理列（`information_schema`，进程级缓存）∪ `SELECT_FIELDS` 投影名 ∪
    /// `SEARCH_COLUMNS` 列；`column_renames()` 键已由 [`Self::from_list_query`] 映射为物理列。
    /// 保形口径：
    /// · 仅 `user_query`（`ListQuery` 来源）生效；
    /// · 只校验「将进入 SQL」的字段——格式非法者维持既有静默忽略语义；
    /// · 列类型表为空（`information_schema` 不可达 / 表不存在）⇒ 放行：此时严格校验会把合法请求
    ///   误判为 400，后续 SQL 自会暴露真实故障（与列类型分派退化为 `::text` 同一降级面）。
    async fn validate_query_fields(&self) -> Result<(), AliothError> {
        if !self.user_query {
            return Ok(());
        }
        let has_filter = self.filters.iter().any(|f| f.validate().is_ok());
        let has_sort = self.sorts.iter().any(|s| s.validate().is_ok());
        if !has_filter && !has_sort {
            return Ok(());
        }
        let col_types = self.column_types().await;
        if col_types.is_empty() {
            return Ok(());
        }
        let mut declared = crate::select_fields::projections(E::SELECT_FIELDS);
        for col in E::SEARCH_COLUMNS {
            // 声明可带表别名前缀（如 `s.code`）⇒ 取列名
            declared.push(col.rsplit_once('.').map_or(*col, |(_, c)| c).to_string());
        }
        let allowed =
            |field: &str| col_types.contains_key(field) || declared.iter().any(|d| d == field);
        for filter in &self.filters {
            if filter.validate().is_ok() && !allowed(&filter.field) {
                return Err(invalid_list_field::<E>("filter_field", &filter.field));
            }
        }
        for sort in &self.sorts {
            if sort.validate().is_ok() && !allowed(&sort.field) {
                return Err(invalid_list_field::<E>("sort_field", &sort.field));
            }
        }
        Ok(())
    }

    pub fn new(pool: &'a PgPool) -> Self {
        Self {
            pool,
            filters: Vec::new(),
            raw_filters: Vec::new(),
            sorts: Vec::new(),
            visible_ids: None,
            authorized_columns: None,
            dk_binds: Vec::new(),
            dk_resolved: None,
            user_query: false,
            _phantom: PhantomData,
        }
    }

    /// 从 ListQuery 初始化（便捷构造）
    pub fn from_list_query(pool: &'a PgPool, query: &ListQuery) -> Self {
        let mut builder = Self::new(pool);
        builder.user_query = true;
        if let Some(mut f) = query.to_filter() {
            for (from, to) in E::column_renames() {
                if f.field == from {
                    f.field = to.to_string();
                    break;
                }
            }
            builder.filters.push(f);
        }
        if let Some(s) = query.to_sort() {
            builder.sorts.push(s);
        }
        // 关键词检索：实体声明 SEARCH_COLUMNS 后自动施加（未声明 ⇒ 无操作，零回归）。
        // 全读径（list/list_with_rls/list_refs/list_refs_with_rls）都经本构造器，
        // 故这是检索接缝的唯一施加点。
        if let Some(q) = query.search_trimmed() {
            if let Some(predicate) = crate::search::entity_search_predicate::<E>(q) {
                builder.raw_filters.push(predicate);
            }
        }
        builder
    }

    pub fn filter(mut self, filter: Filter) -> Self {
        self.filters.push(filter);
        self
    }

    /// 设置 RLS 可见 ID 列表（行级安全过滤）
    pub fn with_visible_ids(mut self, ids: Vec<i64>) -> Self {
        self.visible_ids = Some(ids);
        self
    }

    /// 设置列级授权（NGAC X-Authorized-Columns）——敏感列投影裁剪
    pub fn with_authorized_columns(mut self, cols: Vec<String>) -> Self {
        self.authorized_columns = Some(cols);
        self
    }

    /// 添加原始 SQL WHERE 条件（不经过 Filter 验证，由调用方确保安全）
    pub fn raw_filter(mut self, condition: String) -> Self {
        self.raw_filters.push(condition);
        self
    }

    pub fn sort(mut self, sort: Sort) -> Self {
        self.sorts.push(sort);
        self
    }

    // ===================================================================
    // 列表查询（不含引用解析）
    // ===================================================================

    /// 执行分页列表查询（不含引用解析）
    pub async fn fetch(
        mut self,
        page: i64,
        page_size: i64,
    ) -> Result<PaginatedResponse<E>, AliothError> {
        // 字段校验先于一切 SQL，且在下方失败留痕之外：400 是客户端参数错误，不进 error 通道。
        self.validate_query_fields().await?;
        // 列表/计数失败 MUST 留痕（此前静默映射 500 ⇒ 页面只显示「加载失败」，服务端零线索；
        // 实例：WZ「中转运营」多实体列表 500，`isahl_meta` 无痕、网关日志只有 access 行）。
        // 收口即全实体共用，故此处一处 INFO/ERROR 即可定位到表与底层原因。
        let table = E::table_name();
        let items = match self.fetch_items(page, page_size).await {
            Ok(v) => v,
            Err(e) => {
                common::telemetry::error!("[crud] list 失败 table={table} page={page}: {e}");
                return Err(e);
            }
        };
        let total = match self.fetch_count().await {
            Ok(v) => v,
            Err(e) => {
                common::telemetry::error!("[crud] count 失败 table={table}: {e}");
                return Err(e);
            }
        };
        Ok(PaginatedResponse::new(items, total, page, page_size))
    }

    async fn fetch_items(&mut self, page: i64, page_size: i64) -> Result<Vec<E>, AliothError> {
        let mut fields = E::SELECT_FIELDS.to_string();
        fields.push_str(&build_sensitive_suffix::<E>(
            self.authorized_columns.as_deref(),
            "e.",
        ));
        let mut param_idx = 1usize;
        let where_sql = self.build_where_sql(&mut param_idx).await?;
        let order_sql = self.build_order_sql()?;
        let limit_sql = DynamicSql::build(
            " LIMIT ${} OFFSET ${}",
            &[
                SqlPart::Number(param_idx as i64),
                SqlPart::Number((param_idx + 1) as i64),
            ],
        )
        .map_err(|e| AliothError::Internal(e.to_string()))?;
        let sql = DynamicSql::build(
            "SELECT {} FROM {} AS e{}{}{}",
            &[
                SqlPart::Fragment(SqlFragment::runtime(fields)),
                SqlPart::Static(StaticSql::new(E::table_name())),
                SqlPart::Fragment(where_sql),
                SqlPart::Fragment(order_sql),
                SqlPart::Fragment(SqlFragment::of(&limit_sql)),
            ],
        )
        .map_err(|e| AliothError::Internal(e.to_string()))?;

        let mut q = sqlx::query_as::<Postgres, E>(sql.sql_safe());
        for dk in &self.dk_binds {
            q = q.bind(*dk);
        }
        for filter in &self.filters {
            if filter.validate().is_ok() {
                q = q.bind(&filter.value);
            }
        }
        if let Some(ref ids) = self.visible_ids {
            if !ids.is_empty() {
                q = q.bind(ids.as_slice());
            }
        }
        q = q.bind(page_size).bind((page - 1) * page_size);

        Ok(q.fetch_all(self.pool).await?)
    }

    async fn fetch_count(&mut self) -> Result<i64, AliothError> {
        // items 查询已填充 dk_binds——count 复用同一实例需重置（参数序从 $1 重新分配）
        self.dk_binds.clear();
        let mut param_idx = 1usize;
        let where_sql = self.build_where_sql(&mut param_idx).await?;
        let sql = DynamicSql::build(
            "SELECT COUNT(*) FROM {}{}",
            &[
                SqlPart::Static(StaticSql::new(E::table_name())),
                SqlPart::Fragment(where_sql),
            ],
        )
        .map_err(|e| AliothError::Internal(e.to_string()))?;

        let mut q = sqlx::query_as::<_, (i64,)>(sql.sql_safe());
        for dk in &self.dk_binds {
            q = q.bind(*dk);
        }
        for filter in &self.filters {
            if filter.validate().is_ok() {
                q = q.bind(&filter.value);
            }
        }
        if let Some(ref ids) = self.visible_ids {
            if !ids.is_empty() {
                q = q.bind(ids.as_slice());
            }
        }
        let (count,) = q.fetch_one(self.pool).await?;
        Ok(count)
    }

    // ===================================================================
    // 单条查询（不含引用解析）
    // ===================================================================

    /// 根据 ID 查询单条记录（不含引用解析）
    pub async fn get(
        pool: &PgPool,
        id: i64,
        visible_ids: Option<&[i64]>,
        authorized_columns: Option<&[String]>,
    ) -> Result<Option<E>, AliothError> {
        let deleted_cond = if E::SOFT_DELETE {
            " AND deleted_at IS NULL"
        } else {
            ""
        };
        let mut tail_parts: Vec<SqlFragment> = vec![static_fragment(deleted_cond)];
        if !E::COORDINATE_FILTER.is_empty() {
            tail_parts.push(static_fragment(" AND "));
            tail_parts.push(static_fragment(E::COORDINATE_FILTER));
        }
        if !E::ROW_FILTER.is_empty() {
            tail_parts.push(static_fragment(" AND "));
            tail_parts.push(static_fragment(E::ROW_FILTER));
        }
        let rls_clause: &str = if let Some(ids) = visible_ids {
            if !ids.is_empty() {
                " AND e.id = ANY($2::bigint[])"
            } else {
                // Some(空集) = 显式无授权 → 恒假谓词（fail-closed，与列表路径一致）
                " AND false"
            }
        } else {
            ""
        };
        tail_parts.push(static_fragment(rls_clause));
        let mut fields = E::SELECT_FIELDS.to_string();
        fields.push_str(&build_sensitive_suffix::<E>(authorized_columns, "e."));
        let tail =
            fragments_join("", &tail_parts).map_err(|e| AliothError::Internal(e.to_string()))?;
        let sql = DynamicSql::build(
            "SELECT {} FROM {} AS e WHERE e.id = $1{}",
            &[
                SqlPart::Fragment(SqlFragment::runtime(fields)),
                SqlPart::Static(StaticSql::new(E::table_name())),
                SqlPart::Fragment(tail),
            ],
        )
        .map_err(|e| AliothError::Internal(e.to_string()))?;
        let mut q = sqlx::query_as::<Postgres, E>(sql.sql_safe()).bind(id);
        if let Some(ids) = visible_ids {
            if !ids.is_empty() {
                q = q.bind(ids);
            }
        }
        Ok(q.fetch_optional(pool).await?)
    }

    // ===================================================================
    // 删除
    // ===================================================================

    /// 软删除单条记录（默认级联配置：关系表 + 子实体级联，业务引用不级联）。
    ///
    /// 主实体与全部级联目标在同一数据库事务内完成；任一 UPDATE 失败整体回滚。
    /// 当 `E::HAS_AUDIT` 为 `true` 时，自动注入 `updated_by_id`。
    pub async fn soft_delete(pool: &PgPool, id: i64, user_id: i64) -> Result<u64, AliothError> {
        Self::soft_delete_with_cascade(pool, id, user_id, CascadeConfig::default()).await
    }

    /// 软删除单条记录（显式级联配置，见 [`crate::cascade::CascadeConfig`]）。
    ///
    /// 级联目标按 fk_index 注册拓扑推导（`lookup_reverse_fk`），同一事务多表
    /// UPDATE `deleted_at`；任一目标失败整体回滚（REQ-NFR-005 级联原子性）。
    pub async fn soft_delete_with_cascade(
        pool: &PgPool,
        id: i64,
        user_id: i64,
        cascade: CascadeConfig,
    ) -> Result<u64, AliothError> {
        let table = E::table_name();
        let bare_table = crate::cascade::bare_table_name(table);

        let mut tx = pool.begin().await.map_err(AliothError::from)?;
        let outcome = async {
            let deleted_cond = if E::SOFT_DELETE {
                " AND deleted_at IS NULL"
            } else {
                ""
            };

            let sql = if E::HAS_AUDIT {
                DynamicSql::build(
                    "UPDATE {} SET deleted_at = NOW(), updated_at = NOW(), updated_by_id = $2 WHERE id = $1{}",
                    &[
                        SqlPart::Static(StaticSql::new(table)),
                        SqlPart::Static(StaticSql::new(deleted_cond)),
                    ],
                )
            } else {
                DynamicSql::build(
                    "UPDATE {} SET deleted_at = NOW(), updated_at = NOW() WHERE id = $1{}",
                    &[
                        SqlPart::Static(StaticSql::new(table)),
                        SqlPart::Static(StaticSql::new(deleted_cond)),
                    ],
                )
            }
            .map_err(|e| sqlx::Error::Protocol(e.to_string()))?;

            let mut q = sqlx::query(sql.sql_safe()).bind(id);
            if E::HAS_AUDIT {
                q = q.bind(user_id);
            }

            let result = q.execute(&mut *tx).await?;
            let rows = result.rows_affected();
            if rows > 0 {
                crate::cascade::cascade_soft_delete(&mut tx, bare_table, &[id], &cascade).await?;
            }
            Ok::<u64, sqlx::Error>(rows)
        }
        .await;

        match outcome {
            Ok(rows) => {
                tx.commit().await.map_err(AliothError::from)?;
                Ok(rows)
            }
            Err(e) => {
                tx.rollback().await.map_err(AliothError::from)?;
                Err(e.into())
            }
        }
    }

    /// 批量软删除（默认级联配置：关系表 + 子实体级联，业务引用不级联）。
    ///
    /// 主实体与全部级联目标在同一数据库事务内完成；任一 UPDATE 失败整体回滚。
    pub async fn batch_soft_delete(
        pool: &PgPool,
        ids: &[i64],
        user_id: i64,
    ) -> Result<u64, AliothError> {
        Self::batch_soft_delete_with_cascade(pool, ids, user_id, CascadeConfig::default()).await
    }

    /// 批量软删除（显式级联配置，见 [`crate::cascade::CascadeConfig`]）。
    ///
    /// 级联目标按 fk_index 注册拓扑推导（`lookup_reverse_fk`），同一事务多表
    /// UPDATE `deleted_at`；任一目标失败整体回滚（REQ-NFR-005 级联原子性）。
    pub async fn batch_soft_delete_with_cascade(
        pool: &PgPool,
        ids: &[i64],
        user_id: i64,
        cascade: CascadeConfig,
    ) -> Result<u64, AliothError> {
        if ids.is_empty() {
            return Ok(0);
        }

        let table = E::table_name();
        let bare_table = crate::cascade::bare_table_name(table);
        let ids_owned = ids.to_vec();

        let mut tx = pool.begin().await.map_err(AliothError::from)?;
        let outcome = async {
            let ph = placeholders(ids_owned.len())
                .map_err(|e| sqlx::Error::Protocol(e.to_string()))?;
            let deleted_cond = if E::SOFT_DELETE {
                " AND deleted_at IS NULL"
            } else {
                ""
            };
            // 实体域谓词（同表多实体切片）：与读径/单行 delete 同源，跨域 id 不得被软删。
            // 空声明以 `TRUE` 占位（保持模板槽位恒定；常量来源，无注入面）。
            let coord_pred: &'static str = if E::COORDINATE_FILTER.is_empty() {
                "TRUE"
            } else {
                E::COORDINATE_FILTER
            };
            let row_pred: &'static str = if E::ROW_FILTER.is_empty() {
                "TRUE"
            } else {
                E::ROW_FILTER
            };

            let sql = if E::HAS_AUDIT {
                let user_idx = (ids_owned.len() + 1) as i64;
                DynamicSql::build(
                    "UPDATE {} SET deleted_at = NOW(), updated_at = NOW(), updated_by_id = ${} WHERE id IN ({}){} AND ({}) AND ({}) RETURNING id",
                    &[
                        SqlPart::Static(StaticSql::new(table)),
                        SqlPart::Number(user_idx),
                        SqlPart::Fragment(ph.clone()),
                        SqlPart::Static(StaticSql::new(deleted_cond)),
                        SqlPart::Static(StaticSql::new(coord_pred)),
                        SqlPart::Static(StaticSql::new(row_pred)),
                    ],
                )
            } else {
                DynamicSql::build(
                    "UPDATE {} SET deleted_at = NOW(), updated_at = NOW() WHERE id IN ({}){} AND ({}) AND ({}) RETURNING id",
                    &[
                        SqlPart::Static(StaticSql::new(table)),
                        SqlPart::Fragment(ph),
                        SqlPart::Static(StaticSql::new(deleted_cond)),
                        SqlPart::Static(StaticSql::new(coord_pred)),
                        SqlPart::Static(StaticSql::new(row_pred)),
                    ],
                )
            }
            .map_err(|e| sqlx::Error::Protocol(e.to_string()))?;

            let mut q = sqlx::query(sql.sql_safe());
            for id in &ids_owned {
                q = q.bind(*id);
            }
            if E::HAS_AUDIT {
                q = q.bind(user_id);
            }

            // 级联 MUST 只用「实际被域谓词命中的行」：跨域/已删 id 不参与级联，
            // 否则主表行未被软删、其子行/关系行仍会被误标 deleted_at（域隔离半程）。
            let affected = q.fetch_all(&mut *tx).await?;
            let deleted_ids: Vec<i64> = affected
                .iter()
                .map(|row| Row::get::<i64, _>(row, "id"))
                .collect();
            let rows = deleted_ids.len() as u64;
            if rows > 0 {
                crate::cascade::cascade_soft_delete(&mut tx, bare_table, &deleted_ids, &cascade)
                    .await?;
            }
            Ok::<u64, sqlx::Error>(rows)
        }
        .await;

        match outcome {
            Ok(rows) => {
                tx.commit().await.map_err(AliothError::from)?;
                Ok(rows)
            }
            Err(e) => {
                tx.rollback().await.map_err(AliothError::from)?;
                Err(e.into())
            }
        }
    }
}

// ═══════════════════════════════════════════════════════════════════════════════
// 关键词检索——列声明 = E::SEARCH_COLUMNS；谓词与转义单源 = crate::search
// ═══════════════════════════════════════════════════════════════════════════════

impl<'a, E: AliothDbEntity> QueryBuilder<'a, E> {
    /// 追加关键词检索条件（列由 `E::SEARCH_COLUMNS` 声明；未声明或空输入 ⇒ 无操作）。
    ///
    /// 注意：`from_list_query` 已自动消费 `ListQuery.search`——本方法供自建列表 SQL
    /// 的服务显式调用（同一谓词，重复调用逻辑等价）。
    pub fn with_search(mut self, keyword: &str) -> Self {
        if let Some(predicate) = crate::search::entity_search_predicate::<E>(keyword) {
            self.raw_filters.push(predicate);
        }
        self
    }
}

// ═══════════════════════════════════════════════════════════════════════════════
// 引用解析方法——仅当 E: HasReferenceJoins 时可用
// ═══════════════════════════════════════════════════════════════════════════════

impl<'a, E: AliothDbEntity + HasReferenceJoins> QueryBuilder<'a, E> {
    /// 分页列表查询（含引用解析，输出 `_refs` 嵌入 JSONB）
    pub async fn fetch_refs(
        mut self,
        page: i64,
        page_size: i64,
    ) -> Result<PaginatedResponse<E>, AliothError> {
        // 同 `fetch`：字段校验先于一切 SQL，且在下方失败留痕之外（400 不进 error 通道）。
        self.validate_query_fields().await?;
        // 同 `fetch`：**实体实际走的就是本路径**（服务仓储 `list` ⇒ `list_refs` ⇒ 本函数），
        // 故 `_refs` 变体的失败必须同样留痕，否则页面「加载失败」而服务端零线索。
        let table = E::table_name();
        let items = match self.fetch_items_refs(page, page_size).await {
            Ok(v) => v,
            Err(e) => {
                common::telemetry::error!("[crud] list_refs 失败 table={table} page={page}: {e}");
                return Err(e);
            }
        };
        let total = match self.fetch_count().await {
            Ok(v) => v,
            Err(e) => {
                common::telemetry::error!("[crud] count(refs) 失败 table={table}: {e}");
                return Err(e);
            }
        };
        Ok(PaginatedResponse::new(items, total, page, page_size))
    }

    async fn fetch_items_refs(&mut self, page: i64, page_size: i64) -> Result<Vec<E>, AliothError> {
        let mut fields = E::SELECT_FIELDS.to_string();
        fields.push_str(&build_sensitive_suffix::<E>(
            self.authorized_columns.as_deref(),
            "e.",
        ));
        fields.push_str(&build_refs_select_suffix::<E>());

        let mut param_idx = 1usize;
        let where_sql = self.build_where_sql(&mut param_idx).await?;
        let order_sql = self.build_order_sql()?;
        let limit_sql = DynamicSql::build(
            " LIMIT ${} OFFSET ${}",
            &[
                SqlPart::Number(param_idx as i64),
                SqlPart::Number((param_idx + 1) as i64),
            ],
        )
        .map_err(|e| AliothError::Internal(e.to_string()))?;
        let sql = DynamicSql::build(
            "SELECT {} FROM {} AS e{}{}{}",
            &[
                SqlPart::Fragment(SqlFragment::runtime(fields)),
                SqlPart::Static(StaticSql::new(E::table_name())),
                SqlPart::Fragment(where_sql),
                SqlPart::Fragment(order_sql),
                SqlPart::Fragment(SqlFragment::of(&limit_sql)),
            ],
        )
        .map_err(|e| AliothError::Internal(e.to_string()))?;

        let mut q = sqlx::query_as::<Postgres, E>(sql.sql_safe());
        for dk in &self.dk_binds {
            q = q.bind(*dk);
        }
        for filter in &self.filters {
            if filter.validate().is_ok() {
                q = q.bind(&filter.value);
            }
        }
        if let Some(ref ids) = self.visible_ids {
            if !ids.is_empty() {
                q = q.bind(ids.as_slice());
            }
        }
        q = q.bind(page_size).bind((page - 1) * page_size);

        Ok(q.fetch_all(self.pool).await?)
    }

    /// 根据 ID 查询单条记录（含引用解析）
    pub async fn get_refs(
        pool: &PgPool,
        id: i64,
        authorized_columns: Option<&[String]>,
    ) -> Result<Option<E>, AliothError> {
        let mut fields = E::SELECT_FIELDS.to_string();
        fields.push_str(&build_sensitive_suffix::<E>(authorized_columns, "e."));
        fields.push_str(&build_refs_select_suffix::<E>());

        let deleted_cond = if E::SOFT_DELETE {
            " AND deleted_at IS NULL"
        } else {
            ""
        };
        let mut tail_parts: Vec<SqlFragment> = vec![static_fragment(deleted_cond)];
        if !E::COORDINATE_FILTER.is_empty() {
            tail_parts.push(static_fragment(" AND "));
            tail_parts.push(static_fragment(E::COORDINATE_FILTER));
        }
        if !E::ROW_FILTER.is_empty() {
            tail_parts.push(static_fragment(" AND "));
            tail_parts.push(static_fragment(E::ROW_FILTER));
        }
        let tail =
            fragments_join("", &tail_parts).map_err(|e| AliothError::Internal(e.to_string()))?;
        let sql = DynamicSql::build(
            "SELECT {} FROM {} AS e WHERE e.id = $1{}",
            &[
                SqlPart::Fragment(SqlFragment::runtime(fields)),
                SqlPart::Static(StaticSql::new(E::table_name())),
                SqlPart::Fragment(tail),
            ],
        )
        .map_err(|e| AliothError::Internal(e.to_string()))?;
        Ok(sqlx::query_as::<Postgres, E>(sql.sql_safe())
            .bind(id)
            .fetch_optional(pool)
            .await?)
    }
}
