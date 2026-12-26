//! discovery-run 自定义端点 — 发现探测执行（管线写径 + 出向治理车道）
use actix_web::{web, HttpRequest};
use common::context::RequestContextExt;
use common::error::AliothError;
use crud::handler::extract_user_id;
use sqlx::PgPool;

use crate::services::{bounded_command_error, execute_discovery_run, DiscoveryResultDto};

/// POST /service/exchange-source/discovery-runs/{id}/execute
///
/// 交付形态标记（`RequestContext::ngac_standalone`）由 PEP 中间件写入，本层只透传给
/// service 的严格授权前置（design D4 / D1），MUST NOT 在此猜测形态。
pub async fn execute(
    pool: web::Data<PgPool>,
    path: web::Path<i64>,
    req: HttpRequest,
) -> Result<web::Json<DiscoveryResultDto>, AliothError> {
    let user_id = extract_user_id(&req)
        .ok_or_else(|| AliothError::Unauthorized("Authentication required".to_string()))?;
    let standalone = req
        .context()
        .map(|ctx| ctx.ngac_standalone)
        .unwrap_or(false);
    Ok(web::Json(
        execute_discovery_run(pool.get_ref(), user_id, path.into_inner(), standalone)
            .await
            .map_err(bounded_command_error)?,
    ))
}
