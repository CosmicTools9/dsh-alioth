//! 实例终止 Handler —— `POST /approval-instances/{id}/terminate`
//!
//! 管理员强制取消在途审批（`openspec/specs/approval-engine` :: runtime-terminate）：
//! - 授权双通道：admin UA 成员 或 NGAC `terminate` 动作（任一即过）；
//! - reason 必填（终止是治理动作，必须留因）；
//! - 级联集合与 withdraw 同形（`withdraw::collect_cascade` 单源：fk_previous
//!   前向链 + 每个链成员的同节点在途兄弟），成员统一写 `cancelled` 终态桥并逐实例
//!   发布 `ApprovalCompleted(result=cancelled, reason)`——业务订阅者按 cancelled
//!   分支回写单据状态；
//! - 通知发起人（增强投递，失败不阻断）。
//!
//! 与 withdraw 的边界：withdraw = 发起人本人撤回 pending（结果 withdrawn）；
//! terminate = 管理员/被授权者的治理动作（结果 cancelled），不要求所有权。

use actix_web::{web, HttpRequest, HttpResponse};
use common::context;
use common::error::AliothError as ApiError;
use common::event_bus::DomainEventBus;
use common::messaging::MessagingService;
use common::permissions::require_resource_access;
use common::ApiResponse;
use serde::Deserialize;
use sqlx::PgPool;
use std::sync::Arc;

use super::approve_reject::{
    ensure_instance_exists, publish_approval_completed, update_lifecycle_status,
};
use super::notify::{instance_title, notify_user};
use super::withdraw::{collect_cascade, current_status, is_admin};

/// cancelled 状态 notice（状态行 find-or-create 的展示文案）
const CANCEL_NOTICE: &str = "管理员终止";

#[derive(Debug, Deserialize)]
pub struct TerminateBody {
    pub reason: String,
}

/// POST /approval-instances/{id}/terminate
pub async fn terminate(
    pool: web::Data<PgPool>,
    bus: web::Data<Arc<dyn DomainEventBus>>,
    messaging: web::Data<Arc<dyn MessagingService>>,
    req: HttpRequest,
    path: web::Path<i64>,
    body: web::Json<TerminateBody>,
) -> Result<HttpResponse, ApiError> {
    let instance_id = path.into_inner();
    let user_id = context::require_auth(&req)?;

    let reason = body.reason.trim().to_string();
    if reason.is_empty() {
        return Err(ApiError::Validation {
            field: "reason".into(),
            message: "终止原因必填（治理动作必须留因）".into(),
        });
    }

    // 授权双通道：admin UA 成员 或 NGAC terminate 动作
    if !is_admin(pool.get_ref(), user_id).await {
        require_resource_access(
            pool.get_ref(),
            user_id,
            "approval-instances",
            instance_id,
            "terminate",
        )
        .await?;
    }

    ensure_instance_exists(pool.get_ref(), instance_id).await?;

    // 根实例必须在途（无桥或 pending）；已终态 → 无可终止面
    let status = current_status(pool.get_ref(), instance_id).await?;
    let is_pending = match &status {
        None => true,
        Some(s) => s == "pending" || s.is_empty(),
    };
    if !is_pending {
        return Err(ApiError::Validation {
            field: "status".into(),
            message: format!(
                "instance {} already in terminal status '{}', cannot terminate",
                instance_id,
                status.unwrap_or_default()
            ),
        });
    }

    // 级联终止：写 cancelled 桥 + 逐实例事件（reason 透传业务订阅者）
    let cascade = collect_cascade(pool.get_ref(), instance_id).await?;
    let mut terminated = 0usize;
    for id in &cascade {
        let member_status = current_status(pool.get_ref(), *id).await?;
        let member_pending = match &member_status {
            None => true,
            Some(s) => s == "pending" || s.is_empty(),
        };
        if member_pending {
            update_lifecycle_status(pool.get_ref(), *id, "cancelled", CANCEL_NOTICE, user_id)
                .await?;
            publish_approval_completed(
                bus.get_ref(),
                pool.get_ref(),
                *id,
                "cancelled",
                Some(&reason),
            )
            .await;
            terminated += 1;
        }
    }

    // 通知发起人（fk_subject；actor 即发起人时跳过；增强投递不阻断）
    let initiator: Option<i64> = sqlx::query_scalar(
        r#"SELECT fk_subject FROM isahl."zc_id_oper-approve"
           WHERE id = $1 AND deleted_at IS NULL"#,
    )
    .bind(instance_id)
    .fetch_optional(pool.get_ref())
    .await
    .map_err(|e| ApiError::Database(e.to_string()))?
    .flatten();
    if let Some(subj) = initiator {
        if subj != user_id {
            let title = instance_title(pool.get_ref(), instance_id)
                .await
                .unwrap_or_else(|| format!("审批实例 #{}", instance_id));
            notify_user(
                messaging.get_ref(),
                subj,
                "审批终止通知",
                &format!("「{}」已被管理员终止：{}。", title, reason),
            )
            .await;
        }
    }

    Ok(
        HttpResponse::Ok().json(ApiResponse::success(serde_json::json!({
            "id": instance_id.to_string(),
            "status": "cancelled",
            "terminatedCount": terminated,
        }))),
    )
}

/// 注册 /approval-instances/{id}/terminate（须在 approval_instance CRUD scope 之前）
pub fn register(cfg: &mut web::ServiceConfig) {
    cfg.route(
        "/approval-instances/{id}/terminate",
        web::post().to(terminate),
    );
}
