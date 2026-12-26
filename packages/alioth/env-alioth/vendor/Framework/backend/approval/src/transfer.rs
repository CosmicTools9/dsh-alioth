//! 审批转办（模型级写路径；迁移自 Gateway `api/approvals.rs`）
//!
//! 转办 = 更新审批实例操作者 + 意见留痕（同一事务）；坐标三元组为模型事实，
//! 在此单源解析，调用方 MUST NOT 自拟。

use sqlx::{Postgres, Transaction};

/// 转办审批实例（同事务）。
///
/// - 坐标三元组（`JC`/`FTA`/`↓_NC`）在此解析；解析失败返回 `Err`（调用方回滚）。
/// - 返回 `Ok(false)` = 审批实例不存在或更新失败（既有语义：DB 写失败按不存在处理）。
/// - 意见行写入失败沿用既有容错（忽略，不阻断转办）。
pub async fn transfer_approval_tx(
    tx: &mut Transaction<'_, Postgres>,
    approval_id: i64,
    target_id: i64,
    actor_id: i64,
    opinion: &str,
) -> Result<bool, sqlx::Error> {
    let (dk_scene, dk_factor, dk_function) =
        ontology_binding::resolve_conn(tx, ("JC", "FTA", "↓_NC")).await?;
    let updated = sqlx::query(
        r#"UPDATE isahl."zc_id_oper-approve"
           SET fk_operator = $1, updated_at = NOW()
           WHERE id = $2 AND deleted_at IS NULL"#,
    )
    .bind(target_id)
    .bind(approval_id)
    .execute(&mut **tx)
    .await
    .map(|r| r.rows_affected())
    .unwrap_or(0);
    if updated == 0 {
        return Ok(false);
    }
    let _ = sqlx::query(
        r#"INSERT INTO isahl."zc_id_deta-opinion"
           (notice, opinion, fk_list, fk_biller, created_at, dk_scene, dk_factor, dk_function)
           VALUES ('审批转交', $1, $2, $3, NOW(), $4, $5, $6)"#,
    )
    .bind(opinion)
    .bind(approval_id)
    .bind(actor_id)
    .bind(dk_scene)
    .bind(dk_factor)
    .bind(dk_function)
    .execute(&mut **tx)
    .await;
    Ok(true)
}
