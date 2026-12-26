//! 批量补定位 HTTP Handler（change `add-batch-location-backfill`）。
//!
//! 端点（scope `/service/exchange-spacetime/exchange-events/location-backfills`）：
//! - `POST   ""`           创建并执行/预演一个批次；
//! - `GET    "/{id}"`      读取批次与逐行结果（创建者或可见集；否则 404）；
//! - `POST   "/{id}/review"` 对 `pending-review` 行批准/驳回。
//!
//! 授权与可见性判定全部在 `location_backfill` 服务层完成；本层只做身份提取与信封包装。

use actix_web::{web, HttpRequest};
use common::data::ApiResponse;
use common::error::AliothError;
use sqlx::PgPool;

use crate::location_backfill::{
    create_run, get_run, review_run, BackfillRequest, BackfillRunDto, ReviewRequest,
};

fn caller(req: &HttpRequest) -> Result<i64, AliothError> {
    common::context::extract_user_id(req)
        .ok_or_else(|| AliothError::Unauthorized("缺少调用者身份".into()))
}

fn path_id(raw: String) -> Result<i64, AliothError> {
    raw.trim()
        .parse::<i64>()
        .map_err(|_| AliothError::BadRequest(format!("非法 id：{raw}（需为数值 id 字符串）")))
}

/// POST /service/exchange-spacetime/exchange-events/location-backfills
pub async fn create(
    pool: web::Data<PgPool>,
    req: HttpRequest,
    body: web::Json<BackfillRequest>,
) -> Result<web::Json<ApiResponse<BackfillRunDto>>, AliothError> {
    let user_id = caller(&req)?;
    let dto = create_run(pool.get_ref(), user_id, body.into_inner()).await?;
    Ok(web::Json(ApiResponse::success(dto)))
}

/// GET /service/exchange-spacetime/exchange-events/location-backfills/{id}
pub async fn get(
    pool: web::Data<PgPool>,
    req: HttpRequest,
    path: web::Path<String>,
) -> Result<web::Json<ApiResponse<BackfillRunDto>>, AliothError> {
    let user_id = caller(&req)?;
    let run_id = path_id(path.into_inner())?;
    let dto = get_run(pool.get_ref(), user_id, run_id).await?;
    Ok(web::Json(ApiResponse::success(dto)))
}

/// POST /service/exchange-spacetime/exchange-events/location-backfills/{id}/review
pub async fn review(
    pool: web::Data<PgPool>,
    req: HttpRequest,
    path: web::Path<String>,
    body: web::Json<ReviewRequest>,
) -> Result<web::Json<ApiResponse<BackfillRunDto>>, AliothError> {
    let user_id = caller(&req)?;
    let run_id = path_id(path.into_inner())?;
    let dto = review_run(pool.get_ref(), user_id, run_id, body.into_inner()).await?;
    Ok(web::Json(ApiResponse::success(dto)))
}
