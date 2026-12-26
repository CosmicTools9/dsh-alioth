//! causal-analysis 实体模型 — crud 模式（AliothDbEntity + 静态本体坐标）

use crud::{AliothDbEntity, Identifiable};
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use sqlx::FromRow;

// 注：canonical 交易行谓词（父表 `zc_id_event` 无 `ck_category` 列）**不在本 crate 保留文本副本**；
// 唯一来源 = `alioth_service_exchange_spacetime::services`（其再 re-export 自
// `alioth_service_exchange_ingest::canonical_fact`）。因果读径以宏形态内联进静态 SQL。
// 宏 re-export 归 models（分层叶）：repositories 读径经 `crate::models::canonical_exchange_row_filter!()` 使用。
pub use alioth_service_exchange_spacetime::services::canonical_exchange_row_filter;
pub use alioth_service_exchange_spacetime::services::canonical_statement_row_filter;

/// 因果 link 行（id, ref_left, ref_right, qk_period）。
pub type CausalLinkRow = (i64, Option<i64>, Option<i64>, Option<i64>);

/// 因果 evidence 行（ref_left, ref_right）。
pub type CausalEvidenceRow = (Option<i64>, Option<i64>);

/// 事件标签行（id, notice, fk_place）——读 `zc_id_event` 父表（无 ONLY ⇒ 继承族全量可见）。
pub type EventLabelRow = (i64, Option<String>, Option<i64>);

/// 场所标签行（id, notice）。
pub type PlaceLabelRow = (i64, Option<String>);

/// 推导事件行（id, notice, fk_place, timeline）——读 `zc_id_event` 继承族（无 ONLY）。
pub type DeriveEventRow = (i64, Option<String>, Option<i64>, Option<serde_json::Value>);

/// 金额行（id, mark）——`mark` 可空，NULL 由消费侧跳过。
pub type AmountRow = (i64, Option<Decimal>);

/// CausalLink → isahl.zc_id_event_rr_reason
#[derive(Debug, Clone, Serialize, Deserialize, FromRow)]
pub struct CausalLink {
    #[serde(with = "common::serde_zuid")]
    pub id: i64,
    pub code: Option<String>,
    pub name: Option<String>,
    #[sqlx(rename = "causeEventId")]
    #[serde(
        rename = "causeEventId",
        alias = "cause_event_id",
        with = "common::serde_zuid::opt",
        default
    )]
    pub cause_event_id: Option<i64>,
    #[sqlx(rename = "effectEventId")]
    #[serde(
        rename = "effectEventId",
        alias = "effect_event_id",
        with = "common::serde_zuid::opt",
        default
    )]
    pub effect_event_id: Option<i64>,
    #[serde(with = "common::serde_zuid::opt", default)]
    pub period: Option<i64>,
}

impl Identifiable for CausalLink {
    fn id(&self) -> i64 {
        self.id
    }
}

impl AliothDbEntity for CausalLink {
    fn table_name() -> &'static str {
        r#"isahl.zc_id_event_rr_reason"#
    }
    const SELECT_FIELDS: &'static str = r#"id, code, notice AS name, ref_left AS "causeEventId", ref_right AS "effectEventId", qk_period AS period"#;
    const SEARCH_COLUMNS: &'static [&'static str] = &["notice", "code"];
    const ENTITY_NAME: &'static str = "causal_link";
    /// 通用写径 NGAC 资源类型（注册面复数名，与 `ResourceTypeDef`/seed 一致；
    /// 显式声明后 `crud::handler` 不再追加 `s`）。
    const NGAC_RESOURCE_TYPE: &'static str = "causal_links";
    const SOFT_DELETE: bool = true;
    const DK_SCENE: Option<&'static str> = Some("TD");
    const DK_FACTOR: Option<&'static str> = Some("FHC");
    const DK_FUNCTION: Option<&'static str> = Some("!_EP");
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct CreateCausalLinkRequest {
    pub code: Option<String>,
    pub name: Option<String>,
    #[serde(
        rename = "causeEventId",
        alias = "cause_event_id",
        with = "common::serde_zuid::opt",
        default
    )]
    pub cause_event_id: Option<i64>,
    #[serde(
        rename = "effectEventId",
        alias = "effect_event_id",
        with = "common::serde_zuid::opt",
        default
    )]
    pub effect_event_id: Option<i64>,
    #[serde(with = "common::serde_zuid::opt", default)]
    pub period: Option<i64>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct UpdateCausalLinkRequest {
    pub code: Option<String>,
    pub name: Option<String>,
    #[serde(
        rename = "causeEventId",
        alias = "cause_event_id",
        with = "common::serde_zuid::opt",
        default
    )]
    pub cause_event_id: Option<i64>,
    #[serde(
        rename = "effectEventId",
        alias = "effect_event_id",
        with = "common::serde_zuid::opt",
        default
    )]
    pub effect_event_id: Option<i64>,
    #[serde(with = "common::serde_zuid::opt", default)]
    pub period: Option<i64>,
}

/// CausalEvidence → isahl.zc_id_operation_rr_event
#[derive(Debug, Clone, Serialize, Deserialize, FromRow)]
pub struct CausalEvidence {
    #[serde(with = "common::serde_zuid")]
    pub id: i64,
    pub code: Option<String>,
    pub name: Option<String>,
    #[sqlx(rename = "operationId")]
    #[serde(with = "common::serde_zuid::opt", default)]
    pub operation_id: Option<i64>,
    #[sqlx(rename = "eventId")]
    #[serde(with = "common::serde_zuid::opt", default)]
    pub event_id: Option<i64>,
    #[serde(with = "common::serde_zuid::opt", default)]
    pub period: Option<i64>,
}

impl Identifiable for CausalEvidence {
    fn id(&self) -> i64 {
        self.id
    }
}

impl AliothDbEntity for CausalEvidence {
    fn table_name() -> &'static str {
        r#"isahl.zc_id_operation_rr_event"#
    }
    const SELECT_FIELDS: &'static str = r#"id, code, notice AS name, ref_left AS "operationId", ref_right AS "eventId", qk_period AS period"#;
    const SEARCH_COLUMNS: &'static [&'static str] = &["notice", "code"];
    const ENTITY_NAME: &'static str = "causal_evidence";
    /// 通用写径 NGAC 资源类型（注册面复数名，与 `ResourceTypeDef`/seed 一致；
    /// 显式声明后 `crud::handler` 不再追加 `s`）。
    const NGAC_RESOURCE_TYPE: &'static str = "causal_evidence";
    const SOFT_DELETE: bool = true;
    const DK_SCENE: Option<&'static str> = Some("TD");
    const DK_FACTOR: Option<&'static str> = Some("FRA");
    const DK_FUNCTION: Option<&'static str> = Some("↓_GN");
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct CreateCausalEvidenceRequest {
    pub code: Option<String>,
    pub name: Option<String>,
    #[serde(with = "common::serde_zuid::opt", default)]
    pub operation_id: Option<i64>,
    #[serde(with = "common::serde_zuid::opt", default)]
    pub event_id: Option<i64>,
    #[serde(with = "common::serde_zuid::opt", default)]
    pub period: Option<i64>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct UpdateCausalEvidenceRequest {
    pub code: Option<String>,
    pub name: Option<String>,
    #[serde(with = "common::serde_zuid::opt", default)]
    pub operation_id: Option<i64>,
    #[serde(with = "common::serde_zuid::opt", default)]
    pub event_id: Option<i64>,
    #[serde(with = "common::serde_zuid::opt", default)]
    pub period: Option<i64>,
}
