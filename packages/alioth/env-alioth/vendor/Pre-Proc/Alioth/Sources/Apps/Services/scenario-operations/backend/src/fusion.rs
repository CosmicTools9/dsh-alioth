//! 多席位观测融合判读：分组 → 确定性冲突检测 → 共享 LLM 判读（可降级）→ 人工裁决留痕。
//!
//! 数据面只读既有 `isahl."zc_id_oper-observe_prj"`（`C4D-OBS%`）；人工裁决写既有
//! `isahl."zc_id_even-log"`（`C4D-DEC`，`kind=observation-fusion`）。不新增表/列。
//!
//! 冲突判定是确定性权威：LLM 的 `needsHuman` 只能扩大人工确认范围，不能抹除已测得的冲突。
//! LLM 未配置 ⇒ 规则判读仍返回并显式标注；调用/解析失败 ⇒ `llmError` 明视，不伪造判读。

use std::collections::{BTreeMap, BTreeSet};

use chrono::Utc;
use rust_decimal::prelude::ToPrimitive;
use serde::{Deserialize, Serialize};
use sqlx::PgPool;

use common::AliothError;

use crate::events::EventHub;
use crate::models::{Observation, CODE_DECISION};
use crate::repositories;

/// 同类型同单位量值的席位间相对差异容差（10%）。
pub const FUSION_VALUE_TOLERANCE: f64 = 0.1;
/// 融合读面的观测取数上限（最近 N 条；想定内）。
const MAX_FUSION_SOURCES: i64 = 200;
/// LLM 上下文预算：最多送几组、每组几条来源。
const MAX_LLM_GROUPS: usize = 8;
const MAX_LLM_SOURCES: usize = 8;
/// 送入 LLM 的文本截断（字符）。
const MAX_TEXT_CHARS: usize = 200;
/// 分组键长度上界（人工裁决载荷复用同一键）。
const MAX_GROUP_KEY_CHARS: usize = 160;

/// 观测中的单个量值（wire 形状 `{type, value, unit}`）。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct FusionQuantity {
    #[serde(rename = "type")]
    pub kind: String,
    pub value: f64,
    /// `zc_id_unit` code。
    pub unit: String,
}

/// 一条席位上报（融合来源）。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FusionSource {
    pub observation_id: String,
    pub name: String,
    pub code: Option<String>,
    /// 上报者（auth user id）；驾驶舱经席位名册映射为席位名。
    pub operator: Option<String>,
    pub observed_at: Option<String>,
    pub observed: Vec<FusionQuantity>,
    pub comments: Option<String>,
}

/// 冲突中的一个席位取值。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct FusionConflictValue {
    pub observation_id: String,
    pub operator: Option<String>,
    pub value: f64,
    pub unit: String,
}

/// 席位间量值冲突（同 `field` + `unit`）。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct FusionConflict {
    /// 量值类型（`detection` / `bda` / `delivery` …）。
    pub field: String,
    pub unit: String,
    pub values: Vec<FusionConflictValue>,
    /// 观测到的最大相对差异（0..1）。
    pub relative_delta: f64,
}

/// LLM / 规则判读。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FusionAnalysis {
    pub summary: String,
    pub interpretation: Option<String>,
    pub recommendation: Option<String>,
    /// 0..1；规则判读时为 null（不伪造置信度）。
    pub confidence: Option<f64>,
    /// 判读者标识：`llm/<model>` 或 `rule/v1`。
    pub analyzed_by: String,
}

/// 人工裁决（最近一次）。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FusionDecision {
    pub id: String,
    pub group_key: String,
    /// `confirm`（采纳某条上报）或 `hold`（标记待核）。
    pub action: String,
    pub chosen_observation_id: Option<String>,
    pub note: Option<String>,
    pub decided_at: Option<String>,
    pub decided_by: Option<String>,
}

/// 融合分组。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FusionGroup {
    /// 稳定分组键：`<scenario>|target:<id>` 等，人工裁决按它留痕。
    pub key: String,
    pub scenario_id: Option<String>,
    pub target_id: Option<String>,
    pub mission_id: Option<String>,
    /// 分组标签（目标/任务 id 或报表名；前端按名册解析可读名）。
    pub label: String,
    pub source_count: usize,
    /// 可区分的上报席位/来源数。
    pub seat_count: usize,
    pub latest_at: Option<String>,
    pub sources: Vec<FusionSource>,
    pub conflicts: Vec<FusionConflict>,
    /// 需要人工确认（冲突非空，或 LLM 判定需人工）。
    pub requires_confirmation: bool,
    pub analysis: Option<FusionAnalysis>,
    pub decision: Option<FusionDecision>,
}

/// 融合读面响应。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FusionReport {
    pub scenario_id: Option<String>,
    pub generated_at: String,
    pub groups: Vec<FusionGroup>,
    pub conflict_count: usize,
    /// 参与融合的已知席位数（无登录身份的来源不计入）。
    pub seat_count: usize,
    /// 参与融合的独立来源数（观测行数去重）。
    pub source_count: usize,
    pub llm_configured: bool,
    pub llm_model: Option<String>,
    /// LLM 调用/解析失败的用户可见说明（未配置时为空串不出现）。
    pub llm_error: Option<String>,
}

/// `POST /observations/fusion/decisions` 请求体。
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FusionDecisionInput {
    pub scenario_id: Option<String>,
    pub group_key: String,
    /// `confirm` / `hold`。
    pub action: String,
    /// `confirm` 必填：被采纳的观测 id。
    pub chosen_observation_id: Option<String>,
    pub note: Option<String>,
}

/// LLM 单组判读（宽松解析：缺字段回退规则判读）。
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
struct LlmGroup {
    key: String,
    #[serde(default)]
    summary: Option<String>,
    #[serde(default)]
    interpretation: Option<String>,
    #[serde(default)]
    recommendation: Option<String>,
    #[serde(default)]
    confidence: Option<f64>,
    #[serde(default)]
    needs_human: Option<bool>,
}

#[derive(Debug, Default)]
struct LlmOutcome {
    configured: bool,
    model: Option<String>,
    error: Option<String>,
    groups: BTreeMap<String, LlmGroup>,
}

// ── 分组与冲突（纯函数） ────────────────────────────────────────────────────

fn truncate_chars(text: &str, max: usize) -> String {
    text.trim().chars().take(max).collect()
}

fn normalize_name(name: &str) -> String {
    name.trim().to_lowercase()
}

/// 分组键：想定作用域 +（目标优先，其次任务，最后报表名）。
fn group_key_of(
    scenario_id: Option<&str>,
    target_id: Option<&str>,
    mission_id: Option<&str>,
    name: &str,
) -> String {
    let scope = scenario_id
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("none");
    let base = if let Some(id) = target_id.map(str::trim).filter(|s| !s.is_empty()) {
        format!("target:{id}")
    } else if let Some(id) = mission_id.map(str::trim).filter(|s| !s.is_empty()) {
        format!("mission:{id}")
    } else {
        let normalized = normalize_name(name);
        if normalized.is_empty() {
            "report:unknown".to_string()
        } else {
            format!("report:{normalized}")
        }
    };
    format!("{scope}|{base}")
}

fn source_of(item: &Observation, reporter_id: Option<i64>) -> FusionSource {
    let observed = crate::quantity::parse_quantities(item.observed.as_ref())
        .unwrap_or_default()
        .into_iter()
        .map(|quantity| FusionQuantity {
            kind: quantity.kind,
            value: quantity.value.to_f64().unwrap_or_default(),
            unit: quantity.unit,
        })
        .collect();
    FusionSource {
        observation_id: item.id.to_string(),
        name: item.name.clone().unwrap_or_default(),
        code: item.code.clone(),
        operator: item.operator.or(reporter_id).map(|id| id.to_string()),
        observed_at: item.observed_at.clone(),
        observed,
        comments: item.comments.clone(),
    }
}

/// 组内可区分参与者数：缺 `operator` 时以观测 id 视为独立来源（不并入同一席位）。
fn distinct_participants(sources: &[FusionSource]) -> usize {
    sources
        .iter()
        .map(|source| {
            source
                .operator
                .clone()
                .unwrap_or_else(|| format!("obs:{}", source.observation_id))
        })
        .collect::<BTreeSet<_>>()
        .len()
}

/// 组内可识别席位（有登录 `operator`）数；来源未带身份时如实为 0，不冒充席位。
fn distinct_seat_count(sources: &[FusionSource]) -> usize {
    sources
        .iter()
        .filter_map(|source| source.operator.clone())
        .collect::<BTreeSet<_>>()
        .len()
}

fn latest_at(sources: &[FusionSource]) -> Option<String> {
    sources
        .iter()
        .filter_map(|source| source.observed_at.clone())
        .max()
}

/// 草稿累加器：场景 / 目标 / 任务 / 来源。
type FusionDraft = (
    Option<String>,
    Option<String>,
    Option<String>,
    Vec<FusionSource>,
);

/// 观测 → 融合分组（只保留参与融合的分组：来源 ≥2 且席位/来源 ≥2）。
pub fn group_observations(
    items: &[Observation],
    reporters: &std::collections::BTreeMap<i64, i64>,
) -> Vec<FusionGroup> {
    let mut drafts: BTreeMap<String, FusionDraft> = BTreeMap::new();
    for item in items {
        let key = group_key_of(
            item.scenario_id.as_deref(),
            item.target_id.as_deref(),
            item.mission_id.as_deref(),
            item.name.as_deref().unwrap_or_default(),
        );
        let entry = drafts.entry(key).or_insert_with(|| {
            (
                item.scenario_id.clone(),
                item.target_id.clone(),
                item.mission_id.clone(),
                Vec::new(),
            )
        });
        entry
            .3
            .push(source_of(item, reporters.get(&item.id).copied()));
    }
    let mut groups: Vec<FusionGroup> = drafts
        .into_iter()
        .filter_map(|(key, (scenario_id, target_id, mission_id, sources))| {
            if sources.len() < 2 || distinct_participants(&sources) < 2 {
                return None;
            }
            let conflicts = detect_conflicts(&sources);
            let label = target_id
                .clone()
                .or_else(|| mission_id.clone())
                .unwrap_or_else(|| {
                    key.rsplit('|')
                        .next()
                        .unwrap_or(&key)
                        .trim_start_matches("report:")
                        .to_string()
                });
            Some(FusionGroup {
                key,
                scenario_id,
                target_id,
                mission_id,
                label,
                source_count: sources.len(),
                seat_count: distinct_seat_count(&sources),
                latest_at: latest_at(&sources),
                sources,
                conflicts,
                requires_confirmation: false,
                analysis: None,
                decision: None,
            })
        })
        .collect();
    // 稳定排序：最近上报在前（ISO-8601 字符串可直接比较）。
    groups.sort_by(|a, b| b.latest_at.cmp(&a.latest_at));
    groups
}

/// 同 `(type, unit)` 跨来源比较；相对差超过 `FUSION_VALUE_TOLERANCE` 即冲突。
pub fn detect_conflicts(sources: &[FusionSource]) -> Vec<FusionConflict> {
    let mut buckets: BTreeMap<(String, String), Vec<FusionConflictValue>> = BTreeMap::new();
    for source in sources {
        let mut totals: BTreeMap<(String, String), f64> = BTreeMap::new();
        for quantity in &source.observed {
            *totals
                .entry((quantity.kind.clone(), quantity.unit.clone()))
                .or_default() += quantity.value;
        }
        for ((kind, unit), value) in totals {
            let bucket_unit = unit.clone();
            buckets
                .entry((kind, unit))
                .or_default()
                .push(FusionConflictValue {
                    observation_id: source.observation_id.clone(),
                    operator: source.operator.clone(),
                    value,
                    unit: bucket_unit,
                });
        }
    }
    buckets
        .into_iter()
        .filter_map(|((kind, unit), values)| {
            let max = values
                .iter()
                .map(|value| value.value)
                .fold(0.0f64, f64::max);
            let min = values.iter().map(|value| value.value).fold(max, f64::min);
            let relative = (max - min) / max.abs().max(1.0);
            (relative > FUSION_VALUE_TOLERANCE).then_some(FusionConflict {
                field: kind,
                unit,
                values,
                relative_delta: relative,
            })
        })
        .collect()
}

fn rule_analysis(group: &FusionGroup) -> FusionAnalysis {
    if group.conflicts.is_empty() {
        return FusionAnalysis {
            summary: format!("{} 个来源的上报未发现同类型量值冲突。", group.source_count),
            interpretation: Some("不同字段不参与比较；同类型同单位量值均在 10% 容差内。".into()),
            recommendation: None,
            confidence: None,
            analyzed_by: "rule/v1".into(),
        };
    }
    let fields = group
        .conflicts
        .iter()
        .map(|conflict| format!("{}（{}）", conflict.field, conflict.unit))
        .collect::<Vec<_>>()
        .join("、");
    FusionAnalysis {
        summary: format!(
            "{} 个来源对同一对象的上报存在 {} 项量值不一致：{fields}。",
            group.source_count,
            group.conflicts.len()
        ),
        interpretation: Some(
            "同类型同单位量值差异超过 10% 容差，可能来自上报时序、定位或识别偏差。".into(),
        ),
        recommendation: Some(
            "请对照各来源时间与席位后采纳其中一条上报，或标记待核并要求补报。".into(),
        ),
        confidence: None,
        analyzed_by: "rule/v1".into(),
    }
}

// ── LLM 判读（共享装配入口；未配置/失败显式降级） ───────────────────────────

const FUSION_SYSTEM_PROMPT: &str =
    "你是战场情报融合研判引擎。给定同一想定下来自不同席位的观测上报（按目标/任务分组），\
逐组给出判读：是否互相矛盾、可能原因（时序/定位/识别偏差）、对指挥决策的影响与处置建议。\
只依据输入，禁止编造未出现的量值或来源。仅输出 JSON，不要额外文字。\
输出结构：{\"groups\":[{\"key\":\"分组键\",\"summary\":\"一句话判读\",\
\"interpretation\":\"一致性或冲突的含义与影响\",\"recommendation\":\"处置建议\",\
\"confidence\":0到1的数字,\"needsHuman\":true或false}]}。";

fn llm_payload(groups: &[FusionGroup]) -> serde_json::Value {
    let items: Vec<serde_json::Value> = groups
        .iter()
        .take(MAX_LLM_GROUPS)
        .map(|group| {
            let sources: Vec<serde_json::Value> = group
                .sources
                .iter()
                .take(MAX_LLM_SOURCES)
                .map(|source| {
                    serde_json::json!({
                        "observationId": source.observation_id,
                        "operator": source.operator,
                        "observedAt": source.observed_at,
                        "name": truncate_chars(&source.name, MAX_TEXT_CHARS),
                        "observed": source.observed,
                        "comments": source.comments.as_deref().map(|text| truncate_chars(text, MAX_TEXT_CHARS)),
                    })
                })
                .collect();
            let conflicts: Vec<serde_json::Value> = group
                .conflicts
                .iter()
                .map(|conflict| {
                    serde_json::json!({
                        "field": conflict.field,
                        "unit": conflict.unit,
                        "relativeDelta": conflict.relative_delta,
                        "values": conflict.values,
                    })
                })
                .collect();
            serde_json::json!({
                "key": group.key,
                "label": group.label,
                "seatCount": group.seat_count,
                "sources": sources,
                "conflicts": conflicts,
            })
        })
        .collect();
    serde_json::json!({ "groups": items })
}

async fn call_llm(pool: &PgPool, groups: &[FusionGroup]) -> LlmOutcome {
    let service = match llm::assist::load_llm_service(pool).await {
        Ok(service) => service,
        Err(err) => {
            // 未配置 ≠ 调用失败：前者是用户可修复的前提缺失，后者是运行期错误。
            let (configured, error) = if llm::assist::is_unconfigured(&err) {
                (false, None)
            } else {
                (false, Some(llm::assist::visible_message(&err).to_string()))
            };
            return LlmOutcome {
                configured,
                model: None,
                error,
                groups: BTreeMap::new(),
            };
        }
    };
    let model = service.config().model.clone();
    if groups.is_empty() {
        // still report configuration status; no generation cost for an empty read面.
        return LlmOutcome {
            configured: true,
            model: Some(model),
            error: None,
            groups: BTreeMap::new(),
        };
    }
    let prompt = llm_payload(groups).to_string();
    let raw = service
        .generate_with_system_preamble_for_role(
            llm::ModelRole::Task,
            Some(FUSION_SYSTEM_PROMPT),
            &prompt,
            None,
            None,
            None,
            Some("json_object"),
        )
        .await;
    let raw = match raw {
        Ok(raw) => raw,
        Err(err) => {
            return LlmOutcome {
                configured: true,
                model: Some(model),
                error: Some(format!("LLM 判读调用失败：{err}")),
                groups: BTreeMap::new(),
            };
        }
    };
    let json = llm::assist::extract_json(&raw).unwrap_or(raw.trim());
    let parsed: serde_json::Value = match serde_json::from_str(json) {
        Ok(value) => value,
        Err(err) => {
            return LlmOutcome {
                configured: true,
                model: Some(model),
                error: Some(format!("LLM 判读输出非 JSON：{err}")),
                groups: BTreeMap::new(),
            };
        }
    };
    let mut groups_out = BTreeMap::new();
    for item in parsed
        .get("groups")
        .and_then(|value| value.as_array())
        .into_iter()
        .flatten()
    {
        match serde_json::from_value::<LlmGroup>(item.clone()) {
            Ok(group) if !group.key.trim().is_empty() => {
                groups_out.insert(group.key.clone(), group);
            }
            _ => {}
        }
    }
    LlmOutcome {
        configured: true,
        model: Some(model),
        error: None,
        groups: groups_out,
    }
}

fn analysis_from_llm(group: &LlmGroup, model: Option<&str>) -> Option<FusionAnalysis> {
    let summary = group
        .summary
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())?;
    Some(FusionAnalysis {
        summary: summary.to_string(),
        interpretation: group
            .interpretation
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string),
        recommendation: group
            .recommendation
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string),
        confidence: group.confidence.map(|value| value.clamp(0.0, 1.0)),
        analyzed_by: model
            .map(|m| format!("llm/{m}"))
            .unwrap_or_else(|| "llm".into()),
    })
}

// ── 读面 ────────────────────────────────────────────────────────────────────

/// 融合读面：想定内最近观测 → 分组 → 冲突 → LLM 判读 → 最近人工裁决。
pub async fn analyze(
    pool: &PgPool,
    scenario_id: Option<String>,
    visible: Option<&[i64]>,
) -> Result<FusionReport, AliothError> {
    let page = repositories::list_observations(
        pool,
        scenario_id.clone(),
        None,
        None,
        None,
        visible,
        1,
        MAX_FUSION_SOURCES,
    )
    .await?;
    let ids: Vec<i64> = page.items.iter().map(|item| item.id).collect();
    let reporters = repositories::observation_reporters(pool, &ids).await?;
    let mut groups = group_observations(&page.items, &reporters);
    let llm = call_llm(pool, &groups).await;
    let decisions = latest_decisions(pool, scenario_id.as_deref()).await?;

    for group in groups.iter_mut() {
        let llm_group = llm.groups.get(&group.key);
        let analysis = llm_group
            .and_then(|value| analysis_from_llm(value, llm.model.as_deref()))
            .or_else(|| Some(rule_analysis(group)));
        let needs_human = llm_group
            .and_then(|value| value.needs_human)
            .unwrap_or(false);
        group.requires_confirmation = !group.conflicts.is_empty() || needs_human;
        group.analysis = analysis;
        group.decision = decisions.get(&group.key).cloned();
    }
    // 需要人工确认的分组优先，其内按最近上报。
    groups.sort_by(|a, b| {
        b.requires_confirmation
            .cmp(&a.requires_confirmation)
            .then_with(|| b.latest_at.cmp(&a.latest_at))
    });

    let conflict_count = groups.iter().map(|group| group.conflicts.len()).sum();
    let all_sources = groups.iter().flat_map(|group| group.sources.iter());
    let seat_count = all_sources
        .clone()
        .filter_map(|source| source.operator.clone())
        .collect::<BTreeSet<_>>()
        .len();
    let source_count = all_sources
        .map(|source| source.observation_id.as_str())
        .collect::<BTreeSet<_>>()
        .len();
    Ok(FusionReport {
        scenario_id,
        generated_at: Utc::now().to_rfc3339(),
        groups,
        conflict_count,
        seat_count,
        source_count,
        llm_configured: llm.configured,
        llm_model: llm.model,
        llm_error: llm.error,
    })
}

/// 分组最近一次人工裁决（按 `C4D-DEC` + `kind=observation-fusion` 读回）。
pub async fn latest_decisions(
    pool: &PgPool,
    scenario_id: Option<&str>,
) -> Result<BTreeMap<String, FusionDecision>, AliothError> {
    let rows: Vec<(i64, Option<serde_json::Value>)> = sqlx::query_as(
        r#"SELECT id, timeline->'c4d' AS payload
             FROM isahl."zc_id_even-log"
            WHERE code = 'C4D-DEC' AND deleted_at IS NULL
              AND timeline->'c4d'->>'kind' = 'observation-fusion'
              AND ($1::text IS NULL OR timeline->'c4d'->>'scenarioId' = $1)
            ORDER BY id DESC"#,
    )
    .bind(scenario_id)
    .fetch_all(pool)
    .await
    .map_err(AliothError::from_sqlx)?;

    let mut latest = BTreeMap::new();
    for (id, payload) in rows {
        let Some(value) = payload else { continue };
        let Some(group_key) = value.get("groupKey").and_then(|v| v.as_str()) else {
            continue;
        };
        if latest.contains_key(group_key) {
            continue;
        }
        latest.insert(
            group_key.to_string(),
            FusionDecision {
                id: id.to_string(),
                group_key: group_key.to_string(),
                action: value
                    .get("action")
                    .and_then(|v| v.as_str())
                    .unwrap_or("hold")
                    .to_string(),
                chosen_observation_id: value
                    .get("chosenObservationId")
                    .and_then(|v| v.as_str())
                    .map(str::to_string),
                note: value
                    .get("note")
                    .and_then(|v| v.as_str())
                    .map(str::to_string),
                decided_at: value
                    .get("decidedAt")
                    .and_then(|v| v.as_str())
                    .map(str::to_string),
                decided_by: value
                    .get("decidedBy")
                    .and_then(|v| v.as_str())
                    .map(str::to_string),
            },
        );
    }
    Ok(latest)
}

// ── 写面：人工裁决留痕 ──────────────────────────────────────────────────────

fn validate_decision_input(
    input: &FusionDecisionInput,
) -> Result<(&'static str, Option<i64>), AliothError> {
    let group_key = input.group_key.trim();
    if group_key.is_empty() {
        return Err(AliothError::BadRequest("groupKey 必填".into()));
    }
    if group_key.chars().count() > MAX_GROUP_KEY_CHARS {
        return Err(AliothError::BadRequest(format!(
            "groupKey 超过 {MAX_GROUP_KEY_CHARS} 字符"
        )));
    }
    match input.action.trim() {
        "confirm" => {
            let raw = input
                .chosen_observation_id
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| {
                    AliothError::BadRequest("采纳动作必须给出 chosenObservationId".into())
                })?;
            let id = raw
                .parse::<i64>()
                .map_err(|_| AliothError::BadRequest(format!("chosenObservationId 非法：{raw}")))?;
            Ok(("confirm", Some(id)))
        }
        "hold" => {
            if input
                .chosen_observation_id
                .as_deref()
                .map(str::trim)
                .is_some_and(|s| !s.is_empty())
            {
                return Err(AliothError::BadRequest(
                    "标记待核不得同时指定 chosenObservationId".into(),
                ));
            }
            Ok(("hold", None))
        }
        other => Err(AliothError::BadRequest(format!(
            "action 必须是 confirm 或 hold：{other}"
        ))),
    }
}

/// 写人工裁决；`confirm` 校验被采纳观测存在且属于同一想定。
pub async fn record_decision(
    pool: &PgPool,
    user_id: i64,
    input: FusionDecisionInput,
    visible: Option<&[i64]>,
    hub: &EventHub,
) -> Result<FusionDecision, AliothError> {
    let (action, chosen) = validate_decision_input(&input)?;
    let scenario_id = input
        .scenario_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    if let Some(id) = chosen {
        // 行级可见性前置：X-Visible-Ids 存在时不得采纳不可见观测（与读径同口径）。
        if let Some(visible) = visible {
            if !visible.contains(&id) {
                return Err(AliothError::NotFound(format!("观测不存在: {id}")));
            }
        }
        let observation = repositories::read_entity::<Observation>(pool, id).await?;
        let observation =
            observation.ok_or_else(|| AliothError::NotFound(format!("观测不存在: {id}")))?;
        if let (Some(expected), actual) =
            (scenario_id.as_deref(), observation.scenario_id.as_deref())
        {
            if actual != Some(expected) {
                return Err(AliothError::BadRequest("被采纳观测不属于所选想定".into()));
            }
        }
    }
    let group_key = input.group_key.trim().to_string();
    let note = input
        .note
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let decided_at = Utc::now().to_rfc3339();
    let payload = serde_json::json!({
        "kind": "observation-fusion",
        "scenarioId": scenario_id.clone(),
        "groupKey": group_key,
        "action": action,
        "chosenObservationId": chosen.map(|id| id.to_string()),
        "note": note,
        "decidedAt": decided_at,
        "decidedBy": user_id.to_string(),
    });
    let decision_id = repositories::append_even_log(
        pool,
        CODE_DECISION,
        Some("情报融合人工处置"),
        note.as_deref(),
        payload,
        user_id,
    )
    .await?;
    hub.emit(
        pool,
        "observation-fusion",
        "decided",
        decision_id,
        scenario_id.as_deref(),
        user_id,
        Some(&format!("fusion-decision:{decision_id}")),
        serde_json::json!({
            "groupKey": group_key,
            "action": action,
            "chosenObservationId": chosen.map(|id| id.to_string()),
        }),
    )
    .await?;
    Ok(FusionDecision {
        id: decision_id.to_string(),
        group_key,
        action: action.to_string(),
        chosen_observation_id: chosen.map(|id| id.to_string()),
        note,
        decided_at: Some(decided_at),
        decided_by: Some(user_id.to_string()),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::Utc;

    fn source(id: &str, operator: Option<&str>, kind: &str, value: f64) -> FusionSource {
        FusionSource {
            observation_id: id.to_string(),
            name: "回传".into(),
            code: Some(format!("C4D-OBS-{id}")),
            operator: operator.map(str::to_string),
            observed_at: Some("2026-12-08T10:00:00Z".into()),
            observed: vec![FusionQuantity {
                kind: kind.into(),
                value,
                unit: "pcs".into(),
            }],
            comments: None,
        }
    }

    fn observation(id: i64, operator: i64, target: &str, value: f64) -> Observation {
        Observation {
            id,
            code: Some(format!("C4D-OBS-TEST-{id}")),
            name: Some("目标回传".into()),
            comments: None,
            operator: Some(operator),
            subject: None,
            period: None,
            scenario_id: Some("s1".into()),
            exchange_id: None,
            mission_id: None,
            target_id: Some(target.into()),
            sensor_id: None,
            sensor_code: None,
            observed: Some(
                serde_json::json!([{ "type": "detection", "value": value, "unit": "pcs" }]),
            ),
            observed_at: Some("2026-12-08T10:00:00Z".into()),
            quality: None,
            track: None,
            interruption: None,
            attachments: None,
            voice: None,
            created_at: Utc::now(),
            updated_at: Utc::now(),
            _refs: None,
        }
    }

    #[test]
    fn groups_multi_seat_reports_and_skips_single_seat() {
        let items = vec![
            observation(1, 11, "t1", 10.0),
            observation(2, 12, "t1", 12.0),
            observation(3, 11, "t2", 5.0),
            observation(4, 11, "t2", 6.0),
        ];
        let groups = group_observations(&items, &BTreeMap::new());
        assert_eq!(groups.len(), 1);
        assert_eq!(groups[0].key, "s1|target:t1");
        assert_eq!(groups[0].scenario_id.as_deref(), Some("s1"));
        assert_eq!(groups[0].seat_count, 2);
        assert_eq!(groups[0].source_count, 2);
    }

    #[test]
    fn detects_value_conflict_beyond_tolerance() {
        let sources = vec![
            source("1", Some("11"), "detection", 10.0),
            source("2", Some("12"), "detection", 12.0),
        ];
        let conflicts = detect_conflicts(&sources);
        assert_eq!(conflicts.len(), 1);
        assert_eq!(conflicts[0].field, "detection");
        assert!(conflicts[0].relative_delta > 0.1);
    }

    #[test]
    fn tolerates_close_values_and_unit_mismatch() {
        let sources = vec![
            source("1", Some("11"), "detection", 10.0),
            source("2", Some("12"), "detection", 10.5),
        ];
        assert!(detect_conflicts(&sources).is_empty());

        let mut other_unit = source("3", Some("13"), "detection", 40.0);
        other_unit.observed[0].unit = "km".into();
        let mut mixed = sources;
        mixed.push(other_unit);
        assert!(detect_conflicts(&mixed).is_empty());
    }

    #[test]
    fn unknown_operator_counts_as_distinct_source() {
        let sources = vec![
            source("1", None, "detection", 10.0),
            source("2", None, "detection", 11.0),
        ];
        assert_eq!(distinct_participants(&sources), 2);
        assert_eq!(distinct_seat_count(&sources), 0);
    }

    #[test]
    fn llm_analysis_overrides_rule_and_clamps_confidence() {
        let group = LlmGroup {
            key: "s1|target:t1".into(),
            summary: Some(" 单兵席上报与车长席存在显著差异 ".into()),
            interpretation: Some("可能是识别偏差".into()),
            recommendation: None,
            confidence: Some(1.7),
            needs_human: Some(true),
        };
        let analysis = analysis_from_llm(&group, Some("m1")).expect("LLM 判读");
        assert_eq!(analysis.summary, "单兵席上报与车长席存在显著差异");
        assert_eq!(analysis.analyzed_by, "llm/m1");
        assert_eq!(analysis.confidence, Some(1.0));
        assert_eq!(analysis.recommendation, None);
    }

    #[test]
    fn llm_without_summary_falls_back_to_rule_analysis() {
        let group = LlmGroup {
            key: "k".into(),
            summary: Some("   ".into()),
            interpretation: None,
            recommendation: None,
            confidence: Some(0.8),
            needs_human: Some(true),
        };
        assert!(analysis_from_llm(&group, Some("m1")).is_none());
    }

    #[test]
    fn decision_requires_chosen_observation_for_confirm() {
        let input = FusionDecisionInput {
            scenario_id: Some("s1".into()),
            group_key: "target:t1".into(),
            action: "confirm".into(),
            chosen_observation_id: None,
            note: None,
        };
        assert!(validate_decision_input(&input).is_err());

        let hold = FusionDecisionInput {
            action: "hold".into(),
            chosen_observation_id: None,
            ..input
        };
        let (action, chosen) = validate_decision_input(&hold).unwrap();
        assert_eq!(action, "hold");
        assert!(chosen.is_none());
    }

    #[test]
    fn group_key_prefers_target_then_mission_then_name() {
        assert_eq!(
            group_key_of(Some("s1"), Some("t1"), Some("m1"), "x"),
            "s1|target:t1"
        );
        assert_eq!(
            group_key_of(Some("s1"), None, Some("m1"), "x"),
            "s1|mission:m1"
        );
        assert_eq!(
            group_key_of(Some("s1"), Some(" "), None, " 报告 "),
            "s1|report:报告"
        );
        assert_eq!(group_key_of(None, None, None, " "), "none|report:unknown");
    }
}
