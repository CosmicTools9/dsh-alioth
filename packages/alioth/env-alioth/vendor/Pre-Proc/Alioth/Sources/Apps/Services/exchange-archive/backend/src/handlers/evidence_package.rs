//! 证据包 HTTP 面（Task 9）：封存 / 元数据 / 授权下载 / 与服务端封存比对核验。

use actix_web::{web, HttpRequest, HttpResponse};
use common::context::RequestContextExt;
use common::error::AliothError;
use crud::handler::extract_user_id;
use sqlx::PgPool;

use crate::evidence_package::service::{
    get_receipt, get_seal, seal_package, verify_against_seal, PackageVerifyDto, SealDto,
    SealRequest,
};

fn user_of(req: &HttpRequest) -> Result<i64, AliothError> {
    extract_user_id(req).ok_or_else(|| AliothError::Unauthorized("缺少调用者身份".into()))
}

fn standalone_of(req: &HttpRequest) -> bool {
    req.context()
        .map(|ctx| ctx.ngac_standalone)
        .unwrap_or(false)
}

/// POST /service/exchange-archive/evidence-packages/seal
pub async fn seal(
    pool: web::Data<PgPool>,
    req: HttpRequest,
    body: web::Json<SealRequest>,
) -> Result<web::Json<SealDto>, AliothError> {
    let user_id = user_of(&req)?;
    Ok(web::Json(
        seal_package(
            pool.get_ref(),
            user_id,
            standalone_of(&req),
            body.into_inner(),
        )
        .await?,
    ))
}

/// GET /service/exchange-archive/evidence-packages/{id}
pub async fn get(
    pool: web::Data<PgPool>,
    req: HttpRequest,
    path: web::Path<i64>,
) -> Result<web::Json<SealDto>, AliothError> {
    let user_id = user_of(&req)?;
    Ok(web::Json(
        get_seal(pool.get_ref(), user_id, path.into_inner()).await?,
    ))
}

/// GET /service/exchange-archive/evidence-packages/{id}/download
pub async fn download(
    pool: web::Data<PgPool>,
    req: HttpRequest,
    path: web::Path<i64>,
) -> Result<HttpResponse, AliothError> {
    let user_id = user_of(&req)?;
    let payload = crate::evidence_package::service::render_sealed(
        pool.get_ref(),
        user_id,
        standalone_of(&req),
        path.into_inner(),
    )
    .await?;
    Ok(HttpResponse::Ok()
        .content_type("application/zip")
        .insert_header((
            "Content-Disposition",
            format!("attachment; filename=\"{}\"", payload.filename),
        ))
        .insert_header((
            "X-Evidence-Package-Digest",
            payload.receipt.package_digest.clone(),
        ))
        .insert_header((
            "X-Evidence-Content-Digest",
            payload.receipt.content_digest.clone(),
        ))
        .body(payload.bytes))
}

/// GET /service/exchange-archive/evidence-packages/{id}/receipt
pub async fn receipt(
    pool: web::Data<PgPool>,
    req: HttpRequest,
    path: web::Path<i64>,
) -> Result<HttpResponse, AliothError> {
    let user_id = user_of(&req)?;
    let (bytes, code) = get_receipt(
        pool.get_ref(),
        user_id,
        path.into_inner(),
        standalone_of(&req),
    )
    .await?;
    Ok(HttpResponse::Ok()
        .content_type("application/json")
        .insert_header((
            "Content-Disposition",
            format!("attachment; filename=\"{code}-receipt.json\""),
        ))
        .body(bytes))
}

/// POST /service/exchange-archive/evidence-packages/{id}/verify
pub async fn verify(
    pool: web::Data<PgPool>,
    req: HttpRequest,
    path: web::Path<i64>,
) -> Result<web::Json<PackageVerifyDto>, AliothError> {
    let user_id = user_of(&req)?;
    Ok(web::Json(
        verify_against_seal(
            pool.get_ref(),
            user_id,
            standalone_of(&req),
            path.into_inner(),
        )
        .await?,
    ))
}
