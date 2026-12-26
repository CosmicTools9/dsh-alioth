//! 证据选材 HTTP 面（Task 8；模型闸门未开 ⇒ 写径 fail-closed、读径显式可用性）。

use actix_web::{web, HttpRequest};
use common::data::ApiResponse;
use common::error::AliothError;
use common::RequestContextExt;
use sqlx::PgPool;

use crate::evidence_selection::{
    add_item, create_draft, get, list, seal, AddSelectionItemRequest, CreateSelectionRequest,
    EvidenceSelectionDto, EvidenceSelectionPage,
};

fn caller(req: &HttpRequest) -> Result<(i64, bool), AliothError> {
    let user_id = common::context::extract_user_id(req)
        .ok_or_else(|| AliothError::Unauthorized("缺少调用者身份".into()))?;
    let standalone = req
        .context()
        .map(|ctx| ctx.ngac_standalone)
        .unwrap_or(false);
    Ok((user_id, standalone))
}

fn path_id(raw: String) -> Result<i64, AliothError> {
    raw.trim()
        .parse::<i64>()
        .map_err(|_| AliothError::BadRequest(format!("非法 id：{raw}（需为数值 id 字符串）")))
}

/// GET /evidence-selections
pub async fn list_selections(
    pool: web::Data<PgPool>,
    req: HttpRequest,
) -> Result<web::Json<ApiResponse<EvidenceSelectionPage>>, AliothError> {
    let (user_id, _) = caller(&req)?;
    Ok(web::Json(ApiResponse::success(
        list(pool.get_ref(), user_id).await?,
    )))
}

/// POST /evidence-selections
pub async fn create_selection(
    pool: web::Data<PgPool>,
    req: HttpRequest,
    body: web::Json<CreateSelectionRequest>,
) -> Result<web::Json<ApiResponse<EvidenceSelectionDto>>, AliothError> {
    let (user_id, standalone) = caller(&req)?;
    Ok(web::Json(ApiResponse::success(
        create_draft(pool.get_ref(), user_id, standalone, body.into_inner()).await?,
    )))
}

/// GET /evidence-selections/{id}
pub async fn get_selection(
    pool: web::Data<PgPool>,
    req: HttpRequest,
    path: web::Path<String>,
) -> Result<web::Json<ApiResponse<EvidenceSelectionDto>>, AliothError> {
    let (user_id, _) = caller(&req)?;
    let id = path_id(path.into_inner())?;
    Ok(web::Json(ApiResponse::success(
        get(pool.get_ref(), user_id, id).await?,
    )))
}

/// POST /evidence-selections/{id}/items
pub async fn add_selection_item(
    pool: web::Data<PgPool>,
    req: HttpRequest,
    path: web::Path<String>,
    body: web::Json<AddSelectionItemRequest>,
) -> Result<web::Json<ApiResponse<EvidenceSelectionDto>>, AliothError> {
    let (user_id, standalone) = caller(&req)?;
    let id = path_id(path.into_inner())?;
    Ok(web::Json(ApiResponse::success(
        add_item(pool.get_ref(), user_id, standalone, id, body.into_inner()).await?,
    )))
}

/// POST /evidence-selections/{id}/seal
pub async fn seal_selection(
    pool: web::Data<PgPool>,
    req: HttpRequest,
    path: web::Path<String>,
) -> Result<web::Json<ApiResponse<EvidenceSelectionDto>>, AliothError> {
    let (user_id, standalone) = caller(&req)?;
    let id = path_id(path.into_inner())?;
    Ok(web::Json(ApiResponse::success(
        seal(pool.get_ref(), user_id, standalone, id).await?,
    )))
}
