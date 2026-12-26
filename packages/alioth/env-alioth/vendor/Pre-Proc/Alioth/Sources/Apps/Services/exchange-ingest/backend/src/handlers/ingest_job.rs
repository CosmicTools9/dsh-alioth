//! ingest-job 自定义端点 — 转化执行（管线写径）、失败明细与失败范围重跑
use actix_web::{web, HttpRequest};
use common::context::RequestContextExt;
use common::error::AliothError;
use crud::handler::extract_user_id;
use sqlx::PgPool;

use crate::services::{
    bounded_command_error, list_ingest_failures, rerun_failed_ingest_job, run_ingest_job,
    IngestFailureDto, IngestRunSummaryDto,
};

fn actor(req: &HttpRequest) -> Result<(i64, bool), AliothError> {
    let user_id = extract_user_id(req)
        .ok_or_else(|| AliothError::Unauthorized("Authentication required".to_string()))?;
    let standalone = req
        .context()
        .map(|ctx| ctx.ngac_standalone)
        .unwrap_or(false);
    Ok((user_id, standalone))
}

/// POST /service/exchange-ingest/ingest-jobs/{id}/run
///
/// 交付形态标记（`RequestContext::ngac_standalone`）只透传给严格授权前置，本层不猜形态。
pub async fn run(
    pool: web::Data<PgPool>,
    path: web::Path<i64>,
    req: HttpRequest,
) -> Result<web::Json<IngestRunSummaryDto>, AliothError> {
    let (user_id, standalone) = actor(&req)?;
    let job_id = path.into_inner();
    Ok(web::Json(
        run_ingest_job(pool.get_ref(), user_id, job_id, standalone)
            .await
            .map_err(bounded_command_error)?,
    ))
}

/// POST /service/exchange-ingest/ingest-jobs/{id}/rerun-failed
///
/// 只重跑本任务带失败标记的记录（change `add-ingest-failure-trail-and-rerun-failed`）。
pub async fn rerun_failed(
    pool: web::Data<PgPool>,
    path: web::Path<i64>,
    req: HttpRequest,
) -> Result<web::Json<IngestRunSummaryDto>, AliothError> {
    let (user_id, standalone) = actor(&req)?;
    let job_id = path.into_inner();
    Ok(web::Json(
        rerun_failed_ingest_job(pool.get_ref(), user_id, job_id, standalone)
            .await
            .map_err(bounded_command_error)?,
    ))
}

/// GET /service/exchange-ingest/ingest-jobs/{id}/failures
///
/// 按任务列出判脏行（已软删且带 `timeline._failure`）的失败原因与历次尝试。
pub async fn failures(
    pool: web::Data<PgPool>,
    path: web::Path<i64>,
    req: HttpRequest,
) -> Result<web::Json<Vec<IngestFailureDto>>, AliothError> {
    let (user_id, standalone) = actor(&req)?;
    let job_id = path.into_inner();
    Ok(web::Json(
        list_ingest_failures(pool.get_ref(), user_id, job_id, standalone).await?,
    ))
}
