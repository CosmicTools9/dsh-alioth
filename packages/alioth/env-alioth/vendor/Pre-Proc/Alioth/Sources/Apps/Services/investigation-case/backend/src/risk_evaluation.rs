//! risk_evaluation — 风险规则评估编排（change `add-cta-investigation-evidence-loop` Task 6）。
//!
//! 职责（design D6）：
//! - **可见性先行**：所有输入事实先经 `canonical_exchange_row_filter!()`（单源谓词）
//!   ∩ 调用者 `exchange_events` 三态可见集装载；派生锚（候选/片段/运行/原件）按各自
//!   资源类型可见集求交。可见集为空 / 可用锚缺失 ⇒ 结果标 `inputStatus=incomplete`
//!   （「输入不完整」），**绝不以隐藏记录数量/候选缺失推断存在**（Review Focus 4）。
//! - **授权实际读写集**：evaluate = 读 risk_rules 配置行 + 建 risk_findings 行
//!   （`common::permissions::require_resource_access_with_mode`；写径行 OA 锚点 =
//!   crud create 同语义）。
//! - **字段载体**：finding 落 `zc_id_even-issue`（`RF-` 码）；severity `lk_severity →
//!   zc_id_leve-severity`、category `ck_category → zc_id_cate-issue`（字典行只由种子
//!   供给，缺失 ⇒ NULL + `degrade` 显式披露，不伪造）；规则版本/参数/输入事实/片段/
//!   窗口/金额/耗时写 timeline（**对象**形态——canonical 判据要求数组 ⇒ 风险行永不
//!   满足 canonical 谓词）；初始状态 `risk-new` 经主状态桥唯一写径（`zc_id_stus-event`
//!   族行缺失 ⇒ 桥跳过 + 披露）。Task 7 实现后续迁移。
//! - **派生 DTO**：confidence / evidenceStrength 不落列，逐读从已关联事实/证据派生；
//!   输入事实对调用者不再可见 ⇒ `inputStatus=incomplete`（不披露隐藏计数）。
//! - **与 causal `derive-rules` 完全分离**：不同端点、不同配置载体（`RR-` @
//!   `zc_id_form-mapping`）、不合并权重或阈值。

use std::collections::{BTreeMap, BTreeSet};

use common::AliothError;
use rust_decimal::Decimal;
use serde::Serialize;
use sqlx::{PgPool, Row};

/// canonical 谓词 + 模拟行隔离单源（ingest 宏；"正式交易事实" 判别与 Task 2.8 隔离的唯一依据）。
use alioth_service_exchange_ingest::{
    canonical_exchange_row_filter, canonical_statement_row_filter, simulated_row_exclusion,
};

use crate::models::{RiskFinding, RiskRuleConfig};
use crate::repositories::{self, DictTable};
use crate::risk_rules::{
    detect_amount_splitting, detect_circular_return, detect_cross_document_contradiction,
    detect_rapid_pass_through, FactProvenanceInfo, RiskInputFact, RiskRuleKind, RuleMatch,
    RuleParams, RISK_FACT_CAP, RULE_ENGINE_VERSION,
};
use crate::services::{RESOURCE_RISK_FINDINGS, RESOURCE_RISK_RULES};

/// 生命周期初始状态码（Task 6 只落初始态；迁移流 = Task 7 状态机）。
pub const STATUS_RISK_NEW: &str = "risk-new";

// ── DTO（wire：camelCase + id string 承载）───────────────────────────────────

/// 单类规则目录项（内建元数据 + 当前配置版本）。
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RiskRuleCatalogEntry {
    pub kind: &'static str,
    pub label: &'static str,
    pub category_code: &'static str,
    pub default_severity_code: &'static str,
    pub default_params: serde_json::Value,
    /// 当前配置（无 ⇒ null；目录展示默认参数）。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub config: Option<RiskRuleConfigDto>,
    /// 历史配置版本数（版本不覆盖，审计可见）。
    pub config_count: u32,
}

/// 规则配置 DTO。
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RiskRuleConfigDto {
    #[serde(with = "common::serde_zuid")]
    pub id: i64,
    pub code: Option<String>,
    pub kind: &'static str,
    pub version: u32,
    pub params: serde_json::Value,
    pub severity_code: String,
    pub enabled: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub created_at: Option<String>,
}

/// 目录响应。
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RiskRuleCatalogDto {
    pub rule_engine_version: u32,
    pub rules: Vec<RiskRuleCatalogEntry>,
}

/// 差异项 wire 形态（跨文档矛盾）。
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FindingDifference {
    pub field: &'static str,
    pub old_value: String,
    pub new_value: String,
}

/// 风险发现 DTO（severity / confidence / evidenceStrength 三概念分离；后两者派生）。
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RiskFindingDto {
    #[serde(with = "common::serde_zuid")]
    pub id: i64,
    pub code: Option<String>,
    pub kind: &'static str,
    /// 规则版本（finding 落库版本，可复算键）。
    pub rule_version: u32,
    /// 命中时参数快照。
    pub params: serde_json::Value,
    /// 严重度码（确定性输出；`lk_severity` 解析码）。
    pub severity_code: String,
    /// 严重度字典行 id（解析成功才有；string 承载）。
    #[serde(
        with = "common::serde_zuid::opt",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub severity_id: Option<i64>,
    pub severity_resolved: bool,
    pub category_code: &'static str,
    pub category_resolved: bool,
    /// 站内生命周期状态码（桥读值；初始 `risk-new`；未供给 ⇒ null）。
    pub status: Option<String>,
    pub status_resolved: bool,
    /// 依据失效标记（修正事实 ⇒ basis-changed；`basis_invalidation` 写入）。
    pub basis_status: Option<&'static str>,
    /// v1 语义依据披露（`RiskRuleKind::semantic_basis`；reconstructed-v1 = 路径由
    /// 收款锚交替重构，方向未建模——读者可自发现本体分辨重构视图与已证方向边）。
    pub semantic_basis: &'static str,
    /// 输入事实 id（string 承载；**只含对调用者可见的事实**）。
    pub input_fact_ids: Vec<String>,
    /// 双方片段（矛盾；string 承载）。
    pub fragment_ids: Vec<String>,
    /// 主体路径。
    pub subject_path: Vec<String>,
    /// 窗口（YYYY-MM-DD 对）。
    pub window: Option<(String, String)>,
    /// 耗时秒。
    pub elapsed_seconds: Option<i64>,
    /// 金额真值（字符串承载十进制）。
    pub amounts: Vec<String>,
    /// 差异清单（矛盾）。
    pub differences: Vec<FindingDifference>,
    /// 自然语言理由。
    pub reason: Option<String>,
    /// 派生：推导置信度（0.0–1.0；可见输入锚完整性）。
    pub confidence: f64,
    /// 派生：证据强度（strong / partial / weak）。
    pub evidence_strength: &'static str,
    /// 输入完整性（complete | incomplete）。
    pub input_status: &'static str,
    pub created_at: String,
}

/// 评估响应。
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RiskEvaluationDto {
    #[serde(with = "common::serde_zuid")]
    pub rule_config_id: i64,
    pub kind: &'static str,
    pub rule_version: u32,
    /// `complete` | `incomplete`（输入不完整 ⇒ 零 findings，绝不以缺失推断无风险）。
    pub input_status: &'static str,
    /// 参与评估的可见事实数（可见计数可披露；隐藏计数绝不出现）。
    pub evaluated_fact_count: usize,
    pub findings: Vec<RiskFindingDto>,
    /// 显式降级（字典行缺失/截断/输入不完整原因；真实可见，不伪造成功）。
    pub degrade: Vec<String>,
    /// 本期未建模面（显式声明；与交易链 unavailable 同口径）。
    pub unavailable: Vec<&'static str>,
}

/// 发现列表页（crud list 信封形状，共享 transport 消费）。
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RiskFindingsPage {
    pub items: Vec<RiskFindingDto>,
    pub total: i64,
}

/// 配置创建请求（typed params JSON + 可选严重度码/启停；任意脚本字段 ⇒ 400）。
#[derive(Debug, Clone, Default, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CreateRiskRuleRequest {
    pub kind: Option<String>,
    #[serde(default)]
    pub params: Option<serde_json::Value>,
    #[serde(default)]
    pub severity_code: Option<String>,
    #[serde(default)]
    pub enabled: Option<bool>,
}

/// 发现列表查询。
#[derive(Debug, Clone, Default, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RiskFindingsQuery {
    pub kind: Option<String>,
    pub limit: Option<u32>,
}

// ── 事实装载（可见集先行）────────────────────────────────────────────────────

/// canonical 事实读行（列白名单；date = 标量真值文本）。
/// 两种载体：事件族行带 timeline JSON（步骤真值 Rust 侧单源解析）；
/// statement 叶行无 timeline，金额真值内联 `amount_mark`（income/outgo 标量）。
#[derive(Debug, sqlx::FromRow)]
struct FactRow {
    id: i64,
    code: Option<String>,
    date: Option<String>,
    fk_subject: Option<i64>,
    ak_source: Option<Vec<i64>>,
    timeline: Option<serde_json::Value>,
    amount_mark: Option<String>,
}

/// canonical 事实载体 union（事件族 + statement 叶）——与 exchange-spacetime
/// `chain_fact_rows` 同构的三段 union：晋级写径（`materialize_exchange_fact`）只落
/// statement 叶（income/outgo 标量真值），事件族行由其他写径供给；风险输入面
/// MUST 同时覆盖两类载体，否则 statement 叶事实对规则恒不可见（D11 E2E 实测）。
/// 金额口径：statement 叶无步骤真值，取 GREATEST(income, outgo)（单向事实 = 该向金额；
/// 双向事实 = 主流向）。`$event_rows` / `$stmt_rows` 由调用方注入可见集谓词。
macro_rules! canonical_fact_union {
    ($event_rows:literal, $voucher_rows:literal, $order_rows:literal) => {
        concat!(
            r#"SELECT e.id, e.code, COALESCE(trim_scale(d.mark)::text, to_char(d.date, 'YYYYMMDD')) AS date, e.fk_subject, e.ak_source,
                      e.timeline, NULL::text AS amount_mark
               FROM isahl.zc_id_event e
               LEFT JOIN isahl."zc_id_scal-date" d ON d.id = e.qk_date
              WHERE e.deleted_at IS NULL
                AND "#,
            canonical_exchange_row_filter!(),
            " AND ",
            simulated_row_exclusion!("e.code"),
            $event_rows,
            r#"
              UNION ALL
              SELECT s.id, s.code, COALESCE(trim_scale(d.mark)::text, to_char(d.date, 'YYYYMMDD')) AS date, s.fk_subject, s.ak_source,
                     NULL::jsonb AS timeline,
                     GREATEST(COALESCE(i.mark, 0), COALESCE(o.mark, 0))::text AS amount_mark
               FROM isahl."zc_id_stat-smt-voucher" s
               LEFT JOIN isahl."zc_id_scal-date" d ON d.id = s.qk_date
               LEFT JOIN isahl."zc_id_scal-common" i ON i.id = s.qk_income
               LEFT JOIN isahl."zc_id_scal-common" o ON o.id = s.qk_outgo
              WHERE s.deleted_at IS NULL
                AND "#,
            canonical_statement_row_filter!(),
            " AND ",
            simulated_row_exclusion!("s.code"),
            $voucher_rows,
            r#"
              UNION ALL
              SELECT t.id, t.code, COALESCE(trim_scale(d.mark)::text, to_char(d.date, 'YYYYMMDD')) AS date, t.fk_subject, t.ak_source,
                     NULL::jsonb AS timeline, NULL::text AS amount_mark
               FROM isahl."zc_id_stat-trade_order" t
               LEFT JOIN isahl."zc_id_scal-date" d ON d.id = t.qk_date
              WHERE t.deleted_at IS NULL
                AND "#,
            canonical_statement_row_filter!(),
            " AND ",
            simulated_row_exclusion!("t.code"),
            $order_rows
        )
    };
}

/// 装载**可见** canonical 事实（canonical 谓词 ∩ 可见集；subject_scope 下推）。
///
/// 返回 (facts, truncated)：truncated = 可见事实超上限被截断（degrade 披露，
/// 绝不把截断集呈现为全量）。
async fn load_visible_facts(
    pool: &PgPool,
    events_visible: Option<&[i64]>,
    statements_visible: Option<&[i64]>,
    subject_scope: Option<&[i64]>,
) -> Result<(Vec<RiskInputFact>, bool), AliothError> {
    let rows: Vec<FactRow> = sqlx::query_as(concat!(
        canonical_fact_union!(
            r#"
                AND ($2::boolean OR e.id = ANY($1))
                AND ($3::int8[] IS NULL OR e.fk_subject = ANY($3))"#,
            r#"
                AND ($5::boolean OR s.id = ANY($4))
                AND ($3::int8[] IS NULL OR s.fk_subject = ANY($3))"#,
            r#"
                AND ($5::boolean OR t.id = ANY($4))
                AND ($3::int8[] IS NULL OR t.fk_subject = ANY($3))"#
        ),
        r#"
            ORDER BY id
            LIMIT $6"#
    ))
    .bind(events_visible)
    .bind(events_visible.is_none())
    .bind(subject_scope)
    .bind(statements_visible)
    .bind(statements_visible.is_none())
    .bind(RISK_FACT_CAP as i64 + 1)
    .fetch_all(pool)
    .await
    .map_err(AliothError::from_sqlx)?;
    let truncated = rows.len() > RISK_FACT_CAP;
    let facts = finalize_fact_rows(pool, rows).await?;
    Ok((facts, truncated))
}

/// 按 id 装载事实（只返回**可见** canonical 行——不可见 id 与不存在同形）。
async fn load_facts_by_ids(
    pool: &PgPool,
    ids: &[i64],
    events_visible: Option<&[i64]>,
    statements_visible: Option<&[i64]>,
) -> Result<Vec<RiskInputFact>, AliothError> {
    if ids.is_empty() {
        return Ok(Vec::new());
    }
    let rows: Vec<FactRow> = sqlx::query_as(concat!(
        canonical_fact_union!(
            r#"
                AND e.id = ANY($1)
                AND ($2::boolean OR e.id = ANY($3))"#,
            r#"
                AND s.id = ANY($1)
                AND ($5::boolean OR s.id = ANY($4))"#,
            r#"
                AND t.id = ANY($1)
                AND ($5::boolean OR t.id = ANY($4))"#
        ),
        r#"
            ORDER BY id"#
    ))
    .bind(ids)
    .bind(events_visible.is_none())
    .bind(events_visible)
    .bind(statements_visible)
    .bind(statements_visible.is_none())
    .fetch_all(pool)
    .await
    .map_err(AliothError::from_sqlx)?;
    finalize_fact_rows(pool, rows).await
}

/// timeline 解析 + 金额真值批量装载（`parse_canonical_timeline` 单源；禁止 qk_* 直接算术）。
async fn finalize_fact_rows(
    pool: &PgPool,
    rows: Vec<FactRow>,
) -> Result<Vec<RiskInputFact>, AliothError> {
    let mut amount_ids: BTreeSet<i64> = BTreeSet::new();
    let mut parsed: Vec<(RiskInputFact, Vec<Option<i64>>, Option<String>)> =
        Vec::with_capacity(rows.len());
    for row in rows {
        // 事件族行：timeline 解析失败 = 读侧数据质量缺陷：该事实按「金额/时间缺口」排除出
        // 可用集（不 panic、不静默当完整事实）。statement 叶行（timeline NULL）：金额走
        // 内联 `amount_mark`（GREATEST(income, outgo) 标量真值）。
        let steps = match row.timeline.as_ref() {
            Some(timeline) => {
                match alioth_service_exchange_ingest::canonical_fact::parse_canonical_timeline(
                    timeline,
                ) {
                    Ok(steps) => steps,
                    Err(_) => continue,
                }
            }
            None => Vec::new(),
        };
        let mut at_min: Option<chrono::DateTime<chrono::Utc>> = None;
        let mut step_amounts: Vec<Option<i64>> = Vec::with_capacity(steps.len());
        for step in &steps {
            let at = chrono::DateTime::parse_from_rfc3339(&step.at)
                .ok()
                .map(|t| t.with_timezone(&chrono::Utc));
            if let Some(t) = at {
                at_min = Some(at_min.map_or(t, |cur| cur.min(t)));
            }
            if let Some(a) = step.amount_id {
                amount_ids.insert(a);
            }
            step_amounts.push(step.amount_id);
        }
        parsed.push((
            RiskInputFact {
                fact_id: row.id,
                code: row.code.clone(),
                subject_id: row.fk_subject,
                date: row.date.and_then(|d| d.trim().parse::<i64>().ok()),
                at: at_min,
                amount: None,
                source_ids: row.ak_source.unwrap_or_default(),
            },
            step_amounts,
            row.amount_mark,
        ));
    }
    // 金额真值：一次批量装 `zc_id_scal-amount`（标量引用只经真值列计算）。
    let marks: BTreeMap<i64, Decimal> = if amount_ids.is_empty() {
        BTreeMap::new()
    } else {
        let ids: Vec<i64> = amount_ids.into_iter().collect();
        let rows: Vec<(i64, Decimal)> =
            sqlx::query_as(r#"SELECT id, mark FROM isahl."zc_id_scal-amount" WHERE id = ANY($1)"#)
                .bind(&ids)
                .fetch_all(pool)
                .await
                .map_err(AliothError::from_sqlx)?;
        rows.into_iter().collect()
    };
    let mut facts = Vec::with_capacity(parsed.len());
    for (mut fact, step_amounts, amount_mark) in parsed {
        // 金额合计 = 全部步骤都有真值且**真值行存在**时 SUM；任一步骤缺金额引用或
        // 引用的 `zc_id_scal-amount` 行缺失（悬挂标量）⇒ None（缺口事实不参与金额规则，
        // 绝不以 0 填充——0 金额事实会混入 minCount/窗口，把缺口记录垫成发现）。
        // statement 叶（无 timeline）：金额 = 内联标量真值（解析失败按缺口处理）。
        let complete = !step_amounts.is_empty()
            && step_amounts
                .iter()
                .all(|a| a.map(|id| marks.contains_key(&id)).unwrap_or(false));
        fact.amount = if complete {
            Some(
                step_amounts
                    .iter()
                    .map(|a| {
                        marks
                            .get(&a.expect("complete ⇒ Some"))
                            .copied()
                            .expect("complete 判定已确认真值行存在（fail-visible 防御）")
                    })
                    .sum(),
            )
        } else if step_amounts.is_empty() {
            amount_mark
                .as_deref()
                .and_then(|m| rust_decimal::Decimal::from_str_exact(m.trim()).ok())
        } else {
            None
        };
        facts.push(fact);
    }
    facts.sort_by_key(|f| f.fact_id);
    Ok(facts)
}

/// 事实来源链（候选 → 片段 + 运行 → 原件；逐跳只经**可见**行解析——与交易链同口径）。
async fn load_provenance(
    pool: &PgPool,
    fact_ids: &[i64],
    candidate_visible: Option<&[i64]>,
    fragment_visible: Option<&[i64]>,
    run_visible: Option<&[i64]>,
    artifact_visible: Option<&[i64]>,
) -> Result<BTreeMap<i64, FactProvenanceInfo>, AliothError> {
    if fact_ids.is_empty() {
        return Ok(BTreeMap::new());
    }
    let fact_texts: Vec<String> = fact_ids.iter().map(|f| f.to_string()).collect();
    // 候选（promoted；factId 指向链上事实）。
    let cand_rows: Vec<(i64, serde_json::Value)> = sqlx::query_as(
        // ext-adapter 载体（migrate-extraction-store-to-ext-adapter）：候选行已出 isahl。
        r#"SELECT id, timeline FROM ext_cta_extract.candidate_fact
            WHERE deleted_at IS NULL
              AND ($2::boolean OR id = ANY($1))
              AND timeline->>'factId' = ANY($3)
              AND timeline->>'reviewStatus' = 'promoted'
            ORDER BY id"#,
    )
    .bind(candidate_visible)
    .bind(candidate_visible.is_none())
    .bind(&fact_texts)
    .fetch_all(pool)
    .await
    .map_err(AliothError::from_sqlx)?;
    let mut by_fact: BTreeMap<i64, FactProvenanceInfo> = BTreeMap::new();
    let mut fragment_ids: Vec<i64> = Vec::new();
    let mut run_ids: Vec<i64> = Vec::new();
    for (_cand_id, timeline) in cand_rows {
        let Some(raw_fact) = timeline.get("factId").and_then(|v| v.as_str()) else {
            continue;
        };
        let Ok(fact_id) = raw_fact.parse::<i64>() else {
            continue;
        };
        let run_id = timeline
            .get("runId")
            .and_then(|v| v.as_str())
            .and_then(|s| s.parse::<i64>().ok());
        let fragments: Vec<i64> = timeline
            .get("fragmentIds")
            .and_then(|v| v.as_array())
            .map(|items| {
                items
                    .iter()
                    .filter_map(|v| v.as_str().and_then(|s| s.parse::<i64>().ok()))
                    .collect()
            })
            .unwrap_or_default();
        fragment_ids.extend(&fragments);
        if let Some(r) = run_id {
            run_ids.push(r);
        }
        let entry = by_fact.entry(fact_id).or_default();
        entry.fragment_ids.extend(fragments);
        if entry.run_id.is_none() {
            entry.run_id = run_id;
        }
    }
    // 片段（只装可见行；不可见片段引用不出现——不泄露存在性）。
    let visible_fragments: BTreeSet<i64> = if fragment_ids.is_empty() {
        BTreeSet::new()
    } else {
        sqlx::query(
            r#"SELECT id FROM ext_cta_extract.content_fragment
                WHERE deleted_at IS NULL
                  AND ($2::boolean OR id = ANY($1))
                  AND id = ANY($3)"#,
        )
        .bind(fragment_visible)
        .bind(fragment_visible.is_none())
        .bind(&fragment_ids)
        .fetch_all(pool)
        .await
        .map_err(AliothError::from_sqlx)?
        .into_iter()
        .map(|r| r.try_get::<i64, _>(0))
        .collect::<Result<BTreeSet<_>, _>>()
        .map_err(AliothError::from_sqlx)?
    };
    // 运行 → 原件（meta.pipeline.artifactId；run 行只装可见行）。
    let mut artifact_ids: Vec<i64> = Vec::new();
    if !run_ids.is_empty() {
        let run_rows: Vec<(i64, serde_json::Value)> = sqlx::query_as(
            r#"SELECT id, meta FROM ext_cta_extract.extraction_run
                WHERE deleted_at IS NULL
                  AND ($2::boolean OR id = ANY($1))
                  AND id = ANY($3)"#,
        )
        .bind(run_visible)
        .bind(run_visible.is_none())
        .bind(&run_ids)
        .fetch_all(pool)
        .await
        .map_err(AliothError::from_sqlx)?;
        for (id, meta) in run_rows {
            let artifact = meta
                .get("pipeline")
                .and_then(|p| p.get("artifactId"))
                .and_then(|v| v.as_str())
                .and_then(|s| s.parse::<i64>().ok());
            if let Some(a) = artifact {
                artifact_ids.push(a);
            }
            for entry in by_fact.values_mut() {
                if entry.run_id == Some(id) {
                    entry.artifact_id = artifact;
                }
            }
        }
    }
    // 原件回执（source_artifacts 可见集交集——隐藏/悬挂原件 ⇒ 不可见）。
    let visible_artifacts: BTreeSet<i64> = if artifact_ids.is_empty() {
        BTreeSet::new()
    } else {
        sqlx::query(
            r#"SELECT id FROM ext_cta_source.source_artifact
                WHERE deleted_at IS NULL
                  AND ($2::boolean OR id = ANY($1))
                  AND id = ANY($3)"#,
        )
        .bind(artifact_visible)
        .bind(artifact_visible.is_none())
        .bind(&artifact_ids)
        .fetch_all(pool)
        .await
        .map_err(AliothError::from_sqlx)?
        .into_iter()
        .map(|r| r.try_get::<i64, _>(0))
        .collect::<Result<BTreeSet<_>, _>>()
        .map_err(AliothError::from_sqlx)?
    };
    // 原件不可见 ⇒ 该跳不可解析（artifact 清空——不披露存在性）。
    for entry in by_fact.values_mut() {
        if let Some(a) = entry.artifact_id {
            if !visible_artifacts.contains(&a) {
                entry.artifact_id = None;
            }
        }
        entry.fragment_ids.retain(|f| visible_fragments.contains(f));
    }
    Ok(by_fact)
}

// ── 派生 DTO（confidence / evidenceStrength；不落列，逐读派生）───────────────

/// 置信度 = 可见输入的锚完整性（金额+时间 1.0 / 单锚 0.5 / 不可见 0），两位小数。
fn derive_confidence(input_fact_ids: &[i64], facts: &BTreeMap<i64, &RiskInputFact>) -> f64 {
    if input_fact_ids.is_empty() {
        return 0.0;
    }
    let total = input_fact_ids.len() as f64;
    let score: f64 = input_fact_ids
        .iter()
        .map(|id| match facts.get(id) {
            Some(f) => match (f.amount.is_some(), f.at.is_some()) {
                (true, true) => 1.0,
                (true, false) | (false, true) => 0.5,
                (false, false) => 0.0,
            },
            None => 0.0,
        })
        .sum();
    (score / total * 100.0).round() / 100.0
}

/// 证据强度：strong = 全部输入可见且各有来源/片段；partial = 至少一条；weak = 零。
fn derive_evidence_strength(
    input_fact_ids: &[i64],
    facts: &BTreeMap<i64, &RiskInputFact>,
    provenance: &BTreeMap<i64, FactProvenanceInfo>,
) -> &'static str {
    let mut linked = 0usize;
    let mut visible = 0usize;
    for id in input_fact_ids {
        let Some(f) = facts.get(id) else {
            continue;
        };
        visible += 1;
        let has_source = !f.source_ids.is_empty()
            || provenance
                .get(id)
                .map(|p| !p.fragment_ids.is_empty())
                .unwrap_or(false);
        if has_source {
            linked += 1;
        }
    }
    if visible > 0 && linked == visible {
        "strong"
    } else if linked > 0 {
        "partial"
    } else {
        "weak"
    }
}

/// 输入完整性：全部存储输入对调用者可见 ⇒ complete；否则 incomplete（不披露计数）。
fn derive_input_status(
    input_fact_ids: &[i64],
    facts: &BTreeMap<i64, &RiskInputFact>,
) -> &'static str {
    if input_fact_ids.iter().all(|id| facts.contains_key(id)) {
        "complete"
    } else {
        "incomplete"
    }
}

fn strings(ids: &[i64]) -> Vec<String> {
    ids.iter().map(|i| i.to_string()).collect()
}

fn amounts_text(amounts: &[Decimal]) -> Vec<String> {
    amounts.iter().map(|a| a.normalize().to_string()).collect()
}

// ── 配置行解析 ──────────────────────────────────────────────────────────────

fn config_kind(row: &RiskRuleConfig) -> Option<RiskRuleKind> {
    RiskRuleKind::parse(row.context.as_ref()?.get("kind")?.as_str()?)
}

fn config_version(row: &RiskRuleConfig) -> u32 {
    row.context
        .as_ref()
        .and_then(|c| c.get("version"))
        .and_then(|v| v.as_u64())
        .unwrap_or(0) as u32
}

fn config_params(row: &RiskRuleConfig) -> serde_json::Value {
    row.context
        .as_ref()
        .and_then(|c| c.get("params"))
        .cloned()
        .unwrap_or(serde_json::json!({}))
}

fn config_severity_code(row: &RiskRuleConfig, kind: RiskRuleKind) -> String {
    row.context
        .as_ref()
        .and_then(|c| c.get("severityCode"))
        .and_then(|v| v.as_str())
        .filter(|s| !s.trim().is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| kind.default_severity_code().to_string())
}

fn config_to_dto(row: &RiskRuleConfig) -> Result<RiskRuleConfigDto, AliothError> {
    let kind = config_kind(row).ok_or_else(|| {
        AliothError::Internal(format!(
            "规则配置行 {} 缺少 kind（context 形状漂移；fail-visible）",
            row.id
        ))
    })?;
    Ok(RiskRuleConfigDto {
        id: row.id,
        code: row.code.clone(),
        kind: kind.as_str(),
        version: config_version(row),
        params: config_params(row),
        severity_code: config_severity_code(row, kind),
        enabled: row.active.unwrap_or(false),
        created_at: row.valid_at.map(|t| t.to_rfc3339()),
    })
}

// ── 目录 / 创建配置 ─────────────────────────────────────────────────────────

/// `GET /risk-rules`：四类内建规则目录 + 各自当前配置版本（只读）。
pub async fn risk_rule_catalog(
    pool: &PgPool,
    user_id: i64,
) -> Result<RiskRuleCatalogDto, AliothError> {
    let visible = common::ngac_org::resolve_visible_ids(pool, user_id, RESOURCE_RISK_RULES, "read")
        .await?
        .visible_ids;
    let rows = repositories::risk_rule_config_rows(pool, visible.as_deref(), None).await?;
    let mut entries = Vec::with_capacity(RiskRuleKind::all().len());
    for kind in RiskRuleKind::all() {
        let mut kind_rows: Vec<&RiskRuleConfig> = rows
            .iter()
            .filter(|r| config_kind(r) == Some(*kind))
            .collect();
        // 最新版本 = version 最大（版本递增；同版本取新 id 兜底）。
        kind_rows.sort_by_key(|r| {
            (
                std::cmp::Reverse(config_version(r)),
                std::cmp::Reverse(r.id),
            )
        });
        let config = kind_rows.first().map(|r| config_to_dto(r)).transpose()?;
        entries.push(RiskRuleCatalogEntry {
            kind: kind.as_str(),
            label: kind.label(),
            category_code: kind.category_code(),
            default_severity_code: kind.default_severity_code(),
            default_params: RuleParams::default_for(*kind),
            config,
            config_count: kind_rows.len() as u32,
        });
    }
    Ok(RiskRuleCatalogDto {
        rule_engine_version: RULE_ENGINE_VERSION,
        rules: entries,
    })
}

/// `POST /risk-rules`：为某类别创建结构化配置新版本（先授权写集，再落状态）。
///
/// 版本 = 同 kind 已有最大版本 + 1（版本历史不覆盖）；新版本成为当前配置
/// （同 kind 既有 active 行停用）；`enabled=false` ⇒ 停用版（evaluate 409）。
pub async fn create_risk_rule_config(
    pool: &PgPool,
    user_id: i64,
    standalone: bool,
    req: CreateRiskRuleRequest,
) -> Result<RiskRuleConfigDto, AliothError> {
    let kind_raw = req.kind.as_deref().unwrap_or("").trim();
    let kind = RiskRuleKind::parse(kind_raw).ok_or_else(|| {
        AliothError::BadRequest(format!(
            "未知风险规则类别 \"{kind_raw}\"（支持 amount-splitting / rapid-pass-through / \
             circular-return / cross-document-contradiction；首版不开放自定义规则）"
        ))
    })?;
    let params_raw = req.params.clone().unwrap_or(serde_json::json!({}));
    let params = RuleParams::parse_for(kind, &params_raw).map_err(AliothError::BadRequest)?;
    let severity_code = req
        .severity_code
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| kind.default_severity_code().to_string());
    let enabled = req.enabled.unwrap_or(true);

    // 授权实际写集（集合级 create；先授权再产生状态）。
    common::permissions::require_resource_access_with_mode(
        pool,
        user_id,
        RESOURCE_RISK_RULES,
        0,
        "create",
        standalone,
    )
    .await?;

    let version = repositories::risk_rule_max_version(pool, kind.as_str()).await? + 1;
    let code = format!(
        "RR-{}-v{}",
        kind.as_str().to_uppercase().replace('-', ""),
        version
    );
    let name = format!("风险规则 {} v{version}", kind.label());
    let context = serde_json::json!({
        "kind": kind.as_str(),
        "version": version,
        "engineVersion": RULE_ENGINE_VERSION,
        "params": params.to_json(),
        "severityCode": severity_code,
    });
    let id = repositories::insert_risk_rule_config(pool, &code, &name, context, enabled, user_id)
        .await?;
    repositories::deactivate_risk_rule_configs(pool, kind.as_str(), id, user_id).await?;
    // 行 OA 锚点（crud create 同语义；失败不阻断——判定仍由派生层承担）。
    let _ = common::ngac_grants::ensure_resource_oa(
        pool,
        &common::ngac_grants::ResourceOaSpec {
            o_name: format!("{RESOURCE_RISK_RULES}-{id}"),
            resource_type: RESOURCE_RISK_RULES,
            resource_id: id,
            resource_identifier: Some(&code),
            created_by: Some(user_id),
            policy_class_name: None,
        },
    )
    .await;
    let row = repositories::risk_rule_config_by_id(pool, id, None)
        .await?
        .ok_or_else(|| AliothError::Internal(format!("规则配置行 {id} 写后读缺失")))?;
    config_to_dto(&row)
}

// ── 评估 ────────────────────────────────────────────────────────────────────

/// `POST /risk-rules/{id}/evaluate`：按配置版本对**可见** canonical 事实执行确定性规则。
///
/// 流程：配置行存在 + 调用者可见 → 授权实际读写集（risk_rules read + risk_findings
/// create）→ 装载可见事实（canonical 谓词 ∩ 可见集）→ 可用锚判别（缺失 ⇒
/// `incomplete` + 零写入）→ 纯规则计算 → 逐条落 finding（载体 + 字典解析 + 初始桥）。
pub async fn evaluate_risk_rule(
    pool: &PgPool,
    user_id: i64,
    standalone: bool,
    config_id: i64,
) -> Result<RiskEvaluationDto, AliothError> {
    // 三态可见集（服务端解析；header 不作为唯一判定面）。
    let mut risk_rules_scope = None;
    let mut exchange_events_scope = None;
    let mut statements_scope = None;
    let mut candidate_scope = None;
    let mut fragment_scope = None;
    let mut run_scope = None;
    let mut artifact_scope = None;
    for (slot, resource_type) in [
        (&mut risk_rules_scope, RESOURCE_RISK_RULES),
        (&mut exchange_events_scope, "exchange_events"),
        (&mut statements_scope, "statements"),
        (&mut candidate_scope, "candidate_facts"),
        (&mut fragment_scope, "content_fragments"),
        (&mut run_scope, "extraction_runs"),
        (&mut artifact_scope, "source_artifacts"),
    ] {
        *slot = common::ngac_org::resolve_visible_ids(pool, user_id, resource_type, "read")
            .await?
            .visible_ids;
    }

    // 配置行：缺失/不可见 ⇒ 404（不泄露存在性）。
    let row = repositories::risk_rule_config_by_id(pool, config_id, risk_rules_scope.as_deref())
        .await?
        .ok_or_else(|| {
            AliothError::NotFound(format!("{RESOURCE_RISK_RULES} {config_id} 不存在"))
        })?;
    let kind = config_kind(&row).ok_or_else(|| {
        AliothError::Internal(format!("规则配置行 {config_id} 缺少 kind（fail-visible）"))
    })?;
    if !row.active.unwrap_or(false) {
        return Err(AliothError::Conflict(format!(
            "规则配置 {config_id} 已停用（enabled=false）；启用须创建新版本配置"
        )));
    }

    // 授权实际读写集：读配置行 + 建发现行（先授权，再产生状态）。
    common::permissions::require_resource_access_with_mode(
        pool,
        user_id,
        RESOURCE_RISK_RULES,
        config_id,
        "read",
        standalone,
    )
    .await?;
    common::permissions::require_resource_access_with_mode(
        pool,
        user_id,
        RESOURCE_RISK_FINDINGS,
        0,
        "create",
        standalone,
    )
    .await?;

    let params = RuleParams::parse_for(kind, &config_params(&row))
        .map_err(|e| AliothError::Internal(format!("配置行参数形状漂移：{e}")))?;
    let severity_code = config_severity_code(&row, kind);

    // 可见事实装载（canonical 谓词 ∩ 可见集；subject_scope 参数在装载层下推）。
    let (facts, truncated) = load_visible_facts(
        pool,
        exchange_events_scope.as_deref(),
        statements_scope.as_deref(),
        params.subject_scope(),
    )
    .await?;
    let fact_refs: BTreeMap<i64, &RiskInputFact> = facts.iter().map(|f| (f.fact_id, f)).collect();

    // 可用锚判别（数据完整性/五域缺失 ≠ 风险；缺口事实不参与，绝不以缺失推断无风险）。
    let usable_count = facts
        .iter()
        .filter(|f| match kind {
            RiskRuleKind::AmountSplitting => {
                f.subject_id.is_some() && f.date.is_some() && f.amount.is_some()
            }
            RiskRuleKind::RapidPassThrough | RiskRuleKind::CircularReturn => {
                f.subject_id.is_some() && f.date.is_some() && f.amount.is_some() && f.at.is_some()
            }
            RiskRuleKind::CrossDocumentContradiction => f.code.is_some(),
        })
        .count();
    if usable_count == 0 {
        // 「输入不完整」：可见集为空 / 可用锚缺失。零 findings、零推断；缺口可见披露。
        let mut degrade = degraded_notes(truncated);
        degrade.push(
            "输入不完整：可见事实缺少规则所需锚（主体/时间/金额真值）或可见集为空；\
             不以缺失或隐藏记录推断风险不存在"
                .to_string(),
        );
        return Ok(RiskEvaluationDto {
            rule_config_id: config_id,
            kind: kind.as_str(),
            rule_version: RULE_ENGINE_VERSION,
            input_status: "incomplete",
            evaluated_fact_count: facts.len(),
            findings: Vec::new(),
            degrade,
            unavailable: unavailable_notes(),
        });
    }

    // 来源链（矛盾规则判定「跨文档」的唯一证明；其余规则空集）。
    let provenance = if kind == RiskRuleKind::CrossDocumentContradiction {
        load_provenance(
            pool,
            &facts.iter().map(|f| f.fact_id).collect::<Vec<_>>(),
            candidate_scope.as_deref(),
            fragment_scope.as_deref(),
            run_scope.as_deref(),
            artifact_scope.as_deref(),
        )
        .await?
    } else {
        BTreeMap::new()
    };

    // 纯规则计算（确定性；同输入同输出）。
    let matches: Vec<RuleMatch> = match &params {
        RuleParams::AmountSplitting(p) => detect_amount_splitting(p, &facts),
        RuleParams::RapidPassThrough(p) => detect_rapid_pass_through(p, &facts),
        RuleParams::CircularReturn(p) => detect_circular_return(p, &facts),
        RuleParams::CrossDocumentContradiction(p) => {
            detect_cross_document_contradiction(p, &facts, &provenance)
        }
    };

    // 字典解析（行只由种子供给；缺失 ⇒ NULL + 显式降级，不伪造）。
    let severity_id =
        repositories::dict_id_by_code(pool, DictTable::Severity, &severity_code).await?;
    let category_id =
        repositories::dict_id_by_code(pool, DictTable::Category, kind.category_code()).await?;
    let status_id =
        repositories::dict_id_by_code(pool, DictTable::RiskStatus, STATUS_RISK_NEW).await?;
    let mut degrade = degraded_notes(truncated);
    if severity_id.is_none() {
        degrade.push(format!(
            "严重度字典行 {code} 未供给（zc_id_leve-severity）⇒ lk_severity 落空；行由幂等种子供给",
            code = severity_code
        ));
    }
    if category_id.is_none() {
        degrade.push(format!(
            "类别字典行 {code} 未供给（zc_id_cate-issue）⇒ ck_category 落空；行由幂等种子供给",
            code = kind.category_code()
        ));
    }
    if status_id.is_none() {
        degrade.push(format!(
            "生命周期字典行 {code} 未供给（zc_id_stus-event）⇒ 初始状态桥跳过；行由幂等种子供给",
            code = STATUS_RISK_NEW
        ));
    }

    // 逐条落 finding（行级事务：行 + 状态桥同事务；OA 锚点后置 best-effort）。
    let mut finding_dtos = Vec::with_capacity(matches.len());
    for matching in &matches {
        let timeline = serde_json::json!({
            "ruleKind": matching.kind.as_str(),
            "ruleVersion": RULE_ENGINE_VERSION,
            "engineVersion": RULE_ENGINE_VERSION,
            "semanticBasis": matching.kind.semantic_basis(),
            "params": params.to_json(),
            "severityCode": severity_code,
            "inputFactIds": strings(&matching.input_fact_ids),
            "fragmentIds": strings(&matching.fragment_ids),
            "subjectPath": strings(&matching.subject_path),
            "window": matching.window.as_ref().map(|w| [w.0.clone(), w.1.clone()]),
            "elapsedSeconds": matching.elapsed_seconds,
            "amounts": amounts_text(&matching.amounts),
            "differences": matching.differences,
            "inputStatus": "complete",
        });
        let notice = format!("{}风险发现", kind.label());
        let finding_id = repositories::insert_risk_finding(
            pool,
            &notice,
            &matching.reason,
            timeline,
            severity_id,
            category_id,
            user_id,
            status_id,
        )
        .await?;
        let _ = common::ngac_grants::ensure_resource_oa(
            pool,
            &common::ngac_grants::ResourceOaSpec {
                o_name: format!("{RESOURCE_RISK_FINDINGS}-{finding_id}"),
                resource_type: RESOURCE_RISK_FINDINGS,
                resource_id: finding_id,
                resource_identifier: None,
                created_by: Some(user_id),
                policy_class_name: None,
            },
        )
        .await;
        let dto = RiskFindingDto {
            id: finding_id,
            code: Some(format!("RF-{finding_id}")),
            kind: matching.kind.as_str(),
            rule_version: RULE_ENGINE_VERSION,
            params: params.to_json(),
            severity_code: severity_code.clone(),
            severity_id,
            severity_resolved: severity_id.is_some(),
            category_code: kind.category_code(),
            category_resolved: category_id.is_some(),
            status: status_id.map(|_| STATUS_RISK_NEW.to_string()),
            status_resolved: status_id.is_some(),
            basis_status: None,
            semantic_basis: matching.kind.semantic_basis(),
            input_fact_ids: strings(&matching.input_fact_ids),
            fragment_ids: strings(&matching.fragment_ids),
            subject_path: strings(&matching.subject_path),
            window: matching.window.clone(),
            elapsed_seconds: matching.elapsed_seconds,
            amounts: amounts_text(&matching.amounts),
            differences: matching
                .differences
                .iter()
                .map(|d| FindingDifference {
                    field: d.field,
                    old_value: d.old_value.clone(),
                    new_value: d.new_value.clone(),
                })
                .collect(),
            reason: Some(matching.reason.clone()),
            confidence: derive_confidence(&matching.input_fact_ids, &fact_refs),
            evidence_strength: derive_evidence_strength(
                &matching.input_fact_ids,
                &fact_refs,
                &provenance,
            ),
            input_status: derive_input_status(&matching.input_fact_ids, &fact_refs),
            created_at: chrono::Utc::now().to_rfc3339(),
        };
        if dto.input_status == "incomplete" {
            // 不可达（输入来自可见集），fail-visible 防御。
            degrade.push(format!("发现 {} 输入状态异常（incomplete）", dto.id));
        }
        finding_dtos.push(dto);
    }

    // 确定性排序：首事实 id 升序（同输入同输出的一部分）。
    finding_dtos.sort_by(|a, b| {
        a.input_fact_ids
            .first()
            .cmp(&b.input_fact_ids.first())
            .then_with(|| a.id.cmp(&b.id))
    });

    Ok(RiskEvaluationDto {
        rule_config_id: config_id,
        kind: kind.as_str(),
        rule_version: RULE_ENGINE_VERSION,
        input_status: "complete",
        evaluated_fact_count: facts.len(),
        findings: finding_dtos,
        degrade,
        unavailable: unavailable_notes(),
    })
}

fn degraded_notes(truncated: bool) -> Vec<String> {
    let mut notes = Vec::new();
    if truncated {
        notes.push(format!(
            "可见事实超过 {RISK_FACT_CAP} 上限被截断：本结果只基于已装载数据（截断集绝不呈现为全量）"
        ));
    }
    notes
}

fn unavailable_notes() -> Vec<&'static str> {
    vec![
        "currency-difference (zc_id_scal-amount 无币种模型；跨文档币种差异不可判定)",
        "direction semantics (v1 收款锚语义；流入/流出方向 enrichment 未建模)",
    ]
}

// ── 列表 ────────────────────────────────────────────────────────────────────

/// `GET /risk-findings`：可见发现行 + 派生 DTO（severity/confidence/evidenceStrength
/// 分离；输入事实不可见 ⇒ `incomplete` 且 id 集只含可见项——不披露隐藏计数）。
pub async fn list_risk_findings(
    pool: &PgPool,
    user_id: i64,
    query: RiskFindingsQuery,
) -> Result<RiskFindingsPage, AliothError> {
    let kind = match query.kind.as_deref() {
        None | Some("") => None,
        Some(raw) => Some(
            RiskRuleKind::parse(raw)
                .ok_or_else(|| AliothError::BadRequest(format!("未知风险规则类别 \"{raw}\"")))?
                .as_str(),
        ),
    };
    let limit = query.limit.unwrap_or(100).min(500) as i64;
    let visible =
        common::ngac_org::resolve_visible_ids(pool, user_id, RESOURCE_RISK_FINDINGS, "read")
            .await?
            .visible_ids;
    // 输入事实可见性 = 调用者 exchange_events / statements 三态（派生
    // confidence/inputStatus 与 evaluate 同口径；不可见输入 ⇒ incomplete，不披露）。
    let events_visible =
        common::ngac_org::resolve_visible_ids(pool, user_id, "exchange_events", "read")
            .await?
            .visible_ids;
    let statements_visible =
        common::ngac_org::resolve_visible_ids(pool, user_id, "statements", "read")
            .await?
            .visible_ids;
    let total = repositories::risk_finding_count(pool, visible.as_deref(), kind).await?;
    let rows = repositories::risk_finding_rows(pool, visible.as_deref(), kind, limit).await?;
    if rows.is_empty() {
        return Ok(RiskFindingsPage {
            items: Vec::new(),
            total,
        });
    }

    // 存储输入事实：只解析**可见**行（不可见 id 不披露、不计数）。
    let mut input_ids: Vec<i64> = Vec::new();
    let mut parsed_rows: Vec<(
        RiskFinding,
        serde_json::Value,
        Vec<i64>,
        Option<&'static str>,
    )> = Vec::with_capacity(rows.len());
    for row in rows {
        let timeline = row.timeline.clone().unwrap_or(serde_json::Value::Null);
        let ids: Vec<i64> = timeline
            .get("inputFactIds")
            .and_then(|v| v.as_array())
            .map(|items| {
                items
                    .iter()
                    .filter_map(|v| v.as_str().and_then(|s| s.parse::<i64>().ok()))
                    .collect()
            })
            .unwrap_or_default();
        input_ids.extend(&ids);
        let basis_status = match timeline.get("basisStatus").and_then(|v| v.as_str()) {
            Some("basis-changed") => Some("basis-changed"),
            _ => None,
        };
        parsed_rows.push((row, timeline, ids, basis_status));
    }
    input_ids.sort_unstable();
    input_ids.dedup();
    let facts = load_facts_by_ids(
        pool,
        &input_ids,
        events_visible.as_deref(),
        statements_visible.as_deref(),
    )
    .await?;
    // 列表派生不重查来源链（证据引用以行内 timeline 存量为准；本行可见即其载荷可见）。
    let provenance: BTreeMap<i64, FactProvenanceInfo> = BTreeMap::new();
    let fact_refs: BTreeMap<i64, &RiskInputFact> = facts.iter().map(|f| (f.fact_id, f)).collect();
    let finding_ids: Vec<i64> = parsed_rows.iter().map(|(r, ..)| r.id).collect();
    let status_codes = repositories::risk_finding_status_codes(pool, &finding_ids).await?;

    let mut items = Vec::with_capacity(parsed_rows.len());
    for (row, timeline, ids, basis_status) in &parsed_rows {
        let Some(kind) = timeline
            .get("ruleKind")
            .and_then(|v| v.as_str())
            .and_then(RiskRuleKind::parse)
        else {
            // 形状漂移 fail-visible：跳过该行（不伪造可读行）。
            continue;
        };
        // 输入事实只披露**可见**子集（不可见 id 不出现；完整性以 inputStatus 标注）。
        let visible_ids: Vec<i64> = ids
            .iter()
            .filter(|id| fact_refs.contains_key(id))
            .copied()
            .collect();
        items.push(RiskFindingDto {
            id: row.id,
            code: row.code.clone(),
            kind: kind.as_str(),
            rule_version: timeline
                .get("ruleVersion")
                .and_then(|v| v.as_u64())
                .unwrap_or(0) as u32,
            params: timeline
                .get("params")
                .cloned()
                .unwrap_or(serde_json::json!({})),
            severity_code: timeline
                .get("severityCode")
                .and_then(|v| v.as_str())
                .map(str::to_string)
                .unwrap_or_else(|| kind.default_severity_code().to_string()),
            severity_id: row.lk_severity,
            severity_resolved: row.lk_severity.is_some(),
            category_code: kind.category_code(),
            category_resolved: row.ck_category.is_some(),
            status: status_codes.get(&row.id).cloned().filter(|s| !s.is_empty()),
            status_resolved: status_codes.contains_key(&row.id),
            basis_status: *basis_status,
            semantic_basis: kind.semantic_basis(),
            input_fact_ids: strings(&visible_ids),
            fragment_ids: timeline
                .get("fragmentIds")
                .and_then(|v| v.as_array())
                .map(|items| {
                    items
                        .iter()
                        .filter_map(|v| v.as_str().map(str::to_string))
                        .collect()
                })
                .unwrap_or_default(),
            subject_path: timeline
                .get("subjectPath")
                .and_then(|v| v.as_array())
                .map(|items| {
                    items
                        .iter()
                        .filter_map(|v| v.as_str().map(str::to_string))
                        .collect()
                })
                .unwrap_or_default(),
            window: timeline
                .get("window")
                .and_then(|v| v.as_array())
                .and_then(|items| match (items.first(), items.get(1)) {
                    (Some(a), Some(b)) => Some((
                        a.as_str().unwrap_or_default().to_string(),
                        b.as_str().unwrap_or_default().to_string(),
                    )),
                    _ => None,
                }),
            elapsed_seconds: timeline.get("elapsedSeconds").and_then(|v| v.as_i64()),
            amounts: timeline
                .get("amounts")
                .and_then(|v| v.as_array())
                .map(|items| {
                    items
                        .iter()
                        .filter_map(|v| v.as_str().map(str::to_string))
                        .collect()
                })
                .unwrap_or_default(),
            differences: Vec::new(), // 差异以行内理由 + 双方片段承载（人读优先）
            reason: row.comments.clone(),
            confidence: derive_confidence(ids, &fact_refs),
            evidence_strength: derive_evidence_strength(ids, &fact_refs, &provenance),
            input_status: derive_input_status(ids, &fact_refs),
            created_at: row.created_at.to_rfc3339(),
        });
    }
    Ok(RiskFindingsPage { items, total })
}
