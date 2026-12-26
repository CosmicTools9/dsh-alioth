//! exchange-archive — CTA 交换链路服务后端（CRUD + 归档/还原端点；零 DDL）
//!
//! 端点（scope `/service/exchange-archive`）：CRUD 路由 +
//! `POST /archive-vaults/{id}/archive`（快照）与 `POST /archive-vaults/{id}/restore`（回放）。

pub mod custody;
pub mod evidence_package;
pub mod handlers;
pub mod models;
pub mod repositories;
pub mod services;

use actix_web::web;

pub fn register_service_routes(cfg: &mut web::ServiceConfig) {
    cfg.service(web::scope("/service/exchange-archive").configure(handlers::register));
}

#[cfg(test)]
mod tests {
    use crate::models::*;
    use crud::AliothDbEntity;

    #[test]
    fn archive_batch_maps_to_declared_table_and_coords() {
        // 叶表而非父表：父表读径会并入库房/URL/路径等兄弟叶的行。
        assert_eq!(ArchiveBatch::table_name(), r#"isahl."zc_id_stor-ctn-fold""#);
        assert_eq!(ArchiveBatch::ENTITY_NAME, "archive_batches");
        assert_eq!(ArchiveBatch::DK_SCENE, Some("JA"));
        assert_eq!(ArchiveBatch::DK_FACTOR, Some("GFA"));
        assert_eq!(ArchiveBatch::DK_FUNCTION, Some("↓_KA"));
        assert!(ArchiveBatch::SELECT_FIELDS.contains(r#"notice"#));
        assert!(ArchiveBatch::SELECT_FIELDS.contains(r#"fk_config"#));
        assert!(ArchiveBatch::SELECT_FIELDS.contains(r#"qk_capacity"#));
        assert!(ArchiveBatch::SELECT_FIELDS.contains(r#"ak_attachment"#));
    }

    #[test]
    fn archive_vault_maps_to_declared_table_and_coords() {
        assert_eq!(
            ArchiveVault::table_name(),
            r#"isahl."zc_id_stor-plc-repository""#
        );
        assert_eq!(ArchiveVault::ENTITY_NAME, "archive_vault");
        assert_eq!(ArchiveVault::DK_SCENE, Some("JA"));
        assert_eq!(ArchiveVault::DK_FACTOR, Some("CDA"));
        assert_eq!(ArchiveVault::DK_FUNCTION, Some("↓_FH"));
        assert!(ArchiveVault::SELECT_FIELDS.contains(r#"notice"#));
        assert!(ArchiveVault::SELECT_FIELDS.contains(r#"url"#));
        assert!(ArchiveVault::SELECT_FIELDS.contains(r#"ck_timezone"#));
        assert!(ArchiveVault::SELECT_FIELDS.contains(r#"qk_capacity"#));
    }

    #[test]
    fn restore_run_maps_to_declared_table_and_coords() {
        assert_eq!(RestoreRun::table_name(), r#"isahl."zc_id_even-log""#);
        assert_eq!(RestoreRun::ENTITY_NAME, "restore_run");
        assert_eq!(RestoreRun::DK_SCENE, Some("TX"));
        assert_eq!(RestoreRun::DK_FACTOR, Some("FHC"));
        assert_eq!(RestoreRun::DK_FUNCTION, Some("↓_EX"));
        assert!(RestoreRun::SELECT_FIELDS.contains(r#"notice"#));
        assert!(RestoreRun::SELECT_FIELDS.contains(r#"qk_date"#));
        assert!(RestoreRun::SELECT_FIELDS.contains(r#"fk_place"#));
    }
}

#[cfg(test)]
mod archive_tests {
    use crate::models::parse_source_pointer;

    #[test]
    fn parses_whitelisted_pointer() {
        let (c, v) = parse_source_pointer("zc_id_even-log|fk_subject| 123 ").unwrap();
        assert_eq!(c, "fk_subject");
        assert_eq!(v, 123);
        let (c2, v2) = parse_source_pointer("zc_id_even-log|id|7").unwrap();
        assert_eq!(c2, "id");
        assert_eq!(v2, 7);
    }

    #[test]
    fn rejects_unknown_table_column_or_non_numeric_value() {
        assert!(parse_source_pointer("zc_id_stor-data|id|1").is_none()); // 非白名单表
        assert!(parse_source_pointer("zc_id_even-log|code|abc").is_none()); // 非白名单列 + 非数值
        assert!(parse_source_pointer("zc_id_even-log|id|xyz").is_none()); // 值非 i64
        assert!(parse_source_pointer("isahl.zc_id_even-log|id|1").is_none()); // 带库名前缀注入面
        assert!(parse_source_pointer("").is_none());
        assert!(parse_source_pointer("zc_id_even-log|id|1; DROP TABLE x").is_none());
    }
}

#[cfg(test)]
mod feedback_tests {
    use crate::services::{bounded_command_error, sanitize_feedback_text, FEEDBACK_MAX_CHARS};
    use common::AliothError;

    #[test]
    fn sanitizer_strips_url_userinfo_and_query_credentials() {
        let raw = "request https://ops:canary-secret@vault.example/api?token=canary-token failed";
        let out = sanitize_feedback_text(raw);
        assert!(!out.contains("canary-secret"), "{out}");
        assert!(!out.contains("canary-token"), "{out}");
        assert!(out.contains("https://***@vault.example/api"), "{out}");
    }

    #[test]
    fn sanitizer_bounds_output_with_single_ellipsis() {
        assert_eq!(sanitize_feedback_text("i/o timeout"), "i/o timeout");
        let long = "x".repeat(FEEDBACK_MAX_CHARS + 20);
        let out = sanitize_feedback_text(&long);
        assert_eq!(
            out.chars().count(),
            FEEDBACK_MAX_CHARS + 1,
            "截断后仅一个省略号"
        );
        assert!(out.ends_with('…'));
    }

    #[test]
    fn database_and_serialization_errors_do_not_echo_raw_text() {
        let db = bounded_command_error(AliothError::Database(
            "duplicate key DETAIL: Key (code)=(canary-secret)".to_string(),
        ));
        let text = db.to_string();
        assert!(matches!(db, AliothError::Database(_)));
        assert!(!text.contains("canary-secret"), "{text}");
        assert!(text.chars().count() <= FEEDBACK_MAX_CHARS, "{text}");

        let raw = serde_json::from_str::<i32>("\"canary-secret\"").unwrap_err();
        assert!(raw.to_string().contains("canary-secret"));
        let err = bounded_command_error(AliothError::Serialization(raw));
        let text = err.to_string();
        assert!(matches!(err, AliothError::Internal(_)));
        assert!(!text.contains("canary-secret"), "{text}");
        assert!(text.chars().count() <= FEEDBACK_MAX_CHARS, "{text}");
    }

    #[test]
    fn internal_and_constraint_errors_are_sanitized_or_fixed() {
        let internal = bounded_command_error(AliothError::Internal(
            "fetch https://ops:canary-secret@x.example/p?t=canary-token failed".to_string(),
        ));
        let text = internal.to_string();
        assert!(matches!(internal, AliothError::Internal(_)));
        assert!(!text.contains("canary-secret"), "{text}");
        assert!(!text.contains("canary-token"), "{text}");
        assert!(text.chars().count() <= FEEDBACK_MAX_CHARS, "{text}");

        let constraint = bounded_command_error(AliothError::BadRequest(
            "约束违反: Key (code)=(canary-secret)".to_string(),
        ));
        let text = constraint.to_string();
        assert!(matches!(constraint, AliothError::BadRequest(_)));
        assert!(!text.contains("canary-secret"), "{text}");
        assert!(text.chars().count() <= FEEDBACK_MAX_CHARS, "{text}");

        // 非数据库约束的 4xx 语义原样保留（不吞业务消息）。
        let not_found =
            bounded_command_error(AliothError::NotFound("archive_vaults 7".to_string()));
        assert!(matches!(not_found, AliothError::NotFound(_)));
        assert!(not_found.to_string().contains("archive_vaults 7"));
    }

    /// 通用写径 NGAC 资源类型一致性：显式 `NGAC_RESOURCE_TYPE` MUST 等于既有复数注册名
    /// （`archive_batches`/`archive_vaults`/`restore_runs`，URL/ResourceTypeDef/seed 不变）。
    #[test]
    fn entity_resource_types_match_registered_names() {
        use crate::models::*;
        use crate::services::{
            RESOURCE_ARCHIVE_BATCHES, RESOURCE_ARCHIVE_VAULTS, RESOURCE_RESTORE_RUNS,
        };
        use crud::AliothDbEntity;
        assert_eq!(ArchiveBatch::NGAC_RESOURCE_TYPE, RESOURCE_ARCHIVE_BATCHES);
        assert_eq!(ArchiveVault::NGAC_RESOURCE_TYPE, RESOURCE_ARCHIVE_VAULTS);
        assert_eq!(RestoreRun::NGAC_RESOURCE_TYPE, RESOURCE_RESTORE_RUNS);
    }
}
