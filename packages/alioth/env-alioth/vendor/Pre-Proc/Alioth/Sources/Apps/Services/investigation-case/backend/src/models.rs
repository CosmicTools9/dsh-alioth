//! investigation-case 实体模型 — `isahl."zc_id_prjt-inte_ctrl-case"`（项目-内控案件，可写叶）。
//!
//! 列映射只取案件业务字段：`notice AS name`、`comments AS summary`、`fk_launcher`、
//! `fk_group`、`ck_category`、`qk_progress`、`lk_health`、`lk_priority`、`qk_amount`、
//! `fk_parent`、`timeline`、`ak_attachment`、`operated_by_id`。
//! `ak_*` 授权列 / `dk_*` 坐标列 / `projection` / `o_number` / `tk_*` / `ck_branch` 不进 DTO。
//! 该表**无状态列**（进度只走 `qk_progress`），MUST NOT 发明 status。
//!
//! Task 6（风险面，共享表分区载体）：
//! - `RiskRuleConfig` → `isahl."zc_id_form-mapping"`（公式-映射叶；`RR-` 码前缀 +
//!   静态坐标 `TX/FHC/↓_FF` 分区——与转换规则 FILEADP- 同叶分码）；结构化参数 +
//!   版本落 `context` JSONB（deny_unknown_fields 锁形，任意脚本首版拒绝）。
//! - `RiskFinding` → `isahl."zc_id_even-issue"`（事件-问题叶；`RF-` 码前缀 +
//!   同坐标三元组分区）。严重度 `lk_severity→zc_id_leve-severity`、类别
//!   `ck_category→zc_id_cate-issue`、规则版本/参数/输入事实/片段写 `timeline`
//!   （**对象**形态——canonical 交易判据要求数组 ⇒ 风险行永不满足 canonical 谓词）、
//!   `comments` 只存人读理由；置信度/证据强度为派生 DTO（不假定 `lk_risk` 列）。
//!   状态不入源表，走主状态桥 `zc_id_lifecycle_r_primary-status`（`stus-event` 族）。

use crud::{AliothDbEntity, Identifiable};
use serde::{Deserialize, Serialize};
use sqlx::FromRow;

/// Case → isahl."zc_id_prjt-inte_ctrl-case"
#[derive(Debug, Clone, Serialize, Deserialize, FromRow)]
pub struct Case {
    #[serde(with = "common::serde_zuid")]
    pub id: i64,
    pub code: Option<String>,
    /// `notice`：案件名称
    pub name: Option<String>,
    /// `comments`：案件摘要
    pub summary: Option<String>,
    /// `fk_launcher`：发起人
    #[serde(with = "common::serde_zuid::opt", default)]
    pub launcher: Option<i64>,
    /// `fk_group`：办案组
    #[serde(with = "common::serde_zuid::opt", default)]
    pub group: Option<i64>,
    /// `ck_category`：案件类别
    #[serde(with = "common::serde_zuid::opt", default)]
    pub category: Option<i64>,
    /// `qk_progress`：进度
    #[serde(with = "common::serde_zuid::opt", default)]
    pub progress: Option<i64>,
    /// `lk_health`：健康度
    #[serde(with = "common::serde_zuid::opt", default)]
    pub health: Option<i64>,
    /// `lk_priority`：优先级
    #[serde(with = "common::serde_zuid::opt", default)]
    pub priority: Option<i64>,
    /// `qk_amount`：涉案金额（标量引用，算术需 JOIN `zc_id_scal-amount` 真值）
    #[serde(with = "common::serde_zuid::opt", default)]
    pub amount: Option<i64>,
    /// `fk_parent`：父案件
    #[serde(with = "common::serde_zuid::opt", default)]
    pub parent: Option<i64>,
    pub timeline: Option<serde_json::Value>,
    /// `ak_attachment`（bigint[]）：附件文件 id（HTTP 面字符串数组，DB 为 bigint[]）
    #[serde(with = "common::serde_zuid::opt_seq", default)]
    pub attachments: Option<Vec<i64>>,
    /// `operated_by_id`：经办人
    #[serde(with = "common::serde_zuid::opt", default)]
    pub operated_by: Option<i64>,
    pub created_at: chrono::DateTime<chrono::Utc>,
    pub updated_at: chrono::DateTime<chrono::Utc>,
}

impl Identifiable for Case {
    fn id(&self) -> i64 {
        self.id
    }
}

impl AliothDbEntity for Case {
    fn table_name() -> &'static str {
        r#"isahl."zc_id_prjt-inte_ctrl-case""#
    }
    const SELECT_FIELDS: &'static str = r#"id, code, notice AS name, comments AS summary, fk_launcher AS launcher, fk_group AS "group", ck_category AS category, qk_progress AS progress, lk_health AS health, lk_priority AS priority, qk_amount AS amount, fk_parent AS parent, timeline, ak_attachment AS attachments, operated_by_id AS operated_by, created_at, updated_at"#;
    const SEARCH_COLUMNS: &'static [&'static str] = &["notice", "code"];
    const ENTITY_NAME: &'static str = "investigation_case";
    /// 通用写径 NGAC 资源类型（注册面复数名；显式声明避免 `crud` 追加 `s` 产生双复数）。
    const NGAC_RESOURCE_TYPE: &'static str = "investigation_cases";
    const SOFT_DELETE: bool = true;
    /// 静态本体坐标（项目管理 / 业务专项 / 项目管理）——非既有 block 占用组合。
    const DK_SCENE: Option<&'static str> = Some("WW");
    const DK_FACTOR: Option<&'static str> = Some("FBC");
    const DK_FUNCTION: Option<&'static str> = Some("↓_EY");
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct CreateCaseRequest {
    pub code: Option<String>,
    pub name: Option<String>,
    pub summary: Option<String>,
    #[serde(with = "common::serde_zuid::opt", default)]
    pub launcher: Option<i64>,
    #[serde(with = "common::serde_zuid::opt", default)]
    pub group: Option<i64>,
    #[serde(with = "common::serde_zuid::opt", default)]
    pub category: Option<i64>,
    #[serde(with = "common::serde_zuid::opt", default)]
    pub progress: Option<i64>,
    #[serde(with = "common::serde_zuid::opt", default)]
    pub health: Option<i64>,
    #[serde(with = "common::serde_zuid::opt", default)]
    pub priority: Option<i64>,
    #[serde(with = "common::serde_zuid::opt", default)]
    pub amount: Option<i64>,
    #[serde(with = "common::serde_zuid::opt", default)]
    pub parent: Option<i64>,
    pub timeline: Option<serde_json::Value>,
    #[serde(with = "common::serde_zuid::opt_seq", default)]
    pub attachments: Option<Vec<i64>>,
    #[serde(with = "common::serde_zuid::opt", default)]
    pub operated_by: Option<i64>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct UpdateCaseRequest {
    pub code: Option<String>,
    pub name: Option<String>,
    pub summary: Option<String>,
    #[serde(with = "common::serde_zuid::opt", default)]
    pub launcher: Option<i64>,
    #[serde(with = "common::serde_zuid::opt", default)]
    pub group: Option<i64>,
    #[serde(with = "common::serde_zuid::opt", default)]
    pub category: Option<i64>,
    #[serde(with = "common::serde_zuid::opt", default)]
    pub progress: Option<i64>,
    #[serde(with = "common::serde_zuid::opt", default)]
    pub health: Option<i64>,
    #[serde(with = "common::serde_zuid::opt", default)]
    pub priority: Option<i64>,
    #[serde(with = "common::serde_zuid::opt", default)]
    pub amount: Option<i64>,
    #[serde(with = "common::serde_zuid::opt", default)]
    pub parent: Option<i64>,
    pub timeline: Option<serde_json::Value>,
    #[serde(with = "common::serde_zuid::opt_seq", default)]
    pub attachments: Option<Vec<i64>>,
    #[serde(with = "common::serde_zuid::opt", default)]
    pub operated_by: Option<i64>,
}

// ── Task 6：风险面共享表分区载体 ─────────────────────────────────────────────

/// RiskRuleConfig → isahl."zc_id_form-mapping"（公式-映射叶；`RR-` 码分区，与转换规则同叶分码）。
#[derive(Debug, Clone, Serialize, Deserialize, sqlx::FromRow)]
pub struct RiskRuleConfig {
    #[serde(with = "common::serde_zuid")]
    pub id: i64,
    pub code: Option<String>,
    pub name: Option<String>,
    /// 结构化配置：`{kind, version, params, severityCode}`（形状由 risk_rules typed
    /// structs 单源；读侧解析，未知形状 fail-visible）。
    pub context: Option<serde_json::Value>,
    /// 启停（设计 D6「可版本化、可启停」；停用配置拒绝 evaluate）。
    pub active: Option<bool>,
    /// 版本生效起点（真实列；版本历史不覆盖）。
    #[sqlx(rename = "validAt")]
    #[serde(rename = "validAt")]
    pub valid_at: Option<chrono::DateTime<chrono::Utc>>,
}

impl Identifiable for RiskRuleConfig {
    fn id(&self) -> i64 {
        self.id
    }
}

impl AliothDbEntity for RiskRuleConfig {
    fn table_name() -> &'static str {
        r#"isahl."zc_id_form-mapping""#
    }
    /// allowlist 投影：配置语义列；审计列不进 DTO。读径专用（共享表由 `RR-` 码 +
    /// 静态坐标分区，不注册通用 crud 路由）。
    const SELECT_FIELDS: &'static str =
        r#"id, code, notice AS name, context, active, valid_at AS "validAt""#;
    const SEARCH_COLUMNS: &'static [&'static str] = &["notice", "code"];
    /// 单数 ENTITY_NAME + 显式 RESOURCE 常量（Global Constraints）。
    const ENTITY_NAME: &'static str = "risk_rule";
    const NGAC_RESOURCE_TYPE: &'static str = "risk_rules";
    const SOFT_DELETE: bool = true;
    /// `zc_id_form-mapping` **无 dk_* 列**（schema 实测）⇒ 共享表分区 = NULL-safe
    /// ROW_FILTER（`RR-` 码前缀；gateway-host `risk_rules` 同 filter 单源）。坐标分区
    /// 不适用于本载体。
    const DK_SCENE: Option<&'static str> = None;
    const DK_FACTOR: Option<&'static str> = None;
    const DK_FUNCTION: Option<&'static str> = None;
}

/// RiskFinding → isahl."zc_id_even-issue"（事件-问题叶；`RF-` 码分区）。
#[derive(Debug, Clone, Serialize, Deserialize, sqlx::FromRow)]
pub struct RiskFinding {
    #[serde(with = "common::serde_zuid")]
    pub id: i64,
    pub code: Option<String>,
    pub name: Option<String>,
    /// 人读理由（comments 只存人读纯文本——设计 D6 载体裁决）。
    pub comments: Option<String>,
    /// 结构化载体：规则版本/参数/输入事实/片段（对象形态，永不满足 canonical 数组判据）。
    pub timeline: Option<serde_json::Value>,
    /// `lk_severity → zc_id_leve-severity`（字典行缺失 ⇒ NULL + 降级披露；wire string）。
    #[serde(with = "common::serde_zuid::opt", default)]
    pub lk_severity: Option<i64>,
    /// `ck_category → zc_id_cate-issue`（同上）。
    #[serde(with = "common::serde_zuid::opt", default)]
    pub ck_category: Option<i64>,
    pub created_at: chrono::DateTime<chrono::Utc>,
}

impl Identifiable for RiskFinding {
    fn id(&self) -> i64 {
        self.id
    }
}

impl AliothDbEntity for RiskFinding {
    fn table_name() -> &'static str {
        r#"isahl."zc_id_even-issue""#
    }
    const SELECT_FIELDS: &'static str =
        r#"id, code, notice AS name, comments, timeline, lk_severity, ck_category, created_at"#;
    const SEARCH_COLUMNS: &'static [&'static str] = &["notice", "code"];
    const ENTITY_NAME: &'static str = "risk_finding";
    const NGAC_RESOURCE_TYPE: &'static str = "risk_findings";
    const SOFT_DELETE: bool = true;
    const DK_SCENE: Option<&'static str> = Some("TX");
    const DK_FACTOR: Option<&'static str> = Some("FHC");
    const DK_FUNCTION: Option<&'static str> = Some("↓_FF");
}

// ── Task 7/8：处置任务、线索与选材草稿载体 ───────────────────────────────────

/// DispositionTask → isahl."zc_id_task-commission"（委托-任务叶；`DT-` 码分区）。
///
/// 载体裁决（design D6 + model-center「处置任务」行）：措施 `notice`、责任人
/// `fk_subject`、期限 `qk_period`（`zc_id_scal-date` 标量引用）、上游风险 `fk_parent`、
/// 优先级 `lk_priority`；措施明细/期限原文/复查/结果/风险引用写 `timeline`（**对象**
/// 形态），`comments` 只存人读结果文本。任务状态族（`zc_id_stus-task`）行由 ns
/// 种子供给（namespace 级），本服务运行期不建行；未供给时状态不落桥并在 DTO 显式披露。
#[derive(Debug, Clone, Serialize, Deserialize, sqlx::FromRow)]
pub struct DispositionTask {
    #[serde(with = "common::serde_zuid")]
    pub id: i64,
    pub code: Option<String>,
    /// `notice`：措施标题
    pub name: Option<String>,
    /// `comments`：人读结果（执行后填写）
    pub comments: Option<String>,
    /// `fk_subject`：责任人
    #[serde(with = "common::serde_zuid::opt", default)]
    pub owner: Option<i64>,
    /// `fk_parent`：上游风险发现
    #[serde(with = "common::serde_zuid::opt", default)]
    pub parent: Option<i64>,
    /// `qk_period`：期限（标量日期引用；原文在 timeline.dueAt）
    #[serde(with = "common::serde_zuid::opt", default)]
    pub period: Option<i64>,
    /// `lk_priority`：优先级字典引用
    #[serde(with = "common::serde_zuid::opt", default)]
    pub priority: Option<i64>,
    pub timeline: Option<serde_json::Value>,
    pub created_at: chrono::DateTime<chrono::Utc>,
}

impl Identifiable for DispositionTask {
    fn id(&self) -> i64 {
        self.id
    }
}

impl AliothDbEntity for DispositionTask {
    fn table_name() -> &'static str {
        r#"isahl."zc_id_task-commission""#
    }
    const SELECT_FIELDS: &'static str = r#"id, code, notice AS name, comments, fk_subject AS owner, fk_parent AS parent, qk_period AS period, lk_priority AS priority, timeline, created_at"#;
    const SEARCH_COLUMNS: &'static [&'static str] = &["notice", "code"];
    const ENTITY_NAME: &'static str = "disposition_task";
    const NGAC_RESOURCE_TYPE: &'static str = "disposition_tasks";
    const SOFT_DELETE: bool = true;
    const DK_SCENE: Option<&'static str> = Some("TX");
    const DK_FACTOR: Option<&'static str> = Some("FHB");
    const DK_FUNCTION: Option<&'static str> = Some("↓_FH");
}

/// Lead → isahl."zc_id_even-issue"（事件-问题叶；`LD-` 码 + 独立静态坐标分区）。
///
/// 线索来源（主体/账户/事实/风险/原件）写 `timeline.sources`（对象数组，含目标类型、
/// 目标 id、可见时解析的版本）；状态 `timeline.status`（`zc_id_stus-event` 线索码由
/// ns 种子供给，缺失 ⇒ 显式 degrade）；`comments` 只存复核笔记。
#[derive(Debug, Clone, Serialize, Deserialize, sqlx::FromRow)]
pub struct Lead {
    #[serde(with = "common::serde_zuid")]
    pub id: i64,
    pub code: Option<String>,
    pub name: Option<String>,
    pub comments: Option<String>,
    #[serde(with = "common::serde_zuid::opt", default)]
    pub category: Option<i64>,
    pub timeline: Option<serde_json::Value>,
    pub created_at: chrono::DateTime<chrono::Utc>,
}

impl Identifiable for Lead {
    fn id(&self) -> i64 {
        self.id
    }
}

impl AliothDbEntity for Lead {
    fn table_name() -> &'static str {
        r#"isahl."zc_id_even-issue""#
    }
    const SELECT_FIELDS: &'static str =
        r#"id, code, notice AS name, comments, ck_category AS category, timeline, created_at"#;
    const SEARCH_COLUMNS: &'static [&'static str] = &["notice", "code"];
    const ENTITY_NAME: &'static str = "lead";
    const NGAC_RESOURCE_TYPE: &'static str = "leads";
    const SOFT_DELETE: bool = true;
    const DK_SCENE: Option<&'static str> = Some("TX");
    const DK_FACTOR: Option<&'static str> = Some("FHA");
    const DK_FUNCTION: Option<&'static str> = Some("↓_FA");
}

/// EvidenceSelection → isahl."zc_id_prod-investigation"（产品-调查溯源叶）。
///
/// 模型中心 CTA-MODEL-002 的落地载体（选材头与成员关系均在此叶；`ES-` 码分区）。
/// gateway-host 注册表对 `evidence_selections` 的属权表锚 MUST 与此处的 `table_name()`
/// 一致。`meta` 保存草稿元数据（`selection` 对象）；项写入与封存经已声明的成员关系桥，
/// 桥缺失时 fail-closed；绝不把 items 塞进 `meta`/`comments`/`ak_source` 冒充关系。
#[derive(Debug, Clone, Serialize, Deserialize, sqlx::FromRow)]
pub struct EvidenceSelection {
    #[serde(with = "common::serde_zuid")]
    pub id: i64,
    pub code: Option<String>,
    pub name: Option<String>,
    pub comments: Option<String>,
    #[serde(with = "common::serde_zuid::opt", default)]
    pub operator: Option<i64>,
    #[serde(with = "common::serde_zuid::opt", default)]
    pub subject: Option<i64>,
    pub meta: Option<serde_json::Value>,
    pub created_at: chrono::DateTime<chrono::Utc>,
}

impl Identifiable for EvidenceSelection {
    fn id(&self) -> i64 {
        self.id
    }
}

impl AliothDbEntity for EvidenceSelection {
    fn table_name() -> &'static str {
        r#"isahl."zc_id_prod-investigation""#
    }
    const SELECT_FIELDS: &'static str = r#"id, code, notice AS name, comments, operated_by_id AS operator, NULL::bigint AS subject, NULL::jsonb AS meta, created_at"#;
    const SEARCH_COLUMNS: &'static [&'static str] = &["notice", "code"];
    const ENTITY_NAME: &'static str = "evidence_selection";
    const NGAC_RESOURCE_TYPE: &'static str = "evidence_selections";
    const SOFT_DELETE: bool = true;
    const DK_SCENE: Option<&'static str> = Some("TX");
    const DK_FACTOR: Option<&'static str> = Some("FJA");
    const DK_FUNCTION: Option<&'static str> = Some("↓_FA");
}
