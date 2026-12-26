#![allow(unexpected_cfgs)]

// openssl-sys：本 crate 不调用其 API，声明依赖只为钉住 vendored feature 静态链接；
// 显式引用使依赖消费可被 cargo::unused_dependencies 识别，避免误报未使用。
use openssl_sys as _;

pub mod api;
pub mod apps;
pub mod auto_approve;
pub mod config;
pub mod db;
pub mod epp;
pub mod errors;
pub mod extension_validation;
pub mod i18n;
pub mod jobs;
pub mod models;
pub mod monitoring;
pub mod namespace_schema;
pub mod ngac;
pub mod notification;
pub mod ns_wiring_defaults;
pub mod openapi;
pub mod paths;
pub mod pep;
pub mod releases;
pub mod schedule;
/// 跨 namespace 通用种子自愈组件（add-gateway-seed-self-heal）
pub mod seed;
pub mod system_config_repo;
pub mod trigger_crud;

pub use config::Config;
pub use db::Database;
pub use encoding::zuid_init::{init_zuid_function, validate_zuid_config, ZuidConfig};
pub use errors::{AppError, Result};
pub use monitoring::Metrics;
