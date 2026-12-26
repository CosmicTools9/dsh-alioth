//! 效期策略/扫描通用 DTO。
//!
//! 库存事实仍是实现·实例；效期策略是库存参数，扫描结果是告警事件输入。

use chrono::{DateTime, Utc};
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExpiryPolicyRequest {
    pub threshold_days: i64,
    #[serde(default)]
    pub threshold_percent: Option<Decimal>,
}

#[derive(Debug, Clone, Serialize, sqlx::FromRow)]
#[serde(rename_all = "camelCase")]
pub struct ExpiryPolicyRow {
    #[serde(with = "common::serde_zuid")]
    pub material_id: i64,
    pub threshold_days: i32,
    pub threshold_percent: Decimal,
    pub updated_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ExpiryScanResult {
    pub emitted: u64,
    pub skipped: u64,
}
