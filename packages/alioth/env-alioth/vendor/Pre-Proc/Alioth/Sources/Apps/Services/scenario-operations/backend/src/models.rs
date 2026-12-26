//! scenario-operations — 想定作战领域实体模型（C4D- 行分区，零 DDL）。
//!
//! 每个逻辑实体按其 live 映射落在共享模型叶表；隔离机制 = `C4D-` code 前缀 +
//! 独立坐标三元组（`CA/FBD/↓_EX`，非 canonical `TX/FHC/↓_EP`）+ `scenarioId`。
//! 结构化子域写既有 JSON 列（`zc_id_plan.exclude` / `zc_id_even-log.timeline` /
//! `zc_id_oper-*.meta` / `zc_id_prod-made.timeline`），读径以 `->` 投影为 DTO 字段。

use crud::{AliothDbEntity, Identifiable};
use serde::{Deserialize, Serialize};
use sqlx::FromRow;

/// 本服务独立坐标三元组（code 形式；运行期经 ontology-binding 解析 ZUID）。
pub const C4D_COORD: (&str, &str, &str) = ("CA", "FBD", "↓_EX");
/// IntelRequirement 的设计·实例坐标（CC-MODEL-010）；`_f_/_t_` 由 `dk_function` 派生。
pub const C4D_REQ_COORD: (&str, &str, &str) = ("CI", "FBI", "↑_IQ");

// `C4D-` 行分区码（每类实体一个固定 code；共享表内以 ROW_FILTER 判别）。
pub const CODE_SCENARIO: &str = "C4D-SCN";
pub const CODE_SNAPSHOT: &str = "C4D-SNP";
pub const CODE_TARGET: &str = "C4D-TGT";
pub const CODE_EVENT: &str = "C4D-EVT";
pub const CODE_RECON_TASK: &str = "C4D-RCN";
pub const CODE_INTEL_PRODUCT: &str = "C4D-INT";
pub const CODE_INTEL_SOURCE: &str = "C4D-SRC";
pub const CODE_MISSION: &str = "C4D-MSN";
pub const CODE_RECEIPT: &str = "C4D-RCPT";
pub const CODE_EXCHANGE: &str = "C4D-EXC";
pub const CODE_REPORT: &str = "C4D-RPT";
pub const CODE_OBSERVATION: &str = "C4D-OBS";
pub const CODE_DECISION: &str = "C4D-DEC";
/// 资源建议行分区码（`zc_id_msgs-op_suggestion`）。
pub const CODE_SUGGESTION: &str = "C4D-SUG";
/// 建议裁定操作行分区码（`zc_id_oper-branch_decide`，兜底分支判断叶）。
pub const CODE_BRANCH_DECIDE: &str = "C4D-BRD";
/// K-effect 评估操作（`zc_id_oper-effect_evaluate`）与关系桥分区码。
pub const CODE_EFFECT: &str = "C4D-EFF";
/// 目标毁伤事件（`zc_id_even-tar_damage`）与 `zc_id_event_rr_matter` 桥分区码。
pub const CODE_DAMAGE: &str = "C4D-DMG";
pub const CODE_LOOP_EVAL: &str = "C4D-LPE";
/// 共享想定/焦点控制快照（`zc_id_even-log` 的 append-only 控制行，零 DDL）。
pub const CODE_CONTROL: &str = "C4D-CTRL";
pub const CODE_DOMAIN_EVENT: &str = "C4D-DEV";
pub const CODE_REPLAY: &str = "C4D-RPL";
/// 快照载荷行（`zc_id_even-log`）：payload 的结构化载体，snapshot.url 指向其 id。
pub const CODE_SNAPSHOT_PAYLOAD: &str = "C4D-SNPP";
/// 载体关系桥分区码：产品→地理分区 / 操作↔审批岗位 / 产品↔质量标准。
pub const CODE_ZONE_BRIDGE: &str = "C4D-ZON";
pub const CODE_APPROVE_BRIDGE: &str = "C4D-APV";
pub const CODE_STANDARD_BRIDGE: &str = "C4D-STD";

/// 载体引用分区（`code LIKE '<prefix>%'`）：只允许引用 `C4D-` 想定对象。
pub const CARRIER_SENSOR: (&str, &str) = ("devi-sensor", "C4D-SEN%");
pub const CARRIER_ZONE: (&str, &str) = ("geog-polygon", "C4D-ZON%");
pub const CARRIER_POSITION: (&str, &str) = ("subj-position", "C4D-POST%");
pub const CARRIER_TARGET: (&str, &str) = ("prod-material-made", "C4D-TGT%");
pub const CARRIER_STANDARD: (&str, &str) = ("standard", "C4D-STD%");
/// 效果代价（`zc_id_scal-cpe`）行分区码前缀。
pub const CODE_EFFECT_COST: &str = "C4D-CPE";

/// 只允许本服务分区码（`C4D-` 前缀）；越界 ⇒ fail-closed。
pub fn ensure_c4d_code(kind: &str, code: Option<String>) -> Result<String, common::AliothError> {
    match code.map(|c| c.trim().to_string()).filter(|c| !c.is_empty()) {
        Some(c) if c.starts_with("C4D-") => Ok(c),
        Some(c) => Err(common::AliothError::BadRequest(format!(
            "code {c} 不属于 C4D- 想定分区（模拟数据隔离 fail-closed）"
        ))),
        None => Ok(kind.to_string()),
    }
}

/// 行所属想定（事件载荷 `scenarioId` 单源）。
pub trait ScenarioScoped {
    fn scenario_scope(&self) -> Option<String>;
}

// ── Scenario: isahl."zc_id_plan" ────────────────────────────────────────────

#[derive(Debug, Clone, Serialize, Deserialize, FromRow)]
#[serde(rename_all = "camelCase")]
pub struct Scenario {
    #[serde(with = "common::serde_zuid")]
    pub id: i64,
    pub code: Option<String>,
    pub name: Option<String>,
    pub comments: Option<String>,
    #[serde(with = "common::serde_zuid::opt", default)]
    pub progress: Option<i64>,
    #[serde(with = "common::serde_zuid::opt", default)]
    pub health: Option<i64>,
    #[serde(with = "common::serde_zuid::opt", default)]
    pub priority: Option<i64>,
    /// `exclude->'c4d'->>'parentScenarioId'`：五域继承上级链。
    pub parent_scenario_id: Option<String>,
    /// `exclude->'c4d'->'domains'`：L/C/G/P/F 直接值。
    pub domains: Option<serde_json::Value>,
    /// `exclude->'c4d'->'guidance'`：想定当前指引（整份覆盖，服务端盖写 updatedAt/updatedBy）。
    pub guidance: Option<serde_json::Value>,
    pub created_at: chrono::DateTime<chrono::Utc>,
    pub updated_at: chrono::DateTime<chrono::Utc>,
    /// 引用解析结果（`_refs`；由引用设施附加，非物理列）。
    #[sqlx(default)]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub _refs: Option<serde_json::Value>,
}

impl Identifiable for Scenario {
    fn id(&self) -> i64 {
        self.id
    }
}

impl ScenarioScoped for Scenario {
    fn scenario_scope(&self) -> Option<String> {
        Some(self.id.to_string())
    }
}

impl AliothDbEntity for Scenario {
    fn table_name() -> &'static str {
        r#"isahl."zc_id_plan""#
    }
    const SELECT_FIELDS: &'static str = r#"id, code, notice AS name, comments, qk_progress AS progress, lk_health AS health, lk_priority AS priority, exclude->'c4d'->>'parentScenarioId' AS parent_scenario_id, exclude->'c4d'->'domains' AS domains, exclude->'c4d'->'guidance' AS guidance, created_at, updated_at"#;
    const SEARCH_COLUMNS: &'static [&'static str] = &["notice", "code"];
    const ENTITY_NAME: &'static str = "scenario";
    const NGAC_RESOURCE_TYPE: &'static str = "scenarios";
    const SOFT_DELETE: bool = true;
    const ROW_FILTER: &'static str = "code LIKE 'C4D-SCN%'";
    // 通用写径（更新 / 删除）的坐标声明：与本服务仓储写径同源（想定实体走 `C4D_COORD`），不另造坐标。
    // 不声明时 `crud_update` / `crud_delete` 的 `resolve_dk_ctx` 对有 dk 列的表 fail-closed（400），路由形同虚设。
    const DK_SCENE: Option<&'static str> = Some(C4D_COORD.0);
    const DK_FACTOR: Option<&'static str> = Some(C4D_COORD.1);
    const DK_FUNCTION: Option<&'static str> = Some(C4D_COORD.2);
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CreateScenarioRequest {
    pub code: Option<String>,
    pub name: Option<String>,
    pub comments: Option<String>,
    #[serde(with = "common::serde_zuid::opt", default)]
    pub progress: Option<i64>,
    #[serde(with = "common::serde_zuid::opt", default)]
    pub health: Option<i64>,
    #[serde(with = "common::serde_zuid::opt", default)]
    pub priority: Option<i64>,
    pub parent_scenario_id: Option<String>,
    pub domains: Option<serde_json::Value>,
}

pub type UpdateScenarioRequest = CreateScenarioRequest;

// ── ScenarioSnapshot: isahl."zc_id_stor-data" ───────────────────────────────

#[derive(Debug, Clone, Serialize, Deserialize, FromRow)]
#[serde(rename_all = "camelCase")]
pub struct ScenarioSnapshot {
    #[serde(with = "common::serde_zuid")]
    pub id: i64,
    pub code: Option<String>,
    pub name: Option<String>,
    pub url: Option<String>,
    /// 人读备注（**不是** JSON 载荷载体）。
    /// 快照 JSON 载荷的载体 = `isahl."zc_id_even-log"` 的 `C4D-SNPP` 行（`timeline->'c4d'`），
    /// 本行 `url` 指向该行 id（`c4d://snapshot-payload/<id>`）；`ak_attachment` 保持
    /// `bigint[]` 文件引用语义。
    pub comments: Option<String>,
    #[serde(with = "common::serde_zuid::opt_seq", default)]
    pub attachments: Option<Vec<i64>>,
    pub created_at: chrono::DateTime<chrono::Utc>,
    /// 引用解析结果（`_refs`；由引用设施附加，非物理列）。
    #[sqlx(default)]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub _refs: Option<serde_json::Value>,
}

impl Identifiable for ScenarioSnapshot {
    fn id(&self) -> i64 {
        self.id
    }
}

impl AliothDbEntity for ScenarioSnapshot {
    fn table_name() -> &'static str {
        r#"isahl."zc_id_stor-plc-url""#
    }
    const SELECT_FIELDS: &'static str =
        r#"id, code, notice AS name, url, comments, ak_attachment AS attachments, created_at"#;
    const SEARCH_COLUMNS: &'static [&'static str] = &["notice", "code"];
    const ENTITY_NAME: &'static str = "scenario_snapshot";
    const NGAC_RESOURCE_TYPE: &'static str = "scenario_snapshots";
    const SOFT_DELETE: bool = true;
    const ROW_FILTER: &'static str = "code LIKE 'C4D-SNP%'";
}

// ── Target: isahl."zc_id_prod-made" ─────────────────────────────────────────

#[derive(Debug, Clone, Serialize, Deserialize, FromRow)]
#[serde(rename_all = "camelCase")]
pub struct Target {
    #[serde(with = "common::serde_zuid")]
    pub id: i64,
    pub code: Option<String>,
    pub name: Option<String>,
    pub comments: Option<String>,
    #[serde(with = "common::serde_zuid::opt", default)]
    pub variant: Option<i64>,
    #[serde(with = "common::serde_zuid::opt_seq", default)]
    pub attachments: Option<Vec<i64>>,
    pub scenario_id: Option<String>,
    pub parent_target_id: Option<String>,
    pub domains: Option<serde_json::Value>,
    /// 配载弹药/给养：`{ammunition:[{type,value,unit}], supplies:[...]}`；未写入为 null。
    pub loadout: Option<serde_json::Value>,
    pub stage: Option<String>,
    /// 主状态桥派生（`zc_id_lifecycle_r_primary-status` → `zc_id_stus-prod-made`）。
    pub status: Option<String>,
    pub status_resolved: bool,
    pub occurred_at: Option<String>,
    /// 地理分区桥（`zc_id_production_r_zone`）：最新非删除行右端 id。
    pub zone_id: Option<String>,
    /// 质量标准桥（`zc_id_production_rr_standard`）：最新非删除行右端 id。
    pub standard_id: Option<String>,
    /// 4D 轴 code（`dk_*` → 维度表 code）。
    pub scene_code: Option<String>,
    pub factor_code: Option<String>,
    pub function_code: Option<String>,
    pub created_at: chrono::DateTime<chrono::Utc>,
    pub updated_at: chrono::DateTime<chrono::Utc>,
    /// 引用解析结果（`_refs`；由引用设施附加，非物理列）。
    #[sqlx(default)]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub _refs: Option<serde_json::Value>,
}

impl Identifiable for Target {
    fn id(&self) -> i64 {
        self.id
    }
}

impl ScenarioScoped for Target {
    fn scenario_scope(&self) -> Option<String> {
        self.scenario_id.clone()
    }
}

impl AliothDbEntity for Target {
    fn table_name() -> &'static str {
        r#"isahl."zc_id_prod-material-made""#
    }
    const SELECT_FIELDS: &'static str = r#"id, code, notice AS name, comments, ck_variant AS variant, ak_attachment AS attachments, timeline->'c4d'->>'scenarioId' AS scenario_id, timeline->'c4d'->>'parentTargetId' AS parent_target_id, timeline->'c4d'->'domains' AS domains, timeline->'c4d'->'loadout' AS loadout, timeline->'c4d'->>'stage' AS stage, timeline->'c4d'->>'occurredAt' AS occurred_at, (SELECT d.code FROM isahl."zc_id_scene" d WHERE d.id = e.dk_scene) AS scene_code, (SELECT d.code FROM isahl."zc_id_factor" d WHERE d.id = e.dk_factor) AS factor_code, (SELECT d.code FROM isahl."zc_id_function" d WHERE d.id = e.dk_function) AS function_code, (SELECT st.code FROM isahl."zc_id_lifecycle_r_primary-status" ps JOIN isahl."zc_id_stus-prod-made" st ON st.id = ps.ref_right AND st.deleted_at IS NULL WHERE ps.ref_left = e.id AND ps.deleted_at IS NULL ORDER BY ps.id DESC LIMIT 1) AS status, ((SELECT st.code FROM isahl."zc_id_lifecycle_r_primary-status" ps JOIN isahl."zc_id_stus-prod-made" st ON st.id = ps.ref_right AND st.deleted_at IS NULL WHERE ps.ref_left = e.id AND ps.deleted_at IS NULL ORDER BY ps.id DESC LIMIT 1) IS NOT NULL) AS status_resolved, (SELECT z.ref_right::text FROM isahl."zc_id_production_r_zone" z WHERE z.ref_left = e.id AND z.deleted_at IS NULL AND z.code = 'C4D-ZON' ORDER BY z.id DESC LIMIT 1) AS zone_id, (SELECT s.ref_right::text FROM isahl."zc_id_production_rr_standard" s WHERE s.ref_left = e.id AND s.deleted_at IS NULL AND s.code = 'C4D-STD' ORDER BY s.id DESC LIMIT 1) AS standard_id, created_at, updated_at"#;
    const SEARCH_COLUMNS: &'static [&'static str] = &["notice", "code"];
    const ENTITY_NAME: &'static str = "target";
    const NGAC_RESOURCE_TYPE: &'static str = "targets";
    const SOFT_DELETE: bool = true;
    const ROW_FILTER: &'static str = "code LIKE 'C4D-TGT%'";
    // 通用写径的坐标声明（同 `Scenario`）：想定实体走 `C4D_COORD`。
    const DK_SCENE: Option<&'static str> = Some(C4D_COORD.0);
    const DK_FACTOR: Option<&'static str> = Some(C4D_COORD.1);
    const DK_FUNCTION: Option<&'static str> = Some(C4D_COORD.2);
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CreateTargetRequest {
    pub code: Option<String>,
    pub name: Option<String>,
    pub comments: Option<String>,
    #[serde(with = "common::serde_zuid::opt", default)]
    pub variant: Option<i64>,
    #[serde(with = "common::serde_zuid::opt_seq", default)]
    pub attachments: Option<Vec<i64>>,
    /// 必填：想定边界（string ID）。
    pub scenario_id: Option<String>,
    pub parent_target_id: Option<String>,
    pub domains: Option<serde_json::Value>,
    /// 配载弹药/给养；omit 表示不改动（更新时）。
    pub loadout: Option<serde_json::Value>,
    pub stage: Option<String>,
    /// 业务发生时间（RFC3339；列表默认按其倒序）。
    pub occurred_at: Option<String>,
    /// 地理分区引用（`zc_id_geog-polygon`，C4D-ZON%）：写 `zc_id_production_r_zone` 桥。
    pub zone_id: Option<String>,
    /// 质量标准引用（`zc_id_standard`，C4D-STD%）：写 `zc_id_production_rr_standard` 桥。
    pub standard_id: Option<String>,
}

pub type UpdateTargetRequest = CreateTargetRequest;

// ── ScenarioEvent: isahl."zc_id_even-log" ──────────────────────────────────

#[derive(Debug, Clone, Serialize, Deserialize, FromRow)]
#[serde(rename_all = "camelCase")]
pub struct ScenarioEvent {
    #[serde(with = "common::serde_zuid")]
    pub id: i64,
    pub code: Option<String>,
    pub name: Option<String>,
    pub comments: Option<String>,
    pub timeline: Option<serde_json::Value>,
    #[serde(with = "common::serde_zuid::opt", default)]
    pub date_ref: Option<i64>,
    #[serde(with = "common::serde_zuid::opt", default)]
    pub place: Option<i64>,
    #[serde(with = "common::serde_zuid::opt", default)]
    pub subject: Option<i64>,
    #[serde(with = "common::serde_zuid::opt_seq", default)]
    pub source_ids: Option<Vec<i64>>,
    pub scenario_id: Option<String>,
    pub event_type: Option<String>,
    pub occurred_at: Option<String>,
    pub target_id: Option<String>,
    pub scene_code: Option<String>,
    pub factor_code: Option<String>,
    pub function_code: Option<String>,
    pub created_at: chrono::DateTime<chrono::Utc>,
    pub updated_at: chrono::DateTime<chrono::Utc>,
    /// 引用解析结果（`_refs`；由引用设施附加，非物理列）。
    #[sqlx(default)]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub _refs: Option<serde_json::Value>,
}

impl Identifiable for ScenarioEvent {
    fn id(&self) -> i64 {
        self.id
    }
}

impl ScenarioScoped for ScenarioEvent {
    fn scenario_scope(&self) -> Option<String> {
        self.scenario_id.clone()
    }
}

impl AliothDbEntity for ScenarioEvent {
    fn table_name() -> &'static str {
        r#"isahl."zc_id_even-log""#
    }
    const SELECT_FIELDS: &'static str = r#"id, code, notice AS name, comments, timeline, qk_date AS date_ref, fk_place AS place, fk_subject AS subject, ak_source AS source_ids, timeline->'c4d'->>'scenarioId' AS scenario_id, timeline->'c4d'->>'eventType' AS event_type, timeline->'c4d'->>'occurredAt' AS occurred_at, timeline->'c4d'->>'targetId' AS target_id, (SELECT d.code FROM isahl."zc_id_scene" d WHERE d.id = e.dk_scene) AS scene_code, (SELECT d.code FROM isahl."zc_id_factor" d WHERE d.id = e.dk_factor) AS factor_code, (SELECT d.code FROM isahl."zc_id_function" d WHERE d.id = e.dk_function) AS function_code, created_at, updated_at"#;
    const SEARCH_COLUMNS: &'static [&'static str] = &["notice", "code"];
    const ENTITY_NAME: &'static str = "scenario_event";
    const NGAC_RESOURCE_TYPE: &'static str = "scenario_events";
    const SOFT_DELETE: bool = true;
    const ROW_FILTER: &'static str = "code LIKE 'C4D-EVT%'";
    // 通用写径的坐标声明（同 `Scenario`）：想定实体走 `C4D_COORD`。
    const DK_SCENE: Option<&'static str> = Some(C4D_COORD.0);
    const DK_FACTOR: Option<&'static str> = Some(C4D_COORD.1);
    const DK_FUNCTION: Option<&'static str> = Some(C4D_COORD.2);
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CreateScenarioEventRequest {
    pub code: Option<String>,
    pub name: Option<String>,
    pub comments: Option<String>,
    pub scenario_id: Option<String>,
    pub event_type: Option<String>,
    pub occurred_at: Option<String>,
    pub target_id: Option<String>,
    #[serde(with = "common::serde_zuid::opt", default)]
    pub place: Option<i64>,
    #[serde(with = "common::serde_zuid::opt", default)]
    pub subject: Option<i64>,
    #[serde(with = "common::serde_zuid::opt_seq", default)]
    pub source_ids: Option<Vec<i64>>,
    pub detail: Option<serde_json::Value>,
    /// 事件↔相关件（`zc_id_event_rr_corr-event`）；`None` = 不改关系，`Some([])` = 清空。
    /// 行级判据按模型 id 透传：`ck_correlation` / `qk_correlation-coeff` / `qk_period`。
    #[serde(default)]
    pub correlations: Option<Vec<EventCorrelationInput>>,
}

/// 事件相关件输入：目标事件 + 桥上行级判据（均为模型 id，string 编解码）。
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EventCorrelationInput {
    #[serde(with = "common::serde_zuid::opt", default)]
    pub event_id: Option<i64>,
    #[serde(with = "common::serde_zuid::opt", default)]
    pub category_id: Option<i64>,
    #[serde(with = "common::serde_zuid::opt", default)]
    pub coeff_id: Option<i64>,
    #[serde(with = "common::serde_zuid::opt", default)]
    pub period_id: Option<i64>,
}

pub type UpdateScenarioEventRequest = CreateScenarioEventRequest;

// ── ReconTask: isahl."zc_id_task-commission" ───────────────────────────────

#[derive(Debug, Clone, Serialize, Deserialize, FromRow)]
#[serde(rename_all = "camelCase")]
pub struct ReconTask {
    #[serde(with = "common::serde_zuid")]
    pub id: i64,
    pub code: Option<String>,
    pub name: Option<String>,
    pub comments: Option<String>,
    #[serde(with = "common::serde_zuid::opt", default)]
    pub subject: Option<i64>,
    #[serde(with = "common::serde_zuid::opt", default)]
    pub parent: Option<i64>,
    #[serde(with = "common::serde_zuid::opt", default)]
    pub period: Option<i64>,
    #[serde(with = "common::serde_zuid::opt", default)]
    pub priority: Option<i64>,
    #[serde(with = "common::serde_zuid::opt_seq", default)]
    pub attachments: Option<Vec<i64>>,
    pub scenario_id: Option<String>,
    /// 采集所回答的情报需求（`timeline.c4d.requirementId`）。
    pub requirement_id: Option<String>,
    pub status: Option<String>,
    pub region_id: Option<String>,
    pub authorization_basis: Option<String>,
    pub sensor_id: Option<String>,
    /// 传感器派生 code（`zc_id_devi-sensor`，引用 `sensorId` 所在行）。
    pub sensor_code: Option<String>,
    /// 侦察时段（结构化起止，RFC3339）。
    pub period_start: Option<String>,
    pub period_end: Option<String>,
    /// R→I 交接：最近回报/原始观测与回报计数（服务端派生）。
    pub latest_report_id: Option<String>,
    pub latest_observation_id: Option<String>,
    pub reported_at: Option<String>,
    pub report_count: i64,
    /// 状态字典是否已供给（`zc_id_stus-task` 行缺失 ⇒ false）。
    pub status_resolved: bool,
    pub created_at: chrono::DateTime<chrono::Utc>,
    pub updated_at: chrono::DateTime<chrono::Utc>,
    /// 引用解析结果（`_refs`；由引用设施附加，非物理列）。
    #[sqlx(default)]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub _refs: Option<serde_json::Value>,
}

impl Identifiable for ReconTask {
    fn id(&self) -> i64 {
        self.id
    }
}

impl ScenarioScoped for ReconTask {
    fn scenario_scope(&self) -> Option<String> {
        self.scenario_id.clone()
    }
}

impl AliothDbEntity for ReconTask {
    fn table_name() -> &'static str {
        r#"isahl."zc_id_task-commission""#
    }
    const SELECT_FIELDS: &'static str = r#"id, code, notice AS name, comments, fk_subject AS subject, fk_parent AS parent, qk_period AS period, lk_priority AS priority, ak_attachment AS attachments, timeline->'c4d'->>'scenarioId' AS scenario_id, timeline->'c4d'->>'requirementId' AS requirement_id, timeline->'c4d'->>'periodStart' AS period_start, timeline->'c4d'->>'periodEnd' AS period_end, timeline->'c4d'->>'latestReportId' AS latest_report_id, timeline->'c4d'->>'latestObservationId' AS latest_observation_id, timeline->'c4d'->>'reportedAt' AS reported_at, COALESCE((timeline->'c4d'->>'reportCount')::bigint, 0) AS report_count, COALESCE((SELECT st.code FROM isahl."zc_id_lifecycle_r_primary-status" ps JOIN isahl."zc_id_status" st ON st.id = ps.ref_right AND st.deleted_at IS NULL WHERE ps.ref_left = e.id AND ps.deleted_at IS NULL ORDER BY ps.id DESC LIMIT 1), timeline->'c4d'->>'status') AS status, timeline->'c4d'->>'regionId' AS region_id, timeline->'c4d'->>'authorizationBasis' AS authorization_basis, timeline->'c4d'->>'sensorId' AS sensor_id, (SELECT d.code FROM isahl."zc_id_devi-sensor" d WHERE d.deleted_at IS NULL AND d.id::text = timeline->'c4d'->>'sensorId' LIMIT 1) AS sensor_code, ((SELECT st.code FROM isahl."zc_id_lifecycle_r_primary-status" ps JOIN isahl."zc_id_status" st ON st.id = ps.ref_right AND st.deleted_at IS NULL WHERE ps.ref_left = e.id AND ps.deleted_at IS NULL ORDER BY ps.id DESC LIMIT 1) IS NOT NULL) AS status_resolved, created_at, updated_at"#;
    const SEARCH_COLUMNS: &'static [&'static str] = &["notice", "code"];
    const ENTITY_NAME: &'static str = "recon_task";
    const NGAC_RESOURCE_TYPE: &'static str = "recon_tasks";
    const SOFT_DELETE: bool = true;
    const ROW_FILTER: &'static str = "code LIKE 'C4D-RCN%'";
    // 通用写径的坐标声明（同 `Scenario`）：想定实体走 `C4D_COORD`。
    const DK_SCENE: Option<&'static str> = Some(C4D_COORD.0);
    const DK_FACTOR: Option<&'static str> = Some(C4D_COORD.1);
    const DK_FUNCTION: Option<&'static str> = Some(C4D_COORD.2);
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CreateReconTaskRequest {
    pub code: Option<String>,
    pub name: Option<String>,
    pub comments: Option<String>,
    #[serde(with = "common::serde_zuid::opt", default)]
    pub subject: Option<i64>,
    #[serde(with = "common::serde_zuid::opt", default)]
    pub parent: Option<i64>,
    #[serde(with = "common::serde_zuid::opt", default)]
    pub period: Option<i64>,
    #[serde(with = "common::serde_zuid::opt", default)]
    pub priority: Option<i64>,
    #[serde(with = "common::serde_zuid::opt_seq", default)]
    pub attachments: Option<Vec<i64>>,
    pub scenario_id: Option<String>,
    /// 可选：本采集任务回答的情报需求（同想定，且需求状态为 draft/tasked）。
    pub requirement_id: Option<String>,
    pub region_id: Option<String>,
    pub authorization_basis: Option<String>,
    pub sensor_id: Option<String>,
    pub period_start: Option<String>,
    pub period_end: Option<String>,
}

pub type UpdateReconTaskRequest = CreateReconTaskRequest;

// ── IntelProduct: isahl."zc_id_prod-conclusion" ────────────────────────────

#[derive(Debug, Clone, Serialize, Deserialize, FromRow)]
#[serde(rename_all = "camelCase")]
pub struct IntelProduct {
    #[serde(with = "common::serde_zuid")]
    pub id: i64,
    pub code: Option<String>,
    pub name: Option<String>,
    pub comments: Option<String>,
    #[serde(with = "common::serde_zuid::opt", default)]
    pub variant: Option<i64>,
    #[serde(with = "common::serde_zuid::opt", default)]
    pub price: Option<i64>,
    #[serde(with = "common::serde_zuid::opt_seq", default)]
    pub attachments: Option<Vec<i64>>,
    pub scenario_id: Option<String>,
    pub status: Option<String>,
    pub product_type: Option<String>,
    pub confidence: Option<serde_json::Value>,
    pub exchange_id: Option<String>,
    /// 本产品回答的情报需求 id（`timeline.c4d.requirementIds`）。
    pub requirement_ids: Vec<String>,
    pub source_count: i64,
    pub occurred_at: Option<String>,
    /// 质量标准桥（`zc_id_production_rr_standard`）：最新非删除行右端 id。
    pub standard_id: Option<String>,
    /// 结构化情报时间线/依据（只读）。
    pub timeline: Option<serde_json::Value>,
    /// 复核留痕（`timeline.c4d.reviewLog`，服务端写入，只读）。
    pub review_log: Option<serde_json::Value>,
    pub created_at: chrono::DateTime<chrono::Utc>,
    pub updated_at: chrono::DateTime<chrono::Utc>,
    /// 引用解析结果（`_refs`；由引用设施附加，非物理列）。
    #[sqlx(default)]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub _refs: Option<serde_json::Value>,
}

impl Identifiable for IntelProduct {
    fn id(&self) -> i64 {
        self.id
    }
}

impl ScenarioScoped for IntelProduct {
    fn scenario_scope(&self) -> Option<String> {
        self.scenario_id.clone()
    }
}

impl AliothDbEntity for IntelProduct {
    fn table_name() -> &'static str {
        r#"isahl."zc_id_prod-conclusion""#
    }
    const SELECT_FIELDS: &'static str = r#"id, code, notice AS name, comments, ck_variant AS variant, qk_price AS price, ak_attachment AS attachments, timeline, timeline->'c4d'->>'occurredAt' AS occurred_at, timeline->'c4d'->>'scenarioId' AS scenario_id, timeline->'c4d'->>'status' AS status, timeline->'c4d'->>'productType' AS product_type, timeline->'c4d'->'confidence' AS confidence, timeline->'c4d'->>'exchangeId' AS exchange_id, CASE WHEN jsonb_typeof(timeline->'c4d'->'requirementIds') = 'array' THEN ARRAY(SELECT jsonb_array_elements_text(timeline->'c4d'->'requirementIds')) ELSE '{}'::text[] END AS requirement_ids, timeline->'c4d'->'reviewLog' AS review_log, (SELECT count(*) FROM isahl."zc_id_event_rr_prod-obj" s WHERE s.ref_left = e.id AND s.deleted_at IS NULL AND s.code LIKE 'C4D-SRC%') AS source_count, (SELECT s.ref_right::text FROM isahl."zc_id_production_rr_standard" s WHERE s.ref_left = e.id AND s.deleted_at IS NULL AND s.code = 'C4D-STD' ORDER BY s.id DESC LIMIT 1) AS standard_id, created_at, updated_at"#;
    const SEARCH_COLUMNS: &'static [&'static str] = &["notice", "code"];
    const ENTITY_NAME: &'static str = "intel_product";
    const NGAC_RESOURCE_TYPE: &'static str = "intel_products";
    const SOFT_DELETE: bool = true;
    const ROW_FILTER: &'static str = "code LIKE 'C4D-INT%'";
    // 通用写径的坐标声明（同 `Scenario`）：想定实体走 `C4D_COORD`。
    const DK_SCENE: Option<&'static str> = Some(C4D_COORD.0);
    const DK_FACTOR: Option<&'static str> = Some(C4D_COORD.1);
    const DK_FUNCTION: Option<&'static str> = Some(C4D_COORD.2);
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CreateIntelProductRequest {
    pub code: Option<String>,
    pub name: Option<String>,
    pub comments: Option<String>,
    #[serde(with = "common::serde_zuid::opt", default)]
    pub variant: Option<i64>,
    #[serde(with = "common::serde_zuid::opt", default)]
    pub price: Option<i64>,
    #[serde(with = "common::serde_zuid::opt_seq", default)]
    pub attachments: Option<Vec<i64>>,
    pub scenario_id: Option<String>,
    pub product_type: Option<String>,
    pub confidence: Option<serde_json::Value>,
    pub exchange_id: Option<String>,
    /// 可选：本产品回答的情报需求（同想定；保留既有值则更新时省略）。
    #[serde(default)]
    pub requirement_ids: Option<Vec<String>>,
    /// 业务发生时间（RFC3339；列表默认按其倒序）。
    pub occurred_at: Option<String>,
    /// 质量标准引用（`zc_id_standard`，C4D-STD%）：写 `zc_id_production_rr_standard` 桥。
    pub standard_id: Option<String>,
    /// 来源事件 id（string）：至少 1 个（无来源是显式异常，不可通过下达校验）。
    #[serde(default)]
    pub source_ids: Vec<String>,
    /// 侦察回报 id（string）：与 `source_ids` 同写 `zc_id_event_rr_prod-obj` 桥，种类由右端行 code 派生。
    #[serde(default)]
    pub report_ids: Vec<String>,
}

pub type UpdateIntelProductRequest = CreateIntelProductRequest;

// ── IntelSource: isahl."zc_id_event_rr_prod-obj" (bridge) ──────────────────

#[derive(Debug, Clone, Serialize, Deserialize, FromRow)]
#[serde(rename_all = "camelCase")]
pub struct IntelSource {
    #[serde(with = "common::serde_zuid")]
    pub id: i64,
    pub code: Option<String>,
    #[serde(with = "common::serde_zuid")]
    pub product_id: i64,
    #[serde(with = "common::serde_zuid")]
    pub source_event_id: i64,
    pub created_at: chrono::DateTime<chrono::Utc>,
    /// 引用解析结果（`_refs`；由引用设施附加，非物理列）。
    #[sqlx(default)]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub _refs: Option<serde_json::Value>,
}

impl Identifiable for IntelSource {
    fn id(&self) -> i64 {
        self.id
    }
}

impl AliothDbEntity for IntelSource {
    fn table_name() -> &'static str {
        r#"isahl."zc_id_event_rr_prod-obj""#
    }
    const SELECT_FIELDS: &'static str =
        r#"id, code, ref_left AS product_id, ref_right AS source_event_id, created_at"#;
    const ENTITY_NAME: &'static str = "intel_source";
    const NGAC_RESOURCE_TYPE: &'static str = "intel_sources";
    const SOFT_DELETE: bool = true;
    const ROW_FILTER: &'static str = "code LIKE 'C4D-SRC%'";
}

// ── Mission: isahl."zc_id_oper-action_prj" ─────────────────────────────────

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EnvironmentPhenomenon {
    pub id: String,
    pub code: Option<String>,
    pub name: Option<String>,
    pub category: Option<String>,
    pub category_name: Option<String>,
    pub comments: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EnvironmentPlace {
    pub id: String,
    pub code: Option<String>,
    pub name: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MissionEnvironment {
    pub place: Option<EnvironmentPlace>,
    pub weather: Option<EnvironmentPhenomenon>,
    pub terrain: Option<EnvironmentPhenomenon>,
    pub geohazard: Option<EnvironmentPhenomenon>,
}

/// 最近观测回传（任务情报态势）。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct IntelObservation {
    pub name: Option<String>,
    /// 量值数组 `[{type, value, unit}]`（原样透传）。
    pub observed: Option<serde_json::Value>,
    pub comments: Option<String>,
    /// 上报者（auth user id）；缺省为 null。
    pub operator: Option<String>,
    pub observed_at: Option<String>,
}

/// 最近想定事件（任务情报态势）。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct IntelEvent {
    pub event_type: Option<String>,
    pub name: Option<String>,
    pub occurred_at: Option<String>,
}

/// 任务关联情报产品引用。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct IntelProductRef {
    pub id: String,
    pub name: Option<String>,
    pub status: Option<String>,
    pub confidence: Option<serde_json::Value>,
    pub source_count: i64,
    pub occurred_at: Option<String>,
}

/// 任务情报态势（服务端按任务派生、只读；无情报时为 null）。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MissionIntel {
    pub observation_count: i64,
    /// 去重上报者数；缺 operator 的观测按来源独立计。
    pub seat_count: i64,
    pub latest_observation: Option<IntelObservation>,
    pub latest_observation_at: Option<String>,
    /// 同 `(type, unit)` 跨席位量值相对差异 > 10% ⇒ true。
    pub conflict: bool,
    pub event_count: i64,
    pub latest_event: Option<IntelEvent>,
    pub latest_event_at: Option<String>,
    pub intel_product: Option<IntelProductRef>,
    /// 上述时间最大值（RFC3339）。
    pub updated_at: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, FromRow)]
#[serde(rename_all = "camelCase")]
pub struct Mission {
    #[serde(with = "common::serde_zuid")]
    pub id: i64,
    pub code: Option<String>,
    pub notice: Option<String>,
    pub comments: Option<String>,
    #[serde(with = "common::serde_zuid::opt", default)]
    pub operator: Option<i64>,
    #[serde(with = "common::serde_zuid::opt", default)]
    pub subject: Option<i64>,
    #[serde(with = "common::serde_zuid::opt", default)]
    pub period: Option<i64>,
    #[serde(with = "common::serde_zuid::opt", default)]
    pub effort: Option<i64>,
    pub scenario_id: Option<String>,
    /// 任务场所（`meta.c4d.placeId`；用于环境现象读投影）。
    pub place_id: Option<String>,
    pub assigned_user_id: Option<String>,
    pub status: Option<String>,
    pub target_id: Option<String>,
    pub intel_product_id: Option<String>,
    pub exchange_id: Option<String>,
    pub authorization_basis: Option<String>,
    /// 审批岗位桥（`zc_id_operation_rr_approve`）：最新非删除行右端 id。
    pub authorization_post_id: Option<String>,
    pub expected_observation: Option<serde_json::Value>,
    pub action_side: Option<serde_json::Value>,
    /// METT-TC 场景叙事（`meta.c4d.mettTc`；非模型字段）。
    pub mett_tc: Option<serde_json::Value>,
    /// 任务场所环境现象读投影（天气 / 地形 / 地质灾害；服务端按 `placeId` 附加）。
    #[sqlx(skip)]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub environment: Option<MissionEnvironment>,
    /// 任务情报态势读投影（观测 / 事件 / 关联产品；服务端按任务附加）。
    #[sqlx(skip)]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub intel: Option<MissionIntel>,
    /// 指挥员图形意图标注（`meta.c4d.annotations`；动作端点整组替换）。
    #[serde(default)]
    pub annotations: Option<serde_json::Value>,
    pub occurred_at: Option<String>,
    /// replan 后续任务对原任务的引用（`meta.c4d.replanOfMissionId`）。
    pub replan_of_mission_id: Option<String>,
    pub created_at: chrono::DateTime<chrono::Utc>,
    pub updated_at: chrono::DateTime<chrono::Utc>,
    /// 引用解析结果（`_refs`；由引用设施附加，非物理列）。
    #[sqlx(default)]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub _refs: Option<serde_json::Value>,
}

impl Identifiable for Mission {
    fn id(&self) -> i64 {
        self.id
    }
}

impl ScenarioScoped for Mission {
    fn scenario_scope(&self) -> Option<String> {
        self.scenario_id.clone()
    }
}

impl AliothDbEntity for Mission {
    fn table_name() -> &'static str {
        r#"isahl."zc_id_oper-action_prj""#
    }
    const SELECT_FIELDS: &'static str = r#"id, code, notice, comments, fk_operator AS operator, fk_subject AS subject, qk_period AS period, qk_effort AS effort, meta->'c4d'->>'occurredAt' AS occurred_at, meta->'c4d'->'mettTc' AS mett_tc, meta->'c4d'->'annotations' AS annotations, meta->'c4d'->>'replanOfMissionId' AS replan_of_mission_id, meta->'c4d'->>'scenarioId' AS scenario_id, meta->'c4d'->>'placeId' AS place_id, meta->'c4d'->>'assignedUserId' AS assigned_user_id, (SELECT st.code FROM isahl."zc_id_lifecycle_r_primary-status" ps JOIN isahl."zc_id_status" st ON st.id = ps.ref_right AND st.deleted_at IS NULL WHERE ps.ref_left = e.id AND ps.deleted_at IS NULL ORDER BY ps.id DESC LIMIT 1) AS status, meta->'c4d'->>'targetId' AS target_id, meta->'c4d'->>'intelProductId' AS intel_product_id, meta->'c4d'->>'exchangeId' AS exchange_id, meta->'c4d'->>'authorizationBasis' AS authorization_basis, (SELECT a.ref_right::text FROM isahl."zc_id_operation_rr_approve" a WHERE a.ref_left = e.id AND a.deleted_at IS NULL AND a.code = 'C4D-APV' ORDER BY a.id DESC LIMIT 1) AS authorization_post_id, meta->'c4d'->'expectedObservation' AS expected_observation, meta->'c4d'->'actionSide' AS action_side, created_at, updated_at"#;
    const SEARCH_COLUMNS: &'static [&'static str] = &["notice", "code"];
    const ENTITY_NAME: &'static str = "mission";
    const NGAC_RESOURCE_TYPE: &'static str = "missions";
    const SOFT_DELETE: bool = true;
    const ROW_FILTER: &'static str = "code LIKE 'C4D-MSN%'";
    // 通用写径的坐标声明（同 `Scenario`）：想定实体走 `C4D_COORD`。
    const DK_SCENE: Option<&'static str> = Some(C4D_COORD.0);
    const DK_FACTOR: Option<&'static str> = Some(C4D_COORD.1);
    const DK_FUNCTION: Option<&'static str> = Some(C4D_COORD.2);
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CreateMissionRequest {
    pub code: Option<String>,
    pub notice: Option<String>,
    pub comments: Option<String>,
    #[serde(with = "common::serde_zuid::opt", default)]
    pub operator: Option<i64>,
    #[serde(with = "common::serde_zuid::opt", default)]
    pub subject: Option<i64>,
    #[serde(with = "common::serde_zuid::opt", default)]
    pub period: Option<i64>,
    #[serde(with = "common::serde_zuid::opt", default)]
    pub effort: Option<i64>,
    pub scenario_id: Option<String>,
    /// 任务场所（`zc_id_place`，环境现象按该场所读取）。
    #[serde(with = "common::serde_zuid::opt", default)]
    pub place_id: Option<i64>,
    pub assigned_user_id: Option<String>,
    pub target_id: Option<String>,
    pub intel_product_id: Option<String>,
    pub exchange_id: Option<String>,
    pub authorization_basis: Option<String>,
    /// 审批岗位引用（`zc_id_subj-position`，C4D-POST%）：写 `zc_id_operation_rr_approve` 桥。
    pub authorization_post_id: Option<String>,
    pub expected_observation: Option<serde_json::Value>,
    pub action_side: Option<serde_json::Value>,
    /// METT-TC 场景叙事（`meta.c4d.mettTc`；非模型字段）。
    pub mett_tc: Option<serde_json::Value>,
    /// 业务发生时间（RFC3339；列表默认按其倒序）。
    pub occurred_at: Option<String>,
    /// replan 后续任务对原任务的引用（仅服务端生成）。
    pub replan_of_mission_id: Option<String>,
}

pub type UpdateMissionRequest = CreateMissionRequest;

// ── IntelRequirement: isahl."zc_id_mili-observation"（设计·实例行投影） ─────

#[derive(Debug, Clone, Serialize, Deserialize, FromRow)]
#[serde(rename_all = "camelCase")]
pub struct IntelRequirement {
    #[serde(with = "common::serde_zuid")]
    pub id: i64,
    pub code: Option<String>,
    pub name: Option<String>,
    pub comments: Option<String>,
    /// PIR / IR 类目引用（`ck_category`，`zc_id_cate-observation`）。
    #[serde(with = "common::serde_zuid::opt", default)]
    pub category_id: Option<i64>,
    /// 类目码（PIR / IR 判别；`zc_id_cate-observation.code`）。
    pub category_code: Option<String>,
    pub scenario_id: Option<String>,
    pub priority: Option<String>,
    /// 时窗 `{ start, end }`。
    pub window: Option<serde_json::Value>,
    /// 指涉目标 id（string）。
    pub target_ids: Option<serde_json::Value>,
    pub zone_id: Option<String>,
    /// 要目（EEI）字符串数组。
    pub eei: Option<serde_json::Value>,
    pub status: Option<String>,
    /// 详情读模型：关联侦察任务 id。
    #[sqlx(default)]
    #[serde(default)]
    pub task_ids: Vec<String>,
    /// 详情读模型：回答本需求的情报产品 id。
    #[sqlx(default)]
    #[serde(default)]
    pub product_ids: Vec<String>,
    pub scene_code: Option<String>,
    pub factor_code: Option<String>,
    pub function_code: Option<String>,
    /// `_f_`：创意 / 设计 / 实现（由 dk_function 派生）。
    pub form: Option<String>,
    /// `_t_`：范例 / 实例（由 dk_function 派生）。
    pub mode: Option<String>,
    /// 实例→范例指针（`tpl_id`）。
    pub template_id: Option<String>,
    pub created_at: chrono::DateTime<chrono::Utc>,
    pub updated_at: chrono::DateTime<chrono::Utc>,
    #[sqlx(default)]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub _refs: Option<serde_json::Value>,
}

impl Identifiable for IntelRequirement {
    fn id(&self) -> i64 {
        self.id
    }
}

impl ScenarioScoped for IntelRequirement {
    fn scenario_scope(&self) -> Option<String> {
        self.scenario_id.clone()
    }
}

impl AliothDbEntity for IntelRequirement {
    fn table_name() -> &'static str {
        r#"isahl."zc_id_mili-observation""#
    }
    const SELECT_FIELDS: &'static str = r#"id, code, notice AS name, comments, ck_category::text AS category_id, (SELECT c.code FROM isahl."zc_id_cate-observation" c WHERE c.id = e.ck_category AND c.deleted_at IS NULL) AS category_code, timeline->'c4d'->>'scenarioId' AS scenario_id, timeline->'c4d'->>'priority' AS priority, timeline->'c4d'->'window' AS window, timeline->'c4d'->'targetIds' AS target_ids, timeline->'c4d'->>'zoneId' AS zone_id, timeline->'c4d'->'eei' AS eei, COALESCE((SELECT st.code FROM isahl."zc_id_lifecycle_r_primary-status" ps JOIN isahl."zc_id_status" st ON st.id = ps.ref_right AND st.deleted_at IS NULL WHERE ps.ref_left = e.id AND ps.deleted_at IS NULL ORDER BY ps.id DESC LIMIT 1), timeline->'c4d'->>'status') AS status, (SELECT d.code FROM isahl."zc_id_scene" d WHERE d.id = e.dk_scene) AS scene_code, (SELECT d.code FROM isahl."zc_id_factor" d WHERE d.id = e.dk_factor) AS factor_code, (SELECT d.code FROM isahl."zc_id_function" d WHERE d.id = e.dk_function) AS function_code, e._f_ AS form, e._t_ AS mode, e.tpl_id::text AS template_id, created_at, updated_at"#;
    const SEARCH_COLUMNS: &'static [&'static str] = &["notice", "code"];
    const ENTITY_NAME: &'static str = "intel_requirement";
    const NGAC_RESOURCE_TYPE: &'static str = "intel_requirements";
    const SOFT_DELETE: bool = true;
    const ROW_FILTER: &'static str = "code LIKE 'C4D-REQ%'";
    // 通用写径的坐标声明：与本服务仓储写径同源（`coord_for("C4D-REQ")` = 设计·实例 `C4D_REQ_COORD`）。
    const DK_SCENE: Option<&'static str> = Some(C4D_REQ_COORD.0);
    const DK_FACTOR: Option<&'static str> = Some(C4D_REQ_COORD.1);
    const DK_FUNCTION: Option<&'static str> = Some(C4D_REQ_COORD.2);
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CreateIntelRequirementRequest {
    pub code: Option<String>,
    pub name: Option<String>,
    pub comments: Option<String>,
    /// PIR / IR 类目引用（`zc_id_cate-observation`）。
    #[serde(with = "common::serde_zuid::opt", default)]
    pub category_id: Option<i64>,
    pub scenario_id: Option<String>,
    /// `high` / `medium` / `low`。
    pub priority: Option<String>,
    /// 时窗 `{ start, end }`。
    pub window: Option<serde_json::Value>,
    /// 指涉目标 id（string）。
    pub target_ids: Option<Vec<String>>,
    pub zone_id: Option<String>,
    /// 要目（EEI）。
    pub eei: Option<Vec<String>>,
}

pub type UpdateIntelRequirementRequest = CreateIntelRequirementRequest;

// ── Observation: isahl."zc_id_oper-observe_prj" ────────────────────────────

#[derive(Debug, Clone, Serialize, Deserialize, FromRow)]
#[serde(rename_all = "camelCase")]
pub struct Observation {
    #[serde(with = "common::serde_zuid")]
    pub id: i64,
    pub code: Option<String>,
    pub name: Option<String>,
    pub comments: Option<String>,
    #[serde(with = "common::serde_zuid::opt", default)]
    pub operator: Option<i64>,
    #[serde(with = "common::serde_zuid::opt", default)]
    pub subject: Option<i64>,
    #[serde(with = "common::serde_zuid::opt", default)]
    pub period: Option<i64>,
    pub scenario_id: Option<String>,
    pub exchange_id: Option<String>,
    pub mission_id: Option<String>,
    /// 关联目标（`meta.c4d.targetId`）。
    pub target_id: Option<String>,
    pub sensor_id: Option<String>,
    /// 传感器派生 code（`zc_id_devi-sensor`，引用 `sensorId` 所在行）。
    pub sensor_code: Option<String>,
    pub observed: Option<serde_json::Value>,
    pub observed_at: Option<String>,
    pub quality: Option<serde_json::Value>,
    /// 航迹/时段点（结构化数组）。
    pub track: Option<serde_json::Value>,
    /// 观测中断（`{interrupted, reason, from, to}`）。
    pub interruption: Option<serde_json::Value>,
    /// 附件文件 id（平台 `POST /api/files` 返回；观测载体无 `ak_attachment` 列，落 `meta.c4d.attachments`）。
    pub attachments: Option<serde_json::Value>,
    /// 语音上报（`meta.c4d.voice`），两种互斥形态：文件引用
    /// `{format,mime,durationSec,bytes,capturedAt,fileId}`（音频经平台 `POST /api/files` 上传）或
    /// 过渡期内嵌 `…,base64`。读投影恒剔除 `base64`，`fileId` 原样带出；完整对象经 `GET /observations/{id}/voice`。
    pub voice: Option<serde_json::Value>,
    pub created_at: chrono::DateTime<chrono::Utc>,
    pub updated_at: chrono::DateTime<chrono::Utc>,
    /// 引用解析结果（`_refs`；由引用设施附加，非物理列）。
    #[sqlx(default)]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub _refs: Option<serde_json::Value>,
}

impl Identifiable for Observation {
    fn id(&self) -> i64 {
        self.id
    }
}

impl ScenarioScoped for Observation {
    fn scenario_scope(&self) -> Option<String> {
        self.scenario_id.clone()
    }
}

impl AliothDbEntity for Observation {
    fn table_name() -> &'static str {
        r#"isahl."zc_id_oper-observe_prj""#
    }
    const SELECT_FIELDS: &'static str = r#"id, code, notice AS name, comments, fk_operator AS operator, fk_subject AS subject, qk_period AS period, meta->'c4d'->>'scenarioId' AS scenario_id, meta->'c4d'->>'exchangeId' AS exchange_id, meta->'c4d'->>'missionId' AS mission_id, COALESCE((SELECT t.ref_right::text FROM isahl."zc_id_oper-observe_prj_rr_target" t WHERE t.ref_left = e.id AND t.deleted_at IS NULL ORDER BY t.id DESC LIMIT 1), meta->'c4d'->>'targetId') AS target_id, meta->'c4d'->>'sensorId' AS sensor_id, (SELECT d.code FROM isahl."zc_id_devi-sensor" d WHERE d.deleted_at IS NULL AND d.id::text = meta->'c4d'->>'sensorId' LIMIT 1) AS sensor_code, meta->'c4d'->'observed' AS observed, meta->'c4d'->>'observedAt' AS observed_at, meta->'c4d'->'quality' AS quality, meta->'c4d'->'track' AS track, meta->'c4d'->'interruption' AS interruption, meta->'c4d'->'attachments' AS attachments, CASE WHEN jsonb_typeof(meta->'c4d'->'voice') = 'object' THEN (meta->'c4d'->'voice') - 'base64' END AS voice, created_at, updated_at"#;
    const SEARCH_COLUMNS: &'static [&'static str] = &["notice", "code"];
    const ENTITY_NAME: &'static str = "observation";
    const NGAC_RESOURCE_TYPE: &'static str = "observations";
    const SOFT_DELETE: bool = true;
    const ROW_FILTER: &'static str = "code LIKE 'C4D-OBS%'";
    // 通用写径（含 DELETE）的坐标声明：与本服务仓储写径同源（`C4D_COORD`），不另造坐标。
    // 不声明时 `crud_delete` 的 `resolve_dk_ctx` 对有 dk 列的表 fail-closed（400），删除路由形同虚设。
    const DK_SCENE: Option<&'static str> = Some(C4D_COORD.0);
    const DK_FACTOR: Option<&'static str> = Some(C4D_COORD.1);
    const DK_FUNCTION: Option<&'static str> = Some(C4D_COORD.2);
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CreateObservationRequest {
    pub code: Option<String>,
    pub name: Option<String>,
    pub comments: Option<String>,
    #[serde(with = "common::serde_zuid::opt", default)]
    pub operator: Option<i64>,
    #[serde(with = "common::serde_zuid::opt", default)]
    pub subject: Option<i64>,
    #[serde(with = "common::serde_zuid::opt", default)]
    pub period: Option<i64>,
    pub scenario_id: Option<String>,
    pub exchange_id: Option<String>,
    pub mission_id: Option<String>,
    /// 关联目标（`C4D-TGT%` 分区的 string id）。
    pub target_id: Option<String>,
    pub sensor_id: Option<String>,
    /// 实际回传量：`[{type, value, unit}]`（unit = `zc_id_unit` code；客户端不提交 delta/balance）。
    pub observed: Option<serde_json::Value>,
    pub observed_at: Option<String>,
    pub quality: Option<serde_json::Value>,
    /// 航迹/时段点（结构化数组；服务端原样持久化）。
    pub track: Option<serde_json::Value>,
    /// 观测中断（`{interrupted, reason, from, to}`）。
    pub interruption: Option<serde_json::Value>,
    /// 附件文件 id 列表（`POST /api/files` 的返回值；zuid 量级 > 2^53，wire 一律 string）。
    #[serde(default, with = "common::serde_zuid::opt_seq")]
    pub attachments: Option<Vec<i64>>,
    /// 语音上报载荷（服务端原样持久化到 `meta.c4d.voice`）：文件引用形态带 `fileId`（非空 string，
    /// 平台文件 id；不经 `serde_zuid`，wire 一律 string），内嵌形态带 `base64`（≤ 2 MiB）；两者互斥、必居其一。
    pub voice: Option<serde_json::Value>,
    /// 可选客户端幂等键（非空 trim 后生效，落 `meta.c4d.clientRequestId`）。
    #[serde(default)]
    pub client_request_id: Option<String>,
}

pub type UpdateObservationRequest = CreateObservationRequest;

// ── Exchange / Receipt / Report / Decision / LoopEvaluation / ReplayRecord ──
// 共享载体 = isahl."zc_id_even-log"（每类固定 C4D- 分区码）。

#[derive(Debug, Clone, Serialize, Deserialize, FromRow)]
#[serde(rename_all = "camelCase")]
pub struct MissionReceiptRecord {
    #[serde(with = "common::serde_zuid")]
    pub id: i64,
    pub code: Option<String>,
    pub receipt_kind: Option<String>,
    pub mission_id: Option<String>,
    pub actor_id: Option<String>,
    pub occurred_at: Option<String>,
    pub note: Option<String>,
    pub created_at: chrono::DateTime<chrono::Utc>,
    /// 引用解析结果（`_refs`；由引用设施附加，非物理列）。
    #[sqlx(default)]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub _refs: Option<serde_json::Value>,
}

impl ScenarioScoped for MissionReceiptRecord {
    fn scenario_scope(&self) -> Option<String> {
        None
    }
}

impl Identifiable for MissionReceiptRecord {
    fn id(&self) -> i64 {
        self.id
    }
}

impl AliothDbEntity for MissionReceiptRecord {
    fn table_name() -> &'static str {
        r#"isahl."zc_id_even-log""#
    }
    const SELECT_FIELDS: &'static str = r#"id, code, timeline->'c4d'->>'receiptKind' AS receipt_kind, timeline->'c4d'->>'missionId' AS mission_id, timeline->'c4d'->>'actorId' AS actor_id, timeline->'c4d'->>'occurredAt' AS occurred_at, timeline->'c4d'->>'note' AS note, created_at"#;
    const ENTITY_NAME: &'static str = "mission_receipts";
    const NGAC_RESOURCE_TYPE: &'static str = "mission_receipts";
    const SOFT_DELETE: bool = true;
    const ROW_FILTER: &'static str = "code = 'C4D-RCPT'";
}

#[derive(Debug, Clone, Serialize, Deserialize, FromRow)]
#[serde(rename_all = "camelCase")]
pub struct ExchangeRecord {
    #[serde(with = "common::serde_zuid")]
    pub id: i64,
    pub code: Option<String>,
    pub name: Option<String>,
    pub comments: Option<String>,
    pub mission_id: Option<String>,
    pub scenario_id: Option<String>,
    pub exchange_type: Option<String>,
    pub occurred_at: Option<String>,
    pub action: Option<serde_json::Value>,
    pub expected: Option<serde_json::Value>,
    pub created_at: chrono::DateTime<chrono::Utc>,
    pub updated_at: chrono::DateTime<chrono::Utc>,
    /// 引用解析结果（`_refs`；由引用设施附加，非物理列）。
    #[sqlx(default)]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub _refs: Option<serde_json::Value>,
}

impl ScenarioScoped for ExchangeRecord {
    fn scenario_scope(&self) -> Option<String> {
        self.scenario_id.clone()
    }
}

impl Identifiable for ExchangeRecord {
    fn id(&self) -> i64 {
        self.id
    }
}

impl AliothDbEntity for ExchangeRecord {
    fn table_name() -> &'static str {
        r#"isahl."zc_id_even-log""#
    }
    const SELECT_FIELDS: &'static str = r#"id, code, notice AS name, comments, timeline->'c4d'->>'missionId' AS mission_id, timeline->'c4d'->>'scenarioId' AS scenario_id, timeline->'c4d'->>'exchangeType' AS exchange_type, timeline->'c4d'->>'occurredAt' AS occurred_at, timeline->'c4d'->'action' AS action, timeline->'c4d'->'expected' AS expected, created_at, updated_at"#;
    const ENTITY_NAME: &'static str = "exchanges";
    const NGAC_RESOURCE_TYPE: &'static str = "exchanges";
    const SOFT_DELETE: bool = true;
    const ROW_FILTER: &'static str = "code LIKE 'C4D-EXC%'";
    // 通用写径的坐标声明（同 `Scenario`）：想定实体走 `C4D_COORD`。
    const DK_SCENE: Option<&'static str> = Some(C4D_COORD.0);
    const DK_FACTOR: Option<&'static str> = Some(C4D_COORD.1);
    const DK_FUNCTION: Option<&'static str> = Some(C4D_COORD.2);
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CreateExchangeRequest {
    pub code: Option<String>,
    pub name: Option<String>,
    pub comments: Option<String>,
    pub mission_id: Option<String>,
    pub scenario_id: Option<String>,
    /// `perception` / `fire` / `support`
    pub exchange_type: Option<String>,
    pub occurred_at: Option<String>,
    /// 行动侧量：`[{type, value, unit}]`
    pub action: Option<serde_json::Value>,
    /// 预期回传量：`[{type, value, unit}]`
    pub expected: Option<serde_json::Value>,
}

pub type UpdateExchangeRequest = CreateExchangeRequest;

#[derive(Debug, Clone, Serialize, Deserialize, FromRow)]
#[serde(rename_all = "camelCase")]
pub struct ReconReportRecord {
    #[serde(with = "common::serde_zuid")]
    pub id: i64,
    pub code: Option<String>,
    pub name: Option<String>,
    pub task_id: Option<String>,
    pub scenario_id: Option<String>,
    pub report_type: Option<String>,
    pub observation_id: Option<String>,
    pub occurred_at: Option<String>,
    pub created_at: chrono::DateTime<chrono::Utc>,
    /// 引用解析结果（`_refs`；由引用设施附加，非物理列）。
    #[sqlx(default)]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub _refs: Option<serde_json::Value>,
}

impl ScenarioScoped for ReconReportRecord {
    fn scenario_scope(&self) -> Option<String> {
        self.scenario_id.clone()
    }
}

impl Identifiable for ReconReportRecord {
    fn id(&self) -> i64 {
        self.id
    }
}

impl AliothDbEntity for ReconReportRecord {
    fn table_name() -> &'static str {
        r#"isahl."zc_id_even-log""#
    }
    const SELECT_FIELDS: &'static str = r#"id, code, notice AS name, timeline->'c4d'->>'taskId' AS task_id, timeline->'c4d'->>'scenarioId' AS scenario_id, timeline->'c4d'->>'reportType' AS report_type, timeline->'c4d'->>'observationId' AS observation_id, timeline->'c4d'->>'occurredAt' AS occurred_at, created_at"#;
    const ENTITY_NAME: &'static str = "recon_reports";
    const NGAC_RESOURCE_TYPE: &'static str = "recon_reports";
    const SOFT_DELETE: bool = true;
    const ROW_FILTER: &'static str = "code LIKE 'C4D-RPT%'";
}

#[derive(Debug, Clone, Serialize, Deserialize, FromRow)]
#[serde(rename_all = "camelCase")]
pub struct AssessmentRecord {
    #[serde(with = "common::serde_zuid")]
    pub id: i64,
    pub code: Option<String>,
    pub name: Option<String>,
    pub scenario_id: Option<String>,
    pub mission_id: Option<String>,
    pub exchange_id: Option<String>,
    pub observation_id: Option<String>,
    pub conclusion: Option<String>,
    pub assessor_id: Option<String>,
    pub occurred_at: Option<String>,
    /// K-effect 评估操作 id（`C4D-EFF`；决策行 payload 的同名字段）。
    pub effect_evaluation_id: Option<String>,
    /// 效果摘要（决策行 payload 的 `effects` 原样读回）。
    pub effects: Option<serde_json::Value>,
    pub payload: Option<serde_json::Value>,
    pub created_at: chrono::DateTime<chrono::Utc>,
    /// 引用解析结果（`_refs`；由引用设施附加，非物理列）。
    #[sqlx(default)]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub _refs: Option<serde_json::Value>,
}

impl ScenarioScoped for AssessmentRecord {
    fn scenario_scope(&self) -> Option<String> {
        self.scenario_id.clone()
    }
}

impl Identifiable for AssessmentRecord {
    fn id(&self) -> i64 {
        self.id
    }
}

impl AliothDbEntity for AssessmentRecord {
    fn table_name() -> &'static str {
        r#"isahl."zc_id_even-log""#
    }
    const SELECT_FIELDS: &'static str = r#"id, code, notice AS name, timeline->'c4d'->>'scenarioId' AS scenario_id, timeline->'c4d'->>'missionId' AS mission_id, timeline->'c4d'->>'exchangeId' AS exchange_id, timeline->'c4d'->>'observationId' AS observation_id, timeline->'c4d'->>'conclusion' AS conclusion, timeline->'c4d'->>'assessorId' AS assessor_id, timeline->'c4d'->>'occurredAt' AS occurred_at, timeline->'c4d'->>'effectEvaluationId' AS effect_evaluation_id, timeline->'c4d'->'effects' AS effects, timeline->'c4d' AS payload, created_at"#;
    const ENTITY_NAME: &'static str = "assessments";
    const NGAC_RESOURCE_TYPE: &'static str = "assessments";
    const SOFT_DELETE: bool = true;
    const ROW_FILTER: &'static str = "code = 'C4D-DEC'";
}

#[derive(Debug, Clone, Serialize, Deserialize, FromRow)]
#[serde(rename_all = "camelCase")]
pub struct LoopEvaluationRecord {
    #[serde(with = "common::serde_zuid")]
    pub id: i64,
    pub code: Option<String>,
    pub scenario_id: Option<String>,
    pub exchange_id: Option<String>,
    pub status: Option<String>,
    pub payload: Option<serde_json::Value>,
    pub created_at: chrono::DateTime<chrono::Utc>,
    /// 引用解析结果（`_refs`；由引用设施附加，非物理列）。
    #[sqlx(default)]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub _refs: Option<serde_json::Value>,
}

impl ScenarioScoped for LoopEvaluationRecord {
    fn scenario_scope(&self) -> Option<String> {
        self.scenario_id.clone()
    }
}

impl Identifiable for LoopEvaluationRecord {
    fn id(&self) -> i64 {
        self.id
    }
}

impl AliothDbEntity for LoopEvaluationRecord {
    fn table_name() -> &'static str {
        r#"isahl."zc_id_even-log""#
    }
    const SELECT_FIELDS: &'static str = r#"id, code, timeline->'c4d'->>'scenarioId' AS scenario_id, timeline->'c4d'->>'exchangeId' AS exchange_id, timeline->'c4d'->>'status' AS status, timeline->'c4d' AS payload, created_at"#;
    const ENTITY_NAME: &'static str = "loop_evaluations";
    const NGAC_RESOURCE_TYPE: &'static str = "loop_evaluations";
    const SOFT_DELETE: bool = true;
    const ROW_FILTER: &'static str = "code = 'C4D-LPE'";
}

#[derive(Debug, Clone, Serialize, Deserialize, FromRow)]
#[serde(rename_all = "camelCase")]
pub struct ReplayRecord {
    #[serde(with = "common::serde_zuid")]
    pub id: i64,
    pub code: Option<String>,
    pub name: Option<String>,
    pub scenario_id: Option<String>,
    pub payload: Option<serde_json::Value>,
    pub created_at: chrono::DateTime<chrono::Utc>,
    /// 引用解析结果（`_refs`；由引用设施附加，非物理列）。
    #[sqlx(default)]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub _refs: Option<serde_json::Value>,
}

impl ScenarioScoped for ReplayRecord {
    fn scenario_scope(&self) -> Option<String> {
        self.scenario_id.clone()
    }
}

impl Identifiable for ReplayRecord {
    fn id(&self) -> i64 {
        self.id
    }
}

impl AliothDbEntity for ReplayRecord {
    fn table_name() -> &'static str {
        r#"isahl."zc_id_even-log""#
    }
    const SELECT_FIELDS: &'static str = r#"id, code, notice AS name, timeline->'c4d'->>'scenarioId' AS scenario_id, timeline->'c4d' AS payload, created_at"#;
    const ENTITY_NAME: &'static str = "scenario_replays";
    const NGAC_RESOURCE_TYPE: &'static str = "scenario_replays";
    const SOFT_DELETE: bool = true;
    const ROW_FILTER: &'static str = "code = 'C4D-RPL'";
}

#[derive(Debug, Clone, Serialize, Deserialize, FromRow)]
#[serde(rename_all = "camelCase")]
pub struct DomainEventRecord {
    #[serde(with = "common::serde_zuid")]
    pub id: i64,
    pub event_type: Option<String>,
    pub entity_id: Option<String>,
    pub actor_id: Option<String>,
    pub scenario_id: Option<String>,
    pub occurred_at: Option<String>,
    pub action: Option<String>,
    pub payload: Option<serde_json::Value>,
    pub created_at: chrono::DateTime<chrono::Utc>,
    /// 引用解析结果（`_refs`；由引用设施附加，非物理列）。
    #[sqlx(default)]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub _refs: Option<serde_json::Value>,
}

impl ScenarioScoped for DomainEventRecord {
    fn scenario_scope(&self) -> Option<String> {
        self.scenario_id.clone()
    }
}

impl Identifiable for DomainEventRecord {
    fn id(&self) -> i64 {
        self.id
    }
}

impl AliothDbEntity for DomainEventRecord {
    fn table_name() -> &'static str {
        r#"isahl."zc_id_even-log""#
    }
    const SELECT_FIELDS: &'static str = r#"id, notice AS event_type, timeline->'c4d'->>'entityId' AS entity_id, timeline->'c4d'->>'actorId' AS actor_id, timeline->'c4d'->>'scenarioId' AS scenario_id, timeline->'c4d'->>'occurredAt' AS occurred_at, timeline->'c4d'->>'action' AS action, timeline->'c4d' AS payload, created_at"#;
    const ENTITY_NAME: &'static str = "scenario_domain_events";
    const NGAC_RESOURCE_TYPE: &'static str = "scenario_domain_events";
    const SOFT_DELETE: bool = true;
    const ROW_FILTER: &'static str = "code = 'C4D-DEV'";
}

// ── AttritionRate: isahl."zc_id_rate-attrition"（只读；C4D-ATR% 分区） ──────

#[derive(Debug, Clone, Serialize, Deserialize, FromRow)]
#[serde(rename_all = "camelCase")]
pub struct AttritionRate {
    #[serde(with = "common::serde_zuid")]
    pub id: i64,
    pub code: Option<String>,
    pub notice: Option<String>,
    /// 十进制以**规范字符串**出线（与既有 `Value` 十进制 wire 一致；OpenAPI = string）。
    pub multiply: Option<String>,
    pub division: Option<String>,
    pub precision: Option<i64>,
    pub uncertainty: Option<String>,
    pub start_at: Option<chrono::DateTime<chrono::Utc>>,
    pub end_at: Option<chrono::DateTime<chrono::Utc>>,
}

// ── 引用解析声明（`_refs`；task 2.3） ──────────────────────────────────────

use crud::reference::{Card, HasReferenceJoins, JoinKind, JunctionField, ReferenceJoin};

/// `_refs` 字段写回（仓库读径附加引用解析结果）。
pub trait RefsCarrier {
    fn refs_mut(&mut self) -> &mut Option<serde_json::Value>;
}

macro_rules! refs_carrier {
    ($($t:ty),+ $(,)?) => {
        $(impl RefsCarrier for $t {
            fn refs_mut(&mut self) -> &mut Option<serde_json::Value> {
                &mut self._refs
            }
        })+
    };
}

refs_carrier!(
    Scenario,
    ScenarioSnapshot,
    Target,
    ScenarioEvent,
    ReconTask,
    IntelProduct,
    IntelRequirement,
    Mission,
    Observation,
    ExchangeRecord
);

fn junction(
    name: &'static str,
    junction_table: &'static str,
    target_table: &'static str,
) -> ReferenceJoin {
    ReferenceJoin {
        name,
        card: Card::ToMany,
        kind: JoinKind::Junction {
            junction_table,
            source_fk: "ref_left",
            target_fk: "ref_right",
            order_by: None,
        },
        target_table,
        display_fields: &["notice", "code"],
    }
}

fn forward(
    name: &'static str,
    local_fk: &'static str,
    target_table: &'static str,
) -> ReferenceJoin {
    ReferenceJoin {
        name,
        card: Card::ToOne,
        kind: JoinKind::Forward {
            local_fk,
            target_key: "id",
        },
        target_table,
        display_fields: &["notice", "code"],
    }
}

impl HasReferenceJoins for Scenario {
    fn reference_joins() -> Vec<ReferenceJoin> {
        vec![
            junction(
                "events",
                r#"isahl."zc_id_plan_rr_event""#,
                r#"isahl."zc_id_even-log""#,
            ),
            junction(
                "tasks",
                r#"isahl."zc_id_plan_rr_task""#,
                r#"isahl."zc_id_task-commission""#,
            ),
        ]
    }
}

/// 快照本身无 FK 列（载荷走 `C4D-SNPP` 行）；仍输出空 `_refs` 以统一 DTO 形态。
impl HasReferenceJoins for ScenarioSnapshot {
    fn reference_joins() -> Vec<ReferenceJoin> {
        Vec::new()
    }
}

impl HasReferenceJoins for Target {
    fn reference_joins() -> Vec<ReferenceJoin> {
        vec![forward(
            "provider",
            "fk_subj-provider",
            r#"isahl."zc_id_subjects""#,
        )]
    }
}

impl HasReferenceJoins for ScenarioEvent {
    fn reference_joins() -> Vec<ReferenceJoin> {
        vec![
            forward("place", "fk_place", r#"isahl."zc_id_stor-place""#),
            forward("subject", "fk_subject", r#"isahl."zc_id_subjects""#),
            correlation_join(),
        ]
    }
}

/// 事件↔相关件（`zc_id_event_rr_corr-event`）：`_refs.correlations` 暴露目标事件与
/// 桥上行级判据（`ck_correlation` / `qk_correlation-coeff` / `qk_period`）。
fn correlation_join() -> ReferenceJoin {
    ReferenceJoin {
        name: "correlations",
        card: Card::ToMany,
        kind: JoinKind::OrderedJunction {
            junction_table: r#"isahl."zc_id_event_rr_corr-event""#,
            source_fk: "ref_left",
            target_fk: "ref_right",
            order_by: None,
            order_desc: false,
            nulls_last: false,
            junction_display_fields: &[
                JunctionField {
                    column: "ck_correlation",
                    alias: "correlationCategoryId",
                },
                JunctionField {
                    column: "qk_correlation-coeff",
                    alias: "correlationCoeffId",
                },
                JunctionField {
                    column: "qk_period",
                    alias: "periodId",
                },
            ],
        },
        target_table: r#"isahl."zc_id_even-log""#,
        display_fields: &["notice", "code"],
    }
}

impl HasReferenceJoins for ReconTask {
    fn reference_joins() -> Vec<ReferenceJoin> {
        vec![
            forward("subject", "fk_subject", r#"isahl."zc_id_subjects""#),
            forward("parent", "fk_parent", r#"isahl."zc_id_task-commission""#),
            junction(
                "reports",
                r#"isahl."zc_id_operation_rr_task""#,
                r#"isahl."zc_id_even-log""#,
            ),
        ]
    }
}

impl HasReferenceJoins for IntelProduct {
    fn reference_joins() -> Vec<ReferenceJoin> {
        vec![junction(
            "sources",
            r#"isahl."zc_id_event_rr_prod-obj""#,
            r#"isahl."zc_id_even-log""#,
        )]
    }
}

impl HasReferenceJoins for IntelRequirement {
    fn reference_joins() -> Vec<ReferenceJoin> {
        // `categoryCode` 由 `SELECT_FIELDS` 子查询投影；0.7 前 `alioth_test` 缺类目表，
        // 运行验收延期。`_refs` 不重复追加类目 join。
        Vec::new()
    }
}

impl HasReferenceJoins for Mission {
    fn reference_joins() -> Vec<ReferenceJoin> {
        vec![
            forward("operator", "fk_operator", r#"isahl."zc_id_subjects""#),
            forward("subject", "fk_subject", r#"isahl."zc_id_subjects""#),
            junction(
                "receipts",
                r#"isahl."zc_id_operation_rr_event""#,
                r#"isahl."zc_id_even-log""#,
            ),
        ]
    }
}

impl HasReferenceJoins for Observation {
    fn reference_joins() -> Vec<ReferenceJoin> {
        vec![
            forward("operator", "fk_operator", r#"isahl."zc_id_subjects""#),
            forward("subject", "fk_subject", r#"isahl."zc_id_subjects""#),
        ]
    }
}

impl HasReferenceJoins for ExchangeRecord {
    fn reference_joins() -> Vec<ReferenceJoin> {
        vec![
            forward("place", "fk_place", r#"isahl."zc_id_stor-place""#),
            forward("subject", "fk_subject", r#"isahl."zc_id_subjects""#),
        ]
    }
}

// ── F10 服务端审计读径（`GET /scenarios/{id}/audit` 聚合读径 DTO）────────────────

/// 单条审计条目（camelCase wire；id 前缀标源，服务端已去重排序）。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AuditEntry {
    pub id: String,
    pub source: String,
    pub action: String,
    pub actor_id: Option<String>,
    pub object_id: Option<String>,
    pub object_label: Option<String>,
    pub occurred_at: Option<String>,
    pub reason: Option<String>,
    pub detail: Option<String>,
}

/// 每源条目计数与截断标记（诚实披露窗口边界，不冒充完整历史）。
#[derive(Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AuditSourceStats {
    pub stream: usize,
    pub observation: usize,
    pub decision: usize,
    pub receipt: usize,
    pub guidance: usize,
    pub scenario_event: usize,
    pub verdict: usize,
    pub stream_truncated: bool,
    pub observation_truncated: bool,
    pub decision_truncated: bool,
    pub receipt_truncated: bool,
    pub scenario_event_truncated: bool,
    pub verdict_truncated: bool,
}

/// 聚合审计响应信封（`outputContractRef: ScenarioAudit` 的 wire 契约）。
#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ScenarioAuditReport {
    pub scenario_id: String,
    pub items: Vec<AuditEntry>,
    pub stats: AuditSourceStats,
}
