//! transform 规则的**唯一**运行入口 = 平台表达式引擎（`runtime-engine::RhaiExpressionEngine`）。
//!
//! 规约来源：`openspec/specs/expression-engine/spec.md`（平台唯一表达式语言 = Rhai；
//! MUST NOT 并存第二套文法）。`zc_id_form-mapping.expression` 承载的规则文本即 Rhai 脚本，
//! 求值/校验都必须经本模块，MUST NOT 自建解释器或管道文法解析器。
//!
//! ## 脚本契约（v2，写入面 MUST 遵守）
//!
//! 脚本按源记录行求值（上下文 = 该行顶层字段：可作标识符的键以裸名注入，全部键经
//! `ctx["键"]` 索引），返回值 MUST 为映射：
//!
//! ```text
//! #{ "values": #{ "<target>": <value>, ... }, "drop_if_empty": ["<col>", ...] }
//! ```
//!
//! - `values`：目标列 → 值。值为 `()` 表示该列**跳过**（源缺/算子失败），不写入。
//! - `drop_if_empty`（可选）：这些列在合并后的行中缺/空 ⇒ 整行判脏（原行返回、不回写）。
//! - 合并语义：`values` 叠加在源行之上（源列保留，便于审计）。
//!
//! 写入侧/装配侧校验 = [`validate_functions`]：`validate_functions`（标识符集未知时的
//! 正确退化：语法 + 受控自由函数白名单）。求值形态非法（非映射 / 缺 `values`）⇒ fail-closed。

use std::collections::HashMap;

use common::AliothError;
use runtime_engine::RhaiExpressionEngine;
use serde_json::{Map, Value};

/// 单条记录应用一个规则脚本的结果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RuleOutcome {
    pub timeline: Value,
    pub mapped: usize,
    pub skipped: usize,
    pub dropped: bool,
    /// `drop_if_empty` 命中（合并后仍为空）的列名——失败原因的留痕面。
    pub drop_columns: Vec<String>,
}

pub(crate) fn validation_error(message: String) -> AliothError {
    AliothError::Validation {
        field: "expression".into(),
        message,
    }
}

/// 写入侧/装配侧校验（fail-closed）：语法 + 受控自由函数白名单。
pub fn validate_functions(expression: &str) -> Result<(), AliothError> {
    RhaiExpressionEngine::new()
        .validate_functions(expression)
        .map_err(|e| validation_error(format!("transform 规则表达式非法：{e}")))
}

/// 空白判定（缺 / null / trim 后空串）。
pub fn is_blank(v: Option<&Value>) -> bool {
    v.is_none_or(|v| v.is_null() || v.as_str().is_some_and(|s| s.trim().is_empty()))
}

/// 脚本求值结果的结构化读取（fail-closed）。
fn read_contract(out: Value) -> Result<(Map<String, Value>, Vec<String>), AliothError> {
    let Value::Object(env) = out else {
        return Err(validation_error(
            "transform 规则求值结果 MUST 为映射 #{ \"values\": #{...}, \"drop_if_empty\": [...] }"
                .into(),
        ));
    };
    let values = env
        .get("values")
        .and_then(Value::as_object)
        .ok_or_else(|| validation_error("transform 规则求值结果缺少 `values` 映射".into()))?;
    let drop_if_empty = env
        .get("drop_if_empty")
        .and_then(Value::as_array)
        .map(|cols| {
            cols.iter()
                .filter_map(|c| c.as_str().map(str::to_string))
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    Ok((values.clone(), drop_if_empty))
}

/// 对单条记录应用一个规则脚本。求值失败 / 结果形态非法 ⇒ Err（fail-closed，不静默跳行）。
pub fn apply_rules(timeline: &Value, script: &str) -> Result<RuleOutcome, AliothError> {
    let Some(obj) = timeline.as_object() else {
        // 非对象 timeline：无源字段可映射（既有语义：原样返回，执行面计 1 个程序跳过）。
        return Ok(RuleOutcome {
            timeline: timeline.clone(),
            mapped: 0,
            skipped: 1,
            dropped: false,
            drop_columns: Vec::new(),
        });
    };
    let vars: HashMap<String, Value> = obj.iter().map(|(k, v)| (k.clone(), v.clone())).collect();
    let raw = RhaiExpressionEngine::new()
        .evaluate(script, &vars)
        .map_err(|e| validation_error(format!("transform 规则求值失败：{e}")))?;
    let (values, drop_if_empty) = read_contract(raw)?;

    // 血缘：映射结果**叠加**在原行之上（原列保留），便于回溯源值与目标值对应关系。
    let mut next = obj.clone();
    let mut mapped = 0;
    let mut skipped = 0;
    for (target, value) in values {
        if value.is_null() {
            skipped += 1;
            continue;
        }
        next.insert(target, value);
        mapped += 1;
    }
    let drop_columns: Vec<String> = drop_if_empty
        .iter()
        .filter(|col| is_blank(next.get(*col)))
        .cloned()
        .collect();
    let dropped = !drop_columns.is_empty();
    Ok(RuleOutcome {
        timeline: if dropped {
            timeline.clone()
        } else {
            Value::Object(next)
        },
        mapped,
        skipped,
        dropped,
        drop_columns,
    })
}

// ── 脚本生成（LLM adapter 装配面）────────────────────────────────────────────

/// Rhai 字符串字面量（双引号 + 反斜杠/控制字符转义）。
pub fn rhai_string(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len() + 2);
    out.push('"');
    for ch in raw.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            _ => out.push(ch),
        }
    }
    out.push('"');
    out
}

/// 单个清洗算子 → (语句前缀, 结果表达式)。`prev` = 上一算子结果变量名。
///
/// 语义与既有实现逐条对齐：`trim` 仅对字符串生效；`cast:number`/`cast:date` 失败 ⇒ `()`；
/// `enum:k=v` 仅对字符串生效、未命中 ⇒ `()`；非字符串原样透传。
pub fn column_op_statements(
    op: &str,
    idx: usize,
    prev: &str,
) -> Result<(Vec<String>, String), AliothError> {
    let spec = op.trim();
    let var = format!("__r{idx}");
    if spec == "trim" {
        return Ok((
            vec![format!(
                "let {var} = {prev};\nif type_of({var}) == \"string\" {{ {var}.trim(); }}"
            )],
            var,
        ));
    }
    if let Some(rest) = spec.strip_prefix("cast:") {
        let target = rest.trim();
        if target == "number" {
            return Ok((vec![format!("let {var} = to_number({prev});")], var));
        }
        if target == "date" {
            return Ok((vec![format!("let {var} = to_date_iso({prev});")], var));
        }
        if let Some(fmt) = target.strip_prefix("date:") {
            if fmt.trim().is_empty() {
                return Err(validation_error("cast:date 缺少格式串".into()));
            }
            return Ok((
                vec![format!(
                    "let {var} = to_date_iso_fmt({prev}, {});",
                    rhai_string(fmt.trim())
                )],
                var,
            ));
        }
        return Err(validation_error(format!(
            "未知 cast 目标（支持 number/date/date:fmt）：{target}"
        )));
    }
    if let Some(rest) = spec.strip_prefix("enum:") {
        let pairs = parse_enum_pairs(rest)?;
        let map_var = format!("__m{idx}");
        let entries = pairs
            .iter()
            .map(|(k, v)| format!("{}: {}", rhai_string(k), rhai_string(v)))
            .collect::<Vec<_>>()
            .join(", ");
        let mut stmts = vec![format!("let {map_var} = #{{ {entries} }};")];
        stmts.push(format!(
            "let {var} = if type_of({prev}) == \"string\" {{ if {map_var}.contains({prev}) {{ {map_var}[{prev}] }} else {{ () }} }} else {{ {prev} }};"
        ));
        return Ok((stmts, var));
    }
    Err(validation_error(format!("未知算子：{spec}")))
}

fn parse_enum_pairs(spec: &str) -> Result<Vec<(String, String)>, AliothError> {
    spec.split(',')
        .map(|pair| {
            pair.split_once('=')
                .map(|(k, v)| (k.trim().to_string(), v.trim().to_string()))
                .ok_or_else(|| validation_error(format!("enum 算子对格式非法（应为 k=v）：{pair}")))
        })
        .collect()
}

/// 一条 adapter 列映射（target/source/ops）→ 脚本语句。
fn mapping_statements(
    target: &str,
    source: &str,
    ops: &[String],
    rule_idx: usize,
) -> Result<Vec<String>, AliothError> {
    let src_var = format!("__v{rule_idx}");
    let mut stmts = vec![format!("let {src_var} = ctx[{}];", rhai_string(source))];
    let mut body = Vec::new();
    let mut prev = src_var.clone();
    for (op_idx, op) in ops.iter().enumerate() {
        let (s, next_var) = column_op_statements(op, rule_idx * 100 + op_idx, &prev)?;
        body.extend(s);
        prev = next_var;
    }
    body.push(format!("out[{}] = {prev};", rhai_string(target)));
    stmts.push(format!(
        "if {src_var} == () {{ out[{}] = (); }} else {{ {} }}",
        rhai_string(target),
        body.join(" ")
    ));
    Ok(stmts)
}

/// 声明式 adapter → Rhai 规则脚本（装配面唯一生成器）。
///
/// `columns[].ops` 与本服务的算子词表一一对应（`trim` / `cast:number` / `cast:date[:fmt]` /
/// `enum:k=v`）；`cleaning.drop_if_empty` → 脚本 `drop_if_empty` 列表。
pub fn adapter_to_script(
    adapter: &crate::llm_adapter::FileAdapterDto,
) -> Result<String, AliothError> {
    let mut stmts = vec!["let out = #{};".to_string()];
    for (idx, col) in adapter.columns.iter().enumerate() {
        stmts.extend(mapping_statements(&col.tgt, &col.src, &col.ops, idx)?);
    }
    let drops = adapter
        .cleaning
        .drop_if_empty
        .iter()
        .map(|c| rhai_string(c))
        .collect::<Vec<_>>()
        .join(", ");
    stmts.push(format!(
        "#{{ \"values\": out, \"drop_if_empty\": [{drops}] }}"
    ));
    Ok(stmts.join("\n"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::llm_adapter::{AdapterColumnDto, CleaningSpecDto, FileAdapterDto};
    use serde_json::json;

    fn adapter(columns: Vec<(&str, &str, Vec<&str>)>, drops: Vec<&str>) -> FileAdapterDto {
        FileAdapterDto {
            format: "csv".into(),
            sheet: None,
            header_row: None,
            columns: columns
                .into_iter()
                .map(|(src, tgt, ops)| AdapterColumnDto {
                    src: src.into(),
                    tgt: tgt.into(),
                    column_type: None,
                    ops: ops.into_iter().map(str::to_string).collect(),
                })
                .collect(),
            cleaning: CleaningSpecDto {
                drop_if_empty: drops.into_iter().map(str::to_string).collect(),
            },
            confidence: 1.0,
        }
    }

    #[test]
    fn generated_script_passes_engine_validation() {
        let dto = adapter(
            vec![
                ("qty", "amount", vec!["cast:number"]),
                ("日期", "voucherDate", vec!["trim", "cast:date"]),
                ("x", "d", vec!["cast:date:%d/%m/%Y"]),
                ("k", "kind", vec!["enum:A=1,B=2"]),
            ],
            vec!["amount"],
        );
        let script = adapter_to_script(&dto).expect("script");
        validate_functions(&script).expect("validated");
    }

    #[test]
    fn applies_mappings_and_skips_failed_casts() {
        let dto = adapter(
            vec![
                ("qty", "amount", vec!["cast:number"]),
                ("text", "n", vec!["cast:number"]),
            ],
            vec![],
        );
        let script = adapter_to_script(&dto).unwrap();
        let out = apply_rules(&json!({"qty": "42", "text": "abc"}), &script).unwrap();
        assert_eq!(out.timeline["amount"], json!(42));
        assert_eq!(out.mapped, 1);
        assert_eq!(out.skipped, 1);
        assert_eq!(out.timeline["qty"], json!("42"));
    }

    #[test]
    fn missing_source_counts_as_skipped() {
        let dto = adapter(vec![("absent", "t", vec![])], vec![]);
        let script = adapter_to_script(&dto).unwrap();
        let out = apply_rules(&json!({"x": 1}), &script).unwrap();
        assert_eq!(out.skipped, 1);
        assert!(out.timeline.get("t").is_none());
    }

    #[test]
    fn drop_if_empty_marks_dirty_row() {
        let dto = adapter(vec![("id", "id", vec![])], vec!["note"]);
        let script = adapter_to_script(&dto).unwrap();
        let out = apply_rules(&json!({"id": "1", "note": ""}), &script).unwrap();
        assert!(out.dropped);
        assert_eq!(out.timeline, json!({"id": "1", "note": ""}));
    }

    #[test]
    fn invalid_script_is_rejected_at_write_side() {
        assert!(validate_functions("let x = ;").is_err());
        assert!(validate_functions("unknown_fn(1)").is_err());
    }

    #[test]
    fn non_object_timeline_preserved() {
        let dto = adapter(vec![("a", "b", vec![])], vec![]);
        let script = adapter_to_script(&dto).unwrap();
        let out = apply_rules(&json!([1, 2]), &script).unwrap();
        assert_eq!(out.timeline, json!([1, 2]));
        assert_eq!(out.skipped, 1);
    }

    #[test]
    fn default_and_enum_semantics() {
        // 迁移产物的两种指令形态（`out` 优先、其次源行；空串/缺/null 才落默认值）。
        let script = r#"
            let out = #{};
            let __d0 = if out.contains("a") { out["a"] } else if ctx.contains("a") { ctx["a"] } else { () };
            let __b0 = __d0;
            if type_of(__b0) == "string" { __b0.trim(); }
            if __d0 == () || (type_of(__d0) == "string" && __b0 == "") { out["a"] = "N/A"; }
            let __d1 = if out.contains("b") { out["b"] } else if ctx.contains("b") { ctx["b"] } else { () };
            let __b1 = __d1;
            if type_of(__b1) == "string" { __b1.trim(); }
            if __d1 == () || (type_of(__d1) == "string" && __b1 == "") { out["b"] = "REPLACED"; }
            let __m2 = #{ "-active": "启用", "active": "正常" };
            let __r2 = if type_of(ctx["status"]) == "string" { if __m2.contains(ctx["status"]) { __m2[ctx["status"]] } else { () } } else { ctx["status"] };
            out["status"] = __r2;
            #{ "values": out, "drop_if_empty": [] }
        "#;
        let out = apply_rules(&json!({"a": "", "b": "keep", "status": "unknown"}), script).unwrap();
        assert_eq!(out.timeline["a"], json!("N/A"));
        assert_eq!(out.timeline["b"], json!("keep"));
        assert_eq!(
            out.timeline["status"],
            json!("unknown"),
            "enum 未命中 ⇒ 跳过、不覆盖原值"
        );
        assert_eq!(out.skipped, 1);
    }
}
