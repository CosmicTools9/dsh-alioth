//! `data_analysis` 确定性 surface 映射（change `add-data-analysis-surface`）。
//!
//! 输入 = 已经 `validate_structured` 校验的 `structured`；输出 = A2UI v1.0
//! `surface` 消息数组（Alioth Catalog v1 的只读展示组件 StatCard/DataTable/Chart）。
//! **不经过 LLM**：指标、图表、表格、洞察全部由已校验数据机械生成，模型不选择组件。
//!
//! 边界（与 `form_surface` 同构）：
//! - 只在服务端生成、随 assistant 消息落 `chat_message_meta.structured`；
//! - 已存在 `surface` 时不覆盖（为工具/LLM surface 留位）；
//! - 无可用内容时不挂载，调用方回落既有文本/结构化渲染；
//! - 生成后立即按 A2UI/Alioth Catalog 契约再校验，不合法即移除（fail-closed）。
//!
//! 组件上限：metrics ≤ 8（StatCard）、表格列 ≤ 8 / 行 ≤ 50、洞察/建议各 ≤ 5、
//! 字符串 ≤ 4096 字符（与 `surface_validation::MAX_STRING` 同口径）。

use serde_json::{json, Map, Value};

use crate::api::chat_sessions::surface_validation::{
    validate_surface, ALIOTH_CATALOG_ID, MAX_STRING,
};

const SURFACE_ID: &str = "analysis";
const MAX_METRICS: usize = 8;
const MAX_ROWS: usize = 50;
const MAX_COLUMNS: usize = 8;
const MAX_SERIES: usize = 8;
const MAX_POINTS: usize = 200;
const MAX_TEXTS: usize = 5;

struct Labels {
    title: &'static str,
    insights: &'static str,
    recommendations: &'static str,
    table: &'static str,
}

fn labels(locale: &str) -> Labels {
    if locale.to_lowercase().starts_with("zh") {
        Labels {
            title: "分析结果",
            insights: "洞察",
            recommendations: "建议",
            table: "数据明细",
        }
    } else {
        Labels {
            title: "Analysis",
            insights: "Insights",
            recommendations: "Recommendations",
            table: "Data",
        }
    }
}

/// 截断到 `MAX_STRING` 字符（与 updateDataModel 的值上限一致，保证 surface 合法）。
fn clamp_str(s: String) -> String {
    if s.chars().count() <= MAX_STRING {
        s
    } else {
        s.chars().take(MAX_STRING).collect()
    }
}

/// 标量 → 展示字符串；对象/数组/null 返回 `None`（不进入展示面）。
fn scalar_text(value: &Value) -> Option<String> {
    match value {
        Value::String(s) => Some(s.clone()),
        Value::Number(n) => Some(n.to_string()),
        Value::Bool(b) => Some(b.to_string()),
        _ => None,
    }
}

/// 已校验 `structured` 中的：分析类型、指标、图表、表格、洞察、建议。
#[derive(Default)]
struct AnalysisData {
    analysis_type: Option<String>,
    metrics: Vec<(String, String, Option<String>)>,
    chart: Option<Value>,
    table: Option<Value>,
    insights: Vec<String>,
    recommendations: Vec<String>,
}

/// 图表：`visualization.data = {categories:[], series:[{name,data:[]}]}`，
/// 仅 `line|bar|area` 且 series 有数值时生成 `Chart`。
fn build_chart(visualization: &Map<String, Value>) -> Option<Value> {
    let chart_type = visualization.get("chart_type").and_then(Value::as_str)?;
    if !matches!(chart_type, "line" | "bar" | "area") {
        return None;
    }
    let data = visualization.get("data")?.as_object()?;

    let categories: Vec<String> = data
        .get("categories")
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .take(MAX_POINTS)
                .map(|item| scalar_text(item).map(clamp_str).unwrap_or_default())
                .collect()
        })
        .unwrap_or_default();

    let series: Vec<Value> = data
        .get("series")
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(|item| {
                    let map = item.as_object()?;
                    let name = map.get("name").and_then(Value::as_str)?.trim();
                    if name.is_empty() {
                        return None;
                    }
                    let points: Vec<Value> = map
                        .get("data")
                        .and_then(Value::as_array)?
                        .iter()
                        .take(MAX_POINTS)
                        .filter(|v| v.is_number())
                        .cloned()
                        .collect();
                    if points.is_empty() {
                        return None;
                    }
                    Some(json!({"name": clamp_str(name.to_string()), "data": points}))
                })
                .take(MAX_SERIES)
                .collect()
        })
        .unwrap_or_default();

    if series.is_empty() {
        return None;
    }
    let mut chart = Map::new();
    chart.insert("id".to_string(), json!("chart"));
    chart.insert("component".to_string(), json!("Chart"));
    chart.insert("type".to_string(), json!(chart_type));
    if !categories.is_empty() {
        chart.insert("categories".to_string(), json!(categories));
    }
    chart.insert("series".to_string(), json!(series));
    Some(Value::Object(chart))
}

/// 表格：`visualization.table = {columns:[{key,label}], rows:[{...}]}`。
/// 列 ≤ 8、行 ≤ 50；单元格仅保留标量，列外键丢弃（确定性列序）。
fn build_table(visualization: &Map<String, Value>, title: &str) -> Option<Value> {
    let table = visualization.get("table")?.as_object()?;

    let columns: Vec<Value> = table
        .get("columns")
        .and_then(Value::as_array)?
        .iter()
        .filter_map(|item| {
            let map = item.as_object()?;
            let key = map.get("key").and_then(Value::as_str)?.trim();
            if key.is_empty() {
                return None;
            }
            let label = map
                .get("label")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or(key);
            Some(json!({
                "key": clamp_str(key.to_string()),
                "label": clamp_str(label.to_string()),
            }))
        })
        .take(MAX_COLUMNS)
        .collect();
    if columns.is_empty() {
        return None;
    }

    let keys: Vec<String> = columns
        .iter()
        .filter_map(|c| c.get("key").and_then(Value::as_str).map(str::to_string))
        .collect();

    let rows: Vec<Value> = table
        .get("rows")
        .and_then(Value::as_array)?
        .iter()
        .filter_map(Value::as_object)
        .take(MAX_ROWS)
        .map(|row| {
            let mut cells = Map::new();
            for key in &keys {
                if let Some(text) = row.get(key).and_then(scalar_text) {
                    cells.insert(key.clone(), Value::String(clamp_str(text)));
                }
            }
            Value::Object(cells)
        })
        .collect();
    if rows.is_empty() {
        return None;
    }

    Some(json!({
        "id": "table",
        "component": "DataTable",
        "title": clamp_str(title.to_string()),
        "columns": columns,
        "rows": rows,
    }))
}

fn text_list(value: Option<&Value>) -> Vec<String> {
    value
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .take(MAX_TEXTS)
                .map(|s| clamp_str(s.to_string()))
                .collect()
        })
        .unwrap_or_default()
}

fn extract(obj: &Map<String, Value>, locale: &str) -> AnalysisData {
    let analysis_type = obj
        .get("analysis_type")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| clamp_str(s.to_string()));

    let metrics = obj
        .get("metrics")
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(|item| {
                    let map = item.as_object()?;
                    let name = map.get("name").and_then(Value::as_str)?.trim();
                    if name.is_empty() {
                        return None;
                    }
                    let value = map.get("value").and_then(scalar_text)?;
                    let unit = map
                        .get("unit")
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(|s| clamp_str(s.to_string()));
                    Some((clamp_str(name.to_string()), clamp_str(value), unit))
                })
                .take(MAX_METRICS)
                .collect()
        })
        .unwrap_or_default();

    let visualization = obj.get("visualization").and_then(Value::as_object);
    let chart = visualization.and_then(build_chart);
    // 图表不可用（pie/table/无数据）时回落到表格；表格按自身列/行上限生成。
    let table = if chart.is_none() {
        visualization.and_then(|v| build_table(v, labels(locale).table))
    } else {
        None
    };

    AnalysisData {
        analysis_type,
        metrics,
        chart,
        table,
        insights: text_list(obj.get("insights")),
        recommendations: text_list(obj.get("recommendations")),
    }
}

/// 把 `data_analysis` 的已校验结构化结果映射为 `structured.surface`。返回是否挂载。
pub fn attach_analysis_surface(structured: &mut Value, locale: &str) -> bool {
    let Some(obj) = structured.as_object_mut() else {
        return false;
    };
    if obj.contains_key("surface") {
        return false;
    }

    let data = extract(obj, locale);
    if data.metrics.is_empty()
        && data.insights.is_empty()
        && data.recommendations.is_empty()
        && data.chart.is_none()
        && data.table.is_none()
    {
        return false;
    }

    let l = labels(locale);
    let title = data
        .analysis_type
        .clone()
        .unwrap_or_else(|| l.title.to_string());

    let mut children: Vec<String> = vec!["title".to_string()];
    if !data.metrics.is_empty() {
        children.push("metrics".to_string());
    }
    if data.chart.is_some() {
        children.push("chart".to_string());
    }
    if data.table.is_some() {
        children.push("table".to_string());
    }
    if !data.insights.is_empty() {
        children.push("insights_title".to_string());
        children.push("insights".to_string());
    }
    if !data.recommendations.is_empty() {
        children.push("recommendations_title".to_string());
        children.push("recommendations".to_string());
    }

    let mut components = vec![
        json!({"id": "root", "component": "Column", "children": ["card"]}),
        json!({"id": "card", "component": "Card", "child": "body"}),
        json!({"id": "body", "component": "Column", "children": children}),
        json!({"id": "title", "component": "Text", "text": title}),
    ];

    if !data.metrics.is_empty() {
        let metric_ids: Vec<String> = (0..data.metrics.len())
            .map(|i| format!("metric_{i}"))
            .collect();
        components.push(json!({
            "id": "metrics",
            "component": "Row",
            "children": metric_ids,
        }));
        for (i, (name, value, unit)) in data.metrics.iter().enumerate() {
            let mut card = Map::new();
            card.insert("id".to_string(), json!(format!("metric_{i}")));
            card.insert("component".to_string(), json!("StatCard"));
            card.insert("label".to_string(), json!(name));
            card.insert("value".to_string(), json!(value));
            if let Some(unit) = unit {
                card.insert("unit".to_string(), json!(unit));
            }
            // 无同比/环比数据时统一 flat，且不伪造 change。
            card.insert("trend".to_string(), json!("flat"));
            components.push(Value::Object(card));
        }
    }

    if let Some(chart) = data.chart {
        components.push(chart);
    }
    if let Some(table) = data.table {
        components.push(table);
    }
    if !data.insights.is_empty() {
        components.push(json!({"id": "insights_title", "component": "Text", "text": l.insights}));
        components.push(json!({
            "id": "insights",
            "component": "Text",
            // 多条目逐个已截断，但 join 后仍可能超过契约字符串上限 ⇒ 再按总量截断。
            "text": clamp_str(data.insights.join("\n")),
        }));
    }
    if !data.recommendations.is_empty() {
        components.push(json!({
            "id": "recommendations_title",
            "component": "Text",
            "text": l.recommendations,
        }));
        components.push(json!({
            "id": "recommendations",
            "component": "Text",
            "text": clamp_str(data.recommendations.join("\n")),
        }));
    }

    let mut fields = Map::new();
    fields.insert("title".to_string(), Value::String(title));
    if let Some(analysis_type) = data.analysis_type {
        fields.insert("analysis_type".to_string(), Value::String(analysis_type));
    }

    obj.insert(
        "surface".to_string(),
        json!([
            {"version": "1.0", "createSurface": {"surfaceId": SURFACE_ID, "catalogId": ALIOTH_CATALOG_ID}},
            {"version": "1.0", "updateDataModel": {"surfaceId": SURFACE_ID, "path": "/", "value": {"fields": fields}}},
            {"version": "1.0", "updateComponents": {"surfaceId": SURFACE_ID, "components": components}},
        ]),
    );
    true
}

/// 生成并校验 surface：`attach_analysis_surface` 挂载后立即按 A2UI v1 / Alioth
/// Catalog 契约校验。不合法 ⇒ warn + 移除 `surface` 键并返回 `false`，调用方
/// 回落既有文本渲染；MUST NOT 将非法 surface 落 `structured`。
pub fn attach_validated_analysis_surface(structured: &mut Value, locale: &str) -> bool {
    if !attach_analysis_surface(structured, locale) {
        return false;
    }
    let valid = structured
        .get("surface")
        .map(validate_surface)
        .unwrap_or(false);
    if !valid {
        common::telemetry::warn!(
            "data_analysis surface 未通过 A2UI/Alioth Catalog 契约校验，移除 surface（回落文本渲染）"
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

    fn components(surface: &Value) -> &Vec<Value> {
        surface
            .as_array()
            .and_then(|msgs| msgs.get(2))
            .and_then(|msg| msg.get("updateComponents"))
            .and_then(|u| u.get("components"))
            .and_then(Value::as_array)
            .expect("updateComponents.components")
    }

    fn find<'a>(comps: &'a [Value], id: &str) -> Option<&'a Value> {
        comps.iter().find(|c| c.get("id") == Some(&json!(id)))
    }

    #[test]
    fn analysis_surface_metrics_only() {
        let mut structured = json!({
            "analysis_type": "趋势分析",
            "metrics": [
                {"name": "运单量", "value": 120, "unit": "单"},
                {"name": "金额", "value": "8.5", "unit": "万元"},
            ],
        });

        assert!(attach_analysis_surface(&mut structured, "zh-CN"));
        let surface = structured.get("surface").expect("surface");
        assert!(validate_surface(surface));

        let comps = components(surface);
        let card = find(comps, "metric_0").expect("metric_0");
        assert_eq!(card.get("component"), Some(&json!("StatCard")));
        assert_eq!(card.get("label"), Some(&json!("运单量")));
        assert_eq!(card.get("value"), Some(&json!("120")));
        assert_eq!(card.get("unit"), Some(&json!("单")));
        assert_eq!(card.get("trend"), Some(&json!("flat")));
        assert!(card.get("change").is_none());
        assert!(find(comps, "chart").is_none());
    }

    #[test]
    fn analysis_surface_metrics_and_chart_data() {
        let mut structured = json!({
            "analysis_type": "趋势分析",
            "metrics": [{"name": "运单量", "value": 120}],
            "visualization": {
                "chart_type": "line",
                "x_axis": "月份",
                "y_axis": "运单量",
                "data": {
                    "categories": ["1月", "2月"],
                    "series": [{"name": "运单量", "data": [10, 20]}],
                },
            },
            "insights": ["2 月环比上升"],
            "recommendations": ["关注 3 月运力"],
        });

        assert!(attach_analysis_surface(&mut structured, "zh-CN"));
        let surface = structured.get("surface").expect("surface");
        assert!(validate_surface(surface));

        let comps = components(surface);
        let chart = find(comps, "chart").expect("chart");
        assert_eq!(chart.get("component"), Some(&json!("Chart")));
        assert_eq!(chart.get("type"), Some(&json!("line")));
        assert_eq!(chart.get("categories"), Some(&json!(["1月", "2月"])));
        assert_eq!(
            chart.get("series"),
            Some(&json!([{"name": "运单量", "data": [10, 20]}]))
        );
        assert!(find(comps, "table").is_none());
        assert_eq!(
            find(comps, "insights").and_then(|c| c.get("text")),
            Some(&json!("2 月环比上升"))
        );
        assert!(find(comps, "recommendations").is_some());
    }

    #[test]
    fn analysis_surface_pie_falls_back_to_table() {
        let mut structured = json!({
            "visualization": {
                "chart_type": "pie",
                "table": {
                    "columns": [{"key": "region", "label": "区域"}, {"key": "count", "label": "数量"}],
                    "rows": [
                        {"region": "华东", "count": 12, "extra": "ignored"},
                        {"region": "华北", "count": 8},
                    ],
                },
            },
        });

        assert!(attach_analysis_surface(&mut structured, "en-US"));
        let surface = structured.get("surface").expect("surface");
        assert!(validate_surface(surface));

        let comps = components(surface);
        assert!(find(comps, "chart").is_none());
        let table = find(comps, "table").expect("table");
        assert_eq!(table.get("component"), Some(&json!("DataTable")));
        assert_eq!(
            table.get("columns"),
            Some(&json!([
                {"key": "region", "label": "区域"},
                {"key": "count", "label": "数量"}
            ]))
        );
        let rows = table.get("rows").and_then(Value::as_array).expect("rows");
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].get("extra"), None);
        assert_eq!(rows[0].get("count"), Some(&json!("12")));
    }

    #[test]
    fn analysis_surface_line_without_data_falls_back_to_table() {
        let mut structured = json!({
            "visualization": {
                "chart_type": "line",
                "data": {"categories": [], "series": []},
                "table": {
                    "columns": [{"key": "k", "label": "K"}],
                    "rows": [{"k": "v"}],
                },
            },
        });
        assert!(attach_analysis_surface(&mut structured, "zh"));
        let surface = structured.get("surface").expect("surface");
        let comps = components(surface);
        assert!(find(comps, "chart").is_none());
        assert!(find(comps, "table").is_some());
    }

    #[test]
    fn analysis_surface_empty_returns_false() {
        let mut structured = json!({"analysis_type": "趋势分析", "metrics": [], "insights": []});
        assert!(!attach_analysis_surface(&mut structured, "zh"));
        assert!(structured.get("surface").is_none());

        let mut not_object = json!("plain text");
        assert!(!attach_analysis_surface(&mut not_object, "zh"));
    }

    #[test]
    fn analysis_surface_caps_metrics_and_clamps_strings() {
        let metrics: Vec<Value> = (0..12)
            .map(|i| json!({"name": format!("指标{i}"), "value": i}))
            .collect();
        let mut structured = json!({
            "metrics": metrics,
            "insights": ["x".repeat(MAX_STRING + 10)],
        });

        assert!(attach_analysis_surface(&mut structured, "zh"));
        let surface = structured.get("surface").expect("surface");
        assert!(validate_surface(surface));

        let comps = components(surface);
        let stat_cards = comps
            .iter()
            .filter(|c| c.get("component") == Some(&json!("StatCard")))
            .count();
        assert_eq!(stat_cards, MAX_METRICS);

        let insights = find(comps, "insights")
            .and_then(|c| c.get("text"))
            .and_then(Value::as_str)
            .expect("insights text");
        assert_eq!(insights.chars().count(), MAX_STRING);
    }

    #[test]
    fn analysis_surface_clamps_joined_insights_and_recommendations() {
        let item = "i".repeat(MAX_STRING);
        let entries: Vec<Value> = (0..MAX_TEXTS).map(|_| json!(item.clone())).collect();
        let mut structured = json!({
            "insights": entries.clone(),
            "recommendations": entries,
        });

        assert!(attach_analysis_surface(&mut structured, "zh"));
        let surface = structured.get("surface").expect("surface");
        assert!(validate_surface(surface));

        let comps = components(surface);
        for id in ["insights", "recommendations"] {
            let text = find(comps, id)
                .and_then(|c| c.get("text"))
                .and_then(Value::as_str)
                .expect("text list");
            assert_eq!(text.chars().count(), MAX_STRING);
        }
    }

    #[test]
    fn analysis_surface_clamps_overlong_chart_categories() {
        let category = "c".repeat(MAX_STRING + 100);
        let mut structured = json!({
            "visualization": {
                "chart_type": "line",
                "data": {
                    "categories": [category],
                    "series": [{"name": "s", "data": [1]}],
                },
            },
        });

        assert!(attach_analysis_surface(&mut structured, "zh"));
        let surface = structured.get("surface").expect("surface");
        assert!(validate_surface(surface));

        let chart = find(components(surface), "chart").expect("chart");
        let category = chart
            .get("categories")
            .and_then(Value::as_array)
            .and_then(|items| items.first())
            .and_then(Value::as_str)
            .expect("category");
        assert_eq!(category.chars().count(), MAX_STRING);
    }

    #[test]
    fn analysis_surface_caps_table_rows_and_columns() {
        let columns: Vec<Value> = (0..12)
            .map(|i| json!({"key": format!("c{i}"), "label": format!("C{i}")}))
            .collect();
        let rows: Vec<Value> = (0..80)
            .map(|i| json!({"c0": i, "c1": i, "c2": i}))
            .collect();
        let mut structured = json!({
            "visualization": {
                "chart_type": "table",
                "table": {"columns": columns, "rows": rows},
            },
        });

        assert!(attach_analysis_surface(&mut structured, "zh"));
        let surface = structured.get("surface").expect("surface");
        assert!(validate_surface(surface));

        let table = find(components(surface), "table").expect("table");
        assert_eq!(
            table.get("columns").and_then(Value::as_array).map(Vec::len),
            Some(MAX_COLUMNS)
        );
        assert_eq!(
            table.get("rows").and_then(Value::as_array).map(Vec::len),
            Some(MAX_ROWS)
        );
    }

    #[test]
    fn analysis_surface_keeps_existing_surface() {
        let mut structured = json!({
            "metrics": [{"name": "a", "value": 1}],
            "surface": [{"version": "1.0", "createSurface": {"surfaceId": "x"}}],
        });
        assert!(!attach_analysis_surface(&mut structured, "zh"));
        assert_eq!(
            structured
                .get("surface")
                .and_then(Value::as_array)
                .map(Vec::len),
            Some(1)
        );
    }

    #[test]
    fn analysis_surface_generated_passes_validation() {
        let mut structured = json!({
            "analysis_type": "对比分析",
            "metrics": [{"name": "A", "value": 1}, {"name": "B", "value": 2}],
            "visualization": {
                "chart_type": "bar",
                "data": {"categories": ["x", "y"], "series": [{"name": "s", "data": [1, 2]}]},
            },
            "insights": ["i1"],
            "recommendations": ["r1"],
        });
        assert!(attach_validated_analysis_surface(&mut structured, "zh-CN"));
        let surface = structured.get("surface").expect("surface");
        assert!(validate_surface(surface));
    }

    #[test]
    fn analysis_surface_validated_helper_returns_false_when_empty() {
        let mut structured = json!({"analysis_type": "趋势分析"});
        assert!(!attach_validated_analysis_surface(&mut structured, "zh-CN"));
        assert!(structured.get("surface").is_none());
    }
}
