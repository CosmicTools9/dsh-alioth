//! disposition — 风险复核生命周期与站内处置（change `add-cta-investigation-evidence-loop` Task 7）。
//!
//! 语义（design D6 + delta「Risk review and internal disposition lifecycle」）：
//! - **状态机单源**：[`TRANSITIONS`] 声明 `新发现 → 待复核 → 已确认/已排除 → 处置中 →
//!   观察中 → 已闭环`，已确认风险另有 `已失控/已升级` 支路；未声明的迁移一律 409。
//! - **状态只经主状态桥**：状态 code 落 `zc_id_stus-event` 族（`risk-*` 码，行由 ns 种子供给——
//!   状态字典族 2026-12-05 起归 namespace 级；本服务运行期不建行）→ 桥写径唯一 `common::status::upsert_status_tx`。
//!   字典行未供给 ⇒ 迁移 **fail-closed**（409 + 显式原因），绝不伪造状态推进。
//! - **理由强制**：已排除 / 已闭环 / 已失控 / 已升级 MUST 带非空理由（delta
//!   「Decision reasons are mandatory」）；操作者与时间由身份上下文与 `NOW()` 决定。
//! - **处置 = 站内任务**：`zc_id_task-commission`（`DT-` 码 + 静态坐标分区）记录措施、
//!   责任人（`fk_subject`）、期限（`qk_period` = `zc_id_scal-date` 标量 + timeline 原文）、
//!   复查与结果；**无任何外部执行调用**（不冻结/不拦截）。
//! - **失控/升级 ⇒ 线索与选材草稿入口**：迁移响应显式给出 `leadEligible` /
//!   `selectionDraftEligible`，但不自动创建线索或结论（不生成法律结论）。

use common::status;
use common::AliothError;
use serde::{Deserialize, Serialize};
use sqlx::PgPool;

use crate::repositories::{self, DictTable};
use crate::services::{RESOURCE_DISPOSITION_TASKS, RESOURCE_RISK_FINDINGS};

/// 风险生命周期状态码（`zc_id_stus-event` 族；行由 ns 种子供给，namespace 级）。
pub const RISK_NEW: &str = "risk-new";
pub const RISK_PENDING_REVIEW: &str = "risk-pending-review";
pub const RISK_CONFIRMED: &str = "risk-confirmed";
pub const RISK_DISMISSED: &str = "risk-dismissed";
pub const RISK_CONTROLLING: &str = "risk-controlling";
pub const RISK_MONITORING: &str = "risk-monitoring";
pub const RISK_CLOSED: &str = "risk-closed";
pub const RISK_LOST_CONTROL: &str = "risk-lost-control";
pub const RISK_ESCALATED: &str = "risk-escalated";

/// 状态迁移表（单源；未列出的源状态 = 终态/非法起点）。
const TRANSITIONS: &[(&str, &[&str])] = &[
    (RISK_NEW, &[RISK_PENDING_REVIEW]),
    (RISK_PENDING_REVIEW, &[RISK_CONFIRMED, RISK_DISMISSED]),
    (
        RISK_CONFIRMED,
        &[RISK_CONTROLLING, RISK_LOST_CONTROL, RISK_ESCALATED],
    ),
    (RISK_CONTROLLING, &[RISK_MONITORING]),
    (RISK_MONITORING, &[RISK_CLOSED]),
    (RISK_LOST_CONTROL, &[RISK_ESCALATED, RISK_CLOSED]),
    (RISK_ESCALATED, &[RISK_CONTROLLING, RISK_CLOSED]),
    (RISK_DISMISSED, &[]),
    (RISK_CLOSED, &[]),
];

/// 全部已声明状态（目录/校验用）。
pub fn all_states() -> Vec<&'static str> {
    TRANSITIONS.iter().map(|(from, _)| *from).collect()
}

/// 某状态的合法后继（未声明状态 ⇒ 空集）。
pub fn allowed_next(from: &str) -> &'static [&'static str] {
    TRANSITIONS
        .iter()
        .find(|(state, _)| *state == from)
        .map(|(_, next)| *next)
        .unwrap_or(&[])
}

/// 理由强制状态（delta：排除/失控/升级/闭环 MUST 记录理由）。
pub fn reason_required(to: &str) -> bool {
    matches!(
        to,
        RISK_DISMISSED | RISK_CLOSED | RISK_LOST_CONTROL | RISK_ESCALATED
    )
}

/// 迁移后是否开放线索与选材草稿入口（失控/升级）。
pub fn opens_evidence_work(state: &str) -> bool {
    matches!(state, RISK_LOST_CONTROL | RISK_ESCALATED)
}

/// 状态机校验（纯函数；未声明迁移 ⇒ 409，附允许后继）。
pub fn validate_transition(from: &str, to: &str) -> Result<(), AliothError> {
    let next = allowed_next(from);
    if next.contains(&to) {
        return Ok(());
    }
    Err(AliothError::Conflict(format!(
        "非法风险状态迁移 {from} → {to}（允许：{}）",
        if next.is_empty() {
            "无（终态）".to_string()
        } else {
            next.join(" / ")
        }
    )))
}

// ── DTO ─────────────────────────────────────────────────────────────────────

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TransitionRequest {
    pub to_status: Option<String>,
    #[serde(default)]
    pub reason: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RiskTransitionDto {
    #[serde(with = "common::serde_zuid")]
    pub finding_id: i64,
    pub from_status: String,
    pub to_status: String,
    pub reason: String,
    pub actor: String,
    pub at: String,
    pub allowed_next: Vec<&'static str>,
    /// 失控/升级 ⇒ 可创建线索与选材草稿（显式动作，不自动生成）。
    pub lead_eligible: bool,
    pub selection_draft_eligible: bool,
    /// 显式降级（状态字典/任务状态族未供给等）。
    pub degrade: Vec<String>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CreateDispositionRequest {
    /// 措施（必填）。
    pub measure: Option<String>,
    /// 责任人（`zc_id_subjects` 主体 id；string 承载）。
    #[serde(with = "common::serde_zuid::opt", default)]
    pub owner: Option<i64>,
    /// 期限（RFC3339 或 `YYYY-MM-DD`）。
    pub due_at: Option<String>,
    /// 复查时间（可选）。
    pub follow_up_at: Option<String>,
    /// 优先级（`lk_priority` 字典 id，可选）。
    #[serde(with = "common::serde_zuid::opt", default)]
    pub priority: Option<i64>,
    /// 措施明细（可选，人读）。
    pub detail: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DispositionDto {
    #[serde(with = "common::serde_zuid")]
    pub id: i64,
    pub code: String,
    #[serde(with = "common::serde_zuid")]
    pub risk_finding_id: i64,
    pub measure: String,
    #[serde(
        with = "common::serde_zuid::opt",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub owner: Option<i64>,
    pub due_at: Option<String>,
    pub follow_up_at: Option<String>,
    /// 任务状态码（`zc_id_stus-task` 族；行未供给 ⇒ `task-pending` + `statusResolved=false`）。
    pub status: String,
    pub status_resolved: bool,
    pub created_at: String,
    pub degrade: Vec<String>,
}

// ── 读径 ────────────────────────────────────────────────────────────────────

/// 风险发现行（`RF-` 码 + 可见集；404 语义由调用方统一）。
pub(crate) async fn load_finding(
    pool: &PgPool,
    finding_id: i64,
    visible: Option<&[i64]>,
) -> Result<Option<crate::models::RiskFinding>, AliothError> {
    repositories::risk_finding_by_id(pool, finding_id, visible).await
}

/// 当前状态码（`zc_id_stus-event` 族主状态桥；无桥 ⇒ `None`）。
pub(crate) async fn current_risk_status(
    pool: &PgPool,
    finding_id: i64,
) -> Result<Option<String>, AliothError> {
    let map = repositories::risk_finding_status_codes(pool, &[finding_id]).await?;
    Ok(map
        .get(&finding_id)
        .cloned()
        .filter(|s| !s.trim().is_empty()))
}

/// 状态字典行 id；未供给 ⇒ `None`（调用方 fail-closed 并披露）。
async fn risk_status_id(pool: &PgPool, code: &str) -> Result<Option<i64>, AliothError> {
    repositories::dict_id_by_code(pool, DictTable::RiskStatus, code).await
}

// ── 迁移 ────────────────────────────────────────────────────────────────────

/// `POST /risk-findings/{id}/transitions`：声明状态机 → 主状态桥 + timeline 事件追加。
#[allow(clippy::too_many_arguments)]
pub async fn transition_risk(
    pool: &PgPool,
    user_id: i64,
    username: &str,
    standalone: bool,
    finding_id: i64,
    req: TransitionRequest,
) -> Result<RiskTransitionDto, AliothError> {
    let to = req
        .to_status
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| AliothError::BadRequest("缺少 toStatus（目标状态码）".into()))?;
    if !all_states().contains(&to) {
        return Err(AliothError::BadRequest(format!(
            "未知风险状态码 {to}（允许：{}）",
            all_states().join(" / ")
        )));
    }
    let reason = req.reason.as_deref().map(str::trim).unwrap_or_default();
    if reason_required(to) && reason.is_empty() {
        return Err(AliothError::BadRequest(format!(
            "状态 {to} 必须记录理由（排除/失控/升级/闭环的决策依据）"
        )));
    }

    let visible =
        common::ngac_org::resolve_visible_ids(pool, user_id, RESOURCE_RISK_FINDINGS, "read")
            .await?
            .visible_ids;
    let finding = load_finding(pool, finding_id, visible.as_deref())
        .await?
        .ok_or_else(|| {
            AliothError::NotFound(format!("{RESOURCE_RISK_FINDINGS} {finding_id} 不存在"))
        })?;

    // 授权实际写集（先授权，再产生状态）。
    common::permissions::require_resource_access_with_mode(
        pool,
        user_id,
        RESOURCE_RISK_FINDINGS,
        finding_id,
        "update",
        standalone,
    )
    .await?;

    let from = current_risk_status(pool, finding_id)
        .await?
        .unwrap_or_else(|| RISK_NEW.to_string());
    validate_transition(&from, to)?;

    // 主状态桥判定（字典行由 ns 种子供给；未供给 ⇒ fail-closed，不伪造推进）。
    let status_id = risk_status_id(pool, to).await?.ok_or_else(|| {
        AliothError::Conflict(format!(
            "状态字典 zc_id_stus-event 未供给 {to} 行（ns 种子缺失）⇒ 迁移停止；\
             运行期不建字典行，须由 ns 种子补齐"
        ))
    })?;

    let at = chrono::Utc::now();
    let actor = format!("user:{user_id}:{username}");
    let event = serde_json::json!({
        "event": "transition",
        "from": from,
        "to": to,
        "reason": reason,
        "actor": actor,
        "at": at.to_rfc3339(),
    });

    let mut tx = pool.begin().await.map_err(AliothError::from)?;
    // timeline 事件追加（对象形态；不满足 canonical 数组判据 ⇒ 风险行不进交易读径）。
    sqlx::query(
        r#"UPDATE isahl."zc_id_even-issue"
              SET timeline = jsonb_set(
                      COALESCE(timeline, '{}'::jsonb),
                      '{transitions}',
                      COALESCE(timeline->'transitions', '[]'::jsonb) || $2::jsonb,
                      true),
                  updated_at = NOW(), updated_by_id = $3
            WHERE id = $1 AND deleted_at IS NULL AND code LIKE 'RF-%'"#,
    )
    .bind(finding_id)
    .bind(serde_json::Value::Array(vec![event]))
    .bind(user_id)
    .execute(&mut *tx)
    .await
    .map_err(AliothError::from_sqlx)?;
    repositories::write_risk_status_bridge_tx(&mut tx, finding_id, status_id, user_id).await?;
    tx.commit().await.map_err(AliothError::from)?;

    let _ = finding;
    Ok(RiskTransitionDto {
        finding_id,
        from_status: from,
        to_status: to.to_string(),
        reason: reason.to_string(),
        actor,
        at: at.to_rfc3339(),
        allowed_next: allowed_next(to).to_vec(),
        lead_eligible: opens_evidence_work(to),
        selection_draft_eligible: opens_evidence_work(to),
        degrade: Vec::new(),
    })
}

// ── 处置任务 ────────────────────────────────────────────────────────────────

/// `POST /risk-findings/{id}/dispositions`：建站内处置任务；已确认风险同事务进处置中。
#[allow(clippy::too_many_arguments)]
pub async fn create_disposition(
    pool: &PgPool,
    user_id: i64,
    standalone: bool,
    finding_id: i64,
    req: CreateDispositionRequest,
) -> Result<DispositionDto, AliothError> {
    let measure = req
        .measure
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| AliothError::BadRequest("缺少 measure（处置措施）".into()))?;
    let owner = req.owner.ok_or_else(|| {
        AliothError::BadRequest("缺少 owner（责任人主体 id；处置任务必须指定责任人）".into())
    })?;
    let due_at = req
        .due_at
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| AliothError::BadRequest("缺少 dueAt（处置任务期限）".into()))?;
    let due_date = common::scalar::parse_date_time(due_at)
        .map_err(|e| AliothError::BadRequest(format!("非法 dueAt：{e}")))?
        .0
        .date_naive()
        .to_string();

    let visible =
        common::ngac_org::resolve_visible_ids(pool, user_id, RESOURCE_RISK_FINDINGS, "read")
            .await?
            .visible_ids;
    let finding = load_finding(pool, finding_id, visible.as_deref())
        .await?
        .ok_or_else(|| {
            AliothError::NotFound(format!("{RESOURCE_RISK_FINDINGS} {finding_id} 不存在"))
        })?;

    common::permissions::require_resource_access_with_mode(
        pool,
        user_id,
        RESOURCE_RISK_FINDINGS,
        finding_id,
        "update",
        standalone,
    )
    .await?;
    common::permissions::require_resource_access_with_mode(
        pool,
        user_id,
        RESOURCE_DISPOSITION_TASKS,
        0,
        "create",
        standalone,
    )
    .await?;

    let current = current_risk_status(pool, finding_id)
        .await?
        .unwrap_or_else(|| RISK_NEW.to_string());
    let mut degrade: Vec<String> = Vec::new();
    // 处置只对已确认风险开放（未确认/已排除/已闭环 ⇒ 409）。
    match current.as_str() {
        RISK_CONFIRMED => {
            let status_id = risk_status_id(pool, RISK_CONTROLLING)
                .await?
                .ok_or_else(|| {
                    AliothError::Conflict(format!(
                        "状态字典 zc_id_stus-event 未供给 {RISK_CONTROLLING} 行（ns 种子缺失）⇒ \
                     处置任务停止（处置必须伴随状态推进）"
                    ))
                })?;
            let mut tx = pool.begin().await.map_err(AliothError::from)?;
            repositories::write_risk_status_bridge_tx(&mut tx, finding_id, status_id, user_id)
                .await?;
            repositories::append_risk_transition_tx(
                &mut tx,
                finding_id,
                &current,
                RISK_CONTROLLING,
                reason_or_default(req.detail.as_deref(), "创建处置任务"),
                user_id,
            )
            .await?;
            tx.commit().await.map_err(AliothError::from)?;
        }
        RISK_CONTROLLING | RISK_MONITORING => {
            degrade.push(format!(
                "风险已在 {current} 状态：本动作只追加处置任务，不重复推进状态"
            ));
        }
        RISK_LOST_CONTROL | RISK_ESCALATED => {
            return Err(AliothError::Conflict(format!(
                "风险处于 {current}：须先经状态机回到处置中（{RISK_CONTROLLING}）再建处置任务"
            )));
        }
        other => {
            return Err(AliothError::Conflict(format!(
                "风险当前状态 {other} 不允许处置（须先确认为 {RISK_CONFIRMED}）"
            )));
        }
    }

    // 任务状态族（`zc_id_stus-task`）行由 ns 种子供给；未供给 ⇒ 状态显式未解析。
    let task_status_code = "TASK-PENDING";
    let task_status_id =
        repositories::dict_id_by_code(pool, DictTable::TaskStatus, task_status_code).await?;
    if task_status_id.is_none() {
        degrade.push(format!(
            "任务状态字典 zc_id_stus-task 未供给 {task_status_code} 行 ⇒ 任务状态桥跳过（显式降级）"
        ));
    }

    let follow_up_at = req
        .follow_up_at
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let timeline = serde_json::json!({
        "kind": "disposition-task",
        "riskFindingId": finding_id.to_string(),
        "measure": measure,
        "detail": req.detail,
        "dueAt": due_at,
        "followUpAt": follow_up_at,
        "status": task_status_code,
        "statusResolved": task_status_id.is_some(),
        "result": serde_json::Value::Null,
        "reviewNotes": [],
        "createdBy": format!("user:{user_id}"),
    });

    let mut tx = pool.begin().await.map_err(AliothError::from)?;
    let (dk_scene, dk_factor, dk_function) =
        ontology_binding::resolve_conn(&mut tx, crate::repositories::DISPOSITION_COORD)
            .await
            .map_err(AliothError::from)?;
    let period_id = common::scalar::ScalarService::new(pool.clone())
        .find_or_create_date_tx(&mut tx, &due_date)
        .await?;
    let id: i64 = sqlx::query_scalar("SELECT isahl.gen_next_zuid()")
        .fetch_one(&mut *tx)
        .await
        .map_err(AliothError::from_sqlx)?;
    let code = format!("DT-{id}");
    sqlx::query(
        r#"INSERT INTO isahl."zc_id_task-commission"
               (id, code, notice, comments, fk_subject, fk_parent, qk_period, lk_priority,
                timeline, dk_scene, dk_factor, dk_function, created_by_id)
           VALUES ($1, $2, $3, NULL, $4, $5, $6, $7, $8, $9, $10, $11, $12)"#,
    )
    .bind(id)
    .bind(&code)
    .bind(measure)
    .bind(owner)
    .bind(finding_id)
    .bind(period_id)
    .bind(req.priority)
    .bind(&timeline)
    .bind(dk_scene)
    .bind(dk_factor)
    .bind(dk_function)
    .bind(user_id)
    .execute(&mut *tx)
    .await
    .map_err(AliothError::from_sqlx)?;
    if let Some(status_id) = task_status_id {
        status::upsert_status_tx(&mut tx, id, status_id, user_id).await?;
    }
    tx.commit().await.map_err(AliothError::from)?;

    let _ = finding;
    let _ = common::ngac_grants::ensure_resource_oa(
        pool,
        &common::ngac_grants::ResourceOaSpec {
            o_name: format!("{RESOURCE_DISPOSITION_TASKS}-{id}"),
            resource_type: RESOURCE_DISPOSITION_TASKS,
            resource_id: id,
            resource_identifier: Some(&code),
            created_by: Some(user_id),
            policy_class_name: None,
        },
    )
    .await;

    Ok(DispositionDto {
        id,
        code,
        risk_finding_id: finding_id,
        measure: measure.to_string(),
        owner: Some(owner),
        due_at: Some(due_at.to_string()),
        follow_up_at,
        status: task_status_code.to_string(),
        status_resolved: task_status_id.is_some(),
        created_at: chrono::Utc::now().to_rfc3339(),
        degrade,
    })
}

fn reason_or_default(detail: Option<&str>, default: &str) -> String {
    detail
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(default)
        .to_string()
}

/// `GET /risk-findings/{id}/dispositions`：可见处置任务（`DT-` 码 + 三态可见集）。
pub async fn list_dispositions(
    pool: &PgPool,
    user_id: i64,
    finding_id: i64,
) -> Result<Vec<DispositionDto>, AliothError> {
    let visible =
        common::ngac_org::resolve_visible_ids(pool, user_id, RESOURCE_DISPOSITION_TASKS, "read")
            .await?
            .visible_ids;
    let finding_visible =
        common::ngac_org::resolve_visible_ids(pool, user_id, RESOURCE_RISK_FINDINGS, "read")
            .await?
            .visible_ids;
    if load_finding(pool, finding_id, finding_visible.as_deref())
        .await?
        .is_none()
    {
        return Err(AliothError::NotFound(format!(
            "{RESOURCE_RISK_FINDINGS} {finding_id} 不存在"
        )));
    }
    let rows = repositories::disposition_task_rows(pool, visible.as_deref(), finding_id).await?;
    let mut items = Vec::with_capacity(rows.len());
    for row in rows {
        let timeline = row.timeline.clone().unwrap_or(serde_json::Value::Null);
        items.push(DispositionDto {
            id: row.id,
            code: row.code.clone().unwrap_or_default(),
            risk_finding_id: finding_id,
            measure: row.name.clone().unwrap_or_default(),
            owner: row.owner,
            due_at: timeline
                .get("dueAt")
                .and_then(|v| v.as_str())
                .map(str::to_string),
            follow_up_at: timeline
                .get("followUpAt")
                .and_then(|v| v.as_str())
                .map(str::to_string),
            status: timeline
                .get("status")
                .and_then(|v| v.as_str())
                .unwrap_or("TASK-PENDING")
                .to_string(),
            status_resolved: timeline
                .get("statusResolved")
                .and_then(|v| v.as_bool())
                .unwrap_or(false),
            created_at: row.created_at.to_rfc3339(),
            degrade: Vec::new(),
        });
    }
    Ok(items)
}
