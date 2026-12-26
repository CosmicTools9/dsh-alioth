//! investigation-case HTTP Handler — CRUD 路由 + 派生观察（同一 scope 手工展开）。

use actix_web::web;
use common::error::AliothError;
use crud::handler::{
    crud_batch_delete, crud_create, crud_delete, crud_get, crud_list, crud_update,
};

use crate::models::{Case, CreateCaseRequest, UpdateCaseRequest};
use crate::repositories::CaseRepository;

pub mod basis_invalidation;
pub mod disposition;
pub mod evidence_selection;
pub mod risk;

pub fn register(cfg: &mut web::ServiceConfig) {
    // 修正失效（Task 6 收口面）：显式 supersede 旧事实版本并标记依赖（4xx/幂等在
    // invalidate_dependents_tx 内前置）。
    cfg.service(web::scope("/basis-invalidation").route(
        "",
        web::post().to(crate::handlers::basis_invalidation::invalidate_basis),
    ));
    // 风险面（Task 6）：版本化规则配置 + 评估 + 发现列表（与 causal derive-rules 完全分离）。
    // scope 内手工展开（同前缀分注册会 404 截断兄弟 resource——案件路由同教训）。
    cfg.service(
        web::scope("/risk-rules")
            .route("", web::get().to(crate::handlers::risk::list_risk_rules))
            .route("", web::post().to(crate::handlers::risk::create_risk_rule))
            .route(
                "/{id}/evaluate",
                web::post().to(crate::handlers::risk::evaluate_rule),
            ),
    );
    cfg.service(
        web::scope("/risk-findings")
            .route("", web::get().to(crate::handlers::risk::list_findings))
            // Task 7：生命周期迁移 + 站内处置任务（状态机单源；理由强制）。
            .route(
                "/{id}/transitions",
                web::post().to(crate::handlers::disposition::transition),
            )
            .route(
                "/{id}/dispositions",
                web::get().to(crate::handlers::disposition::list_tasks),
            )
            .route(
                "/{id}/dispositions",
                web::post().to(crate::handlers::disposition::create_task),
            ),
    );
    // Task 7：线索扩查（显式创建；迁移只给入口标志）。
    cfg.service(
        web::scope("/leads")
            .route("", web::get().to(crate::handlers::disposition::leads))
            .route(
                "",
                web::post().to(crate::handlers::disposition::create_lead_route),
            ),
    );
    // Task 8：证据选材（草稿可建；项/封存在模型闸门未开时 fail-closed）。
    cfg.service(
        web::scope("/evidence-selections")
            .route(
                "",
                web::get().to(crate::handlers::evidence_selection::list_selections),
            )
            .route(
                "",
                web::post().to(crate::handlers::evidence_selection::create_selection),
            )
            .route(
                "/{id:\\d+}",
                web::get().to(crate::handlers::evidence_selection::get_selection),
            )
            .route(
                "/{id:\\d+}/items",
                web::post().to(crate::handlers::evidence_selection::add_selection_item),
            )
            .route(
                "/{id:\\d+}/seal",
                web::post().to(crate::handlers::evidence_selection::seal_selection),
            ),
    );

    // 工厂与自定义路由 MUST 同 scope 手工展开：同前缀分注册时 scope 内部 404 会截断兄弟 resource。
    cfg.service(
        web::scope("/investigation-cases")
            .route(
                "",
                web::get().to(crud_list::<
                    Case,
                    CreateCaseRequest,
                    UpdateCaseRequest,
                    CaseRepository,
                    AliothError,
                >),
            )
            .route(
                "",
                web::post().to(crud_create::<
                    Case,
                    CreateCaseRequest,
                    UpdateCaseRequest,
                    CaseRepository,
                    AliothError,
                >),
            )
            .route(
                "/batch",
                web::delete().to(crud_batch_delete::<
                    Case,
                    CreateCaseRequest,
                    UpdateCaseRequest,
                    CaseRepository,
                    AliothError,
                >),
            )
            .route(
                "/{id:\\d+}/observation",
                web::get().to(crate::observation::observation),
            )
            .route(
                "/{id:\\d+}",
                web::get().to(crud_get::<
                    Case,
                    CreateCaseRequest,
                    UpdateCaseRequest,
                    CaseRepository,
                    AliothError,
                >),
            )
            .route(
                "/{id:\\d+}",
                web::put().to(crud_update::<
                    Case,
                    CreateCaseRequest,
                    UpdateCaseRequest,
                    CaseRepository,
                    AliothError,
                >),
            )
            .route(
                "/{id:\\d+}",
                web::delete().to(crud_delete::<
                    Case,
                    CreateCaseRequest,
                    UpdateCaseRequest,
                    CaseRepository,
                    AliothError,
                >),
            ),
    );
}
