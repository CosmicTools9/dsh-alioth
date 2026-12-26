//! 想定当前指引端点：一个想定一份当前指引，PUT 整份覆盖。
//!
//! 存储 = `isahl."zc_id_plan".exclude->'c4d'->'guidance'`（零 DDL）；
//! 读取随 `GET /scenarios` 的 DTO 投影可达，本模块只提供显式读写与事件。

use actix_web::{web, HttpRequest, HttpResponse};
use common::AliothError;
use sqlx::PgPool;

use super::user_of;
use crate::events::EventHub;
use crate::guidance::{self, GuidanceInput};
use crate::repositories;

/// `GET /scenarios/{id}/guidance`：当前指引（无则 null）+ 想定行更新时间。
pub(super) async fn get_guidance(
    pool: web::Data<PgPool>,
    path: web::Path<i64>,
) -> Result<HttpResponse, AliothError> {
    let scenario_id = path.into_inner();
    let (stored, updated_at) = repositories::scenario_guidance(pool.get_ref(), scenario_id)
        .await?
        .ok_or_else(|| AliothError::NotFound(format!("scenario {scenario_id} 不存在")))?;
    let guidance = stored.unwrap_or(serde_json::Value::Null);
    Ok(HttpResponse::Ok().json(serde_json::json!({
        "scenarioId": scenario_id.to_string(),
        "guidance": guidance,
        "updatedAt": updated_at.to_rfc3339(),
    })))
}

/// `PUT /scenarios/{id}/guidance`：整份覆盖当前指引（服务端盖写 updatedAt/updatedBy）。
pub(super) async fn update_guidance(
    pool: web::Data<PgPool>,
    req: HttpRequest,
    path: web::Path<i64>,
    body: web::Json<GuidanceInput>,
    hub: web::Data<EventHub>,
) -> Result<HttpResponse, AliothError> {
    let user_id = user_of(&req)?;
    let scenario_id = path.into_inner();
    // 校验顺序固定：想定存在（未知想定恒 404，先于参数校验）→ normalize → targetId 归属。
    if repositories::scenario_guidance(pool.get_ref(), scenario_id)
        .await?
        .is_none()
    {
        return Err(AliothError::NotFound(format!(
            "scenario {scenario_id} 不存在"
        )));
    }
    let normalized = guidance::normalize(&body.into_inner())?;
    if let Some(raw) = normalized.target_id.as_deref() {
        let target = raw
            .parse::<i64>()
            .map_err(|_| AliothError::BadRequest(format!("targetId 非法 string id: {raw}")))?;
        if !repositories::c4d_target_in_scenario(pool.get_ref(), target, scenario_id).await? {
            return Err(AliothError::BadRequest(format!(
                "targetId {raw} 不存在、不属于 C4D-TGT 分区或不属于当前想定"
            )));
        }
    }
    let actor = format!("user:{user_id}");
    let updated_at = chrono::Utc::now().to_rfc3339();
    let guidance_value = normalized.into_value(&updated_at, &actor);
    let row_updated_at = repositories::update_scenario_guidance(
        pool.get_ref(),
        scenario_id,
        &guidance_value,
        user_id,
    )
    .await?
    .ok_or_else(|| AliothError::NotFound(format!("scenario {scenario_id} 不存在")))?;
    hub.emit(
        pool.get_ref(),
        "scenario",
        "guidance-updated",
        scenario_id,
        Some(&scenario_id.to_string()),
        user_id,
        None,
        serde_json::json!({"guidance": guidance_value}),
    )
    .await?;
    Ok(HttpResponse::Ok().json(serde_json::json!({
        "scenarioId": scenario_id.to_string(),
        "guidance": guidance_value,
        "updatedAt": row_updated_at.to_rfc3339(),
    })))
}
