//! file-source 自定义端点 — 无状态文件检测（add-foundry-auto-file-import D2）。
use actix_web::{web, HttpRequest};
use common::context::RequestContextExt;
use common::error::AliothError;
use crud::handler::extract_user_id;
use serde::Deserialize;
use sqlx::PgPool;

use crate::services::{detect_import_files, DetectedFileDto};

#[derive(Deserialize)]
pub struct DetectRequest {
    #[serde(rename = "endpointId")]
    #[serde(with = "common::serde_zuid")]
    pub endpoint_id: i64,
    pub path: String,
    /// 表头所在行（1 起；缺省 1）——真实导出文件常有标题行，抽样需与装载期 `headerRow` 同源。
    #[serde(rename = "headerRow", default)]
    pub header_row: Option<u32>,
}

/// POST /service/exchange-source/file-sources/detect
///
/// 无状态：列白名单根下文件清单（零写库）。认证必须；NGAC 读径（清单不落库、
/// 不触发管线），根由 endpoint settings.roots ∪ env 白名单双闸约束。
pub async fn detect(
    pool: web::Data<PgPool>,
    body: web::Json<DetectRequest>,
    req: HttpRequest,
) -> Result<web::Json<Vec<DetectedFileDto>>, AliothError> {
    let _user_id = extract_user_id(&req)
        .ok_or_else(|| AliothError::Unauthorized("Authentication required".to_string()))?;
    Ok(web::Json(
        detect_import_files(
            pool.get_ref(),
            body.endpoint_id,
            &body.path,
            body.header_row.unwrap_or(1) as usize,
        )
        .await?,
    ))
}

#[derive(Deserialize)]
pub struct AnchorRequest {
    #[serde(rename = "endpointId")]
    #[serde(with = "common::serde_zuid")]
    pub endpoint_id: i64,
    pub path: String,
    /// 表头所在行（1 起；缺省 1）——与 detect 同源，保证指纹列名 = 装载列名。
    #[serde(rename = "headerRow", default)]
    pub header_row: Option<u32>,
}

/// POST /service/exchange-source/file-sources/anchor
///
/// 锚点：白名单校验 + 服务端抽样 + sha256 指纹 → file-discovery run 落库
/// （meta 仅指纹集）；样例行仅入响应体（不入 isahl）。
pub async fn anchor(
    pool: web::Data<PgPool>,
    body: web::Json<AnchorRequest>,
    req: HttpRequest,
) -> Result<web::Json<crate::services::AnchorResponseDto>, AliothError> {
    let user_id = extract_user_id(&req)
        .ok_or_else(|| AliothError::Unauthorized("Authentication required".to_string()))?;
    let standalone = req
        .context()
        .map(|ctx| ctx.ngac_standalone)
        .unwrap_or(false);
    Ok(web::Json(
        crate::services::anchor_file_discovery_run(
            pool.get_ref(),
            user_id,
            body.endpoint_id,
            standalone,
            &body.path,
            body.header_row.unwrap_or(1) as usize,
        )
        .await?,
    ))
}
