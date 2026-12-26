//! investigation-case 修正失效 HTTP Handler（`POST /basis-invalidation`）。
//!
//! `basis_invalidation::invalidate_dependents_tx` 的生产入口：授权依赖写集后复用其
//! 4xx 前置（同 code/存在性）、单事务与幂等语义；不隐式写保管（修正与保管是两个
//! 显式动作）。响应 `ApiResponse::{success,data}` 信封。

use actix_web::{web, HttpRequest};
use common::data::ApiResponse;
use common::error::AliothError;
use common::RequestContextExt;
use serde::Deserialize;
use sqlx::PgPool;

use crate::basis_invalidation::{invalidate_dependents_tx, InvalidationSummary};

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct InvalidateBasisRequest {
    /// 被替代的旧事实版本行 id（string 承载；必填）。
    #[serde(with = "common::serde_zuid")]
    pub superseded_fact_id: i64,
    /// 替换事实版本行 id（同 code 新版本；必填）。
    #[serde(with = "common::serde_zuid")]
    pub replacement_fact_id: i64,
}

/// POST /service/investigation-case/basis-invalidation
pub async fn invalidate_basis(
    pool: web::Data<PgPool>,
    req: HttpRequest,
    body: web::Json<InvalidateBasisRequest>,
) -> Result<web::Json<ApiResponse<InvalidationSummary>>, AliothError> {
    let user_id = common::context::extract_user_id(&req)
        .ok_or_else(|| AliothError::Unauthorized("缺少调用者身份".into()))?;
    let standalone = req
        .context()
        .map(|ctx| ctx.ngac_standalone)
        .unwrap_or(false);
    let body = body.into_inner();
    // 授权依赖写集（风险/线索/候选标记的实际写集；0 哨兵集合授权）。
    common::permissions::require_resource_access_with_mode(
        pool.get_ref(),
        user_id,
        crate::services::RESOURCE_RISK_FINDINGS,
        0,
        "update",
        standalone,
    )
    .await?;
    let summary = invalidate_dependents_tx(
        pool.get_ref(),
        body.superseded_fact_id,
        body.replacement_fact_id,
        user_id,
    )
    .await?;
    Ok(web::Json(ApiResponse::success(summary)))
}
