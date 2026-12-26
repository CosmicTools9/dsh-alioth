//! exchange-spacetime 领域层 — 时空序还原（读侧计算，零写入）
//!
//! 时间锚 `qk_date` / 空间锚 `fk_place`（声明面同 `service.json#ontology`）：
//! 以 place 为锚、事件按 `qk_date` 升序挂载；无锚事件单列 `unplaced`。

use common::AliothError;
use serde::Serialize;
use sqlx::PgPool;

use crate::models::TimelineEventRow;
use crate::repositories::{timeline_event_rows, timeline_place_rows};
use common::visibility::RlsPredicate;

/// Canonical 交易行谓词（单一来源 = `alioth_service_exchange_ingest::canonical_fact`；
/// 本 crate 只 re-export，供 causal 等下游以本服务为入口消费同一常量/宏）。
///
/// 时空序/计算读径 MUST 在 SQL 限制与装配前应用本谓词 + 既有 RLS 谓词；
/// 不可见或非正式交易行既不入 `places[*].events`，也不入 `unplaced`。
pub use alioth_service_exchange_ingest::canonical_fact::CANONICAL_EXCHANGE_ROW_FILTER;
/// 宏形态：供跨 crate 静态 SQL 以 `concat!` 内联（文本单源，零运行期拼接）。
pub use alioth_service_exchange_ingest::{
    canonical_exchange_row_filter, canonical_statement_row_filter,
};

/// 时间线上的单条事件（id 以 string 承载——ID 精度面）
#[derive(Debug, Serialize)]
pub struct TimelineEventDto {
    #[serde(with = "common::serde_zuid")]
    pub id: i64,
    pub code: Option<String>,
    pub name: Option<String>,
    pub date: Option<i64>,
    pub timeline: Option<serde_json::Value>,
}

/// 空间锚及其时序事件集
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PlaceTimelineDto {
    #[serde(with = "common::serde_zuid")]
    pub place_id: i64,
    pub code: Option<String>,
    pub name: Option<String>,
    pub events: Vec<TimelineEventDto>,
}

/// 时空序还原结果
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SpacetimeTimelineDto {
    pub places: Vec<PlaceTimelineDto>,
    pub unplaced: Vec<TimelineEventDto>,
}

/// 纯装配：places 为锚、事件按 date 升序挂载（None date 排段尾，稳定排序）。
pub fn assemble_timeline(
    places: Vec<(i64, Option<String>, Option<String>)>,
    events: Vec<TimelineEventRow>,
) -> SpacetimeTimelineDto {
    let mut placed: std::collections::HashMap<i64, Vec<TimelineEventDto>> =
        std::collections::HashMap::new();
    let mut unplaced = Vec::new();
    for (id, code, name, date, place_id, timeline) in events {
        let dto = TimelineEventDto {
            id,
            code,
            name,
            date,
            timeline,
        };
        match place_id {
            Some(pid) => placed.entry(pid).or_default().push(dto),
            None => unplaced.push(dto),
        }
    }
    for bucket in placed.values_mut() {
        // 无日期事件排段尾（None 视作 i64::MAX），同日期按 id 稳定排序
        bucket.sort_by_key(|e| (e.date.unwrap_or(i64::MAX), e.id));
    }
    unplaced.sort_by_key(|e| (e.date.unwrap_or(i64::MAX), e.id));
    let places = places
        .into_iter()
        .map(|(place_id, code, name)| PlaceTimelineDto {
            place_id,
            code,
            name,
            events: placed.remove(&place_id).unwrap_or_default(),
        })
        .collect();
    SpacetimeTimelineDto { places, unplaced }
}

/// 时空序还原入口（读侧，无写径）。
///
/// 行级可见性（change `add-cta-visibility-aware-reads`；Q4 同口径）：
/// 场所锚行按 `exchange_places`、事件行按 `exchange_events` 谓词过滤后装配。
pub async fn spacetime_timeline(
    pool: &PgPool,
    place_pred: &RlsPredicate,
    event_pred: &RlsPredicate,
    statement_pred: &RlsPredicate,
) -> Result<SpacetimeTimelineDto, AliothError> {
    common::telemetry::trace_span!("exchange_spacetime::spacetime_timeline", {
        let places = timeline_place_rows(pool, place_pred).await?;
        let events = timeline_event_rows(pool, event_pred, statement_pred).await?;
        Ok(assemble_timeline(places, events))
    })
}
