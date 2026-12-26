//! exchange-ingest — CTA 交换链路服务后端（CRUD + 转化执行端点；零 DDL）
//!
//! 端点（scope `/service/exchange-ingest`）：CRUD 路由 +
//! `POST /ingest-jobs/{id}/run` 转化执行（按 active 规则映射 timeline，摘要写回 job meta）。

pub mod canonical_fact;
pub mod document_adapter;
pub mod ext_schema;
pub mod extraction;
pub mod file_load;
pub mod handlers;
pub mod llm_adapter;
pub mod models;
pub mod repositories;
pub mod rule_script;
pub mod services;

use actix_web::web;

pub fn register_service_routes(cfg: &mut web::ServiceConfig) {
    cfg.service(web::scope("/service/exchange-ingest").configure(handlers::register));
}

#[cfg(test)]
mod tests {
    use crate::models::*;
    use crud::AliothDbEntity;

    #[test]
    fn ingest_job_maps_to_declared_table_and_coords() {
        assert_eq!(IngestJob::table_name(), r#"isahl."zc_id_oper-action_prj""#);
        assert_eq!(IngestJob::ENTITY_NAME, "ingest_job");
        assert_eq!(IngestJob::DK_SCENE, Some("JB"));
        assert_eq!(IngestJob::DK_FACTOR, Some("FHC"));
        assert_eq!(IngestJob::DK_FUNCTION, Some("↓_GG"));
        assert!(IngestJob::SELECT_FIELDS.contains(r#"notice"#));
        assert!(IngestJob::SELECT_FIELDS.contains(r#"tk_batch_no"#));
        assert!(IngestJob::SELECT_FIELDS.contains(r#"qk_period"#));
        assert!(IngestJob::SELECT_FIELDS.contains(r#"fk_subject"#));
        // 编排允许键：类型匹配才发布（change fix-ingest-orchestration-integrity）。
        for key in [
            r#"meta->>'sourceKind' END AS "sourceKind""#,
            r#"meta->>'runMode' END AS "runMode""#,
            r#"meta->'schedule' END AS "schedule""#,
            r#"meta->>'owner' END AS "owner""#,
        ] {
            assert!(IngestJob::SELECT_FIELDS.contains(key), "{key}");
        }
        // 同叶异分区排除：想定模拟行（单源常量原文）+ 定位补全运行行。
        assert!(IngestJob::ROW_FILTER.contains(crate::canonical_fact::SIMULATED_ROW_EXCLUSION));
        assert!(IngestJob::ROW_FILTER.contains(crate::foreign_run_exclusion!()));
    }

    #[test]
    fn job_meta_validation_rejects_reserved_keys_and_bad_types() {
        use crate::repositories::validate_job_meta as validate;
        use serde_json::json;
        assert!(validate(None).unwrap().is_none());
        assert!(
            validate(Some(json!({"sourceKind": "manual", "runMode": "manual",
                                 "schedule": {"type": "manual"}, "owner": "ops"})))
            .is_ok()
        );
        for bad in [
            json!("text"),
            json!(["a"]),
            json!({"recordsTotal": 3}),
            json!({"jobId": "1"}),
            json!({"pipeline": {}}),
            json!({"sourceKind": ""}),
            json!({"runMode": 7}),
            json!({"owner": " "}),
            json!({"schedule": "daily"}),
        ] {
            assert!(validate(Some(bad.clone())).is_err(), "{bad}");
        }
    }

    #[test]
    fn transform_rule_maps_to_declared_table_and_coords() {
        assert_eq!(TransformRule::table_name(), r#"isahl."zc_id_form-mapping""#);
        assert_eq!(TransformRule::ENTITY_NAME, "transform_rule");
        assert_eq!(TransformRule::DK_SCENE, Some("JB"));
        assert_eq!(TransformRule::DK_FACTOR, Some("CDB"));
        assert_eq!(TransformRule::DK_FUNCTION, Some("↓_EP"));
        assert!(TransformRule::SELECT_FIELDS.contains(r#"notice"#));
    }

    #[test]
    fn ingest_record_maps_to_ext_file_load() {
        assert_eq!(IngestRecord::table_name(), "ext_cta_extract.file_load");
        assert_eq!(IngestRecord::ENTITY_NAME, "ingest_record");
        assert_eq!(IngestRecord::DK_SCENE, None);
        assert_eq!(IngestRecord::DK_FACTOR, None);
        assert_eq!(IngestRecord::DK_FUNCTION, None);
        assert!(IngestRecord::SELECT_FIELDS.contains(r#"notice"#));
        assert!(IngestRecord::SELECT_FIELDS.contains(r#"qk_date"#));
        assert!(IngestRecord::SELECT_FIELDS.contains(r#"fk_place"#));
        assert!(IngestRecord::SELECT_FIELDS.contains(r#"ak_source"#));
    }
}

#[cfg(test)]
mod run_tests {
    use crate::rule_script::{apply_rules, validate_functions};
    use serde_json::json;

    #[test]
    fn validates_generated_script() {
        let script = r#"
            let out = #{};
            out["amount"] = ctx["qty"];
            #{ "values": out, "drop_if_empty": [] }
        "#;
        validate_functions(script).unwrap();
    }

    #[test]
    fn applies_mappings_to_object_timeline() {
        let tl = json!({"qty": 3, "unit_price": 10});
        let script = r#"
            let out = #{};
            out["amount"] = ctx["qty"];
            out["price"] = ctx["unit_price"];
            out["miss"] = if ctx.contains("absent") { ctx["absent"] } else { () };
            #{ "values": out, "drop_if_empty": [] }
        "#;
        let out = apply_rules(&tl, script).unwrap();
        assert_eq!(out.mapped, 2);
        assert_eq!(out.skipped, 1);
        assert!(!out.dropped);
        assert_eq!(out.timeline["amount"], json!(3));
        assert_eq!(out.timeline["qty"], json!(3)); // 源字段保留
    }

    #[test]
    fn non_object_timeline_skips_all() {
        let tl = json!([1, 2]);
        let script = "#{ \"values\": #{}, \"drop_if_empty\": [] }";
        let out = apply_rules(&tl, script).unwrap();
        assert_eq!(out.mapped, 0);
        assert_eq!(out.skipped, 1);
        assert_eq!(out.timeline, tl);
    }
}

#[cfg(test)]
mod feedback_tests {
    use crate::services::{bounded_command_error, sanitize_feedback_text, FEEDBACK_MAX_CHARS};
    use common::AliothError;

    #[test]
    fn sanitizer_strips_userinfo_and_query_and_bounds_length() {
        let out = sanitize_feedback_text("https://ops:secret@host.example/x?token=secret#frag");
        assert!(!out.contains("secret"), "{out}");
        assert_eq!(out, "https://***@host.example/x");
        let long = "a".repeat(FEEDBACK_MAX_CHARS + 50);
        assert_eq!(
            sanitize_feedback_text(&long).chars().count(),
            FEEDBACK_MAX_CHARS + 1
        );
    }

    #[test]
    fn database_and_constraint_errors_never_publish_raw_text() {
        let raw =
            "duplicate key value violates unique constraint \"x\" DETAIL: Key (code)=(CANARY)";
        for err in [
            AliothError::Database(raw.to_string()),
            AliothError::BadRequest(format!("约束违反: {raw}")),
        ] {
            let out = bounded_command_error(err);
            assert!(!out.to_string().contains("CANARY"), "{out}");
            assert!(!out.to_string().contains(raw), "{out}");
        }
        let internal = bounded_command_error(AliothError::Internal(
            "https://ops:CANARY@h/x?t=CANARY 失败".to_string(),
        ));
        assert!(!internal.to_string().contains("CANARY"), "{internal}");
    }

    /// 通用写径 NGAC 资源类型一致性：显式 `NGAC_RESOURCE_TYPE` MUST 等于既有复数注册名。
    #[test]
    fn entity_resource_types_match_registered_names() {
        use crate::models::*;
        use crate::services::{
            RESOURCE_INGEST_JOBS, RESOURCE_INGEST_RECORDS, RESOURCE_TRANSFORM_RULES,
        };
        use crud::AliothDbEntity;
        assert_eq!(IngestJob::NGAC_RESOURCE_TYPE, RESOURCE_INGEST_JOBS);
        assert_eq!(TransformRule::NGAC_RESOURCE_TYPE, RESOURCE_TRANSFORM_RULES);
        assert_eq!(IngestRecord::NGAC_RESOURCE_TYPE, RESOURCE_INGEST_RECORDS);
    }
}
