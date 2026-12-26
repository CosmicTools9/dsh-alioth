//! 风险处置 HTTP 面（Task 7）：迁移 / 处置任务 / 线索。

use actix_web::{web, HttpRequest};
use common::data::ApiResponse;
use common::error::AliothError;
use common::RequestContextExt;
use sqlx::PgPool;

use crate::disposition::{
    create_disposition, list_dispositions, transition_risk, CreateDispositionRequest,
    DispositionDto, RiskTransitionDto, TransitionRequest,
};
use crate::lead::{create_lead, list_leads, CreateLeadRequest, LeadDto};

fn caller(req: &HttpRequest) -> Result<(i64, String, bool), AliothError> {
    let user_id = common::context::extract_user_id(req)
        .ok_or_else(|| AliothError::Unauthorized("缺少调用者身份".into()))?;
    let username = common::context::extract_username(req).unwrap_or_default();
    let standalone = req
        .context()
        .map(|ctx| ctx.ngac_standalone)
        .unwrap_or(false);
    Ok((user_id, username, standalone))
}

fn path_id(raw: String) -> Result<i64, AliothError> {
    raw.trim()
        .parse::<i64>()
        .map_err(|_| AliothError::BadRequest(format!("非法 id：{raw}（需为数值 id 字符串）")))
}

/// POST /risk-findings/{id}/transitions
pub async fn transition(
    pool: web::Data<PgPool>,
    req: HttpRequest,
    path: web::Path<String>,
    body: web::Json<TransitionRequest>,
) -> Result<web::Json<ApiResponse<RiskTransitionDto>>, AliothError> {
    let (user_id, username, standalone) = caller(&req)?;
    let id = path_id(path.into_inner())?;
    let dto = transition_risk(
        pool.get_ref(),
        user_id,
        &username,
        standalone,
        id,
        body.into_inner(),
    )
    .await?;
    Ok(web::Json(ApiResponse::success(dto)))
}

/// POST /risk-findings/{id}/dispositions
pub async fn create_task(
    pool: web::Data<PgPool>,
    req: HttpRequest,
    path: web::Path<String>,
    body: web::Json<CreateDispositionRequest>,
) -> Result<web::Json<ApiResponse<DispositionDto>>, AliothError> {
    let (user_id, _, standalone) = caller(&req)?;
    let id = path_id(path.into_inner())?;
    let dto =
        create_disposition(pool.get_ref(), user_id, standalone, id, body.into_inner()).await?;
    Ok(web::Json(ApiResponse::success(dto)))
}

/// GET /risk-findings/{id}/dispositions
pub async fn list_tasks(
    pool: web::Data<PgPool>,
    req: HttpRequest,
    path: web::Path<String>,
) -> Result<web::Json<ApiResponse<Vec<DispositionDto>>>, AliothError> {
    let (user_id, _, _) = caller(&req)?;
    let id = path_id(path.into_inner())?;
    Ok(web::Json(ApiResponse::success(
        list_dispositions(pool.get_ref(), user_id, id).await?,
    )))
}

/// GET /leads?caseId=
#[derive(Debug, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LeadsQuery {
    pub case_id: Option<String>,
}

/// GET /leads
pub async fn leads(
    pool: web::Data<PgPool>,
    req: HttpRequest,
    query: web::Query<LeadsQuery>,
) -> Result<web::Json<ApiResponse<Vec<LeadDto>>>, AliothError> {
    let (user_id, _, _) = caller(&req)?;
    let case_id = query
        .case_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|raw| {
            raw.parse::<i64>().map_err(|_| {
                AliothError::BadRequest(format!("非法 caseId：{raw}（需为数值 id 字符串）"))
            })
        })
        .transpose()?;
    Ok(web::Json(ApiResponse::success(
        list_leads(pool.get_ref(), user_id, case_id).await?,
    )))
}

/// POST /leads
pub async fn create_lead_route(
    pool: web::Data<PgPool>,
    req: HttpRequest,
    body: web::Json<CreateLeadRequest>,
) -> Result<web::Json<ApiResponse<LeadDto>>, AliothError> {
    let (user_id, _, standalone) = caller(&req)?;
    let dto = create_lead(pool.get_ref(), user_id, standalone, body.into_inner()).await?;
    Ok(web::Json(ApiResponse::success(dto)))
}
