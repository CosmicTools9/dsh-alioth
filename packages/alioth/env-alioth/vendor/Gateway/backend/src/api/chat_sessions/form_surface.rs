//! `form_filling` 确定性 surface 映射（change `add-form-filling-surface`）。
//!
//! 输入 = 已经 `validate_structured` 校验的 `structured`；输出 = A2UI v1.0
//! `surface` 消息数组（Alioth Catalog v1）。**不经过 LLM**：组件、绑定、动作全部
//! 由已校验数据机械生成，避免生成面幻觉。
//!
//! 边界：
//! - 只在服务端生成、随 assistant 消息落 `chat_message_meta.structured`；
//! - 已存在 `surface` 时不覆盖（为未来工具/LLM surface 留位）；
//! - 无有效字段时不挂载，调用方行为与现状一致。
//!
//! 数据模型统一为字符串（TextField 是文本输入）：`/fields/{key}`。动作
//! `apply_form` 把整个 `/fields` 对象交给前端既有 `onApplyForm` 契约。

use serde_json::{json, Map, Value};

use super::surface_validation::{validate_surface, ALIOTH_CATALOG_ID, MAX_FIELDS};

const SURFACE_ID: &str = "form-fill";
const MAX_PENDING: usize = 5;

struct Labels {
    title_prefix: &'static str,
    default_title: &'static str,
    apply: &'static str,
    dismiss: &'static str,
}

fn labels(locale: &str) -> Labels {
    if locale.to_lowercase().starts_with("zh") {
        Labels {
            title_prefix: "表单：",
            default_title: "建议字段",
            apply: "应用到表单",
            dismiss: "忽略",
        }
    } else {
        Labels {
            title_prefix: "Form: ",
            default_title: "Suggested fields",
            apply: "Apply to form",
            dismiss: "Dismiss",
        }
    }
}

/// JSON Pointer 转义（RFC 6901）：`~` → `~0`，`/` → `~1`。
fn pointer_escape(key: &str) -> String {
    key.replace('~', "~0").replace('/', "~1")
}

/// 字段值 → 展示字符串：`{value: ...}` 取内层；标量原样；null/对象/数组跳过。
fn field_text(value: &Value) -> Option<String> {
    let inner = match value {
        Value::Object(map) => map.get("value")?,
        other => other,
    };
    match inner {
        Value::String(s) => Some(s.clone()),
        Value::Number(n) => Some(n.to_string()),
        Value::Bool(b) => Some(b.to_string()),
        _ => None,
    }
}

/// 把 `filled_fields` / `pending_confirmations` / `target_form` 映射为
/// `structured.surface`。返回是否挂载。
pub fn attach_form_fill_surface(structured: &mut Value, locale: &str) -> bool {
    let Some(obj) = structured.as_object_mut() else {
        return false;
    };
    if obj.contains_key("surface") {
        return false;
    }

    let (target_form, entries, pending) = {
        let Some(fields) = obj.get("filled_fields").and_then(Value::as_object) else {
            return false;
        };
        let mut entries: Vec<(String, String)> = fields
            .iter()
            .filter(|(key, _)| !key.trim().is_empty())
            .filter_map(|(key, value)| field_text(value).map(|text| (key.clone(), text)))
            .collect();
        entries.sort_by(|a, b| a.0.cmp(&b.0));
        entries.truncate(MAX_FIELDS);

        let target_form = obj
            .get("target_form")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);

        let pending: Vec<String> = obj
            .get("pending_confirmations")
            .and_then(Value::as_array)
            .map(|items| {
                items
                    .iter()
                    .filter_map(|item| {
                        let map = item.as_object()?;
                        let field = map.get("field").and_then(Value::as_str)?.trim();
                        if field.is_empty() {
                            return None;
                        }
                        Some(match map.get("reason").and_then(Value::as_str) {
                            Some(reason) if !reason.trim().is_empty() => {
                                format!("{field} — {}", reason.trim())
                            }
                            _ => field.to_string(),
                        })
                    })
                    .take(MAX_PENDING)
                    .collect()
            })
            .unwrap_or_default();

        (target_form, entries, pending)
    };

    if entries.is_empty() {
        return false;
    }

    let l = labels(locale);
    let title = match target_form {
        Some(name) => format!("{}{name}", l.title_prefix),
        None => l.default_title.to_string(),
    };

    let mut children: Vec<String> = vec!["title".to_string()];
    children.extend((0..entries.len()).map(|i| format!("field_{i}")));
    if !pending.is_empty() {
        children.push("pending".to_string());
    }
    children.push("actions".to_string());

    let mut components = vec![
        json!({"id": "root", "component": "Column", "children": ["card"]}),
        json!({"id": "card", "component": "Card", "child": "body"}),
        json!({"id": "body", "component": "Column", "children": children}),
        json!({"id": "title", "component": "Text", "text": title}),
    ];

    let mut data = Map::new();
    for (i, (key, text)) in entries.iter().enumerate() {
        data.insert(key.clone(), Value::String(text.clone()));
        components.push(json!({
            "id": format!("field_{i}"),
            "component": "TextField",
            "label": key,
            "value": {"@path": format!("/fields/{}", pointer_escape(key))},
        }));
    }
    if !pending.is_empty() {
        components.push(json!({
            "id": "pending",
            "component": "Text",
            "text": pending.join("  \n"),
        }));
    }
    components.extend([
        json!({"id": "actions", "component": "Row", "children": ["apply", "dismiss"]}),
        json!({
            "id": "apply",
            "component": "Button",
            "child": "apply_label",
            "variant": "primary",
            "action": {"event": {"name": "apply_form", "context": {"fields": {"@path": "/fields"}}}},
        }),
        json!({"id": "apply_label", "component": "Text", "text": l.apply}),
        json!({
            "id": "dismiss",
            "component": "Button",
            "child": "dismiss_label",
            "action": {"event": {"name": "dismiss_form"}},
        }),
        json!({"id": "dismiss_label", "component": "Text", "text": l.dismiss}),
    ]);

    obj.insert(
        "surface".to_string(),
        json!([
            {"version": "1.0", "createSurface": {"surfaceId": SURFACE_ID, "catalogId": ALIOTH_CATALOG_ID}},
            {"version": "1.0", "updateDataModel": {"surfaceId": SURFACE_ID, "path": "/", "value": {"fields": data}}},
            {"version": "1.0", "updateComponents": {"surfaceId": SURFACE_ID, "components": components}},
        ]),
    );
    true
}

/// 生成并校验 surface（M265 P1）：`attach_form_fill_surface` 挂载后立即按
/// A2UI v1 / Alioth Catalog 契约校验。不合法（如字段键 >128 或值 >4096 导致
/// `updateDataModel` 越界）⇒ warn + 移除 `surface` 键并返回 `false`，调用方
/// 回落既有 FillResultCard；MUST NOT 将非法 surface 落 `structured`。
pub fn attach_validated_form_fill_surface(structured: &mut Value, locale: &str) -> bool {
    if !attach_form_fill_surface(structured, locale) {
        return false;
    }
    let valid = structured
        .get("surface")
        .map(validate_surface)
        .unwrap_or(false);
    if !valid {
        common::telemetry::warn!(
            "form_fill surface 未通过 A2UI/Alioth Catalog 契约校验，移除 surface（回落 FillResultCard）"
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

    fn data_fields(surface: &Value) -> &Map<String, Value> {
        surface
            .as_array()
            .and_then(|msgs| msgs.get(1))
            .and_then(|msg| msg.get("updateDataModel"))
            .and_then(|u| u.get("value"))
            .and_then(|v| v.get("fields"))
            .and_then(Value::as_object)
            .expect("data model fields")
    }

    #[test]
    fn builds_surface_for_valid_fields() {
        let mut structured = json!({
            "target_form": "采购申请",
            "filled_fields": {
                "amount": 12.5,
                "customer": {"value": "华东电力", "confidence": 0.9},
                "empty": null,
                "nested": {"foo": "bar"}
            }
        });

        assert!(attach_form_fill_surface(&mut structured, "zh-CN"));
        let surface = structured.get("surface").expect("surface");

        let fields = data_fields(surface);
        assert_eq!(fields.get("customer"), Some(&json!("华东电力")));
        assert_eq!(fields.get("amount"), Some(&json!("12.5")));
        assert!(!fields.contains_key("empty"));
        assert!(!fields.contains_key("nested"));

        let comps = components(surface);
        let title = comps
            .iter()
            .find(|c| c.get("id") == Some(&json!("title")))
            .and_then(|c| c.get("text"))
            .and_then(Value::as_str);
        assert_eq!(title, Some("表单：采购申请"));

        let labels: Vec<&str> = comps
            .iter()
            .filter_map(|c| c.get("text").and_then(Value::as_str))
            .collect();
        assert!(labels.contains(&"应用到表单"));
        assert!(labels.contains(&"忽略"));
    }

    #[test]
    fn escapes_json_pointer_in_binding() {
        let mut structured = json!({"filled_fields": {"a/b~c": "x"}});
        assert!(attach_form_fill_surface(&mut structured, "zh"));
        let surface = structured.get("surface").expect("surface");
        let path = components(surface)
            .iter()
            .find(|c| c.get("component") == Some(&json!("TextField")))
            .and_then(|c| c.get("value"))
            .and_then(|v| v.get("@path"))
            .and_then(Value::as_str);
        assert_eq!(path, Some("/fields/a~1b~0c"));
    }

    #[test]
    fn caps_fields() {
        let fields: Map<String, Value> = (0..20).map(|i| (format!("f{i:02}"), json!(i))).collect();
        let mut structured = json!({"filled_fields": fields});
        assert!(attach_form_fill_surface(&mut structured, "en"));
        let surface = structured.get("surface").expect("surface");
        let count = components(surface)
            .iter()
            .filter(|c| c.get("component") == Some(&json!("TextField")))
            .count();
        assert_eq!(count, MAX_FIELDS);
    }

    #[test]
    fn pending_confirmations_render_as_text() {
        let mut structured = json!({
            "filled_fields": {"customer": "华东电力"},
            "pending_confirmations": [{"field": "amount", "reason": "金额模糊"}]
        });
        assert!(attach_form_fill_surface(&mut structured, "zh"));
        let surface = structured.get("surface").expect("surface");
        let text = components(surface)
            .iter()
            .find(|c| c.get("id") == Some(&json!("pending")))
            .and_then(|c| c.get("text"))
            .and_then(Value::as_str);
        assert_eq!(text, Some("amount — 金额模糊"));
    }

    #[test]
    fn no_surface_without_valid_fields() {
        let mut structured = json!({"filled_fields": {"bad": {"nested": true}}});
        assert!(!attach_form_fill_surface(&mut structured, "zh"));
        assert!(structured.get("surface").is_none());
    }

    #[test]
    fn keeps_existing_surface() {
        let mut structured = json!({
            "filled_fields": {"customer": "华东电力"},
            "surface": [{"version": "1.0", "createSurface": {"surfaceId": "x"}}]
        });
        assert!(!attach_form_fill_surface(&mut structured, "zh"));
        assert_eq!(
            structured
                .get("surface")
                .and_then(Value::as_array)
                .map(Vec::len),
            Some(1)
        );
    }

    #[test]
    fn generated_surface_passes_validation() {
        use crate::api::chat_sessions::surface_validation::validate_surface;

        let mut structured = json!({
            "filled_fields": {"customer": "华东电力", "amount": 12.5},
            "pending_confirmations": [{"field": "amount", "reason": "金额模糊"}],
        });
        assert!(attach_form_fill_surface(&mut structured, "zh-CN"));
        let surface = structured.get("surface").expect("surface");
        assert!(validate_surface(surface));
    }

    /// M265 P1：正常字段走验证入口 → surface 存在且通过契约校验。
    #[test]
    fn validated_helper_keeps_valid_surface() {
        let mut structured = json!({"filled_fields": {"customer": "华东电力", "amount": 12.5}});
        assert!(attach_validated_form_fill_surface(&mut structured, "zh-CN"));
        let surface = structured.get("surface").expect("surface");
        assert!(validate_surface(surface));
    }

    /// M265 P1：超长字段键（> MAX_FIELD_KEY）→ 不留非法 surface，其余键保留。
    #[test]
    fn validated_helper_drops_surface_for_oversized_key() {
        use crate::api::chat_sessions::surface_validation::MAX_FIELD_KEY;

        let key = "k".repeat(MAX_FIELD_KEY + 1);
        let mut fields = Map::new();
        fields.insert(key.clone(), json!("v"));
        let mut structured = json!({"filled_fields": fields});
        assert!(!attach_validated_form_fill_surface(&mut structured, "zh"));
        assert!(structured.get("surface").is_none());
        assert!(structured["filled_fields"].get(key.as_str()).is_some());
    }

    /// M265 P1：超长字段值（> MAX_STRING）→ 不留非法 surface，其余键保留。
    #[test]
    fn validated_helper_drops_surface_for_oversized_value() {
        use crate::api::chat_sessions::surface_validation::MAX_STRING;

        let value = "v".repeat(MAX_STRING + 1);
        let mut structured = json!({"filled_fields": {"customer": value}});
        assert!(!attach_validated_form_fill_surface(&mut structured, "zh"));
        assert!(structured.get("surface").is_none());
        assert_eq!(
            structured["filled_fields"]["customer"]
                .as_str()
                .map(str::len),
            Some(MAX_STRING + 1)
        );
    }

    #[test]
    fn english_labels() {
        let mut structured = json!({"filled_fields": {"customer": "Acme"}});
        assert!(attach_form_fill_surface(&mut structured, "en-US"));
        let surface = structured.get("surface").expect("surface");
        let labels: Vec<&str> = components(surface)
            .iter()
            .filter_map(|c| c.get("text").and_then(Value::as_str))
            .collect();
        assert!(labels.contains(&"Apply to form"));
        assert!(labels.contains(&"Dismiss"));
    }
}
