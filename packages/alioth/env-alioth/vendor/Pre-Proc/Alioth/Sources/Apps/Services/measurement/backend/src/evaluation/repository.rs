//! 评估面仓储：公式解析 + 效果值落库/读回（全部对既有表，零 DDL）。
//!
//! SQL 全部为编译期常量：表名来自 [`EffectSpec`] 的常量句柄，不做运行期拼装。

use chrono::{DateTime, Utc};
use common::error::AliothError;
use rust_decimal::Decimal;
use sqlx::{PgPool, Row};

use crate::evaluation::{EffectSpec, EvaluationError};

#[derive(Debug, Clone)]
pub struct FormulaRow {
    pub id: i64,
    pub code: String,
    pub name: Option<String>,
    pub expression: String,
    pub active: bool,
    pub valid_at: Option<DateTime<Utc>>,
    pub invalid_at: Option<DateTime<Utc>>,
    pub context: serde_json::Value,
}

#[derive(Debug, Clone)]
pub struct EffectRow {
    pub id: i64,
    pub mark: Option<Decimal>,
    pub sk_unit: Option<i64>,
    pub uncertainty: Option<Decimal>,
    pub start_at: Option<DateTime<Utc>>,
    pub end_at: Option<DateTime<Utc>>,
}

const LIST_ACTIVE_SQL: &str = r#"SELECT id, code, notice, expression, active, valid_at, invalid_at, context
    FROM isahl."zc_id_formula"
    WHERE deleted_at IS NULL AND active = true
    ORDER BY notice NULLS LAST, id DESC"#;

const BY_CODE_SQL: &str = r#"SELECT id, code, notice, expression, active, valid_at, invalid_at, context
    FROM isahl."zc_id_formula"
    WHERE deleted_at IS NULL AND code = $1
    ORDER BY valid_at DESC NULLS LAST, id DESC
    LIMIT 2"#;

const BY_STANDARD_SQL: &str = r#"SELECT id, code, notice, expression, active, valid_at, invalid_at, context
    FROM isahl."zc_id_formula"
    WHERE deleted_at IS NULL
      AND active = true
      AND (valid_at IS NULL OR valid_at <= now())
      AND (invalid_at IS NULL OR now() < invalid_at)
      AND context->>'standard' = $1
    ORDER BY valid_at DESC NULLS LAST, id DESC
    LIMIT 2"#;

fn formula_from_row(row: &sqlx::postgres::PgRow) -> FormulaRow {
    FormulaRow {
        id: row.get("id"),
        code: row.get::<Option<String>, _>("code").unwrap_or_default(),
        name: row.get("notice"),
        expression: row
            .get::<Option<String>, _>("expression")
            .unwrap_or_default(),
        active: row.get::<Option<bool>, _>("active").unwrap_or(false),
        valid_at: row.get("valid_at"),
        invalid_at: row.get("invalid_at"),
        context: row
            .get::<Option<serde_json::Value>, _>("context")
            .unwrap_or(serde_json::Value::Null),
    }
}

/// 生效公式清单（只读面）。
pub async fn list_active(pool: &PgPool) -> Result<Vec<FormulaRow>, AliothError> {
    let rows = sqlx::query(LIST_ACTIVE_SQL)
        .fetch_all(pool)
        .await
        .map_err(|e| AliothError::Database(format!("读取公式清单失败：{e}")))?;
    Ok(rows.iter().map(formula_from_row).collect())
}

/// 解析唯一公式：显式 `formula_code` 优先，其次按标准码 + 生效窗口。
pub async fn resolve(
    pool: &PgPool,
    formula_code: Option<&str>,
    standard_code: Option<&str>,
) -> Result<FormulaRow, EvaluationError> {
    let key = formula_code.or(standard_code).unwrap_or_default();
    let rows = match (formula_code, standard_code) {
        (Some(code), _) => sqlx::query(BY_CODE_SQL)
            .bind(code)
            .fetch_all(pool)
            .await
            .map_err(|e| EvaluationError::InvalidInput(format!("查询公式失败：{e}")))?,
        (None, Some(standard)) => sqlx::query(BY_STANDARD_SQL)
            .bind(standard)
            .fetch_all(pool)
            .await
            .map_err(|e| EvaluationError::InvalidInput(format!("查询公式失败：{e}")))?,
        (None, None) => {
            return Err(EvaluationError::FormulaAmbiguous(
                "必须提供 formulaCode 或 standardCode".to_string(),
            ))
        }
    };
    let mut found: Vec<FormulaRow> = rows.iter().map(formula_from_row).collect();
    match found.len() {
        // 标准窗口路径的零命中与多命中同码（live spec :: Formula resolution by standard window
        // 要求 `FORMULA_RESOLUTION_AMBIGUOUS`）；显式 formulaCode 的零命中仍是 NOT_FOUND，
        // 因为调用方已给出唯一键，缺行是可区分的错误。
        0 if standard_code.is_some() => Err(EvaluationError::FormulaAmbiguous(key.to_string())),
        0 => Err(EvaluationError::FormulaNotFound(key.to_string())),
        1 => Ok(found.remove(0)),
        _ => Err(EvaluationError::FormulaAmbiguous(key.to_string())),
    }
}

/// 叶表 `start_at` 是否为时序类型（模型漂移守卫）。
///
/// 2026-11-15 E2E 实测：ns 库 `zc_id_scal-oper_effect-suppress.start_at` 仍为 `numeric`
/// （参考库已修为 timestamptz）⇒ 写入时序值会触发类型错误。此处前置判定，把不可用的
/// 叶显式回报为 409，而不是让写入以 500 数据库错误失败。
pub async fn start_at_is_temporal(pool: &PgPool, table: &str) -> Result<bool, AliothError> {
    let row = sqlx::query(
        "SELECT data_type FROM information_schema.columns
          WHERE table_schema = 'isahl' AND table_name = $1 AND column_name = 'start_at'",
    )
    .bind(table)
    .fetch_optional(pool)
    .await
    .map_err(|e| AliothError::Database(format!("读取列类型失败：{e}")))?;
    Ok(row
        .map(|row| row.get::<String, _>("data_type").contains("timestamp"))
        .unwrap_or(false))
}

/// 单位 id 是否真实存在于允许的单位表；不依赖模型表码。
pub async fn unit_in_domain(pool: &PgPool, table: &str, unit_id: i64) -> Result<bool, AliothError> {
    let sql = match table {
        "zc_id_unit-container" => {
            r#"SELECT EXISTS (SELECT 1 FROM isahl."zc_id_unit-container" WHERE id = $1 AND deleted_at IS NULL)"#
        }
        "zc_id_unit-duration" => {
            r#"SELECT EXISTS (SELECT 1 FROM isahl."zc_id_unit-duration" WHERE id = $1 AND deleted_at IS NULL)"#
        }
        _ => return Ok(false),
    };
    sqlx::query_scalar(sql)
        .bind(unit_id)
        .fetch_one(pool)
        .await
        .map_err(|e| AliothError::Database(format!("读取单位域失败：{e}")))
}

/// 写入一条效果值（SQL 来自 [`EffectSpec`] 的编译期常量）。
///
/// 调用方有事务时用 [`insert_effect_tx`]（同一事务内写效果叶与评估操作；
/// 任一步失败整体回滚）。
#[allow(clippy::too_many_arguments)]
pub async fn insert_effect(
    pool: &PgPool,
    spec: &EffectSpec,
    code: &str,
    notice: Option<&str>,
    mark: Decimal,
    sk_unit: Option<i64>,
    uncertainty: Option<Decimal>,
    start_at: Option<DateTime<Utc>>,
    end_at: Option<DateTime<Utc>>,
    operated_by: i64,
) -> Result<i64, AliothError> {
    let mut conn = pool
        .acquire()
        .await
        .map_err(|e| AliothError::Database(format!("获取数据库连接失败：{e}")))?;
    insert_effect_tx(
        &mut conn,
        spec,
        code,
        notice,
        mark,
        sk_unit,
        uncertainty,
        start_at,
        end_at,
        operated_by,
    )
    .await
}

/// 事务内写入一条效果值（与 [`insert_effect`] 同一 SQL）。
#[allow(clippy::too_many_arguments)]
pub async fn insert_effect_tx(
    tx: &mut sqlx::PgConnection,
    spec: &EffectSpec,
    code: &str,
    notice: Option<&str>,
    mark: Decimal,
    sk_unit: Option<i64>,
    uncertainty: Option<Decimal>,
    start_at: Option<DateTime<Utc>>,
    end_at: Option<DateTime<Utc>>,
    operated_by: i64,
) -> Result<i64, AliothError> {
    sqlx::query_scalar::<_, i64>(spec.insert_sql)
        .bind(code)
        .bind(notice)
        .bind(mark)
        .bind(sk_unit)
        .bind(uncertainty)
        .bind(start_at)
        .bind(end_at)
        .bind(operated_by)
        .fetch_one(&mut *tx)
        .await
        .map_err(|e| AliothError::Database(format!("写入效果值失败：{e}")))
}

/// 按 id 读回效果值。
pub async fn get_effect(
    pool: &PgPool,
    spec: &EffectSpec,
    id: i64,
) -> Result<Option<EffectRow>, AliothError> {
    let row = sqlx::query(spec.get_sql)
        .bind(id)
        .fetch_optional(pool)
        .await
        .map_err(|e| AliothError::Database(format!("读取效果值失败：{e}")))?;
    Ok(row.map(|row| EffectRow {
        id: row.get("id"),
        mark: row.get("mark"),
        sk_unit: row.get("sk_unit"),
        uncertainty: row.get("uncertainty"),
        start_at: row.get("start_at"),
        end_at: row.get("end_at"),
    }))
}

/// 效果聚合行（读模型叶表：mark / uncertainty / precision_ / retain_signal）。
#[derive(Debug, Clone)]
pub struct EffectSummaryRow {
    pub effect: &'static str,
    pub count: i64,
    pub sum: Decimal,
    pub avg: Decimal,
    pub avg_uncertainty: Decimal,
    pub retained: i64,
    pub avg_precision: Decimal,
}

// 四张标度叶的聚合 SQL 全部为编译期常量（禁止运行期拼装表名）；C4D- 前缀 = 模拟分区唯一边界。
// 想定归属不在叶行上（模型事实），经 `zc_id_oper-effect_evaluate.meta.c4d.effectIds` 反查
// `scenarioId`：`$3` 为空即不限定想定，非空则只聚合被该想定的评估行引用的叶行。
const DAMAGE_SUMMARY_SQL: &str = r#"SELECT count(*) AS n, COALESCE(sum(mark), 0) AS sum_mark,
    COALESCE(avg(mark), 0) AS avg_mark, COALESCE(avg(uncertainty), 0) AS avg_unc,
    COALESCE(sum(CASE WHEN retain_signal THEN 1 ELSE 0 END), 0) AS retained,
    COALESCE(avg(precision_), 0) AS avg_prec
    FROM isahl."zc_id_scal-oper_effect-damage" l
    WHERE l.deleted_at IS NULL AND l.code LIKE 'C4D-%'
      AND ($1::timestamptz IS NULL OR l.start_at >= $1)
      AND ($2::timestamptz IS NULL OR l.start_at < $2)
      AND ($3::text IS NULL OR EXISTS (
            SELECT 1 FROM isahl."zc_id_oper-effect_evaluate" e
            WHERE e.meta->'c4d'->>'scenarioId' = $3
              AND e.meta->'c4d'->'effectIds' @> to_jsonb(l.id::text)))"#;
const EXPOSURE_SUMMARY_SQL: &str = r#"SELECT count(*) AS n, COALESCE(sum(mark), 0) AS sum_mark,
    COALESCE(avg(mark), 0) AS avg_mark, COALESCE(avg(uncertainty), 0) AS avg_unc,
    COALESCE(sum(CASE WHEN retain_signal THEN 1 ELSE 0 END), 0) AS retained,
    COALESCE(avg(precision_), 0) AS avg_prec
    FROM isahl."zc_id_scal-oper_effect-exposure" l
    WHERE l.deleted_at IS NULL AND l.code LIKE 'C4D-%'
      AND ($1::timestamptz IS NULL OR l.start_at >= $1)
      AND ($2::timestamptz IS NULL OR l.start_at < $2)
      AND ($3::text IS NULL OR EXISTS (
            SELECT 1 FROM isahl."zc_id_oper-effect_evaluate" e
            WHERE e.meta->'c4d'->>'scenarioId' = $3
              AND e.meta->'c4d'->'effectIds' @> to_jsonb(l.id::text)))"#;
const READINESS_SUMMARY_SQL: &str = r#"SELECT count(*) AS n, COALESCE(sum(mark), 0) AS sum_mark,
    COALESCE(avg(mark), 0) AS avg_mark, COALESCE(avg(uncertainty), 0) AS avg_unc,
    COALESCE(sum(CASE WHEN retain_signal THEN 1 ELSE 0 END), 0) AS retained,
    COALESCE(avg(precision_), 0) AS avg_prec
    FROM isahl."zc_id_scal-oper_effect-readiness" l
    WHERE l.deleted_at IS NULL AND l.code LIKE 'C4D-%'
      AND ($1::timestamptz IS NULL OR l.start_at >= $1)
      AND ($2::timestamptz IS NULL OR l.start_at < $2)
      AND ($3::text IS NULL OR EXISTS (
            SELECT 1 FROM isahl."zc_id_oper-effect_evaluate" e
            WHERE e.meta->'c4d'->>'scenarioId' = $3
              AND e.meta->'c4d'->'effectIds' @> to_jsonb(l.id::text)))"#;
const SUPPRESS_SUMMARY_SQL: &str = r#"SELECT count(*) AS n, COALESCE(sum(mark), 0) AS sum_mark,
    COALESCE(avg(mark), 0) AS avg_mark, COALESCE(avg(uncertainty), 0) AS avg_unc,
    COALESCE(sum(CASE WHEN retain_signal THEN 1 ELSE 0 END), 0) AS retained,
    COALESCE(avg(precision_), 0) AS avg_prec
    FROM isahl."zc_id_scal-oper_effect-suppress" l
    WHERE l.deleted_at IS NULL AND l.code LIKE 'C4D-%'
      AND ($1::timestamptz IS NULL OR l.start_at >= $1)
      AND ($2::timestamptz IS NULL OR l.start_at < $2)
      AND ($3::text IS NULL OR EXISTS (
            SELECT 1 FROM isahl."zc_id_oper-effect_evaluate" e
            WHERE e.meta->'c4d'->>'scenarioId' = $3
              AND e.meta->'c4d'->'effectIds' @> to_jsonb(l.id::text)))"#;

/// 四类效果的模型叶聚合（可选时间窗按 `start_at` 过滤，可选 `scenario_id` 按评估行想定过滤）。
pub async fn effect_summary(
    pool: &PgPool,
    since: Option<DateTime<Utc>>,
    until: Option<DateTime<Utc>>,
    scenario_id: Option<&str>,
) -> Result<Vec<EffectSummaryRow>, AliothError> {
    let mut out = Vec::with_capacity(4);

    let row = sqlx::query(DAMAGE_SUMMARY_SQL)
        .bind(since)
        .bind(until)
        .bind(scenario_id)
        .fetch_one(pool)
        .await
        .map_err(|e| AliothError::Database(format!("效果聚合失败（damage）：{e}")))?;
    out.push(EffectSummaryRow {
        effect: "damage",
        count: row.get("n"),
        sum: row.get("sum_mark"),
        avg: row.get("avg_mark"),
        avg_uncertainty: row.get("avg_unc"),
        retained: row.get("retained"),
        avg_precision: row.get("avg_prec"),
    });

    let row = sqlx::query(EXPOSURE_SUMMARY_SQL)
        .bind(since)
        .bind(until)
        .bind(scenario_id)
        .fetch_one(pool)
        .await
        .map_err(|e| AliothError::Database(format!("效果聚合失败（exposure）：{e}")))?;
    out.push(EffectSummaryRow {
        effect: "exposure",
        count: row.get("n"),
        sum: row.get("sum_mark"),
        avg: row.get("avg_mark"),
        avg_uncertainty: row.get("avg_unc"),
        retained: row.get("retained"),
        avg_precision: row.get("avg_prec"),
    });

    let row = sqlx::query(READINESS_SUMMARY_SQL)
        .bind(since)
        .bind(until)
        .bind(scenario_id)
        .fetch_one(pool)
        .await
        .map_err(|e| AliothError::Database(format!("效果聚合失败（readiness）：{e}")))?;
    out.push(EffectSummaryRow {
        effect: "readiness",
        count: row.get("n"),
        sum: row.get("sum_mark"),
        avg: row.get("avg_mark"),
        avg_uncertainty: row.get("avg_unc"),
        retained: row.get("retained"),
        avg_precision: row.get("avg_prec"),
    });

    let row = sqlx::query(SUPPRESS_SUMMARY_SQL)
        .bind(since)
        .bind(until)
        .bind(scenario_id)
        .fetch_one(pool)
        .await
        .map_err(|e| AliothError::Database(format!("效果聚合失败（suppress）：{e}")))?;
    out.push(EffectSummaryRow {
        effect: "suppress",
        count: row.get("n"),
        sum: row.get("sum_mark"),
        avg: row.get("avg_mark"),
        avg_uncertainty: row.get("avg_unc"),
        retained: row.get("retained"),
        avg_precision: row.get("avg_prec"),
    });

    Ok(out)
}
