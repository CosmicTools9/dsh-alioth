//! Canonical 交易事实 — 唯一写径 + 共享读谓词（change `add-cta-investigation-evidence-loop` Task 1）
//!
//! 语义（design D4/D5）：
//! - 正式交易事实**只**经本模块的 [`materialize_exchange_fact`] 写入：事件行、日期/金额标量
//!   真值与模型有效关系（账户/票据桥）在**同一事务**；原始源行/候选行不被改写；
//! - 坐标固定为真实写径 `TX/FHC/↓_EP`（调用方经 `ontology_binding::resolve_conn` 解析）；
//! - timeline = `[{at: RFC3339, step: number, label?, amountId?: string}]`；金额/日期一律标量真值，
//!   MUST NOT 对引用列直接计算；
//!
//! 谓词单一来源：[`CANONICAL_EXCHANGE_ROW_FILTER`] —— 静态坐标 `TX/FHC/↓_EP` +
//! `jsonb_typeof(timeline) = 'array'`，父表/叶表（`zc_id_event` 继承族，含 `zc_id_even-log`）同用。
//! 类别字典不参与判别（`cate-log` 属模型级契约表，ns 不新增语义行）。

use chrono::{DateTime, NaiveDate};
use common::scalar::ScalarService;
use common::AliothError;
use rust_decimal::Decimal;
use serde_json::Value;
use sqlx::PgPool;

use crate::models::TimelineStep;
use crate::repositories::{
    insert_statement_fact, insert_subject_account_bridge, latest_statement_fact,
};

/// Canonical 交易行谓词：静态坐标 + 数组 timeline（父表/叶表共用，无类别字典依赖）。
/// 旧扁平对象/归档/回放/候选行因此不进入正式交易读径。
#[macro_export]
macro_rules! canonical_exchange_row_filter {
    () => {
        r#"dk_scene = (SELECT id FROM isahl.zc_id_scene WHERE code = 'TX' AND deleted_at IS NULL) AND dk_factor = (SELECT id FROM isahl.zc_id_factor WHERE code = 'FHC' AND deleted_at IS NULL) AND dk_function = (SELECT id FROM isahl.zc_id_function WHERE code = '↓_EP' AND deleted_at IS NULL) AND jsonb_typeof(timeline) = 'array'"#
    };
}

pub const CANONICAL_EXCHANGE_ROW_FILTER: &str = canonical_exchange_row_filter!();

/// statement 叶正式事实谓词：同坐标、无 timeline 条件。
#[macro_export]
macro_rules! canonical_statement_row_filter {
    () => {
        r#"dk_scene = (SELECT id FROM isahl.zc_id_scene WHERE code = 'TX' AND deleted_at IS NULL) AND dk_factor = (SELECT id FROM isahl.zc_id_factor WHERE code = 'FHC' AND deleted_at IS NULL) AND dk_function = (SELECT id FROM isahl.zc_id_function WHERE code = '↓_EP' AND deleted_at IS NULL)"#
    };
}

/// 联训想定模拟行隔离谓词（change `add-command-center-c4kisr-closure` Task 2.8）。
///
/// 语义：共享模型叶表的通用清单/统计/时空/因果/归档读径 MUST 在 **SQL 边界**静态排除
/// `C4D-` code 前缀的想定模拟行——不得只在 DTO 映射层过滤。`code` 可空 ⇒ `IS NULL`
/// 放行（真实业务行不受影响），`NOT LIKE 'C4D-%'` 排除模拟行（前缀同时留出
/// `code` 上的索引范围比较等价面）。
///
/// 单源出口：[`simulated_row_exclusion!`]（无别名 / 带列限定两种形态）；`ROW_FILTER`
/// 声明因门禁要求**静态字面量**，逐处内联同一文本，并由各服务负控测试断言其包含本常量。
pub const SIMULATED_ROW_EXCLUSION: &str = r#"(code IS NULL OR code NOT LIKE 'C4D-%')"#;

/// 模拟行隔离谓词（默认无表别名；`"e.code"` 形态用于带别名的查询）。
/// 返回值恒带括号 ⇒ 可安全以 `AND` 组合（不依赖 AND/OR 优先级）。
#[macro_export]
macro_rules! simulated_row_exclusion {
    () => {
        r#"(code IS NULL OR code NOT LIKE 'C4D-%')"#
    };
    ($col:literal) => {
        concat!("(", $col, " IS NULL OR ", $col, " NOT LIKE 'C4D-%')")
    };
}

/// 同叶异分区排除谓词（change `fix-ingest-orchestration-integrity`）。
///
/// `zc_id_oper-action_prj` 上同时承载接入任务（本服务）与定位补全运行行
/// （`exchange-spacetime::location_backfill`，`LB-` 码前缀）。接入任务的存在性判定、
/// 运行加锁与读径 MUST 在 SQL 边界排除该分区——规则不能绑定到补全运行行，也不能对其执行转化。
#[macro_export]
macro_rules! foreign_run_exclusion {
    () => {
        r#"(code IS NULL OR code NOT LIKE 'LB-%')"#
    };
}

/// 一步时间线事实（写入面：金额以**真值**传入，由标量服务物化为 `amountId`）。
#[derive(Debug, Clone, PartialEq)]
pub struct CanonicalStepInput {
    /// RFC3339 时间点。
    pub at: String,
    /// 步序（数值；MUST NOT 用标签字符串代替）。
    pub step: u32,
    pub label: Option<String>,
    /// 金额真值（`zc_id_scal-amount.mark`）；None ⇒ 该步无金额。
    pub amount: Option<Decimal>,
    /// 资金方向：in / out（有金额时必填）。
    pub direction: Option<String>,
}

/// Canonical 交易事实输入。
#[derive(Debug, Clone, PartialEq)]
pub struct CanonicalFactInput {
    /// 事实码（幂等键；同一码 + 同一内容 = 重放，内容变化追加新版本）。
    pub code: String,
    /// 事实标题（落 `notice`）。
    pub name: String,
    pub comments: Option<String>,
    /// 发生日 `YYYY-MM-DD` → `zc_id_scal-date` 真值 → `qk_date`。
    pub occurred_on: String,
    /// 目标 statement 叶（模型真叶：bank/cash/channel + 7 类订单叶；父表不在白名单）。
    pub leaf: String,
    /// `fk_place`（场所锚）。
    pub place_id: Option<i64>,
    /// `fk_subject`（主体锚）。
    pub subject_id: Option<i64>,
    /// 账户锚：需同时给出 `subject_id`（写主体↔账户有效关系桥）。
    pub account_id: Option<i64>,
    /// 票据锚：写事件↔票据有效关系桥。
    pub bill_id: Option<i64>,
    pub steps: Vec<CanonicalStepInput>,
}

/// 调用方叶名 → statement 叶表（白名单；未知/父表 fail-closed）。
///
/// 仅列模型**真叶**（无子表）：结算流水三叶 + 订单七叶。
/// `zc_id_stat-smt-voucher` / `zc_id_stat-trade_order` 是父表（各有子表），不得作为写入目标。
pub fn statement_table(leaf: &str) -> Option<&'static str> {
    match leaf {
        "bank" => Some("zc_id_stat-smt-bank"),
        "cash" => Some("zc_id_stat-smt-cash"),
        "channel" => Some("zc_id_stat-smt-channel"),
        "orde-consult" => Some("zc_id_orde-consult"),
        "orde-manual" => Some("zc_id_orde-manual"),
        "orde-payment" => Some("zc_id_orde-payment"),
        "orde-retail" => Some("zc_id_orde-retail"),
        "orde-storage" => Some("zc_id_orde-storage"),
        "orde-traffic" => Some("zc_id_orde-traffic"),
        "order-after-sales" => Some("zc_id_order-after_sales"),
        _ => None,
    }
}

/// 该叶是否承载金额列（`qk_income`/`qk_outgo`）；订单叶无金额列。
pub fn leaf_supports_amount(leaf: &str) -> bool {
    matches!(leaf, "bank" | "cash" | "channel")
}

/// timeline 形状缺陷（读侧数据质量异常；禁止静默当空交易）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TimelineDefect {
    NotArray,
    NotObject { index: usize },
    InvalidAt { index: usize },
    NonNumericStep { index: usize },
    InvalidLabel { index: usize },
    InvalidAmountId { index: usize },
}

impl std::fmt::Display for TimelineDefect {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NotArray => write!(f, "timeline 不是数组（旧扁平对象/非法载荷）"),
            Self::NotObject { index } => write!(f, "timeline[{index}] 不是对象"),
            Self::InvalidAt { index } => write!(f, "timeline[{index}].at 不是 RFC3339 字符串"),
            Self::NonNumericStep { index } => write!(f, "timeline[{index}].step 不是数值 step"),
            Self::InvalidLabel { index } => write!(f, "timeline[{index}].label 不是字符串"),
            Self::InvalidAmountId { index } => {
                write!(f, "timeline[{index}].amountId 不是字符串承载的标量 id")
            }
        }
    }
}

/// 校验并解析 canonical timeline（读径共用形状判据）。
pub fn parse_canonical_timeline(value: &Value) -> Result<Vec<TimelineStep>, TimelineDefect> {
    let items = value.as_array().ok_or(TimelineDefect::NotArray)?;
    items
        .iter()
        .enumerate()
        .map(|(index, item)| {
            let object = item
                .as_object()
                .ok_or(TimelineDefect::NotObject { index })?;
            let at = object
                .get("at")
                .and_then(Value::as_str)
                .ok_or(TimelineDefect::InvalidAt { index })?;
            DateTime::parse_from_rfc3339(at).map_err(|_| TimelineDefect::InvalidAt { index })?;
            let step = object
                .get("step")
                .and_then(Value::as_u64)
                .filter(|raw| *raw <= u32::MAX as u64)
                .ok_or(TimelineDefect::NonNumericStep { index })? as u32;
            let label = match object.get("label") {
                None | Some(Value::Null) => None,
                Some(Value::String(text)) => Some(text.clone()),
                Some(_) => return Err(TimelineDefect::InvalidLabel { index }),
            };
            let amount_id = match object.get("amountId") {
                None => None,
                Some(raw) => {
                    let text = raw
                        .as_str()
                        .filter(|s| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit()))
                        .ok_or(TimelineDefect::InvalidAmountId { index })?;
                    Some(
                        text.parse::<i64>()
                            .map_err(|_| TimelineDefect::InvalidAmountId { index })?,
                    )
                }
            };
            Ok(TimelineStep {
                at: at.to_string(),
                step,
                label,
                amount_id,
            })
        })
        .collect()
}

/// 坐标校验（4xx 早于任何写）：三坐标缺一 ⇒ 拒绝——否则会写入不可见行。
fn validate_coords(coords: (Option<i64>, Option<i64>, Option<i64>)) -> Result<(), AliothError> {
    if coords.0.is_none() || coords.1.is_none() || coords.2.is_none() {
        return Err(AliothError::BadRequest(
            "canonical 事实缺少完整本体坐标（TX/FHC/↓_EP 解析失败）：拒绝写入不可见行".into(),
        ));
    }
    Ok(())
}

/// 输入校验（4xx 早于任何写；不静默补值）。
fn validate_input(input: &CanonicalFactInput) -> Result<(), AliothError> {
    if input.code.trim().is_empty() {
        return Err(AliothError::BadRequest(
            "canonical 事实缺少 code（幂等键必填）".into(),
        ));
    }
    if input.steps.is_empty() {
        return Err(AliothError::BadRequest(
            "canonical 事实缺少 timeline 步骤（空交易不可晋级）".into(),
        ));
    }
    if statement_table(&input.leaf).is_none() {
        return Err(AliothError::BadRequest(format!(
            "未知叶名 \"{}\"：CTA-MODEL-004 白名单仅 bank/cash/channel + orde-consult/manual/payment/retail/storage/traffic + order-after-sales（父表不可写）",
            input.leaf
        )));
    }
    if !leaf_supports_amount(&input.leaf) && input.steps.iter().any(|s| s.amount.is_some()) {
        return Err(AliothError::BadRequest(format!(
            "{} 叶无金额列（qk_income/qk_outgo），带金额的事实不能写入",
            input.leaf
        )));
    }
    if input.bill_id.is_some() {
        return Err(AliothError::BadRequest(
            "statement 叶无票据桥，billId 已移出事实契约".into(),
        ));
    }
    if input.place_id.is_some() {
        return Err(AliothError::BadRequest(
            "statement 叶无场所列，placeId 不可写入".into(),
        ));
    }
    for (index, step) in input.steps.iter().enumerate() {
        if step.amount.is_some() && !matches!(step.direction.as_deref(), Some("in") | Some("out")) {
            return Err(AliothError::BadRequest(format!(
                "canonical timeline[{index}].direction 必填 in/out（金额方向）"
            )));
        }
    }
    NaiveDate::parse_from_str(input.occurred_on.trim(), "%Y-%m-%d").map_err(|_| {
        AliothError::BadRequest(format!(
            "canonical 事实发生日非法 \"{}\"（期望 YYYY-MM-DD）",
            input.occurred_on
        ))
    })?;
    for (index, step) in input.steps.iter().enumerate() {
        DateTime::parse_from_rfc3339(&step.at).map_err(|_| {
            AliothError::BadRequest(format!(
                "canonical timeline[{index}].at 非法 \"{}\"（期望 RFC3339）",
                step.at
            ))
        })?;
    }
    if input.account_id.is_some() && input.subject_id.is_none() {
        return Err(AliothError::BadRequest(
            "canonical 事实给出账户但缺主体：账户有效关系无法落桥".into(),
        ));
    }
    Ok(())
}

/// 模型有效关系桥（幂等、追加式）：账户桥需主体；重放补桥不删除既有桥。
async fn ensure_bridges(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    input: &CanonicalFactInput,
    _fact_id: i64,
    user_id: i64,
) -> Result<(), AliothError> {
    if let (Some(subject_id), Some(account_id)) = (input.subject_id, input.account_id) {
        insert_subject_account_bridge(&mut **tx, subject_id, account_id, &input.code, user_id)
            .await?;
    }
    Ok(())
}

/// 叶表铁律（`ALIOTH_ONTOLOGY_SPEC` §8.5 / `check-leaf-insert`）：目标表有子表 ⇒ 非叶表 ⇒ MUST
/// fail-closed。父表 INSERT 在 PostgreSQL 继承下会把行写进父表本身（并影响所有共享读径），
/// 违反「写入 MUST 走叶表实体」；白名单出现父表时必须在写前拒绝，而不是静默级联。
async fn ensure_target_is_leaf(pool: &PgPool, table: &str) -> Result<(), AliothError> {
    let children: Vec<String> = sqlx::query_scalar(
        r#"SELECT c.relname
             FROM pg_inherits i
             JOIN pg_class p ON p.oid = i.inhparent
             JOIN pg_class c ON c.oid = i.inhrelid
             JOIN pg_namespace n ON n.oid = p.relnamespace
            WHERE n.nspname = 'isahl' AND p.relname = $1
            ORDER BY c.relname"#,
    )
    .bind(table)
    .fetch_all(pool)
    .await
    .map_err(AliothError::from_sqlx)?;
    if !children.is_empty() {
        return Err(AliothError::BadRequest(format!(
            "叶表铁律：\"{table}\" 不是叶表（子表：{}）；请选择具体叶表事实类型",
            children.join(" / ")
        )));
    }
    Ok(())
}

/// 物化一条正式交易事实（单事务：事件 + 标量真值 + 模型有效关系）。
///
/// 幂等：同 `code` 最近一行内容（日期/场所/主体/timeline）相同 ⇒ 返回原 id、零新行；
/// 内容变化 ⇒ 追加新版本（旧行保留，MUST NOT 改写原始行）；桥按 `(左,右)` 幂等。
pub async fn materialize_exchange_fact(
    pool: &PgPool,
    input: CanonicalFactInput,
    coords: (Option<i64>, Option<i64>, Option<i64>),
    user_id: i64,
) -> Result<i64, AliothError> {
    validate_coords(coords)?;
    validate_input(&input)?;
    if let Some(table) = statement_table(&input.leaf) {
        ensure_target_is_leaf(pool, table).await?;
    }
    let mut tx = pool.begin().await.map_err(AliothError::from)?;
    let scalars = ScalarService::new(pool.clone());
    let date_id = scalars
        .find_or_create_date_tx(&mut tx, input.occurred_on.trim())
        .await?;

    let mut income = Decimal::ZERO;
    let mut outgo = Decimal::ZERO;
    for step in &input.steps {
        if let Some(amount) = step.amount {
            if step.direction.as_deref() == Some("in") {
                income += amount;
            } else if step.direction.as_deref() == Some("out") {
                outgo += amount;
            }
        }
    }
    let income_id = if income.is_zero() {
        None
    } else {
        Some(scalars.find_or_create_common_tx(&mut tx, income).await?)
    };
    let outgo_id = if outgo.is_zero() {
        None
    } else {
        Some(scalars.find_or_create_common_tx(&mut tx, outgo).await?)
    };

    if let Some((existing_id, qk_date, fk_subject, fk_object, existing_income, existing_outgo)) =
        latest_statement_fact(&mut *tx, &input.leaf, &input.code).await?
    {
        let identical = qk_date == Some(date_id)
            && fk_subject == input.subject_id
            && fk_object == input.account_id
            && existing_income == income_id
            && existing_outgo == outgo_id;
        if identical {
            ensure_bridges(&mut tx, &input, existing_id, user_id).await?;
            tx.commit().await.map_err(AliothError::from)?;
            return Ok(existing_id);
        }
    }

    let fact_id = insert_statement_fact(
        &mut *tx, &input, date_id, income_id, outgo_id, coords, user_id,
    )
    .await?;
    ensure_bridges(&mut tx, &input, fact_id, user_id).await?;
    tx.commit().await.map_err(AliothError::from)?;
    Ok(fact_id)
}

#[cfg(test)]
mod tests {
    use super::*;
    use common::testing::connect_test_db;

    /// 叶表铁律守卫：父表（`zc_id_stat-smt-voucher` 有 3 子表）必须被拒，真叶必须通过。
    #[tokio::test]
    async fn leaf_guard_rejects_parent_and_accepts_leaf() {
        let pool = connect_test_db().await;
        let err = ensure_target_is_leaf(&pool, "zc_id_stat-smt-voucher")
            .await
            .expect_err("结算凭证父表 MUST 被拒（叶表铁律）");
        assert!(
            err.to_string().contains("不是叶表"),
            "错误须指叶表铁律：{err}"
        );
        ensure_target_is_leaf(&pool, "zc_id_stat-smt-bank")
            .await
            .expect("银行流水叶表 MUST 通过");
    }
}
