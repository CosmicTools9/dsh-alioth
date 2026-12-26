//! exchange-ingest 实体模型 — crud 模式（AliothDbEntity + 静态本体坐标）
//!
//! 列表 DTO 采用 allowlist（change `fix-cta-architecture-deepening` design D2）：
//! IngestJob 只发布 `meta` 的**运行摘要允许键**（`lastRun`），原始 `meta` 不进入 DTO；
//! TransformRule 发布规则脚本原文（`expression`，Rhai）与启用标记，不发布自由形态 `context`；
//! IngestRecord 的 `qk_date` 是**引用 ID**（字符串），MUST NOT 被当作时间格式化。
//! 系统审计列（`created_at/updated_at/deleted_at`）不进入任何 DTO。

use chrono::{DateTime, Utc};
use crud::{AliothDbEntity, Identifiable};
use serde::{Deserialize, Serialize};
use sqlx::FromRow;

/// IngestJob → isahl."zc_id_oper-action_prj"
#[derive(Debug, Clone, Serialize, Deserialize, FromRow)]
pub struct IngestJob {
    #[serde(with = "common::serde_zuid")]
    pub id: i64,
    pub code: Option<String>,
    pub name: Option<String>,
    #[sqlx(rename = "batchNo")]
    #[serde(rename = "batchNo", with = "common::serde_zuid::opt", default)]
    pub batch_no: Option<i64>,
    #[serde(with = "common::serde_zuid::opt", default)]
    pub period: Option<i64>,
    #[sqlx(rename = "subjectId")]
    #[serde(rename = "subjectId", with = "common::serde_zuid::opt", default)]
    pub subject_id: Option<i64>,
    /// 编排允许键（`meta` 同名键；类型不符或缺失 ⇒ None）。
    #[sqlx(rename = "sourceKind")]
    #[serde(rename = "sourceKind")]
    pub source_kind: Option<String>,
    #[sqlx(rename = "runMode")]
    #[serde(rename = "runMode")]
    pub run_mode: Option<String>,
    #[sqlx(rename = "schedule")]
    #[serde(rename = "schedule")]
    pub schedule: Option<serde_json::Value>,
    pub owner: Option<String>,
    /// 最近一次运行摘要（仅 `IngestRunSummaryDto` 形状的 `meta` 才装配；其它形状 ⇒ None）。
    ///
    /// 允许键：`jobId/rulesApplied/recordsTotal/recordsTransformed/fieldsMapped/skipped/recordsDropped`；
    /// 原始 `meta`（可能含额外/敏感键）不进入 DTO。
    #[sqlx(rename = "lastRun")]
    #[serde(rename = "lastRun")]
    pub last_run: Option<serde_json::Value>,
}

impl Identifiable for IngestJob {
    fn id(&self) -> i64 {
        self.id
    }
}

impl AliothDbEntity for IngestJob {
    fn table_name() -> &'static str {
        r#"isahl."zc_id_oper-action_prj""#
    }
    /// allowlist 投影：运行摘要仅在 `meta` 匹配 `IngestRunSummaryDto` 形状时装配——
    /// 三个核心计数键必须**齐备且为 JSON number 的整型语义**（文本形如非负整数），
    /// 任一缺失/字符串/嵌套对象/小数 ⇒ 整体 NULL（避免把无关 JSON 形状猜成业务状态）。
    /// 编排键 `sourceKind/runMode/owner`（string）与 `schedule`（object）同一纪律：类型匹配才发布。
    const SELECT_FIELDS: &'static str = r#"id, code, notice AS name, tk_batch_no AS "batchNo", qk_period AS period, fk_subject AS "subjectId", CASE WHEN jsonb_typeof(meta->'sourceKind') = 'string' THEN meta->>'sourceKind' END AS "sourceKind", CASE WHEN jsonb_typeof(meta->'runMode') = 'string' THEN meta->>'runMode' END AS "runMode", CASE WHEN jsonb_typeof(meta->'schedule') = 'object' THEN meta->'schedule' END AS "schedule", CASE WHEN jsonb_typeof(meta->'owner') = 'string' THEN meta->>'owner' END AS "owner", CASE WHEN jsonb_typeof(meta) = 'object' AND jsonb_typeof(meta->'rulesApplied') = 'number' AND jsonb_typeof(meta->'recordsTotal') = 'number' AND jsonb_typeof(meta->'recordsTransformed') = 'number' AND (meta->>'rulesApplied') ~ '^[0-9]+$' AND (meta->>'recordsTotal') ~ '^[0-9]+$' AND (meta->>'recordsTransformed') ~ '^[0-9]+$' THEN jsonb_build_object('jobId', meta->'jobId', 'rulesApplied', meta->'rulesApplied', 'recordsTotal', meta->'recordsTotal', 'recordsTransformed', meta->'recordsTransformed', 'fieldsMapped', meta->'fieldsMapped', 'skipped', meta->'skipped', 'recordsDropped', COALESCE(meta->'recordsDropped', '0'::jsonb)) END AS "lastRun""#;
    const SEARCH_COLUMNS: &'static [&'static str] = &["notice", "code"];
    const ENTITY_NAME: &'static str = "ingest_job";
    /// 通用写径 NGAC 资源类型（注册面复数名，与 `ResourceTypeDef`/seed 一致；
    /// 显式声明后 `crud::handler` 不再追加 `s`）。
    const NGAC_RESOURCE_TYPE: &'static str = "ingest_jobs";
    /// 共享表隔离：抽取运行行已迁 `ext_cta_extract.extraction_run`
    /// （change migrate-extraction-store-to-ext-adapter）⇒ 不再共享本表；
    /// 联训想定模拟行（`C4D-` code 前缀）仍同表混入 ⇒ 通用清单静态排除（Task 2.8）；
    /// 定位补全运行行（`LB-` 前缀，exchange-spacetime 写入）同叶异分区 ⇒ 同样静态排除
    /// （change fix-ingest-orchestration-integrity）。
    #[rustfmt::skip]
    const ROW_FILTER: &'static str = "(code IS NULL OR code NOT LIKE 'C4D-%') AND (code IS NULL OR code NOT LIKE 'LB-%')";
    const SOFT_DELETE: bool = true;
    const DK_SCENE: Option<&'static str> = Some("JB");
    const DK_FACTOR: Option<&'static str> = Some("FHC");
    const DK_FUNCTION: Option<&'static str> = Some("↓_GG");
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct CreateIngestJobRequest {
    pub code: Option<String>,
    pub name: Option<String>,
    #[serde(with = "common::serde_zuid::opt", default)]
    pub batch_no: Option<i64>,
    #[serde(with = "common::serde_zuid::opt", default)]
    pub period: Option<i64>,
    #[serde(with = "common::serde_zuid::opt", default)]
    pub subject_id: Option<i64>,
    pub meta: Option<serde_json::Value>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct UpdateIngestJobRequest {
    pub code: Option<String>,
    pub name: Option<String>,
    #[serde(with = "common::serde_zuid::opt", default)]
    pub batch_no: Option<i64>,
    #[serde(with = "common::serde_zuid::opt", default)]
    pub period: Option<i64>,
    #[serde(with = "common::serde_zuid::opt", default)]
    pub subject_id: Option<i64>,
    pub meta: Option<serde_json::Value>,
}

/// TransformRule → isahl."zc_id_form-mapping"
#[derive(Debug, Clone, Serialize, Deserialize, FromRow)]
pub struct TransformRule {
    #[serde(with = "common::serde_zuid")]
    pub id: i64,
    pub code: Option<String>,
    pub name: Option<String>,
    pub expression: Option<String>,
    pub active: Option<bool>,
    /// 规则生效起点（真实列 `valid_at`；不是审计列）。
    #[sqlx(rename = "validAt")]
    #[serde(rename = "validAt")]
    pub valid_at: Option<DateTime<Utc>>,
}

impl Identifiable for TransformRule {
    fn id(&self) -> i64 {
        self.id
    }
}

impl AliothDbEntity for TransformRule {
    fn table_name() -> &'static str {
        r#"isahl."zc_id_form-mapping""#
    }
    /// allowlist 投影：规则脚本原文（Rhai）+ 启用标记 + 生效起点；自由形态 `context` 与审计列不进入 DTO。
    const SELECT_FIELDS: &'static str =
        r#"id, code, notice AS name, expression, active, valid_at AS "validAt""#;
    const SEARCH_COLUMNS: &'static [&'static str] = &["notice", "code"];
    const ENTITY_NAME: &'static str = "transform_rule";
    /// 通用写径 NGAC 资源类型（注册面复数名，与 `ResourceTypeDef`/seed 一致；
    /// 显式声明后 `crud::handler` 不再追加 `s`）。
    const NGAC_RESOURCE_TYPE: &'static str = "transform_rules";
    const SOFT_DELETE: bool = true;
    const DK_SCENE: Option<&'static str> = Some("JB");
    const DK_FACTOR: Option<&'static str> = Some("CDB");
    const DK_FUNCTION: Option<&'static str> = Some("↓_EP");
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct CreateTransformRuleRequest {
    pub code: Option<String>,
    pub name: Option<String>,
    pub expression: Option<String>,
    pub context: Option<serde_json::Value>,
    pub active: Option<bool>,
    pub valid_at: Option<DateTime<Utc>>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct UpdateTransformRuleRequest {
    pub code: Option<String>,
    pub name: Option<String>,
    pub expression: Option<String>,
    pub context: Option<serde_json::Value>,
    pub active: Option<bool>,
    pub valid_at: Option<DateTime<Utc>>,
}

/// Canonical timeline 一步（wire 形状）：`{at, step, label?, amountId?}`。
///
/// - `step` 为数值步序（MUST NOT 用标签字符串代替）；
/// - `amountId` 是 `zc_id_scal-amount` 标量真值引用，**字符串承载**（ID 精度契约）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TimelineStep {
    /// RFC3339 时间点。
    pub at: String,
    /// 数值步序。
    pub step: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    #[serde(
        rename = "amountId",
        with = "common::serde_zuid::opt",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub amount_id: Option<i64>,
}

/// IngestRecord → ext_cta_extract.file_load（ext-adapter 管线记录；isahl 只留确认事实/归档事件）
#[derive(Debug, Clone, Serialize, Deserialize, FromRow)]
pub struct IngestRecord {
    #[serde(with = "common::serde_zuid")]
    pub id: i64,
    pub code: Option<String>,
    pub name: Option<String>,
    /// `qk_date` 引用 ID（字符串承载）；它不是时间戳，MUST NOT 进入时间格式化。
    #[serde(with = "common::serde_zuid::opt", default)]
    pub date: Option<i64>,
    #[sqlx(rename = "placeId")]
    #[serde(rename = "placeId", with = "common::serde_zuid::opt", default)]
    pub place_id: Option<i64>,
    #[serde(with = "common::serde_zuid::opt_seq", default)]
    pub source: Option<Vec<i64>>,
}

impl Identifiable for IngestRecord {
    fn id(&self) -> i64 {
        self.id
    }
}

impl AliothDbEntity for IngestRecord {
    fn table_name() -> &'static str {
        "ext_cta_extract.file_load"
    }
    /// allowlist 投影：`timeline`（可能承载任意 wire 行/敏感载荷）不进入列表 DTO；
    /// 转化执行在服务端经专用只读装配读取该列。
    const SELECT_FIELDS: &'static str =
        r#"id, code, notice AS name, qk_date AS date, fk_place AS "placeId", ak_source AS source"#;
    /// 关键词检索列：与同服务的 ingest-job / transform-rule 同口径；不声明则 `search` 被静默忽略。
    const SEARCH_COLUMNS: &'static [&'static str] = &["notice", "code"];
    const ENTITY_NAME: &'static str = "ingest_record";
    /// 通用写径 NGAC 资源类型（注册面复数名，与 `ResourceTypeDef`/seed 一致；
    /// 显式声明后 `crud::handler` 不再追加 `s`）。
    const NGAC_RESOURCE_TYPE: &'static str = "ingest_records";
    const SOFT_DELETE: bool = true;
    // ext 表只承载 file load 管线行，无 `dk_*` 坐标列；归档/回放仍留 `zc_id_even-log`。
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct CreateIngestRecordRequest {
    pub code: Option<String>,
    pub name: Option<String>,
    #[serde(with = "common::serde_zuid::opt", default)]
    pub date: Option<i64>,
    #[serde(with = "common::serde_zuid::opt", default)]
    pub place_id: Option<i64>,
    pub timeline: Option<serde_json::Value>,
    #[serde(with = "common::serde_zuid::opt_seq", default)]
    pub source: Option<Vec<i64>>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct UpdateIngestRecordRequest {
    pub code: Option<String>,
    pub name: Option<String>,
    #[serde(with = "common::serde_zuid::opt", default)]
    pub date: Option<i64>,
    #[serde(with = "common::serde_zuid::opt", default)]
    pub place_id: Option<i64>,
    pub timeline: Option<serde_json::Value>,
    #[serde(with = "common::serde_zuid::opt_seq", default)]
    pub source: Option<Vec<i64>>,
}

// ── 片段抽取 / 候选复核（Task 4 wire DTO）────────────────────────────────────
//
// ID 全程字符串（serde_zuid）；片段/候选行不属于 canonical（dk_* NULL + object timeline），
// 其 DTO 形状由 `timeline` JSONB 的 kind 判别对象装配（repositories 层单源读取）。

/// ExtractionRun → `zc_id_oper-action_prj`（`XR-` 码；meta 承载运行/pipeline 元数据）。
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ExtractionRunDto {
    #[serde(with = "common::serde_zuid")]
    pub id: i64,
    pub code: String,
    pub name: Option<String>,
    /// 原件回执 id（SA- 行，字符串承载）。
    #[serde(with = "common::serde_zuid")]
    pub artifact_id: i64,
    /// 原件文件 id（file-manager 文件行，字符串承载）。
    #[serde(with = "common::serde_zuid")]
    pub file_id: i64,
    /// `created` | `succeeded` | `partial` | `failed`。
    pub status: String,
    pub created_at: Option<String>,
}

/// ContentFragment wire DTO（片段行 = `FR-` 码 even-log 行）。
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ContentFragmentDto {
    #[serde(with = "common::serde_zuid")]
    pub id: i64,
    #[serde(with = "common::serde_zuid")]
    pub run_id: i64,
    /// 来源定位器（table/pdf/docx/ocr/text 五变体，`type` 判别）。
    pub locator: serde_json::Value,
    /// 抽取派生文本（有界；截断标记在 locator/truncated）。
    pub text: String,
    pub truncated: bool,
    /// 解析器/OCR 引擎版本（片段级血缘）。
    pub extractor: serde_json::Value,
    /// 表格片段列名（其余变体空数组）。
    pub columns: Vec<String>,
}

/// CandidateFact wire DTO（候选行 = `CF-` 码 even-log 行）。
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CandidateFactDto {
    #[serde(with = "common::serde_zuid")]
    pub id: i64,
    #[serde(with = "common::serde_zuid")]
    pub run_id: i64,
    /// 支持本候选的片段 id（字符串承载）。
    pub fragment_ids: Vec<String>,
    /// 结构化提议（kind/amountText/currency/occurredOn/party…）。
    pub proposed: serde_json::Value,
    pub confidence: f64,
    /// confidence < 0.8 ⇒ true（低置信必须显式复核）。
    pub review_required: bool,
    /// `pending` | `promoted` | `rejected`。
    pub review_status: String,
    /// 提议器版本（`rule/v1` | `llm/<model>`）。
    pub proposer: String,
    /// 归因口径：`matched` = 值真实命中片段；`fallback` = 未命中回退全片段（显式可见）。
    pub attribution: String,
    /// 晋级后回写的 canonical 事实 id（字符串承载；未晋级 null）。
    #[serde(with = "common::serde_zuid::opt", default)]
    pub fact_id: Option<i64>,
}

/// 晋级请求（人工复核面；低置信必须显式确认）。
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PromoteCandidateRequest {
    pub name: Option<String>,
    /// 声明目标叶名（模型真叶：bank/cash/channel 或订单七叶；父表不可写）。
    pub leaf: Option<String>,
    /// 发生日 `YYYY-MM-DD`。
    pub occurred_on: String,
    #[serde(with = "common::serde_zuid::opt", default)]
    pub place_id: Option<i64>,
    #[serde(with = "common::serde_zuid::opt", default)]
    pub subject_id: Option<i64>,
    #[serde(with = "common::serde_zuid::opt", default)]
    pub account_id: Option<i64>,
    #[serde(with = "common::serde_zuid::opt", default)]
    pub bill_id: Option<i64>,
    pub steps: Vec<PromoteStepInput>,
    /// 低置信（confidence < 0.8）候选晋级必须显式确认。
    #[serde(default)]
    pub acknowledge_low_confidence: bool,
    pub comments: Option<String>,
    /// 人工声明的业务事实编码（可选；`[A-Za-z0-9_\-]{1,64}`）。缺省 = `CAND-CF{id}`
    /// 幂等键。声明后同 code 内容变化走 `materialize_exchange_fact` 的追加新版本路径
    /// （跨文档同业务事实修正/矛盾对齐的唯一入口）。
    pub canonical_code: Option<String>,
}

/// 晋级 timeline 步（金额以**真值文本**传入，标量服务物化 `amountId`）。
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PromoteStepInput {
    pub at: String,
    pub step: u32,
    pub label: Option<String>,
    /// 金额真值文本（Decimal 可解析；缺省该步无金额）。
    pub amount: Option<String>,
    /// 资金方向：in / out（有金额时必填）。
    pub direction: Option<String>,
}

/// 晋级回执。
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PromoteCandidateResult {
    #[serde(with = "common::serde_zuid")]
    pub candidate_id: i64,
    /// canonical 事实 id（字符串承载；重复晋级回执携带既有事实 id）。
    #[serde(with = "common::serde_zuid")]
    pub fact_id: i64,
}
