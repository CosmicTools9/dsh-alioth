//! exchange-ingest HTTP Handler — CRUD 路由 + 转化执行端点（同 scope 共存）
pub mod extraction_review;
pub mod file_adapter;
pub mod ingest_job;

use actix_web::web;
use common::error::AliothError;
use crud::handler::{
    crud_batch_delete, crud_create, crud_delete, crud_get, crud_list, crud_update,
};

use crate::models::{
    CreateIngestJobRequest, CreateIngestRecordRequest, CreateTransformRuleRequest, IngestJob,
    IngestRecord, TransformRule, UpdateIngestJobRequest, UpdateIngestRecordRequest,
    UpdateTransformRuleRequest,
};
use crate::repositories::{IngestJobRepository, IngestRecordRepository, TransformRuleRepository};

pub fn register(cfg: &mut web::ServiceConfig) {
    // ingest-jobs：crud_routes 工厂 6 端点展开 + /{id}/run 执行端点（同 scope；
    // 工厂与自定义路由分注册两个同前缀 scope 不会互相穿透，故此处单 scope 手工展开）
    cfg.service(
        web::scope("/ingest-jobs")
            .route(
                "",
                web::get().to(crud_list::<
                    IngestJob,
                    CreateIngestJobRequest,
                    UpdateIngestJobRequest,
                    IngestJobRepository,
                    AliothError,
                >),
            )
            .route(
                "",
                web::post().to(crud_create::<
                    IngestJob,
                    CreateIngestJobRequest,
                    UpdateIngestJobRequest,
                    IngestJobRepository,
                    AliothError,
                >),
            )
            .route(
                "/{id:\\d+}",
                web::get().to(crud_get::<
                    IngestJob,
                    CreateIngestJobRequest,
                    UpdateIngestJobRequest,
                    IngestJobRepository,
                    AliothError,
                >),
            )
            .route(
                "/{id:\\d+}",
                web::put().to(crud_update::<
                    IngestJob,
                    CreateIngestJobRequest,
                    UpdateIngestJobRequest,
                    IngestJobRepository,
                    AliothError,
                >),
            )
            .route(
                "/{id:\\d+}",
                web::delete().to(crud_delete::<
                    IngestJob,
                    CreateIngestJobRequest,
                    UpdateIngestJobRequest,
                    IngestJobRepository,
                    AliothError,
                >),
            )
            .route(
                "/batch",
                web::delete().to(crud_batch_delete::<
                    IngestJob,
                    CreateIngestJobRequest,
                    UpdateIngestJobRequest,
                    IngestJobRepository,
                    AliothError,
                >),
            )
            .route("/{id:\\d+}/run", web::post().to(ingest_job::run))
            .route("/{id:\\d+}/failures", web::get().to(ingest_job::failures))
            .route(
                "/{id:\\d+}/rerun-failed",
                web::post().to(ingest_job::rerun_failed),
            ),
    );
    crud::crud_routes::<
        TransformRule,
        CreateTransformRuleRequest,
        UpdateTransformRuleRequest,
        TransformRuleRepository,
        AliothError,
    >("/transform-rules")(cfg);
    crud::crud_routes::<
        IngestRecord,
        CreateIngestRecordRequest,
        UpdateIngestRecordRequest,
        IngestRecordRepository,
        AliothError,
    >("/ingest-records")(cfg);
    cfg.service(
        web::resource("/file-adapters/generate").route(web::post().to(file_adapter::generate)),
    );
    cfg.service(
        web::resource("/file-adapters/assemble").route(web::post().to(file_adapter::assemble)),
    );
    // 片段抽取 / 候选复核（Task 4）：创建 / 执行 / 候选清单 / 晋级 / 批量。
    cfg.service(web::resource("/extraction-runs").route(web::post().to(extraction_review::create)));
    cfg.service(
        web::resource("/extraction-batches").route(web::post().to(extraction_review::create_batch)),
    );
    cfg.service(
        web::resource("/extraction-runs/{id:\\d+}/execute")
            .route(web::post().to(extraction_review::execute)),
    );
    cfg.service(
        web::resource("/extraction-runs/{id:\\d+}/candidates")
            .route(web::get().to(extraction_review::candidates)),
    );
    cfg.service(
        web::resource("/extraction-candidates/{id:\\d+}/promote")
            .route(web::post().to(extraction_review::promote)),
    );
    // 文档 adapter：生成（纯 LLM）/ 应用（确定性 + 复核门禁）。
    cfg.service(
        web::resource("/extraction-runs/{id:\\d+}/document-adapter/generate")
            .route(web::post().to(extraction_review::generate_document_adapter)),
    );
    cfg.service(
        web::resource("/extraction-runs/{id:\\d+}/document-adapter/apply")
            .route(web::post().to(extraction_review::apply_document_adapter)),
    );
}
