//! 增补 handler：通用写径的领域事件包装、观测与交换写入后的回环重算、
//! 观测语音/转写与侦察回报列表。
//!
//! 通用 `PUT`/`DELETE` 一律转交 `crud_update` / `crud_delete`（保留其 NGAC、行级可见性与
//! 扩展钩子），本层只做前置预检与成功后的事件发布，不复制通用写径。

use actix_web::{web, HttpRequest, HttpResponse};
use common::{AliothError, ApiResponse};
use crud::ext_hooks::{AppContext, AppExtensionRegistry};
use crud::handler::{crud_delete, crud_update, register_created_resource_ngac};
use crud::{AliothDbEntity, AliothRepository};
use serde::de::DeserializeOwned;
use serde::Serialize;
use sqlx::PgPool;

use super::user_of;
use crate::events::EventHub;
use crate::governance;
use crate::loop_eval;
use crate::models::*;
use crate::repositories::{self, read_entity};

/// 事件名里的实体种类（与 `create_handler!` 使用的字面量一致）。
pub(super) trait EventKind: AliothDbEntity + ScenarioScoped + Serialize {
    const KIND: &'static str;
}

macro_rules! event_kinds {
    ($($entity:ty => $kind:literal),+ $(,)?) => {
        $(impl EventKind for $entity {
            const KIND: &'static str = $kind;
        })+
    };
}

event_kinds!(
    Scenario => "scenario",
    Target => "target",
    ScenarioEvent => "scenario-event",
    ReconTask => "recon-task",
    IntelProduct => "intel-product",
    IntelRequirement => "intel-requirement",
    Mission => "mission",
    Observation => "observation",
    ExchangeRecord => "exchange",
);

/// 写入成功后发布领域事件。
async fn publish(
    pool: &PgPool,
    hub: &EventHub,
    user_id: i64,
    kind: &str,
    action: &str,
    id: i64,
    scenario: Option<&str>,
) -> Result<(), AliothError> {
    hub.emit(
        pool,
        kind,
        action,
        id,
        scenario,
        user_id,
        None,
        serde_json::json!({}),
    )
    .await?;
    Ok(())
}

/// `PUT /<entity>/{id}` + 领域事件：通用更新后发布 `updated`。
pub(super) async fn update_with_event<E, C, U, R>(
    pool: web::Data<PgPool>,
    registry: Option<web::Data<AppExtensionRegistry>>,
    app_ctx: Option<web::Data<AppContext>>,
    req: HttpRequest,
    path: web::Path<i64>,
    body: web::Json<serde_json::Value>,
    hub: web::Data<EventHub>,
) -> Result<HttpResponse, AliothError>
where
    E: EventKind + 'static,
    C: Send + Sync + 'static,
    U: DeserializeOwned + Send + Sync + 'static,
    R: AliothRepository<E, C, U, AliothError> + From<PgPool>,
{
    let id = *path;
    let user_id = user_of(&req)?;
    let scope = read_entity::<E>(pool.get_ref(), id)
        .await?
        .and_then(|item| item.scenario_scope());
    let resp =
        crud_update::<E, C, U, R, AliothError>(pool.clone(), registry, app_ctx, req, path, body)
            .await?;
    publish(
        pool.get_ref(),
        &hub,
        user_id,
        E::KIND,
        "updated",
        id,
        scope.as_deref(),
    )
    .await?;
    Ok(resp)
}

/// `DELETE /<entity>/{id}` + 领域事件：通用软删除后发布 `deleted`。
pub(super) async fn delete_with_event<E, C, U, R>(
    pool: web::Data<PgPool>,
    registry: Option<web::Data<AppExtensionRegistry>>,
    app_ctx: Option<web::Data<AppContext>>,
    req: HttpRequest,
    path: web::Path<i64>,
    hub: web::Data<EventHub>,
) -> Result<HttpResponse, AliothError>
where
    E: EventKind + 'static,
    C: Send + Sync + 'static,
    U: Send + Sync + 'static,
    R: AliothRepository<E, C, U, AliothError> + From<PgPool>,
{
    let id = *path;
    let user_id = user_of(&req)?;
    let scope = read_entity::<E>(pool.get_ref(), id)
        .await?
        .and_then(|item| item.scenario_scope());
    let resp =
        crud_delete::<E, C, U, R, AliothError>(pool.clone(), registry, app_ctx, req, path).await?;
    publish(
        pool.get_ref(),
        &hub,
        user_id,
        E::KIND,
        "deleted",
        id,
        scope.as_deref(),
    )
    .await?;
    Ok(resp)
}

/// `DELETE /intel-requirements/{id}`：被任务/产品引用时 409，否则通用软删除 + 事件。
pub async fn delete_intel_requirement(
    pool: web::Data<PgPool>,
    registry: Option<web::Data<AppExtensionRegistry>>,
    app_ctx: Option<web::Data<AppContext>>,
    req: HttpRequest,
    path: web::Path<i64>,
    hub: web::Data<EventHub>,
) -> Result<HttpResponse, AliothError> {
    let id = *path;
    if read_entity::<IntelRequirement>(pool.get_ref(), id)
        .await?
        .is_none()
    {
        return Err(AliothError::NotFound(format!(
            "intel requirement {id} 不存在"
        )));
    }
    let (tasks, products) =
        repositories::intel_requirement_reference_counts(pool.get_ref(), id).await?;
    if tasks > 0 || products > 0 {
        return Err(AliothError::Conflict(format!(
            "情报需求被引用，不可删除：任务 {tasks} 项、产品 {products} 项"
        )));
    }
    delete_with_event::<
        IntelRequirement,
        CreateIntelRequirementRequest,
        UpdateIntelRequirementRequest,
        repositories::IntelRequirementRepository,
    >(pool, registry, app_ctx, req, path, hub)
    .await
}

/// `PUT /missions/{id}`：notice 校验 → 通用更新 → 事件。
pub async fn update_mission(
    pool: web::Data<PgPool>,
    registry: Option<web::Data<AppExtensionRegistry>>,
    app_ctx: Option<web::Data<AppContext>>,
    req: HttpRequest,
    path: web::Path<i64>,
    body: web::Json<serde_json::Value>,
    hub: web::Data<EventHub>,
) -> Result<HttpResponse, AliothError> {
    let id = *path;
    let user_id = user_of(&req)?;
    let existing = read_entity::<Mission>(pool.get_ref(), id).await?;
    if let Some(value) = body.get("notice") {
        let text = value
            .as_str()
            .ok_or_else(|| AliothError::BadRequest("任务摘要（notice）必须是字符串".into()))?;
        governance::validate_mission_notice(
            Some(text),
            existing
                .as_ref()
                .and_then(|mission| mission.code.as_deref()),
        )?;
    }
    let scope = existing.and_then(|mission| mission.scenario_scope());
    let resp = crud_update::<
        Mission,
        CreateMissionRequest,
        UpdateMissionRequest,
        repositories::MissionRepository,
        AliothError,
    >(pool.clone(), registry, app_ctx, req, path, body)
    .await?;
    publish(
        pool.get_ref(),
        &hub,
        user_id,
        "mission",
        "updated",
        id,
        scope.as_deref(),
    )
    .await?;
    Ok(resp)
}

/// `PUT /targets/{id}`：阶段不可经 `PUT` 修改 → 通用更新 → 事件。
pub async fn update_target(
    pool: web::Data<PgPool>,
    registry: Option<web::Data<AppExtensionRegistry>>,
    app_ctx: Option<web::Data<AppContext>>,
    req: HttpRequest,
    path: web::Path<i64>,
    body: web::Json<serde_json::Value>,
    hub: web::Data<EventHub>,
) -> Result<HttpResponse, AliothError> {
    let id = *path;
    let user_id = user_of(&req)?;
    let existing = read_entity::<Target>(pool.get_ref(), id).await?;
    let scope = existing.and_then(|target| target.scenario_scope());
    let resp = crud_update::<
        Target,
        CreateTargetRequest,
        UpdateTargetRequest,
        repositories::TargetRepository,
        AliothError,
    >(pool.clone(), registry, app_ctx, req, path, body)
    .await?;
    publish(
        pool.get_ref(),
        &hub,
        user_id,
        "target",
        "updated",
        id,
        scope.as_deref(),
    )
    .await?;
    Ok(resp)
}

/// `PUT /intel-products/{id}`：复核结论不得经 `PUT` 写入 → 通用更新 → 事件。
pub async fn update_intel_product(
    pool: web::Data<PgPool>,
    registry: Option<web::Data<AppExtensionRegistry>>,
    app_ctx: Option<web::Data<AppContext>>,
    req: HttpRequest,
    path: web::Path<i64>,
    body: web::Json<serde_json::Value>,
    hub: web::Data<EventHub>,
) -> Result<HttpResponse, AliothError> {
    let id = *path;
    let user_id = user_of(&req)?;
    let scope = read_entity::<IntelProduct>(pool.get_ref(), id)
        .await?
        .and_then(|item| item.scenario_scope());
    let resp = crud_update::<
        IntelProduct,
        CreateIntelProductRequest,
        UpdateIntelProductRequest,
        repositories::IntelProductRepository,
        AliothError,
    >(pool.clone(), registry, app_ctx, req, path, body)
    .await?;
    publish(
        pool.get_ref(),
        &hub,
        user_id,
        "intel-product",
        "updated",
        id,
        scope.as_deref(),
    )
    .await?;
    Ok(resp)
}

fn trimmed_text(value: Option<&str>) -> Option<String> {
    value
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

fn picked_text(patch: &Option<String>, existing: Option<&str>) -> Option<String> {
    trimmed_text(patch.as_deref()).or_else(|| trimmed_text(existing))
}

fn ensure_same_scenario(
    label: &str,
    owner: Option<&str>,
    scenario: &str,
) -> Result<(), AliothError> {
    match trimmed_text(owner) {
        Some(found) if found == scenario => Ok(()),
        Some(found) => Err(AliothError::BadRequest(format!(
            "{label}属于想定 {found}，与观测想定 {scenario} 不一致"
        ))),
        None => Err(AliothError::BadRequest(format!(
            "{label}未归属想定，不能挂到想定 {scenario} 的观测"
        ))),
    }
}

/// 观测写径的想定归属校验：scenarioId 必填（更新可沿用旧值但不可改），
/// 显式或既有的 mission / exchange / target 必须与观测同想定。
async fn validate_observation_scope(
    pool: &PgPool,
    dto: &CreateObservationRequest,
    existing: Option<&Observation>,
) -> Result<String, AliothError> {
    let old_scenario = existing.and_then(|item| trimmed_text(item.scenario_id.as_deref()));
    let requested = trimmed_text(dto.scenario_id.as_deref());
    let scenario = match (requested, old_scenario) {
        (Some(requested), Some(old)) if requested != old => {
            return Err(AliothError::BadRequest(format!(
                "观测归属想定不可变更（{old} → {requested}）"
            )));
        }
        (Some(requested), _) => requested,
        (None, Some(old)) => old,
        (None, None) => {
            return Err(AliothError::BadRequest(
                "观测必须归属想定（scenarioId）".into(),
            ));
        }
    };
    if let Ok(id) = scenario.parse::<i64>() {
        if read_entity::<Scenario>(pool, id).await?.is_none() {
            return Err(AliothError::BadRequest(format!(
                "想定 {scenario} 不存在或不属于 C4D 分区"
            )));
        }
    } else {
        return Err(AliothError::BadRequest(format!(
            "scenarioId 非法：{scenario}"
        )));
    }

    let mission = picked_text(
        &dto.mission_id,
        existing.and_then(|item| item.mission_id.as_deref()),
    );
    if let Some(raw) = mission {
        let id = raw
            .parse::<i64>()
            .map_err(|_| AliothError::BadRequest(format!("missionId 非法：{raw}")))?;
        let row = read_entity::<Mission>(pool, id)
            .await?
            .ok_or_else(|| AliothError::BadRequest(format!("任务不存在：{raw}")))?;
        ensure_same_scenario("任务", row.scenario_id.as_deref(), &scenario)?;
    }

    let exchange = picked_text(
        &dto.exchange_id,
        existing.and_then(|item| item.exchange_id.as_deref()),
    );
    if let Some(raw) = exchange {
        let id = raw
            .parse::<i64>()
            .map_err(|_| AliothError::BadRequest(format!("exchangeId 非法：{raw}")))?;
        let row = read_entity::<ExchangeRecord>(pool, id)
            .await?
            .ok_or_else(|| AliothError::BadRequest(format!("交换不存在：{raw}")))?;
        ensure_same_scenario("交换", row.scenario_id.as_deref(), &scenario)?;
    }

    let target = picked_text(
        &dto.target_id,
        existing.and_then(|item| item.target_id.as_deref()),
    );
    if let Some(raw) = target {
        let id = raw
            .parse::<i64>()
            .map_err(|_| AliothError::BadRequest(format!("targetId 非法：{raw}")))?;
        let row = read_entity::<Target>(pool, id)
            .await?
            .ok_or_else(|| AliothError::BadRequest(format!("目标不存在：{raw}")))?;
        ensure_same_scenario("目标", row.scenario_id.as_deref(), &scenario)?;
    }
    Ok(scenario)
}

/// `POST /observations` 的共享写径（HTTP handler 与 v-command-link 桥共用）。
pub async fn create_observation_for_user(
    pool: &PgPool,
    user_id: i64,
    dto: CreateObservationRequest,
    hub: &EventHub,
) -> Result<serde_json::Value, AliothError> {
    create_observation_with_status(pool, user_id, dto, hub)
        .await
        .map(|(value, _)| value)
}

/// 观测共享写径（含 `clientRequestId` 幂等）：返回 `(DTO, 是否首次创建)`。
///
/// 幂等域 = `(actor user_id, kind="observations", clientRequestId)`，落 `meta.c4d.clientRequestId`；
/// 重复命中返回既有行（HTTP 200）且不新增行/事件/回环重算；未携带 key 走原路径。
pub async fn create_observation_with_status(
    pool: &PgPool,
    user_id: i64,
    mut dto: CreateObservationRequest,
    hub: &EventHub,
) -> Result<(serde_json::Value, bool), AliothError> {
    let key = super::normalize_client_request_id(dto.client_request_id.as_deref())?;
    dto.client_request_id = key.clone();
    let lock_tx = if let Some(key) = key.as_deref() {
        let mut tx = pool.begin().await.map_err(AliothError::from_sqlx)?;
        repositories::lock_client_request(&mut tx, user_id, "observations", key).await?;
        if let Some(existing_id) =
            repositories::observation_client_request_duplicate(&mut tx, user_id, key).await?
        {
            tx.commit().await.map_err(AliothError::from_sqlx)?;
            let existing = read_entity::<Observation>(pool, existing_id)
                .await?
                .ok_or_else(|| {
                    AliothError::NotFound(format!("observation {existing_id} 不存在"))
                })?;
            let value = serde_json::to_value(existing).map_err(AliothError::from)?;
            return Ok((value, false));
        }
        Some(tx)
    } else {
        None
    };
    // 交换归属单源：显式 exchangeId 优先；仅给 missionId 时由任务派生，live 回传才能参与回环重校验。
    if dto
        .exchange_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .is_none()
    {
        if let Some(mission_id) = dto
            .mission_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .and_then(|raw| raw.parse::<i64>().ok())
        {
            if let Some(mission) = read_entity::<Mission>(pool, mission_id).await? {
                dto.exchange_id = mission.exchange_id;
            }
        }
    }
    validate_voice(dto.voice.as_ref())?;
    let scenario = validate_observation_scope(pool, &dto, None).await?;
    dto.scenario_id = Some(scenario);
    let item = repositories::ObservationRepository::from(pool.clone())
        .create(dto, user_id)
        .await?;
    // NGAC 行级锚点（与平台通用创建径 `crud_create` 同式）：创建者的读写权由判定时刻派生，但列表可见集按锚点的
    // `resource_type` 枚举——不登记，席位就在观测列表里看不到自己刚上报的观测。锚点零授权语义、不扇出关联；
    // 登记失败只记日志、不影响创建结果（平台函数语义）。
    register_created_resource_ngac::<Observation>(pool, item.id, user_id).await;
    let hub_data = web::Data::new(hub.clone());
    publish(
        pool,
        &hub_data,
        user_id,
        "observation",
        "created",
        item.id,
        item.scenario_scope().as_deref(),
    )
    .await?;
    loop_eval::reevaluate_after_write(pool, hub, user_id, item.exchange_id.as_deref()).await;
    if let Some(tx) = lock_tx {
        tx.commit().await.map_err(AliothError::from_sqlx)?;
    }
    let value = serde_json::to_value(item).map_err(AliothError::from)?;
    Ok((value, true))
}

/// `POST /observations`：创建 → 事件 → 所属交换的回环重算。
pub async fn create_observation(
    pool: web::Data<PgPool>,
    req: HttpRequest,
    body: web::Json<serde_json::Value>,
    hub: web::Data<EventHub>,
) -> Result<HttpResponse, AliothError> {
    let user_id = user_of(&req)?;
    let dto: CreateObservationRequest = serde_json::from_value(body.into_inner())
        .map_err(|e| AliothError::BadRequest(format!("请求 DTO 非法：{e}")))?;
    let (value, created) =
        create_observation_with_status(pool.get_ref(), user_id, dto, hub.get_ref()).await?;
    Ok(if created {
        HttpResponse::Created().json(value)
    } else {
        HttpResponse::Ok().json(value)
    })
}

/// 内嵌语音载荷上限：2 MiB（base64 后约 1.5 MiB 原始音频）。
/// 只约束内嵌 `base64` 形态；文件引用形态（`fileId`）的音频本体由平台文件接口的上限约束。
/// 本服务路由未放宽 `Json` 提取器的载荷上限：经 HTTP 时超过该上限的请求体先被提取器以 413 拒绝，
/// 到不了这里；这里的判定是共享写径的不变量（v-command-link 桥不经 HTTP 直接调用）。
const VOICE_MAX_BYTES: usize = 2 * 1024 * 1024;

/// `voice` 的两种互斥形态校验（add-voice-file-attachment）：文件引用 `fileId` / 内嵌 `base64`。
///
/// `voice` 是原样透传路径（不经 `serde_zuid`）：`fileId` 是平台文件 id（zuid 量级），number 会被原样
/// 持久化并在 JS 消费端截断，所以只接受非空 string（`ID_JSON_PRECISION.md` 规则 4）。
/// 只做形态校验，不校验文件是否存在（与 `attachments` 口径一致）。
fn validate_voice(voice: Option<&serde_json::Value>) -> Result<(), AliothError> {
    let Some(value) = voice else { return Ok(()) };
    // `voice: null` = 不带语音（通用更新用它清除），与缺省同义。
    if value.is_null() {
        return Ok(());
    }
    let Some(object) = value.as_object() else {
        return Err(AliothError::BadRequest(
            "语音载荷必须是对象，并携带 fileId 或 base64".into(),
        ));
    };
    let present = |key: &str| object.get(key).is_some_and(|v| !v.is_null());
    let (has_file_id, has_base64) = (present("fileId"), present("base64"));
    match (has_file_id, has_base64) {
        (true, true) => {
            return Err(AliothError::BadRequest(
                "语音载荷不能同时携带 fileId 与 base64".into(),
            ));
        }
        (false, false) => {
            return Err(AliothError::BadRequest(
                "语音载荷必须携带 fileId 或 base64".into(),
            ));
        }
        _ => {}
    }
    if has_file_id {
        if !matches!(
            object.get("fileId"),
            Some(serde_json::Value::String(s)) if !s.trim().is_empty()
        ) {
            return Err(AliothError::BadRequest(
                "语音载荷的 fileId 必须是非空 string".into(),
            ));
        }
        return Ok(());
    }
    let size = serde_json::to_vec(value).map(|v| v.len()).unwrap_or(0);
    if size > VOICE_MAX_BYTES {
        return Err(AliothError::BadRequest(format!(
            "语音载荷超过上限（{} > {} 字节）",
            size, VOICE_MAX_BYTES
        )));
    }
    Ok(())
}

/// 观测行级可见性前置（与 `crud_get` / `crud_update` 的 RLS 口径一致）。
///
/// 语音载荷与转写文本都属于观测行内容，不能被绕过 `X-Visible-Ids` 的裸读/裸写取到。
/// 读径的 NGAC 由 Gateway PEP（`observations:{id}` × `read`）在边缘判定，与所有 sibling GET 一致。
fn ensure_observation_visible(req: &HttpRequest, id: i64) -> Result<(), AliothError> {
    if let Some(visible) = crud::handler::parse_visible_ids(req) {
        if !visible.contains(&id) {
            return Err(AliothError::NotFound(format!("观测不存在: {id}")));
        }
    }
    Ok(())
}

/// 观测写径前置：NGAC 行级判定（`update`）+ `X-Visible-Ids`（与 `crud_update` 同口径）。
async fn require_observation_write(
    pool: &PgPool,
    req: &HttpRequest,
    user_id: i64,
    id: i64,
) -> Result<(), AliothError> {
    common::permissions::require_resource_access(
        pool,
        user_id,
        <Observation as crud::AliothDbEntity>::NGAC_RESOURCE_TYPE,
        id,
        "update",
    )
    .await?;
    ensure_observation_visible(req, id)
}

/// `GET /observations/{id}/voice`：取完整 `voice` 对象（列表投影已剔除 base64）。
///
/// 内嵌形态在此返回 base64 本体；文件引用形态只含元数据与 `fileId`，音频本体经平台文件接口取。
pub async fn get_observation_voice(
    pool: web::Data<PgPool>,
    req: HttpRequest,
    path: web::Path<i64>,
) -> Result<HttpResponse, AliothError> {
    let _user = user_of(&req)?;
    let id = path.into_inner();
    ensure_observation_visible(&req, id)?;
    read_entity::<Observation>(pool.get_ref(), id)
        .await?
        .ok_or_else(|| AliothError::NotFound(format!("观测不存在: {id}")))?;
    let Some(voice) = repositories::fetch_voice_payload(pool.get_ref(), id).await? else {
        return Err(AliothError::NotFound("该观测没有语音载荷".into()));
    };
    Ok(HttpResponse::Ok().json(voice))
}

#[derive(Debug, serde::Deserialize)]
pub struct VoiceTranscriptRequest {
    pub text: String,
}

/// `PUT /observations/{id}/voice/transcript`：把转写文本并入 `meta.c4d.voice.transcript`。
///
/// 用 PUT（Gateway `method_to_action`: PUT → `update` on `observations:{id}`）；POST 会被映射成
/// `create`，对只有 update 权的账号误 403。
pub async fn save_observation_transcript(
    pool: web::Data<PgPool>,
    req: HttpRequest,
    path: web::Path<i64>,
    body: web::Json<VoiceTranscriptRequest>,
    hub: web::Data<EventHub>,
) -> Result<HttpResponse, AliothError> {
    let user_id = user_of(&req)?;
    let id = path.into_inner();
    let text = body.text.trim().to_string();
    if text.is_empty() {
        return Err(AliothError::BadRequest("转写文本为空".into()));
    }
    if text.chars().count() > 4000 {
        return Err(AliothError::BadRequest("转写文本超过 4000 字".into()));
    }
    require_observation_write(pool.get_ref(), &req, user_id, id).await?;
    let observation = read_entity::<Observation>(pool.get_ref(), id)
        .await?
        .ok_or_else(|| AliothError::NotFound(format!("观测不存在: {id}")))?;
    let voice = repositories::save_voice_transcript(pool.get_ref(), id, &text).await?;
    let Some(voice) = voice else {
        return Err(AliothError::NotFound("该观测没有语音载荷".into()));
    };
    publish(
        pool.get_ref(),
        &hub,
        user_id,
        "observation",
        "updated",
        id,
        observation.scenario_id.as_deref(),
    )
    .await?;
    Ok(HttpResponse::Ok().json(voice))
}

/// `PUT /observations/{id}`：通用更新 → 事件 → 所属交换的回环重算。
pub async fn update_observation(
    pool: web::Data<PgPool>,
    registry: Option<web::Data<AppExtensionRegistry>>,
    app_ctx: Option<web::Data<AppContext>>,
    req: HttpRequest,
    path: web::Path<i64>,
    body: web::Json<serde_json::Value>,
    hub: web::Data<EventHub>,
) -> Result<HttpResponse, AliothError> {
    let id = *path;
    let user_id = user_of(&req)?;
    let existing = read_entity::<Observation>(pool.get_ref(), id)
        .await?
        .ok_or_else(|| AliothError::NotFound(format!("观测不存在: {id}")))?;
    // 通用更新同样能写 `voice`：形态与内嵌上限与创建写径同一校验，不留绕过口。
    validate_voice(body.get("voice"))?;
    // 部分更新语义与其它实体一致：显式校验想定归属与引用一致性，避免跨想定写入。
    let patch: UpdateObservationRequest = serde_json::from_value(body.clone())
        .map_err(|e| AliothError::BadRequest(format!("请求 DTO 非法：{e}")))?;
    let effective_scenario =
        validate_observation_scope(pool.get_ref(), &patch, Some(&existing)).await?;
    let resp = crud_update::<
        Observation,
        CreateObservationRequest,
        UpdateObservationRequest,
        repositories::ObservationRepository,
        AliothError,
    >(pool.clone(), registry, app_ctx, req, path, body)
    .await?;
    publish(
        pool.get_ref(),
        &hub,
        user_id,
        "observation",
        "updated",
        id,
        Some(effective_scenario.as_str()),
    )
    .await?;
    let exchange = read_entity::<Observation>(pool.get_ref(), id)
        .await?
        .and_then(|item| item.exchange_id);
    loop_eval::reevaluate_after_write(pool.get_ref(), &hub, user_id, exchange.as_deref()).await;
    Ok(resp)
}

/// `POST /exchanges`：创建 → 事件 → 回环重算。
pub async fn create_exchange(
    pool: web::Data<PgPool>,
    req: HttpRequest,
    body: web::Json<serde_json::Value>,
    hub: web::Data<EventHub>,
) -> Result<HttpResponse, AliothError> {
    let user_id = user_of(&req)?;
    let dto: CreateExchangeRequest = serde_json::from_value(body.into_inner())
        .map_err(|e| AliothError::BadRequest(format!("请求 DTO 非法：{e}")))?;
    let item = repositories::ExchangeRepository::from(pool.get_ref().clone())
        .create(dto, user_id)
        .await?;
    publish(
        pool.get_ref(),
        &hub,
        user_id,
        "exchange",
        "created",
        item.id,
        item.scenario_scope().as_deref(),
    )
    .await?;
    loop_eval::reevaluate_after_write(pool.get_ref(), &hub, user_id, Some(&item.id.to_string()))
        .await;
    Ok(HttpResponse::Created().json(item))
}

/// `PUT /exchanges/{id}`：通用更新 → 事件 → 回环重算。
pub async fn update_exchange(
    pool: web::Data<PgPool>,
    registry: Option<web::Data<AppExtensionRegistry>>,
    app_ctx: Option<web::Data<AppContext>>,
    req: HttpRequest,
    path: web::Path<i64>,
    body: web::Json<serde_json::Value>,
    hub: web::Data<EventHub>,
) -> Result<HttpResponse, AliothError> {
    let id = *path;
    let user_id = user_of(&req)?;
    let scope = read_entity::<ExchangeRecord>(pool.get_ref(), id)
        .await?
        .and_then(|item| item.scenario_scope());
    let resp = crud_update::<
        ExchangeRecord,
        CreateExchangeRequest,
        UpdateExchangeRequest,
        repositories::ExchangeRepository,
        AliothError,
    >(pool.clone(), registry, app_ctx, req, path, body)
    .await?;
    publish(
        pool.get_ref(),
        &hub,
        user_id,
        "exchange",
        "updated",
        id,
        scope.as_deref(),
    )
    .await?;
    loop_eval::reevaluate_after_write(pool.get_ref(), &hub, user_id, Some(&id.to_string())).await;
    Ok(resp)
}

/// `GET /recon-reports?scenarioId=&search=&page=&pageSize=`：侦察回报列表（情报来源选择器与交接核对）。
async fn list_recon_reports(
    pool: web::Data<PgPool>,
    q: web::Query<super::ReadListQuery>,
) -> Result<HttpResponse, AliothError> {
    let out = repositories::recon_reports_by_scenario(
        pool.get_ref(),
        q.scenario(),
        q.search(),
        q.page(),
        q.page_size(),
    )
    .await?;
    Ok(HttpResponse::Ok().json(ApiResponse::success(out)))
}

/// 本模块自持的路由（其余端点挂在 `handlers::register` 的既有 scope 下）。
pub fn register(cfg: &mut web::ServiceConfig) {
    cfg.service(web::scope("/recon-reports").route("", web::get().to(list_recon_reports)));
}

#[cfg(test)]
mod voice_form_tests {
    use super::{validate_voice, VOICE_MAX_BYTES};
    use common::AliothError;
    use serde_json::json;

    fn inline(base64: String) -> serde_json::Value {
        json!({
            "format": "wav",
            "mime": "audio/wav",
            "durationSec": 3.4,
            "bytes": 1234,
            "capturedAt": "2026-12-20T05:00:05Z",
            "base64": base64
        })
    }

    #[test]
    fn file_reference_accepts_non_empty_string_only() {
        assert!(validate_voice(Some(&json!({"fileId": "3588000000000000123"}))).is_ok());
        assert!(validate_voice(Some(&json!({"fileId": 3_588_000_000_000_000_i64}))).is_err());
        assert!(validate_voice(Some(&json!({"fileId": ""}))).is_err());
        assert!(validate_voice(Some(&json!({"fileId": "  "}))).is_err());
        assert!(validate_voice(Some(&json!({"fileId": serde_json::Value::Null}))).is_err());
    }

    #[test]
    fn file_reference_is_not_bound_by_the_inline_limit() {
        // 2 MiB 只约束内嵌 base64：文件引用即使元数据很大也不按体积拒绝。
        let reference =
            json!({"fileId": "3588000000000000123", "padding": "A".repeat(VOICE_MAX_BYTES)});
        assert!(serde_json::to_vec(&reference).unwrap().len() > VOICE_MAX_BYTES);
        assert!(validate_voice(Some(&reference)).is_ok());
    }

    #[test]
    fn two_forms_are_mutually_exclusive_and_one_is_required() {
        let both = json!({"fileId": "3588000000000000123", "base64": "AAAAGGZ0eXBpc29t"});
        assert!(validate_voice(Some(&both)).is_err());
        assert!(validate_voice(Some(&json!({}))).is_err());
        assert!(validate_voice(Some(&json!({"base64": serde_json::Value::Null}))).is_err());
        assert!(validate_voice(Some(&json!("voice/1/pcs"))).is_err());
    }

    #[test]
    fn absence_including_null_is_not_a_payload() {
        assert!(validate_voice(None).is_ok());
        assert!(validate_voice(Some(&serde_json::Value::Null)).is_ok());
    }

    #[test]
    fn inline_form_keeps_the_two_mib_limit() {
        // 恰好不超上限：接受。
        let fits = inline("A".repeat(VOICE_MAX_BYTES - 128));
        let size = serde_json::to_vec(&fits).unwrap().len();
        assert!(size <= VOICE_MAX_BYTES, "{size}");
        assert!(validate_voice(Some(&fits)).is_ok());
        // 超过上限：400，且报文给出实测大小。
        let oversized = inline("A".repeat(VOICE_MAX_BYTES));
        match validate_voice(Some(&oversized)).expect_err("超限必须拒绝") {
            AliothError::BadRequest(message) => {
                assert!(message.contains("语音载荷超过上限"), "{message}");
            }
            other => panic!("unexpected error: {other:?}"),
        }
    }
}
