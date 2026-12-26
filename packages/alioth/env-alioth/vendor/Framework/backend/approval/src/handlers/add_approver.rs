//! 运行期追加审批人 —— `POST /approval-instances/{id}/add-approver`
//!
//! 语义（`openspec/specs/approval-engine` :: runtime-add-approver）：在**实例所在节点**
//! 为指定用户创建一名必须审批的兄弟实例 ⇒ 会签门控（`advance::advance_flow` 的
//! `AndSign` 臂）自然等待其终态后才推进。
//!
//! ## 与既有动作的边界（勿混用）
//! - `POST /approval-instances/{id}/cc` = **抄送**（只落 `ak_addition` 意见行 + 通知，不改审批人集合）；
//! - `POST /approval-instances/{id}/transfer` = 改派当前实例审批人；
//! - 本端点 = 向在途节点**追加必须审批人**（SHDQ `budgets/{id}/add-approver` 的等价能力）。
//!
//! ## 仅 andSign 受理
//! `orSign` 首个通过即取消兄弟、`vote` 的 quorum 分母取自发布快照（`node_assign.assignees`）
//! ⇒ 该两类节点上运行期追加无法构成「必须通过」语义，返回可操作 409（改用 transfer）。
//!
//! ## 单源
//! 实例创建复用 [`crate::advance::create_approval_instances`]（实体桥/模板桥/发起人/坐标/委托
//! 转派同一实现），轨迹复用 `zc_id_deta-opinion` 写形（与 cc/transfer 同构），不自造实例或审计面。

use actix_web::{web, HttpRequest, HttpResponse};
use common::context;
use common::error::AliothError as ApiError;
use common::messaging::MessagingService;
use common::permissions::require_row_or_collection_access;
use common::ApiResponse;
use serde::Deserialize;
use sqlx::PgPool;
use std::sync::Arc;

use super::notify;
use crate::advance::{self, AdvanceCtx};
use crate::node_meta::{resolve_node_assign, SignMode};

/// 轨迹 notice（MUST NOT 复用抄送的 `审批加签`，避免历史行语义被改写）
pub const ADD_APPROVER_NOTICE: &str = "审批加签人";

#[derive(Debug, Deserialize)]
pub struct AddApproverBody {
    #[serde(with = "common::serde_zuid")]
    pub target_id: i64,
    pub opinion: Option<String>,
}

#[derive(Debug, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AddApproverOutcome {
    /// 新建（或命中的既有在途）实例 id
    pub instance_id: String,
    /// false = 幂等命中（该目标在本节点已有在途实例）
    pub created: bool,
    /// 节点事件 id（`option`，无绑定流程时为空）
    pub node_event_id: Option<String>,
    /// 节点签署模式（`and_sign`）
    pub node_mode: String,
}

/// 解析实例所在节点事件 id（与 `advance_flow` 同一查询：仅取绑定了流程的节点事件）。
pub(crate) async fn current_node_event(
    pool: &PgPool,
    instance_id: i64,
) -> Result<Option<i64>, ApiError> {
    sqlx::query_scalar::<_, i64>(
        r#"SELECT oe.ref_right
           FROM isahl."zc_id_oper-approve" oa
           JOIN isahl.zc_id_operation_rr_event oe
             ON oe.ref_left = oa.id AND oe.deleted_at IS NULL
           JOIN isahl."zc_id_even-approve" ea
             ON ea.id = oe.ref_right AND ea.deleted_at IS NULL
           WHERE oa.id = $1 AND oa.deleted_at IS NULL
             AND EXISTS (
                 SELECT 1 FROM isahl.zc_id_operation_rr_event oe3
                 JOIN isahl.zc_id_process_rr_operation rro3
                   ON rro3.ref_right = oe3.ref_left AND rro3.deleted_at IS NULL
                 WHERE oe3.ref_right = oe.ref_right AND oe3.deleted_at IS NULL
             )
           ORDER BY oe.created_at LIMIT 1"#,
    )
    .bind(instance_id)
    .fetch_optional(pool)
    .await
    .map_err(|e| ApiError::Database(e.to_string()))
}

/// 节点事件 → 操作节点行 id（与 `advance_flow` 同形：排除模板行 `tpl_id IS NOT NULL`）。
pub(crate) async fn node_operation_id(
    pool: &PgPool,
    node_event_id: i64,
) -> Result<Option<i64>, ApiError> {
    sqlx::query_scalar::<_, i64>(
        r#"SELECT oe.ref_left FROM isahl.zc_id_operation_rr_event oe
           JOIN isahl.zc_id_operation o ON o.id = oe.ref_left AND o.tpl_id IS NULL
           WHERE oe.ref_right = $1 AND oe.deleted_at IS NULL
           ORDER BY oe.created_at LIMIT 1"#,
    )
    .bind(node_event_id)
    .fetch_optional(pool)
    .await
    .map_err(|e| ApiError::Database(e.to_string()))
}

/// 同节点该目标的在途实例（幂等命中）；无 → None。
pub(crate) async fn pending_instance_for(
    pool: &PgPool,
    node_event_id: i64,
    target_id: i64,
) -> Result<Option<i64>, ApiError> {
    sqlx::query_scalar::<_, i64>(
        r#"SELECT oa.id FROM isahl."zc_id_oper-approve" oa
           JOIN isahl.zc_id_operation_rr_event oe
             ON oe.ref_left = oa.id AND oe.deleted_at IS NULL
           WHERE oe.ref_right = $1 AND oa.fk_operator = $2 AND oa.deleted_at IS NULL
             AND NOT EXISTS (
                 SELECT 1 FROM isahl."zc_id_lifecycle_r_primary-status" ls
                 JOIN isahl."zc_id_stus-approve" s ON s.id = ls.ref_right
                 WHERE ls.ref_left = oa.id AND ls.deleted_at IS NULL
                   AND s.code IN ('approved','rejected','withdrawn','cancelled','abstained')
             )
           ORDER BY oa.id DESC LIMIT 1"#,
    )
    .bind(node_event_id)
    .bind(target_id)
    .fetch_optional(pool)
    .await
    .map_err(|e| ApiError::Database(e.to_string()))
}

/// 目标账号必须存在且启用（禁向不存在/停用账号派发必须审批人）。
async fn assert_active_user(pool: &PgPool, target_id: i64) -> Result<(), ApiError> {
    let exists: Option<i64> = sqlx::query_scalar(
        r#"SELECT id FROM isahl_auth.auth_users WHERE id = $1 AND is_active = TRUE"#,
    )
    .bind(target_id)
    .fetch_optional(pool)
    .await
    .map_err(|e| ApiError::Database(e.to_string()))?;
    if exists.is_none() {
        return Err(ApiError::Validation {
            field: "targetId".into(),
            message: format!("目标账号 {target_id} 不存在或已停用"),
        });
    }
    Ok(())
}

/// 追加轨迹（`zc_id_deta-opinion`，与 cc/transfer 同写形；`ak_addition` 载动作目标）。
/// 加签/减签共用（notice 区分语义；减签见 `remove_approver`）。
pub(crate) async fn insert_target_opinion(
    pool: &PgPool,
    instance_id: i64,
    target_id: i64,
    notice: &str,
    opinion: &str,
    user_id: i64,
) -> Result<(), ApiError> {
    let date_anchor = super::approve_reject::today_date_anchor(pool).await?;
    let (dk_scene, dk_factor, dk_function) =
        crate::dk::resolve_ontology_coords_pool(pool, crate::dk::DkEntity::JcFtaNc)
            .await
            .map_err(|e| ApiError::Database(e.to_string()))?;
    sqlx::query(
        r#"INSERT INTO isahl."zc_id_deta-opinion"
           (id, notice, opinion, fk_list, fk_biller, ak_addition, qk_date, created_at, dk_scene, dk_factor, dk_function)
           VALUES (isahl.gen_next_zuid(), $1, $2, $3, $4, $5, $6, NOW(), $7, $8, $9)"#,
    )
    .bind(notice)
    .bind(opinion)
    .bind(instance_id)
    .bind(user_id)
    .bind(vec![target_id])
    .bind(date_anchor)
    .bind(dk_scene)
    .bind(dk_factor)
    .bind(dk_function)
    .execute(pool)
    .await
    .map_err(|e| ApiError::Database(e.to_string()))?;
    Ok(())
}

/// 追加审批人核心（HTTP 与本仓其他服务共用；授权由调用方在边界完成）。
pub async fn add_approver_core(
    pool: &PgPool,
    instance_id: i64,
    actor_id: i64,
    target_id: i64,
    opinion: &str,
) -> Result<AddApproverOutcome, ApiError> {
    super::approve_reject::ensure_instance_exists(pool, instance_id).await?;
    super::approve_reject::assert_pending(pool, instance_id).await?;
    assert_active_user(pool, target_id).await?;

    let node_event_id = current_node_event(pool, instance_id)
        .await?
        .ok_or_else(|| ApiError::Validation {
            field: "instance".into(),
            message: "实例未绑定已发布流程节点，无法追加审批人".into(),
        })?;
    let op_id = node_operation_id(pool, node_event_id)
        .await?
        .unwrap_or(node_event_id);
    let node_assign = resolve_node_assign(pool, op_id).await?;
    let mode = node_assign.sign_mode;
    if mode != SignMode::AndSign {
        return Err(ApiError::Conflict(format!(
            "当前节点签署模式为 {}，运行期追加无法构成「必须通过」语义：改用 POST /approval-instances/{}/transfer 改派，或把节点改为会签（andSign）后重新发布",
            mode.as_str(),
            instance_id
        )));
    }

    // 幂等：同节点同目标已有在途实例 ⇒ 直接返回
    if let Some(existing) = pending_instance_for(pool, node_event_id, target_id).await? {
        return Ok(AddApproverOutcome {
            instance_id: existing.to_string(),
            created: false,
            node_event_id: Some(node_event_id.to_string()),
            node_mode: mode.as_str().to_string(),
        });
    }

    // 源实例上下文（发起人 / comments / 实体桥）——与 advance 同源解析
    let source: Option<(Option<i64>, Option<String>)> = sqlx::query_as(
        r#"SELECT fk_subject, comments FROM isahl."zc_id_oper-approve"
           WHERE id = $1 AND deleted_at IS NULL"#,
    )
    .bind(instance_id)
    .fetch_optional(pool)
    .await
    .map_err(|e| ApiError::Database(e.to_string()))?;
    let (initiator, comments) = source.unwrap_or((None, None));
    let entity = advance::resolve_entity_ref(pool, instance_id).await?;
    let actx = AdvanceCtx {
        initiator: initiator.unwrap_or(actor_id),
        trigger: actor_id,
        prev_instance: Some(instance_id),
        comments: comments.as_deref(),
        entity,
        bus: None,
    };

    let created =
        advance::create_approval_instances(pool, op_id, "", &actx, Some(&[target_id])).await?;
    let new_instance = created
        .first()
        .copied()
        .ok_or_else(|| ApiError::Internal("追加审批人未创建实例（节点解析为空）".to_string()))?;

    insert_target_opinion(
        pool,
        instance_id,
        target_id,
        ADD_APPROVER_NOTICE,
        opinion,
        actor_id,
    )
    .await?;

    Ok(AddApproverOutcome {
        instance_id: new_instance.to_string(),
        created: true,
        node_event_id: Some(node_event_id.to_string()),
        node_mode: mode.as_str().to_string(),
    })
}

/// POST /approval-instances/{id}/add-approver
pub async fn add_approver(
    pool: web::Data<PgPool>,
    messaging: web::Data<Arc<dyn MessagingService>>,
    req: HttpRequest,
    path: web::Path<i64>,
    body: web::Json<AddApproverBody>,
) -> Result<HttpResponse, ApiError> {
    let instance_id = path.into_inner();
    let user_id = context::require_auth(&req)?;
    // 授权面与 approve/reject 同源同动作：资源名取注册形（下划线），并保留
    // 集合级回落（普通审批人持集合 approver 权、实例行级 OA 仅关联创建者）
    require_row_or_collection_access(
        pool.get_ref(),
        user_id,
        "approval_instances",
        instance_id,
        "approve",
    )
    .await?;

    let payload = body.into_inner();
    let opinion = payload.opinion.as_deref().unwrap_or("");
    let outcome = add_approver_core(
        pool.get_ref(),
        instance_id,
        user_id,
        payload.target_id,
        opinion,
    )
    .await?;

    if outcome.created {
        let title = notify::instance_title(pool.get_ref(), instance_id)
            .await
            .unwrap_or_else(|| format!("审批实例 #{}", instance_id));
        notify::notify_user(
            messaging.get_ref(),
            payload.target_id,
            "审批加签审批人",
            &format!("「{}」已追加你为审批人，请及时处理。", title),
        )
        .await;
    }

    Ok(HttpResponse::Ok().json(ApiResponse::success(outcome)))
}

pub fn register(cfg: &mut web::ServiceConfig) {
    cfg.service(
        web::resource("/approval-instances/{id}/add-approver").route(web::post().to(add_approver)),
    );
}
