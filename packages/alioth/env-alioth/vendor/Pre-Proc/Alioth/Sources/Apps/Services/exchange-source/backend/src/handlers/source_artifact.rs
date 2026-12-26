//! SourceArtifact HTTP 面 —— 只做身份/参数中转（业务在 `services::source_artifact`）。

use actix_web::{web, HttpRequest, HttpResponse};
use common::context::extract_user_id;
use common::AliothError;
use sqlx::PgPool;

use crate::services::source_artifact::{self as svc, SourceArtifactDto, SourceArtifactInput};

fn user_id(req: &HttpRequest) -> Result<i64, AliothError> {
    extract_user_id(req).ok_or_else(|| AliothError::Unauthorized("缺少调用者身份".into()))
}

/// `GET /source-artifacts`
pub async fn list(
    req: HttpRequest,
    pool: web::Data<PgPool>,
) -> Result<web::Json<Vec<SourceArtifactDto>>, AliothError> {
    let user = user_id(&req)?;
    Ok(web::Json(svc::list_artifacts(pool.get_ref(), user).await?))
}

/// `POST /source-artifacts`
pub async fn create(
    req: HttpRequest,
    pool: web::Data<PgPool>,
    input: web::Json<SourceArtifactInput>,
) -> Result<web::Json<SourceArtifactDto>, AliothError> {
    let user = user_id(&req)?;
    let dto = svc::create_artifact(pool.get_ref(), user, input.into_inner()).await?;
    Ok(web::Json(dto))
}

/// `GET /source-artifacts/{id}`
pub async fn get(
    req: HttpRequest,
    pool: web::Data<PgPool>,
    path: web::Path<i64>,
) -> Result<web::Json<SourceArtifactDto>, AliothError> {
    let user = user_id(&req)?;
    Ok(web::Json(
        svc::get_artifact(pool.get_ref(), user, path.into_inner()).await?,
    ))
}

/// `POST /source-artifacts/{id}/seal`
pub async fn seal(
    req: HttpRequest,
    pool: web::Data<PgPool>,
    path: web::Path<i64>,
) -> Result<web::Json<SourceArtifactDto>, AliothError> {
    let user = user_id(&req)?;
    Ok(web::Json(
        svc::seal_artifact(pool.get_ref(), user, path.into_inner()).await?,
    ))
}

/// `GET /source-artifacts/{id}/content`
pub async fn content(
    req: HttpRequest,
    pool: web::Data<PgPool>,
    path: web::Path<i64>,
) -> Result<HttpResponse, AliothError> {
    let user = user_id(&req)?;
    let dl = svc::artifact_content(pool.get_ref(), user, path.into_inner()).await?;
    Ok(HttpResponse::Ok()
        .content_type(dl.content_type)
        .insert_header((
            "Content-Disposition",
            format!("attachment; filename=\"{}\"", dl.filename),
        ))
        .body(dl.data))
}
