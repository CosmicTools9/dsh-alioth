pub mod add_approver;
pub mod analytics;
pub mod approval_action;
pub mod approval_attachment;
pub mod approval_flow;
pub mod approval_instance;
pub mod approve_reject;
pub mod assignment_notify;
pub mod auto_initiate;
pub mod batch_approve_reject;
pub mod cc_inbox;
pub mod cc_notify;
pub mod context_field_domain;
pub mod context_fields;
pub mod context_objects;
pub mod delegation_rule;
pub mod dmn_assist;
pub mod enriched_instance;
pub mod flow_lifecycle;
pub mod flow_node;
pub mod flow_nodes;
pub mod initiate;
pub mod instance_detail;
pub(crate) mod notify;
pub mod operation_contract;
pub mod publish;
pub mod remind;
pub mod remove_approver;
pub mod scope_options;
pub mod suspend_resume;
pub mod terminate;
pub mod timeline;
pub mod transfer_cc;
pub mod validate;
pub mod version;
pub mod view_config;
pub mod withdraw;

/// 专用 NGAC 动作 + approve 集合回落（dedicated-ngac-actions）。
///
/// 审批人自助动作（transfer/cc/remove_approver/suspend/resume）先按专用动作位
/// 判定（支持细粒度回收）；种子未重放的存量库上专用关联缺失时回落 `approve`
/// 判定（与历史借用行为兼容，不产生能力回退）。两路皆拒 ⇒ 返回专用动作的错误
/// （语义正确：调用方申请的就是该动作）。
pub(crate) async fn require_self_service_action(
    pool: &sqlx::PgPool,
    user_id: i64,
    resource_type: &str,
    resource_id: i64,
    action: &str,
) -> Result<(), common::error::AliothError> {
    use common::permissions::require_row_or_collection_access;
    match require_row_or_collection_access(pool, user_id, resource_type, resource_id, action).await
    {
        Ok(()) => Ok(()),
        Err(dedicated) => {
            match require_row_or_collection_access(
                pool,
                user_id,
                resource_type,
                resource_id,
                "approve",
            )
            .await
            {
                Ok(()) => {
                    common::telemetry::info!(
                        "ngac: {action} 专用位未命中，回落 approve 判定通过（user={} resource={}:{}）",
                        user_id,
                        resource_type,
                        resource_id
                    );
                    Ok(())
                }
                Err(_) => Err(dedicated),
            }
        }
    }
}
