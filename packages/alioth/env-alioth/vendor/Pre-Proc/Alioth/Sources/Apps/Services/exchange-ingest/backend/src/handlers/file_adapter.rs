//! file-adapter 生成端点（add-foundry-auto-file-import D3）。
//!
//! 纯 LLM 调用（无文件读、无 DB 写）；LLM 装配 = `load_llm_service`（唯一实现）。
//! 「未配置」以 `llm-unconfigured:` 哨兵前缀透出，前端据此渲染引导态。
use actix_web::{web, HttpRequest};
use common::context::RequestContextExt;
use common::error::AliothError;
use crud::handler::extract_user_id;
use serde::Deserialize;
use sqlx::PgPool;

use crate::llm_adapter::{generate_file_adapter, AdapterGenError, FileAdapterDto};

#[derive(Deserialize)]
pub struct GenerateSampleRequest {
    pub columns: Vec<String>,
    pub rows: Vec<serde_json::Map<String, serde_json::Value>>,
}

#[derive(Deserialize)]
pub struct GenerateRequest {
    pub sample: GenerateSampleRequest,
    #[serde(default, rename = "targetFields")]
    pub target_fields: Vec<String>,
}

/// POST /service/exchange-ingest/file-adapters/generate
pub async fn generate(
    pool: web::Data<PgPool>,
    body: web::Json<GenerateRequest>,
    req: HttpRequest,
) -> Result<web::Json<FileAdapterDto>, AliothError> {
    let _user_id = extract_user_id(&req)
        .ok_or_else(|| AliothError::Unauthorized("Authentication required".to_string()))?;
    let service = llm::assist::load_llm_service(pool.get_ref())
        .await
        .map_err(|e| {
            if llm::assist::is_unconfigured(&e) {
                AliothError::BadRequest(format!(
                    "{}{}",
                    llm::assist::LLM_UNCONFIGURED_MARKER,
                    llm::assist::visible_message(&e)
                ))
            } else {
                AliothError::Internal(e)
            }
        })?;
    let adapter = generate_file_adapter(
        &service,
        &body.sample.columns,
        &body.sample.rows,
        &body.target_fields,
    )
    .await
    .map_err(|e| match e {
        AdapterGenError::Unconfigured(m) => {
            AliothError::BadRequest(format!("{}{m}", llm::assist::LLM_UNCONFIGURED_MARKER))
        }
        AdapterGenError::SchemaInvalid(m) => AliothError::BadRequest(m),
        AdapterGenError::Llm(m) => AliothError::Internal(format!("LLM 生成失败：{m}")),
    })?;
    Ok(web::Json(adapter))
}

#[derive(Deserialize)]
pub struct AssembleRequest {
    #[serde(rename = "runId")]
    #[serde(with = "common::serde_zuid")]
    pub run_id: i64,
    #[serde(rename = "endpointId")]
    #[serde(with = "common::serde_zuid")]
    pub endpoint_id: i64,
    pub adapter: crate::llm_adapter::FileAdapterDto,
}

/// POST /service/exchange-ingest/file-adapters/assemble
///
/// 组装：锚点 run 校验 + 已确认 adapter → transform rule + ingest job
/// （meta.pipeline 记录编排）；执行复用既有 run 端点。
pub async fn assemble(
    pool: web::Data<PgPool>,
    body: web::Json<AssembleRequest>,
    req: HttpRequest,
) -> Result<web::Json<serde_json::Value>, AliothError> {
    let user_id = extract_user_id(&req)
        .ok_or_else(|| AliothError::Unauthorized("Authentication required".to_string()))?;
    let standalone = req
        .context()
        .map(|ctx| ctx.ngac_standalone)
        .unwrap_or(false);
    let job_id = crate::services::assemble_file_import_job(
        pool.get_ref(),
        user_id,
        standalone,
        &crate::services::AssembleRequestDto {
            run_id: body.run_id,
            endpoint_id: body.endpoint_id,
            adapter: body.adapter.clone(),
        },
    )
    .await?;
    Ok(web::Json(
        serde_json::json!({ "jobId": job_id.to_string() }),
    ))
}
