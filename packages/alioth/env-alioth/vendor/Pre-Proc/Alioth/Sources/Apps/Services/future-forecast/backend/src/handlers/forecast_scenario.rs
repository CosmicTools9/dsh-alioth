//! forecast-scenario 自定义端点 — 预测精度计算（读侧计算）
//!
//! 行级可见性（change `fix-cta-forecast-accuracy-visibility`）：聚合输入是
//! `zc_id_event`（NGAC 资源类型 `exchange_events`），谓词由 Gateway PEP 对
//! `/{collection}/{id}/{suffix}` 声明式注入（组合根 `forecast_scenarios`
//! `.with_derived_enrich(&["exchange_events"])`）。本端点只消费谓词，不做二次决策。
use actix_web::{web, HttpRequest};
use common::error::AliothError;
use common::RequestContextExt;
use sqlx::PgPool;

use crate::services::{scenario_accuracy, ForecastAccuracyDto};

/// 聚合输入的资源类型（组合根注册名；与 `gateway-host` 声明一致）。
const TYPE_EXCHANGE_EVENTS: &str = "exchange_events";

/// GET /service/future-forecast/forecast-scenarios/{id}/accuracy
pub async fn accuracy(
    req: HttpRequest,
    pool: web::Data<PgPool>,
    path: web::Path<i64>,
) -> Result<web::Json<ForecastAccuracyDto>, AliothError> {
    let id = path.into_inner();
    let event_pred =
        common::visibility::predicate_for(req.context().as_ref(), TYPE_EXCHANGE_EVENTS);
    scenario_accuracy(pool.get_ref(), id, &event_pred)
        .await?
        .map(web::Json)
        .ok_or_else(|| AliothError::NotFound(format!("forecast_scenarios {} not found", id)))
}
