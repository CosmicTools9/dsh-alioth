//! archive-vault 自定义端点 — 归档快照与还原回放（管线写径）
use actix_web::{web, HttpRequest};
use common::context::RequestContextExt;
use common::error::AliothError;
use crud::handler::extract_user_id;
use sqlx::PgPool;

use crate::services::{
    archive_vault, bounded_command_error, restore_vault, ArchiveSummaryDto, RestoreSummaryDto,
};

fn user_of(req: &HttpRequest) -> Result<i64, AliothError> {
    extract_user_id(req)
        .ok_or_else(|| AliothError::Unauthorized("Authentication required".to_string()))
}

/// 交付形态标记（`RequestContext::ngac_standalone`）只透传给严格授权前置，本层不猜形态。
fn standalone_of(req: &HttpRequest) -> bool {
    req.context()
        .map(|ctx| ctx.ngac_standalone)
        .unwrap_or(false)
}

/// POST /service/exchange-archive/archive-vaults/{id}/archive
pub async fn archive(
    pool: web::Data<PgPool>,
    path: web::Path<i64>,
    req: HttpRequest,
) -> Result<web::Json<ArchiveSummaryDto>, AliothError> {
    let user_id = user_of(&req)?;
    Ok(web::Json(
        archive_vault(
            pool.get_ref(),
            user_id,
            path.into_inner(),
            standalone_of(&req),
        )
        .await
        .map_err(bounded_command_error)?,
    ))
}

/// POST /service/exchange-archive/archive-vaults/{id}/restore
pub async fn restore(
    pool: web::Data<PgPool>,
    path: web::Path<i64>,
    req: HttpRequest,
) -> Result<web::Json<RestoreSummaryDto>, AliothError> {
    let user_id = user_of(&req)?;
    Ok(web::Json(
        restore_vault(
            pool.get_ref(),
            user_id,
            path.into_inner(),
            standalone_of(&req),
        )
        .await
        .map_err(bounded_command_error)?,
    ))
}
