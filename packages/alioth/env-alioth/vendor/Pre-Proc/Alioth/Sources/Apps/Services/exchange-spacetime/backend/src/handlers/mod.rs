//! exchange-spacetime HTTP Handler — 父表只读 CRUD + 时空序还原端点
pub mod exchange_event;
pub mod location_backfill;

use actix_web::web;
use common::error::AliothError;
use crud::handler::{crud_get, crud_list};

use crate::models::{
    CreateExchangeEventRequest, CreateExchangePlaceRequest, ExchangeEvent, ExchangePlace,
    UpdateExchangeEventRequest, UpdateExchangePlaceRequest,
};
use crate::repositories::{ExchangeEventRepository, ExchangePlaceRepository};

pub fn register(cfg: &mut web::ServiceConfig) {
    // zc_id_event / zc_id_place 均为父表（含 even-*/stor-plc-* 子表）⇒ 只读，写入走叶子表。
    cfg.service(
        web::scope("/exchange-events")
            .route(
                "",
                web::get().to(crud_list::<
                    ExchangeEvent,
                    CreateExchangeEventRequest,
                    UpdateExchangeEventRequest,
                    ExchangeEventRepository,
                    AliothError,
                >),
            )
            .route(
                "/{id:\\d+}",
                web::get().to(crud_get::<
                    ExchangeEvent,
                    CreateExchangeEventRequest,
                    UpdateExchangeEventRequest,
                    ExchangeEventRepository,
                    AliothError,
                >),
            )
            .route("/timeline", web::get().to(exchange_event::timeline))
            .route(
                "/transaction-chain",
                web::get().to(exchange_event::transaction_chain_endpoint),
            )
            .service(
                web::scope("/location-backfills")
                    .route("", web::post().to(location_backfill::create))
                    .route("/{id:\\d+}", web::get().to(location_backfill::get))
                    .route(
                        "/{id:\\d+}/review",
                        web::post().to(location_backfill::review),
                    ),
            ),
    );
    cfg.service(
        web::scope("/exchange-places")
            .route(
                "",
                web::get().to(crud_list::<
                    ExchangePlace,
                    CreateExchangePlaceRequest,
                    UpdateExchangePlaceRequest,
                    ExchangePlaceRepository,
                    AliothError,
                >),
            )
            .route(
                "/{id:\\d+}",
                web::get().to(crud_get::<
                    ExchangePlace,
                    CreateExchangePlaceRequest,
                    UpdateExchangePlaceRequest,
                    ExchangePlaceRepository,
                    AliothError,
                >),
            ),
    );
}
