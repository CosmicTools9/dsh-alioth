//! 预占（reservation）通用语义与 DTO。
//!
//! 语义单源（2026-11-22 用户裁定）：
//! - **库存事实 = 凭证 + 盘点（实现·实例 `↓_`）**：可核对的时空切片数量，只由库存写径产生。
//! - **预占 = 设计·实例（`↑_`）**：对可用库存的意图/计划，不改变库存事实；
//!   可用量 = 事实数量 − 活跃预占。
//! - 预占的物理载体由 namespace 壳决定（当前 IPSA = `zc_id_lifecycle_r_lock-status`
//!   + `zc_id_stus-lock`）；本模块只持有跨 namespace 稳定的语义、DTO 与地点解析。

use chrono::{DateTime, Utc};
use common::error::AliothError;
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};

use crate::position::PlaceRef;

/// 预占行的 `dk_function` 目标象限：设计·实例。
pub const RESERVATION_DK_FUNCTION: &str = "↑_";

/// 库存事实（凭证/盘点）的 `dk_function` 目标象限：实现·实例。
pub const INVENTORY_FACT_DK_FUNCTION: &str = "↓_";

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReservationRequest {
    pub voucher_code: String,
    #[serde(with = "common::serde_zuid")]
    pub material_id: i64,
    pub place_kind: String,
    #[serde(with = "common::serde_zuid::opt", default)]
    pub place_id: Option<i64>,
    #[serde(with = "common::serde_zuid")]
    pub batch_id: i64,
    pub qty: Decimal,
    #[serde(default)]
    pub source_doc: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ConsumeRequest {
    pub qty: Option<Decimal>,
}

#[derive(Debug, Clone, Serialize, sqlx::FromRow)]
#[serde(rename_all = "camelCase")]
pub struct ReservationRow {
    #[serde(with = "common::serde_zuid")]
    pub id: i64,
    pub voucher_code: String,
    #[serde(with = "common::serde_zuid")]
    pub material_id: i64,
    #[serde(with = "common::serde_zuid::opt")]
    pub place_id: Option<i64>,
    pub place_kind: String,
    #[serde(with = "common::serde_zuid")]
    pub batch_id: i64,
    pub qty: Decimal,
    pub status: String,
    pub source_doc: Option<String>,
    pub created_at: DateTime<Utc>,
}

pub fn parse_place(kind: &str, id: Option<i64>) -> Result<PlaceRef, AliothError> {
    match kind {
        "bin" => id
            .map(PlaceRef::Bin)
            .ok_or_else(|| AliothError::BadRequest("placeId is required for bin".into())),
        "container" => id
            .map(PlaceRef::Container)
            .ok_or_else(|| AliothError::BadRequest("placeId is required for container".into())),
        "unassigned" => Ok(PlaceRef::Unassigned),
        other => Err(AliothError::BadRequest(format!(
            "unknown placeKind: {other}"
        ))),
    }
}

pub fn place_kind_str(place: PlaceRef) -> &'static str {
    match place {
        PlaceRef::Bin(_) => "bin",
        PlaceRef::Container(_) => "container",
        PlaceRef::Unassigned => "unassigned",
    }
}
