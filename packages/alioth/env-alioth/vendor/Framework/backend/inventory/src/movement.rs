//! 库存移动/批次查询通用 DTO。
//!
//! 与 `position` 的通用写径配套；namespace 壳只负责货/储元引用解析与 HTTP 装配。

use chrono::{DateTime, NaiveDate, Utc};
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LotInput {
    #[serde(with = "common::serde_zuid::opt", default)]
    pub batch_id: Option<i64>,
    #[serde(default)]
    pub batch_no: Option<String>,
    #[serde(default)]
    pub production_date: Option<NaiveDate>,
    #[serde(default)]
    pub expiry_date: Option<NaiveDate>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MovementRequest {
    pub voucher_code: String,
    #[serde(with = "common::serde_zuid")]
    pub material_id: i64,
    pub place_kind: String,
    #[serde(with = "common::serde_zuid::opt", default)]
    pub place_id: Option<i64>,
    pub qty: Decimal,
    #[serde(default)]
    pub lot: LotInput,
    #[serde(default)]
    pub source_type: Option<String>,
    #[serde(default)]
    pub unit_pricing: Option<i64>,
    #[serde(with = "common::serde_zuid::opt", default)]
    pub owner_subject_id: Option<i64>,
    #[serde(default)]
    pub source_doc: Option<String>,
    #[serde(with = "common::serde_zuid::opt", default)]
    pub reservation_id: Option<i64>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MoveRequest {
    pub voucher_code: String,
    #[serde(with = "common::serde_zuid")]
    pub material_id: i64,
    pub from_kind: String,
    #[serde(with = "common::serde_zuid::opt", default)]
    pub from_id: Option<i64>,
    pub to_kind: String,
    #[serde(with = "common::serde_zuid::opt", default)]
    pub to_id: Option<i64>,
    pub qty: Decimal,
    pub lot: LotInput,
    #[serde(default)]
    pub unit_pricing: Option<i64>,
    #[serde(default)]
    pub source_doc: Option<String>,
}

#[derive(Debug, Clone, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct LotQuery {
    #[serde(with = "common::serde_zuid::opt", default)]
    pub material_id: Option<i64>,
    #[serde(with = "common::serde_zuid::opt", default)]
    pub place_id: Option<i64>,
    #[serde(with = "common::serde_zuid::opt", default)]
    pub batch_id: Option<i64>,
    #[serde(default)]
    pub include_zero: bool,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LotFilterQuery {
    #[serde(flatten)]
    pub query: LotQuery,
    #[serde(with = "common::serde_zuid::opt", default)]
    pub warehouse_id: Option<i64>,
    #[serde(default)]
    pub expiry_from: Option<NaiveDate>,
    #[serde(default)]
    pub expiry_to: Option<NaiveDate>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct InventoryApplied {
    #[serde(with = "common::serde_zuid::opt")]
    pub voucher_id: Option<i64>,
    pub created: bool,
    pub balances: Vec<Decimal>,
}

#[derive(Debug, Clone, Serialize, sqlx::FromRow)]
#[serde(rename_all = "camelCase")]
pub struct LotBalanceRow {
    #[serde(with = "common::serde_zuid")]
    pub material_id: i64,
    #[serde(with = "common::serde_zuid::opt")]
    pub place_id: Option<i64>,
    #[serde(with = "common::serde_zuid")]
    pub batch_id: i64,
    pub batch_no: Option<String>,
    pub qty: Decimal,
    pub reserved_qty: Decimal,
    pub available_qty: Decimal,
    pub production_date: Option<DateTime<Utc>>,
    pub expiry_date: Option<DateTime<Utc>>,
    pub batch_created_at: Option<DateTime<Utc>>,
    pub expired: bool,
}
