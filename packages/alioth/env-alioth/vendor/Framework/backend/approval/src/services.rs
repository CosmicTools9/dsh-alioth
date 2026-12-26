//! # 审批承诺因子 — 服务层
//!
//! 引擎语义（审批链推进、签署模式、超时自动驳回/升级转交）
//! 见 `advance`、`node_meta`、`sla_timeout` 模块。
//!
//! ## 分层边界（为何本文件不再有 XxxService 包装）
//!
//! 5 个实体的 CRUD 路由经 `crud_routes` 泛型工厂**直接装配 Repository 类型参数**
//! （BACKEND_FRAMEWORK §1.5 装配面；门禁 `check-handler-repository-direct` 豁免①），
//! 曾并存的一层 `XxxService`（每个方法 `self.repo.x(..)` 零附加）已删除——
//! 它既非 handler 通路的必经段（handler 从不构造），也不含任何领域语义。
//!
//! 本文件只保留有领域语义的收口函数（`record_remind`）：请求构造在此完成，
//! handler 不直引 repositories（§4.5）。

use crate::models::{ApprovalAction, CreateApprovalActionRequest};
use crate::repositories::ApprovalActionRepository;
use common::error::AliothError;
use crud::repository::AliothRepository;
use sqlx::PgPool;

// ── 催办留痕 ─────────────────────────────────────────────────

/// 催办动作留痕（fk_index 契约：fk_list → zc_id_oper-approve.id）。
///
/// services 层收口（分层规约 BACKEND_FRAMEWORK §4.5：handlers MUST NOT 直引
/// repositories）；通知投递（增强投递、非状态契约）仍归 handler 编排。
pub async fn record_remind(
    pool: &PgPool,
    instance_id: i64,
    user_id: i64,
) -> Result<ApprovalAction, AliothError> {
    let repo = ApprovalActionRepository::new(pool.clone());
    repo.create(
        CreateApprovalActionRequest {
            summary: format!("remind:{instance_id}"),
            code: Some("REMIND".to_string()),
            fk_list: Some(instance_id),
        },
        user_id,
    )
    .await
}
