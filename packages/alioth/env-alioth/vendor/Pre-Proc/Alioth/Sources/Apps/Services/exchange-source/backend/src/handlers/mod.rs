//! exchange-source HTTP Handler — 父表只读 CRUD + 发现探测端点 + 工厂 CRUD
pub mod discovery_run;
pub mod file_source;
pub mod source_artifact;

use actix_web::web;
use common::error::AliothError;
use crud::handler::{
    crud_batch_delete, crud_create, crud_delete, crud_get, crud_list, crud_update,
};

use crate::models::{
    ConnectionEndpoint, CreateConnectionEndpointRequest, CreateDiscoveryRunRequest,
    CreateExternalSystemRequest, DiscoveryRun, ExternalSystem, UpdateConnectionEndpointRequest,
    UpdateDiscoveryRunRequest, UpdateExternalSystemRequest,
};
use crate::repositories::{
    ConnectionEndpointRepository, DiscoveryRunRepository, ExternalSystemRepository,
};

pub fn register(cfg: &mut web::ServiceConfig) {
    // zc_id_protocol 为父表（含 prot-* 子表）⇒ 只读，写入走具体叶子表。
    cfg.service(
        web::scope("/external-systems")
            .route(
                "",
                web::get().to(crud_list::<
                    ExternalSystem,
                    CreateExternalSystemRequest,
                    UpdateExternalSystemRequest,
                    ExternalSystemRepository,
                    AliothError,
                >),
            )
            .route(
                "/{id:\\d+}",
                web::get().to(crud_get::<
                    ExternalSystem,
                    CreateExternalSystemRequest,
                    UpdateExternalSystemRequest,
                    ExternalSystemRepository,
                    AliothError,
                >),
            ),
    );
    // discovery-runs：crud_routes 工厂 6 端点展开 + /{id}/execute 探测端点
    //（同 scope 手工展开——工厂与自定义路由分注册同前缀 scope 不互相穿透）
    cfg.service(
        web::scope("/discovery-runs")
            .route(
                "",
                web::get().to(crud_list::<
                    DiscoveryRun,
                    CreateDiscoveryRunRequest,
                    UpdateDiscoveryRunRequest,
                    DiscoveryRunRepository,
                    AliothError,
                >),
            )
            .route(
                "",
                web::post().to(crud_create::<
                    DiscoveryRun,
                    CreateDiscoveryRunRequest,
                    UpdateDiscoveryRunRequest,
                    DiscoveryRunRepository,
                    AliothError,
                >),
            )
            .route(
                "/{id:\\d+}",
                web::get().to(crud_get::<
                    DiscoveryRun,
                    CreateDiscoveryRunRequest,
                    UpdateDiscoveryRunRequest,
                    DiscoveryRunRepository,
                    AliothError,
                >),
            )
            .route(
                "/{id:\\d+}",
                web::put().to(crud_update::<
                    DiscoveryRun,
                    CreateDiscoveryRunRequest,
                    UpdateDiscoveryRunRequest,
                    DiscoveryRunRepository,
                    AliothError,
                >),
            )
            .route(
                "/{id:\\d+}",
                web::delete().to(crud_delete::<
                    DiscoveryRun,
                    CreateDiscoveryRunRequest,
                    UpdateDiscoveryRunRequest,
                    DiscoveryRunRepository,
                    AliothError,
                >),
            )
            .route(
                "/batch",
                web::delete().to(crud_batch_delete::<
                    DiscoveryRun,
                    CreateDiscoveryRunRequest,
                    UpdateDiscoveryRunRequest,
                    DiscoveryRunRepository,
                    AliothError,
                >),
            )
            .route("/{id:\\d+}/execute", web::post().to(discovery_run::execute)),
    );
    // 原件接收回执与封存（零 DDL；字节经平台 file-manager）
    cfg.service(
        web::resource("/source-artifacts")
            .route(web::get().to(source_artifact::list))
            .route(web::post().to(source_artifact::create)),
    );
    cfg.service(
        web::resource("/source-artifacts/{id:\\d+}").route(web::get().to(source_artifact::get)),
    );
    cfg.service(
        web::resource("/source-artifacts/{id:\\d+}/seal")
            .route(web::post().to(source_artifact::seal)),
    );
    cfg.service(
        web::resource("/source-artifacts/{id:\\d+}/content")
            .route(web::get().to(source_artifact::content)),
    );
    cfg.service(web::resource("/file-sources/detect").route(web::post().to(file_source::detect)));
    cfg.service(web::resource("/file-sources/anchor").route(web::post().to(file_source::anchor)));
    crud::crud_routes::<
        ConnectionEndpoint,
        CreateConnectionEndpointRequest,
        UpdateConnectionEndpointRequest,
        ConnectionEndpointRepository,
        AliothError,
    >("/connection-endpoints")(cfg);
}
