//! causal-analysis 领域层 — 因果图派生（读侧计算，零写入）
//!
//! 边 = `zc_id_event_rr_reason`（ref_left→ref_right）+ `qk_period` 权重；
//! 证据 = `zc_id_operation_rr_event` 对端点事件的触达计数。
//! 置信度 = **派生 DTO 属性**（规约口径，无新列）：
//! `confidence = min(1, base × (1 + evidence_count) / 2)`，
//! 其中 `base = qk_period > 0 ? qk_period / 100 : 0.5`，`evidence_count` = 边两端事件的
//! 作业触达计数均值（周期权重与证据支持各半，可解释）。

use std::collections::{BTreeSet, HashMap, HashSet};

use chrono::{DateTime, Utc};
use common::AliothError;
use rust_decimal::prelude::ToPrimitive;
use serde::Serialize;
use sqlx::PgPool;

use crate::models::{
    AmountRow, CausalEvidenceRow, CausalLinkRow, DeriveEventRow, EventLabelRow, PlaceLabelRow,
};
use crate::repositories::{
    amount_marks, causal_evidence_rows, causal_link_rows, derive_event_rows, event_label_rows,
    place_label_rows,
};
use common::visibility::RlsPredicate;

/// Canonical 交易行谓词（单一来源 = `alioth_service_exchange_spacetime::services` 的 re-export，
/// 再上溯 `alioth_service_exchange_ingest::canonical_fact`；本 crate 不保留文本副本）。
///
/// 因果图 enrich 与推导事件集 MUST 在 SQL 限制与评分前应用本谓词 + 既有 RLS 谓词。
pub use alioth_service_exchange_spacetime::services::CANONICAL_EXCHANGE_ROW_FILTER;

/// 因果图节点（id 以 string 承载——ID 精度面；label/placeId/placeLabel 为上游语义 enrich，缺行缺省）
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CausalNodeDto {
    #[serde(with = "common::serde_zuid")]
    pub id: i64,
    pub degree: usize,
    #[serde(default)]
    pub label: Option<String>,
    #[serde(
        with = "common::serde_zuid::opt",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub place_id: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub place_label: Option<String>,
}

/// 因果图边（confidence 为派生属性，0..=1）
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CausalEdgeDto {
    #[serde(with = "common::serde_zuid")]
    pub link_id: i64,
    #[serde(with = "common::serde_zuid")]
    pub source: i64,
    #[serde(with = "common::serde_zuid")]
    pub target: i64,
    pub confidence: f64,
    pub period: Option<i64>,
    pub evidence_count: f64,
}

/// 因果图 DTO
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CausalGraphDto {
    pub nodes: Vec<CausalNodeDto>,
    pub edges: Vec<CausalEdgeDto>,
}

/// 派生置信度（纯函数）：周期权重与证据支持各半。
pub fn derive_confidence(period: Option<i64>, evidence_count: f64) -> f64 {
    let base = match period {
        Some(p) if p > 0 => (p.min(100)) as f64 / 100.0,
        _ => 0.5,
    };
    (base * (1.0 + evidence_count) / 2.0).min(1.0)
}

/// 事件贴标映射（事件 id → (notice, fk_place)）。
pub type EventLabelMap = HashMap<i64, (Option<String>, Option<i64>)>;

/// 场所贴标映射（场所 id → notice）。
pub type PlaceLabelMap = HashMap<i64, Option<String>>;

/// 标签映射（事件 id → (notice, fk_place)；场所 id → notice）——显示解析单源，
/// `build_graph` 与候选推导共用同一份贴标逻辑。
fn label_maps(
    events: Vec<EventLabelRow>,
    places: Vec<PlaceLabelRow>,
) -> (EventLabelMap, PlaceLabelMap) {
    let event_map: EventLabelMap = events.into_iter().map(|(id, n, p)| (id, (n, p))).collect();
    let place_map: PlaceLabelMap = places.into_iter().collect();
    (event_map, place_map)
}

/// 节点语义 enrich（纯函数）：事件 notice/fk_place + 场所 notice 贴到节点；缺行保持缺省。
pub fn apply_node_labels(
    graph: &mut CausalGraphDto,
    events: Vec<EventLabelRow>,
    places: Vec<PlaceLabelRow>,
) {
    let (event_map, place_map) = label_maps(events, places);
    for node in &mut graph.nodes {
        if let Some((notice, fk_place)) = event_map.get(&node.id) {
            node.label = notice.clone();
            if let Some(place_id) = fk_place {
                node.place_id = Some(*place_id);
                node.place_label = place_map.get(place_id).cloned().flatten();
            }
        }
    }
}

/// 纯装配：由 link 行 + evidence 行派生图（端点缺失的边不计入）。
pub fn build_graph(links: Vec<CausalLinkRow>, evidence: Vec<CausalEvidenceRow>) -> CausalGraphDto {
    // 事件 → 作业触达计数（evidence.ref_right = 事件端）
    let mut touches: HashMap<i64, f64> = HashMap::new();
    for (ref_left, ref_right) in evidence {
        if ref_left.is_some() {
            if let Some(ev) = ref_right {
                *touches.entry(ev).or_insert(0.0) += 1.0;
            }
        }
    }
    let mut degrees: HashMap<i64, usize> = HashMap::new();
    let mut edges = Vec::new();
    for (link_id, cause, effect, period) in links {
        let (Some(source), Some(target)) = (cause, effect) else {
            continue;
        };
        let evidence_count = (touches.get(&source).copied().unwrap_or(0.0)
            + touches.get(&target).copied().unwrap_or(0.0))
            / 2.0;
        *degrees.entry(source).or_insert(0) += 1;
        *degrees.entry(target).or_insert(0) += 1;
        edges.push(CausalEdgeDto {
            link_id,
            source,
            target,
            confidence: derive_confidence(period, evidence_count),
            period,
            evidence_count,
        });
    }
    let mut nodes: Vec<CausalNodeDto> = degrees
        .into_iter()
        .map(|(id, degree)| CausalNodeDto {
            id,
            degree,
            label: None,
            place_id: None,
            place_label: None,
        })
        .collect();
    nodes.sort_by_key(|n| n.id);
    CausalGraphDto { nodes, edges }
}

/// 因果图入口（读侧，无写径；节点语义 enrich 读 zc_id_event/zc_id_place 兑现 spacetime 声明依赖）。
///
/// 可见性（change `add-cta-visibility-aware-reads`；`fix-cta-architecture-deepening` Q6/Q4）：
/// - link 行受 `causal_links` 行级可见性过滤，且**过滤在 SQL 内下推**（`causal_link_rows` 收
///   谓词：Empty 零行短路、In `id = ANY`）⇒ 装配与评分只见可见边；
/// - enrich 的 event/place 标签行同口径（Q4：不可见行无 label，退回 id）。
pub async fn causal_graph(
    pool: &PgPool,
    link_pred: &RlsPredicate,
    event_pred: &RlsPredicate,
    place_pred: &RlsPredicate,
) -> Result<CausalGraphDto, AliothError> {
    common::telemetry::trace_span!("causal_analysis::causal_graph", {
        let links = causal_link_rows(pool, link_pred).await?;
        let evidence = causal_evidence_rows(pool).await?;
        let mut graph = build_graph(links, evidence);
        let node_ids: Vec<i64> = graph.nodes.iter().map(|n| n.id).collect();
        if !node_ids.is_empty() {
            let events = event_label_rows(pool, &node_ids).await?;
            let events = common::visibility::retain_visible(events, event_pred, |(id, _, _)| *id);
            let place_ids: Vec<i64> = events.iter().filter_map(|(_, _, p)| *p).collect();
            let places = if place_ids.is_empty() {
                Vec::new()
            } else {
                place_label_rows(pool, &place_ids).await?
            };
            let places = common::visibility::retain_visible(places, place_pred, |(id, _)| *id);
            apply_node_labels(&mut graph, events, places);
        }
        Ok(graph)
    })
}

// ── 候选因果边推导（透明规则 v1）────────────────────────────────────────────
//
// 判据（逐项可陈述，权重为 v1 经验值——调参不涉 schema）：
//   1. 时序在先（0.4）：A 的最后时间戳 < B 的最早时间戳（`timeline[*].at`，RFC3339）；
//   2. 同地点（0.3）：`fk_place` 相同且非空；
//   3. 金额分拆拟合（0.3）：`max b/a`，a∈A.amounts、b∈B.amounts 且 `0 < b <= a`
//      （B 是 A 的部分转出——分拆/回流嫌疑强度；b > a 记 0）：**命中即计满 0.3**，
//      `b/a` 仅作为 reasons 强度披露。
// `confidence = 0.4×时序 + 0.3×同地 + 0.3×金额拟合`（三分支全命中 = 1.0；6 位小数规整，
// 避免二进制尾差污染契约值）。
// **推导器零写入**：候选假设的接受仍走既有 `POST /causal-links`（人工确认制）。

/// 时序在先权重
pub const W_TEMPORAL: f64 = 0.4;
/// 同地点权重
pub const W_SAME_PLACE: f64 = 0.3;
/// 金额分拆拟合权重
pub const W_AMOUNT_FIT: f64 = 0.3;
/// 默认候选阈值（`min_confidence` 缺省值）
pub const DEFAULT_MIN_CONFIDENCE: f64 = 0.5;
/// 默认候选上限（`limit` 缺省值）
pub const DEFAULT_DERIVE_LIMIT: usize = 50;
/// 候选上限的硬上限（查询参数 clamp；候选是全配对照的二次筛，超此不承诺响应时延）
pub const MAX_DERIVE_LIMIT: usize = 500;
/// 事件集截断上限（`ORDER BY id DESC LIMIT`）——推导全配对照，演示/单机规模足够
pub const MAX_DERIVE_EVENTS: i64 = 500;

/// 推导候选边（confidence 为 0..=1 派生值，reasons 逐项可陈述）
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CausalCandidateDto {
    #[serde(with = "common::serde_zuid")]
    pub source: i64,
    #[serde(with = "common::serde_zuid")]
    pub target: i64,
    pub confidence: f64,
    pub reasons: Vec<String>,
}

/// 推导候选节点（label/placeId/placeLabel 为上游语义 enrich，缺行缺省）
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CausalCandidateNodeDto {
    #[serde(with = "common::serde_zuid")]
    pub id: i64,
    #[serde(default)]
    pub label: Option<String>,
    #[serde(
        with = "common::serde_zuid::opt",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub place_id: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub place_label: Option<String>,
}

/// 候选推导响应（`skippedUndated` 披露无时间戳事件数；`eventCount` 为参与推导的事件总数）
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CausalDerivationDto {
    pub nodes: Vec<CausalCandidateNodeDto>,
    pub candidates: Vec<CausalCandidateDto>,
    pub skipped_undated: usize,
    pub event_count: usize,
}

/// 推导规则卡（`derive_rules` 目录项）——`code` 与候选 `reasons` token 前缀一致
/// （`temporal` / `same-place` / `amount-fit`），前端互链按此前缀匹配。
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DeriveRuleDto {
    pub code: &'static str,
    pub name: &'static str,
    pub condition: &'static str,
    pub weight: f64,
    pub enabled: bool,
}

/// 推导阈值披露（`derive_rules` 附带；前端阈值控件初值/上限依据）
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DeriveThresholdsDto {
    pub min_confidence: f64,
    pub default_limit: usize,
    pub max_limit: usize,
    pub max_events: i64,
}

/// 规则目录响应（单源 = 本模块常量；零 DB 读）
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DeriveRulesDto {
    pub rules: Vec<DeriveRuleDto>,
    pub thresholds: DeriveThresholdsDto,
}

/// 推导规则目录（纯函数）：规则元数据只从既有推导常量组装——目录是代码的投影，
/// 不引入第二真相源（OpenBKN「知识即代码」对标，change `add-cta-derive-rule-catalog`）。
/// `enabled` 为编译期常量，UI 侧渲染为徽标而非可交互开关（禁止造假按钮）。
pub fn derive_rules() -> DeriveRulesDto {
    DeriveRulesDto {
        rules: vec![
            DeriveRuleDto {
                code: "temporal",
                name: "时序在先",
                condition: "A 的最后时间戳早于 B 的最早时间戳（A→B 时间上可先后）",
                weight: W_TEMPORAL,
                enabled: true,
            },
            DeriveRuleDto {
                code: "same-place",
                name: "同地点",
                condition: "A 与 B 持有相同的非空 fk_place（同一交换场所）",
                weight: W_SAME_PLACE,
                enabled: true,
            },
            DeriveRuleDto {
                code: "amount-fit",
                name: "金额分拆拟合",
                condition: "存在 b/a（a>0 且 0<b≤a）即计满权重；b/a 比值仅作强度披露",
                weight: W_AMOUNT_FIT,
                enabled: true,
            },
        ],
        thresholds: DeriveThresholdsDto {
            min_confidence: DEFAULT_MIN_CONFIDENCE,
            default_limit: DEFAULT_DERIVE_LIMIT,
            max_limit: MAX_DERIVE_LIMIT,
            max_events: MAX_DERIVE_EVENTS,
        },
    }
}

/// 已解析（有可解析时间戳的）事件——推导最小单元。
#[derive(Debug, Clone)]
pub struct DatedEvent {
    pub id: i64,
    pub place_id: Option<i64>,
    pub first_at: DateTime<Utc>,
    pub last_at: DateTime<Utc>,
    pub amounts: Vec<f64>,
}

/// `timeline` jsonb 条目容器：数组 ⇒ 其对象元素；单个对象 ⇒ 单条目；其它 ⇒ 空。
/// （token 条目的 ISO 时间戳与金额引用都是标量字段，故非对象条目无信息。）
fn timeline_entries(
    timeline: &serde_json::Value,
) -> Vec<&serde_json::Map<String, serde_json::Value>> {
    match timeline {
        serde_json::Value::Array(items) => items.iter().filter_map(|v| v.as_object()).collect(),
        serde_json::Value::Object(obj) => vec![obj],
        _ => Vec::new(),
    }
}

/// 条目时间戳：`at` 字符串按 RFC3339 解析（缺键/非字符串/格式非法 ⇒ None）。
fn entry_at(entry: &serde_json::Map<String, serde_json::Value>) -> Option<DateTime<Utc>> {
    let raw = entry.get("at")?.as_str()?;
    DateTime::parse_from_rfc3339(raw)
        .ok()
        .map(|dt| dt.with_timezone(&Utc))
}

/// 条目金额 id：`amountId` 以 string 承载（ID 精度面）；未走 DTO 规范化的原始数字兜底。
fn entry_amount_id(entry: &serde_json::Map<String, serde_json::Value>) -> Option<i64> {
    match entry.get("amountId")? {
        serde_json::Value::String(s) => s.parse::<i64>().ok(),
        serde_json::Value::Number(n) => n.as_i64(),
        _ => None,
    }
}

/// 事件行 → `DatedEvent`：无任何可解析时间戳 ⇒ None（该事件不参与推导）。
fn parse_dated_event(row: DeriveEventRow, amount_map: &HashMap<i64, f64>) -> Option<DatedEvent> {
    let (id, _notice, place_id, timeline) = row;
    let entries = timeline_entries(timeline.as_ref()?);
    let mut times: Vec<DateTime<Utc>> = entries.iter().filter_map(|e| entry_at(e)).collect();
    if times.is_empty() {
        return None;
    }
    times.sort_unstable();
    let amounts: Vec<f64> = entries
        .iter()
        .filter_map(|e| entry_amount_id(e))
        .filter_map(|aid| amount_map.get(&aid).copied())
        .collect();
    Some(DatedEvent {
        id,
        place_id,
        first_at: times[0],
        last_at: times[times.len() - 1],
        amounts,
    })
}

/// 事件行集 → 金额引用 id（去重升序；空集 ⇒ 不发起批量查询）。
pub fn collect_amount_ids(events: &[DeriveEventRow]) -> Vec<i64> {
    let mut ids: BTreeSet<i64> = BTreeSet::new();
    for (_, _, _, timeline) in events {
        let Some(timeline) = timeline.as_ref() else {
            continue;
        };
        for entry in timeline_entries(timeline) {
            if let Some(aid) = entry_amount_id(entry) {
                ids.insert(aid);
            }
        }
    }
    ids.into_iter().collect()
}

/// 金额分拆拟合（纯函数）：`max b/a`（a>0、0<b<=a）；无命中 ⇒ 0。
fn amount_split_fit(a: &[f64], b: &[f64]) -> f64 {
    let mut best = 0.0_f64;
    for &x in a {
        if x <= 0.0 {
            continue;
        }
        for &y in b {
            if y <= 0.0 || y > x {
                continue;
            }
            best = best.max(y / x);
        }
    }
    best.min(1.0)
}

/// 单对评分（纯函数）：返回（置信度, reasons）。权重逐项累加后 6 位小数规整并截顶 1.0。
fn score_pair(a: &DatedEvent, b: &DatedEvent) -> (f64, Vec<String>) {
    let mut score = 0.0_f64;
    let mut reasons = Vec::new();
    if a.last_at < b.first_at {
        score += W_TEMPORAL;
        reasons.push("temporal".to_string());
    }
    if a.place_id.is_some() && a.place_id == b.place_id {
        score += W_SAME_PLACE;
        reasons.push("same-place".to_string());
    }
    let fit = amount_split_fit(&a.amounts, &b.amounts);
    if fit > 0.0 {
        // 命中即计满权重：`fit = b/a` 是分拆强度**披露**（reasons），不缩放 0.3 权重
        // —— delta 场景要求三分支全命中时 confidence = 1.0。
        score += W_AMOUNT_FIT;
        reasons.push(format!("amount-fit {fit:.2}"));
    }
    let confidence = ((score * 1_000_000.0).round() / 1_000_000.0).clamp(0.0, 1.0);
    (confidence, reasons)
}

/// 候选推导（纯函数）：时序/同地/金额拟合加权 + 已有边排除 + 无时间戳事件计数；
/// 输出按 confidence DESC、source ASC、target ASC 排序后截断至 `limit`。
pub fn derive_candidates(
    events: Vec<DeriveEventRow>,
    amounts: Vec<AmountRow>,
    existing_edges: Vec<(Option<i64>, Option<i64>)>,
    min_confidence: f64,
    limit: usize,
) -> CausalDerivationDto {
    let event_count = events.len();
    let amount_map: HashMap<i64, f64> = amounts
        .into_iter()
        .filter_map(|(id, mark)| mark.and_then(|m| m.to_f64()).map(|m| (id, m)))
        .collect();
    let existing: HashSet<(i64, i64)> = existing_edges
        .into_iter()
        .filter_map(|(left, right)| match (left, right) {
            (Some(l), Some(r)) => Some((l, r)),
            _ => None,
        })
        .collect();
    let mut skipped_undated = 0_usize;
    let dated: Vec<DatedEvent> = events
        .into_iter()
        .filter_map(|row| match parse_dated_event(row, &amount_map) {
            Some(ev) => Some(ev),
            None => {
                skipped_undated += 1;
                None
            }
        })
        .collect();
    let mut candidates: Vec<CausalCandidateDto> = Vec::new();
    for a in &dated {
        for b in &dated {
            if a.id == b.id || existing.contains(&(a.id, b.id)) {
                continue;
            }
            let (confidence, reasons) = score_pair(a, b);
            // 阈值含边界（相等即保留）；1e-9 容差吸收 6 位小数规整后的浮点表示误差。
            if confidence + 1e-9 < min_confidence {
                continue;
            }
            candidates.push(CausalCandidateDto {
                source: a.id,
                target: b.id,
                confidence,
                reasons,
            });
        }
    }
    candidates.sort_by(|x, y| {
        y.confidence
            .partial_cmp(&x.confidence)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then(x.source.cmp(&y.source))
            .then(x.target.cmp(&y.target))
    });
    candidates.truncate(limit);
    let node_ids: BTreeSet<i64> = candidates
        .iter()
        .flat_map(|c| [c.source, c.target])
        .collect();
    let nodes = node_ids
        .into_iter()
        .map(|id| CausalCandidateNodeDto {
            id,
            label: None,
            place_id: None,
            place_label: None,
        })
        .collect();
    CausalDerivationDto {
        nodes,
        candidates,
        skipped_undated,
        event_count,
    }
}

/// 候选节点语义 enrich（纯函数）：与 `apply_node_labels` 共用贴标映射，缺行保持缺省。
pub fn apply_candidate_labels(
    nodes: &mut [CausalCandidateNodeDto],
    events: Vec<EventLabelRow>,
    places: Vec<PlaceLabelRow>,
) {
    let (event_map, place_map) = label_maps(events, places);
    for node in nodes.iter_mut() {
        if let Some((notice, fk_place)) = event_map.get(&node.id) {
            node.label = notice.clone();
            if let Some(place_id) = fk_place {
                node.place_id = Some(*place_id);
                node.place_label = place_map.get(place_id).cloned().flatten();
            }
        }
    }
}

/// 候选推导入口（读侧，零写入）：事件集截断 → 金额批量取 → 已有边 → 纯推导 → 节点贴标。
///
/// 可见性（change `add-cta-visibility-aware-reads`；grilling Q5/Q4）：
/// - 事件集按 `exchange_events` 行级过滤（SQL 下推，Empty 短路零行）；
/// - **已有边压制用全量 link 集（不过滤）**——排除「已存在」语义独立于查看者可见性（Q5）；
/// - enrich 标签行同口径（Q4）：event 标签随可见事件集天然一致，place 标签按 `exchange_places` 谓词保留。
pub async fn derive_causal_candidates(
    pool: &PgPool,
    min_confidence: f64,
    limit: usize,
    event_pred: &RlsPredicate,
    place_pred: &RlsPredicate,
    statement_pred: &RlsPredicate,
) -> Result<CausalDerivationDto, AliothError> {
    common::telemetry::trace_span!("causal_analysis::derive_candidates", {
        let events = derive_event_rows(pool, MAX_DERIVE_EVENTS, event_pred, statement_pred).await?;
        let amount_ids = collect_amount_ids(&events);
        let amounts = if amount_ids.is_empty() {
            Vec::new()
        } else {
            amount_marks(pool, &amount_ids).await?
        };
        // Q5：压制集 = 全量已建假设（不可见的也压制——排除「已存在」独立于可见性）
        // ⇒ 显式 Unrestricted：MUST NOT 换成可见边集合。
        let existing_pairs: Vec<(Option<i64>, Option<i64>)> =
            causal_link_rows(pool, &RlsPredicate::Unrestricted)
                .await?
                .into_iter()
                .map(|(_, left, right, _)| (left, right))
                .collect();
        let mut dto = derive_candidates(events, amounts, existing_pairs, min_confidence, limit);
        let node_ids: Vec<i64> = dto.nodes.iter().map(|n| n.id).collect();
        if !node_ids.is_empty() {
            let labels = event_label_rows(pool, &node_ids).await?;
            let place_ids: Vec<i64> = labels.iter().filter_map(|(_, _, p)| *p).collect();
            let places = if place_ids.is_empty() {
                Vec::new()
            } else {
                place_label_rows(pool, &place_ids).await?
            };
            let places = common::visibility::retain_visible(places, place_pred, |(id, _)| *id);
            apply_candidate_labels(&mut dto.nodes, labels, places);
        }
        Ok(dto)
    })
}

// ── 事件级来源回跳（Task 5；因果图面「接通来源回跳」）────────────────────────
//
// 单源 = `alioth_service_exchange_spacetime::transaction_chain::provenance_for_facts`
// （SourceArtifact → ContentFragment → ExtractionRun → MappingDecision → ExchangeFact
// 逐跳只经调用者可见行解析；任一跳不可见 ⇒ 与「该跳不存在」同形 `incomplete`，
// 隐藏候选/片段缺失不得泄露不可见关系）。dep 方向 causal → spacetime 为既有声明依赖。

pub use alioth_service_exchange_spacetime::transaction_chain::FactProvenance;

/// 图面事件（事实节点）的来源回跳（只读；零写入）。
///
/// `preds` 三态：`None` = 无约束（admin/bootstrap），`Some(ids)` = 仅集合内（空集 = 全隐藏）。
pub async fn fact_provenance(
    pool: &PgPool,
    fact_ids: &[i64],
    event_visible: Option<&[i64]>,
    candidate_visible: Option<&[i64]>,
    fragment_visible: Option<&[i64]>,
    run_visible: Option<&[i64]>,
    artifact_visible: Option<&[i64]>,
) -> Result<Vec<FactProvenance>, AliothError> {
    common::telemetry::trace_span!("causal_analysis::fact_provenance", {
        alioth_service_exchange_spacetime::transaction_chain::provenance_for_facts(
            pool,
            fact_ids,
            event_visible,
            candidate_visible,
            fragment_visible,
            run_visible,
            artifact_visible,
        )
        .await
    })
}
