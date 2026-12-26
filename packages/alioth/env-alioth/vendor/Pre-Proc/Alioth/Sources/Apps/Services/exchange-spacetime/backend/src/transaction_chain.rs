//! transaction_chain — 只读交易链装配（change `add-cta-investigation-evidence-loop` Task 5）。
//!
//! 语义（design D5 + delta「Fact correction invalidates dependent conclusions」）：
//! - **只读**：链 = 请求级派生读值，零写入、零成员表；caseId 仅作案件可见性守卫
//!   （observation::ensure_case_visible 同语义；为避免 spacetime → investigation-case
//!   反向 crate 依赖，此处以静态 SQL 复刻最小存在性/可见性检查——语义单源注释见上）。
//! - **两段交集**：第一段 = canonical 谓词（`canonical_exchange_row_filter!()` 单源）+
//!   `exchange_events` 可见集（SQL 下推）；第二段 = 派生锚/依赖按各自资源类型可见集
//!   求交（subjects/exchange_places/candidate_facts/content_fragments/extraction_runs/
//!   source_artifacts/causal_links）。不可见派生对象一律不出现。
//! - **边类型严格 `fact | candidate | confirmed`**：fact = 可见 canonical 事实的真实锚关系；
//!   candidate = Task 4 候选行（promoted，`factId` 指向链上事实）——候选行自身 dk_* 留空 +
//!   object timeline，永不满足 canonical 谓词，不进入正式交易读径；confirmed = 人工确认
//!   因果/调查结论边（`zc_id_event_rr_reason`，causal_links 可见性）。
//! - **缺口**：缺时间/场所/对手方（含锚存在但对调用者不可见——同形呈现，不泄露锚存在性）
//!   ⇒ `gaps` 显式项；不生成无依据节点或位置。
//! - **来源回跳**：`SourceArtifact → ContentFragment → ExtractionRun → MappingDecision →
//!   ExchangeFact` 逐跳只经**可见行**解析；任一跳不可见 ⇒ 与「该跳不存在」同形
//!   （`status=incomplete`，无原因披露；隐藏记录数/候选缺失不得推断存在，Review Focus 4）。
//! - **修正失效（读面）**：同 code 的最新可见 canonical 行为 current；存在更新的可见版本 ⇒
//!   旧版本节点 `basisStatus=basis-changed` + `replacementId`。替换版本不可见 ⇒ 旧版本仍
//!   呈现 current（不泄露不可见替换）。失效标记由 `investigation-case::basis_invalidation`
//!   显式动作写入依赖行；本读面逐请求重算派生值，不假设 DB 自动失效。
//! - ID 以 string 承载（serde_zuid）；查询筛选与 `CaseObservationQuery` 同语义
//!   （subject_scope / from / to / amount_min / amount_max；未建模项显式 400）。

use std::collections::BTreeMap;

use common::AliothError;
use serde::{Deserialize, Serialize};
use sqlx::PgPool;

use crate::repositories;

/// 观察筛选（与 `investigation_case::observation::CaseObservationQuery` 同语义；
/// `caseId` 按 brief 契约为 camel，其余参数与 observation 请求面一致）。
#[derive(Debug, Clone, Default, Deserialize)]
pub struct TransactionChainQuery {
    /// 案件 id（string 承载；必填）。
    #[serde(rename = "caseId")]
    pub case_id: Option<String>,
    /// 主体范围（逗号分隔 id）。
    pub subject_scope: Option<String>,
    /// 时间窗（`YYYY-MM-DD`，闭区间；须成对）。
    pub from: Option<String>,
    pub to: Option<String>,
    /// 金额区间（标量真值比较；须成对）。
    pub amount_min: Option<f64>,
    pub amount_max: Option<f64>,
    /// 未建模项：非空 ⇒ 400（不静默忽略，observation 同口径）。
    pub value_types: Option<String>,
    pub account_scope: Option<String>,
    pub direction: Option<String>,
}

/// 链节点（id string 承载；`kind = fact | subject | place | candidate`）。
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ChainNode {
    #[serde(with = "common::serde_zuid")]
    pub id: i64,
    pub kind: &'static str,
    pub code: Option<String>,
    pub label: Option<String>,
    /// 事实时间锚的标量真值（`zc_id_scal-date.mark` 文本；非事实/无锚为空）。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub date: Option<String>,
    /// 事实版本依据：`current` | `basis-changed`（同 code 存在更新的可见 canonical 版本）。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub basis_status: Option<&'static str>,
    /// `basis-changed` 时的替换版本 id（只来自**可见**行——不可见替换不泄露）。
    #[serde(
        with = "common::serde_zuid::opt",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub replacement_id: Option<i64>,
    /// 候选节点复核状态（Task 4 `reviewStatus`；非候选节点为空）。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub review_status: Option<String>,
}

/// 链边（`edgeType` 严格 `fact | candidate | confirmed`）。
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ChainEdge {
    #[serde(with = "common::serde_zuid")]
    pub source: i64,
    #[serde(with = "common::serde_zuid")]
    pub target: i64,
    pub edge_type: &'static str,
    /// confirmed 边的因果结论行 id（fact/candidate 边为空）。
    #[serde(
        with = "common::serde_zuid::opt",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub link_id: Option<i64>,
}

/// 缺口（输入不完整；不泄露缺失/隐藏之别）。
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ChainGap {
    #[serde(with = "common::serde_zuid")]
    pub fact_id: i64,
    /// `time` | `place` | `counterparty`。
    pub field: &'static str,
}

/// 映射决定（Task 4 晋级回执：候选行 reviewStatus/promotedAt/reviewerId 的只读投影）。
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MappingDecision {
    pub status: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub decided_at: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reviewer_id: Option<String>,
}

/// 事实级来源回跳（`SourceArtifact → ContentFragment → ExtractionRun → MappingDecision
/// → ExchangeFact`）。逐跳只经可见行解析；`incomplete` 与「该跳不存在」同形。
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FactProvenance {
    #[serde(with = "common::serde_zuid")]
    pub fact_id: i64,
    /// `complete` = 候选 → 运行 → 原件三跳全部自可见行解析成功。
    pub status: &'static str,
    #[serde(
        with = "common::serde_zuid::opt",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub candidate_id: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mapping_decision: Option<MappingDecision>,
    pub fragment_ids: Vec<String>,
    /// 可见片段的来源定位器（`SourceLocator` wire 形状，回指原文切片）。
    pub locators: Vec<serde_json::Value>,
    #[serde(
        with = "common::serde_zuid::opt",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub run_id: Option<i64>,
    #[serde(
        with = "common::serde_zuid::opt",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub artifact_id: Option<i64>,
}

/// 交易链响应（只读派生；`unavailable` 显式声明本期未接线面）。
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TransactionChainDto {
    pub view: &'static str,
    pub case_id: String,
    pub filters: AppliedChainFilters,
    /// `true` = 可见事实超过 [`crate::repositories::CHAIN_FACT_CAP`] 被截断
    /// （绝不把截断链呈现为完整链；edges/gaps/provenance 均只基于已装载数据）。
    pub truncated: bool,
    pub nodes: Vec<ChainNode>,
    pub edges: Vec<ChainEdge>,
    pub gaps: Vec<ChainGap>,
    pub provenance: Vec<FactProvenance>,
    pub unavailable: Vec<&'static str>,
}

/// 实际生效筛选回显（未生效项不出现在此处）。
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AppliedChainFilters {
    pub subject_scope: Option<Vec<String>>,
    pub time_window: Option<(String, String)>,
    pub amount_range: Option<(f64, f64)>,
}

// ── 查询筛选解析（observation 同口径）───────────────────────────────────────

pub(crate) struct ResolvedChainFilters {
    pub subject_scope: Option<Vec<i64>>,
    pub time_from: Option<i64>,
    pub time_to: Option<i64>,
    pub amount_min: Option<f64>,
    pub amount_max: Option<f64>,
    pub echo: AppliedChainFilters,
}

fn parse_day(raw: &str) -> Result<i64, AliothError> {
    let parts: Vec<&str> = raw.trim().split('-').collect();
    if parts.len() != 3 {
        return Err(AliothError::BadRequest(format!(
            "日期需为 YYYY-MM-DD：{raw}"
        )));
    }
    let mut digits = String::with_capacity(8);
    for part in parts {
        if part.len() < 2 && part != "0" {
            return Err(AliothError::BadRequest(format!("非法日期：{raw}")));
        }
        digits.push_str(&format!("{part:0>2}"));
    }
    digits
        .parse::<i64>()
        .map_err(|_| AliothError::BadRequest(format!("非法日期：{raw}")))
}

fn parse_ids(raw: &Option<String>) -> Result<Option<Vec<i64>>, AliothError> {
    let Some(raw) = raw else { return Ok(None) };
    let ids = raw
        .split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| {
            s.parse::<i64>()
                .map_err(|_| AliothError::BadRequest(format!("非法 id：{s}")))
        })
        .collect::<Result<Vec<_>, _>>()?;
    if ids.is_empty() {
        return Ok(None);
    }
    Ok(Some(ids))
}

/// 解析筛选（4xx 早于任何读；`YYYY-MM-DD` → `yyyymmdd` 数值口径同 `zc_id_scal-date.mark`）。
pub(crate) fn resolve_chain_filters(
    query: &TransactionChainQuery,
) -> Result<ResolvedChainFilters, AliothError> {
    if let Some(v) = query.value_types.as_deref() {
        if !v.trim().is_empty() {
            return Err(AliothError::BadRequest(
                "value_types（交换价值类型）本期无模型，不得当作筛选处理".into(),
            ));
        }
    }
    if let Some(v) = query.account_scope.as_deref() {
        if !v.trim().is_empty() {
            return Err(AliothError::BadRequest(
                "account_scope 观察派生尚未接线（fail-closed）".into(),
            ));
        }
    }
    if let Some(v) = query.direction.as_deref() {
        if !v.trim().is_empty() {
            return Err(AliothError::BadRequest(
                "direction 暂不可用：canonical 事实未建模方向语义".into(),
            ));
        }
    }
    let subject_scope = parse_ids(&query.subject_scope)?;
    let time_window = match (query.from.as_deref(), query.to.as_deref()) {
        (Some(from), Some(to)) => Some((
            parse_day(from)?,
            parse_day(to)?,
            from.to_string(),
            to.to_string(),
        )),
        (None, None) => None,
        _ => {
            return Err(AliothError::BadRequest(
                "时间窗需同时给出 from 与 to".into(),
            ))
        }
    };
    let amount_range = match (query.amount_min, query.amount_max) {
        (Some(min), Some(max)) => Some((min, max)),
        (None, None) => None,
        _ => {
            return Err(AliothError::BadRequest(
                "金额区间需同时给出 amount_min 与 amount_max".into(),
            ))
        }
    };
    Ok(ResolvedChainFilters {
        subject_scope: subject_scope.clone(),
        time_from: time_window.as_ref().map(|(f, _, _, _)| *f),
        time_to: time_window.as_ref().map(|(_, t, _, _)| *t),
        amount_min: amount_range.map(|(min, _)| min),
        amount_max: amount_range.map(|(_, max)| max),
        echo: AppliedChainFilters {
            subject_scope: subject_scope.map(|ids| ids.iter().map(i64::to_string).collect()),
            time_window: time_window.map(|(_, _, from, to)| (from, to)),
            amount_range,
        },
    })
}

// ── 装载行形状 ───────────────────────────────────────────────────────────────

/// canonical 事实读行（列白名单；date = 标量真值文本）。
#[derive(Debug, Clone, sqlx::FromRow)]
pub(crate) struct ChainFactRow {
    pub id: i64,
    pub code: Option<String>,
    pub notice: Option<String>,
    pub date: Option<String>,
    pub fk_place: Option<i64>,
    pub fk_subject: Option<i64>,
}

/// 候选行（promoted；timeline 关键字段已解出）。
#[derive(Debug, Clone)]
pub(crate) struct ChainCandidate {
    pub id: i64,
    pub fact_id: i64,
    pub review_status: Option<String>,
    pub promoted_at: Option<String>,
    pub reviewer_id: Option<String>,
    pub run_id: Option<i64>,
    pub fragment_ids: Vec<i64>,
}

/// 片段行（locator 已解出）。
#[derive(Debug, Clone)]
pub(crate) struct ChainFragment {
    pub id: i64,
    pub locator: Option<serde_json::Value>,
}

/// 抽取运行行（meta.pipeline.artifactId 已解出）。
#[derive(Debug, Clone)]
pub(crate) struct ChainRun {
    pub id: i64,
    pub artifact_id: Option<i64>,
}

/// 因果结论边行。
#[derive(Debug, Clone, sqlx::FromRow)]
pub(crate) struct ChainLink {
    pub id: i64,
    pub ref_left: Option<i64>,
    pub ref_right: Option<i64>,
}

/// 装配输入（全部为**调用者可见**行——交集已在 SQL/Rust 完成后才进入装配）。
pub(crate) struct ChainInputs {
    pub facts: Vec<ChainFactRow>,
    pub subjects: Vec<(i64, Option<String>, Option<String>)>,
    pub places: Vec<(i64, Option<String>, Option<String>)>,
    pub candidates: Vec<ChainCandidate>,
    pub fragments: Vec<ChainFragment>,
    pub runs: Vec<ChainRun>,
    /// 原件回执行（`SA-`；**`source_artifacts` 可见集交集后**的行）——
    /// provenance 的 `complete` 判定 MUST 经此集合（隐藏/悬挂 artifact ⇒ incomplete，
    /// 与 `provenance_for_facts` 同口径；不得只看 run.meta 的 id 直通）。
    pub artifacts: Vec<(i64, Option<String>)>,
    pub links: Vec<ChainLink>,
}

/// 纯装配（确定性排序：nodes 按 kind 序 + id；edges 按类型序 + 端点；gaps 按 (fact, field)）。
pub(crate) fn assemble_chain(
    case_id: i64,
    filters: AppliedChainFilters,
    truncated: bool,
    inputs: ChainInputs,
) -> TransactionChainDto {
    // 事实版本 currency（仅由**可见** canonical 行派生：同 code 最新可见行为 current；
    // 更新版本不可见 ⇒ 旧版本仍呈现 current——不泄露不可见替换，Review Focus 4）。
    let mut latest_by_code: BTreeMap<String, i64> = BTreeMap::new();
    for fact in &inputs.facts {
        if let Some(code) = fact.code.as_deref() {
            let entry = latest_by_code.entry(code.to_string()).or_insert(fact.id);
            if fact.id > *entry {
                *entry = fact.id;
            }
        }
    }

    let fact_ids: std::collections::BTreeSet<i64> = inputs.facts.iter().map(|f| f.id).collect();

    // ── 节点 ──
    let mut nodes: Vec<ChainNode> = Vec::new();
    let mut gaps: Vec<ChainGap> = Vec::new();
    for fact in &inputs.facts {
        let replacement = fact
            .code
            .as_deref()
            .and_then(|code| latest_by_code.get(code).copied())
            .filter(|latest| *latest > fact.id);
        nodes.push(ChainNode {
            id: fact.id,
            kind: "fact",
            code: fact.code.clone(),
            label: fact.notice.clone(),
            date: fact.date.clone(),
            basis_status: Some(if replacement.is_some() {
                "basis-changed"
            } else {
                "current"
            }),
            replacement_id: replacement,
            review_status: None,
        });
        // 缺口：时间锚缺失即缺口；场所/对手方锚缺失、悬挂或不可见一律同形缺口
        // （输入不完整；锚不可见时既不生成节点也不以任何计数暴露存在性）。
        if fact.date.is_none() {
            gaps.push(ChainGap {
                fact_id: fact.id,
                field: "time",
            });
        }
        if fact
            .fk_subject
            .is_none_or(|s| !inputs.subjects.iter().any(|(id, _, _)| *id == s))
        {
            gaps.push(ChainGap {
                fact_id: fact.id,
                field: "counterparty",
            });
        }
        if fact
            .fk_place
            .is_none_or(|p| !inputs.places.iter().any(|(id, _, _)| *id == p))
        {
            gaps.push(ChainGap {
                fact_id: fact.id,
                field: "place",
            });
        }
    }
    let fact_by_id: BTreeMap<i64, &ChainFactRow> = inputs.facts.iter().map(|f| (f.id, f)).collect();
    for (id, code, notice) in &inputs.subjects {
        if inputs.facts.iter().any(|f| f.fk_subject == Some(*id)) {
            nodes.push(ChainNode {
                id: *id,
                kind: "subject",
                code: code.clone(),
                label: notice.clone(),
                date: None,
                basis_status: None,
                replacement_id: None,
                review_status: None,
            });
        }
    }
    for (id, code, notice) in &inputs.places {
        if inputs.facts.iter().any(|f| f.fk_place == Some(*id)) {
            nodes.push(ChainNode {
                id: *id,
                kind: "place",
                code: code.clone(),
                label: notice.clone(),
                date: None,
                basis_status: None,
                replacement_id: None,
                review_status: None,
            });
        }
    }
    // 候选节点：promoted 且 factId 指向链上事实（候选行自身不在正式交易读径——
    // 节点带复核状态并仅以 candidate 边连接，绝不产生 fact 边）。
    for cand in &inputs.candidates {
        if !fact_ids.contains(&cand.fact_id) {
            continue;
        }
        let label = fact_by_id
            .get(&cand.fact_id)
            .and_then(|f| f.code.clone())
            .map(|code| format!("候选 → {code}"));
        nodes.push(ChainNode {
            id: cand.id,
            kind: "candidate",
            code: None,
            label,
            date: None,
            basis_status: None,
            replacement_id: None,
            review_status: cand.review_status.clone(),
        });
    }

    // ── 边 ──
    let mut edges: Vec<ChainEdge> = Vec::new();
    for fact in &inputs.facts {
        if let Some(subject) = fact.fk_subject {
            if inputs.subjects.iter().any(|(id, _, _)| *id == subject) {
                edges.push(ChainEdge {
                    source: subject,
                    target: fact.id,
                    edge_type: "fact",
                    link_id: None,
                });
            }
        }
        if let Some(place) = fact.fk_place {
            if inputs.places.iter().any(|(id, _, _)| *id == place) {
                edges.push(ChainEdge {
                    source: fact.id,
                    target: place,
                    edge_type: "fact",
                    link_id: None,
                });
            }
        }
    }
    for cand in &inputs.candidates {
        if fact_ids.contains(&cand.fact_id) {
            edges.push(ChainEdge {
                source: cand.id,
                target: cand.fact_id,
                edge_type: "candidate",
                link_id: None,
            });
        }
    }
    for link in &inputs.links {
        let (Some(left), Some(right)) = (link.ref_left, link.ref_right) else {
            continue;
        };
        // confirmed 边两端都必须是链上可见事实（单端不可见 ⇒ 整边不出现，不泄露端点）。
        if fact_ids.contains(&left) && fact_ids.contains(&right) {
            edges.push(ChainEdge {
                source: left,
                target: right,
                edge_type: "confirmed",
                link_id: Some(link.id),
            });
        }
    }

    // ── 来源回跳 ──
    let fragment_by_id: BTreeMap<i64, &ChainFragment> =
        inputs.fragments.iter().map(|f| (f.id, f)).collect();
    let run_by_id: BTreeMap<i64, &ChainRun> = inputs.runs.iter().map(|r| (r.id, r)).collect();
    // 原件跳 = `source_artifacts` 可见集交集后的行 id 集（隐藏/悬挂 ⇒ 不可见）。
    let artifact_ids: std::collections::BTreeSet<i64> =
        inputs.artifacts.iter().map(|(id, _)| *id).collect();
    let candidate_by_fact: BTreeMap<i64, &ChainCandidate> = inputs
        .candidates
        .iter()
        .filter(|c| fact_ids.contains(&c.fact_id))
        .map(|c| (c.fact_id, c))
        .collect();
    let mut provenance: Vec<FactProvenance> = Vec::new();
    for fact in &inputs.facts {
        let candidate = candidate_by_fact.get(&fact.id).copied();
        let run = candidate
            .and_then(|c| c.run_id)
            .and_then(|run_id| run_by_id.get(&run_id).copied());
        let artifact = run.and_then(|r| r.artifact_id);
        let artifact_visible = artifact
            .map(|id| artifact_ids.contains(&id))
            .unwrap_or(false);
        let fragments: Vec<&ChainFragment> = candidate
            .map(|c| {
                c.fragment_ids
                    .iter()
                    .filter_map(|id| fragment_by_id.get(id).copied())
                    .collect()
            })
            .unwrap_or_default();
        let complete = candidate.is_some() && run.is_some() && artifact_visible;
        provenance.push(FactProvenance {
            fact_id: fact.id,
            status: if complete { "complete" } else { "incomplete" },
            candidate_id: candidate.map(|c| c.id),
            mapping_decision: candidate.map(|c| MappingDecision {
                status: c.review_status.clone().unwrap_or_else(|| "unknown".into()),
                decided_at: c.promoted_at.clone(),
                reviewer_id: c.reviewer_id.clone(),
            }),
            fragment_ids: fragments.iter().map(|f| f.id.to_string()).collect(),
            locators: fragments.iter().filter_map(|f| f.locator.clone()).collect(),
            run_id: run.map(|r| r.id),
            // artifactId 只在「候选 → 运行 → 原件」三跳全自可见行解析时披露；
            // 任一跳不可见 ⇒ 与不存在同形（incomplete + None，无原因披露）。
            artifact_id: if complete { artifact } else { None },
        });
    }

    // ── 确定性排序 ──
    let kind_rank = |kind: &str| match kind {
        "fact" => 0,
        "subject" => 1,
        "place" => 2,
        _ => 3,
    };
    nodes.sort_by(|a, b| {
        kind_rank(a.kind)
            .cmp(&kind_rank(b.kind))
            .then(a.id.cmp(&b.id))
    });
    let edge_rank = |t: &str| match t {
        "fact" => 0,
        "candidate" => 1,
        _ => 2,
    };
    edges.sort_by(|a, b| {
        edge_rank(a.edge_type)
            .cmp(&edge_rank(b.edge_type))
            .then(a.source.cmp(&b.source))
            .then(a.target.cmp(&b.target))
    });
    gaps.sort_by(|a, b| a.fact_id.cmp(&b.fact_id).then(a.field.cmp(b.field)));
    provenance.sort_by_key(|p| p.fact_id);

    TransactionChainDto {
        view: "transaction-chain",
        case_id: case_id.to_string(),
        filters,
        truncated,
        nodes,
        edges,
        gaps,
        provenance,
        unavailable: vec![
            "account nodes (subject-account bridge enrichment not wired)",
            "bill nodes (event-bill bridge enrichment not wired)",
            "amount nodes (amounts render as fact attributes in v1)",
        ],
    }
}

// ── 入口 ─────────────────────────────────────────────────────────────────────

/// 交易链入口（只读；零写入）。
///
/// `scopes` 三态 = 各资源类型 `resolve_visible_ids` 结果（`None` = 无约束；
/// `Some(空)` = 零行）。案件守卫为前置（存在 + 调用者 investigation_cases 可见）。
pub async fn transaction_chain(
    pool: &PgPool,
    case_id: i64,
    query: &TransactionChainQuery,
    scopes: &ChainScopes,
) -> Result<TransactionChainDto, AliothError> {
    ensure_case_visible(pool, case_id, scopes.investigation_cases.as_deref()).await?;
    let filters = resolve_chain_filters(query)?;
    common::telemetry::trace_span!("exchange_spacetime::transaction_chain", {
        let (facts, truncated) = repositories::chain_fact_rows(
            pool,
            scopes.exchange_events.as_deref(),
            scopes.statements.as_deref(),
            filters.subject_scope.as_deref(),
            filters.time_from,
            filters.time_to,
            filters.amount_min,
            filters.amount_max,
        )
        .await?;
        if facts.is_empty() {
            return Ok(assemble_chain(
                case_id,
                filters.echo,
                truncated,
                ChainInputs {
                    facts: Vec::new(),
                    subjects: Vec::new(),
                    places: Vec::new(),
                    candidates: Vec::new(),
                    fragments: Vec::new(),
                    runs: Vec::new(),
                    artifacts: Vec::new(),
                    links: Vec::new(),
                },
            ));
        }
        // 派生锚/依赖：候选按 factId 限定，片段按候选 fragmentIds 限定，其余按集合三态。
        let candidates =
            repositories::chain_candidates(pool, scopes.candidate_facts.as_deref(), &facts).await?;
        let fragment_ids: Vec<i64> = candidates
            .iter()
            .flat_map(|c| c.fragment_ids.iter().copied())
            .collect();
        let fragments =
            repositories::chain_fragments(pool, scopes.content_fragments.as_deref(), &fragment_ids)
                .await?;
        let run_ids: Vec<i64> = candidates.iter().filter_map(|c| c.run_id).collect();
        let runs =
            repositories::chain_runs(pool, scopes.extraction_runs.as_deref(), &run_ids).await?;
        // 原件跳过 `source_artifacts` 可见集交集（Finding 2：run.meta 的 artifactId 直通
        // 会把隐藏/悬挂原件以 complete 披露——MUST 与 provenance_for_facts 同口径）。
        let artifact_ids: Vec<i64> = runs.iter().filter_map(|r| r.artifact_id).collect();
        let artifacts =
            repositories::chain_artifacts(pool, scopes.source_artifacts.as_deref(), &artifact_ids)
                .await?;
        let subjects = repositories::chain_subject_refs(
            pool,
            scopes.subjects.as_deref(),
            &facts
                .iter()
                .filter_map(|f| f.fk_subject)
                .collect::<Vec<_>>(),
        )
        .await?;
        let places = repositories::chain_place_refs(
            pool,
            scopes.exchange_places.as_deref(),
            &facts.iter().filter_map(|f| f.fk_place).collect::<Vec<_>>(),
        )
        .await?;
        let links =
            repositories::chain_confirmed_links(pool, scopes.causal_links.as_deref()).await?;
        Ok(assemble_chain(
            case_id,
            filters.echo,
            truncated,
            ChainInputs {
                facts,
                subjects,
                places,
                candidates,
                fragments,
                runs,
                artifacts,
                links,
            },
        ))
    })
}

/// 事实级来源回跳（供 causal-analysis 图面复用；dep 方向 causal → spacetime 既有）。
///
/// 只读；逐跳可见性同 [`transaction_chain`]（任一跳不可见 ⇒ 与不存在同形）。
#[allow(clippy::too_many_arguments)]
pub async fn provenance_for_facts(
    pool: &PgPool,
    fact_ids: &[i64],
    event_visible: Option<&[i64]>,
    candidate_pred: Option<&[i64]>,
    fragment_pred: Option<&[i64]>,
    run_pred: Option<&[i64]>,
    artifact_pred: Option<&[i64]>,
) -> Result<Vec<FactProvenance>, AliothError> {
    if fact_ids.is_empty() {
        return Ok(Vec::new());
    }
    // 事实集自身也要过调用者可见性（防任意 id 探测：不可见事实不解析回跳、不披露存在性；
    // 对链内路径传入同 scopes.exchange_events，语义与第一段交集一致）。
    let facts: Vec<ChainFactRow> =
        repositories::chain_facts_by_ids(pool, fact_ids, event_visible).await?;
    if facts.is_empty() {
        return Ok(Vec::new());
    }
    let candidates = repositories::chain_candidates(pool, candidate_pred, &facts).await?;
    let fragment_ids: Vec<i64> = candidates
        .iter()
        .flat_map(|c| c.fragment_ids.iter().copied())
        .collect();
    let fragments = repositories::chain_fragments(pool, fragment_pred, &fragment_ids).await?;
    let run_ids: Vec<i64> = candidates.iter().filter_map(|c| c.run_id).collect();
    let runs = repositories::chain_runs(pool, run_pred, &run_ids).await?;
    let artifact_ids: Vec<i64> = runs.iter().filter_map(|r| r.artifact_id).collect();
    let artifacts = repositories::chain_artifacts(pool, artifact_pred, &artifact_ids).await?;
    let artifact_ids: std::collections::BTreeSet<i64> =
        artifacts.iter().map(|(id, _)| *id).collect();
    let fragment_by_id: BTreeMap<i64, &ChainFragment> =
        fragments.iter().map(|f| (f.id, f)).collect();
    let run_by_id: BTreeMap<i64, &ChainRun> = runs.iter().map(|r| (r.id, r)).collect();
    let candidate_by_fact: BTreeMap<i64, &ChainCandidate> =
        candidates.iter().map(|c| (c.fact_id, c)).collect();
    let mut provenance = Vec::with_capacity(facts.len());
    for fact in &facts {
        let candidate = candidate_by_fact.get(&fact.id).copied();
        let run = candidate
            .and_then(|c| c.run_id)
            .and_then(|run_id| run_by_id.get(&run_id).copied());
        let artifact_visible = run
            .and_then(|r| r.artifact_id)
            .map(|id| artifact_ids.contains(&id))
            .unwrap_or(false);
        let fragments: Vec<&ChainFragment> = candidate
            .map(|c| {
                c.fragment_ids
                    .iter()
                    .filter_map(|id| fragment_by_id.get(id).copied())
                    .collect()
            })
            .unwrap_or_default();
        let complete = candidate.is_some() && run.is_some() && artifact_visible;
        provenance.push(FactProvenance {
            fact_id: fact.id,
            status: if complete { "complete" } else { "incomplete" },
            candidate_id: candidate.map(|c| c.id),
            mapping_decision: candidate.map(|c| MappingDecision {
                status: c.review_status.clone().unwrap_or_else(|| "unknown".into()),
                decided_at: c.promoted_at.clone(),
                reviewer_id: c.reviewer_id.clone(),
            }),
            fragment_ids: fragments.iter().map(|f| f.id.to_string()).collect(),
            locators: fragments.iter().filter_map(|f| f.locator.clone()).collect(),
            run_id: run.map(|r| r.id),
            artifact_id: if complete {
                run.and_then(|r| r.artifact_id)
            } else {
                None
            },
        });
    }
    provenance.sort_by_key(|p| p.fact_id);
    Ok(provenance)
}

/// 三态可见集束（全部经 `resolve_visible_ids` 服务端解析；不依赖 header 作为唯一判定面）。
#[derive(Debug, Clone, Default)]
pub struct ChainScopes {
    pub investigation_cases: Option<Vec<i64>>,
    pub exchange_events: Option<Vec<i64>>,
    pub statements: Option<Vec<i64>>,
    pub exchange_places: Option<Vec<i64>>,
    pub subjects: Option<Vec<i64>>,
    pub causal_links: Option<Vec<i64>>,
    pub candidate_facts: Option<Vec<i64>>,
    pub content_fragments: Option<Vec<i64>>,
    pub extraction_runs: Option<Vec<i64>>,
    pub source_artifacts: Option<Vec<i64>>,
}

impl ChainScopes {
    /// 按资源类型名装载（handler 循环消费；未知类型名忽略——清单在 handler 侧静态声明）。
    pub fn assign(&mut self, resource_type: &str, visible: Option<Vec<i64>>) {
        match resource_type {
            "exchange_events" => self.exchange_events = visible,
            "statements" => self.statements = visible,
            "exchange_places" => self.exchange_places = visible,
            "subjects" => self.subjects = visible,
            "causal_links" => self.causal_links = visible,
            "candidate_facts" => self.candidate_facts = visible,
            "content_fragments" => self.content_fragments = visible,
            "extraction_runs" => self.extraction_runs = visible,
            "source_artifacts" => self.source_artifacts = visible,
            _ => {}
        }
    }
}

/// 案件守卫（observation::ensure_case_visible 同语义）：不存在 ⇒ 404；不可见 ⇒ 404。
/// 语义单源为 investigation-case（避免反向 crate 依赖的最小复刻；变更须双向同步）。
pub(crate) async fn ensure_case_visible(
    pool: &PgPool,
    case_id: i64,
    case_visible: Option<&[i64]>,
) -> Result<(), AliothError> {
    let exists: bool = sqlx::query_scalar(concat!(
        r#"SELECT EXISTS (SELECT 1 FROM isahl."zc_id_prjt-inte_ctrl-case"
                            WHERE id = $1 AND deleted_at IS NULL AND "#,
        alioth_service_exchange_ingest::simulated_row_exclusion!(),
        ")"
    ))
    .bind(case_id)
    .fetch_one(pool)
    .await
    .map_err(AliothError::from_sqlx)?;
    if !exists {
        return Err(AliothError::NotFound(format!(
            "investigation_cases {case_id} not found"
        )));
    }
    if let Some(ids) = case_visible {
        if !ids.contains(&case_id) {
            return Err(AliothError::NotFound(format!(
                "investigation_cases {case_id} not found"
            )));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 事实版本 currency 纯逻辑：同 code 追加新版本 ⇒ 旧版本 basis-changed + replacementId。
    #[test]
    fn superseded_version_derives_basis_changed() {
        let mk_fact = |id: i64, code: &str, date: Option<&str>| ChainFactRow {
            id,
            code: Some(code.to_string()),
            notice: Some("事实".into()),
            date: date.map(str::to_string),
            fk_place: None,
            fk_subject: None,
        };
        let inputs = ChainInputs {
            facts: vec![
                mk_fact(10, "COR", Some("20260105")),
                mk_fact(11, "COR", Some("20260105")),
            ],
            subjects: Vec::new(),
            places: Vec::new(),
            candidates: Vec::new(),
            fragments: Vec::new(),
            runs: Vec::new(),
            artifacts: Vec::new(),
            links: Vec::new(),
        };
        let dto = assemble_chain(
            1,
            AppliedChainFilters {
                subject_scope: None,
                time_window: None,
                amount_range: None,
            },
            false,
            inputs,
        );
        let old = dto.nodes.iter().find(|n| n.id == 10).unwrap();
        let new = dto.nodes.iter().find(|n| n.id == 11).unwrap();
        assert_eq!(old.basis_status, Some("basis-changed"));
        assert_eq!(old.replacement_id, Some(11));
        assert_eq!(new.basis_status, Some("current"));
        assert_eq!(new.replacement_id, None);
    }

    /// 缺口纯逻辑：缺时间/场所/对手方 ⇒ 三缺口（排序 (fact, field)）；锚齐备 ⇒ 零缺口。
    #[test]
    fn missing_anchors_become_sorted_gaps() {
        let fact = ChainFactRow {
            id: 7,
            code: Some("F".into()),
            notice: None,
            date: None,
            fk_place: None,
            fk_subject: None,
        };
        let dto = assemble_chain(
            1,
            AppliedChainFilters {
                subject_scope: None,
                time_window: None,
                amount_range: None,
            },
            false,
            ChainInputs {
                facts: vec![fact],
                subjects: Vec::new(),
                places: Vec::new(),
                candidates: Vec::new(),
                fragments: Vec::new(),
                runs: Vec::new(),
                artifacts: Vec::new(),
                links: Vec::new(),
            },
        );
        let fields: Vec<&str> = dto.gaps.iter().map(|g| g.field).collect();
        assert_eq!(
            fields,
            vec!["counterparty", "place", "time"],
            "缺口按 field 字典序"
        );
        assert!(
            dto.nodes.iter().all(|n| n.kind == "fact"),
            "不生成无依据锚节点"
        );
    }

    /// 筛选解析：未建模项显式 400；时间窗/金额区间须成对。
    #[test]
    fn filter_parsing_is_fail_closed() {
        let base = TransactionChainQuery {
            case_id: Some("1".into()),
            ..Default::default()
        };
        assert!(resolve_chain_filters(&base).is_ok());

        let direction = TransactionChainQuery {
            direction: Some("inflow".into()),
            ..base.clone()
        };
        assert!(resolve_chain_filters(&direction).is_err());

        let account = TransactionChainQuery {
            account_scope: Some("1".into()),
            ..base.clone()
        };
        assert!(resolve_chain_filters(&account).is_err());

        let half_window = TransactionChainQuery {
            from: Some("2026-01-01".into()),
            ..base.clone()
        };
        assert!(resolve_chain_filters(&half_window).is_err());

        let window = TransactionChainQuery {
            from: Some("2026-01-01".into()),
            to: Some("2026-01-31".into()),
            ..base.clone()
        };
        let resolved = resolve_chain_filters(&window).unwrap();
        assert_eq!(resolved.time_from, Some(20260101));
        assert_eq!(resolved.time_to, Some(20260131));
        assert_eq!(
            resolved.echo.time_window,
            Some(("2026-01-01".into(), "2026-01-31".into()))
        );

        let bad_day = TransactionChainQuery {
            from: Some("2026-1-1".into()),
            to: Some("2026-01-31".into()),
            ..base
        };
        assert!(
            resolve_chain_filters(&bad_day).is_err(),
            "两位零填口径（zc_id_scal-date.mark 同）"
        );
    }
}
