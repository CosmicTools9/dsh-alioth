//! 评估公式求值面（change `add-evaluation-formula-api`）。
//!
//! 设计要点（见 change design.md）：
//! - 公式来源在**代码层**解析（模型无 standard→formula 引用）；生效窗口读 `zc_id_formula`。
//! - 求值是纯算术（[`expression`]），绝不执行 SQL。
//! - 结果写入既有 `zc_id_scal-oper_effect-*` 叶；单位域按效果类型在代码层白名单校验。
//! - 不新增表、不新增列、不写 `isahl_meta`。
//!
//! SQL 一律是编译期常量（`StaticSql` 语义）——表名来自本模块常量，不做运行期拼装。

pub mod expression;
pub mod handlers;
pub mod repository;

use std::collections::BTreeMap;

use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use thiserror::Error;

/// NGAC 资源名（写鉴权面；与 gateway-host `resource_registry` 的 `evaluation` 注册一致）。
pub const RESOURCE_EVALUATION: &str = "evaluation";

/// 效果类型 → 叶表（常量 SQL）+ 允许单位表。
///
/// 表码由模型下发的叶表 `id` 默认值负责，代码不持有模型版本内部分配
/// （`gen_next_uid(540..543)` / 253 / 257 会随模型同步漂移）。
#[derive(Debug, Clone, Copy)]
pub struct EffectSpec {
    pub effect: &'static str,
    pub code_prefix: &'static str,
    /// 叶表名（不含 schema 前缀），供 schema 前置校验使用。
    pub table: &'static str,
    /// 允许单位表；校验按真实行归属，不比较表码。
    pub unit_domain: Option<&'static str>,
    pub insert_sql: &'static str,
    pub get_sql: &'static str,
}

// id 交给叶表模型生成的默认值（`gen_next_uid(<模型表码>)`）。
// MUST NOT 在代码里写死表码：模型同步会重新分配表码。
const DAMAGE_INSERT: &str = r#"INSERT INTO isahl."zc_id_scal-oper_effect-damage"
    (code, notice, mark, sk_unit, uncertainty, start_at, end_at, operated_by_id)
    VALUES ($1, $2, $3, $4, $5, COALESCE($6, now()), $7, $8) RETURNING id"#;
const DAMAGE_GET: &str = r#"SELECT id, mark, sk_unit, uncertainty, start_at, end_at
    FROM isahl."zc_id_scal-oper_effect-damage" WHERE id = $1 AND deleted_at IS NULL"#;

const EXPOSURE_INSERT: &str = r#"INSERT INTO isahl."zc_id_scal-oper_effect-exposure"
    (code, notice, mark, sk_unit, uncertainty, start_at, end_at, operated_by_id)
    VALUES ($1, $2, $3, $4, $5, COALESCE($6, now()), $7, $8) RETURNING id"#;
const EXPOSURE_GET: &str = r#"SELECT id, mark, sk_unit, uncertainty, start_at, end_at
    FROM isahl."zc_id_scal-oper_effect-exposure" WHERE id = $1 AND deleted_at IS NULL"#;

const READINESS_INSERT: &str = r#"INSERT INTO isahl."zc_id_scal-oper_effect-readiness"
    (code, notice, mark, sk_unit, uncertainty, start_at, end_at, operated_by_id)
    VALUES ($1, $2, $3, $4, $5, COALESCE($6, now()), $7, $8) RETURNING id"#;
const READINESS_GET: &str = r#"SELECT id, mark, sk_unit, uncertainty, start_at, end_at
    FROM isahl."zc_id_scal-oper_effect-readiness" WHERE id = $1 AND deleted_at IS NULL"#;

const SUPPRESS_INSERT: &str = r#"INSERT INTO isahl."zc_id_scal-oper_effect-suppress"
    (code, notice, mark, sk_unit, uncertainty, start_at, end_at, operated_by_id)
    VALUES ($1, $2, $3, $4, $5, COALESCE($6, now()), $7, $8) RETURNING id"#;
const SUPPRESS_GET: &str = r#"SELECT id, mark, sk_unit, uncertainty, start_at, end_at
    FROM isahl."zc_id_scal-oper_effect-suppress" WHERE id = $1 AND deleted_at IS NULL"#;

pub const EFFECTS: [EffectSpec; 4] = [
    EffectSpec {
        effect: "damage",
        code_prefix: "EVD",
        table: "zc_id_scal-oper_effect-damage",
        unit_domain: Some("zc_id_unit-container"),
        insert_sql: DAMAGE_INSERT,
        get_sql: DAMAGE_GET,
    },
    EffectSpec {
        effect: "exposure",
        code_prefix: "EVE",
        table: "zc_id_scal-oper_effect-exposure",
        unit_domain: Some("zc_id_unit-duration"),
        insert_sql: EXPOSURE_INSERT,
        get_sql: EXPOSURE_GET,
    },
    EffectSpec {
        effect: "readiness",
        code_prefix: "EVR",
        table: "zc_id_scal-oper_effect-readiness",
        unit_domain: None,
        insert_sql: READINESS_INSERT,
        get_sql: READINESS_GET,
    },
    EffectSpec {
        effect: "suppress",
        code_prefix: "EVS",
        table: "zc_id_scal-oper_effect-suppress",
        unit_domain: None,
        insert_sql: SUPPRESS_INSERT,
        get_sql: SUPPRESS_GET,
    },
];

pub fn effect_spec(effect: &str) -> Option<&'static EffectSpec> {
    EFFECTS.iter().find(|spec| spec.effect == effect)
}

/// 评估请求（POST body；JSON 字段 = camelCase）。
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EvaluateRequest {
    /// 显式公式码；与 `standard_code` 二选一。
    #[serde(default)]
    pub formula_code: Option<String>,
    /// 标准码：按 `zc_id_formula.context->>'standard'` + 生效窗口解析。
    #[serde(default)]
    pub standard_code: Option<String>,
    /// 效果类型：`damage|suppress|readiness|exposure`。
    pub effect: String,
    /// 变量 → 值（数字或十进制字符串）。
    pub inputs: BTreeMap<String, serde_json::Value>,
    /// 单位 id（字符串承载 bigint）；仅在该效果允许单位时可用。
    #[serde(default)]
    pub unit_id: Option<String>,
    /// 不确定度（数字或十进制字符串）。
    #[serde(default)]
    pub uncertainty: Option<serde_json::Value>,
    /// 测量窗口（RFC3339）。
    #[serde(default)]
    pub start_at: Option<String>,
    #[serde(default)]
    pub end_at: Option<String>,
    /// 测量者 id；缺省为调用者。
    #[serde(default)]
    pub operated_by: Option<String>,
}

/// 评估结果（响应；JSON 字段 = camelCase）。
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct EvaluationDto {
    pub id: String,
    pub effect: String,
    pub value: String,
    pub unit_id: Option<String>,
    pub uncertainty: Option<String>,
    pub start_at: Option<String>,
    pub end_at: Option<String>,
    pub formula_id: String,
    pub formula_code: String,
    pub formula_version: Option<String>,
}

/// 公式条目（响应；JSON 字段 = camelCase）。
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FormulaDto {
    pub id: String,
    pub code: String,
    pub name: Option<String>,
    pub expression: String,
    pub active: bool,
    pub valid_at: Option<String>,
    pub invalid_at: Option<String>,
    pub standard: Option<String>,
    pub effect: Option<String>,
    pub context: serde_json::Value,
}

/// 求值/落库错误：错误码稳定，供前端与测试断言。
#[derive(Debug, Error, PartialEq, Eq)]
pub enum EvaluationError {
    #[error("公式解析歧义：{0}")]
    FormulaAmbiguous(String),
    #[error("公式不存在：{0}")]
    FormulaNotFound(String),
    #[error("未知效果类型：{0}")]
    UnknownEffect(String),
    #[error("{code}: {detail}")]
    Expression { code: &'static str, detail: String },
    #[error("单位越界：{0}")]
    UnitOutOfDomain(String),
    #[error("输入值非法：{0}")]
    InvalidInput(String),
}

impl EvaluationError {
    pub fn code(&self) -> &'static str {
        match self {
            Self::FormulaAmbiguous(_) => "FORMULA_RESOLUTION_AMBIGUOUS",
            Self::FormulaNotFound(_) => "FORMULA_NOT_FOUND",
            Self::UnknownEffect(_) => "UNKNOWN_EFFECT",
            Self::Expression { code, .. } => code,
            Self::UnitOutOfDomain(_) => "UNIT_OUT_OF_DOMAIN",
            Self::InvalidInput(_) => "INVALID_INPUT",
        }
    }
}

/// JSON 值 → 十进制（接受数字与十进制字符串；拒绝其它形态）。
pub fn decimal_from_json(value: &serde_json::Value) -> Result<Decimal, EvaluationError> {
    match value {
        serde_json::Value::String(text) => text
            .trim()
            .parse::<Decimal>()
            .map_err(|_| EvaluationError::InvalidInput(format!("不是十进制数：{text}"))),
        serde_json::Value::Number(number) => number
            .to_string()
            .parse::<Decimal>()
            .map_err(|_| EvaluationError::InvalidInput(format!("不是十进制数：{number}"))),
        other => Err(EvaluationError::InvalidInput(format!(
            "不支持的值类型（期望数字或字符串）：{other}"
        ))),
    }
}

/// `option` 形式的 JSON 值 → `Option<Decimal>`。
pub fn opt_decimal_from_json(
    value: Option<&serde_json::Value>,
) -> Result<Option<Decimal>, EvaluationError> {
    match value {
        None | Some(serde_json::Value::Null) => Ok(None),
        Some(v) => decimal_from_json(v).map(Some),
    }
}

/// 单位校验：存在性规则 + 真实行归属（由调用方查询允许表后传入）。
///
/// `in_domain` 必须是 `SELECT EXISTS (... WHERE id = $1)` 的结果；不再比较表码。
pub fn validate_unit(
    spec: &EffectSpec,
    unit_id: Option<i64>,
    in_domain: bool,
) -> Result<(), EvaluationError> {
    match (spec.unit_domain, unit_id) {
        (None, None) => Ok(()),
        (None, Some(_)) => Err(EvaluationError::UnitOutOfDomain(format!(
            "效果 `{}` 采用比例口径，不接受单位",
            spec.effect
        ))),
        (Some(name), None) => Err(EvaluationError::UnitOutOfDomain(format!(
            "效果 `{}` 需要单位，允许集合：{name}",
            spec.effect
        ))),
        (Some(name), Some(id)) => {
            if in_domain {
                Ok(())
            } else {
                Err(EvaluationError::UnitOutOfDomain(format!(
                    "单位 id {id} 不属于 {name}（允许集合：{name}）"
                )))
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unit_domain_names_are_model_tables() {
        assert_eq!(
            effect_spec("damage").unwrap().unit_domain,
            Some("zc_id_unit-container")
        );
        assert_eq!(
            effect_spec("exposure").unwrap().unit_domain,
            Some("zc_id_unit-duration")
        );
        assert!(effect_spec("readiness").unwrap().unit_domain.is_none());
        assert!(effect_spec("suppress").unwrap().unit_domain.is_none());
        assert!(effect_spec("unknown").is_none());
    }

    #[test]
    fn insert_sql_leaves_id_to_model_default() {
        for spec in EFFECTS.iter() {
            assert!(
                !spec.insert_sql.contains("gen_next_uid("),
                "{} 的 INSERT MUST NOT 硬编码表码",
                spec.effect
            );
            assert!(
                spec.insert_sql.contains("RETURNING id"),
                "{} 的 INSERT 应回读模型生成的 id",
                spec.effect
            );
        }
    }

    #[test]
    fn unit_domain_requires_existing_row() {
        let damage = effect_spec("damage").unwrap();
        assert!(validate_unit(damage, Some(42), true).is_ok());
        assert_eq!(
            validate_unit(damage, Some(42), false).unwrap_err().code(),
            "UNIT_OUT_OF_DOMAIN"
        );
        assert!(validate_unit(damage, None, false).is_err());
        assert!(validate_unit(effect_spec("suppress").unwrap(), Some(42), true).is_err());
    }

    #[test]
    fn decimals_accept_numbers_and_strings() {
        let from_string = decimal_from_json(&serde_json::json!("12.5")).unwrap();
        let from_number = decimal_from_json(&serde_json::json!(12.5)).unwrap();
        assert_eq!(from_string, from_number);
        assert_eq!(
            decimal_from_json(&serde_json::json!(true))
                .unwrap_err()
                .code(),
            "INVALID_INPUT"
        );
    }

    #[test]
    fn requests_and_responses_use_camel_case_json() {
        let raw = serde_json::json!({
            "formulaCode": "EVAL-DEMO-01",
            "standardCode": "STD-MIL-01",
            "effect": "damage",
            "inputs": {"ammo": "12"},
            "unitId": "16888498602639360",
            "startAt": "2026-11-15T00:00:00Z",
            "operatedBy": "1"
        });
        let req: EvaluateRequest = serde_json::from_value(raw).unwrap();
        assert_eq!(req.formula_code.as_deref(), Some("EVAL-DEMO-01"));
        assert_eq!(req.standard_code.as_deref(), Some("STD-MIL-01"));
        assert_eq!(req.unit_id.as_deref(), Some("16888498602639360"));
        assert_eq!(req.start_at.as_deref(), Some("2026-11-15T00:00:00Z"));
        assert_eq!(req.operated_by.as_deref(), Some("1"));

        let dto = EvaluationDto {
            id: "1".into(),
            effect: "damage".into(),
            value: "3".into(),
            unit_id: Some("2".into()),
            uncertainty: None,
            start_at: None,
            end_at: None,
            formula_id: "3".into(),
            formula_code: "EVAL-DEMO-01".into(),
            formula_version: None,
        };
        let out = serde_json::to_value(dto).unwrap();
        assert!(out.get("unitId").is_some());
        assert!(out.get("formulaCode").is_some());
    }
}
