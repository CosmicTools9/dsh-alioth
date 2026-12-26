//! `flow_design` 任务规划确定性 A2UI surface 映射。
//!
//! 输入 = 已校验 `structured` 中的 `columns` + `rows` 表格；输出 = A2UI v1.0
//! `surface`（Alioth Catalog v1 的 DataTable）。不经过 LLM：模型只产出规划数据，
//! 组件与绑定由服务端机械生成，避免生成面幻觉。
//!
//! 边界与 `form_surface` / `analysis_surface` 同构：
//! - 已有 `surface` 时不覆盖；
//! - 无有效列/行时 no-op；
//! - 生成后立即按 A2UI/Alioth Catalog 契约校验，不合法即移除。

use serde_json::{json, Map, Value};

use crate::api::chat_sessions::surface_validation::{validate_surface, ALIOTH_CATALOG_ID};

const SURFACE_ID: &str = "planning";
const MAX_COLUMNS: usize = 8;
const MAX_ROWS: usize = 50;
const MAX_CELL: usize = 4096;

fn labels(locale: &str) -> (&'static str, &'static str) {
    if locale.to_lowercase().starts_with("zh") {
        ("任务规划", "暂无规划数据")
    } else {
        ("Task plan", "No plan data")
    }
}

fn clamp(text: String) -> String {
    if text.chars().count() <= MAX_CELL {
        return text;
    }
    text.chars().take(MAX_CELL).collect()
}

/// 单元格归一：标量转字符串，数组用分隔符拼接，其余序列化为 JSON 文本。
fn cell_text(value: &Value) -> String {
    match value {
        Value::String(s) => clamp(s.trim().to_string()),
        Value::Number(n) => n.to_string(),
        Value::Bool(b) => b.to_string(),
        Value::Array(items) => clamp(
            items
                .iter()
                .filter_map(|item| match item {
                    Value::String(s) if !s.trim().is_empty() => Some(s.trim().to_string()),
                    Value::Number(n) => Some(n.to_string()),
                    Value::Bool(b) => Some(b.to_string()),
                    _ => None,
                })
                .collect::<Vec<_>>()
                .join("、"),
        ),
        Value::Null => String::new(),
        other => clamp(other.to_string()),
    }
}

/// 从 flow_design 的结构化面派生表格：优先 columns/rows，其次 transitions /
/// workflow_config.steps / states（均为模型既有输出，不额外要求模型产出 surface）。
fn derived_table(obj: &Map<String, Value>) -> Option<(Vec<Value>, Vec<Value>)> {
    if let (Some(columns), Some(rows)) = (
        obj.get("columns").and_then(Value::as_array),
        obj.get("rows").and_then(Value::as_array),
    ) {
        if !columns.is_empty() && !rows.is_empty() {
            return Some((columns.clone(), rows.clone()));
        }
    }

    let (fields, source): (Vec<(&str, &str)>, &Value) = if obj
        .get("documents")
        .and_then(Value::as_array)
        .map(|items| !items.is_empty())
        .unwrap_or(false)
    {
        (
            vec![
                ("id", "单据"),
                ("status", "当前状态"),
                ("proposed_action", "建议操作"),
                ("target_status", "目标状态"),
            ],
            obj.get("documents")?,
        )
    } else if obj
        .get("batch_plan")
        .and_then(|v| v.get("actions"))
        .and_then(Value::as_array)
        .map(|items| !items.is_empty())
        .unwrap_or(false)
    {
        (
            vec![
                ("action", "操作"),
                ("count", "数量"),
                ("document_ids", "单据"),
            ],
            obj.get("batch_plan")?.get("actions")?,
        )
    } else if obj
        .get("transitions")
        .and_then(Value::as_array)
        .map(|items| !items.is_empty())
        .unwrap_or(false)
    {
        (
            vec![
                ("from", "起始"),
                ("to", "目标"),
                ("condition", "条件"),
                ("action", "动作"),
            ],
            obj.get("transitions")?,
        )
    } else if obj
        .get("workflow_config")
        .and_then(|v| v.get("steps"))
        .and_then(Value::as_array)
        .map(|items| !items.is_empty())
        .unwrap_or(false)
    {
        (
            vec![
                ("step_id", "步骤"),
                ("name", "名称"),
                ("assignee", "责任角色"),
                ("condition", "条件"),
            ],
            obj.get("workflow_config")?.get("steps")?,
        )
    } else if obj
        .get("states")
        .and_then(Value::as_array)
        .map(|items| !items.is_empty())
        .unwrap_or(false)
    {
        (vec![("name", "状态"), ("type", "类型")], obj.get("states")?)
    } else {
        return None;
    };

    let columns: Vec<Value> = fields
        .iter()
        .map(|(key, label)| json!({"key": key, "label": label}))
        .collect();
    let rows: Vec<Value> = source
        .as_array()?
        .iter()
        .filter_map(Value::as_object)
        .map(|row| {
            let mut out = Map::new();
            for (key, _) in &fields {
                out.insert(
                    (*key).to_string(),
                    json!(row.get(*key).map(cell_text).unwrap_or_default()),
                );
            }
            Value::Object(out)
        })
        .collect();
    if rows.is_empty() {
        return None;
    }
    Some((columns, rows))
}

/// 把规划表格映射为 `structured.surface`。返回是否挂载。
pub fn attach_planning_surface(structured: &mut Value, locale: &str) -> bool {
    let Some(obj) = structured.as_object_mut() else {
        return false;
    };
    if obj.contains_key("surface") {
        return false;
    }

    let Some((columns, rows)) = derived_table(obj) else {
        return false;
    };
    // 模型漏输出 columns/rows 时，把派生表回填到 structured，保证下游/API 也能看到
    // 统一的规划表契约（不只是渲染 surface）。
    if !obj.contains_key("columns") {
        obj.insert("columns".to_string(), Value::Array(columns.clone()));
    }
    if !obj.contains_key("rows") {
        obj.insert("rows".to_string(), Value::Array(rows.clone()));
    }

    let mut table_columns: Vec<Value> = Vec::new();
    let mut keys: Vec<String> = Vec::new();
    for column in columns.iter().take(MAX_COLUMNS) {
        let Some(map) = column.as_object() else {
            continue;
        };
        let Some(key) = map.get("key").and_then(Value::as_str).map(str::trim) else {
            continue;
        };
        if key.is_empty() {
            continue;
        }
        let label = map
            .get("label")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(key);
        let mut col = Map::new();
        col.insert("key".to_string(), json!(key));
        col.insert("label".to_string(), json!(clamp(label.to_string())));
        if let Some(align) = map.get("align").and_then(Value::as_str) {
            if matches!(align, "left" | "center" | "right") {
                col.insert("align".to_string(), json!(align));
            }
        }
        keys.push(key.to_string());
        table_columns.push(Value::Object(col));
    }
    if table_columns.is_empty() {
        return false;
    }

    let table_rows: Vec<Value> = rows
        .iter()
        .take(MAX_ROWS)
        .filter_map(|row| row.as_object())
        .map(|row| {
            let mut out = Map::new();
            for key in &keys {
                let text = row.get(key).map(cell_text).unwrap_or_default();
                out.insert(key.clone(), json!(text));
            }
            Value::Object(out)
        })
        .collect();
    if table_rows.is_empty() {
        return false;
    }

    let (title, empty_text) = labels(locale);
    let components = vec![
        json!({"id": "root", "component": "Column", "children": ["card"]}),
        json!({"id": "card", "component": "Card", "child": "body"}),
        json!({"id": "body", "component": "Column", "children": ["title", "table"]}),
        json!({"id": "title", "component": "Text", "text": title}),
        json!({
            "id": "table",
            "component": "DataTable",
            "title": title,
            "columns": table_columns,
            "rows": table_rows,
            "emptyText": empty_text,
        }),
    ];

    obj.insert(
        "surface".to_string(),
        json!([
            {"version": "1.0", "createSurface": {"surfaceId": SURFACE_ID, "catalogId": ALIOTH_CATALOG_ID}},
            {"version": "1.0", "updateDataModel": {"surfaceId": SURFACE_ID, "path": "/", "value": {}}},
            {"version": "1.0", "updateComponents": {"surfaceId": SURFACE_ID, "components": components}},
        ]),
    );
    true
}

/// 生成并校验 surface；不合法时移除并返回 false。
pub fn attach_validated_planning_surface(structured: &mut Value, locale: &str) -> bool {
    if !attach_planning_surface(structured, locale) {
        return false;
    }
    let valid = structured
        .get("surface")
        .map(validate_surface)
        .unwrap_or(false);
    if !valid {
        common::telemetry::warn!(
            "planning surface 未通过 A2UI/Alioth Catalog 契约校验，移除 surface（回落文本/表格）"
        );
        if let Some(obj) = structured.as_object_mut() {
            obj.remove("surface");
        }
    }
    valid
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> Value {
        json!({
            "columns": [
                {"key": "phase", "label": "阶段"},
                {"key": "actions", "label": "行动"}
            ],
            "rows": [
                {"phase": "准备", "actions": ["侦察", "集结"]},
                {"phase": "实施", "actions": "突击"}
            ]
        })
    }

    #[test]
    fn attaches_data_table_surface() {
        let mut structured = sample();
        assert!(attach_validated_planning_surface(&mut structured, "zh-CN"));
        let surface = structured.get("surface").expect("surface").clone();
        assert!(validate_surface(&surface));
        let components = surface[2]["updateComponents"]["components"]
            .as_array()
            .expect("components");
        let table = components
            .iter()
            .find(|c| c.get("id") == Some(&json!("table")))
            .expect("table");
        assert_eq!(table.get("component"), Some(&json!("DataTable")));
        assert_eq!(table["rows"][0]["actions"], json!("侦察、集结"));
    }

    #[test]
    fn derives_table_from_flow_transitions() {
        let mut structured = json!({
            "flow_name": "任务规划",
            "transitions": [
                {"from": "准备", "to": "实施", "condition": "就绪", "action": "下达"},
                {"from": "实施", "to": "完成", "condition": "达成", "action": "归档"}
            ]
        });
        assert!(attach_validated_planning_surface(&mut structured, "zh-CN"));
        let surface = structured.get("surface").expect("surface").clone();
        assert!(validate_surface(&surface));
        let table = surface[2]["updateComponents"]["components"]
            .as_array()
            .expect("components")
            .iter()
            .find(|c| c.get("id") == Some(&json!("table")))
            .expect("table")
            .clone();
        assert_eq!(table["columns"][0]["label"], json!("起始"));
        assert_eq!(table["rows"][0]["to"], json!("实施"));
    }

    #[test]
    fn no_op_without_columns_or_rows() {
        let mut structured = json!({"columns": [], "rows": []});
        assert!(!attach_validated_planning_surface(&mut structured, "zh"));
        assert!(structured.get("surface").is_none());
    }
}
