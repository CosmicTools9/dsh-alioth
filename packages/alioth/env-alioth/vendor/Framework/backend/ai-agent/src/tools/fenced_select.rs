//! 只读 SELECT 围栏执行 module —— `query_sql` / `query_metric` 共用的唯一执行链。
//!
//! 固定顺序：单条 SELECT 解析 → 围栏①禁区 schema → 白名单 → 函数黑名单 → 行级 NGAC
//! 作用域 → LIMIT 守卫 → 事务内 `search_path` 执行 → 行 JSON 映射（id 字符串化）。
//! 新增 SELECT 类工具 MUST 经 [`execute_fenced_select`]，MUST NOT 复制或重排围栏步骤。
//! AST 级纯判据与行级作用域重写实现在 `executor`（同 `tools` 子树内可见），本 module
//! 拥有编排、身份门禁、事务围栏、行映射与披露口径。

use super::executor::{
    apply_query_sql_row_scope, forbidden_schema_violation, function_blacklist_violation,
    schema_whitelist_violation, ScopeReject,
};
use super::{ToolCall, ToolContext, ToolResult};
use crate::tools::row_value;
use common::sql_dispatch::{DynamicSql, SqlFragment, SqlPart};
use serde_json::{json, Value};
use sqlparser::dialect::PostgreSqlDialect;
use sqlparser::parser::Parser;
use sqlx::{Column, Row};

/// 越权/判定失败**恒定文案**（不泄露表名/可见集大小）。
pub(crate) const RELATION_DENIED_TEXT: &str = "数据无权访问";

/// 服务端 LIMIT 守卫上限（**单一定义**：守卫模板与 `truncated` 判定共用同一值）。
pub(crate) const QUERY_SQL_LIMIT_GUARD: usize = 1000;

/// 取数结果可见性披露（`visibility`）：由既有作用域决策派生，MUST NOT 重算判定。
///
/// 只含 `mode` 与**表名**清单——MUST NOT 含可见集 id / 条数 / 判定 `reason`
/// （规约 `agent-relation-search::ai-read-result-visibility-disclosure`）。
pub(crate) fn visibility_json(filtered_tables: &[String]) -> Value {
    let mode = if filtered_tables.is_empty() {
        "unrestricted"
    } else {
        "subset"
    };
    json!({ "mode": mode, "filtered_tables": filtered_tables })
}

/// `query_relations` 截断判定：命中行数**触达** limit（含相等）⇒ 至少 N 条，不得断言总数。
pub(crate) fn relation_truncated(count: usize, limit: i64) -> bool {
    count as i64 >= limit
}

/// `query_sql` 截断三态：服务端守卫生效且触顶 ⇒ `true`；未触顶 ⇒ `false`；
/// 用户 SQL 自带 LIMIT（服务端无从判定是否触顶）⇒ `null`——未知 MUST NOT 谎报为 `false`。
pub(crate) fn query_sql_truncated(guard_applied: bool, count: usize) -> Value {
    if !guard_applied {
        return Value::Null;
    }
    Value::from(count >= QUERY_SQL_LIMIT_GUARD)
}

/// 查询执行的事务级 `search_path`（参数绑定，免注入）：allowed schemas + `pg_catalog` + `pg_temp`。
/// 单段表名只能解析到白名单 schema；空白名单 ⇒ 仅系统目录（显式 `schema.table` 不受影响）。
pub(crate) fn fenced_search_path(allowed_schemas: &[String]) -> String {
    let mut parts: Vec<String> = allowed_schemas
        .iter()
        // 配置面可能被写脏（`zc_id_empl-agent.settings.allowed_schemas`）：禁区 schema 即使
        // 出现在白名单也 MUST NOT 进入 search_path（显式引用另有 forbidden 门禁）。
        .filter(|schema| !super::executor::is_forbidden_schema(schema))
        .map(|schema| format!("\"{}\"", schema.replace('"', "\"\"")))
        .collect();
    parts.push("pg_catalog".to_string());
    parts.push("pg_temp".to_string());
    parts.join(", ")
}

/// 以固定 `search_path` 执行只读查询（事务内 `SET LOCAL`，查询后回滚）。
/// 失败信息前缀由调用方给（query_sql / query_metric 文案不同）。
async fn fetch_all_with_schema_fence(
    pool: &sqlx::PgPool,
    allowed_schemas: &[String],
    sql: sqlx::AssertSqlSafe<&str>,
    error_prefix: &str,
) -> Result<Vec<sqlx::postgres::PgRow>, String> {
    let mut tx = pool
        .begin()
        .await
        .map_err(|e| format!("{error_prefix}: {e}"))?;
    sqlx::query("SELECT set_config('search_path', $1, true)")
        .bind(fenced_search_path(allowed_schemas))
        .execute(&mut *tx)
        .await
        .map_err(|e| format!("{error_prefix}: {e}"))?;
    let rows = sqlx::query(sql)
        .fetch_all(&mut *tx)
        .await
        .map_err(|e| format!("{error_prefix}: {e}"))?;
    tx.rollback()
        .await
        .map_err(|e| format!("{error_prefix}: {e}"))?;
    Ok(rows)
}

/// query_sql 越权/判定失败**恒定拒绝**（不泄露表名/可见集大小）+ 尽力审计
/// （审计失败仅告警、不阻断）。
async fn query_sql_denied(
    call: &ToolCall,
    ctx: &ToolContext,
    user_id: i64,
    table: &str,
    reason: &str,
) -> ToolResult {
    let subject = common::audit::resolve_subject("", user_id);
    let metadata = json!({
        "tool": "query_sql",
        "denied_table": table,
        "reason": reason,
    });
    match common::audit::record_audit_event_with_metadata(
        &ctx.db_pool,
        user_id,
        &subject,
        "query_sql",
        "read",
        &common::audit::Decision::Deny,
        metadata,
    )
    .await
    {
        Ok(()) => {}
        Err(e) => log::warn!("query_sql 审计写入失败（不阻断数据面）: {e}"),
    }
    ToolResult {
        tool_call_id: call.id.clone(),
        name: call.name.clone(),
        success: false,
        output: json!({ "error": RELATION_DENIED_TEXT, "denied": true }),
        error: Some(RELATION_DENIED_TEXT.to_string()),
    }
}

/// 工具侧文案差异（安全围栏与执行链完全一致，仅文案与结果包装由调用方决定）。
pub(crate) struct SelectMessages<'a> {
    /// 语法错误前缀（后接 parser 报错）
    pub syntax_error_prefix: &'a str,
    /// 非单条语句错误
    pub single_select_error: &'a str,
    /// 非 SELECT 语句错误
    pub select_only_error: &'a str,
    /// 行级 NGAC `Unsupported` 拒绝前缀（`{prefix}（{reason}）`）
    pub scope_unsupported_prefix: &'a str,
    /// SQL 执行失败前缀
    pub exec_error_prefix: &'a str,
}

/// 只读 SELECT 执行成功产物。
pub(crate) struct SelectOutcome {
    pub rows: Vec<Value>,
    pub count: usize,
    pub filtered_tables: Vec<String>,
    pub truncated: Value,
}

/// 围栏执行失败：`Rejected` 直接作为 ToolResult 返回；`Internal` 由调用方以 `Err` 传播。
pub(crate) enum SelectFailure {
    Rejected(ToolResult),
    Internal(String),
}

fn rejected(call: &ToolCall, error: String) -> SelectFailure {
    SelectFailure::Rejected(ToolResult {
        tool_call_id: call.id.clone(),
        name: call.name.clone(),
        success: false,
        output: json!(null),
        error: Some(error),
    })
}

/// 身份门禁单一实现：入参 MUST NOT 携带 `user_id`（身份恒定取自认证请求）；未认证拒绝。
pub(crate) fn require_user(call: &ToolCall, ctx: &ToolContext) -> Result<i64, ToolResult> {
    if call.arguments.get("user_id").is_some() {
        return Err(ToolResult {
            tool_call_id: call.id.clone(),
            name: call.name.clone(),
            success: false,
            output: json!(null),
            error: Some("入参 MUST NOT 携带 user_id（身份恒定取自认证请求）".to_string()),
        });
    }
    match ctx.user_id {
        Some(user_id) => Ok(user_id),
        None => Err(ToolResult {
            tool_call_id: call.id.clone(),
            name: call.name.clone(),
            success: false,
            output: json!(null),
            error: Some("未认证：缺少认证请求的用户上下文，拒绝执行".to_string()),
        }),
    }
}

/// 只读 SELECT 围栏执行唯一入口（`query_sql` / `query_metric` 共用）。
/// 固定顺序：身份门禁（入参 user_id 拒 / 未认证拒）→ 单条 SELECT 解析 → 禁区 schema →
/// allowed 白名单 → 函数黑名单 → 行级 NGAC 作用域 → LIMIT 守卫 → 事务内 `search_path`
/// 执行 → 行 JSON 映射（含 id 字符串化）。身份门禁内置于本入口，调用方无法伪造 user_id。
pub(crate) async fn execute_fenced_select(
    call: &ToolCall,
    ctx: &ToolContext,
    sql: &str,
    messages: &SelectMessages<'_>,
) -> Result<SelectOutcome, SelectFailure> {
    let user_id = require_user(call, ctx).map_err(SelectFailure::Rejected)?;
    let dialect = PostgreSqlDialect {};
    let statements = Parser::parse_sql(&dialect, sql)
        .map_err(|e| rejected(call, format!("{}{}", messages.syntax_error_prefix, e)))?;
    if statements.len() != 1 {
        return Err(rejected(call, messages.single_select_error.to_string()));
    }
    let query = match &statements[0] {
        sqlparser::ast::Statement::Query(q) => q,
        _ => return Err(rejected(call, messages.select_only_error.to_string())),
    };

    // 围栏 ①：声明面/系统 schema 永久禁区——与 allowed_schemas 是否为空无关。
    if let Some(reason) = forbidden_schema_violation(query) {
        return Err(rejected(call, reason));
    }
    // S3：schema 白名单——AST 递归提取表引用后校验（空 allowed_schemas = 不过滤，既有语义）。
    if !ctx.allowed_schemas.is_empty() {
        if let Some(reason) = schema_whitelist_violation(query, &ctx.allowed_schemas) {
            return Err(rejected(call, reason));
        }
    }
    // S4：副作用函数黑名单——AST 递归收集全部函数调用，命中黑名单族即拒。
    if let Some(reason) = function_blacklist_violation(query) {
        return Err(rejected(call, reason));
    }
    // D5/3.6：行级 NGAC（fail-closed；Deny ⇒ 恒定文案 + 审计）
    let (scoped_sql, filtered_tables) =
        match apply_query_sql_row_scope(query, sql, user_id, &ctx.db_pool).await {
            Ok(scoped) => scoped,
            Err(ScopeReject::Deny { table, reason }) => {
                return Err(SelectFailure::Rejected(
                    query_sql_denied(call, ctx, user_id, &table, &reason).await,
                ));
            }
            Err(ScopeReject::Unsupported { reason }) => {
                return Err(rejected(
                    call,
                    format!("{}（{reason}）", messages.scope_unsupported_prefix),
                ));
            }
        };

    // LIMIT 守卫（单常量 `QUERY_SQL_LIMIT_GUARD`，经 SqlPart::Number 类型级免注入）
    let normalized_lower = scoped_sql.trim().to_lowercase();
    let guard_applied = !normalized_lower.contains("limit");
    let guarded_sql = if guard_applied {
        DynamicSql::build(
            "{} LIMIT {}",
            &[
                SqlPart::Fragment(SqlFragment::runtime(
                    scoped_sql.trim_end_matches(';').to_string(),
                )),
                SqlPart::Number(QUERY_SQL_LIMIT_GUARD as i64),
            ],
        )
        .map_err(|e| SelectFailure::Internal(e.to_string()))?
    } else {
        DynamicSql::build("{}", &[SqlPart::Fragment(SqlFragment::runtime(scoped_sql))])
            .map_err(|e| SelectFailure::Internal(e.to_string()))?
    };

    // 执行查询（围栏 ②：事务内固定 search_path ⇒ 单段表名不能解析到白名单外 schema）
    let rows = fetch_all_with_schema_fence(
        &ctx.db_pool,
        &ctx.allowed_schemas,
        guarded_sql.sql_safe(),
        messages.exec_error_prefix,
    )
    .await
    .map_err(SelectFailure::Internal)?;

    let mut results = Vec::with_capacity(rows.len());
    for row in rows {
        let mut obj = serde_json::Map::new();
        for (i, col) in row.columns().iter().enumerate() {
            let val = row_value::row_value_to_json(&row, i);
            obj.insert(col.name().to_string(), val);
        }
        let mut value = Value::Object(obj);
        // id 语义列字符串化（规约 `ID_JSON_PRECISION`；单源 = `crud::id_json`）
        crud::id_json::stringify_ids_in_place(&mut value);
        results.push(value);
    }
    let count = results.len();
    let truncated = query_sql_truncated(guard_applied, count);
    Ok(SelectOutcome {
        rows: results,
        count,
        filtered_tables,
        truncated,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn ctx(user_id: Option<i64>) -> ToolContext {
        ToolContext {
            session_id: 1,
            user_id,
            db_pool: sqlx::PgPool::connect_lazy("postgres://u:p@localhost:5432/nodb").unwrap(),
            allowed_schemas: vec![],
            action_handler: None,
            form_contract: None,
            web_tools: None,
        }
    }

    fn messages() -> SelectMessages<'static> {
        SelectMessages {
            syntax_error_prefix: "SQL syntax error: ",
            single_select_error: "Only a single SELECT statement is allowed",
            select_only_error: "Only SELECT statements are allowed",
            scope_unsupported_prefix: "查询被拒：无法施加行级数据权限",
            exec_error_prefix: "SQL execution error",
        }
    }

    #[tokio::test]
    async fn require_user_rejects_injected_user_id_and_missing_context() {
        let injected = ToolCall {
            id: "q1".to_string(),
            name: "query_sql".to_string(),
            arguments: json!({"sql": "SELECT 1", "user_id": 9}),
        };
        let err = require_user(&injected, &ctx(Some(7))).unwrap_err();
        assert!(err.error.unwrap_or_default().contains("user_id"));

        let plain = ToolCall {
            id: "q2".to_string(),
            name: "query_sql".to_string(),
            arguments: json!({"sql": "SELECT 1"}),
        };
        let err = require_user(&plain, &ctx(None)).unwrap_err();
        assert!(err.error.unwrap_or_default().contains("未认证"));
        assert_eq!(require_user(&plain, &ctx(Some(7))).unwrap(), 7);
    }

    /// 身份门禁内置于唯一入口：未认证/注入的调用在解析与围栏之前即被拒。
    #[tokio::test]
    async fn execute_fenced_select_enforces_identity_before_fences() {
        let call = ToolCall {
            id: "q".to_string(),
            name: "query_sql".to_string(),
            arguments: json!({"sql": "SELECT * FROM isahl_meta.meta_collections"}),
        };
        match execute_fenced_select(
            &call,
            &ctx(None),
            "SELECT * FROM isahl_meta.meta_collections",
            &messages(),
        )
        .await
        {
            Err(SelectFailure::Rejected(result)) => {
                assert!(result.error.unwrap_or_default().contains("未认证"))
            }
            _ => panic!("未认证调用 MUST 在围栏前被拒"),
        }
    }
}
