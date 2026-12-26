//! 一次性迁移工具：旧 transform 管道 DSL → 平台 Rhai 脚本（v2 契约）。
//!
//! **生命周期**：`migrate-transform-rules-to-rhai` 变更的过渡件。全部 namespace 的
//! `isahl."zc_id_form-mapping".expression` 迁完后本文件 MUST 删除——服务运行面已无旧文法
//! （`rule_script` 只认 Rhai 脚本）。
//!
//! 用法：
//! ```text
//! DATABASE_URL=postgres://… cargo run --bin migrate_transform_rules -- [--dry-run]
//! ```
//!
//! 行为：逐行读取 `expression` 非空、且 `context.engine <> 'rhai'` 的行 → 已是合法 Rhai 脚本
//! （`validate_functions` 通过）⇒ 只补 `context.engine="rhai"`；否则按旧文法解析并生成等价脚本，
//! 校验通过后更新 expression + context。任一行既非法旧文法又非法 Rhai ⇒ 中止（fail-closed）。
//! 迁移前 MUST 先跑 `scripts/db/backup-ddl.sh` 快照。

use alioth_service_exchange_ingest::rule_script;
use runtime_engine::RhaiExpressionEngine;
use serde_json::{json, Value};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LegacyOp {
    Trim,
    CastNumber,
    CastDateAuto,
    CastDate(String),
    Enum(Vec<(String, String)>),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LegacyRule {
    pub target: String,
    pub source: String,
    pub ops: Vec<LegacyOp>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LegacyProgram {
    pub rules: Vec<LegacyRule>,
    /// `!default:<col>:<value>`（目标列缺/空才落默认值；与映射规则按出现顺序应用）
    pub defaults: Vec<(String, String)>,
    pub drop_if_empty: Vec<String>,
}

fn err(message: String) -> String {
    format!("旧文法非法：{message}")
}

pub fn parse_legacy(expression: &str) -> Result<LegacyProgram, String> {
    let mut program = LegacyProgram::default();
    for (idx, raw) in expression.lines().enumerate() {
        let line_no = idx + 1;
        let line = raw.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if let Some(rest) = line.strip_prefix('!') {
            let rest = rest.trim();
            if let Some(col) = rest.strip_prefix("drop-if-empty:") {
                let c = col.trim();
                if c.is_empty() {
                    return Err(err(format!("第 {line_no} 行：drop-if-empty 缺列名")));
                }
                program.drop_if_empty.push(c.to_string());
                continue;
            }
            if let Some(rest2) = rest.strip_prefix("default:") {
                let Some((col, v)) = rest2.split_once(':') else {
                    return Err(err(format!("第 {line_no} 行：default 缺值")));
                };
                program
                    .defaults
                    .push((col.trim().to_string(), v.trim().to_string()));
                continue;
            }
            if let Some(rest2) = rest.strip_prefix("enum:") {
                let Some((col, spec)) = rest2.split_once(':') else {
                    return Err(err(format!("第 {line_no} 行：enum 缺映射")));
                };
                program.rules.push(LegacyRule {
                    target: col.trim().to_string(),
                    source: col.trim().to_string(),
                    ops: vec![LegacyOp::Enum(parse_enum_pairs(spec)?)],
                });
                continue;
            }
            return Err(err(format!("第 {line_no} 行：未知指令：{line}")));
        }
        let Some((target, rest)) = line.split_once("<=") else {
            return Err(err(format!("第 {line_no} 行：缺少 `<=`：{line}")));
        };
        let target = target.trim().to_string();
        let mut segments = rest.split('|');
        let source = segments.next().unwrap_or_default().trim().to_string();
        if target.is_empty() || source.is_empty() {
            return Err(err(format!("第 {line_no} 行：target/source 不能为空")));
        }
        let ops = segments.map(parse_op).collect::<Result<Vec<_>, String>>()?;
        program.rules.push(LegacyRule {
            target,
            source,
            ops,
        });
    }
    Ok(program)
}

fn parse_enum_pairs(spec: &str) -> Result<Vec<(String, String)>, String> {
    spec.split(',')
        .map(|pair| {
            pair.split_once('=')
                .map(|(k, v)| (k.trim().to_string(), v.trim().to_string()))
                .ok_or_else(|| err(format!("enum 对格式非法：{pair}")))
        })
        .collect()
}

fn parse_op(spec: &str) -> Result<LegacyOp, String> {
    let spec = spec.trim();
    if spec == "trim" {
        return Ok(LegacyOp::Trim);
    }
    if let Some(rest) = spec.strip_prefix("cast:") {
        let t = rest.trim();
        if t == "number" {
            return Ok(LegacyOp::CastNumber);
        }
        if t == "date" {
            return Ok(LegacyOp::CastDateAuto);
        }
        if let Some(fmt) = t.strip_prefix("date:") {
            if fmt.trim().is_empty() {
                return Err(err("cast:date 缺少格式串".into()));
            }
            return Ok(LegacyOp::CastDate(fmt.trim().to_string()));
        }
        return Err(err(format!("未知 cast 目标：{t}")));
    }
    if let Some(rest) = spec.strip_prefix("enum:") {
        return Ok(LegacyOp::Enum(parse_enum_pairs(rest)?));
    }
    Err(err(format!("未知算子：{spec}")))
}

fn op_to_token(op: &LegacyOp) -> String {
    match op {
        LegacyOp::Trim => "trim".into(),
        LegacyOp::CastNumber => "cast:number".into(),
        LegacyOp::CastDateAuto => "cast:date".into(),
        LegacyOp::CastDate(fmt) => format!("cast:date:{fmt}"),
        LegacyOp::Enum(pairs) => {
            let spec = pairs
                .iter()
                .map(|(k, v)| format!("{k}={v}"))
                .collect::<Vec<_>>()
                .join(",");
            format!("enum:{spec}")
        }
    }
}

/// 旧程序 → Rhai 脚本（复用运行面的算子发射器，保证迁移前后语义同源）。
pub fn program_to_script(program: &LegacyProgram) -> Result<String, String> {
    let mut stmts = vec!["let out = #{};".to_string()];
    for (idx, rule) in program.rules.iter().enumerate() {
        let src_var = format!("__v{idx}");
        let mut body = Vec::new();
        let mut prev = src_var.clone();
        for (op_idx, op) in rule.ops.iter().enumerate() {
            let (s, next) =
                rule_script::column_op_statements(&op_to_token(op), idx * 100 + op_idx, &prev)
                    .map_err(|e| format!("算子发射失败：{e}"))?;
            body.extend(s);
            prev = next;
        }
        body.push(format!(
            "out[{}] = {prev};",
            rule_script::rhai_string(&rule.target)
        ));
        stmts.push(format!(
            "let {src_var} = ctx[{}];\nif {src_var} == () {{ out[{}] = (); }} else {{ {} }}",
            rule_script::rhai_string(&rule.source),
            rule_script::rhai_string(&rule.target),
            body.join(" ")
        ));
    }
    for (idx, (col, value)) in program.defaults.iter().enumerate() {
        let c = rule_script::rhai_string(col);
        stmts.push(format!(
            "let __d{idx} = if out.contains({c}) {{ out[{c}] }} else if ctx.contains({c}) {{ ctx[{c}] }} else {{ () }};\nlet __b{idx} = __d{idx};\nif type_of(__b{idx}) == \"string\" {{ __b{idx}.trim(); }}\nif __d{idx} == () || (type_of(__d{idx}) == \"string\" && __b{idx} == \"\") {{ out[{c}] = {}; }}",
            rule_script::rhai_string(value)
        ));
    }
    let drops = program
        .drop_if_empty
        .iter()
        .map(|c| rule_script::rhai_string(c))
        .collect::<Vec<_>>()
        .join(", ");
    stmts.push(format!(
        "#{{ \"values\": out, \"drop_if_empty\": [{drops}] }}"
    ));
    Ok(stmts.join("\n"))
}

/// 单行迁移判定：已是 v2 脚本（含 `values` 契约键且通过引擎校验）⇒ 原样；否则旧文法 → 脚本 →
/// 引擎校验。旧文法解析失败且不具备 v2 契约键 ⇒ 中止（fail-closed，不把任意 Rhai 当规则）。
pub fn migrate_one(expression: &str) -> Result<String, String> {
    let engine = RhaiExpressionEngine::new();
    let looks_like_v2 = expression.contains("\"values\"") || expression.contains("values:");
    if looks_like_v2 && engine.validate_functions(expression).is_ok() {
        return Ok(expression.to_string());
    }
    let program = parse_legacy(expression)?;
    let script = program_to_script(&program)?;
    engine
        .validate_functions(&script)
        .map_err(|e| format!("生成的脚本未通过引擎校验：{e}"))?;
    Ok(script)
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let dry_run = std::env::args().any(|a| a == "--dry-run");
    let dsn = std::env::var("DATABASE_URL")
        .map_err(|_| "MUST 设 DATABASE_URL（迁移前先跑 scripts/db/backup-ddl.sh 快照）")?;
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?
        .block_on(run(&dsn, dry_run))
}

async fn run(dsn: &str, dry_run: bool) -> Result<(), Box<dyn std::error::Error>> {
    let pool = sqlx::PgPool::connect(dsn).await?;
    let rows: Vec<(i64, String, Option<Value>)> = sqlx::query_as(
        r#"SELECT id, expression, context FROM isahl."zc_id_form-mapping"
           WHERE expression IS NOT NULL AND deleted_at IS NULL
             AND COALESCE(context->>'engine', '') <> 'rhai'"#,
    )
    .fetch_all(&pool)
    .await?;
    println!("[migrate] 待迁移 {} 行（dry-run={dry_run}）", rows.len());
    for (id, expression, context) in &rows {
        let script = migrate_one(expression)
            .map_err(|e| format!("行 id={id} 迁移失败（fail-closed）：{e}"))?;
        if !dry_run {
            let mut ctx = match context {
                Some(Value::Object(m)) => m.clone(),
                _ => serde_json::Map::new(),
            };
            ctx.insert("engine".into(), json!("rhai"));
            ctx.insert("kind".into(), json!("transform-rules"));
            sqlx::query(
                r#"UPDATE isahl."zc_id_form-mapping" SET expression = $2, context = $3, updated_at = NOW() WHERE id = $1"#,
            )
            .bind(id)
            .bind(&script)
            .bind(Value::Object(ctx))
            .execute(&pool)
            .await?;
        }
        println!("[migrate] id={id} ok");
    }
    println!("[migrate] 完成：{} 行（dry-run={dry_run}）", rows.len());
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn converts_pipeline_rules() {
        let legacy = "amount<=qty\nprice<=unit_price|cast:number\nvoucherDate<=日期|trim|cast:date\n!drop-if-empty:amount";
        let script = migrate_one(legacy).unwrap();
        assert!(script.contains("to_number("));
        assert!(script.contains("to_date_iso("));
        assert!(script.contains("\"drop_if_empty\": [\"amount\"]"));
        RhaiExpressionEngine::new()
            .validate_functions(&script)
            .unwrap();
    }

    #[test]
    fn converts_defaults_and_enum() {
        let script = migrate_one("!default:notice:N/A\n!enum:status:-active=启用").unwrap();
        assert!(script.contains("out.contains(\"notice\")"));
        RhaiExpressionEngine::new()
            .validate_functions(&script)
            .unwrap();
    }

    #[test]
    fn already_rhai_is_unchanged() {
        let script = "#{ \"values\": #{}, \"drop_if_empty\": [] }";
        assert_eq!(migrate_one(script).unwrap(), script);
    }

    #[test]
    fn invalid_input_fails_closed() {
        assert!(migrate_one("no-arrow").is_err());
    }
}
