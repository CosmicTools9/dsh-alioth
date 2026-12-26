//! extraction-review 自定义端点 — 片段抽取、OCR 与候选复核（Task 4；管线写径）。
//!
//! 本层只做身份/参数中转（业务在 `services`；`handler-repository-direct` 门禁）。
//! `RequestContext::ngac_standalone` 透传严格授权前置，本层不猜形态。

use actix_web::{web, HttpRequest};
use common::context::RequestContextExt;
use common::error::AliothError;
use crud::handler::extract_user_id;
use sqlx::PgPool;

use crate::document_adapter::{DocumentAdapterApplyResultDto, DocumentAdapterDto};
use crate::models::{
    CandidateFactDto, ExtractionRunDto, PromoteCandidateRequest, PromoteCandidateResult,
};
use crate::services::{
    apply_document_adapter_to_run, bounded_command_error, create_extraction_batch,
    create_extraction_run, execute_extraction_run, generate_document_adapter_for_run,
    list_candidates_for_run, promote_candidate, BatchExtractionResultDto, ExtractionRunSummaryDto,
};

fn caller(req: &HttpRequest) -> Result<(i64, bool), AliothError> {
    let user_id = extract_user_id(req)
        .ok_or_else(|| AliothError::Unauthorized("Authentication required".to_string()))?;
    let standalone = req
        .context()
        .map(|ctx| ctx.ngac_standalone)
        .unwrap_or(false);
    Ok((user_id, standalone))
}

/// `POST /extraction-runs`（创建抽取运行）。
pub async fn create(
    pool: web::Data<PgPool>,
    req: HttpRequest,
    body: web::Json<CreateExtractionRunRequest>,
) -> Result<web::Json<ExtractionRunDto>, AliothError> {
    let (user_id, standalone) = caller(&req)?;
    Ok(web::Json(
        create_extraction_run(
            pool.get_ref(),
            user_id,
            standalone,
            body.artifact_id,
            body.name.clone(),
        )
        .await
        .map_err(bounded_command_error)?,
    ))
}

/// `POST /extraction-runs/{id}/execute`（执行抽取；逐页/行失败隔离）。
pub async fn execute(
    pool: web::Data<PgPool>,
    path: web::Path<i64>,
    req: HttpRequest,
) -> Result<web::Json<ExtractionRunSummaryDto>, AliothError> {
    let (user_id, standalone) = caller(&req)?;
    Ok(web::Json(
        execute_extraction_run(pool.get_ref(), user_id, standalone, path.into_inner())
            .await
            .map_err(bounded_command_error)?,
    ))
}

/// `GET /extraction-runs/{id}/candidates`（候选清单；可见集求交）。
pub async fn candidates(
    pool: web::Data<PgPool>,
    path: web::Path<i64>,
    req: HttpRequest,
) -> Result<web::Json<Vec<CandidateFactDto>>, AliothError> {
    let (user_id, _standalone) = caller(&req)?;
    Ok(web::Json(
        list_candidates_for_run(pool.get_ref(), user_id, path.into_inner()).await?,
    ))
}

/// `POST /extraction-candidates/{id}/promote`（人工晋级；低置信显式确认）。
pub async fn promote(
    pool: web::Data<PgPool>,
    path: web::Path<i64>,
    req: HttpRequest,
    body: web::Json<PromoteCandidateRequest>,
) -> Result<web::Json<PromoteCandidateResult>, AliothError> {
    let (user_id, standalone) = caller(&req)?;
    Ok(web::Json(
        promote_candidate(
            pool.get_ref(),
            user_id,
            standalone,
            path.into_inner(),
            body.into_inner(),
        )
        .await
        .map_err(bounded_command_error)?,
    ))
}

/// `POST /extraction-runs/{id}/document-adapter/generate`（纯 LLM；无副作用）。
pub async fn generate_document_adapter(
    pool: web::Data<PgPool>,
    path: web::Path<i64>,
    req: HttpRequest,
    body: web::Json<GenerateDocumentAdapterRequest>,
) -> Result<web::Json<DocumentAdapterDto>, AliothError> {
    let (user_id, _standalone) = caller(&req)?;
    Ok(web::Json(
        generate_document_adapter_for_run(
            pool.get_ref(),
            user_id,
            path.into_inner(),
            &body.target_fields,
            body.doc_type_hint.as_deref(),
        )
        .await
        .map_err(bounded_command_error)?,
    ))
}

/// `POST /extraction-runs/{id}/document-adapter/apply`（确定性执行 + 复核门禁）。
pub async fn apply_document_adapter(
    pool: web::Data<PgPool>,
    path: web::Path<i64>,
    req: HttpRequest,
    body: web::Json<ApplyDocumentAdapterRequest>,
) -> Result<web::Json<DocumentAdapterApplyResultDto>, AliothError> {
    let (user_id, standalone) = caller(&req)?;
    Ok(web::Json(
        apply_document_adapter_to_run(
            pool.get_ref(),
            user_id,
            standalone,
            path.into_inner(),
            &body.adapter,
            body.acknowledge_low_confidence,
        )
        .await
        .map_err(bounded_command_error)?,
    ))
}

/// `POST /extraction-batches`（逐文件 run；部分失败可见）。
pub async fn create_batch(
    pool: web::Data<PgPool>,
    req: HttpRequest,
    body: web::Json<CreateExtractionBatchRequest>,
) -> Result<web::Json<BatchExtractionResultDto>, AliothError> {
    let (user_id, standalone) = caller(&req)?;
    Ok(web::Json(
        create_extraction_batch(
            pool.get_ref(),
            user_id,
            standalone,
            &body.artifact_ids,
            body.name.clone(),
        )
        .await
        .map_err(bounded_command_error)?,
    ))
}

/// 批量抽取请求（artifactIds 字符串数组）。
#[derive(Debug, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CreateExtractionBatchRequest {
    #[serde(with = "common::serde_zuid::seq")]
    pub artifact_ids: Vec<i64>,
    #[serde(default)]
    pub name: Option<String>,
}

/// 文档 adapter 生成请求。
#[derive(Debug, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GenerateDocumentAdapterRequest {
    #[serde(default)]
    pub target_fields: Vec<String>,
    #[serde(default)]
    pub doc_type_hint: Option<String>,
}

/// 文档 adapter 应用请求。
#[derive(Debug, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ApplyDocumentAdapterRequest {
    pub adapter: DocumentAdapterDto,
    #[serde(default)]
    pub acknowledge_low_confidence: bool,
}

/// 创建请求（ID 字符串承载）。
#[derive(Debug, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CreateExtractionRunRequest {
    /// 原件回执 id（SA- 行，字符串承载）。
    #[serde(with = "common::serde_zuid")]
    pub artifact_id: i64,
    pub name: Option<String>,
}
