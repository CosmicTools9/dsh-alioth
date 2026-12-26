//! # alioth-service-v-command-link
//!
//! 车载指挥 R-Chess 链路桥：唯一 MQTT over TLS 客户端，向驾驶舱前端暴露链路状态、
//! 席位在位与战术事件。业务写径仍归 `scenario-operations`；本服务只做链路观测/转发。
//!
//! 配置（全部环境变量，未配置时状态为 `not_configured`，不阻塞网关启动）：
//! - `V_COMMAND_LINK_BROKER_URL`（`mqtts://host:8443`）
//! - `V_COMMAND_LINK_CLIENT_ID`
//! - `V_COMMAND_LINK_CA_PATH` / `V_COMMAND_LINK_CERT_PATH` / `V_COMMAND_LINK_KEY_PATH`（mTLS）
//! - `V_COMMAND_LINK_TOPIC_PREFIX`（默认 `alioth/vcommand`）
//! - `V_COMMAND_DISCOVERY_PORT`（默认 `47820`）/ `V_COMMAND_GATEWAY_URL`（显式广告的 Gateway 基址；
//!   缺省按探测源 IP + `V_COMMAND_GATEWAY_PORT`（默认 `41717`）推导）

pub mod config;
pub mod discovery;
pub mod mqtt;
pub mod mqtt_codec;
pub mod state;

mod handlers;

use actix_web::web;

/// 注册 v-command-link 的全部路由；首次注册时启动 MQTT/TLS 后台任务。
pub fn register_service_routes(cfg: &mut web::ServiceConfig) {
    let state = state::global();
    mqtt::ensure_started(state);
    discovery::ensure_started();
    cfg.service(
        web::scope("/service/v-command-link")
            .route("/status", web::get().to(handlers::status))
            .route("/discovery", web::get().to(handlers::discovery))
            .route("/seats", web::get().to(handlers::seats))
            .route("/seats/presence", web::post().to(handlers::report_presence))
            .route("/events", web::get().to(handlers::events))
            .route("/stream", web::get().to(handlers::stream)),
    );
}
