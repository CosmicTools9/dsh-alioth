//! future-forecast HTTP Handler — 情景带坐标写父表 + 精度计算端点 + 工厂 CRUD
pub mod forecast_scenario;

use actix_web::web;
use common::error::AliothError;
use crud::crud_routes;
use crud::handler::{crud_create, crud_get, crud_list};

use crate::models::{
    CreateForecastAccuracyRequest, CreateForecastLinkRequest, CreateForecastScenarioRequest,
    CreateForecastSignalRequest, ForecastAccuracy, ForecastLink, ForecastScenario, ForecastSignal,
    UpdateForecastAccuracyRequest, UpdateForecastLinkRequest, UpdateForecastScenarioRequest,
    UpdateForecastSignalRequest,
};
use crate::repositories::{
    ForecastAccuracyRepository, ForecastLinkRepository, ForecastScenarioRepository,
    ForecastSignalRepository,
};

pub fn register(cfg: &mut web::ServiceConfig) {
    // zc_id_plan 为父表（含 plan-* 子表）：写径 = 带坐标写父表（dk 三码经 ontology_binding
    // 解析，触发器派生 _f_/_t_；仓库 create 已实现，与 ExchangePlace::create 同款先例）。
    cfg.service(
        web::scope("/forecast-scenarios")
            .route(
                "",
                web::get().to(crud_list::<
                    ForecastScenario,
                    CreateForecastScenarioRequest,
                    UpdateForecastScenarioRequest,
                    ForecastScenarioRepository,
                    AliothError,
                >),
            )
            .route(
                "",
                web::post().to(crud_create::<
                    ForecastScenario,
                    CreateForecastScenarioRequest,
                    UpdateForecastScenarioRequest,
                    ForecastScenarioRepository,
                    AliothError,
                >),
            )
            .route(
                "/{id:\\d+}",
                web::get().to(crud_get::<
                    ForecastScenario,
                    CreateForecastScenarioRequest,
                    UpdateForecastScenarioRequest,
                    ForecastScenarioRepository,
                    AliothError,
                >),
            )
            .route(
                "/{id:\\d+}/accuracy",
                web::get().to(forecast_scenario::accuracy),
            ),
    );
    crud_routes::<
        ForecastSignal,
        CreateForecastSignalRequest,
        UpdateForecastSignalRequest,
        ForecastSignalRepository,
        AliothError,
    >("/forecast-signals")(cfg);
    crud_routes::<
        ForecastLink,
        CreateForecastLinkRequest,
        UpdateForecastLinkRequest,
        ForecastLinkRepository,
        AliothError,
    >("/forecast-links")(cfg);
    crud_routes::<
        ForecastAccuracy,
        CreateForecastAccuracyRequest,
        UpdateForecastAccuracyRequest,
        ForecastAccuracyRepository,
        AliothError,
    >("/forecast-accuracy")(cfg);
}
