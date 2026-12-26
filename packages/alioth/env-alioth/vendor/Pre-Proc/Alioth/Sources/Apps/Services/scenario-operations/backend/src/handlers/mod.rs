//! scenario-operations HTTP handlers（scope `/service/scenario-operations`）。

pub mod extra;
pub mod scenario_audit;
pub mod scenario_control;
pub mod scenario_guidance;
use actix_web::{web, HttpRequest, HttpResponse};
use alioth_service_measurement::evaluation::repository as effect_repository;
use alioth_service_measurement::evaluation::{
    decimal_from_json, effect_spec, opt_decimal_from_json, validate_unit, EffectSpec,
    EvaluationError,
};
use chrono::{DateTime, Utc};
use common::{AliothError, ApiResponse};
use crud::handler::{crud_get, crud_list, parse_visible_ids, register_created_resource_ngac};
use crud::{AliothRepository, Identifiable};
use rust_decimal::Decimal;
use sqlx::PgPool;

use crate::events::{self, EventHub};
use crate::governance;
use crate::models::*;
use crate::quantity;
use crate::repositories::{self, read_entity, ScenarioSnapshotRepository};
use crate::{domains, loop_eval, replay};

fn user_of(req: &HttpRequest) -> Result<i64, AliothError> {
    crud::handler::extract_user_id(req)
        .ok_or_else(|| AliothError::Unauthorized("Authentication required".into()))
}

/// 创建 handler 生成器：仓库写径 + 领域事件（提交成功后发布）。
macro_rules! create_handler {
    ($name:ident, $create:ty, $repo:ty, $entity:literal) => {
        async fn $name(
            pool: web::Data<PgPool>,
            req: HttpRequest,
            body: web::Json<serde_json::Value>,
            hub: web::Data<EventHub>,
        ) -> Result<HttpResponse, AliothError> {
            let user_id = user_of(&req)?;
            let dto: $create = serde_json::from_value(body.into_inner())
                .map_err(|e| AliothError::BadRequest(format!("请求 DTO 非法：{e}")))?;
            let repo = <$repo>::from(pool.get_ref().clone());
            let item = repo.create(dto, user_id).await?;
            hub.emit(
                pool.get_ref(),
                $entity,
                "created",
                item.id(),
                item.scenario_scope().as_deref(),
                user_id,
                Some(&format!("{}:created:{}", $entity, item.id())),
                serde_json::json!({}),
            )
            .await?;
            Ok(HttpResponse::Created().json(item))
        }
    };
}

create_handler!(
    create_scenario,
    CreateScenarioRequest,
    repositories::ScenarioRepository,
    "scenario"
);
create_handler!(
    create_target,
    CreateTargetRequest,
    repositories::TargetRepository,
    "target"
);
create_handler!(
    create_scenario_event,
    CreateScenarioEventRequest,
    repositories::ScenarioEventRepository,
    "scenario-event"
);
/// 创建侦察任务：通用写径 + 初始主状态桥（`zc_id_stus-task`）。
async fn create_recon_task(
    pool: web::Data<PgPool>,
    req: HttpRequest,
    body: web::Json<serde_json::Value>,
    hub: web::Data<EventHub>,
) -> Result<HttpResponse, AliothError> {
    let user_id = user_of(&req)?;
    let dto: CreateReconTaskRequest = serde_json::from_value(body.into_inner())
        .map_err(|e| AliothError::BadRequest(format!("请求 DTO 非法：{e}")))?;
    let repo = repositories::ReconTaskRepository::from(pool.get_ref().clone());
    let item = repo.create(dto, user_id).await?;
    hub.emit(
        pool.get_ref(),
        "recon-task",
        "created",
        item.id(),
        item.scenario_scope().as_deref(),
        user_id,
        Some(&format!("recon-task:created:{}", item.id())),
        serde_json::json!({}),
    )
    .await?;
    Ok(HttpResponse::Created().json(item))
}
/// 创建任务：在通用写径前强制 `notice` 录入规则（人可读摘要，非编号）。
async fn create_mission(
    pool: web::Data<PgPool>,
    req: HttpRequest,
    body: web::Json<serde_json::Value>,
    hub: web::Data<EventHub>,
) -> Result<HttpResponse, AliothError> {
    let user_id = user_of(&req)?;
    let mut dto: CreateMissionRequest = serde_json::from_value(body.into_inner())
        .map_err(|e| AliothError::BadRequest(format!("请求 DTO 非法：{e}")))?;
    dto.notice = Some(governance::validate_mission_notice(
        dto.notice.as_deref(),
        dto.code.as_deref(),
    )?);
    let repo = repositories::MissionRepository::from(pool.get_ref().clone());
    let item = repo.create(dto, user_id).await?;
    // NGAC 行级锚点挂到 `missions` 集合 OA 之下：集合 OA 既有授权矩阵
    // （read → operator/employee/user/auditor；create/update/delete → operator/employee）
    // 经 OA 祖先闭包覆盖新行；不在业务创建路径物化行级 association（创建者授权由派生层单源）。
    register_created_resource_ngac::<Mission>(pool.get_ref(), item.id, user_id).await;
    repositories::attach_mission_to_collection_scope(pool.get_ref(), item.id).await?;
    hub.emit(
        pool.get_ref(),
        "mission",
        "created",
        item.id(),
        item.scenario_scope().as_deref(),
        user_id,
        Some(&format!("mission:created:{}", item.id())),
        serde_json::json!({}),
    )
    .await?;
    Ok(HttpResponse::Created().json(item))
}

// ── 情报产品（含来源，无来源 = 显式异常） ───────────────────────────────────

async fn create_intel_product(
    pool: web::Data<PgPool>,
    req: HttpRequest,
    body: web::Json<CreateIntelProductRequest>,
    hub: web::Data<EventHub>,
) -> Result<HttpResponse, AliothError> {
    let user_id = user_of(&req)?;
    let dto = body.into_inner();
    let parse_ids = |ids: &[String], what: &str| -> Result<Vec<i64>, AliothError> {
        ids.iter()
            .map(|s| {
                s.trim()
                    .parse::<i64>()
                    .map_err(|_| AliothError::BadRequest(format!("{what} id 非法：{s}")))
            })
            .collect()
    };
    let sources = parse_ids(&dto.source_ids, "来源")?;
    let reports = parse_ids(&dto.report_ids, "侦察回报")?;
    if sources.is_empty() && reports.is_empty() {
        return Err(AliothError::BadRequest(
            "情报产品必须关联至少一个可回溯来源（无来源是显式异常，不可作为下达依据）".into(),
        ));
    }
    for source_id in &sources {
        if !repositories::scenario_event_exists(pool.get_ref(), *source_id).await? {
            return Err(AliothError::BadRequest(format!(
                "来源事件 {source_id} 不存在或不属于 C4D 分区"
            )));
        }
    }
    for report_id in &reports {
        if !repositories::recon_report_exists(pool.get_ref(), *report_id).await? {
            return Err(AliothError::BadRequest(format!(
                "侦察回报 {report_id} 不存在或不属于 C4D 分区"
            )));
        }
    }
    // 来源与回报须落在产品的想定内（想定边界不得经来源桥串线）。
    if let Some(scenario) = dto.scenario_id.as_deref() {
        for id in sources.iter().chain(reports.iter()) {
            if let Some(owner) = repositories::even_log_scenario(pool.get_ref(), *id).await? {
                if owner != scenario {
                    return Err(AliothError::BadRequest(format!(
                        "来源 {id} 属于想定 {owner}，与产品想定 {scenario} 不一致"
                    )));
                }
            }
        }
    }
    let repo = repositories::IntelProductRepository::from(pool.get_ref().clone());
    let item = repo.create(dto, user_id).await?;
    for source_id in sources.iter().chain(reports.iter()) {
        repositories::add_intel_source(pool.get_ref(), item.id, *source_id, user_id).await?;
    }
    let item = repositories::IntelProductRepository::from(pool.get_ref().clone())
        .get(item.id)
        .await?
        .unwrap_or(item);
    let source_total = sources.len() + reports.len();
    hub.emit(
        pool.get_ref(),
        "intel-product",
        "created",
        item.id,
        item.scenario_id.as_deref(),
        user_id,
        Some(&format!("intel-product:created:{}", item.id)),
        serde_json::json!({"sourceCount": source_total}),
    )
    .await?;
    Ok(HttpResponse::Created().json(item))
}

/// `POST /intel-requirements`：写 `zc_id_mili-observation` 的 `C4D-REQ` 行。
async fn create_intel_requirement(
    pool: web::Data<PgPool>,
    req: HttpRequest,
    body: web::Json<CreateIntelRequirementRequest>,
    hub: web::Data<EventHub>,
) -> Result<HttpResponse, AliothError> {
    let user_id = user_of(&req)?;
    let item =
        repositories::create_intel_requirement(pool.get_ref(), &body.into_inner(), user_id).await?;
    hub.emit(
        pool.get_ref(),
        "intel-requirement",
        "created",
        item.id,
        item.scenario_id.as_deref(),
        user_id,
        Some(&format!("intel-requirement:created:{}", item.id)),
        serde_json::json!({}),
    )
    .await?;
    Ok(HttpResponse::Created().json(item))
}

async fn get_intel_requirement(
    pool: web::Data<PgPool>,
    path: web::Path<i64>,
) -> Result<HttpResponse, AliothError> {
    let id = path.into_inner();
    let mut item = read_entity::<IntelRequirement>(pool.get_ref(), id)
        .await?
        .ok_or_else(|| AliothError::NotFound(format!("intel requirement {id} 不存在")))?;
    let links = repositories::requirement_links(pool.get_ref(), id).await?;
    item.task_ids = links.task_ids;
    item.product_ids = links.product_ids;
    Ok(HttpResponse::Ok().json(ApiResponse::success(item)))
}

// ── 任务下达 / 回执 ────────────────────────────────────────────────────────

#[derive(Debug, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct MissionAnnotationsBody {
    annotations: serde_json::Value,
}

/// `PUT /missions/{id}/annotations`：整组替换指挥员图形意图标注。
///
/// 形状由 `annotations::validate_annotations` 在服务端 fail-closed 校验；写径是单条
/// `meta.c4d.annotations` JSON 更新，不做 DDL、不引入新 NGAC 资源类型。
async fn save_mission_annotations(
    pool: web::Data<PgPool>,
    req: HttpRequest,
    path: web::Path<i64>,
    body: web::Json<MissionAnnotationsBody>,
    hub: web::Data<EventHub>,
) -> Result<HttpResponse, AliothError> {
    let user_id = user_of(&req)?;
    let mission_id = path.into_inner();
    let mission = read_entity::<Mission>(pool.get_ref(), mission_id)
        .await?
        .ok_or_else(|| AliothError::NotFound(format!("mission {mission_id} 不存在")))?;
    let body = body.into_inner();
    crate::annotations::validate_annotations(&body.annotations)
        .map_err(|reason| AliothError::BadRequest(format!("意图标注非法：{reason}")))?;
    let stored = repositories::update_mission_annotations(
        pool.get_ref(),
        mission_id,
        &body.annotations,
        user_id,
    )
    .await?
    .ok_or_else(|| {
        AliothError::NotFound(format!("mission {mission_id} 不存在或不属于 C4D 分区"))
    })?;
    let count = body
        .annotations
        .as_array()
        .map(|items| items.len())
        .unwrap_or(0);
    hub.emit(
        pool.get_ref(),
        "mission",
        "annotations-updated",
        mission_id,
        mission.scenario_id.as_deref(),
        user_id,
        None,
        serde_json::json!({"count": count}),
    )
    .await?;
    Ok(HttpResponse::Ok().json(serde_json::json!({
        "missionId": mission_id.to_string(),
        "annotations": stored,
    })))
}

#[derive(Debug, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct ReceiptBody {
    receipt_kind: Option<String>,
    #[serde(default)]
    note: Option<String>,
    #[serde(default)]
    client_request_id: Option<String>,
}

/// 可选 `clientRequestId` 归一：缺省保持原行为；提供时必须去空白后非空。
pub(crate) fn normalize_client_request_id(
    raw: Option<&str>,
) -> Result<Option<String>, AliothError> {
    match raw {
        None => Ok(None),
        Some(value) => {
            let trimmed = value.trim();
            if trimmed.is_empty() {
                Err(AliothError::BadRequest(
                    "clientRequestId 不能为空字符串".into(),
                ))
            } else {
                Ok(Some(trimmed.to_string()))
            }
        }
    }
}

async fn previous_receipts(
    pool: &PgPool,
    mission_id: i64,
) -> Result<Vec<MissionReceiptRecord>, AliothError> {
    repositories::mission_receipts(pool, mission_id).await
}

async fn list_receipts(
    pool: web::Data<PgPool>,
    path: web::Path<i64>,
) -> Result<HttpResponse, AliothError> {
    let items = previous_receipts(pool.get_ref(), path.into_inner()).await?;
    Ok(HttpResponse::Ok().json(ApiResponse::success(items)))
}

/// `POST /missions/{id}/receipts` 的共享写径（HTTP handler 与 v-command-link 桥共用）。
pub async fn create_receipt_for_user(
    pool: &PgPool,
    user_id: i64,
    mission_id: i64,
    kind: &str,
    note: Option<&str>,
    client_request_id: Option<&str>,
    hub: &EventHub,
) -> Result<serde_json::Value, AliothError> {
    create_receipt_with_status(
        pool,
        user_id,
        mission_id,
        kind,
        note,
        client_request_id,
        hub,
    )
    .await
    .map(|(value, _)| value)
}

/// 回执共享写径（含 `clientRequestId` 幂等）：返回 `(DTO, 是否首次创建)`。
///
/// 幂等域 = `(actor user_id, kind="mission-receipts", clientRequestId)`；重复命中返回既有回执
/// （HTTP 200）且不追加日志/桥/事件；未携带 key 走原路径。
pub async fn create_receipt_with_status(
    pool: &PgPool,
    user_id: i64,
    mission_id: i64,
    kind: &str,
    note: Option<&str>,
    client_request_id: Option<&str>,
    hub: &EventHub,
) -> Result<(serde_json::Value, bool), AliothError> {
    let key = normalize_client_request_id(client_request_id)?;
    let lock_tx = if let Some(key) = key.as_deref() {
        let mut tx = pool.begin().await.map_err(AliothError::from_sqlx)?;
        repositories::lock_client_request(&mut tx, user_id, "mission-receipts", key).await?;
        if let Some((existing_id, payload)) =
            repositories::mission_receipt_by_client_request(&mut tx, user_id, key).await?
        {
            tx.commit().await.map_err(AliothError::from_sqlx)?;
            let value = serde_json::json!({
                "id": existing_id.to_string(),
                "receiptKind": payload.get("receiptKind").cloned().unwrap_or(serde_json::Value::Null),
                "missionId": payload.get("missionId").cloned().unwrap_or(serde_json::Value::Null),
                "actorId": payload.get("actorId").cloned().unwrap_or(serde_json::Value::Null),
                "occurredAt": payload.get("occurredAt").cloned().unwrap_or(serde_json::Value::Null),
            });
            return Ok((value, false));
        }
        Some(tx)
    } else {
        None
    };
    let mission = read_entity::<Mission>(pool, mission_id)
        .await?
        .ok_or_else(|| AliothError::NotFound(format!("mission {mission_id} 不存在")))?;

    let actor = format!("user:{user_id}");
    let at = chrono::Utc::now().to_rfc3339();
    let mut payload = serde_json::json!({
        "receiptKind": kind,
        "missionId": mission_id.to_string(),
        "scenarioId": mission.scenario_id.clone(),
        "actorId": actor.to_string(),
        "occurredAt": at,
        "note": note,
    });
    if let Some(key) = key.as_deref() {
        payload["clientRequestId"] = serde_json::Value::String(key.to_string());
    }
    let receipt_id =
        repositories::append_even_log(pool, CODE_RECEIPT, Some(kind), note, payload, user_id)
            .await?;
    repositories::append_bridge(
        pool,
        "zc_id_operation_rr_event",
        "C4D-LNK",
        mission_id,
        receipt_id,
        user_id,
    )
    .await?;
    hub.emit(
        pool,
        "mission-receipt",
        "created",
        receipt_id,
        mission.scenario_id.as_deref(),
        user_id,
        Some(&format!("mission-receipt:created:{receipt_id}")),
        serde_json::json!({
            "missionId": mission_id.to_string(),
            "receiptKind": kind,
            "clientRequestId": key, // id-json-ok: clientRequestId 是请求幂等键（String），非数值 id
        }),
    )
    .await?;
    if let Some(tx) = lock_tx {
        tx.commit().await.map_err(AliothError::from_sqlx)?;
    }
    Ok((
        serde_json::json!({
            "id": receipt_id.to_string(),
            "receiptKind": kind,
            "missionId": mission_id.to_string(),
            "actorId": actor.clone(),
            "occurredAt": at,
        }),
        true,
    ))
}

async fn create_receipt(
    pool: web::Data<PgPool>,
    req: HttpRequest,
    path: web::Path<i64>,
    body: web::Json<ReceiptBody>,
    hub: web::Data<EventHub>,
) -> Result<HttpResponse, AliothError> {
    let user_id = user_of(&req)?;
    let mission_id = path.into_inner();
    let kind = body
        .receipt_kind
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| AliothError::BadRequest("缺少 receiptKind".into()))?;
    let (value, created) = create_receipt_with_status(
        pool.get_ref(),
        user_id,
        mission_id,
        kind,
        body.note.as_deref(),
        body.client_request_id.as_deref(),
        hub.get_ref(),
    )
    .await?;
    Ok(if created {
        HttpResponse::Created().json(value)
    } else {
        HttpResponse::Ok().json(value)
    })
}

/// `POST /mission-receipts` 集合写径：PEP 按 `mission_receipts:0` create 判定，
/// 避免回执被误映射为 `missions:{id}` create。
#[derive(Debug, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct CreateMissionReceiptBody {
    mission_id: Option<String>,
    receipt_kind: Option<String>,
    #[serde(default)]
    note: Option<String>,
    #[serde(default)]
    client_request_id: Option<String>,
}

async fn create_mission_receipt(
    pool: web::Data<PgPool>,
    req: HttpRequest,
    body: web::Json<CreateMissionReceiptBody>,
    hub: web::Data<EventHub>,
) -> Result<HttpResponse, AliothError> {
    let user_id = user_of(&req)?;
    let mission_id = body
        .mission_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| AliothError::BadRequest("缺少 missionId".into()))?
        .parse::<i64>()
        .map_err(|_| AliothError::BadRequest("missionId 非法".into()))?;
    let kind = body
        .receipt_kind
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| AliothError::BadRequest("缺少 receiptKind".into()))?;
    let (value, created) = create_receipt_with_status(
        pool.get_ref(),
        user_id,
        mission_id,
        kind,
        body.note.as_deref(),
        body.client_request_id.as_deref(),
        hub.get_ref(),
    )
    .await?;
    Ok(if created {
        HttpResponse::Created().json(value)
    } else {
        HttpResponse::Ok().json(value)
    })
}

// ── 侦察回报（R→I 交接） ────────────────────────────────────────────────────

#[derive(Debug, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct ReportBody {
    report_type: Option<String>,
    observation_id: Option<String>,
    occurred_at: Option<String>,
    #[serde(default)]
    detail: Option<serde_json::Value>,
}

async fn create_recon_report(
    pool: web::Data<PgPool>,
    req: HttpRequest,
    path: web::Path<i64>,
    body: web::Json<ReportBody>,
    hub: web::Data<EventHub>,
) -> Result<HttpResponse, AliothError> {
    let user_id = user_of(&req)?;
    let task_id = path.into_inner();
    let task = read_entity::<ReconTask>(pool.get_ref(), task_id)
        .await?
        .ok_or_else(|| AliothError::NotFound(format!("recon task {task_id} 不存在")))?;
    let report_type = body
        .report_type
        .clone()
        .ok_or_else(|| AliothError::BadRequest("缺少 reportType".into()))?;
    let observation_id = body
        .observation_id
        .clone()
        .ok_or_else(|| AliothError::BadRequest("报告必须关联原始 Observation".into()))?;
    let observation_id_num: i64 = observation_id
        .parse()
        .map_err(|_| AliothError::BadRequest("observationId 非法".into()))?;
    let observation = read_entity::<Observation>(pool.get_ref(), observation_id_num)
        .await?
        .ok_or_else(|| AliothError::NotFound(format!("observation {observation_id} 不存在")))?;
    // 回报与任务必须同想定（想定边界不得经回报串线）。
    if let (Some(task_scenario), Some(observation_scenario)) = (
        task.scenario_id.as_deref(),
        observation.scenario_id.as_deref(),
    ) {
        if task_scenario != observation_scenario {
            return Err(AliothError::BadRequest(format!(
                "回报观测 {observation_id} 属于想定 {observation_scenario}，与侦察任务想定 {task_scenario} 不一致"
            )));
        }
    }
    let occurred_at = body
        .occurred_at
        .clone()
        .or_else(|| Some(chrono::Utc::now().to_rfc3339()));
    let report_id = repositories::append_even_log(
        pool.get_ref(),
        CODE_REPORT,
        Some(&report_type),
        None,
        serde_json::json!({
            "taskId": task_id.to_string(),
            "scenarioId": task.scenario_id.clone(),
            "reportType": report_type,
            "observationId": observation_id.to_string(),
            "occurredAt": occurred_at,
            "detail": body.detail,
        }),
        user_id,
    )
    .await?;
    repositories::append_bridge(
        pool.get_ref(),
        "zc_id_operation_rr_task",
        "C4D-LNK",
        task_id,
        report_id,
        user_id,
    )
    .await?;
    repositories::update_recon_handoff(
        pool.get_ref(),
        task_id,
        report_id,
        Some(&observation_id),
        occurred_at.as_deref(),
    )
    .await?;
    hub.emit(
        pool.get_ref(),
        "recon-report",
        "created",
        report_id,
        task.scenario_id.as_deref(),
        user_id,
        Some(&format!("recon-report:created:{report_id}")),
        serde_json::json!({"taskId": task_id.to_string(), "observationId": observation_id.to_string()}),
    )
    .await?;
    Ok(HttpResponse::Created().json(serde_json::json!({
        "id": report_id.to_string(),
        "taskId": task_id.to_string(),
        "observationId": observation_id.to_string(),
        "reportType": report_type,
        "occurredAt": occurred_at,
    })))
}

async fn list_recon_reports(
    pool: web::Data<PgPool>,
    path: web::Path<i64>,
) -> Result<HttpResponse, AliothError> {
    let task_id = path.into_inner();
    let items = repositories::recon_reports(pool.get_ref(), task_id).await?;
    Ok(HttpResponse::Ok().json(ApiResponse::success(items)))
}

// ── 评估（BDA → 后续决策） ─────────────────────────────────────────────────

#[derive(Debug, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct EffectInput {
    /// `damage|exposure|readiness|suppress`
    effect: String,
    /// 十进制数值（数字或十进制字符串）。
    value: serde_json::Value,
    #[serde(default)]
    unit_id: Option<String>,
    #[serde(default)]
    uncertainty: Option<serde_json::Value>,
    #[serde(default)]
    start_at: Option<String>,
    #[serde(default)]
    end_at: Option<String>,
}

/// 效果代价（`zc_id_scal-cpe`）：`value` 必填，单位/精度/信号保留可选。
#[derive(Debug, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct EffectCostInput {
    value: serde_json::Value,
    #[serde(default)]
    unit_id: Option<String>,
    #[serde(default)]
    precision: Option<i64>,
    #[serde(default)]
    retain_signal: Option<bool>,
}

#[derive(Debug, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct AssessmentBody {
    scenario_id: Option<String>,
    mission_id: Option<String>,
    exchange_id: Option<String>,
    observation_id: Option<String>,
    conclusion: Option<String>,
    occurred_at: Option<String>,
    /// 闭环/补正说明（驾驶舱「闭环说明」；落 `C4D-DEC` 决策载荷，可选）。
    #[serde(default)]
    note: Option<String>,
    /// 关系桥右端：仅在提供时写对应桥行。
    #[serde(default)]
    statement_id: Option<String>,
    #[serde(default)]
    standard_id: Option<String>,
    #[serde(default)]
    review_post_id: Option<String>,
    /// `zc_id_scal-duration` 引用（`effectEvaluate.qk_sla` / `qk_effort`）。
    #[serde(default)]
    sla_duration_id: Option<String>,
    #[serde(default)]
    effort_duration_id: Option<String>,
    /// typed K-effect 效果值（写 4 张标度叶；damage 另写目标毁伤事件）。
    #[serde(default)]
    effects: Option<Vec<EffectInput>>,
    /// 效果代价（写 `zc_id_scal-cpe`；省略不写行）。
    #[serde(default)]
    effect_cost: Option<EffectCostInput>,
}

/// 已校验的效果写入计划（单位/数值/时间全部通过后进入事务）。
struct PlannedEffect {
    spec: &'static EffectSpec,
    mark: Decimal,
    unit: Option<i64>,
    uncertainty: Option<Decimal>,
    start_at: Option<DateTime<Utc>>,
    end_at: Option<DateTime<Utc>>,
}

fn effect_bad_request(err: EvaluationError) -> AliothError {
    AliothError::BadRequest(format!("{}: {}", err.code(), err))
}

fn parse_optional_id(raw: Option<&str>, what: &str) -> Result<Option<i64>, AliothError> {
    match raw.map(str::trim).filter(|s| !s.is_empty()) {
        Some(text) => text
            .parse::<i64>()
            .map(Some)
            .map_err(|_| AliothError::BadRequest(format!("{what} 非法 string id: {text}"))),
        None => Ok(None),
    }
}

fn parse_optional_time(
    raw: Option<&str>,
    what: &str,
) -> Result<Option<DateTime<Utc>>, AliothError> {
    match raw.map(str::trim).filter(|s| !s.is_empty()) {
        Some(text) => DateTime::parse_from_rfc3339(text)
            .map(|dt| Some(dt.with_timezone(&Utc)))
            .map_err(|_| AliothError::BadRequest(format!("{what} 非法时间: {text}（需 RFC3339）"))),
        None => Ok(None),
    }
}

/// 效果输入前置校验：未知 effect / 单位域越界 / 非十进制 / 非法时间 ⇒ 400。
async fn plan_effects(
    pool: &PgPool,
    inputs: &[EffectInput],
) -> Result<Vec<PlannedEffect>, AliothError> {
    let mut planned = Vec::with_capacity(inputs.len());
    for (idx, input) in inputs.iter().enumerate() {
        let spec = effect_spec(&input.effect).ok_or_else(|| {
            effect_bad_request(EvaluationError::UnknownEffect(input.effect.clone()))
        })?;
        let mark = decimal_from_json(&input.value).map_err(effect_bad_request)?;
        let unit = parse_optional_id(input.unit_id.as_deref(), &format!("effects[{idx}].unitId"))?;
        let in_domain = match (spec.unit_domain, unit) {
            (Some(table), Some(id)) => effect_repository::unit_in_domain(pool, table, id).await?,
            _ => true,
        };
        validate_unit(spec, unit, in_domain).map_err(effect_bad_request)?;
        let uncertainty =
            opt_decimal_from_json(input.uncertainty.as_ref()).map_err(effect_bad_request)?;
        let start_at = parse_optional_time(
            input.start_at.as_deref(),
            &format!("effects[{idx}].startAt"),
        )?;
        let end_at =
            parse_optional_time(input.end_at.as_deref(), &format!("effects[{idx}].endAt"))?;
        planned.push(PlannedEffect {
            spec,
            mark,
            unit,
            uncertainty,
            start_at,
            end_at,
        });
    }
    Ok(planned)
}

/// 模型载体前置探针：任一将被写入的表缺失 ⇒ 409 并点名缺表（fail-closed）。
async fn ensure_carriers(pool: &PgPool, required: &[&str]) -> Result<(), AliothError> {
    let mut missing = Vec::new();
    for table in required {
        if !repositories::relation_exists(pool, &format!("isahl.\"{table}\"")).await? {
            missing.push((*table).to_string());
        }
    }
    if missing.is_empty() {
        Ok(())
    } else {
        Err(AliothError::Conflict(format!(
            "K-effect 模型载体缺失（模型级）：{} ⇒ 评估 fail-closed，决策未落库",
            missing.join(", ")
        )))
    }
}

async fn create_assessment(
    pool: web::Data<PgPool>,
    req: HttpRequest,
    body: web::Json<AssessmentBody>,
    hub: web::Data<EventHub>,
) -> Result<HttpResponse, AliothError> {
    let user_id = user_of(&req)?;
    let conclusion = body
        .conclusion
        .clone()
        .ok_or_else(|| AliothError::BadRequest("缺少 conclusion".into()))?;
    if !["closed-loop", "correct", "replan"].contains(&conclusion.as_str()) {
        return Err(AliothError::BadRequest(format!(
            "结论 {conclusion} 非法（closed-loop / correct / replan）"
        )));
    }
    let observation_id = body
        .observation_id
        .clone()
        .ok_or_else(|| AliothError::BadRequest("评估必须关联 observationId".into()))?;
    let observation_num: i64 = observation_id
        .parse()
        .map_err(|_| AliothError::BadRequest("observationId 非法".into()))?;
    let observation = read_entity::<Observation>(pool.get_ref(), observation_num)
        .await?
        .ok_or_else(|| AliothError::NotFound(format!("observation {observation_id} 不存在")))?;

    let mission_id_raw = body
        .mission_id
        .clone()
        .or_else(|| observation.mission_id.clone());
    let mission = match mission_id_raw.as_deref() {
        Some(raw) => {
            let id = parse_optional_id(Some(raw), "missionId")?
                .ok_or_else(|| AliothError::BadRequest("missionId 非法".into()))?;
            Some(
                read_entity::<Mission>(pool.get_ref(), id)
                    .await?
                    .ok_or_else(|| AliothError::NotFound(format!("mission {raw} 不存在")))?,
            )
        }
        None => None,
    };
    let mission_num = mission.as_ref().map(|m| m.id);
    let target_id = match mission.as_ref().and_then(|m| m.target_id.as_deref()) {
        Some(raw) => parse_optional_id(Some(raw), "mission.targetId")?,
        None => None,
    };

    // 交换定位：显式 exchangeId → 观测所属交换 → 任务所属交换；都没有 ⇒ 400（回环与证据链必须能回到交换）。
    let exchange_id_text = match body
        .exchange_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        Some(raw) => raw.to_string(),
        None => observation
            .exchange_id
            .clone()
            .or_else(|| mission.as_ref().and_then(|m| m.exchange_id.clone()))
            .ok_or_else(|| {
                AliothError::BadRequest(
                    "评估必须能定位交换：给出 exchangeId，或关联带 exchangeId 的观测/任务".into(),
                )
            })?,
    };
    let exchange_num: i64 = exchange_id_text.parse().map_err(|_| {
        AliothError::BadRequest(format!("exchangeId 非法 string id: {exchange_id_text}"))
    })?;
    read_entity::<ExchangeRecord>(pool.get_ref(), exchange_num)
        .await?
        .ok_or_else(|| AliothError::NotFound(format!("exchange {exchange_id_text} 不存在")))?;

    let statement_num = parse_optional_id(body.statement_id.as_deref(), "statementId")?;
    let standard_num = parse_optional_id(body.standard_id.as_deref(), "standardId")?;
    let review_num = parse_optional_id(body.review_post_id.as_deref(), "reviewPostId")?;
    let sla_num = parse_optional_id(body.sla_duration_id.as_deref(), "slaDurationId")?;
    let effort_num = parse_optional_id(body.effort_duration_id.as_deref(), "effortDurationId")?;

    let planned = plan_effects(pool.get_ref(), body.effects.as_deref().unwrap_or(&[])).await?;
    // 效果代价前置校验（非法数值/单位 id ⇒ 400，事务未开 ⇒ 无写）。
    let effect_cost = match body.effect_cost.as_ref() {
        Some(input) => {
            let mark = decimal_from_json(&input.value).map_err(effect_bad_request)?;
            let unit = parse_optional_id(input.unit_id.as_deref(), "effectCost.unitId")?;
            Some((mark, unit, input.precision, input.retain_signal))
        }
        None => None,
    };
    if let Some((_, Some(unit), _, _)) = effect_cost.as_ref() {
        if !repositories::unit_exists(pool.get_ref(), *unit).await? {
            return Err(AliothError::BadRequest(format!(
                "effectCost.unitId {unit} 不存在于 zc_id_unit（或已删除）"
            )));
        }
    }

    // 载体探针：只检查本次写径真正会触达的表。
    let mut required: Vec<&str> = vec!["zc_id_oper-effect_evaluate", "zc_id_operation_rr_event"];
    let push_required = |table: &'static str, list: &mut Vec<&'static str>| {
        if !list.contains(&table) {
            list.push(table);
        }
    };
    if mission_num.is_some() {
        push_required("zc_id_operation_rr_dependency", &mut required);
    }
    if statement_num.is_some() {
        push_required("zc_id_operation_rr_statement", &mut required);
    }
    if standard_num.is_some() {
        push_required("zc_id_operation_rr_standard", &mut required);
    }
    if review_num.is_some() {
        push_required("zc_id_operation_rr_review", &mut required);
    }
    for item in &planned {
        push_required(item.spec.table, &mut required);
    }
    if effect_cost.is_some() {
        push_required("zc_id_scal-cpe", &mut required);
    }
    if planned.iter().any(|p| p.spec.effect == "damage") && target_id.is_some() {
        push_required("zc_id_even-tar_damage", &mut required);
        push_required("zc_id_event_rr_prod-obj", &mut required);
    }
    ensure_carriers(pool.get_ref(), &required).await?;

    // 叶表 `start_at` 漂移守卫（非时序 ⇒ 409，不让写径以 500 失败）。
    let mut checked: Vec<&str> = Vec::new();
    for item in &planned {
        if checked.contains(&item.spec.table) {
            continue;
        }
        if !effect_repository::start_at_is_temporal(pool.get_ref(), item.spec.table).await? {
            return Err(AliothError::Conflict(format!(
                "EFFECT_SCHEMA_DRIFT: {} 的 start_at 不是时序类型（模型漂移，需平台侧修正并下发）⇒ 评估 fail-closed",
                item.spec.table
            )));
        }
        checked.push(item.spec.table);
    }

    let scenario_id = body
        .scenario_id
        .clone()
        .or_else(|| observation.scenario_id.clone());
    let occurred_at = body
        .occurred_at
        .clone()
        .or_else(|| Some(chrono::Utc::now().to_rfc3339()));
    let actor = format!("user:{user_id}");

    // 同一事务：效果叶 → effectEvaluate → damage 事件与目标桥 → 关系桥 → 评估回流 → 决策行。
    let mut tx = pool.begin().await.map_err(AliothError::from)?;
    let dk = repositories::dk_tx(&mut tx).await?;

    let mut effect_ids: Vec<String> = Vec::with_capacity(planned.len());
    let mut effect_summaries: Vec<serde_json::Value> = Vec::with_capacity(planned.len());
    let mut damage_event_ids: Vec<String> = Vec::new();
    let mut damage_event_id: Option<String> = None;
    let nanos = Utc::now().timestamp_nanos_opt().unwrap_or_default();
    for (idx, item) in planned.iter().enumerate() {
        // effect 叶继承 zc_id_scale，无 dk_*/timeline 列；C4D- 前缀是唯一想定分区。
        let code = format!("C4D-{}-{}-{}", item.spec.code_prefix, nanos, idx);
        let effect_id = effect_repository::insert_effect_tx(
            &mut tx,
            item.spec,
            &code,
            Some(&conclusion),
            item.mark,
            item.unit,
            item.uncertainty,
            item.start_at,
            item.end_at,
            user_id,
        )
        .await?;
        let mut summary = serde_json::json!({
            "effect": item.spec.effect,
            "id": effect_id.to_string(),
            "value": item.mark.to_string(),
            "unitId": item.unit.map(|u| u.to_string()),
            "uncertainty": item.uncertainty.map(|u| u.to_string()),
            "startAt": item.start_at.map(|v| v.to_rfc3339()),
            "endAt": item.end_at.map(|v| v.to_rfc3339()),
        });
        if item.spec.effect == "damage" {
            if let Some(target) = target_id {
                let damage_payload = serde_json::json!({
                    "scenarioId": scenario_id.clone(),
                    "missionId": mission_id_raw.clone(),
                    "targetId": target.to_string(),
                    "effectId": effect_id.to_string(),
                    "value": item.mark.to_string(),
                    "unitId": item.unit.map(|u| u.to_string()),
                    "uncertainty": item.uncertainty.map(|u| u.to_string()),
                    "occurredAt": &occurred_at,
                });
                let damage_id = repositories::insert_damage_event_tx(
                    &mut tx,
                    dk,
                    Some(&conclusion),
                    damage_payload,
                    observation.period,
                    mission
                        .as_ref()
                        .and_then(|m| m.operator)
                        .or(observation.operator)
                        .or(Some(user_id)),
                    user_id,
                )
                .await?;
                repositories::append_bridge_tx(
                    &mut tx,
                    "zc_id_event_rr_prod-obj",
                    CODE_DAMAGE,
                    damage_id,
                    target,
                    user_id,
                )
                .await?;
                let damage_text = damage_id.to_string();
                summary["damageEventId"] = serde_json::Value::String(damage_text.clone());
                if damage_event_id.is_none() {
                    damage_event_id = Some(damage_text.clone());
                }
                damage_event_ids.push(damage_text);
            }
        }
        effect_ids.push(effect_id.to_string());
        effect_summaries.push(summary);
    }
    let effects_summary = serde_json::Value::Array(effect_summaries);

    // 效果代价（可选）：同一事务写 `zc_id_scal-cpe`，id 落 meta/决策/响应。
    let effect_cost_id = match effect_cost {
        Some((mark, unit, precision, retain_signal)) => Some(
            repositories::insert_effect_cost_tx(
                &mut tx,
                &format!("{CODE_EFFECT_COST}-{nanos}"),
                mark,
                unit,
                precision,
                retain_signal,
                user_id,
            )
            .await?,
        ),
        None => None,
    };
    let effect_cost_id_text = effect_cost_id.map(|id| id.to_string());

    let effect_meta = serde_json::json!({"c4d": {
        "scenarioId": scenario_id.clone(),
        "missionId": mission_id_raw.clone(),
        "exchangeId": exchange_id_text.clone(),
        "observationId": observation_id.clone(),
        "conclusion": &conclusion,
        "assessorId": actor.clone(),
        "occurredAt": &occurred_at,
        "effectIds": effect_ids.clone(),
        "effects": &effects_summary,
        "effectCostId": effect_cost_id_text.clone(),
        "damageEventId": damage_event_id.clone(),
        "statementId": body.statement_id.clone(),
        "standardId": body.standard_id.clone(),
        "reviewPostId": body.review_post_id.clone(),
        "slaDurationId": body.sla_duration_id.clone(),
        "effortDurationId": body.effort_duration_id.clone(),
    }});
    let effect_evaluation_id = repositories::insert_effect_evaluate_tx(
        &mut tx,
        dk,
        Some(user_id),
        observation.operator,
        observation.period,
        sla_num,
        effort_num,
        effect_meta,
        user_id,
    )
    .await?;

    if let Some(right) = mission_num {
        repositories::append_bridge_tx(
            &mut tx,
            "zc_id_operation_rr_dependency",
            CODE_EFFECT,
            effect_evaluation_id,
            right,
            user_id,
        )
        .await?;
    }
    repositories::append_bridge_tx(
        &mut tx,
        "zc_id_operation_rr_event",
        CODE_EFFECT,
        effect_evaluation_id,
        exchange_num,
        user_id,
    )
    .await?;
    if let Some(right) = statement_num {
        repositories::append_bridge_tx(
            &mut tx,
            "zc_id_operation_rr_statement",
            CODE_EFFECT,
            effect_evaluation_id,
            right,
            user_id,
        )
        .await?;
    }
    if let Some(right) = standard_num {
        repositories::append_bridge_tx(
            &mut tx,
            "zc_id_operation_rr_standard",
            CODE_EFFECT,
            effect_evaluation_id,
            right,
            user_id,
        )
        .await?;
    }
    if let Some(right) = review_num {
        repositories::append_bridge_tx(
            &mut tx,
            "zc_id_operation_rr_review",
            CODE_EFFECT,
            effect_evaluation_id,
            right,
            user_id,
        )
        .await?;
    }

    let decision_payload = serde_json::json!({
        "scenarioId": scenario_id.clone(),
        "missionId": mission_id_raw.clone(),
        "exchangeId": exchange_id_text.clone(),
        "observationId": observation_id.clone(),
        "conclusion": &conclusion,
        "note": body.note.clone(),
        "assessorId": actor.clone(),
        "occurredAt": &occurred_at,
        "effectEvaluationId": effect_evaluation_id.to_string(),
        "effectCostId": effect_cost_id_text.clone(),
        "effectIds": effect_ids.clone(),
        "damageEventId": damage_event_id.clone(),
        "damageEventIds": damage_event_ids.clone(),
        "effects": &effects_summary,
    });
    let decision_id = repositories::append_even_log_tx(
        &mut tx,
        dk,
        CODE_DECISION,
        Some(&conclusion),
        None,
        decision_payload,
        user_id,
    )
    .await?;
    tx.commit().await.map_err(AliothError::from)?;

    let event_extra = serde_json::json!({
        "conclusion": &conclusion,
        "observationId": observation_id.clone(),
        "exchangeId": exchange_id_text.clone(),
        "effectEvaluationId": effect_evaluation_id.to_string(),
        "effectIds": effect_ids.clone(),
        "damageEventId": damage_event_id.clone(),
        "effects": &effects_summary,
    });
    hub.emit(
        pool.get_ref(),
        "assessment",
        "created",
        decision_id,
        scenario_id.as_deref(),
        user_id,
        Some(&format!("assessment:created:{decision_id}")),
        event_extra,
    )
    .await?;
    // 评估结论参与回环 closed 判定：评估落库后重算该交换的回环状态。
    loop_eval::reevaluate_after_write(
        pool.get_ref(),
        hub.get_ref(),
        user_id,
        Some(&exchange_id_text),
    )
    .await;
    Ok(HttpResponse::Created().json(serde_json::json!({
        "id": decision_id.to_string(),
        "conclusion": conclusion,
        "observationId": observation_id.clone(),
        "exchangeId": exchange_id_text.clone(),
        "followUp": conclusion,
        "occurredAt": occurred_at,
        "effectEvaluationId": effect_evaluation_id.to_string(),
        "effectCostId": effect_cost_id_text.clone(),
        "effectIds": effect_ids.clone(),
        "damageEventId": damage_event_id.clone(),
        "effects": effects_summary,
    })))
}

/// `GET /attrition-rates`：只读列出 `C4D-ATR%` 战损率定义（不伪造每笔战损）。
async fn list_attrition_rates(pool: web::Data<PgPool>) -> Result<HttpResponse, AliothError> {
    let items = repositories::attrition_rates(pool.get_ref()).await?;
    Ok(HttpResponse::Ok().json(ApiResponse::success(items)))
}

async fn list_assessments(
    pool: web::Data<PgPool>,
    query: web::Query<std::collections::HashMap<String, String>>,
) -> Result<HttpResponse, AliothError> {
    let exchange = query.get("exchangeId").cloned();
    let items = repositories::assessments(pool.get_ref(), exchange).await?;
    Ok(HttpResponse::Ok().json(ApiResponse::success(items)))
}

// ── 回环重校验 ─────────────────────────────────────────────────────────────

#[derive(Debug, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct LoopEvalBody {
    exchange_id: Option<String>,
}

async fn create_loop_evaluation(
    pool: web::Data<PgPool>,
    req: HttpRequest,
    body: web::Json<LoopEvalBody>,
    hub: web::Data<EventHub>,
) -> Result<HttpResponse, AliothError> {
    let user_id = user_of(&req)?;
    let exchange_id: i64 = body
        .exchange_id
        .as_deref()
        .ok_or_else(|| AliothError::BadRequest("缺少 exchangeId".into()))?
        .parse()
        .map_err(|_| AliothError::BadRequest("exchangeId 非法".into()))?;
    let payload =
        loop_eval::reevaluate(pool.get_ref(), hub.get_ref(), user_id, exchange_id).await?;
    Ok(HttpResponse::Created().json(payload))
}

async fn list_loop_evaluations(
    pool: web::Data<PgPool>,
    query: web::Query<std::collections::HashMap<String, String>>,
) -> Result<HttpResponse, AliothError> {
    let exchange = query.get("exchangeId").cloned();
    let items = repositories::loop_evaluations(pool.get_ref(), exchange).await?;
    Ok(HttpResponse::Ok().json(ApiResponse::success(items)))
}

// ── 快照与差异 ─────────────────────────────────────────────────────────────

async fn create_snapshot(
    pool: web::Data<PgPool>,
    req: HttpRequest,
    path: web::Path<i64>,
    hub: web::Data<EventHub>,
) -> Result<HttpResponse, AliothError> {
    let user_id = user_of(&req)?;
    let scenario_id = path.into_inner();
    let scenario = read_entity::<Scenario>(pool.get_ref(), scenario_id)
        .await?
        .ok_or_else(|| AliothError::NotFound(format!("scenario {scenario_id} 不存在")))?;
    let sid = scenario_id.to_string();
    let counts = repositories::scenario_counts(pool.get_ref(), &sid).await?;
    let objects = repositories::scenario_objects(pool.get_ref(), &sid).await?;
    let captured_at = chrono::Utc::now().to_rfc3339();
    // 载体检出：zc_id_stor-data 只存元数据；JSON 载荷落 C4D-SNPP 行（url 指向行 id），
    // ak_attachment 保持 bigint[] 文件引用语义（不使用 comments 充当 JSON 存储）。
    let repo = ScenarioSnapshotRepository::from(pool.get_ref().clone());
    let snapshot = repo
        .create(
            repositories::SnapshotCreate {
                code: Some(CODE_SNAPSHOT.to_string()),
                name: Some(format!(
                    "snapshot {} @ {captured_at}",
                    scenario.code.clone().unwrap_or_default()
                )),
                url: None,
                comments: Some(format!("想定 {} 快照（模拟数据）", sid)),
                attachments: None,
            },
            user_id,
        )
        .await?;
    let payload = serde_json::json!({
        "snapshotId": snapshot.id.to_string(),
        "scenarioId": sid.to_string(),
        "capturedAt": captured_at,
        "counts": counts,
        "objects": objects,
        "scenarioCode": scenario.code,
    });
    let payload_id =
        repositories::append_snapshot_payload(pool.get_ref(), payload.clone(), user_id).await?;
    let url = format!("c4d://snapshot-payload/{payload_id}");
    repositories::set_snapshot_url(pool.get_ref(), snapshot.id, &url).await?;
    hub.emit(
        pool.get_ref(),
        "scenario-snapshot",
        "created",
        snapshot.id,
        Some(&sid),
        user_id,
        Some(&format!("scenario-snapshot:created:{}", snapshot.id)),
        payload.clone(),
    )
    .await?;
    Ok(HttpResponse::Created().json(serde_json::json!({
        "snapshotId": snapshot.id.to_string(),
        "payloadId": payload_id.to_string(),
        "payloadCarrier": "isahl.zc_id_even-log#C4D-SNPP",
        "url": url,
        "snapshot": snapshot,
        "payload": payload,
    })))
}

async fn list_snapshots(
    pool: web::Data<PgPool>,
    path: web::Path<i64>,
) -> Result<HttpResponse, AliothError> {
    let sid = path.into_inner().to_string();
    let rows = repositories::snapshots_for_scenario(pool.get_ref(), &sid).await?;
    Ok(HttpResponse::Ok().json(ApiResponse::success(rows)))
}

#[derive(Debug, Clone, serde::Serialize)]
#[serde(rename_all = "camelCase")]
struct DiffCount {
    from: i64,
    to: i64,
    delta: i64,
}

#[derive(Debug, Clone, serde::Serialize)]
#[serde(rename_all = "camelCase")]
struct SnapshotDiffCounts {
    targets: DiffCount,
    events: DiffCount,
    missions: DiffCount,
    exceptions: DiffCount,
}

#[derive(Debug, Clone, serde::Serialize)]
#[serde(rename_all = "camelCase")]
struct SnapshotChange {
    object_type: String,
    object_id: Option<String>,
    field: String,
    from: serde_json::Value,
    to: serde_json::Value,
}

#[derive(Debug, Clone, serde::Serialize)]
#[serde(rename_all = "camelCase")]
struct SnapshotRef {
    snapshot_id: String,
    code: Option<String>,
    captured_at: Option<String>,
}

#[derive(Debug, Clone, serde::Serialize)]
#[serde(rename_all = "camelCase")]
struct SnapshotDiffDto {
    scenario_id: String,
    from: SnapshotRef,
    to: SnapshotRef,
    counts: SnapshotDiffCounts,
    changes: Vec<SnapshotChange>,
}

async fn snapshot_diff(
    pool: web::Data<PgPool>,
    req: HttpRequest,
) -> Result<HttpResponse, AliothError> {
    let q: std::collections::HashMap<String, String> = actix_web::web::Query::<
        std::collections::HashMap<String, String>,
    >::from_query(req.query_string())
    .map_err(|_| AliothError::BadRequest("query 非法".into()))?
    .into_inner();
    let parse = |k: &str| -> Result<i64, AliothError> {
        q.get(k)
            .ok_or_else(|| AliothError::BadRequest(format!("缺少 {k}")))?
            .parse()
            .map_err(|_| AliothError::BadRequest(format!("{k} 非法")))
    };
    let from = parse("from")?;
    let to = parse("to")?;
    let (from_snap, from_payload) = repositories::snapshot_payload(pool.get_ref(), from)
        .await?
        .ok_or_else(|| AliothError::NotFound(format!("snapshot {from} 不存在")))?;
    let (to_snap, to_payload) = repositories::snapshot_payload(pool.get_ref(), to)
        .await?
        .ok_or_else(|| AliothError::NotFound(format!("snapshot {to} 不存在")))?;
    if from_payload["scenarioId"] != to_payload["scenarioId"] {
        return Err(AliothError::Conflict(
            "快照属于不同想定，禁止跨想定比较".into(),
        ));
    }
    let id_set = |p: &serde_json::Value, key: &str| -> std::collections::BTreeSet<String> {
        p["objects"][key]
            .as_array()
            .map(|a| {
                a.iter()
                    .filter_map(|v| v.as_str().map(str::to_string))
                    .collect()
            })
            .unwrap_or_default()
    };
    let mut changes: Vec<SnapshotChange> = Vec::new();
    for (object_type, key) in [
        ("target", "targets"),
        ("event", "events"),
        ("mission", "missions"),
        ("mission_exception", "exceptions"),
    ] {
        let from_ids = id_set(&from_payload, key);
        let to_ids = id_set(&to_payload, key);
        for id in to_ids.difference(&from_ids) {
            changes.push(SnapshotChange {
                object_type: object_type.to_string(),
                object_id: Some(id.clone()),
                field: "presence".to_string(),
                from: serde_json::Value::Bool(false),
                to: serde_json::Value::Bool(true),
            });
        }
        for id in from_ids.difference(&to_ids) {
            changes.push(SnapshotChange {
                object_type: object_type.to_string(),
                object_id: Some(id.clone()),
                field: "presence".to_string(),
                from: serde_json::Value::Bool(true),
                to: serde_json::Value::Bool(false),
            });
        }
    }
    let count_of = |p: &serde_json::Value, key: &str| p["counts"][key].as_i64().unwrap_or(0);
    let delta = |key: &str| DiffCount {
        from: count_of(&from_payload, key),
        to: count_of(&to_payload, key),
        delta: count_of(&to_payload, key) - count_of(&from_payload, key),
    };
    let dto = SnapshotDiffDto {
        scenario_id: from_payload["scenarioId"]
            .as_str()
            .unwrap_or_default()
            .to_string(),
        from: SnapshotRef {
            snapshot_id: from.to_string(),
            code: from_snap.code.clone(),
            captured_at: from_payload["capturedAt"].as_str().map(str::to_string),
        },
        to: SnapshotRef {
            snapshot_id: to.to_string(),
            code: to_snap.code.clone(),
            captured_at: to_payload["capturedAt"].as_str().map(str::to_string),
        },
        counts: SnapshotDiffCounts {
            targets: delta("targets"),
            events: delta("events"),
            missions: delta("missions"),
            exceptions: delta("exceptions"),
        },
        changes,
    };
    Ok(HttpResponse::Ok().json(dto))
}

// ── 回放与 SSE ─────────────────────────────────────────────────────────────

async fn export_replay(
    pool: web::Data<PgPool>,
    req: HttpRequest,
    path: web::Path<i64>,
    hub: web::Data<EventHub>,
) -> Result<HttpResponse, AliothError> {
    let user_id = user_of(&req)?;
    let scenario_id = path.into_inner();
    let out = replay::export(pool.get_ref(), user_id, scenario_id).await?;
    hub.emit(
        pool.get_ref(),
        "scenario-replay",
        "exported",
        scenario_id,
        Some(&scenario_id.to_string()),
        user_id,
        Some(&format!("replay:exported:{}", out["replayId"])),
        serde_json::json!({"replayId": out["replayId"]}),
    )
    .await?;
    Ok(HttpResponse::Created().json(out))
}

async fn get_replay(
    pool: web::Data<PgPool>,
    path: web::Path<i64>,
) -> Result<HttpResponse, AliothError> {
    let out = replay::view(pool.get_ref(), path.into_inner()).await?;
    Ok(HttpResponse::Ok().json(out))
}

#[derive(Debug, serde::Deserialize)]
struct StreamQuery {
    after: Option<String>,
    /// 只接收该想定的事件帧；缺省 = 全部可见想定。
    /// 两种 wire 形态都认：共享前端客户端发 camelCase `scenarioId`，服务内调用发 `scenario_id`。
    #[serde(alias = "scenarioId")]
    scenario_id: Option<String>,
}

async fn stream(
    pool: web::Data<PgPool>,
    req: HttpRequest,
    query: web::Query<StreamQuery>,
    hub: web::Data<EventHub>,
) -> Result<HttpResponse, AliothError> {
    let user_id = user_of(&req)?;
    let scope =
        common::ngac_org::resolve_visible_ids(pool.get_ref(), user_id, "scenario_events", "read")
            .await?;
    if !scope.permitted {
        return Err(AliothError::Forbidden(
            "无当前想定读权限（NGAC read denied）".into(),
        ));
    }
    let after = query
        .after
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| s.parse::<i64>())
        .transpose()
        .map_err(|_| AliothError::BadRequest("after 必须是 eventId".into()))?;
    let scenario = query
        .scenario_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let (tx, rx) = common::progress::progress_channel(64);
    // 先订阅再补发：两者之间的事件可能在补发与实时里各出现一次，客户端按 eventId 去重。
    let bus_rx = hub
        .bus()
        .subscribe(events::CHANNEL)
        .await
        .map_err(|e| AliothError::ServiceUnavailable(format!("事件总线订阅失败：{e}")))?;
    // 无 after = 新订阅者的纯实时流；重连带 lastEventId 时补发持久缺口，缺口超过上限先发对账帧。
    let mut backfill = events::events_after(
        pool.get_ref(),
        after,
        events::BACKFILL_LIMIT + 1,
        scenario.as_deref(),
    )
    .await?;
    let truncated = backfill.len() as i64 > events::BACKFILL_LIMIT;
    if truncated {
        backfill.clear();
    }
    actix_web::rt::spawn(events::forward_records(
        backfill, bus_rx, tx, scenario, truncated,
    ));
    Ok(common::progress::sse_response(rx))
}

// ── 读模型：typed list（scenarioId 过滤 + occurredAt 倒序 + RLS） ────────────

#[derive(Debug, Default, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct ReadListQuery {
    #[serde(alias = "scenario_id")]
    scenario_id: Option<String>,
    #[serde(alias = "exchange_id")]
    exchange_id: Option<String>,
    /// 按目标过滤观测（`meta.c4d.targetId`）。
    #[serde(alias = "target_id")]
    target_id: Option<String>,
    scene: Option<String>,
    factor: Option<String>,
    function: Option<String>,
    status: Option<String>,
    search: Option<String>,
    page: Option<i64>,
    #[serde(alias = "page_size")]
    page_size: Option<i64>,
}

impl ReadListQuery {
    fn page(&self) -> i64 {
        self.page.unwrap_or(1).max(1)
    }
    fn page_size(&self) -> i64 {
        self.page_size.unwrap_or(50).clamp(1, 200)
    }
    fn scenario(&self) -> Option<String> {
        self.scenario_id
            .clone()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
    }
    fn search(&self) -> Option<String> {
        self.search
            .clone()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
    }
    fn axes(&self) -> (Option<String>, Option<String>, Option<String>) {
        let norm = |v: &Option<String>| {
            v.clone()
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
        };
        (norm(&self.scene), norm(&self.factor), norm(&self.function))
    }
    fn exchange_id(&self) -> Option<String> {
        self.exchange_id
            .clone()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
    }

    fn target_id(&self) -> Option<String> {
        self.target_id
            .clone()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
    }
    fn status(&self) -> Option<String> {
        self.status
            .clone()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
    }
}

async fn list_targets_typed(
    pool: web::Data<PgPool>,
    req: HttpRequest,
    q: web::Query<ReadListQuery>,
) -> Result<HttpResponse, AliothError> {
    let visible = parse_visible_ids(&req);
    let out = repositories::list_targets(
        pool.get_ref(),
        q.scenario(),
        q.status(),
        q.search(),
        q.axes(),
        visible.as_deref(),
        q.page(),
        q.page_size(),
    )
    .await?;
    Ok(HttpResponse::Ok().json(ApiResponse::success(out)))
}

async fn list_scenario_events_typed(
    pool: web::Data<PgPool>,
    req: HttpRequest,
    q: web::Query<ReadListQuery>,
) -> Result<HttpResponse, AliothError> {
    let visible = parse_visible_ids(&req);
    let out = repositories::list_scenario_events(
        pool.get_ref(),
        q.scenario(),
        q.search(),
        q.axes(),
        visible.as_deref(),
        q.page(),
        q.page_size(),
    )
    .await?;
    Ok(HttpResponse::Ok().json(ApiResponse::success(out)))
}

async fn list_missions_typed(
    pool: web::Data<PgPool>,
    req: HttpRequest,
    q: web::Query<ReadListQuery>,
) -> Result<HttpResponse, AliothError> {
    let visible = parse_visible_ids(&req);
    let mut out = repositories::list_missions(
        pool.get_ref(),
        q.scenario(),
        q.search(),
        q.axes(),
        visible.as_deref(),
        q.page(),
        q.page_size(),
    )
    .await?;
    attach_mission_environments(pool.get_ref(), &mut out.items).await?;
    crate::intel::attach(pool.get_ref(), &mut out.items).await?;
    Ok(HttpResponse::Ok().json(ApiResponse::success(out)))
}

/// 批量附加任务场所环境现象（天气/地形/地质灾害），避免前端 fan-out join。
async fn attach_mission_environments(
    pool: &PgPool,
    missions: &mut [Mission],
) -> Result<(), AliothError> {
    let place_ids: Vec<i64> = missions
        .iter()
        .filter_map(|m| m.place_id.as_deref().and_then(|v| v.parse::<i64>().ok()))
        .collect();
    let environments = repositories::mission_environments(pool, &place_ids).await?;
    for mission in missions {
        if let Some(id) = mission
            .place_id
            .as_deref()
            .and_then(|v| v.parse::<i64>().ok())
        {
            mission.environment = environments.get(&id).cloned();
        }
    }
    Ok(())
}

async fn list_recon_tasks_typed(
    pool: web::Data<PgPool>,
    req: HttpRequest,
    q: web::Query<ReadListQuery>,
) -> Result<HttpResponse, AliothError> {
    let visible = parse_visible_ids(&req);
    let out = repositories::list_recon_tasks(
        pool.get_ref(),
        q.scenario(),
        q.search(),
        q.axes(),
        visible.as_deref(),
        q.page(),
        q.page_size(),
    )
    .await?;
    Ok(HttpResponse::Ok().json(ApiResponse::success(out)))
}

async fn list_intel_products_typed(
    pool: web::Data<PgPool>,
    req: HttpRequest,
    q: web::Query<ReadListQuery>,
) -> Result<HttpResponse, AliothError> {
    let visible = parse_visible_ids(&req);
    let out = repositories::list_intel_products(
        pool.get_ref(),
        q.scenario(),
        q.search(),
        q.axes(),
        visible.as_deref(),
        q.page(),
        q.page_size(),
    )
    .await?;
    Ok(HttpResponse::Ok().json(ApiResponse::success(out)))
}

async fn list_intel_requirements_typed(
    pool: web::Data<PgPool>,
    req: HttpRequest,
    q: web::Query<ReadListQuery>,
) -> Result<HttpResponse, AliothError> {
    let visible = parse_visible_ids(&req);
    let out = repositories::list_intel_requirements(
        pool.get_ref(),
        q.scenario(),
        q.search(),
        q.axes(),
        visible.as_deref(),
        q.page(),
        q.page_size(),
    )
    .await?;
    Ok(HttpResponse::Ok().json(ApiResponse::success(out)))
}

async fn list_exchanges_typed(
    pool: web::Data<PgPool>,
    req: HttpRequest,
    q: web::Query<ReadListQuery>,
) -> Result<HttpResponse, AliothError> {
    let visible = parse_visible_ids(&req);
    let out = repositories::list_exchanges(
        pool.get_ref(),
        q.scenario(),
        q.search(),
        q.axes(),
        visible.as_deref(),
        q.page(),
        q.page_size(),
    )
    .await?;
    Ok(HttpResponse::Ok().json(ApiResponse::success(out)))
}

async fn list_observations_typed(
    pool: web::Data<PgPool>,
    req: HttpRequest,
    q: web::Query<ReadListQuery>,
) -> Result<HttpResponse, AliothError> {
    let visible = parse_visible_ids(&req);
    let out = repositories::list_observations(
        pool.get_ref(),
        q.scenario(),
        q.exchange_id(),
        q.target_id(),
        q.search(),
        visible.as_deref(),
        q.page(),
        q.page_size(),
    )
    .await?;
    Ok(HttpResponse::Ok().json(ApiResponse::success(out)))
}

/// `GET /observations/fusion?scenarioId=`：多席位回传融合判读（只读派生面）。
///
/// 分组/冲突是确定性计算；LLM 判读未配置或失败时显式降级（`llmConfigured=false` / `llmError`）。
async fn get_observation_fusion(
    pool: web::Data<PgPool>,
    req: HttpRequest,
    query: web::Query<std::collections::HashMap<String, String>>,
) -> Result<HttpResponse, AliothError> {
    let visible = parse_visible_ids(&req);
    let scenario_id = query
        .get("scenarioId")
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty());
    let report = crate::fusion::analyze(pool.get_ref(), scenario_id, visible.as_deref()).await?;
    Ok(HttpResponse::Ok().json(ApiResponse::success(report)))
}

/// `POST /observations/fusion/decisions`：人工裁决（采纳某条上报 / 标记待核）留痕。
async fn create_fusion_decision(
    pool: web::Data<PgPool>,
    req: HttpRequest,
    body: web::Json<crate::fusion::FusionDecisionInput>,
    hub: web::Data<EventHub>,
) -> Result<HttpResponse, AliothError> {
    let user_id = user_of(&req)?;
    let visible = parse_visible_ids(&req);
    let decision = crate::fusion::record_decision(
        pool.get_ref(),
        user_id,
        body.into_inner(),
        visible.as_deref(),
        hub.get_ref(),
    )
    .await?;
    Ok(HttpResponse::Created().json(ApiResponse::success(decision)))
}

/// `GET /missions/{id}/suggestion-verdicts`：资源建议裁定留痕（新→旧）。
async fn list_suggestion_verdicts(
    pool: web::Data<PgPool>,
    path: web::Path<i64>,
) -> Result<HttpResponse, AliothError> {
    let mission_id = path.into_inner();
    let mission = read_entity::<Mission>(pool.get_ref(), mission_id)
        .await?
        .ok_or_else(|| AliothError::NotFound(format!("mission {mission_id} 不存在")))?;
    let items = crate::suggestions::list_verdicts(pool.get_ref(), mission.id).await?;
    Ok(HttpResponse::Ok().json(ApiResponse::success(items)))
}

/// `POST /missions/{id}/suggestion-verdicts`：持久化批准/否决/改派裁定
/// （既有载体 `zc_id_msgs-op_suggestion` + `zc_id_oper-branch_decide` + `zc_id_operation_rr_reason`）。
async fn create_suggestion_verdict(
    pool: web::Data<PgPool>,
    req: HttpRequest,
    path: web::Path<i64>,
    body: web::Json<crate::suggestions::SuggestionVerdictInput>,
    hub: web::Data<EventHub>,
) -> Result<HttpResponse, AliothError> {
    let user_id = user_of(&req)?;
    let verdict = crate::suggestions::record_verdict(
        pool.get_ref(),
        user_id,
        path.into_inner(),
        body.into_inner(),
        hub.get_ref(),
    )
    .await?;
    Ok(HttpResponse::Created().json(ApiResponse::success(verdict)))
}

/// `GET /intel-products/{id}/sources`：来源事件摘要（id/code/occurredAt/type/confidence），
/// 单次服务端读取，前端不做 fan-out join。
async fn get_intel_product_sources(
    pool: web::Data<PgPool>,
    path: web::Path<i64>,
) -> Result<HttpResponse, AliothError> {
    let product_id = path.into_inner();
    let summaries = repositories::intel_source_summaries(pool.get_ref(), product_id).await?;
    Ok(
        HttpResponse::Ok().json(ApiResponse::success(serde_json::json!({
            "productId": product_id.to_string(),
            "items": summaries,
        }))),
    )
}

/// `GET /intel-products/{id}/missions`：按 `intelProductId` 返回已配对的 C2 任务。
async fn get_intel_product_missions(
    pool: web::Data<PgPool>,
    path: web::Path<i64>,
) -> Result<HttpResponse, AliothError> {
    let product_id = path.into_inner();
    let items = repositories::intel_linked_missions(pool.get_ref(), product_id).await?;
    Ok(
        HttpResponse::Ok().json(ApiResponse::success(serde_json::json!({
            "productId": product_id.to_string(),
            "items": items,
        }))),
    )
}

/// `GET /exchanges/loop-status?ids=a,b,c`：批量读取最近一次服务端重校验结果（无 N+1 POST）。
async fn exchange_loop_status(
    pool: web::Data<PgPool>,
    query: web::Query<std::collections::HashMap<String, String>>,
) -> Result<HttpResponse, AliothError> {
    let ids: Vec<String> = query
        .get("ids")
        .map(|s| {
            s.split(',')
                .map(|x| x.trim().to_string())
                .filter(|x| !x.is_empty())
                .take(200)
                .collect()
        })
        .unwrap_or_default();
    let rows = repositories::latest_loop_evaluations(pool.get_ref(), &ids).await?;
    let latest: std::collections::BTreeMap<String, serde_json::Value> = rows.into_iter().collect();
    let items: Vec<serde_json::Value> = ids
        .iter()
        .map(|id| match latest.get(id) {
            Some(payload) => serde_json::json!({
                "exchangeId": id.to_string(),
                "status": payload["status"],
                "details": payload["details"],
                "evaluatedAt": payload["evaluatedAt"],
                "reviewConclusion": payload["reviewConclusion"],
            }),
            None => serde_json::json!({
                "exchangeId": id.to_string(),
                "status": "not_evaluated",
                "details": [],
                "evaluatedAt": null,
                "reviewConclusion": null,
            }),
        })
        .collect();
    Ok(HttpResponse::Ok().json(ApiResponse::success(items)))
}

// ── 路由 ───────────────────────────────────────────────────────────────────

pub fn register(cfg: &mut web::ServiceConfig) {
    extra::register(cfg);
    cfg.service(
        web::scope("/scenarios")
            .route(
                "",
                web::get().to(crud_list::<
                    Scenario,
                    CreateScenarioRequest,
                    UpdateScenarioRequest,
                    repositories::ScenarioRepository,
                    AliothError,
                >),
            )
            .route("", web::post().to(create_scenario))
            .route(
                "/{id:\\d+}",
                web::get().to(crud_get::<
                    Scenario,
                    CreateScenarioRequest,
                    UpdateScenarioRequest,
                    repositories::ScenarioRepository,
                    AliothError,
                >),
            )
            .route(
                "/{id:\\d+}",
                web::put().to(extra::update_with_event::<
                    Scenario,
                    CreateScenarioRequest,
                    UpdateScenarioRequest,
                    repositories::ScenarioRepository,
                >),
            )
            .route(
                "/{id:\\d+}",
                web::delete().to(extra::delete_with_event::<
                    Scenario,
                    CreateScenarioRequest,
                    UpdateScenarioRequest,
                    repositories::ScenarioRepository,
                >),
            )
            .route("/control", web::get().to(scenario_control::get_control))
            .route("/control", web::put().to(scenario_control::update_control))
            .route("/{id:\\d+}/snapshots", web::get().to(list_snapshots))
            .route("/{id:\\d+}/snapshots", web::post().to(create_snapshot))
            .route(
                "/{id:\\d+}/guidance",
                web::get().to(scenario_guidance::get_guidance),
            )
            .route(
                "/{id:\\d+}/guidance",
                web::put().to(scenario_guidance::update_guidance),
            )
            .route("/{id:\\d+}/snapshot-diff", web::get().to(snapshot_diff))
            .route(
                "/{id:\\d+}/audit",
                web::get().to(scenario_audit::get_scenario_audit),
            )
            .route("/{id:\\d+}/replay-export", web::post().to(export_replay)),
    );
    cfg.service(
        web::scope("/targets")
            .route("", web::get().to(list_targets_typed))
            .route("", web::post().to(create_target))
            .route(
                "/{id:\\d+}",
                web::get().to(crud_get::<
                    Target,
                    CreateTargetRequest,
                    UpdateTargetRequest,
                    repositories::TargetRepository,
                    AliothError,
                >),
            )
            .route("/{id:\\d+}", web::put().to(extra::update_target))
            .route(
                "/{id:\\d+}",
                web::delete().to(extra::delete_with_event::<
                    Target,
                    CreateTargetRequest,
                    UpdateTargetRequest,
                    repositories::TargetRepository,
                >),
            )
            .route("/{id:\\d+}/domains", web::get().to(target_domains)),
    );
    cfg.service(
        web::scope("/scenario-events")
            .route("/stream", web::get().to(stream))
            .route("", web::get().to(list_scenario_events_typed))
            .route("", web::post().to(create_scenario_event))
            .route(
                "/{id:\\d+}",
                web::get().to(crud_get::<
                    ScenarioEvent,
                    CreateScenarioEventRequest,
                    UpdateScenarioEventRequest,
                    repositories::ScenarioEventRepository,
                    AliothError,
                >),
            )
            .route(
                "/{id:\\d+}",
                web::put().to(extra::update_with_event::<
                    ScenarioEvent,
                    CreateScenarioEventRequest,
                    UpdateScenarioEventRequest,
                    repositories::ScenarioEventRepository,
                >),
            )
            .route(
                "/{id:\\d+}",
                web::delete().to(extra::delete_with_event::<
                    ScenarioEvent,
                    CreateScenarioEventRequest,
                    UpdateScenarioEventRequest,
                    repositories::ScenarioEventRepository,
                >),
            ),
    );
    cfg.service(
        web::scope("/recon-tasks")
            .route("", web::get().to(list_recon_tasks_typed))
            .route("", web::post().to(create_recon_task))
            .route(
                "/{id:\\d+}",
                web::get().to(crud_get::<
                    ReconTask,
                    CreateReconTaskRequest,
                    UpdateReconTaskRequest,
                    repositories::ReconTaskRepository,
                    AliothError,
                >),
            )
            .route(
                "/{id:\\d+}",
                web::put().to(extra::update_with_event::<
                    ReconTask,
                    CreateReconTaskRequest,
                    UpdateReconTaskRequest,
                    repositories::ReconTaskRepository,
                >),
            )
            .route("/{id:\\d+}/reports", web::get().to(list_recon_reports))
            .route("/{id:\\d+}/reports", web::post().to(create_recon_report)),
    );
    cfg.service(
        web::scope("/intel-products")
            .route("", web::get().to(list_intel_products_typed))
            .route("", web::post().to(create_intel_product))
            .route(
                "/{id:\\d+}",
                web::get().to(crud_get::<
                    IntelProduct,
                    CreateIntelProductRequest,
                    UpdateIntelProductRequest,
                    repositories::IntelProductRepository,
                    AliothError,
                >),
            )
            .route("/{id:\\d+}", web::put().to(extra::update_intel_product))
            .route(
                "/{id:\\d+}/sources",
                web::get().to(get_intel_product_sources),
            )
            .route(
                "/{id:\\d+}/missions",
                web::get().to(get_intel_product_missions),
            ),
    );
    cfg.service(
        web::scope("/intel-requirements")
            .route("", web::get().to(list_intel_requirements_typed))
            .route("", web::post().to(create_intel_requirement))
            .route("/{id:\\d+}", web::get().to(get_intel_requirement))
            .route(
                "/{id:\\d+}",
                web::put().to(extra::update_with_event::<
                    IntelRequirement,
                    CreateIntelRequirementRequest,
                    UpdateIntelRequirementRequest,
                    repositories::IntelRequirementRepository,
                >),
            )
            .route(
                "/{id:\\d+}",
                web::delete().to(extra::delete_intel_requirement),
            ),
    );
    cfg.service(
        web::scope("/missions")
            .route("", web::get().to(list_missions_typed))
            .route("", web::post().to(create_mission))
            .route(
                "/{id:\\d+}",
                web::get().to(crud_get::<
                    Mission,
                    CreateMissionRequest,
                    UpdateMissionRequest,
                    repositories::MissionRepository,
                    AliothError,
                >),
            )
            .route("/{id:\\d+}", web::put().to(extra::update_mission))
            .route(
                "/{id:\\d+}",
                web::delete().to(extra::delete_with_event::<
                    Mission,
                    CreateMissionRequest,
                    UpdateMissionRequest,
                    repositories::MissionRepository,
                >),
            )
            .route(
                "/{id:\\d+}/annotations",
                web::put().to(save_mission_annotations),
            )
            .route("/{id:\\d+}/receipts", web::get().to(list_receipts))
            .route("/{id:\\d+}/receipts", web::post().to(create_receipt))
            .route(
                "/{id:\\d+}/suggestion-verdicts",
                web::get().to(list_suggestion_verdicts),
            )
            .route(
                "/{id:\\d+}/suggestion-verdicts",
                web::post().to(create_suggestion_verdict),
            ),
    );
    cfg.service(web::scope("/mission-receipts").route("", web::post().to(create_mission_receipt)));
    cfg.service(
        web::scope("/exchanges")
            .route("/loop-status", web::get().to(exchange_loop_status))
            .route("", web::get().to(list_exchanges_typed))
            .route("", web::post().to(extra::create_exchange))
            .route(
                "/{id:\\d+}",
                web::get().to(crud_get::<
                    ExchangeRecord,
                    CreateExchangeRequest,
                    UpdateExchangeRequest,
                    repositories::ExchangeRepository,
                    AliothError,
                >),
            )
            .route("/{id:\\d+}", web::put().to(extra::update_exchange)),
    );
    cfg.service(
        web::scope("/observations")
            .route("/fusion", web::get().to(get_observation_fusion))
            .route("/fusion/decisions", web::post().to(create_fusion_decision))
            .route("", web::get().to(list_observations_typed))
            .route("", web::post().to(extra::create_observation))
            .route(
                "/{id:\\d+}",
                web::get().to(crud_get::<
                    Observation,
                    CreateObservationRequest,
                    UpdateObservationRequest,
                    repositories::ObservationRepository,
                    AliothError,
                >),
            )
            .route("/{id:\\d+}", web::put().to(extra::update_observation))
            .route(
                "/{id:\\d+}",
                web::delete().to(extra::delete_with_event::<
                    Observation,
                    CreateObservationRequest,
                    UpdateObservationRequest,
                    repositories::ObservationRepository,
                >),
            )
            .route(
                "/{id:\\d+}/voice",
                web::get().to(extra::get_observation_voice),
            )
            .route(
                "/{id:\\d+}/voice/transcript",
                web::put().to(extra::save_observation_transcript),
            ),
    );
    cfg.service(
        web::scope("/assessments")
            .route("", web::get().to(list_assessments))
            .route("", web::post().to(create_assessment)),
    );
    cfg.service(web::scope("/attrition-rates").route("", web::get().to(list_attrition_rates)));
    cfg.service(
        web::scope("/loop-evaluations")
            .route("", web::get().to(list_loop_evaluations))
            .route("", web::post().to(create_loop_evaluation)),
    );
    cfg.service(web::scope("/replays").route("/{id:\\d+}", web::get().to(get_replay)));
    cfg.service(web::scope("/scenario-snapshots").route(
        "/{id:\\d+}",
        web::get().to(crud_get::<
            ScenarioSnapshot,
            repositories::SnapshotCreate,
            repositories::SnapshotCreate,
            ScenarioSnapshotRepository,
            AliothError,
        >),
    ));
}

async fn target_domains(
    pool: web::Data<PgPool>,
    path: web::Path<i64>,
) -> Result<HttpResponse, AliothError> {
    let out = domains::resolve_domains(pool.get_ref(), path.into_inner()).await?;
    Ok(HttpResponse::Ok().json(out))
}

// 供同模块使用的显式导入（避免未使用告警）
#[allow(unused_imports)]
use crate::quantity as _quantity;
#[allow(unused_imports)]
use quantity as _q;

#[cfg(test)]
mod stream_query_tests {
    use super::StreamQuery;

    /// 想定过滤参数的两种 wire 形态都必须生效：共享前端发 camelCase `scenarioId`，
    /// 服务内调用发 `scenario_id`；只认其一会让真实客户端静默拿到全局流。
    #[test]
    fn scenario_filter_accepts_camel_case_and_snake_case() {
        for wire in ["scenarioId=123", "scenario_id=123"] {
            let query = actix_web::web::Query::<StreamQuery>::from_query(wire)
                .expect("反序列化 StreamQuery");
            assert_eq!(query.scenario_id.as_deref(), Some("123"), "wire={wire}");
        }
        let query =
            actix_web::web::Query::<StreamQuery>::from_query("after=9").expect("仅补发游标");
        assert_eq!(query.scenario_id, None, "未带想定 = 全部可见想定");
    }
}
