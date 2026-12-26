//! 运行期减签（移除审批人）—— `POST /approval-instances/{id}/remove-approver`
//!
//! 语义（`openspec/specs/approval-engine` :: runtime-remove-approver）：撤销
//! **同节点**指定目标的在途实例（写 cancelled 终态桥）⇒ 会签门控
//! （`advance::advance_flow` 的 `AndSign` 臂按「其余兄弟全部终态」收敛）不再等待
//! 该目标，节点由剩余在途实例的正常审批推进。
//!
//! ## 与既有动作的边界（勿混用）
//! - `POST /approval-instances/{id}/add-approver` = 追加（反向操作 = 本端点）；
//! - `POST /approval-instances/{id}/transfer` = 改派当前实例审批人（不减少人数）；
//! - `POST /approval-instances/{id}/withdraw` = 发起人撤回整链（非单人移除）。
//!
//! ## 受理范围
//! - andSign 节点：任意在途兄弟可减（与 add-approver 对称——「必须通过」集合的
//!   运行期收缩仍保持语义一致：剩余兄弟全部通过即推进）；
//! - orSign/vote 节点：仅可减**运行期加签产物**（`fk_previous` 指向同节点实例）——
//!   撤销的是超出版本快照的追加，不动摇竞签/quorum 分母；减发布快照物化实例
//!   返回可操作 409（指引 transfer）。
//!
//! ## 单源
//! 终态桥复用 `approve_reject::update_lifecycle_status`（终态不变量守卫内置），
//! 完成事件复用 `publish_approval_completed`，轨迹复用 `zc_id_deta-opinion` 写形
//! （`add_approver::insert_target_opinion`，notice 区分），不自造状态或审计面。

use actix_web::{web, HttpRequest, HttpResponse};
use common::context;
use common::error::AliothError as ApiError;
use common::event_bus::DomainEventBus;
use common::messaging::MessagingService;
use common::ApiResponse;
use serde::Deserialize;
use sqlx::PgPool;
use std::sync::Arc;

use super::add_approver::{current_node_event, node_operation_id, pending_instance_for};
use super::approve_reject::{publish_approval_completed, update_lifecycle_status};
use super::notify;
use crate::node_meta::{resolve_node_assign, SignMode};

/// 轨迹 notice（MUST NOT 复用加签的 `审批加签人`，避免历史行语义被改写）
pub const REMOVE_APPROVER_NOTICE: &str = "审批减签人";
/// cancelled 状态 notice（状态行 find-or-create 的展示文案）
const CANCEL_NOTICE: &str = "减签移除";

#[derive(Debug, Deserialize)]
pub struct RemoveApproverBody {
    #[serde(with = "common::serde_zuid")]
    pub target_id: i64,
    pub opinion: Option<String>,
}

#[derive(Debug, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RemoveApproverOutcome {
    /// 被移除（转 cancelled）的实例 id
    pub removed_instance_id: String,
    /// 节点事件 id（`option`，无绑定流程时为空）
    pub node_event_id: Option<String>,
    /// 节点签署模式
    pub node_mode: String,
}

/// 目标实例是否为运行期加签产物：`fk_previous` 指向同节点实例。
/// （add-approver 创建的实例 fk_previous = 被追加实例；发布快照物化实例无此链。）
async fn is_runtime_addition(pool: &PgPool, target_id: i64, node_event_id: i64) -> bool {
    sqlx::query_scalar::<_, Option<i64>>(
        r#"SELECT prev.id
           FROM isahl."zc_id_oper-approve" tgt
           JOIN isahl."zc_id_oper-approve" prev
             ON prev.id = tgt.fk_previous AND prev.deleted_at IS NULL
           JOIN isahl.zc_id_operation_rr_event oe
             ON oe.ref_left = prev.id AND oe.ref_right = $2 AND oe.deleted_at IS NULL
           WHERE tgt.id = $1 AND tgt.fk_previous IS NOT NULL AND tgt.deleted_at IS NULL"#,
    )
    .bind(target_id)
    .bind(node_event_id)
    .fetch_optional(pool)
    .await
    .ok()
    .flatten()
    .is_some()
}

/// 减签核心（HTTP 与其他服务共用；授权由调用方在边界完成）。
pub async fn remove_approver_core(
    pool: &PgPool,
    bus: &Arc<dyn DomainEventBus>,
    instance_id: i64,
    actor_id: i64,
    target_id: i64,
    opinion: &str,
) -> Result<RemoveApproverOutcome, ApiError> {
    super::approve_reject::ensure_instance_exists(pool, instance_id).await?;
    super::approve_reject::assert_pending(pool, instance_id).await?;

    let node_event_id = current_node_event(pool, instance_id)
        .await?
        .ok_or_else(|| ApiError::Validation {
            field: "instance".into(),
            message: "实例未绑定已发布流程节点，无法移除审批人".into(),
        })?;
    let op_id = node_operation_id(pool, node_event_id)
        .await?
        .unwrap_or(node_event_id);
    let node_assign = resolve_node_assign(pool, op_id).await?;
    let mode = node_assign.sign_mode;

    let target_instance = pending_instance_for(pool, node_event_id, target_id)
        .await?
        .ok_or_else(|| ApiError::Validation {
            field: "targetId".into(),
            message: format!("目标账号 {target_id} 在该节点无在途审批实例"),
        })?;

    // 减自身守卫：目标解析到当前操作实例（target 即本实例审批人本人）
    // ⇒ 撤回自己的审批是 withdraw 的语义，不走减签
    if target_instance == instance_id {
        return Err(ApiError::Validation {
            field: "targetId".into(),
            message: "不能移除自身实例：撤回自己的审批请用 withdraw".into(),
        });
    }

    // orSign/vote：仅运行期加签产物可减（撤销超出版本快照的追加）；
    // 发布快照物化实例的移除会动摇竞签/quorum 分母 → 可操作 409。
    if mode != SignMode::AndSign && !is_runtime_addition(pool, target_instance, node_event_id).await
    {
        return Err(ApiError::Conflict(format!(
            "当前节点签署模式为 {}，移除发布快照物化的审批人会动摇{}语义：改用 POST /approval-instances/{}/transfer 改派，或撤回后调整节点签署模式重新发布",
            mode.as_str(),
            if mode == SignMode::Vote { " quorum 分母" } else { "竞签" },
            instance_id
        )));
    }

    // 终态桥（终态不变量守卫内置：目标已终态时 Validation 而非覆写）
    update_lifecycle_status(pool, target_instance, "cancelled", CANCEL_NOTICE, actor_id).await?;
    publish_approval_completed(bus, pool, target_instance, "cancelled", Some("减签移除")).await;

    // 轨迹留痕（与加签同写形；ak_addition 载被移除目标）
    super::add_approver::insert_target_opinion(
        pool,
        instance_id,
        target_id,
        REMOVE_APPROVER_NOTICE,
        opinion,
        actor_id,
    )
    .await?;

    Ok(RemoveApproverOutcome {
        removed_instance_id: target_instance.to_string(),
        node_event_id: Some(node_event_id.to_string()),
        node_mode: mode.as_str().to_string(),
    })
}

/// POST /approval-instances/{id}/remove-approver
pub async fn remove_approver(
    pool: web::Data<PgPool>,
    bus: web::Data<Arc<dyn DomainEventBus>>,
    messaging: web::Data<Arc<dyn MessagingService>>,
    req: HttpRequest,
    path: web::Path<i64>,
    body: web::Json<RemoveApproverBody>,
) -> Result<HttpResponse, ApiError> {
    let instance_id = path.into_inner();
    let user_id = context::require_auth(&req)?;
    // 授权面：专用动作位 remove_approver + approve 集合回落（dedicated-ngac-actions）
    super::require_self_service_action(
        pool.get_ref(),
        user_id,
        "approval_instances",
        instance_id,
        "remove_approver",
    )
    .await?;

    let payload = body.into_inner();
    let opinion = payload.opinion.as_deref().unwrap_or("");
    let outcome = remove_approver_core(
        pool.get_ref(),
        bus.get_ref(),
        instance_id,
        user_id,
        payload.target_id,
        opinion,
    )
    .await?;

    // 通知被移除人（增强投递，失败不阻断）
    let title = notify::instance_title(pool.get_ref(), instance_id)
        .await
        .unwrap_or_else(|| format!("审批实例 #{}", instance_id));
    notify::notify_user(
        messaging.get_ref(),
        payload.target_id,
        "审批减签通知",
        &format!("「{}」已将你从审批人名单移除，无需处理该待办。", title),
    )
    .await;

    Ok(HttpResponse::Ok().json(ApiResponse::success(outcome)))
}

pub fn register(cfg: &mut web::ServiceConfig) {
    cfg.service(
        web::resource("/approval-instances/{id}/remove-approver")
            .route(web::post().to(remove_approver)),
    );
}
