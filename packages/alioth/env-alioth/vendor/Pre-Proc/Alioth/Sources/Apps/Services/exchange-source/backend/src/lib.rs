//! exchange-source — CTA 交换链路服务后端（CRUD + 发现探测端点；零 DDL）
//!
//! 端点（scope `/service/exchange-source`）：CRUD 路由 +
//! `POST /discovery-runs/{id}/execute` 发现探测（outbound-client 治理车道，结果写回 run meta）。

pub mod ext_schema;
pub mod file_sample;
pub mod handlers;
pub mod models;
pub mod repositories;
pub mod services;

use actix_web::web;

pub fn register_service_routes(cfg: &mut web::ServiceConfig) {
    cfg.service(web::scope("/service/exchange-source").configure(handlers::register));
}

#[cfg(test)]
mod tests {
    use crate::models::*;
    use crud::AliothDbEntity;

    #[test]
    fn external_system_maps_to_declared_table_and_coords() {
        assert_eq!(ExternalSystem::table_name(), r#"isahl.zc_id_protocol"#);
        assert_eq!(ExternalSystem::ENTITY_NAME, "external_system");
        assert_eq!(ExternalSystem::DK_SCENE, Some("JB"));
        assert_eq!(ExternalSystem::DK_FACTOR, Some("GEA"));
        assert_eq!(ExternalSystem::DK_FUNCTION, Some("↑_HF"));
        assert!(ExternalSystem::SELECT_FIELDS.contains(r#"notice"#));
    }

    #[test]
    fn discovery_run_maps_to_declared_table_and_coords() {
        assert_eq!(
            DiscoveryRun::table_name(),
            r#"isahl."zc_id_oper-observe_prj""#
        );
        assert_eq!(DiscoveryRun::ENTITY_NAME, "discovery_run");
        assert_eq!(DiscoveryRun::DK_SCENE, Some("JB"));
        assert_eq!(DiscoveryRun::DK_FACTOR, Some("FRA"));
        assert_eq!(DiscoveryRun::DK_FUNCTION, Some("↑_HF"));
        assert!(DiscoveryRun::SELECT_FIELDS.contains(r#"notice"#));
        assert!(DiscoveryRun::SELECT_FIELDS.contains(r#"qk_period"#));
        assert!(DiscoveryRun::SELECT_FIELDS.contains(r#"fk_subject"#));
        assert!(DiscoveryRun::SELECT_FIELDS.contains(r#"fk_operator"#));
    }

    #[test]
    fn connection_endpoint_maps_to_declared_table_and_coords() {
        assert_eq!(
            ConnectionEndpoint::table_name(),
            r#"isahl."zc_id_prot-openapi_config""#
        );
        assert_eq!(ConnectionEndpoint::ENTITY_NAME, "connection_endpoint");
        assert_eq!(ConnectionEndpoint::DK_SCENE, Some("JB"));
        assert_eq!(ConnectionEndpoint::DK_FACTOR, Some("GEA"));
        assert_eq!(ConnectionEndpoint::DK_FUNCTION, Some("↓_HF"));
        assert!(ConnectionEndpoint::SELECT_FIELDS.contains(r#"notice"#));
    }

    /// 通用写径 NGAC 资源类型一致性：显式 `NGAC_RESOURCE_TYPE` MUST 等于既有复数注册名
    /// （URL / `ResourceTypeDef` / seed 不变；非空 override 时 `crud::handler` 不追加 `s`）。
    #[test]
    fn entity_resource_types_match_registered_names() {
        use crate::models::*;
        use crate::services::{
            RESOURCE_CONNECTION_ENDPOINTS, RESOURCE_DISCOVERY_RUNS, RESOURCE_EXTERNAL_SYSTEMS,
        };
        use crud::AliothDbEntity;
        assert_eq!(
            ExternalSystem::NGAC_RESOURCE_TYPE,
            RESOURCE_EXTERNAL_SYSTEMS
        );
        assert_eq!(DiscoveryRun::NGAC_RESOURCE_TYPE, RESOURCE_DISCOVERY_RUNS);
        assert_eq!(
            ConnectionEndpoint::NGAC_RESOURCE_TYPE,
            RESOURCE_CONNECTION_ENDPOINTS
        );
    }

    /// Foundry 状态机声明键 MUST 与单数 `ENTITY_NAME` 一致：运行期以
    /// `crud::handler::entity_keys`（`[ENTITY_NAME, 物理表名]`）**字面**匹配 `extensions/*.yaml`
    /// 的 `entity:`；键漂移 = 状态机静默失效（无错误、无副作用）。
    #[test]
    fn foundry_statemachine_keys_match_entity_names() {
        const YAML: &str = include_str!(
            "../../../../../../../Alioth/Apps/cta-foundry/extensions/statemachines.yaml"
        );
        let declared: Vec<&str> = YAML
            .lines()
            .filter_map(|l| l.trim().strip_prefix("- entity:"))
            .map(str::trim)
            .collect();
        assert_eq!(
            declared,
            vec!["ingest_job", "discovery_run", "archive_vault"],
            "状态机 entity 键 MUST 为单数 ENTITY_NAME（实得 {declared:?}）"
        );
    }
}

#[cfg(test)]
mod discovery_tests {
    use crate::services::{
        bounded_command_error, extract_base_url, sanitize_probe_error, PROBE_ERROR_MAX_CHARS,
    };
    use serde_json::json;

    #[test]
    fn extracts_trimmed_base_url_from_settings() {
        assert_eq!(
            extract_base_url(&json!({"base_url": " http://127.0.0.1:9001/ "})),
            Some("http://127.0.0.1:9001/".to_string())
        );
    }

    #[test]
    fn missing_or_empty_base_url_yields_none() {
        assert_eq!(extract_base_url(&json!({})), None);
        assert_eq!(extract_base_url(&json!({"base_url": ""})), None);
        assert_eq!(extract_base_url(&json!({"base_url": "   "})), None);
        assert_eq!(extract_base_url(&json!({"base_url": 123})), None); // 非 string
    }

    #[test]
    fn sanitizer_strips_url_userinfo_and_query_credentials() {
        let raw = "request to https://ops:canary-secret@erp.example/api?token=canary-token failed";
        let out = sanitize_probe_error(raw);
        assert!(!out.contains("canary-secret"), "{out}");
        assert!(!out.contains("canary-token"), "{out}");
        assert!(out.contains("https://***@erp.example/api"), "{out}");
    }

    #[test]
    fn sanitizer_keeps_non_url_tokens_and_bounds_length() {
        assert_eq!(sanitize_probe_error("i/o timeout"), "i/o timeout");
        let long = "x".repeat(PROBE_ERROR_MAX_CHARS + 20);
        let out = sanitize_probe_error(&long);
        assert_eq!(
            out.chars().count(),
            PROBE_ERROR_MAX_CHARS + 1,
            "截断后仅一个省略号"
        );
        assert!(out.ends_with('…'));
    }

    #[test]
    fn bounded_error_never_echoes_database_or_serialization_text() {
        let db = bounded_command_error(common::AliothError::Database(
            "duplicate key DETAIL: Key (code)=(canary-secret)".to_string(),
        ));
        let text = db.to_string();
        assert!(matches!(db, common::AliothError::Database(_)));
        assert!(!text.contains("canary-secret"), "{text}");
        assert!(text.chars().count() <= PROBE_ERROR_MAX_CHARS, "{text}");

        let raw = serde_json::from_str::<i32>("\"canary-secret\"").unwrap_err();
        assert!(raw.to_string().contains("canary-secret"));
        let err = bounded_command_error(common::AliothError::Serialization(raw));
        let text = err.to_string();
        assert!(matches!(err, common::AliothError::Internal(_)));
        assert!(!text.contains("canary-secret"), "{text}");
        assert!(text.chars().count() <= PROBE_ERROR_MAX_CHARS, "{text}");
    }

    #[test]
    fn bounded_error_sanitizes_internal_urls_and_preserves_business_4xx() {
        let internal = bounded_command_error(common::AliothError::Internal(
            "fetch https://ops:canary-secret@x.example/p?t=canary-token failed".to_string(),
        ));
        let text = internal.to_string();
        assert!(matches!(internal, common::AliothError::Internal(_)));
        assert!(!text.contains("canary-secret"), "{text}");
        assert!(!text.contains("canary-token"), "{text}");
        assert!(text.chars().count() <= PROBE_ERROR_MAX_CHARS, "{text}");

        let constraint = bounded_command_error(common::AliothError::BadRequest(
            "约束违反: Key (code)=(canary-secret)".to_string(),
        ));
        let text = constraint.to_string();
        assert!(matches!(constraint, common::AliothError::BadRequest(_)));
        assert!(!text.contains("canary-secret"), "{text}");

        let not_found = bounded_command_error(common::AliothError::NotFound(
            "discovery_runs 7".to_string(),
        ));
        assert!(matches!(not_found, common::AliothError::NotFound(_)));
        assert!(not_found.to_string().contains("discovery_runs 7"));
    }
}
