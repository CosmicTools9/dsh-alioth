//! 合同定价规则求值（合同级 + 补充协定级 → 单一接缝）。
//!
//! 语义正本 = `Pre-Proc/WZ/docs/contract-writer-resolve-price-handoff.md`（用户 2026-10-11 批准的
//! WZ change `add-pricing-rule-chain` design §D2/§D4）。三消费方（自动产品单价 / 委托·订单计价 /
//! 结算·对账）MUST 只调用 [`resolve_price`]；各 ns MUST NOT 复制同语义读径或第二份求值逻辑
//! （WZ spec `pricing-consumer-single-seam`）。
//!
//! 链路（模型 v10.0.98，零 DDL）：
//!
//! ```text
//! 合同 ──zc_id_contract_rr_standard──▶ 标准实例（zc_id_stan-operation）
//! 标准 ──zc_id_standard_r_formula（term / pricing 各一条 is_active）──▶ 条款/定价公式叶
//! 合同 ──zc_id_contract_rr_agreement（qk_period → zc_id_segm-date）──▶ 协定
//! 协定 ──zc_id_agreement_r_term ⋈ _r_calc（ref_left=协定, seq 相同）──▶ 条款/计量法公式叶
//! ```
//!
//! 求值：协定级优先于合同级、同级 `seq` 升序；条款为真 ⇒ 取同 `seq` 计量法求值。**协定级候选 MUST 已批准**
//!（`zc_id_lifecycle_r_primary-status` → `zc_id_stus-agreement.code = 'approved'` ∧ 桥时段覆盖）——
//! 规则行在协定创建时即落库且驳回不回滚，只看时段会让 pending/rejected 变更单改价。
//! 坏规则（非布尔、
//! 求值失败、`context.params` 声明变量缺失、计量法非数值）一律**跳过并 `log::warn!`**，MUST NOT
//! 静默采用或代入缺省值；同左端对象 `seq` 重号 ⇒ fail-closed 报错（不取首条）。
//!
//! **事务语义（与 crate 其余公开函数一致）**：接受 `&mut PgConnection`，调用方管理事务；本模块只读，
//! MUST NOT 自启事务或写入任何行。

use std::collections::HashMap;

use chrono::{DateTime, Utc};
use rust_decimal::Decimal;
use sqlx::PgConnection;

use common::AliothError;
use runtime_engine::RhaiExpressionEngine;

/// 规则来源层级：合同级基线（`Contract`）与补充协定级覆盖（`Agreement`）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PriceScope {
    /// 合同级规则（`zc_id_contract_rr_standard` → `zc_id_standard_r_formula` → 条款/定价公式叶）
    Contract,
    /// 补充协定级规则（`zc_id_agreement_r_term` / `zc_id_agreement_r_calc`）
    Agreement,
}

/// 单次定价解析结果。
#[derive(Debug, Clone, PartialEq)]
pub struct PriceResolution {
    /// 命中的定价数值（计量法 `zc_id_form-pricing.expression` 的求值结果）
    ///
    /// 金额面 MUST 以 `Decimal` 承载（`BACKEND_FRAMEWORK` §7.2.2 / AGENTS「`decimal` 不用 `double`」）；
    /// 接缝内不追加舍入，业务精度口径归消费方。
    pub value: Decimal,
    /// 命中的计量法公式行 id（`zc_id_form-pricing.id`）
    pub formula_id: i64,
    /// 规则来源层级
    pub scope: PriceScope,
    /// 命中的规则序号（桥行 `seq`）
    pub seq: i32,
    /// 是否为合同级基线回退（该时刻存在有效协定候选但未命中 ⇒ 落到合同级）
    pub fallback_used: bool,
}

/// 一条候选规则（同左端对象 + 同 `seq` 的条款/计量法配对）。
struct RuleCandidate {
    scope: PriceScope,
    /// 左端对象 id（合同 id 或协定 id；仅用于稳定排序）
    owner_id: i64,
    seq: i32,
    term_expression: Option<String>,
    term_context: Option<serde_json::Value>,
    calc_id: i64,
    calc_expression: Option<String>,
    calc_context: Option<serde_json::Value>,
}

/// 该时刻生效的补充协定：状态 `approved`（状态桥挂桥行 `b.id`）且 `qk_period` 覆盖求值时刻。
///
/// 规则行在**协定创建时**即落库（`amendment.rs` 的 `write_pricing_rules_tx`），驳回不回滚 ⇒
/// 若只看时段，pending/rejected 变更单会改价。无状态行 = 未批准 ⇒ 不参与（fail-closed）。
const EFFECTIVE_AGREEMENTS: &str = r#"SELECT DISTINCT b.ref_right
   FROM isahl.zc_id_contract_rr_agreement b
   JOIN isahl.zc_id_agreement a ON a.id = b.ref_right AND a.deleted_at IS NULL
   JOIN isahl."zc_id_lifecycle_r_primary-status" ps
     ON ps.ref_left = b.id AND ps.deleted_at IS NULL
   JOIN isahl."zc_id_stus-agreement" st
     ON st.id = ps.ref_right AND st.deleted_at IS NULL AND st.code = 'approved'
   LEFT JOIN isahl."zc_id_segm-date" d ON d.id = b.qk_period AND d.deleted_at IS NULL
  WHERE b.ref_left = $1
    AND b.deleted_at IS NULL
    AND (b.qk_period IS NULL
         OR (d.id IS NOT NULL
             AND (d.date_st IS NULL OR d.date_st <= $2)
             AND (d.date_ed IS NULL OR d.date_ed >= $2)))
  ORDER BY b.ref_right"#;

/// 合同级候选：合同 → 标准实例（`contract_rr_standard`）→ 标准→公式（`standard_r_formula`）
/// → 条款（`zc_id_form-term`）/ 定价（`zc_id_form-pricing`）公式叶。
///
/// 标准是规则单元；同一标准每种公式叶至多一条生效（`common::formula_binding` 不变量）。
/// 链式替代旧 `zc_id_contract_r_term/_r_calc` 双桥（模型 v10.0.98）。
const CONTRACT_CANDIDATES: &str = r#"SELECT COALESCE(sc.seq, st.seq, 0) AS seq, tf.expression, tf.context,
        cf.id, cf.expression, cf.context
   FROM isahl."zc_id_contract_rr_standard" cs
   JOIN isahl."zc_id_stan-operation" s
     ON s.id = cs.ref_right AND s.deleted_at IS NULL
   JOIN isahl."zc_id_standard_r_formula" st
     ON st.ref_left = s.id AND st.deleted_at IS NULL AND st.is_active IS TRUE
   JOIN isahl."zc_id_form-term" tf
     ON tf.id = st.ref_right AND tf.deleted_at IS NULL AND tf.active IS TRUE
    AND (tf.valid_at IS NULL OR tf.valid_at <= $2)
    AND (tf.invalid_at IS NULL OR tf.invalid_at >= $2)
   JOIN isahl."zc_id_standard_r_formula" sc
     ON sc.ref_left = s.id AND sc.deleted_at IS NULL AND sc.is_active IS TRUE
   JOIN isahl."zc_id_form-pricing" cf
     ON cf.id = sc.ref_right AND cf.deleted_at IS NULL AND cf.active IS TRUE
    AND (cf.valid_at IS NULL OR cf.valid_at <= $2)
    AND (cf.invalid_at IS NULL OR cf.invalid_at >= $2)
  WHERE cs.ref_left = $1 AND cs.deleted_at IS NULL
  ORDER BY COALESCE(sc.seq, st.seq, 0), cs.created_at, cs.id"#;

/// 合同级 `seq` 重复（只看定价桥，避免同标准 term/calc 双行误报）⇒ fail-closed。
const CONTRACT_DUP_SEQ: &str = r#"SELECT sc.seq
   FROM isahl."zc_id_contract_rr_standard" cs
   JOIN isahl."zc_id_stan-operation" s
     ON s.id = cs.ref_right AND s.deleted_at IS NULL
   JOIN isahl."zc_id_standard_r_formula" sc
     ON sc.ref_left = s.id AND sc.deleted_at IS NULL AND sc.is_active IS TRUE
   JOIN isahl."zc_id_form-pricing" cf
     ON cf.id = sc.ref_right AND cf.deleted_at IS NULL AND cf.active IS TRUE
  WHERE cs.ref_left = $1 AND cs.deleted_at IS NULL AND sc.seq IS NOT NULL
  GROUP BY sc.seq HAVING COUNT(*) > 1
  ORDER BY sc.seq"#;

/// 协定级候选（多份生效协定并存时以 `seq` 升序、协定 id 决胜）。
const AGREEMENT_CANDIDATES: &str = r#"SELECT t.ref_left, t.seq, tf.expression, tf.context,
        c.ref_right, cf.expression, cf.context
   FROM isahl.zc_id_agreement_r_term t
   JOIN isahl.zc_id_agreement_r_calc c
     ON c.ref_left = t.ref_left AND c.seq = t.seq AND c.deleted_at IS NULL
   JOIN isahl."zc_id_form-term" tf
     ON tf.id = t.ref_right AND tf.deleted_at IS NULL AND tf.active IS TRUE
    AND (tf.valid_at IS NULL OR tf.valid_at <= $2)
    AND (tf.invalid_at IS NULL OR tf.invalid_at >= $2)
   JOIN isahl."zc_id_form-pricing" cf
     ON cf.id = c.ref_right AND cf.deleted_at IS NULL AND cf.active IS TRUE
    AND (cf.valid_at IS NULL OR cf.valid_at <= $2)
    AND (cf.invalid_at IS NULL OR cf.invalid_at >= $2)
  WHERE t.ref_left = ANY($1) AND t.deleted_at IS NULL AND t.seq IS NOT NULL
  ORDER BY t.seq, t.ref_left"#;

const AGREEMENT_TERM_DUP_SEQ: &str = r#"SELECT ref_left, seq
   FROM isahl.zc_id_agreement_r_term
  WHERE ref_left = ANY($1) AND deleted_at IS NULL AND seq IS NOT NULL
  GROUP BY ref_left, seq HAVING COUNT(*) > 1
  ORDER BY ref_left, seq"#;

const AGREEMENT_CALC_DUP_SEQ: &str = r#"SELECT ref_left, seq
   FROM isahl.zc_id_agreement_r_calc
  WHERE ref_left = ANY($1) AND deleted_at IS NULL AND seq IS NOT NULL
  GROUP BY ref_left, seq HAVING COUNT(*) > 1
  ORDER BY ref_left, seq"#;

/// 合同级候选行：`(seq, 条款表达式, 条款 context, 计量法 id, 计量法表达式, 计量法 context)`
type ContractCandidateRow = (
    i32,
    Option<String>,
    Option<serde_json::Value>,
    i64,
    Option<String>,
    Option<serde_json::Value>,
);

/// 协定级候选行：`(协定 id, seq, 条款表达式, 条款 context, 计量法 id, 计量法表达式, 计量法 context)`
type AgreementCandidateRow = (
    i64,
    i32,
    Option<String>,
    Option<serde_json::Value>,
    i64,
    Option<String>,
    Option<serde_json::Value>,
);

/// 解析「该合同在某时刻、给定变量下应采用的定价」。
///
/// 返回 `Ok(None)` = 无任何可用规则：调用方 MUST 回退既有显式单价，MUST NOT 臆造数值。
///
/// - `vars`：变量表，键 = 公式叶 `context.params` 声明的名字；未声明/未提供的变量不注入引擎。
/// - 同左端对象 `seq` 重复 ⇒ `AliothError::Internal`（写径不变量被破坏，fail-closed）。
/// - 单条规则坏表达式 ⇒ 跳过并告警，不使整体失败。
pub async fn resolve_price(
    conn: &mut PgConnection,
    contract_id: i64,
    at: DateTime<Utc>,
    vars: &HashMap<String, serde_json::Value>,
) -> Result<Option<PriceResolution>, AliothError> {
    // ── 1. 重号 fail-closed（四张桥表，按左端对象分组探测）──
    // 必须先于求值：JOIN 遇重号会产出多行，任取其一即违反「不猜」口径。
    let dup: Vec<i32> = sqlx::query_scalar(CONTRACT_DUP_SEQ)
        .bind(contract_id)
        .fetch_all(&mut *conn)
        .await
        .map_err(AliothError::from_sqlx)?;
    ensure_no_duplicate(&dup, "合同", contract_id, "定价公式桥")?;

    // ── 2. 该时刻生效的补充协定 ──
    let agreement_ids: Vec<i64> = sqlx::query_scalar(EFFECTIVE_AGREEMENTS)
        .bind(contract_id)
        .bind(at)
        .fetch_all(&mut *conn)
        .await
        .map_err(AliothError::from_sqlx)?;

    if !agreement_ids.is_empty() {
        let dup: Vec<(i64, i32)> = sqlx::query_as(AGREEMENT_TERM_DUP_SEQ)
            .bind(&agreement_ids)
            .fetch_all(&mut *conn)
            .await
            .map_err(AliothError::from_sqlx)?;
        ensure_no_duplicate_pairs(&dup, "协定", "条款桥")?;
        let dup: Vec<(i64, i32)> = sqlx::query_as(AGREEMENT_CALC_DUP_SEQ)
            .bind(&agreement_ids)
            .fetch_all(&mut *conn)
            .await
            .map_err(AliothError::from_sqlx)?;
        ensure_no_duplicate_pairs(&dup, "协定", "计量法桥")?;
    }

    // ── 3. 候选：协定级优先（补充覆盖），同级 seq 升序 ──
    let mut candidates: Vec<RuleCandidate> = Vec::new();
    if !agreement_ids.is_empty() {
        let rows: Vec<AgreementCandidateRow> = sqlx::query_as(AGREEMENT_CANDIDATES)
            .bind(&agreement_ids)
            .bind(at)
            .fetch_all(&mut *conn)
            .await
            .map_err(AliothError::from_sqlx)?;
        candidates.extend(rows.into_iter().map(
            |(
                owner_id,
                seq,
                term_expression,
                term_context,
                calc_id,
                calc_expression,
                calc_context,
            )| {
                RuleCandidate {
                    scope: PriceScope::Agreement,
                    owner_id,
                    seq,
                    term_expression,
                    term_context,
                    calc_id,
                    calc_expression,
                    calc_context,
                }
            },
        ));
    }
    let rows: Vec<ContractCandidateRow> = sqlx::query_as(CONTRACT_CANDIDATES)
        .bind(contract_id)
        .bind(at)
        .fetch_all(&mut *conn)
        .await
        .map_err(AliothError::from_sqlx)?;
    candidates.extend(rows.into_iter().map(
        |(seq, term_expression, term_context, calc_id, calc_expression, calc_context)| {
            RuleCandidate {
                scope: PriceScope::Contract,
                owner_id: contract_id,
                seq,
                term_expression,
                term_context,
                calc_id,
                calc_expression,
                calc_context,
            }
        },
    ));

    // ── 4. 同步判定（引擎内含 `Rc` 非 `Send` ⇒ MUST NOT 跨 `.await` 存活）──
    decide(&candidates, vars)
}

/// 同对象同 `seq` 重号 ⇒ fail-closed（MUST NOT 取首条）。
fn ensure_no_duplicate(
    duplicated: &[i32],
    object_label: &str,
    object_id: i64,
    bridge_label: &str,
) -> Result<(), AliothError> {
    if duplicated.is_empty() {
        return Ok(());
    }
    Err(AliothError::Internal(format!(
        "定价规则序号重复（fail-closed，不取首条）：{object_label} {object_id} 的{bridge_label} seq 重号 {duplicated:?}"
    )))
}

/// 协定级同 `(左端对象, seq)` 重号 ⇒ fail-closed。
fn ensure_no_duplicate_pairs(
    duplicated: &[(i64, i32)],
    object_label: &str,
    bridge_label: &str,
) -> Result<(), AliothError> {
    if duplicated.is_empty() {
        return Ok(());
    }
    Err(AliothError::Internal(format!(
        "定价规则序号重复（fail-closed，不取首条）：{object_label}的{bridge_label} (左端对象, seq) 重号 {duplicated:?}"
    )))
}

/// 逐条判定候选（纯同步：不持有任何 DB 句柄）。
///
/// 返回首个命中；坏规则跳过并告警。`fallback_used` = 命中合同级且该时刻存在有效协定候选。
fn decide(
    candidates: &[RuleCandidate],
    vars: &HashMap<String, serde_json::Value>,
) -> Result<Option<PriceResolution>, AliothError> {
    let has_agreement_candidate = candidates.iter().any(|c| c.scope == PriceScope::Agreement);
    let engine = RhaiExpressionEngine::new();
    for candidate in candidates {
        match evaluate_rule(&engine, candidate, vars) {
            Ok(Some(value)) => {
                return Ok(Some(PriceResolution {
                    value,
                    formula_id: candidate.calc_id,
                    scope: candidate.scope,
                    seq: candidate.seq,
                    fallback_used: candidate.scope == PriceScope::Contract
                        && has_agreement_candidate,
                }))
            }
            Ok(None) => continue,
            Err(reason) => log::warn!(
                "合同定价规则未采用（fail-closed 跳过）：对象 {}（{:?}）seq {}：{reason}",
                candidate.owner_id,
                candidate.scope,
                candidate.seq
            ),
        }
    }
    Ok(None)
}

/// 单条规则求值：`Ok(None)` = 条款不成立；`Err` = 坏规则（调用方跳过并告警）。
fn evaluate_rule(
    engine: &RhaiExpressionEngine,
    candidate: &RuleCandidate,
    vars: &HashMap<String, serde_json::Value>,
) -> Result<Option<Decimal>, String> {
    let term_expression = candidate
        .term_expression
        .as_deref()
        .map(str::trim)
        .filter(|e| !e.is_empty())
        .ok_or_else(|| "条款表达式为空".to_string())?;
    let term_vars = declared_vars(candidate.term_context.as_ref(), vars)?;
    let term = engine
        .evaluate(term_expression, &term_vars)
        .map_err(|e| format!("条款求值失败：{e}"))?;
    match term.as_bool() {
        Some(true) => {}
        Some(false) => return Ok(None),
        None => {
            return Err(format!(
                "条款表达式结果非布尔（{}）",
                serde_json::to_string(&term).unwrap_or_else(|_| "<unserializable>".into())
            ))
        }
    }

    let calc_expression = candidate
        .calc_expression
        .as_deref()
        .map(str::trim)
        .filter(|e| !e.is_empty())
        .ok_or_else(|| "计量法表达式为空".to_string())?;
    let calc_vars = declared_vars(candidate.calc_context.as_ref(), vars)?;
    let calc = engine
        .evaluate(calc_expression, &calc_vars)
        .map_err(|e| format!("计量法求值失败：{e}"))?;
    to_decimal(&calc).map(Some).ok_or_else(|| {
        format!(
            "计量法结果非数值（{}）",
            serde_json::to_string(&calc).unwrap_or_else(|_| "<unserializable>".into())
        )
    })
}

/// Rhai 求值结果 → 金额面承载类型（`BACKEND_FRAMEWORK` §7.2.2：`numeric` ⇒ `Decimal`，禁 `f64`/`f32`）。
///
/// Rhai 数值只有整数与浮点两支：整数精确转换；浮点按二进制精确值展开（`from_f64_retain`），
/// 接缝内不追加舍入——业务精度口径归消费方。
fn to_decimal(value: &serde_json::Value) -> Option<Decimal> {
    let serde_json::Value::Number(number) = value else {
        return None;
    };
    if let Some(int) = number.as_i64() {
        return Some(Decimal::from(int));
    }
    if let Some(uint) = number.as_u64() {
        return Some(Decimal::from(uint));
    }
    number.as_f64().and_then(Decimal::from_f64_retain)
}

/// 变量集 = 该表达式叶 `context.params` 的声明名，且 MUST 全部由调用方提供。
///
/// `context` / `params` 缺失 ⇒ fail-closed（该规则不参与求值，与 WZ design R6 一致：legacy 写径
/// 不写 `context` 的条款因此不会静默参与定价）。
fn declared_vars(
    context: Option<&serde_json::Value>,
    vars: &HashMap<String, serde_json::Value>,
) -> Result<HashMap<String, serde_json::Value>, String> {
    let context = context.ok_or_else(|| "公式叶缺 context 声明".to_string())?;
    let params = context
        .get("params")
        .and_then(serde_json::Value::as_array)
        .ok_or_else(|| "公式叶 context 缺 params 声明".to_string())?;
    let mut declared = HashMap::with_capacity(params.len());
    for param in params {
        let name = param
            .as_str()
            .ok_or_else(|| "公式叶 context.params 含非字符串项".to_string())?;
        let value = vars
            .get(name)
            .ok_or_else(|| format!("变量 '{name}' 未由调用方提供"))?;
        declared.insert(name.to_string(), value.clone());
    }
    Ok(declared)
}
