//! 共享想定与焦点控制快照端点（`GET/PUT /scenarios/control`）。
//!
//! 存储 = `isahl."zc_id_even-log"` 的 append-only `C4D-CTRL` 行（`timeline.c4d` 存快照，零 DDL）。
//! 写入用事务级 advisory lock + `baseUpdatedAt` 乐观并发，冲突 409 不落行不发事件。

use actix_web::{web, HttpRequest, HttpResponse};
use common::AliothError;
use sqlx::PgPool;

use super::user_of;
use crate::events::EventHub;
use crate::repositories::{self, ScenarioControlWrite};

/// `GET /scenarios/control`：最新控制快照；无控制 ⇒ `{control: null}`。
pub(super) async fn get_control(pool: web::Data<PgPool>) -> Result<HttpResponse, AliothError> {
    let control = repositories::scenario_control_latest(pool.get_ref()).await?;
    Ok(HttpResponse::Ok().json(serde_json::json!({"control": control})))
}

/// `PUT /scenarios/control`：整份覆盖 `activeScenarioId` / `focus`，以 `baseUpdatedAt` 乐观并发。
pub(super) async fn update_control(
    pool: web::Data<PgPool>,
    req: HttpRequest,
    body: web::Json<serde_json::Value>,
    hub: web::Data<EventHub>,
) -> Result<HttpResponse, AliothError> {
    let user_id = user_of(&req)?;
    let body = body.into_inner();
    let object = body
        .as_object()
        .ok_or_else(|| AliothError::BadRequest("控制请求体必须是 JSON 对象".into()))?;

    // (2) activeScenarioId：非空 string 且指向存在未删除的 C4D-SCN 想定。
    let active_scenario_id = object
        .get("activeScenarioId")
        .and_then(serde_json::Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .ok_or_else(|| AliothError::BadRequest("activeScenarioId 必须是非空字符串".into()))?;
    let active_id: i64 = active_scenario_id.parse().map_err(|_| {
        AliothError::BadRequest(format!("activeScenarioId 非法：{active_scenario_id}"))
    })?;
    if !repositories::scenario_exists_alive(pool.get_ref(), active_id).await? {
        return Err(AliothError::BadRequest(format!(
            "activeScenarioId {active_scenario_id} 不存在或不属于 C4D-SCN 分区"
        )));
    }

    // (3) focus 校验与归一。
    let focus = normalize_focus(
        pool.get_ref(),
        active_id,
        active_scenario_id,
        object.get("focus"),
    )
    .await?;

    // (4) baseUpdatedAt：string 或 null；匹配与写入在事务锁内完成。
    let base_updated_at = match object.get("baseUpdatedAt") {
        None | Some(serde_json::Value::Null) => None,
        Some(serde_json::Value::String(value)) => Some(value.as_str()),
        Some(_) => {
            return Err(AliothError::BadRequest(
                "baseUpdatedAt 必须是字符串或 null".into(),
            ))
        }
    };

    match repositories::write_scenario_control(
        pool.get_ref(),
        active_scenario_id,
        focus.clone(),
        base_updated_at,
        user_id,
    )
    .await?
    {
        ScenarioControlWrite::Conflict { current_updated_at } => {
            Err(AliothError::Conflict(format!(
                "控制已被更新（当前 updatedAt = {}），请重新读取后再写入",
                current_updated_at.as_deref().unwrap_or("null")
            )))
        }
        ScenarioControlWrite::Created { id, snapshot } => {
            hub.emit(
                pool.get_ref(),
                "scenario-control",
                "updated",
                id,
                Some(active_scenario_id),
                user_id,
                None,
                serde_json::json!({
                    "scenarioId": active_scenario_id, // id-json-ok: 值本身已是 &str
                    "entityId": id.to_string(),
                    "activeScenarioId": active_scenario_id, // id-json-ok: 值本身已是 &str
                    "focus": snapshot.get("focus"),
                    "control": snapshot,
                }),
            )
            .await?;
            Ok(HttpResponse::Ok().json(serde_json::json!({"control": snapshot})))
        }
    }
}

async fn normalize_focus(
    pool: &PgPool,
    active_id: i64,
    active_scenario_id: &str,
    raw: Option<&serde_json::Value>,
) -> Result<Option<serde_json::Value>, AliothError> {
    let Some(value) = raw else { return Ok(None) };
    if value.is_null() {
        return Ok(None);
    }
    let object = value
        .as_object()
        .ok_or_else(|| AliothError::BadRequest("focus 必须是对象或 null".into()))?;
    let kind = object
        .get("kind")
        .and_then(serde_json::Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .ok_or_else(|| AliothError::BadRequest("focus.kind 缺失或非法".into()))?;
    match kind {
        "none" => {
            if !matches!(object.get("id"), None | Some(serde_json::Value::Null)) {
                return Err(AliothError::BadRequest(
                    "focus.kind=none 时 id 必须为 null".into(),
                ));
            }
            Ok(Some(serde_json::json!({"kind": "none", "id": null}))) // id-json-ok: kind=none 时 id 显式为 null
        }
        "target" | "mission" => {
            let raw_id = object
                .get("id")
                .and_then(serde_json::Value::as_str)
                .map(str::trim)
                .filter(|value| !value.is_empty())
                .ok_or_else(|| {
                    AliothError::BadRequest(format!("focus.kind={kind} 时必须提供非空 string id"))
                })?;
            let id: i64 = raw_id
                .parse()
                .map_err(|_| AliothError::BadRequest(format!("focus.id 非法：{raw_id}")))?;
            let valid = if kind == "target" {
                repositories::c4d_target_in_scenario(pool, id, active_id).await?
            } else {
                repositories::c4d_mission_in_scenario(pool, id, active_scenario_id).await?
            };
            if !valid {
                return Err(AliothError::BadRequest(format!(
                    "focus 的 {kind} {raw_id} 不存在或不属于活动想定"
                )));
            }
            Ok(Some(serde_json::json!({"kind": kind, "id": raw_id}))) // id-json-ok: 值本身已是 &str
        }
        other => Err(AliothError::BadRequest(format!("未知 focus.kind：{other}"))),
    }
}
