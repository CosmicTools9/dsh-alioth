//! exchange-archive HTTP Handler — 归档批次/库房/还原记录 CRUD + 归档/还原端点
pub mod archive_vault;
pub mod custody;
pub mod evidence_package;

use actix_web::web;
use common::error::AliothError;
use crud::handler::{
    crud_batch_delete, crud_create, crud_delete, crud_get, crud_list, crud_update,
};

use crate::models::{
    ArchiveBatch, ArchiveVault, CreateArchiveBatchRequest, CreateArchiveVaultRequest,
    CreateRestoreRunRequest, RestoreRun, UpdateArchiveBatchRequest, UpdateArchiveVaultRequest,
    UpdateRestoreRunRequest,
};
use crate::repositories::{ArchiveBatchRepository, ArchiveVaultRepository, RestoreRunRepository};

pub fn register(cfg: &mut web::ServiceConfig) {
    // Task 8：追加式保管链（模型缺失 ⇒ append fail-closed、list 显式不可用）。
    cfg.service(
        web::scope("/custody-events")
            .route("", web::get().to(custody::list))
            .route("", web::post().to(custody::append)),
    );
    // Task 9：证据包封存/元数据/授权下载/核验（ZIP 按需重建，不持久化）。
    cfg.service(
        web::scope("/evidence-packages")
            .route("/seal", web::post().to(evidence_package::seal))
            .route("/{id:\\d+}", web::get().to(evidence_package::get))
            .route(
                "/{id:\\d+}/download",
                web::get().to(evidence_package::download),
            )
            .route(
                "/{id:\\d+}/receipt",
                web::get().to(evidence_package::receipt),
            )
            .route(
                "/{id:\\d+}/verify",
                web::post().to(evidence_package::verify),
            ),
    );

    // archive-batches：叶表 zc_id_stor-ctn-fold 上的 6 端点（与 archive-vaults 同形手工展开）
    cfg.service(
        web::scope("/archive-batches")
            .route(
                "",
                web::get().to(crud_list::<
                    ArchiveBatch,
                    CreateArchiveBatchRequest,
                    UpdateArchiveBatchRequest,
                    ArchiveBatchRepository,
                    AliothError,
                >),
            )
            .route(
                "",
                web::post().to(crud_create::<
                    ArchiveBatch,
                    CreateArchiveBatchRequest,
                    UpdateArchiveBatchRequest,
                    ArchiveBatchRepository,
                    AliothError,
                >),
            )
            .route(
                "/{id:\\d+}",
                web::get().to(crud_get::<
                    ArchiveBatch,
                    CreateArchiveBatchRequest,
                    UpdateArchiveBatchRequest,
                    ArchiveBatchRepository,
                    AliothError,
                >),
            )
            .route(
                "/{id:\\d+}",
                web::put().to(crud_update::<
                    ArchiveBatch,
                    CreateArchiveBatchRequest,
                    UpdateArchiveBatchRequest,
                    ArchiveBatchRepository,
                    AliothError,
                >),
            )
            .route(
                "/{id:\\d+}",
                web::delete().to(crud_delete::<
                    ArchiveBatch,
                    CreateArchiveBatchRequest,
                    UpdateArchiveBatchRequest,
                    ArchiveBatchRepository,
                    AliothError,
                >),
            )
            .route(
                "/batch",
                web::delete().to(crud_batch_delete::<
                    ArchiveBatch,
                    CreateArchiveBatchRequest,
                    UpdateArchiveBatchRequest,
                    ArchiveBatchRepository,
                    AliothError,
                >),
            ),
    );
    // archive-vaults：crud_routes 工厂 6 端点展开 + /{id}/archive|restore 管线端点
    //（同 scope 手工展开——工厂与自定义路由分注册同前缀 scope 不互相穿透）
    cfg.service(
        web::scope("/archive-vaults")
            .route(
                "",
                web::get().to(crud_list::<
                    ArchiveVault,
                    CreateArchiveVaultRequest,
                    UpdateArchiveVaultRequest,
                    ArchiveVaultRepository,
                    AliothError,
                >),
            )
            .route(
                "",
                web::post().to(crud_create::<
                    ArchiveVault,
                    CreateArchiveVaultRequest,
                    UpdateArchiveVaultRequest,
                    ArchiveVaultRepository,
                    AliothError,
                >),
            )
            .route(
                "/{id:\\d+}",
                web::get().to(crud_get::<
                    ArchiveVault,
                    CreateArchiveVaultRequest,
                    UpdateArchiveVaultRequest,
                    ArchiveVaultRepository,
                    AliothError,
                >),
            )
            .route(
                "/{id:\\d+}",
                web::put().to(crud_update::<
                    ArchiveVault,
                    CreateArchiveVaultRequest,
                    UpdateArchiveVaultRequest,
                    ArchiveVaultRepository,
                    AliothError,
                >),
            )
            .route(
                "/{id:\\d+}",
                web::delete().to(crud_delete::<
                    ArchiveVault,
                    CreateArchiveVaultRequest,
                    UpdateArchiveVaultRequest,
                    ArchiveVaultRepository,
                    AliothError,
                >),
            )
            .route(
                "/batch",
                web::delete().to(crud_batch_delete::<
                    ArchiveVault,
                    CreateArchiveVaultRequest,
                    UpdateArchiveVaultRequest,
                    ArchiveVaultRepository,
                    AliothError,
                >),
            )
            .route("/{id:\\d+}/archive", web::post().to(archive_vault::archive))
            .route("/{id:\\d+}/restore", web::post().to(archive_vault::restore)),
    );
    crud::crud_routes::<
        RestoreRun,
        CreateRestoreRunRequest,
        UpdateRestoreRunRequest,
        RestoreRunRepository,
        AliothError,
    >("/restore-runs")(cfg);
}
