//! investigation-case — CTA 案件主档服务后端（CRUD，零 DDL）
//!
//! 端点（scope `/service/investigation-case`）：`/cases` 的 list/create/get/update/delete/batch
//! 全部由 `crud::crud_routes` 工厂展开；写径复用框架 NGAC 资源类型 `investigation_cases`。
//!
//! 领域动作（Task 5）：`basis_invalidation::invalidate_dependents_tx` = 显式修正失效
//! （supersede 旧事实版本 → 已注册依赖行型标 `basis-changed` + 状态桥 + fail-closed）。
//!
//! 风险面（Task 6）：`risk_rules`（四类确定性规则，typed params + 版本化配置）+
//! `risk_evaluation`（可见性先行编排；输入不完整 ⇒ incomplete）+ `/risk-rules`、
//! `/risk-findings` 端点（与 causal `derive-rules` 完全分离）；发现落
//! `zc_id_even-issue`（`RF-` 码 + 静态坐标 `TX/FHC/↓_FF` 分区，timeline 对象形态
//! 永不满足 canonical 数组判据）。

pub mod basis_invalidation;
pub mod disposition;
pub mod evidence_selection;
pub mod handlers;
pub mod lead;
pub mod models;
pub mod observation;
pub mod repositories;
pub mod risk_evaluation;
pub mod risk_rules;
pub mod services;

use actix_web::web;

/// 本服务资源类型的属权表（NGAC 资源类型 → 物理叶表；与各实体 `table_name()` 同源）。
const OWNERSHIP_TABLES: [(&str, &str); 6] = [
    (
        services::RESOURCE_INVESTIGATION_CASES,
        "zc_id_prjt-inte_ctrl-case",
    ),
    (services::RESOURCE_RISK_RULES, "zc_id_form-mapping"),
    (services::RESOURCE_RISK_FINDINGS, "zc_id_even-issue"),
    (
        services::RESOURCE_DISPOSITION_TASKS,
        "zc_id_task-commission",
    ),
    (services::RESOURCE_LEADS, "zc_id_even-issue"),
    (
        services::RESOURCE_EVIDENCE_SELECTIONS,
        "zc_id_prod-investigation",
    ),
];

/// 属权表注册（进程级注册表，幂等 upsert）。可见集解析器按「资源类型 → 物理表」枚举行级
/// OA（创建者派生 + 行授予）；类型未注册 ⇒ 解析不出表 ⇒ fail-closed 只剩集合哨兵 `0`，
/// 非 admin 用户看不到自己创建的案件 / 线索 / 发现（admin 走全量豁免，不暴露）。
/// 平台默认集只含核心实体，ns 资源类型由本服务组合根自注册（与 SSO 启动注册同一张表）。
fn register_ownership_tables() {
    common::ngac_org::register_ownership_tables(
        OWNERSHIP_TABLES
            .iter()
            .map(|(resource_type, table)| ((*resource_type).to_string(), (*table).to_string())),
    );
}

pub fn register_service_routes(cfg: &mut web::ServiceConfig) {
    register_ownership_tables();
    cfg.service(web::scope("/service/investigation-case").configure(handlers::register));
}

#[cfg(test)]
mod tests {
    use crate::models::{Case, CreateCaseRequest};
    use crate::services::RESOURCE_INVESTIGATION_CASES;
    use crud::AliothDbEntity;

    #[test]
    fn case_maps_to_declared_table_and_coords() {
        assert_eq!(Case::table_name(), r#"isahl."zc_id_prjt-inte_ctrl-case""#);
        assert_eq!(Case::ENTITY_NAME, "investigation_case");
        assert_eq!(Case::NGAC_RESOURCE_TYPE, RESOURCE_INVESTIGATION_CASES);
        // SOFT_DELETE 是编译期常量，`assert!(Case::SOFT_DELETE)` 会命中
        // clippy::assertions_on_constants（且为恒真断言）——行为面由 delete 读径测试覆盖。
        assert_eq!(Case::DK_SCENE, Some("WW"));
        assert_eq!(Case::DK_FACTOR, Some("FBC"));
        assert_eq!(Case::DK_FUNCTION, Some("↓_EY"));
        // 字段映射单源：业务列全部在 SELECT_FIELDS，且不含授权/坐标列。
        for col in [
            "notice AS name",
            "comments AS summary",
            "fk_launcher AS launcher",
            "fk_group AS \"group\"",
            "ck_category AS category",
            "qk_progress AS progress",
            "lk_health AS health",
            "lk_priority AS priority",
            "qk_amount AS amount",
            "fk_parent AS parent",
            "timeline",
            "ak_attachment AS attachments",
            "operated_by_id AS operated_by",
        ] {
            assert!(
                Case::SELECT_FIELDS.contains(col),
                "SELECT_FIELDS 缺 {col}: {}",
                Case::SELECT_FIELDS
            );
        }
        for forbidden in [
            "ak_access_user",
            "ak_permit_user",
            "ak_benefit_user",
            "dk_scene",
            "projection",
        ] {
            assert!(
                !Case::SELECT_FIELDS.contains(forbidden),
                "SELECT_FIELDS MUST NOT 暴露 {forbidden}"
            );
        }
        // 无 status 列：实体契约不得出现 status 字段（进度只走 progress）。
        let req = serde_json::to_value(CreateCaseRequest::default()).unwrap();
        assert!(!req.as_object().unwrap().contains_key("status"));
    }

    #[test]
    fn id_fields_serialize_as_strings() {
        let json = serde_json::to_value(CreateCaseRequest {
            parent: Some(9_223_372_036_854_775_000),
            amount: Some(123),
            attachments: Some(vec![9_000_000_000_000_000_001]),
            ..Default::default()
        })
        .unwrap();
        assert_eq!(json["parent"], "9223372036854775000");
        assert!(json["amount"].as_str().is_some());
        assert_eq!(
            serde_json::from_value::<CreateCaseRequest>(json)
                .unwrap()
                .parent,
            Some(9_223_372_036_854_775_000)
        );
    }

    #[test]
    fn risk_entities_map_to_declared_tables_and_coords() {
        use crate::models::{RiskFinding, RiskRuleConfig};
        use crate::services::{RESOURCE_RISK_FINDINGS, RESOURCE_RISK_RULES};
        // 单数 ENTITY_NAME + 显式 RESOURCE 常量（Global Constraints）。
        assert_eq!(
            RiskRuleConfig::table_name(),
            r#"isahl."zc_id_form-mapping""#
        );
        assert_eq!(RiskRuleConfig::ENTITY_NAME, "risk_rule");
        assert_eq!(RiskRuleConfig::NGAC_RESOURCE_TYPE, RESOURCE_RISK_RULES);
        assert_eq!(RiskFinding::table_name(), r#"isahl."zc_id_even-issue""#);
        assert_eq!(RiskFinding::ENTITY_NAME, "risk_finding");
        assert_eq!(RiskFinding::NGAC_RESOURCE_TYPE, RESOURCE_RISK_FINDINGS);
        // 风险面静态坐标三方一致（service.json / models / repositories RISK_COORD）。
        // 发现行坐标与 canonical 分区隔离；规则配置载体无 dk_* 列 ⇒ ROW_FILTER 分区。
        assert_eq!(
            (
                RiskRuleConfig::DK_SCENE,
                RiskRuleConfig::DK_FACTOR,
                RiskRuleConfig::DK_FUNCTION
            ),
            (None, None, None),
            "zc_id_form-mapping 无 dk_* 列（分区 = RR- 码 ROW_FILTER）"
        );
        assert_eq!(
            (
                RiskFinding::DK_SCENE,
                RiskFinding::DK_FACTOR,
                RiskFinding::DK_FUNCTION
            ),
            (Some("TX"), Some("FHC"), Some("↓_FF"))
        );
        assert_ne!(
            (
                RiskFinding::DK_SCENE,
                RiskFinding::DK_FACTOR,
                RiskFinding::DK_FUNCTION
            ),
            (Some("TX"), Some("FHC"), Some("↓_EP")),
            "风险行坐标 MUST 与 canonical 分区隔离"
        );
    }
}
