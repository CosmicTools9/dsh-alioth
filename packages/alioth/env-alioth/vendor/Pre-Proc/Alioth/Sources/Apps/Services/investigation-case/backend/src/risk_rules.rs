//! risk_rules — 四类确定性风险规则（change `add-cta-investigation-evidence-loop` Task 6）。
//!
//! 语义（design D6「风险、处置与线索」+ delta「Versioned deterministic risk detection」）：
//! - **确定性**：同输入同输出（无随机、无模型打分、无外部状态）；本模块为纯函数，
//!   DB 编排见 [`crate::risk_evaluation`]。
//! - **结构化配置 + 版本**：参数为 typed structs（`deny_unknown_fields`——任意脚本/
//!   expression 字段首版 MUST 拒绝），规则引擎版本 [`RULE_ENGINE_VERSION`] 单源。
//! - **输入只来自可见 canonical facts**：[`RiskInputFact`] 由编排层在**调用者可见集**
//!   交集后装配（金额/日期为 `zc_id_scal-*` 标量真值，禁止对 `qk_*` 引用列直接算术）。
//! - **数据完整性/五域缺失 ≠ 经济犯罪风险**：规则零命中不构成「无风险」结论；
//!   输入不完整由编排层标 `incomplete`，本模块只对可用锚计算。
//! - **与 causal `derive-rules` 完全分离**：不同目录、不同配置载体、不合并权重/阈值。
//!
//! v1 语义边界（与交易链读面 `unavailable` 同口径显式声明）：
//! - canonical 事实只有单一主体锚（对手方）与单向收付语义 ⇒ 快速过手/循环回流以
//!   **收款锚交替**重构路径（`[中间, 去向]` / `[起点, 中间, 起点]`）；方向/双锚账户
//!   enrichment 未建模 ⇒ 属实显式缺口，不伪造边。

use chrono::{DateTime, NaiveDate, Utc};
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// 规则引擎版本（首版 v1；参数形状变化 ⇒ 升版， finding 携带本版本号可复算）。
pub const RULE_ENGINE_VERSION: u32 = 1;

/// 参与配对/分组规则的单事实输入上限（与交易链 `CHAIN_FACT_CAP` 同量级；
/// 超限由编排层截断并披露，绝不静默全量扫描）。
pub const RISK_FACT_CAP: usize = 500;

/// 风险规则类别（kind slug 与 `zc_id_cate-issue` 类别码一一对应；与 causal 三规则
/// 目录完全分离）。wire 形态 = slug 字符串（kebab-case 与 `as_str` 单源一致）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum RiskRuleKind {
    /// 金额分拆：同主体/对手方 + 时间窗 + 金额阈值 + 次数。
    AmountSplitting,
    /// 快速过手：流入/流出时间差 + 金额比例 + 中间主体。
    RapidPassThrough,
    /// 循环回流：有向路径起点=终点 + 金额与时间约束。
    CircularReturn,
    /// 跨文档矛盾：同一业务事实跨材料的主体/金额/时间差异。
    CrossDocumentContradiction,
}

impl RiskRuleKind {
    /// 全部四类（目录顺序 = wire 顺序，确定性）。
    pub fn all() -> &'static [RiskRuleKind] {
        &[
            RiskRuleKind::AmountSplitting,
            RiskRuleKind::RapidPassThrough,
            RiskRuleKind::CircularReturn,
            RiskRuleKind::CrossDocumentContradiction,
        ]
    }

    pub fn as_str(&self) -> &'static str {
        match self {
            Self::AmountSplitting => "amount-splitting",
            Self::RapidPassThrough => "rapid-pass-through",
            Self::CircularReturn => "circular-return",
            Self::CrossDocumentContradiction => "cross-document-contradiction",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        Self::all()
            .iter()
            .copied()
            .find(|k| k.as_str() == raw.trim())
    }

    /// 人读标签（目录/前端展示；与种子类别行 notice 同文）。
    pub fn label(&self) -> &'static str {
        match self {
            Self::AmountSplitting => "金额分拆",
            Self::RapidPassThrough => "快速过手",
            Self::CircularReturn => "循环回流",
            Self::CrossDocumentContradiction => "跨文档矛盾",
        }
    }

    /// 类别字典码（`ck_category → zc_id_cate-issue`；行由 Task 7 幂等种子供给）。
    pub fn category_code(&self) -> &'static str {
        match self {
            Self::AmountSplitting => "risk-amount-splitting",
            Self::RapidPassThrough => "risk-rapid-pass-through",
            Self::CircularReturn => "risk-circular-return",
            Self::CrossDocumentContradiction => "risk-cross-doc-contradiction",
        }
    }

    /// 默认严重度码（`lk_severity → zc_id_leve-severity` 既有行；配置可显式覆盖）。
    pub fn default_severity_code(&self) -> &'static str {
        match self {
            Self::AmountSplitting => "ncr-major",
            Self::RapidPassThrough => "ncr-major",
            Self::CircularReturn => "ncr-critical",
            Self::CrossDocumentContradiction => "ncr-general",
        }
    }

    /// 发现的 v1 语义依据披露（随 finding 落 DTO/timeline，读者可自发现本体分辨）：
    /// - `anchor-deterministic-v1`：由事实锚确定性判定（金额分拆 / 跨文档矛盾）；
    /// - `reconstructed-v1`：路径由**收款锚交替**重构（canonical 事实方向语义未建模，
    ///   快速过手 / 循环回流）——路径是重构视图而非已证方向边。
    pub fn semantic_basis(&self) -> &'static str {
        match self {
            Self::AmountSplitting | Self::CrossDocumentContradiction => "anchor-deterministic-v1",
            Self::RapidPassThrough | Self::CircularReturn => "reconstructed-v1",
        }
    }
}

// ── typed 参数（结构化配置；deny_unknown_fields = 首版不开放任意脚本）─────────

/// 金额分拆参数。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AmountSplittingParams {
    /// 主体范围（可选收窄；string 承载 id）。
    #[serde(default, with = "common::serde_zuid::opt_seq")]
    pub subject_scope: Option<Vec<i64>>,
    /// 时间窗（天；自然日闭区间）。
    #[serde(default = "default_window_days")]
    pub window_days: u32,
    /// 金额阈值（十进制真值，字符串承载；每笔 ≤ 阈值）。
    pub amount_threshold: Decimal,
    /// 次数下限（≥ 2）。
    #[serde(default = "default_min_count")]
    pub min_count: u32,
}

fn default_window_days() -> u32 {
    7
}
fn default_min_count() -> u32 {
    3
}

impl AmountSplittingParams {
    pub fn validate(&self) -> Result<(), String> {
        if self.window_days == 0 || self.window_days > 3_650 {
            return Err("windowDays 须在 1..=3650".into());
        }
        if self.amount_threshold <= Decimal::ZERO {
            return Err("amountThreshold 须 > 0".into());
        }
        if self.min_count < 2 {
            return Err("minCount 须 ≥ 2（分拆至少两笔）".into());
        }
        Ok(())
    }
}

impl Default for AmountSplittingParams {
    fn default() -> Self {
        Self {
            subject_scope: None,
            window_days: default_window_days(),
            amount_threshold: Decimal::from(100),
            min_count: default_min_count(),
        }
    }
}

/// 快速过手参数。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct RapidPassThroughParams {
    #[serde(default, with = "common::serde_zuid::opt_seq")]
    pub subject_scope: Option<Vec<i64>>,
    /// 流入/流出最大时间差（分钟）。
    #[serde(default = "default_window_minutes")]
    pub window_minutes: u32,
    /// 金额比例下限（0 < r ≤ 1；后笔 ≥ r × 前笔）。
    pub amount_ratio: Decimal,
}

fn default_window_minutes() -> u32 {
    60
}

impl RapidPassThroughParams {
    pub fn validate(&self) -> Result<(), String> {
        if self.window_minutes == 0 || self.window_minutes > 525_600 {
            return Err("windowMinutes 须在 1..=525600".into());
        }
        if self.amount_ratio <= Decimal::ZERO || self.amount_ratio > Decimal::ONE {
            return Err("amountRatio 须在 (0, 1]".into());
        }
        Ok(())
    }
}

/// 循环回流参数。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct CircularReturnParams {
    #[serde(default, with = "common::serde_zuid::opt_seq")]
    pub subject_scope: Option<Vec<i64>>,
    /// 回流最大时间差（天）。
    #[serde(default = "default_circular_window_days")]
    pub window_days: u32,
    /// 金额比例下限（0 < r ≤ 1）。
    pub amount_ratio: Decimal,
}

fn default_circular_window_days() -> u32 {
    30
}

impl CircularReturnParams {
    pub fn validate(&self) -> Result<(), String> {
        if self.window_days == 0 || self.window_days > 3_650 {
            return Err("windowDays 须在 1..=3650".into());
        }
        if self.amount_ratio <= Decimal::ZERO || self.amount_ratio > Decimal::ONE {
            return Err("amountRatio 须在 (0, 1]".into());
        }
        Ok(())
    }
}

/// 跨文档矛盾参数。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct CrossDocumentContradictionParams {
    /// 金额差异容忍（|新-旧| > tolerance 才计差异）。
    #[serde(default)]
    pub amount_tolerance: Decimal,
    /// 比较主体锚差异（默认 true）。
    #[serde(default = "default_true")]
    pub compare_subject: bool,
    /// 比较时间（`qk_date` 真值）差异（默认 true）。
    #[serde(default = "default_true")]
    pub compare_time: bool,
}

fn default_true() -> bool {
    true
}

impl CrossDocumentContradictionParams {
    pub fn validate(&self) -> Result<(), String> {
        if self.amount_tolerance < Decimal::ZERO {
            return Err("amountTolerance 须 ≥ 0".into());
        }
        Ok(())
    }
}

/// typed 参数统一形态（kind 判别；存储/读取经 JSON 往返，形状由 deny_unknown_fields 锁定）。
#[derive(Debug, Clone, PartialEq)]
pub enum RuleParams {
    AmountSplitting(AmountSplittingParams),
    RapidPassThrough(RapidPassThroughParams),
    CircularReturn(CircularReturnParams),
    CrossDocumentContradiction(CrossDocumentContradictionParams),
}

impl RuleParams {
    /// 类别默认参数（目录展示；配置未显式给参时同形校验）。
    pub fn default_for(kind: RiskRuleKind) -> serde_json::Value {
        match kind {
            RiskRuleKind::AmountSplitting => {
                serde_json::to_value(AmountSplittingParams::default()).expect("默认参数序列化")
            }
            RiskRuleKind::RapidPassThrough => serde_json::to_value(RapidPassThroughParams {
                subject_scope: None,
                window_minutes: default_window_minutes(),
                amount_ratio: Decimal::new(9, 1),
            })
            .expect("默认参数序列化"),
            RiskRuleKind::CircularReturn => serde_json::to_value(CircularReturnParams {
                subject_scope: None,
                window_days: default_circular_window_days(),
                amount_ratio: Decimal::new(9, 1),
            })
            .expect("默认参数序列化"),
            RiskRuleKind::CrossDocumentContradiction => {
                serde_json::to_value(CrossDocumentContradictionParams::default())
                    .expect("默认参数序列化")
            }
        }
    }

    /// 按类别解析参数（未知字段/形状不符 ⇒ Err（编排层转 400））。
    pub fn parse_for(kind: RiskRuleKind, raw: &serde_json::Value) -> Result<Self, String> {
        let params = match kind {
            RiskRuleKind::AmountSplitting => {
                let mut p: AmountSplittingParams = serde_json::from_value(raw.clone())
                    .map_err(|e| format!("amount-splitting 参数非法：{e}"))?;
                if p.amount_threshold.is_zero() && raw.get("amountThreshold").is_none() {
                    p.amount_threshold = Decimal::from(100);
                }
                RuleParams::AmountSplitting(p)
            }
            RiskRuleKind::RapidPassThrough => {
                let mut p: RapidPassThroughParams = serde_json::from_value(raw.clone())
                    .map_err(|e| format!("rapid-pass-through 参数非法：{e}"))?;
                if p.amount_ratio.is_zero() && raw.get("amountRatio").is_none() {
                    p.amount_ratio = Decimal::new(9, 1);
                }
                RuleParams::RapidPassThrough(p)
            }
            RiskRuleKind::CircularReturn => {
                let mut p: CircularReturnParams = serde_json::from_value(raw.clone())
                    .map_err(|e| format!("circular-return 参数非法：{e}"))?;
                if p.amount_ratio.is_zero() && raw.get("amountRatio").is_none() {
                    p.amount_ratio = Decimal::new(9, 1);
                }
                RuleParams::CircularReturn(p)
            }
            RiskRuleKind::CrossDocumentContradiction => {
                let p: CrossDocumentContradictionParams = serde_json::from_value(raw.clone())
                    .map_err(|e| format!("cross-document-contradiction 参数非法：{e}"))?;
                RuleParams::CrossDocumentContradiction(p)
            }
        };
        params.validate()?;
        Ok(params)
    }

    pub fn validate(&self) -> Result<(), String> {
        match self {
            Self::AmountSplitting(p) => p.validate(),
            Self::RapidPassThrough(p) => p.validate(),
            Self::CircularReturn(p) => p.validate(),
            Self::CrossDocumentContradiction(p) => p.validate(),
        }
    }

    pub fn to_json(&self) -> serde_json::Value {
        match self {
            Self::AmountSplitting(p) => serde_json::to_value(p).expect("typed 参数序列化"),
            Self::RapidPassThrough(p) => serde_json::to_value(p).expect("typed 参数序列化"),
            Self::CircularReturn(p) => serde_json::to_value(p).expect("typed 参数序列化"),
            Self::CrossDocumentContradiction(p) => {
                serde_json::to_value(p).expect("typed 参数序列化")
            }
        }
    }

    /// 主体范围（可选；三态语义与观察筛选一致）。
    pub fn subject_scope(&self) -> Option<&[i64]> {
        match self {
            Self::AmountSplitting(p) => p.subject_scope.as_deref(),
            Self::RapidPassThrough(p) => p.subject_scope.as_deref(),
            Self::CircularReturn(p) => p.subject_scope.as_deref(),
            Self::CrossDocumentContradiction(_) => None,
        }
    }
}

impl Default for CrossDocumentContradictionParams {
    fn default() -> Self {
        Self {
            amount_tolerance: Decimal::ZERO,
            compare_subject: default_true(),
            compare_time: default_true(),
        }
    }
}

// ── 输入/输出形状 ────────────────────────────────────────────────────────────

/// 单条输入事实（编排层在**可见集**交集后装配；金额/日期 = 标量真值）。
#[derive(Debug, Clone)]
pub struct RiskInputFact {
    pub fact_id: i64,
    pub code: Option<String>,
    /// 主体锚（对手方；`fk_subject`）。
    pub subject_id: Option<i64>,
    /// 发生日（`zc_id_scal-date.mark`，yyyymmdd 数值）。
    pub date: Option<i64>,
    /// timeline 最早步骤时间（RFC3339 真值）。
    pub at: Option<DateTime<Utc>>,
    /// 金额合计（全部步骤都带金额真值时 = SUM；否则 None＝金额缺口）。
    pub amount: Option<Decimal>,
    /// 来源文件锚（`ak_source`）。
    pub source_ids: Vec<i64>,
}

/// 差异项（跨文档矛盾；raw=原文本，normalized=十进制真值文本）。
#[derive(Debug, Clone, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct ValueDiff {
    pub field: &'static str,
    pub old_value: String,
    pub new_value: String,
}

/// 跨文档矛盾的来源链（编排层在可见集内解析；缺链 ⇒ 无条目）。
#[derive(Debug, Clone, Default)]
pub struct FactProvenanceInfo {
    pub fragment_ids: Vec<i64>,
    /// 抽取运行 id（可见行）。
    pub run_id: Option<i64>,
    /// 原件回执 id（仅当候选→运行→原件三跳自可见行解析成功时存在）。
    pub artifact_id: Option<i64>,
}

/// 单条规则命中（确定性；编排层转 finding 行）。
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RuleMatch {
    pub kind: RiskRuleKind,
    /// 输入事实（有序：分拆=窗口序，过手/回流=时间序，矛盾=版本序）。
    #[serde(with = "common::serde_zuid::seq")]
    pub input_fact_ids: Vec<i64>,
    /// 主体路径（分拆=[主体]；过手=[中间,去向]；回流=[起点,中间,起点]；矛盾=[]）。
    pub subject_path: Vec<i64>,
    /// 窗口（YYYY-MM-DD 文本对）。
    pub window: Option<(String, String)>,
    /// 耗时秒（过手/回流）。
    pub elapsed_seconds: Option<i64>,
    /// 金额真值（有序；wire 字符串承载）。
    pub amounts: Vec<Decimal>,
    /// 双方片段（矛盾）。
    #[serde(with = "common::serde_zuid::seq")]
    pub fragment_ids: Vec<i64>,
    /// 差异清单（矛盾）。
    pub differences: Vec<ValueDiff>,
    /// 自然语言理由（人读；入 comments）。
    pub reason: String,
}

// ── 日期工具（yyyymmdd 数值口径 = `zc_id_scal-date.mark`）────────────────────

pub(crate) fn day_text(date: i64) -> String {
    let year = date / 10_000;
    let month = (date / 100) % 100;
    let day = date % 100;
    format!("{year:04}-{month:02}-{day:02}")
}

pub(crate) fn parse_day_value(date: i64) -> Option<NaiveDate> {
    NaiveDate::from_ymd_opt(
        (date / 10_000) as i32,
        ((date / 100) % 100) as u32,
        (date % 100) as u32,
    )
}

pub(crate) fn days_between(from: i64, to: i64) -> Option<i64> {
    match (parse_day_value(from), parse_day_value(to)) {
        (Some(f), Some(t)) => Some((t - f).num_days()),
        _ => None,
    }
}

fn in_scope(scope: Option<&[i64]>, subject: i64) -> bool {
    match scope {
        None => true,
        Some(ids) => ids.contains(&subject),
    }
}

fn fmt_amount(amount: Decimal) -> String {
    amount.normalize().to_string()
}

// ── 1) 金额分拆 ─────────────────────────────────────────────────────────────

/// 金额分拆：同主体窗口内 ≥ min_count 笔、每笔金额 ≤ 阈值、合计 > 阈值。
///
/// 输出命中交易与窗口（D6）；确定性：按主体升序，窗口取该主体首个满足条件的
/// 「自最早笔起的时间窗内全量事实集」；金额缺口的事实不参与（缺口 ≠ 风险）。
pub fn detect_amount_splitting(
    params: &AmountSplittingParams,
    facts: &[RiskInputFact],
) -> Vec<RuleMatch> {
    let mut by_subject: BTreeMap<i64, Vec<&RiskInputFact>> = BTreeMap::new();
    for fact in facts {
        let (Some(subject), Some(amount)) = (fact.subject_id, fact.amount) else {
            continue;
        };
        if fact.date.is_none() {
            continue;
        }
        if !in_scope(params.subject_scope.as_deref(), subject) {
            continue;
        }
        // 每笔 ≤ 阈值：超阈值单笔不属于分拆模式（预过滤 ⇒ 窗口判定不受其扰动）。
        if amount > params.amount_threshold {
            continue;
        }
        by_subject.entry(subject).or_default().push(fact);
    }

    let mut matches = Vec::new();
    for (subject, mut group) in by_subject {
        group.sort_by_key(|f| (f.date.unwrap_or(0), f.at, f.fact_id));
        'window: for start in 0..group.len() {
            let start_date = group[start].date.expect("过滤后必有日期");
            let mut end = start;
            for (idx, candidate) in group.iter().enumerate().skip(start) {
                let date = candidate.date.expect("过滤后必有日期");
                let span = days_between(start_date, date).unwrap_or(i64::MAX);
                if span > params.window_days as i64 {
                    break;
                }
                end = idx;
            }
            let window = &group[start..=end];
            if (window.len() as u32) < params.min_count {
                continue 'window;
            }
            let total: Decimal = window
                .iter()
                .map(|f| f.amount.expect("过滤后必有金额"))
                .sum();
            if total <= params.amount_threshold {
                continue 'window;
            }
            matches.push(RuleMatch {
                kind: RiskRuleKind::AmountSplitting,
                input_fact_ids: window.iter().map(|f| f.fact_id).collect(),
                subject_path: vec![subject],
                window: Some((
                    day_text(start_date),
                    day_text(group[end].date.expect("过滤后必有日期")),
                )),
                elapsed_seconds: None,
                amounts: window
                    .iter()
                    .map(|f| f.amount.expect("过滤后必有金额"))
                    .collect(),
                fragment_ids: Vec::new(),
                differences: Vec::new(),
                reason: format!(
                    "主体 {} 在窗口 {} ~ {} 内发生 {} 笔交易，每笔金额均不超过阈值 {}，\
                     合计金额 {} 已超过阈值（金额分拆模式）",
                    subject,
                    day_text(start_date),
                    day_text(group[end].date.expect("过滤后必有日期")),
                    window.len(),
                    fmt_amount(params.amount_threshold),
                    fmt_amount(total),
                ),
            });
            break 'window;
        }
    }
    matches
}

// ── 2) 快速过手 ─────────────────────────────────────────────────────────────

/// 快速过手：流入/流出时间差 ≤ window_minutes、金额比例 ≥ ratio、中间主体非去向主体。
///
/// v1 语义：canonical 事实为收款锚语义 ⇒ `[收款锚(f1)=中间主体, 收款锚(f2)=去向主体]`，
/// 路径 = [中间, 去向]；f2 晚于 f1，f2 金额 ≥ ratio × f1 金额。方向/双锚 enrichment
/// 未建模（交易链 unavailable 同口径），不伪造方向边。
pub fn detect_rapid_pass_through(
    params: &RapidPassThroughParams,
    facts: &[RiskInputFact],
) -> Vec<RuleMatch> {
    let mut ordered: Vec<&RiskInputFact> = facts
        .iter()
        .filter(|f| f.at.is_some() && f.amount.is_some() && f.subject_id.is_some())
        .filter(|f| in_scope(params.subject_scope.as_deref(), f.subject_id.unwrap()))
        .collect();
    ordered.sort_by_key(|f| (f.at.expect("过滤后必有时间"), f.fact_id));

    let mut matches = Vec::new();
    for (i, first) in ordered.iter().enumerate() {
        let first_at = first.at.expect("过滤后必有时间");
        let first_amount = first.amount.expect("过滤后必有金额");
        let first_subject = first.subject_id.expect("过滤后必有主体");
        for second in ordered.iter().skip(i + 1) {
            let second_at = second.at.expect("过滤后必有时间");
            let lag = (second_at - first_at).num_seconds();
            if lag <= 0 {
                continue;
            }
            if lag > params.window_minutes as i64 * 60 {
                break;
            }
            let second_subject = second.subject_id.expect("过滤后必有主体");
            let second_amount = second.amount.expect("过滤后必有金额");
            if second_subject == first_subject {
                continue;
            }
            if second_amount < params.amount_ratio * first_amount {
                continue;
            }
            matches.push(RuleMatch {
                kind: RiskRuleKind::RapidPassThrough,
                input_fact_ids: vec![first.fact_id, second.fact_id],
                subject_path: vec![first_subject, second_subject],
                window: None,
                elapsed_seconds: Some(lag),
                amounts: vec![first_amount, second_amount],
                fragment_ids: Vec::new(),
                differences: Vec::new(),
                reason: format!(
                    "主体 {} 于 {} 收入金额 {}，{} 秒后（{}）主体 {} 收到金额 {} \
                    （金额比例 ≥ {}，快速过手模式）",
                    first_subject,
                    first_at.to_rfc3339(),
                    fmt_amount(first_amount),
                    lag,
                    second_at.to_rfc3339(),
                    second_subject,
                    fmt_amount(second_amount),
                    fmt_amount(params.amount_ratio),
                ),
            });
            break;
        }
    }
    matches
}

// ── 3) 循环回流 ─────────────────────────────────────────────────────────────

/// 循环回流：有向路径起点=终点 + 金额与时间约束；输出完整路径。
///
/// v1 语义（同过手的锚语义边界）：事实对 (f1 锚 B, f2 锚 A)，f2 晚于 f1、
/// f2 金额 ≥ ratio × f1 金额、时间差 ≤ window_days ⇒ 重构路径 [A, B, A]
/// （起点 = 终点 = A）；输出完整路径、金额与耗时证据。
///
/// 时间窗在 `at`（RFC3339 真值，单调排序键）上度量——与快速过手同构；
/// 禁止以 `qk_date` 做扫描截断：日期缺失/与 `at` 非单调的事实会提前 `break`
/// 吞掉其后的真实配对（回归：日期缺口不得抑制配对）。`date` 缺失的事实
/// 照常参与（载体契约 date 可空）。
pub fn detect_circular_return(
    params: &CircularReturnParams,
    facts: &[RiskInputFact],
) -> Vec<RuleMatch> {
    let mut ordered: Vec<&RiskInputFact> = facts
        .iter()
        .filter(|f| f.at.is_some() && f.amount.is_some() && f.subject_id.is_some())
        .filter(|f| in_scope(params.subject_scope.as_deref(), f.subject_id.unwrap()))
        .collect();
    ordered.sort_by_key(|f| (f.at.expect("过滤后必有时间"), f.fact_id));

    let mut matches = Vec::new();
    for (i, first) in ordered.iter().enumerate() {
        let first_at = first.at.expect("过滤后必有时间");
        let first_amount = first.amount.expect("过滤后必有金额");
        let middle_subject = first.subject_id.expect("过滤后必有主体");
        for second in ordered.iter().skip(i + 1) {
            let second_at = second.at.expect("过滤后必有时间");
            let lag = (second_at - first_at).num_seconds();
            if lag <= 0 {
                continue;
            }
            // 窗口 = `at` 时间差（排序键单调 ⇒ 截断安全；24h × window_days）。
            if lag > params.window_days as i64 * 86_400 {
                break;
            }
            let start_subject = second.subject_id.expect("过滤后必有主体");
            if start_subject == middle_subject {
                continue;
            }
            let second_amount = second.amount.expect("过滤后必有金额");
            if second_amount < params.amount_ratio * first_amount {
                continue;
            }
            matches.push(RuleMatch {
                kind: RiskRuleKind::CircularReturn,
                input_fact_ids: vec![first.fact_id, second.fact_id],
                subject_path: vec![start_subject, middle_subject, start_subject],
                window: None,
                elapsed_seconds: Some(lag),
                amounts: vec![first_amount, second_amount],
                fragment_ids: Vec::new(),
                differences: Vec::new(),
                reason: format!(
                    "资金经主体 {} 于 {} 转出金额 {} 后，{} 秒内（{}）回流至起点主体 {} \
                     金额 {}（路径 [{} → {} → {}]，金额比例 ≥ {}，循环回流模式）",
                    middle_subject,
                    first_at.to_rfc3339(),
                    fmt_amount(first_amount),
                    lag,
                    second_at.to_rfc3339(),
                    start_subject,
                    fmt_amount(second_amount),
                    start_subject,
                    middle_subject,
                    start_subject,
                    fmt_amount(params.amount_ratio),
                ),
            });
            break;
        }
    }
    matches
}

// ── 4) 跨文档矛盾 ───────────────────────────────────────────────────────────

/// 跨文档矛盾：同一业务事实（同 code）在不同材料（原件 id 不同且双方来源链可解析）
/// 中的主体/金额/时间差异；输出双方片段与差异原值/真值。
///
/// - 连续版本对（id 升序相邻）为判定单元；来源链不可解析（候选/运行/原件任一跳不可见）
///   ⇒ 无法证明「跨文档」⇒ 不生成发现（不用缺失推断，Review Focus 4）；
/// - 同原件版本差异 = 材料内修订，不算跨文档；
/// - 币种差异无模型（`zc_id_scal-amount` 无币种）⇒ 编排层 unavailable 显式声明。
pub fn detect_cross_document_contradiction(
    params: &CrossDocumentContradictionParams,
    facts: &[RiskInputFact],
    provenance: &BTreeMap<i64, FactProvenanceInfo>,
) -> Vec<RuleMatch> {
    let mut by_code: BTreeMap<String, Vec<&RiskInputFact>> = BTreeMap::new();
    for fact in facts {
        if let Some(code) = fact.code.as_deref() {
            by_code.entry(code.to_string()).or_default().push(fact);
        }
    }

    let mut matches = Vec::new();
    for (code, mut versions) in by_code {
        versions.sort_by_key(|f| f.fact_id);
        for pair in versions.windows(2) {
            let (older, newer) = (pair[0], pair[1]);
            let prov_old = provenance.get(&older.fact_id);
            let prov_new = provenance.get(&newer.fact_id);
            // 跨文档证明：双方来源链可解析且原件不同。
            let (Some(po), Some(pn)) = (prov_old, prov_new) else {
                continue;
            };
            let (Some(art_old), Some(art_new)) = (po.artifact_id, pn.artifact_id) else {
                continue;
            };
            if art_old == art_new {
                continue;
            }
            // 差异判定（金额/主体/时间）。
            let mut diffs: Vec<ValueDiff> = Vec::new();
            if let (Some(a_old), Some(a_new)) = (older.amount, newer.amount) {
                if (a_new - a_old).abs() > params.amount_tolerance {
                    diffs.push(ValueDiff {
                        field: "amount",
                        old_value: fmt_amount(a_old),
                        new_value: fmt_amount(a_new),
                    });
                }
            }
            if params.compare_subject {
                if let (Some(s_old), Some(s_new)) = (older.subject_id, newer.subject_id) {
                    if s_old != s_new {
                        diffs.push(ValueDiff {
                            field: "subject",
                            old_value: s_old.to_string(),
                            new_value: s_new.to_string(),
                        });
                    }
                }
            }
            if params.compare_time {
                if let (Some(d_old), Some(d_new)) = (older.date, newer.date) {
                    if d_old != d_new {
                        diffs.push(ValueDiff {
                            field: "time",
                            old_value: day_text(d_old),
                            new_value: day_text(d_new),
                        });
                    }
                }
            }
            if diffs.is_empty() {
                continue;
            }
            let diff_text = diffs
                .iter()
                .map(|d| format!("{} {} → {}", d.field, d.old_value, d.new_value))
                .collect::<Vec<_>>()
                .join("，");
            matches.push(RuleMatch {
                kind: RiskRuleKind::CrossDocumentContradiction,
                input_fact_ids: vec![older.fact_id, newer.fact_id],
                subject_path: Vec::new(),
                window: None,
                elapsed_seconds: None,
                amounts: [older.amount, newer.amount].into_iter().flatten().collect(),
                fragment_ids: [po.fragment_ids.as_slice(), pn.fragment_ids.as_slice()].concat(),
                differences: diffs,
                reason: format!(
                    "同一业务事实 {} 在不同材料（原件 {} / {}）中存在差异：{}（跨文档矛盾）",
                    code, art_old, art_new, diff_text,
                ),
            });
        }
    }
    matches
}

// ── 纯逻辑单测（无 DB；规则语义基线）────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;

    fn fact(id: i64, subject: i64, date: i64, at: &str, amount: &str) -> RiskInputFact {
        RiskInputFact {
            fact_id: id,
            code: Some(format!("F{id}")),
            subject_id: Some(subject),
            date: Some(date),
            at: Some(
                DateTime::parse_from_rfc3339(at)
                    .unwrap()
                    .with_timezone(&Utc),
            ),
            amount: Some(Decimal::from_str_exact(amount).unwrap()),
            source_ids: Vec::new(),
        }
    }

    #[test]
    fn unknown_param_fields_are_rejected() {
        let raw = serde_json::json!({"windowDays": 7, "expression": "return 1"});
        let err = RuleParams::parse_for(RiskRuleKind::AmountSplitting, &raw)
            .expect_err("任意脚本字段 MUST 拒绝");
        assert!(err.contains("非法"), "{err}");
    }

    #[test]
    fn amount_splitting_requires_count_threshold_and_total() {
        let params = AmountSplittingParams {
            subject_scope: None,
            window_days: 7,
            amount_threshold: Decimal::from(100),
            min_count: 3,
        };
        // 三笔 90 在窗内 ⇒ 命中；合计 270 > 100。
        let facts = vec![
            fact(1, 10, 20_260_101, "2026-01-01T09:00:00Z", "90"),
            fact(2, 10, 20_260_103, "2026-01-03T09:00:00Z", "90"),
            fact(3, 10, 20_260_105, "2026-01-05T09:00:00Z", "90"),
        ];
        let hits = detect_amount_splitting(&params, &facts);
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].input_fact_ids, vec![1, 2, 3]);
        assert_eq!(
            hits[0].window.as_ref().map(|w| w.0.clone()).as_deref(),
            Some("2026-01-01")
        );

        // 次数不足 ⇒ 零命中。
        let hits2 = detect_amount_splitting(&params, &facts[..2]);
        assert!(hits2.is_empty());

        // 超阈值单笔被排除（不扰动窗口）。
        let mut with_big = facts.clone();
        with_big.push(fact(4, 10, 20_260_104, "2026-01-04T09:00:00Z", "200"));
        let hits3 = detect_amount_splitting(&params, &with_big);
        assert_eq!(hits3[0].input_fact_ids, vec![1, 2, 3], "200 的笔不进入命中");
    }

    #[test]
    fn pass_through_and_circular_paths_are_deterministic() {
        let pt = RapidPassThroughParams {
            subject_scope: None,
            window_minutes: 60,
            amount_ratio: Decimal::new(9, 1),
        };
        let facts = vec![
            fact(1, 20, 20_260_106, "2026-01-06T09:00:00Z", "100"),
            fact(2, 21, 20_260_106, "2026-01-06T09:20:00Z", "95"),
        ];
        let hits = detect_rapid_pass_through(&pt, &facts);
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].subject_path, vec![20, 21]);
        assert_eq!(hits[0].elapsed_seconds, Some(1200));

        let cr = CircularReturnParams {
            subject_scope: None,
            window_days: 2,
            amount_ratio: Decimal::new(9, 1),
        };
        let return_facts = vec![
            fact(1, 20, 20_260_110, "2026-01-10T10:00:00Z", "200"),
            fact(2, 21, 20_260_111, "2026-01-11T11:00:00Z", "190"),
        ];
        let hits2 = detect_circular_return(&cr, &return_facts);
        assert_eq!(hits2.len(), 1);
        assert_eq!(
            hits2[0].subject_path,
            vec![21, 20, 21],
            "路径 [A, B, A] 起点=终点"
        );
        assert_eq!(hits2[0].elapsed_seconds, Some(90_000));
    }

    #[test]
    fn circular_scan_survives_date_gaps_and_non_monotonic_dates() {
        // 回归（评审 Fix 3）：时间窗以 `at` 度量——中间「date 远未来/缺失」事实不得
        // 提前截断扫描吞掉其后真实配对；date-less 事实照常参与配对。
        let cr = CircularReturnParams {
            subject_scope: None,
            window_days: 2,
            amount_ratio: Decimal::new(9, 1),
        };
        let f1 = fact(1, 20, 20_260_110, "2026-01-10T10:00:00Z", "200");
        // 中间事实：date 远未来（旧实现 days_between 截断点）；主体同 f1 + 大额 ⇒
        // 与两侧都自然不成对（不产生幻影配对，纯为扫描截断探针）。
        let fmid = fact(2, 20, 20_261_231, "2026-01-10T10:30:00Z", "1000");
        let mut f2 = fact(3, 21, 20_260_111, "2026-01-10T11:00:00Z", "190");
        // 真回流伙伴 date 缺失（载体契约 date 可空）。
        f2.date = None;
        let hits = detect_circular_return(&cr, &[f1.clone(), fmid, f2.clone()]);
        assert_eq!(hits.len(), 1, "日期缺口 MUST NOT 抑制真实配对: {hits:?}");
        assert_eq!(hits[0].input_fact_ids, vec![1, 3]);
        assert_eq!(hits[0].subject_path, vec![21, 20, 21]);

        // at 度量超窗（> 2 天）不命中。
        let f3 = fact(4, 21, 20_260_113, "2026-01-13T10:00:00Z", "190");
        let hits2 = detect_circular_return(&cr, &[f1, f2, f3]);
        assert!(
            hits2.iter().all(|h| !h.input_fact_ids.contains(&4)),
            "超窗配对不命中: {hits2:?}"
        );
    }

    #[test]
    fn semantic_basis_discloses_reconstructed_vs_deterministic() {
        // 回归（评审 Fix 4）：重构路径语义必须可从发现本体分辨。
        assert_eq!(
            RiskRuleKind::RapidPassThrough.semantic_basis(),
            "reconstructed-v1"
        );
        assert_eq!(
            RiskRuleKind::CircularReturn.semantic_basis(),
            "reconstructed-v1"
        );
        assert_eq!(
            RiskRuleKind::AmountSplitting.semantic_basis(),
            "anchor-deterministic-v1"
        );
        assert_eq!(
            RiskRuleKind::CrossDocumentContradiction.semantic_basis(),
            "anchor-deterministic-v1"
        );
    }

    #[test]
    fn contradiction_requires_two_visible_provenances_with_distinct_artifacts() {
        let params = CrossDocumentContradictionParams::default();
        let facts = vec![
            fact(1, 10, 20_260_106, "2026-01-06T09:00:00Z", "100"),
            fact(2, 11, 20_260_106, "2026-01-06T09:00:00Z", "250"),
        ];
        // 同 code 才是同一业务事实。
        let mut same_code = facts.clone();
        for f in &mut same_code {
            f.code = Some("DOC-1".into());
        }
        let mut prov: BTreeMap<i64, FactProvenanceInfo> = BTreeMap::new();
        prov.insert(
            1,
            FactProvenanceInfo {
                fragment_ids: vec![11],
                run_id: Some(1),
                artifact_id: Some(100),
            },
        );
        prov.insert(
            2,
            FactProvenanceInfo {
                fragment_ids: vec![12],
                run_id: Some(2),
                artifact_id: Some(200),
            },
        );

        let hits = detect_cross_document_contradiction(&params, &same_code, &prov);
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].fragment_ids, vec![11, 12], "双方片段");
        assert!(hits[0].differences.iter().any(|d| d.field == "amount"));

        // 同原件 ⇒ 材料内修订，不算跨文档。
        let mut same_art = prov.clone();
        same_art.insert(
            2,
            FactProvenanceInfo {
                fragment_ids: vec![12],
                run_id: Some(2),
                artifact_id: Some(100),
            },
        );
        assert!(detect_cross_document_contradiction(&params, &same_code, &same_art).is_empty());

        // 来源链缺失 ⇒ 不推断。
        assert!(
            detect_cross_document_contradiction(&params, &same_code, &BTreeMap::new()).is_empty()
        );

        // 不同 code ⇒ 不同业务事实，无矛盾对。
        assert!(detect_cross_document_contradiction(&params, &facts, &prov).is_empty());
    }
}
