//! causal-analysis HTTP Handler — CRUD 路由 + 因果图派生端点（同 scope 共存）
pub mod causal_link;

use actix_web::web;
use common::error::AliothError;
use crud::handler::{
    crud_batch_delete, crud_create, crud_delete, crud_get, crud_list, crud_update,
};

use crate::models::{
    CausalEvidence, CausalLink, CreateCausalEvidenceRequest, CreateCausalLinkRequest,
    UpdateCausalEvidenceRequest, UpdateCausalLinkRequest,
};
use crate::repositories::{CausalEvidenceRepository, CausalLinkRepository};

pub fn register(cfg: &mut web::ServiceConfig) {
    // causal-links：crud_routes 工厂 6 端点展开 + /graph 派生端点（同 scope；
    // 工厂与自定义路由分注册两个同前缀 scope 不会互相穿透，故此处单 scope 手工展开）
    cfg.service(
        web::scope("/causal-links")
            .route(
                "",
                web::get().to(crud_list::<
                    CausalLink,
                    CreateCausalLinkRequest,
                    UpdateCausalLinkRequest,
                    CausalLinkRepository,
                    AliothError,
                >),
            )
            .route(
                "",
                web::post().to(crud_create::<
                    CausalLink,
                    CreateCausalLinkRequest,
                    UpdateCausalLinkRequest,
                    CausalLinkRepository,
                    AliothError,
                >),
            )
            .route(
                "/{id:\\d+}",
                web::get().to(crud_get::<
                    CausalLink,
                    CreateCausalLinkRequest,
                    UpdateCausalLinkRequest,
                    CausalLinkRepository,
                    AliothError,
                >),
            )
            .route(
                "/{id:\\d+}",
                web::put().to(crud_update::<
                    CausalLink,
                    CreateCausalLinkRequest,
                    UpdateCausalLinkRequest,
                    CausalLinkRepository,
                    AliothError,
                >),
            )
            .route(
                "/{id:\\d+}",
                web::delete().to(crud_delete::<
                    CausalLink,
                    CreateCausalLinkRequest,
                    UpdateCausalLinkRequest,
                    CausalLinkRepository,
                    AliothError,
                >),
            )
            .route(
                "/batch",
                web::delete().to(crud_batch_delete::<
                    CausalLink,
                    CreateCausalLinkRequest,
                    UpdateCausalLinkRequest,
                    CausalLinkRepository,
                    AliothError,
                >),
            )
            .route("/graph", web::get().to(causal_link::graph))
            .route(
                "/derive-candidates",
                web::get().to(causal_link::derive_candidates),
            )
            .route("/derive-rules", web::get().to(causal_link::derive_rules))
            // Task 5：事件级来源回跳（因果图面「接通来源回跳」；单源 = spacetime
            // transaction_chain::provenance_for_facts，逐跳可见行解析）。
            .route("/provenance", web::get().to(causal_link::provenance)),
    );
    crud::crud_routes::<
        CausalEvidence,
        CreateCausalEvidenceRequest,
        UpdateCausalEvidenceRequest,
        CausalEvidenceRepository,
        AliothError,
    >("/causal-evidence")(cfg);
}
