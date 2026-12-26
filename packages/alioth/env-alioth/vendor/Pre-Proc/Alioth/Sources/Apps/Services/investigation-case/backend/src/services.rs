//! investigation-case 服务常量 — NGAC 资源类型单源声明。
//!
//! `crud::handler` 的通用写径以 [`crud::AliothDbEntity::NGAC_RESOURCE_TYPE`] 判定授权；
//! 本常量与 `service.json` / `gateway-host` 组合根 `ResourceTypeDef` / NGAC 种子 MUST 三方一致。

/// 案件资源类型（注册面复数名）
pub const RESOURCE_INVESTIGATION_CASES: &str = "investigation_cases";

/// 风险规则配置资源类型（`zc_id_form-mapping`，`RR-` 码分区；Task 6）。
pub const RESOURCE_RISK_RULES: &str = "risk_rules";

/// 风险发现资源类型（`zc_id_even-issue`，`RF-` 码分区；Task 6）。
pub const RESOURCE_RISK_FINDINGS: &str = "risk_findings";

/// 处置任务资源类型（`zc_id_task-commission`，`DT-` 码分区；Task 7）。
pub const RESOURCE_DISPOSITION_TASKS: &str = "disposition_tasks";

/// 线索资源类型（`zc_id_even-issue`，`LD-` 码分区；Task 7）。
pub const RESOURCE_LEADS: &str = "leads";

/// 证据选材资源类型（读径 `zc_id_prod-investigation` 按 `ES-` 码分区，写径落叶
/// `zc_id_prod-survey-request`；Task 8 草稿）。
pub const RESOURCE_EVIDENCE_SELECTIONS: &str = "evidence_selections";
