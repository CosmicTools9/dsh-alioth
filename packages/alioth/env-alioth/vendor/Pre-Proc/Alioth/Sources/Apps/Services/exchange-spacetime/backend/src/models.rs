//! exchange-spacetime 实体模型 — crud 模式（AliothDbEntity + 静态本体坐标）

use crud::{AliothDbEntity, Identifiable};
use serde::{Deserialize, Serialize};
use sqlx::FromRow;

/// Canonical 交易行谓词（父表 `zc_id_event` **无** `ck_category` 物理列，MUST NOT 引用该列）。
///
/// 文本单源 = `alioth_service_exchange_ingest::canonical_fact`（真实 path 依赖；本 crate 不保留副本）。
/// 正式交易事实 = 静态坐标 `TX/FHC/↓_EP` + 数组 timeline；旧扁平对象（归档/回放/候选/源行载荷）
/// 与其它 namespace 行因此不进入正式交易读径。
pub use alioth_service_exchange_ingest::canonical_fact::CANONICAL_EXCHANGE_ROW_FILTER;

/// 时空序事件行（id, code, notice, qk_date, fk_place, timeline）。
/// 归 models 层（数据形状 = 分层叶）：repositories 读径与 services 装配共用。
pub type TimelineEventRow = (
    i64,
    Option<String>,
    Option<String>,
    Option<i64>,
    Option<i64>,
    Option<serde_json::Value>,
);

/// ExchangeEvent → isahl.zc_id_event
#[derive(Debug, Clone, Serialize, Deserialize, FromRow)]
pub struct ExchangeEvent {
    #[serde(with = "common::serde_zuid")]
    pub id: i64,
    pub code: Option<String>,
    pub name: Option<String>,
    #[serde(with = "common::serde_zuid::opt", default)]
    pub date: Option<i64>,
    pub timeline: Option<serde_json::Value>,
    #[sqlx(rename = "placeId")]
    #[serde(with = "common::serde_zuid::opt", default)]
    pub place_id: Option<i64>,
    #[sqlx(rename = "subjectId")]
    #[serde(with = "common::serde_zuid::opt", default)]
    pub subject_id: Option<i64>,
    #[serde(with = "common::serde_zuid::opt_seq", default)]
    pub source: Option<Vec<i64>>,
}

impl Identifiable for ExchangeEvent {
    fn id(&self) -> i64 {
        self.id
    }
}

impl AliothDbEntity for ExchangeEvent {
    fn table_name() -> &'static str {
        r#"isahl.zc_id_event"#
    }
    const SELECT_FIELDS: &'static str = r#"id, code, notice AS name, qk_date AS date, timeline, fk_place AS "placeId", fk_subject AS "subjectId", ak_source AS source"#;
    const SEARCH_COLUMNS: &'static [&'static str] = &["notice", "code"];
    const ENTITY_NAME: &'static str = "exchange_event";
    /// 通用写径 NGAC 资源类型（注册面复数名，与 `ResourceTypeDef`/seed 一致；
    /// 显式声明后 `crud::handler` 不再追加 `s`）。
    const NGAC_RESOURCE_TYPE: &'static str = "exchange_events";
    /// 共享父表 `zc_id_event`（继承族含 `zc_id_even-log` 叶）⇒ 显式 canonical 行作用域。
    ///
    /// BACKEND_FRAMEWORK §7.3.4：`ROW_FILTER` **必须静态字面量**（禁变量/常量引用——该片段恒以原文
    /// 拼接进四读径 SQL，门禁 `check-entity-row-filter` 判据 R2）。故此处内联原文，与
    /// `CANONICAL_EXCHANGE_ROW_FILTER`（文本单源，供 `concat!` 拼 SQL 的消费方）逐字一致，
    /// 漂移由 `tests/row_filter_parity.rs` 兜住。
    /// 联训想定模拟行（`C4D-` code 前缀）与 canonical 谓词**组合**（不替换）：模拟行不因
    /// 坐标刻意避开 canonical 三元组而漏出到通用清单/单条读径（Task 2.8）。
    const ROW_FILTER: &'static str = r#"dk_scene = (SELECT id FROM isahl.zc_id_scene WHERE code = 'TX' AND deleted_at IS NULL) AND dk_factor = (SELECT id FROM isahl.zc_id_factor WHERE code = 'FHC' AND deleted_at IS NULL) AND dk_function = (SELECT id FROM isahl.zc_id_function WHERE code = '↓_EP' AND deleted_at IS NULL) AND jsonb_typeof(timeline) = 'array' AND (code IS NULL OR code NOT LIKE 'C4D-%')"#;
    const SOFT_DELETE: bool = true;
    const DK_SCENE: Option<&'static str> = Some("TX");
    const DK_FACTOR: Option<&'static str> = Some("FHC");
    const DK_FUNCTION: Option<&'static str> = Some("↓_EP");
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct CreateExchangeEventRequest {
    pub code: Option<String>,
    pub name: Option<String>,
    #[serde(with = "common::serde_zuid::opt", default)]
    pub date: Option<i64>,
    pub timeline: Option<serde_json::Value>,
    #[serde(with = "common::serde_zuid::opt", default)]
    pub place_id: Option<i64>,
    #[serde(with = "common::serde_zuid::opt", default)]
    pub subject_id: Option<i64>,
    #[serde(with = "common::serde_zuid::opt_seq", default)]
    pub source: Option<Vec<i64>>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct UpdateExchangeEventRequest {
    pub code: Option<String>,
    pub name: Option<String>,
    #[serde(with = "common::serde_zuid::opt", default)]
    pub date: Option<i64>,
    pub timeline: Option<serde_json::Value>,
    #[serde(with = "common::serde_zuid::opt", default)]
    pub place_id: Option<i64>,
    #[serde(with = "common::serde_zuid::opt", default)]
    pub subject_id: Option<i64>,
    #[serde(with = "common::serde_zuid::opt_seq", default)]
    pub source: Option<Vec<i64>>,
}

/// ExchangePlace → isahl.zc_id_place
#[derive(Debug, Clone, Serialize, Deserialize, FromRow)]
pub struct ExchangePlace {
    #[serde(with = "common::serde_zuid")]
    pub id: i64,
    pub code: Option<String>,
    pub name: Option<String>,
    #[sqlx(rename = "parentId")]
    #[serde(with = "common::serde_zuid::opt", default)]
    pub parent_id: Option<i64>,
    #[sqlx(rename = "timezoneId")]
    #[serde(with = "common::serde_zuid::opt", default)]
    pub timezone_id: Option<i64>,
}

impl Identifiable for ExchangePlace {
    fn id(&self) -> i64 {
        self.id
    }
}

impl AliothDbEntity for ExchangePlace {
    fn table_name() -> &'static str {
        r#"isahl.zc_id_place"#
    }
    const SELECT_FIELDS: &'static str =
        r#"id, code, notice AS name, fk_parent AS "parentId", ck_timezone AS "timezoneId""#;
    const SEARCH_COLUMNS: &'static [&'static str] = &["notice", "code"];
    const ENTITY_NAME: &'static str = "exchange_place";
    /// 通用写径 NGAC 资源类型（注册面复数名，与 `ResourceTypeDef`/seed 一致；
    /// 显式声明后 `crud::handler` 不再追加 `s`）。
    const NGAC_RESOURCE_TYPE: &'static str = "exchange_places";
    /// 联训想定模拟行（`C4D-` code 前缀）同表混入 ⇒ 通用清单/单条读径静态排除（Task 2.8）。
    const ROW_FILTER: &'static str = r#"(code IS NULL OR code NOT LIKE 'C4D-%')"#;
    const SOFT_DELETE: bool = true;
    const DK_SCENE: Option<&'static str> = Some("TX");
    const DK_FACTOR: Option<&'static str> = Some("PFB");
    const DK_FUNCTION: Option<&'static str> = Some("↓_FH");
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct CreateExchangePlaceRequest {
    pub code: Option<String>,
    pub name: Option<String>,
    #[serde(with = "common::serde_zuid::opt", default)]
    pub parent_id: Option<i64>,
    #[serde(with = "common::serde_zuid::opt", default)]
    pub timezone_id: Option<i64>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct UpdateExchangePlaceRequest {
    pub code: Option<String>,
    pub name: Option<String>,
    #[serde(with = "common::serde_zuid::opt", default)]
    pub parent_id: Option<i64>,
    #[serde(with = "common::serde_zuid::opt", default)]
    pub timezone_id: Option<i64>,
}
