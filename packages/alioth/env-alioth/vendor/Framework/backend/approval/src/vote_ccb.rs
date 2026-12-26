//! vote 节点「项目 CCB 委员会」票源（`voteSources: [{kind:"ccb"}]`）。
//!
//! 治理面 = `openspec/specs/approval-vote-ccb-sources`（Requirement: vote-node-ccb-source）。
//!
//! 口径单源 = `common::committee::CCB_COMMITTEE_MEMBERS_SQL`（与 monitor
//! `committee_members_by_project` 同一 SQL）；项目解析 = 实体行 `fk_place`
//! （CM 三类审批 subject 均携带；无项目 → None，调用方退回空审批人兜底）。
//!
//! 物化契约：publish 阶段 `kind=="ccb"` 不落 rr_approve 桥（成员随项目运行期变化），
//! 改在节点范例 operation.meta 落 `voteSourcesCcb=true`；运行期
//! `advance::create_approval_instances` 读该标记 → 本模块取委员会成员为投票人。

use common::error::AliothError as ApiError;
use sqlx::PgPool;

/// 节点范例行是否为 CCB 票源 vote 节点（publish 物化标记）。
pub async fn node_is_ccb(pool: &PgPool, op_id: i64) -> Result<bool, ApiError> {
    let flag: Option<String> = sqlx::query_scalar(
        r#"SELECT meta->>'voteSourcesCcb' FROM isahl."zc_id_oper-approve"
           WHERE id = $1 AND deleted_at IS NULL"#,
    )
    .bind(op_id)
    .fetch_optional(pool)
    .await
    .map_err(|e| ApiError::Database(format!("vote ccb flag: {e}")))?
    .flatten();
    Ok(flag.as_deref() == Some("true"))
}

/// 实体行所属项目（fk_place；无该列/无行 → None）。
async fn entity_project_id(
    pool: &PgPool,
    entity_table: &str,
    entity_id: i64,
) -> Result<Option<i64>, ApiError> {
    let leaf = entity_table.trim_matches('"');
    // 表名来自静态白名单（context_meta 三域叶表），非用户输入；列缺失 → None。
    // 运行期表名拼装 = AssertSqlSafe 唯一逃逸口（表名经 context_meta 白名单校验）。
    let sql =
        format!(r#"SELECT fk_place FROM isahl."{leaf}" WHERE id = $1 AND deleted_at IS NULL"#);
    let row: Result<Option<i64>, sqlx::Error> = sqlx::query_scalar(sqlx::AssertSqlSafe(sql))
        .bind(entity_id)
        .fetch_optional(pool)
        .await;
    match row {
        Ok(v) => Ok(v),
        // 列不存在（42703 undefined column）→ 该叶无项目语义
        Err(e)
            if e.as_database_error()
                .map(|d| d.code().as_deref() == Some("42703"))
                .unwrap_or(false) =>
        {
            Ok(None)
        }
        Err(e) => Err(ApiError::Database(format!("vote ccb project: {e}"))),
    }
}

/// 实体所属项目的 CCB 委员会**登录账号**集：委员会 SQL 按员工 `fk_user` 过滤，
/// 此处换算 `fk_user`（非员工实体 id——实例 `fk_operator` 契约 = 账号，见 node_meta）。
pub async fn ccb_assignees_for_entity(
    pool: &PgPool,
    entity_table: &str,
    entity_id: i64,
) -> Result<Option<Vec<i64>>, ApiError> {
    let project = entity_project_id(pool, entity_table, entity_id)
        .await?
        .ok_or_else(|| ApiError::Validation {
            field: "entity".into(),
            message: "vote ccb 票源实体无项目语义（fk_place 缺失）".into(),
        })?;
    let accounts: Vec<i64> = sqlx::query_scalar(common::committee::CCB_COMMITTEE_ACCOUNTS_SQL)
        .bind(project)
        .fetch_all(pool)
        .await
        .map_err(|e| ApiError::Database(format!("vote ccb members: {e}")))?;
    Ok(Some(accounts))
}
