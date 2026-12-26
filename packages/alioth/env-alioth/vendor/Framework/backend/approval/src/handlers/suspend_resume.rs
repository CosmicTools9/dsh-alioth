//! 实例人工暂停/恢复 —— `POST /approval-instances/{id}/suspend` 与 `/resume`
//!
//! 语义（`openspec/specs/approval-engine` :: runtime-suspend-resume）：
//! 非终态挂起状态 `suspended`（运行期 find-or-create，与 withdrawn/cancelled/
//! abstained 同法——seed-dimensions 只持基态，运行态不落种子）。
//!
//! - suspend：仅 pending（无桥或桥 pending）可挂；写 suspended 桥 + 意见留痕
//!   （notice=`审批暂停`）+ 通知当前审批人。
//! - resume：仅最新桥 = suspended 可恢复；写 pending 桥 + **created_at 刷新**
//!   （SLA 续期——与 SLA 升级转交同一先例：created_at 是 SLA 时限基准）+
//!   意见留痕（notice=`审批恢复`）+ 通知当前审批人。
//!
//! 引擎守卫（挂起生效面，另见各文件）：
//! - `approve_reject::assert_pending`：suspended ⇒ 409 指引 resume（approve/
//!   reject/abstain/加签/减签全走此守卫）；
//! - `sla_timeout`：逾期扫描跳过最新桥 = suspended 的实例（latest-wins）；
//! - 多实例节点推进（and/or/vote 臂）：suspended 非终态 ⇒ 天然视作在途，
//!   与 cancelled（终态收敛）互补，无需改动。
//!
//! delay 节点无审批实例（挂起附着于审批实例），到期投递不受影响；到期后
//! 下一节点物化的实例可被独立挂起。

use actix_web::{web, HttpRequest, HttpResponse};
use common::context;
use common::error::AliothError as ApiError;
use common::messaging::MessagingService;
use common::ApiResponse;
use serde::Deserialize;
use sqlx::PgPool;
use std::sync::Arc;

use super::add_approver::insert_target_opinion;
use super::approve_reject::{assert_pending, ensure_instance_exists, update_lifecycle_status};
use super::notify::{current_operator, instance_title, notify_user};
use super::withdraw::current_status;

const SUSPEND_NOTICE: &str = "审批暂停";
const RESUME_NOTICE: &str = "审批恢复";

#[derive(Debug, Deserialize)]
pub struct SuspendBody {
    pub opinion: Option<String>,
}

#[derive(Debug, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SuspendOutcome {
    pub id: String,
    pub status: String,
}

/// POST /approval-instances/{id}/suspend
pub async fn suspend(
    pool: web::Data<PgPool>,
    messaging: web::Data<Arc<dyn MessagingService>>,
    req: HttpRequest,
    path: web::Path<i64>,
    body: web::Json<SuspendBody>,
) -> Result<HttpResponse, ApiError> {
    let instance_id = path.into_inner();
    let user_id = context::require_auth(&req)?;
    super::require_self_service_action(
        pool.get_ref(),
        user_id,
        "approval_instances",
        instance_id,
        "suspend",
    )
    .await?;

    ensure_instance_exists(pool.get_ref(), instance_id).await?;
    assert_pending(pool.get_ref(), instance_id).await?;

    update_lifecycle_status(
        pool.get_ref(),
        instance_id,
        "suspended",
        "人工暂停",
        user_id,
    )
    .await?;

    // 意见留痕（与加签/减签同写形；ak_addition 载受影响审批人）
    let operator = current_operator(pool.get_ref(), instance_id).await;
    if let Some(op) = operator {
        insert_target_opinion(
            pool.get_ref(),
            instance_id,
            op,
            SUSPEND_NOTICE,
            body.opinion.as_deref().unwrap_or(""),
            user_id,
        )
        .await?;
    }

    // 通知当前审批人（增强投递，失败不阻断）
    if let Some(op) = operator {
        if op != user_id {
            let title = instance_title(pool.get_ref(), instance_id)
                .await
                .unwrap_or_else(|| format!("审批实例 #{}", instance_id));
            notify_user(
                messaging.get_ref(),
                op,
                "审批暂停通知",
                &format!("「{}」已被人工暂停，恢复前无需处理。", title),
            )
            .await;
        }
    }

    Ok(
        HttpResponse::Ok().json(ApiResponse::success(SuspendOutcome {
            id: instance_id.to_string(),
            status: "suspended".into(),
        })),
    )
}

/// POST /approval-instances/{id}/resume
pub async fn resume(
    pool: web::Data<PgPool>,
    messaging: web::Data<Arc<dyn MessagingService>>,
    req: HttpRequest,
    path: web::Path<i64>,
    body: web::Json<SuspendBody>,
) -> Result<HttpResponse, ApiError> {
    let instance_id = path.into_inner();
    let user_id = context::require_auth(&req)?;
    super::require_self_service_action(
        pool.get_ref(),
        user_id,
        "approval_instances",
        instance_id,
        "resume",
    )
    .await?;

    ensure_instance_exists(pool.get_ref(), instance_id).await?;

    // 仅挂起态可恢复（终态/在途 pending 均不可「恢复」）
    let status = current_status(pool.get_ref(), instance_id).await?;
    if status.as_deref() != Some("suspended") {
        return Err(ApiError::Validation {
            field: "status".into(),
            message: format!(
                "实例当前状态为 {}，仅挂起（suspended）实例可恢复",
                status.unwrap_or_else(|| "无状态".into())
            ),
        });
    }

    update_lifecycle_status(pool.get_ref(), instance_id, "pending", "待审批", user_id).await?;

    // SLA 续期：created_at 是 SLA 时限基准，恢复即重起算（升级转交同一先例）
    sqlx::query(
        r#"UPDATE isahl."zc_id_oper-approve"
           SET created_at = NOW(), updated_at = NOW() WHERE id = $1"#,
    )
    .bind(instance_id)
    .execute(pool.get_ref())
    .await
    .map_err(|e| ApiError::Database(e.to_string()))?;

    let operator = current_operator(pool.get_ref(), instance_id).await;
    if let Some(op) = operator {
        insert_target_opinion(
            pool.get_ref(),
            instance_id,
            op,
            RESUME_NOTICE,
            body.opinion.as_deref().unwrap_or(""),
            user_id,
        )
        .await?;
        if op != user_id {
            let title = instance_title(pool.get_ref(), instance_id)
                .await
                .unwrap_or_else(|| format!("审批实例 #{}", instance_id));
            notify_user(
                messaging.get_ref(),
                op,
                "审批恢复通知",
                &format!("「{}」已恢复待审，请及时处理。", title),
            )
            .await;
        }
    }

    Ok(
        HttpResponse::Ok().json(ApiResponse::success(SuspendOutcome {
            id: instance_id.to_string(),
            status: "pending".into(),
        })),
    )
}

/// 注册 suspend/resume 路由（须在 approval_instance CRUD scope 之前）
pub fn register(cfg: &mut web::ServiceConfig) {
    cfg.route("/approval-instances/{id}/suspend", web::post().to(suspend))
        .route("/approval-instances/{id}/resume", web::post().to(resume));
}
