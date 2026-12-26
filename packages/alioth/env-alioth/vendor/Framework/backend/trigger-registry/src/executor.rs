//! Side Effect Executor for Trigger System
//!
//! Executes side effects produced by triggers, including INSERT, UPDATE, DELETE,
//! and raw SQL operations.

use crate::SideEffect;
use common::ngac_grants::{ensure_resource_oa, ensure_resource_oa_tx, ResourceOaSpec};
use common::sql_dispatch::{
    fragment_join, fragment_join2, placeholders, DynamicSql, Ident, SqlFragment, SqlPart, StaticSql,
};
use serde_json::Value;
use sqlx::PgPool;
use std::collections::HashMap;

/// Error during side effect execution
#[derive(Debug, Clone)]
pub enum SideEffectError {
    DatabaseError(String),
    InvalidTable(String),
    MissingId(String),
    RawSqlError(String),
}

impl std::fmt::Display for SideEffectError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            SideEffectError::DatabaseError(msg) => write!(f, "Database error: {}", msg),
            SideEffectError::InvalidTable(table) => write!(f, "Invalid table: {}", table),
            SideEffectError::MissingId(msg) => write!(f, "Missing ID: {}", msg),
            SideEffectError::RawSqlError(msg) => write!(f, "Raw SQL error: {}", msg),
        }
    }
}

impl std::error::Error for SideEffectError {}

/// `{title_col}` 占位符：凭证族「物/交易对象」列名，由执行器在执行期解析
/// （构造侧纯函数拿不到 pool，见 `SideEffectExecutor::resolve_title_col`）。
const TITLE_COL_PLACEHOLDER: &str = "{title_col}";

/// Validate PostgreSQL identifier to prevent SQL injection.
fn validate_pg_ident(ident: &str) -> Result<(), SideEffectError> {
    if ident.is_empty() || ident.len() > 63 {
        return Err(SideEffectError::InvalidTable(ident.to_string()));
    }
    let mut chars = ident.chars();
    if let Some(first) = chars.next() {
        if first.is_ascii_digit() || !(first.is_ascii_alphabetic() || first == '_') {
            return Err(SideEffectError::InvalidTable(ident.to_string()));
        }
    }
    if chars.any(|c| !(c.is_ascii_alphanumeric() || c == '_')) {
        return Err(SideEffectError::InvalidTable(ident.to_string()));
    }
    Ok(())
}

/// 编译期常量 SQL → 受控片段（`SqlFragment` 无直接常量构造口，经单槽 `StaticSql` 包裹）。
fn static_fragment(text: &'static str) -> SqlFragment {
    SqlFragment::of(
        &DynamicSql::build("{}", &[SqlPart::Static(StaticSql::new(text))])
            .expect("单槽静态片段构造恒不失败"),
    )
}

/// 运行期 SQL 文本 → `DynamicSql`（raw SQL 执行口的受控通道）。
///
/// 运行期来源：`SideEffect::RawSql*` 的 SQL 文本（触发器定义装配，非用户输入）。
fn runtime_sql(text: &str) -> Result<DynamicSql, SideEffectError> {
    DynamicSql::build(
        "{}",
        &[SqlPart::Fragment(SqlFragment::runtime(text.to_string()))],
    )
    .map_err(|e| SideEffectError::RawSqlError(e.to_string()))
}

/// Executor for trigger side effects
#[derive(Debug, Clone)]
pub struct SideEffectExecutor {
    pool: PgPool,
}

impl SideEffectExecutor {
    pub fn new(pool: PgPool) -> Self {
        Self { pool }
    }

    /// Execute a single side effect
    pub async fn execute(&self, effect: &SideEffect) -> Result<(), SideEffectError> {
        match effect {
            SideEffect::Insert { table, values } => self.execute_insert(table, values).await,
            SideEffect::Update { table, id, values } => {
                self.execute_update(table, *id, values).await
            }
            SideEffect::Delete { table, id } => self.execute_delete(table, *id).await,
            SideEffect::RawSql(sql) => self.execute_raw_sql(sql).await,
            SideEffect::RawSqlWithParams { sql, params } => {
                self.execute_raw_sql_with_params(sql, params).await
            }
            SideEffect::EnsureResourceOa {
                resource_type,
                resource_id,
                resource_identifier,
            } => {
                self.execute_ensure_resource_oa(
                    resource_type,
                    *resource_id,
                    resource_identifier.as_deref(),
                )
                .await
            }
        }
    }

    /// Execute multiple side effects in order
    pub async fn execute_all(&self, effects: &[SideEffect]) -> Result<(), SideEffectError> {
        for effect in effects {
            self.execute(effect).await?;
        }
        Ok(())
    }

    /// Execute multiple side effects in a transaction
    pub async fn execute_all_in_transaction(
        &self,
        effects: &[SideEffect],
    ) -> Result<(), SideEffectError> {
        let mut tx = self
            .pool
            .begin()
            .await
            .map_err(|e| SideEffectError::DatabaseError(e.to_string()))?;

        for effect in effects {
            match effect {
                SideEffect::Insert { table, values } => {
                    validate_pg_ident(table)?;
                    let (columns, placeholders, binds) = build_insert_parts(values)?;
                    let sql = DynamicSql::build(
                        "INSERT INTO isahl.{} ({}) VALUES ({})",
                        &[
                            SqlPart::Ident(
                                Ident::parse(table)
                                    .map_err(|e| SideEffectError::DatabaseError(e.to_string()))?,
                            ),
                            SqlPart::Fragment(columns),
                            SqlPart::Fragment(placeholders),
                        ],
                    )
                    .map_err(|e| SideEffectError::DatabaseError(e.to_string()))?;
                    execute_with_binds(&mut *tx, sql, binds).await?;
                }
                SideEffect::Update { table, id, values } => {
                    validate_pg_ident(table)?;
                    let (set_clause, binds) = build_update_parts(values)?;
                    let mut all_binds = binds;
                    all_binds.push(Value::Number((*id).into()));
                    let id_param = all_binds.len() as i64;
                    let sql = DynamicSql::build(
                        "UPDATE isahl.{} SET {} WHERE id = ${}",
                        &[
                            SqlPart::Ident(
                                Ident::parse(table)
                                    .map_err(|e| SideEffectError::DatabaseError(e.to_string()))?,
                            ),
                            SqlPart::Fragment(set_clause),
                            SqlPart::Number(id_param),
                        ],
                    )
                    .map_err(|e| SideEffectError::DatabaseError(e.to_string()))?;
                    execute_with_binds(&mut *tx, sql, all_binds).await?;
                }
                SideEffect::Delete { table, id } => {
                    validate_pg_ident(table)?;
                    let sql = DynamicSql::build(
                        "DELETE FROM isahl.{} WHERE id = $1",
                        &[SqlPart::Ident(Ident::parse(table).map_err(|e| {
                            SideEffectError::DatabaseError(e.to_string())
                        })?)],
                    )
                    .map_err(|e| SideEffectError::DatabaseError(e.to_string()))?;
                    execute_with_binds(&mut *tx, sql, vec![Value::Number((*id).into())]).await?;
                }
                SideEffect::RawSql(sql) => {
                    // 运行期来源：SideEffect::RawSql 的 SQL 文本（触发器定义装配，非用户输入）
                    let sql = self.resolve_title_col(sql).await?;
                    let dyn_sql = runtime_sql(&sql)?;
                    sqlx::query(dyn_sql.sql_safe())
                        .execute(&mut *tx)
                        .await
                        .map_err(|e| SideEffectError::RawSqlError(e.to_string()))?;
                }
                SideEffect::RawSqlWithParams { sql, params } => {
                    // 运行期来源：SideEffect::RawSqlWithParams 的 SQL 文本（触发器定义装配，非用户输入）
                    let dyn_sql = runtime_sql(sql)?;
                    let mut query = sqlx::query(dyn_sql.sql_safe());
                    for param in params {
                        query = bind_value(query, param.clone());
                    }
                    query
                        .execute(&mut *tx)
                        .await
                        .map_err(|e| SideEffectError::RawSqlError(e.to_string()))?;
                }
                SideEffect::EnsureResourceOa {
                    resource_type,
                    resource_id,
                    resource_identifier,
                } => {
                    let spec = oa_spec(resource_type, *resource_id, resource_identifier.as_deref());
                    ensure_resource_oa_tx(&mut tx, &spec)
                        .await
                        .map_err(|e| SideEffectError::DatabaseError(e.to_string()))?;
                }
            }
        }

        tx.commit()
            .await
            .map_err(|e| SideEffectError::DatabaseError(e.to_string()))?;

        Ok(())
    }

    async fn execute_insert(
        &self,
        table: &str,
        values: &HashMap<String, Value>,
    ) -> Result<(), SideEffectError> {
        let (columns, placeholders, binds) = build_insert_parts(values)?;
        let sql = DynamicSql::build(
            "INSERT INTO isahl.{} ({}) VALUES ({})",
            &[
                SqlPart::Ident(
                    Ident::parse(table)
                        .map_err(|e| SideEffectError::DatabaseError(e.to_string()))?,
                ),
                SqlPart::Fragment(columns),
                SqlPart::Fragment(placeholders),
            ],
        )
        .map_err(|e| SideEffectError::DatabaseError(e.to_string()))?;

        execute_with_binds(&self.pool, sql, binds).await
    }

    async fn execute_update(
        &self,
        table: &str,
        id: i64,
        values: &HashMap<String, Value>,
    ) -> Result<(), SideEffectError> {
        let (set_clause, binds) = build_update_parts(values)?;
        let mut all_binds = binds;
        all_binds.push(Value::Number(id.into()));
        let id_param = all_binds.len() as i64;
        let sql = DynamicSql::build(
            "UPDATE isahl.{} SET {} WHERE id = ${}",
            &[
                SqlPart::Ident(
                    Ident::parse(table)
                        .map_err(|e| SideEffectError::DatabaseError(e.to_string()))?,
                ),
                SqlPart::Fragment(set_clause),
                SqlPart::Number(id_param),
            ],
        )
        .map_err(|e| SideEffectError::DatabaseError(e.to_string()))?;

        execute_with_binds(&self.pool, sql, all_binds).await
    }

    async fn execute_delete(&self, table: &str, id: i64) -> Result<(), SideEffectError> {
        let sql = DynamicSql::build(
            "DELETE FROM isahl.{} WHERE id = $1",
            &[SqlPart::Ident(Ident::parse(table).map_err(|e| {
                SideEffectError::DatabaseError(e.to_string())
            })?)],
        )
        .map_err(|e| SideEffectError::DatabaseError(e.to_string()))?;
        execute_with_binds(&self.pool, sql, vec![Value::Number(id.into())]).await
    }

    async fn execute_raw_sql(&self, sql: &str) -> Result<(), SideEffectError> {
        // 运行期来源：SideEffect::RawSql 的 SQL 文本（触发器定义装配，非用户输入）
        let sql = self.resolve_title_col(sql).await?;
        let dyn_sql = runtime_sql(&sql)?;
        sqlx::query(dyn_sql.sql_safe())
            .execute(&self.pool)
            .await
            .map_err(|e| SideEffectError::RawSqlError(e.to_string()))?;
        Ok(())
    }

    /// 解析 `{title_col}` 占位符＝凭证族「物/交易对象」列（模型演进：`fk_payload` 优先，
    /// 旧模型 `fk_production`；见 `stock_materialization::voucher_title_column`）。
    ///
    /// 纯函数构造的延迟 SQL（如 `auxiliary::ProductionDeleteTemplate`）拿不到 pool，
    /// 无法自行探测列名，故由执行器在目标库上解析；无占位符时零开销返回原串。
    async fn resolve_title_col(&self, sql: &str) -> Result<String, SideEffectError> {
        if !sql.contains(TITLE_COL_PLACEHOLDER) {
            return Ok(sql.to_string());
        }
        let col = crate::stock_materialization::voucher_title_column(&self.pool)
            .await
            .map_err(SideEffectError::RawSqlError)?;
        Ok(sql.replace(TITLE_COL_PLACEHOLDER, col))
    }

    async fn execute_raw_sql_with_params(
        &self,
        sql: &str,
        params: &[Value],
    ) -> Result<(), SideEffectError> {
        // 运行期来源：SideEffect::RawSqlWithParams 的 SQL 文本（触发器定义装配，非用户输入）
        let dyn_sql = runtime_sql(sql)?;
        let mut query = sqlx::query(dyn_sql.sql_safe());
        for param in params {
            query = bind_value(query, param.clone());
        }
        query
            .execute(&self.pool)
            .await
            .map_err(|e| SideEffectError::RawSqlError(e.to_string()))?;
        Ok(())
    }

    /// 行级 NGAC OA 幂等注册（**数据面单源** = `common::ngac_grants`，NGAC_SPEC §2.2.5）。
    ///
    /// 触发器只产 [`SideEffect::EnsureResourceOa`]，OA SQL 由单源持有；错误语义与
    /// [`execute_with_binds`] 一致（DB 写入失败 ⇒ [`SideEffectError::DatabaseError`]）。
    async fn execute_ensure_resource_oa(
        &self,
        resource_type: &str,
        resource_id: i64,
        resource_identifier: Option<&str>,
    ) -> Result<(), SideEffectError> {
        let spec = oa_spec(resource_type, resource_id, resource_identifier);
        ensure_resource_oa(&self.pool, &spec)
            .await
            .map(|_| ())
            .map_err(|e| SideEffectError::DatabaseError(e.to_string()))
    }
}

/// 构造单源 OA 注册参数（[`SideEffect::EnsureResourceOa`] 的执行映射）：
/// `o_name` = `{resource_type}-{resource_id}`（单源惯用命名，与
/// `common::ngac_grants::ensure_resource_oa` 锚点同式）；策略类取具名 `default`
/// （等价收口前 lifecycle 内联 SQL 的 `WHERE pc.o_name = 'default'`）；
/// `created_by_id` 留 NULL（系统同步层无创建者，与收口前一致）。
fn oa_spec<'a>(
    resource_type: &'a str,
    resource_id: i64,
    resource_identifier: Option<&'a str>,
) -> ResourceOaSpec<'a> {
    ResourceOaSpec {
        o_name: format!("{resource_type}-{resource_id}"),
        resource_type,
        resource_id,
        resource_identifier,
        created_by: None,
        policy_class_name: Some("default"),
    }
}

fn build_insert_parts(
    values: &HashMap<String, Value>,
) -> Result<(SqlFragment, SqlFragment, Vec<Value>), SideEffectError> {
    let mut idents: Vec<Ident<'_>> = Vec::new();
    let mut binds = Vec::new();

    for (key, value) in values.iter() {
        idents.push(Ident::parse(key).map_err(|e| SideEffectError::DatabaseError(e.to_string()))?);
        binds.push(value.clone());
    }

    let columns = fragment_join("{}", ", ", &idents)
        .map_err(|e| SideEffectError::DatabaseError(e.to_string()))?;
    let placeholders =
        placeholders(binds.len()).map_err(|e| SideEffectError::DatabaseError(e.to_string()))?;

    Ok((columns, placeholders, binds))
}

fn build_update_parts(
    values: &HashMap<String, Value>,
) -> Result<(SqlFragment, Vec<Value>), SideEffectError> {
    let mut set_pairs: Vec<(Ident<'_>, i64)> = Vec::new();
    let mut binds = Vec::new();

    for (key, value) in values.iter() {
        if key == "updated_at" {
            continue;
        }
        let ident = Ident::parse(key).map_err(|e| SideEffectError::DatabaseError(e.to_string()))?;
        set_pairs.push((ident, (set_pairs.len() + 1) as i64));
        binds.push(value.clone());
    }

    let set_clause = if set_pairs.is_empty() {
        static_fragment("updated_at = NOW()")
    } else {
        let assigns = fragment_join2("{} = ${}", ", ", &set_pairs)
            .map_err(|e| SideEffectError::DatabaseError(e.to_string()))?;
        SqlFragment::of(
            &DynamicSql::build("{}, updated_at = NOW()", &[SqlPart::Fragment(assigns)])
                .map_err(|e| SideEffectError::DatabaseError(e.to_string()))?,
        )
    };

    Ok((set_clause, binds))
}

async fn execute_with_binds(
    executor: impl sqlx::Executor<'_, Database = sqlx::Postgres>,
    sql: DynamicSql,
    binds: Vec<Value>,
) -> Result<(), SideEffectError> {
    let mut query = sqlx::query(sql.sql_safe());

    for value in binds {
        query = bind_value(query, value);
    }

    query
        .execute(executor)
        .await
        .map_err(|e| SideEffectError::DatabaseError(e.to_string()))?;

    Ok(())
}

fn bind_value<'a>(
    query: sqlx::query::Query<'a, sqlx::Postgres, sqlx::postgres::PgArguments>,
    value: Value,
) -> sqlx::query::Query<'a, sqlx::Postgres, sqlx::postgres::PgArguments> {
    match value {
        Value::Null => query.bind::<Option<String>>(None),
        Value::Bool(v) => query.bind(v),
        Value::Number(v) => {
            if let Some(i) = v.as_i64() {
                query.bind(i)
            } else if let Some(f) = v.as_f64() {
                query.bind(f)
            } else {
                query.bind(v.to_string())
            }
        }
        Value::String(v) => query.bind(v),
        Value::Array(v) => query.bind(serde_json::Value::Array(v)),
        Value::Object(v) => query.bind(serde_json::Value::Object(v)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_build_insert_parts() {
        let mut values = HashMap::new();
        values.insert("notice".to_string(), Value::String("Test".to_string()));
        values.insert("fk_entity".to_string(), Value::Number(123i64.into()));

        let (columns, placeholders, binds) = build_insert_parts(&values).unwrap();

        assert!(columns.as_str().contains("notice"));
        assert!(columns.as_str().contains("fk_entity"));
        assert_eq!(binds.len(), 2);
        assert!(placeholders.as_str().contains("$1"));
    }

    #[test]
    fn test_build_update_parts() {
        let mut values = HashMap::new();
        values.insert("notice".to_string(), Value::String("Updated".to_string()));
        values.insert(
            "updated_at".to_string(),
            Value::String("2024-01-01".to_string()),
        );

        let (set_clause, binds) = build_update_parts(&values).unwrap();

        assert!(set_clause.as_str().contains("notice"));
        assert!(set_clause.as_str().contains("= $1"));
        assert_eq!(binds.len(), 1);
    }
}
