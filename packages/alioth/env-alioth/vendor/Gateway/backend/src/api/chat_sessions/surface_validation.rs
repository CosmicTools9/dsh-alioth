//! A2UI v1.0 `surface` 服务端校验（M265）。
//!
//! `surface` 可能来自 LLM 正文 JSON（`extract_json_block` 的模型生成文本），
//! 此前未校验即随 `chat_message_meta.structured` 下发前端。本模块按 Alioth
//! Catalog v1 契约（`Framework/frontend/components/src/components/ai/a2ui/
//! alioth-catalog.v1.json`）**严格 fail-closed** 校验：
//!
//! - 消息序列固定三条、顺序固定：`createSurface` → `updateDataModel` →
//!   `updateComponents`；每条消息只允许 `{version:"1.0", <一个 payload>}`。
//! - createSurface：`surfaceId` 非空 ≤128，`catalogId` 必须是 Alioth Catalog v1。
//! - updateDataModel：同一 surfaceId；`path == "/"`；`value.fields` 为
//!   string→string 对象，1..=12 项，键非空 ≤128，值 ≤4096 字符。
//! - updateComponents：同一 surfaceId；1..=64 个组件；id 唯一且非空；`root`
//!   存在且是 `Column`；全部 child/children 引用可解析；自 root 可达子图无环。
//! - 组件属性/动作白名单：未知组件、未知属性、越界 variant/action、无效
//!   `@path` 绑定一律拒绝。
//! - `execute_action` 的 `action_id` MUST 存在且属于动作目录的 LLM 可见能力集
//!   （`ActionCatalogue::is_llm_exposed`）；未知或未暴露（如 ngac/system 动作）
//!   ⇒ fail-closed 剔除 surface。静态 catalog 不做「按用户」预过滤——per-user
//!   权威判定仍是 execute-action 端点的 NGAC PEP。
//!
//! 不合法 ⇒ `validate_surface` 返回 `false`，调用方（`validate_structured`）
//! 剔除 `surface` 键，其余 structured 键不受影响。

use ai_agent::tools::action_catalogue::ActionCatalogue;
use serde_json::{Map, Value};
use std::collections::{HashMap, HashSet};

/// Alioth A2UI Catalog v1 的唯一合法 catalogId（生成物单源：catalog JSON）。
pub use super::surface_validation_allowlist::ALIOTH_CATALOG_ID;
/// 组件/属性/必填/kind/枚举/动作/上限白名单全部来自生成物
/// `surface_validation_allowlist.rs`（真源 = `alioth-catalog.v1.json` + 生成器）。
pub(crate) use super::surface_validation_allowlist::{
    ActionContextKind, PropKind, ACTIONS, COMPONENTS, MAX_ACTION_PARAMS_BYTES, MAX_ACTION_STRING,
    MAX_COMPONENTS, MAX_DATA_BYTES, MAX_DATA_DEPTH, MAX_FIELDS, MAX_FIELD_KEY, MAX_STRING,
    MESSAGES, PROTOCOL_VERSION,
};

const MAX_SURFACE_ID: usize = 128;

fn depth_ok(value: &Value, depth: usize) -> bool {
    if depth > MAX_DATA_DEPTH {
        return false;
    }
    match value {
        Value::Array(items) => items.iter().all(|item| depth_ok(item, depth + 1)),
        Value::Object(map) => map.values().all(|item| depth_ok(item, depth + 1)),
        _ => true,
    }
}

/// catalog 动作契约中的服务端动作事件名（`Button.action.event.name`）。
const EXECUTE_ACTION: &str = "execute_action";

/// 校验一条 A2UI `surface`（三条消息数组）。严格 fail-closed：任何未知结构
/// 或越界值均视为不合法。
pub fn validate_surface(surface: &Value) -> bool {
    let Value::Array(messages) = surface else {
        return false;
    };
    if messages.len() != 3 {
        return false;
    }
    let (Some(create), Some(data), Some(components)) = (
        message_payload(&messages[0], MESSAGES[0]),
        message_payload(&messages[1], MESSAGES[1]),
        message_payload(&messages[2], MESSAGES[2]),
    ) else {
        return false;
    };

    // ---- createSurface ----
    if !keys_exactly(create, &["surfaceId", "catalogId"]) {
        return false;
    }
    let Some(surface_id) = create.get("surfaceId").and_then(Value::as_str) else {
        return false;
    };
    if !valid_id(surface_id, MAX_SURFACE_ID) {
        return false;
    }
    if create.get("catalogId").and_then(Value::as_str) != Some(ALIOTH_CATALOG_ID) {
        return false;
    }

    // ---- updateDataModel ----
    if !keys_exactly(data, &["surfaceId", "path", "value"]) {
        return false;
    }
    if data.get("surfaceId").and_then(Value::as_str) != Some(surface_id) {
        return false;
    }
    if data.get("path").and_then(Value::as_str) != Some("/") {
        return false;
    }
    let Some(data_value) = data.get("value") else {
        return false;
    };
    let Some(value) = data_value.as_object() else {
        return false;
    };
    let Ok(serialized) = serde_json::to_string(data_value) else {
        return false;
    };
    if serialized.len() > MAX_DATA_BYTES || !depth_ok(data_value, 0) {
        return false;
    }
    let mut field_paths: HashSet<String> = HashSet::new();
    if let Some(fields_value) = value.get("fields") {
        let Some(fields) = fields_value.as_object() else {
            return false;
        };
        if fields.len() > MAX_FIELDS {
            return false;
        }
        for (key, val) in fields {
            if !valid_id(key, MAX_FIELD_KEY) {
                return false;
            }
            let Some(text) = val.as_str() else {
                return false;
            };
            if text.chars().count() > MAX_STRING {
                return false;
            }
            field_paths.insert(format!("/fields/{}", pointer_escape(key)));
        }
    }

    // ---- updateComponents ----
    if !keys_exactly(components, &["surfaceId", "components"]) {
        return false;
    }
    if components.get("surfaceId").and_then(Value::as_str) != Some(surface_id) {
        return false;
    }
    let Some(list) = components.get("components").and_then(Value::as_array) else {
        return false;
    };
    if list.is_empty() || list.len() > MAX_COMPONENTS {
        return false;
    }

    // id 唯一且非空（其余逐组件语义见 component_refs）。
    let mut ids: HashSet<&str> = HashSet::with_capacity(list.len());
    for raw in list {
        let Some(comp) = raw.as_object() else {
            return false;
        };
        let Some(id) = comp.get("id").and_then(Value::as_str) else {
            return false;
        };
        if id.is_empty() || !ids.insert(id) {
            return false;
        }
        if comp.get("component").and_then(Value::as_str).is_none() {
            return false;
        }
    }
    let root_ok = list.iter().any(|c| {
        c.get("id").and_then(Value::as_str) == Some("root")
            && c.get("component").and_then(Value::as_str) == Some("Column")
    });
    if !root_ok {
        return false;
    }

    // 属性白名单 + 引用解析。
    let mut refs: HashMap<String, Vec<String>> = HashMap::with_capacity(list.len());
    for raw in list {
        // 上面第一遍已确认 object/id/component 存在。
        let comp = raw.as_object().expect("component object checked");
        let id = comp
            .get("id")
            .and_then(Value::as_str)
            .expect("component id checked");
        let name = comp
            .get("component")
            .and_then(Value::as_str)
            .expect("component name checked");
        let Some(targets) = component_refs(name, comp, data_value, &field_paths) else {
            return false;
        };
        if targets.iter().any(|t| !ids.contains(t.as_str())) {
            return false;
        }
        refs.insert(id.to_string(), targets);
    }

    // 自 root 可达子图无环。
    !has_cycle("root", &refs)
}

/// 消息外壳：恰好 `{version:"1.0", <key>: object}`，不允许多余键。
fn message_payload<'a>(msg: &'a Value, key: &str) -> Option<&'a Map<String, Value>> {
    let obj = msg.as_object()?;
    if obj.len() != 2 || !obj.contains_key("version") || !obj.contains_key(key) {
        return None;
    }
    if obj.get("version")?.as_str()? != PROTOCOL_VERSION {
        return None;
    }
    obj.get(key)?.as_object()
}

/// 解析 A2UI 动态值：字面量原样返回；`{"@path": "/..."}` 按 JSON Pointer
/// 解析 `updateDataModel.value`。路径不存在 ⇒ None（fail-closed）。
fn resolve_dynamic<'a>(value: &'a Value, data_model: &'a Value) -> Option<&'a Value> {
    let Some(obj) = value.as_object() else {
        return Some(value);
    };
    if keys_exactly(obj, &["@path"]) {
        let path = obj.get("@path")?.as_str()?;
        if !path.starts_with('/') {
            return None;
        }
        return data_model.pointer(path);
    }
    Some(value)
}

fn resolve_string<'a>(value: &'a Value, data_model: &'a Value) -> Option<&'a str> {
    resolve_dynamic(value, data_model)?.as_str()
}

/// 校验单个组件的属性白名单、必填项、kind 与枚举，返回其子组件引用。
///
/// 语义全部来自生成物 `COMPONENTS`（真源 = catalog JSON）：未知组件/属性、
/// 缺必填、kind 不符、枚举越界一律拒绝。新增只读组件（StatCard/DataTable/Chart）
/// 走同一泛化路径；列/行等业务语义校验留在渲染侧（M268+）。
fn component_refs(
    name: &str,
    comp: &Map<String, Value>,
    data_model: &Value,
    field_paths: &HashSet<String>,
) -> Option<Vec<String>> {
    let spec = COMPONENTS.iter().find(|c| c.name == name)?;
    // 未知属性一律拒绝。
    if !comp
        .keys()
        .all(|k| k == "id" || k == "component" || spec.props.contains(&k.as_str()))
    {
        return None;
    }
    if spec.required.iter().any(|k| !comp.contains_key(*k)) {
        return None;
    }

    let mut targets = Vec::new();
    for (prop, kind) in spec.kinds {
        let Some(value) = comp.get(*prop) else {
            continue;
        };
        match kind {
            PropKind::Str => {
                resolve_string(value, data_model)?;
            }
            PropKind::Boolean => {
                resolve_dynamic(value, data_model)?.as_bool()?;
            }
            PropKind::Number => {
                resolve_dynamic(value, data_model)?.as_f64()?;
            }
            PropKind::Ref => targets.push(nonempty_str(value)?.to_string()),
            PropKind::RefArray => {
                for child in value.as_array()? {
                    targets.push(nonempty_str(child)?.to_string());
                }
            }
            PropKind::Binding => {
                let binding = value.as_object()?;
                if !keys_exactly(binding, &["@path"]) {
                    return None;
                }
                let path = binding.get("@path")?.as_str()?;
                if !field_paths.contains(path) {
                    return None;
                }
                let resolved = data_model.pointer(path)?;
                resolved.as_str()?;
            }
            PropKind::StringArray => {
                let resolved = resolve_dynamic(value, data_model)?;
                for item in resolved.as_array()? {
                    item.as_str()?;
                }
            }
            PropKind::NumberArray => {
                let resolved = resolve_dynamic(value, data_model)?;
                for item in resolved.as_array()? {
                    item.as_f64()?;
                }
            }
            PropKind::ObjectArray => {
                let resolved = resolve_dynamic(value, data_model)?;
                for item in resolved.as_array()? {
                    item.as_object()?;
                }
            }
            PropKind::RecordArray(fields) => {
                let resolved = resolve_dynamic(value, data_model)?;
                for item in resolved.as_array()? {
                    validate_record(item.as_object()?, fields, &mut targets)?;
                }
            }
            PropKind::Enum(values) => {
                let actual = value.as_str()?;
                if !values.contains(&actual) {
                    return None;
                }
            }
            PropKind::Action => validate_action(value, data_model, field_paths)?,
        }
    }
    Some(targets)
}

/// 校验 `record-array` 元素：字段白名单、必填、字段类型递归校验。
/// 未知字段一律拒绝（列/系列元素必须严格等于声明形状）。
fn validate_record(
    obj: &Map<String, Value>,
    fields: &[(&str, PropKind, bool)],
    targets: &mut Vec<String>,
) -> Option<()> {
    if !obj
        .keys()
        .all(|key| fields.iter().any(|(name, _, _)| *name == key.as_str()))
    {
        return None;
    }
    for (name, kind, required) in fields {
        match obj.get(*name) {
            Some(value) => match kind {
                PropKind::Ref => targets.push(nonempty_str(value)?.to_string()),
                _ => validate_nested(kind, value)?,
            },
            None if *required => return None,
            None => {}
        }
    }
    Some(())
}

/// 元素级 schema 的递归校验；只接受标量/数组/枚举，引用/绑定/动作不属于
/// 记录字段（真源校验阶段会拒绝这种声明）。
fn validate_nested(kind: &PropKind, value: &Value) -> Option<()> {
    match kind {
        PropKind::Str => {
            value.as_str()?;
        }
        PropKind::Boolean => {
            value.as_bool()?;
        }
        PropKind::Number => {
            value.as_f64()?;
        }
        PropKind::StringArray => {
            for item in value.as_array()? {
                item.as_str()?;
            }
        }
        PropKind::NumberArray => {
            for item in value.as_array()? {
                item.as_f64()?;
            }
        }
        PropKind::ObjectArray => {
            for item in value.as_array()? {
                item.as_object()?;
            }
        }
        PropKind::RecordArray(fields) => {
            for item in value.as_array()? {
                validate_record(item.as_object()?, fields, &mut Vec::new())?;
            }
        }
        PropKind::Enum(values) => {
            let actual = value.as_str()?;
            if !values.contains(&actual) {
                return None;
            }
        }
        _ => return None,
    }
    Some(())
}

/// `Button.action` 的语义校验：事件名 ∈ 生成动作契约（真源 = catalog JSON），
/// context 形状/类型/上限逐键按目录声明校验。未知动作、缺必填、类型不符、越界
/// 一律拒绝。
///
/// `execute_action` 只做形状/上限（`action_id` 非空字符串、`params` 对象且序列化
/// 不超限）；真实授权仍由既有 execute-action 端点（action catalogue + NGAC）判定。
fn validate_action(value: &Value, data_model: &Value, field_paths: &HashSet<String>) -> Option<()> {
    let action = value.as_object()?;
    if !keys_exactly(action, &["event"]) {
        return None;
    }
    let event = action.get("event")?.as_object()?;
    if !event.keys().all(|k| k == "name" || k == "context") {
        return None;
    }
    let name = event.get("name")?.as_str()?;
    let spec = ACTIONS.iter().find(|spec| spec.name == name)?;
    let empty = Map::new();
    let ctx = match event.get("context") {
        Some(value) => value.as_object()?,
        None => &empty,
    };
    // 未知 context 键一律拒绝。
    if !ctx.keys().all(|key| {
        spec.context
            .iter()
            .any(|(declared, _)| *declared == key.as_str())
    }) {
        return None;
    }
    // 必填键必须存在。
    if spec.required.iter().any(|key| !ctx.contains_key(*key)) {
        return None;
    }
    for (key, kind) in spec.context {
        let Some(value) = ctx.get(*key) else {
            continue;
        };
        match kind {
            ActionContextKind::Path => {
                let binding = value.as_object()?;
                if !keys_exactly(binding, &["@path"]) {
                    return None;
                }
                let path = binding.get("@path")?.as_str()?;
                // 允许绑定整个 fields 容器（apply_form）或任一已声明字段路径。
                if path == "/fields" {
                    let fields = data_model.pointer("/fields")?.as_object()?;
                    if fields.values().any(|value| value.as_str().is_none()) {
                        return None;
                    }
                } else if !field_paths.contains(path) {
                    return None;
                }
            }
            ActionContextKind::Str => {
                let text = value.as_str()?;
                if text.trim().is_empty() || text.chars().count() > MAX_ACTION_STRING {
                    return None;
                }
            }
            ActionContextKind::Object => {
                let object = value.as_object()?;
                if serde_json::to_string(object).ok()?.len() > MAX_ACTION_PARAMS_BYTES {
                    return None;
                }
            }
        }
    }

    // `execute_action` 的 `action_id` MUST 落在动作目录且属于 LLM 可见能力集
    // （目录 `expose_to_llm`）。未知 id / 非暴露动作（ngac_*、system_* 只经提案
    // 可达）一律 fail-closed 剔除 surface；per-user NGAC 仍是 execute-action
    // 端点的执行期 PEP，本处只做静态能力面过滤。
    if name == EXECUTE_ACTION {
        let action_id = ctx.get("action_id")?.as_str()?;
        if !ActionCatalogue::is_llm_exposed(action_id) {
            common::telemetry::warn!(
                "A2UI surface 校验：execute_action.action_id={} 不在 LLM 可见动作目录，剔除 surface",
                action_id
            );
            return None;
        }
    }
    Some(())
}

/// 自 `root` 可达子图的环检测（三色 DFS）。
fn has_cycle(root: &str, refs: &HashMap<String, Vec<String>>) -> bool {
    fn visit(
        node: &str,
        refs: &HashMap<String, Vec<String>>,
        state: &mut HashMap<String, u8>,
    ) -> bool {
        match state.get(node) {
            Some(1) => return true,
            Some(2) => return false,
            _ => {}
        }
        state.insert(node.to_string(), 1);
        if let Some(targets) = refs.get(node) {
            for t in targets {
                if visit(t, refs, state) {
                    return true;
                }
            }
        }
        state.insert(node.to_string(), 2);
        false
    }
    let mut state = HashMap::new();
    visit(root, refs, &mut state)
}

fn keys_exactly(map: &Map<String, Value>, keys: &[&str]) -> bool {
    map.len() == keys.len() && keys.iter().all(|k| map.contains_key(*k))
}

fn valid_id(s: &str, max: usize) -> bool {
    !s.trim().is_empty() && s.chars().count() <= max
}

fn nonempty_str(value: &Value) -> Option<&str> {
    value.as_str().filter(|s| !s.is_empty())
}

/// JSON Pointer 转义（RFC 6901）：与 `form_surface` 的绑定生成口径一致。
fn pointer_escape(key: &str) -> String {
    key.replace('~', "~0").replace('/', "~1")
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// 与 `form_surface::attach_form_fill_surface` 同构的最小合法 surface。
    fn valid_surface() -> Value {
        json!([
            {"version": "1.0", "createSurface": {"surfaceId": "form-fill", "catalogId": ALIOTH_CATALOG_ID}},
            {"version": "1.0", "updateDataModel": {"surfaceId": "form-fill", "path": "/", "value": {"fields": {"customer": "华东电力"}}}},
            {"version": "1.0", "updateComponents": {"surfaceId": "form-fill", "components": [
                {"id": "root", "component": "Column", "children": ["card"]},
                {"id": "card", "component": "Card", "child": "body"},
                {"id": "body", "component": "Column", "children": ["title", "field_0", "actions"]},
                {"id": "title", "component": "Text", "text": "表单"},
                {"id": "field_0", "component": "TextField", "label": "customer", "value": {"@path": "/fields/customer"}},
                {"id": "actions", "component": "Row", "children": ["apply", "dismiss"]},
                {"id": "apply", "component": "Button", "child": "apply_label", "variant": "primary", "action": {"event": {"name": "apply_form", "context": {"fields": {"@path": "/fields"}}}}},
                {"id": "apply_label", "component": "Text", "text": "应用"},
                {"id": "dismiss", "component": "Button", "child": "dismiss_label", "action": {"event": {"name": "dismiss_form"}}},
                {"id": "dismiss_label", "component": "Text", "text": "忽略"}
            ]}}
        ])
    }

    fn components_mut(surface: &mut Value) -> &mut Vec<Value> {
        surface[2]["updateComponents"]["components"]
            .as_array_mut()
            .expect("components")
    }

    #[test]
    fn valid_surface_passes() {
        assert!(validate_surface(&valid_surface()));
    }

    #[test]
    fn rejects_message_envelope_violations() {
        // 消息数不对
        let mut s = valid_surface();
        s.as_array_mut().unwrap().pop();
        assert!(!validate_surface(&s));

        // 顺序不对
        let mut s = valid_surface();
        s.as_array_mut().unwrap().swap(0, 1);
        assert!(!validate_surface(&s));

        // 多余顶层键
        let mut s = valid_surface();
        s[0]["extra"] = json!(true);
        assert!(!validate_surface(&s));

        // version 越界
        let mut s = valid_surface();
        s[0]["version"] = json!("1.1");
        assert!(!validate_surface(&s));

        // 非数组根
        assert!(!validate_surface(&json!({"surface": []})));
    }

    #[test]
    fn rejects_unknown_catalog_id() {
        let mut s = valid_surface();
        s[0]["createSurface"]["catalogId"] =
            json!("https://a2ui.org/specification/v1_0/catalogs/basic/catalog.json");
        assert!(!validate_surface(&s));
    }

    #[test]
    fn rejects_surface_id_mismatch_and_bounds() {
        let mut s = valid_surface();
        s[1]["updateDataModel"]["surfaceId"] = json!("other");
        assert!(!validate_surface(&s));

        let mut s = valid_surface();
        s[0]["createSurface"]["surfaceId"] = json!("x".repeat(MAX_SURFACE_ID + 1));
        assert!(!validate_surface(&s));

        let mut s = valid_surface();
        s[0]["createSurface"]["surfaceId"] = json!("");
        assert!(!validate_surface(&s));
    }

    #[test]
    fn rejects_unknown_component() {
        let mut s = valid_surface();
        components_mut(&mut s).push(json!({"id": "evil", "component": "Evil", "text": "x"}));
        assert!(!validate_surface(&s));
    }

    #[test]
    fn rejects_unknown_prop() {
        let mut s = valid_surface();
        components_mut(&mut s)[3]["onClick"] = json!("steal");
        assert!(!validate_surface(&s));
    }

    #[test]
    fn rejects_unknown_action_and_params() {
        let mut s = valid_surface();
        components_mut(&mut s)[6]["action"]["event"]["name"] = json!("delete_all");
        assert!(!validate_surface(&s));

        let mut s = valid_surface();
        components_mut(&mut s)[6]["action"]["event"] = json!({"name": "apply_form"});
        assert!(!validate_surface(&s)); // apply_form 必须携带 context

        let mut s = valid_surface();
        components_mut(&mut s)[9]["action"]["event"]["context"] =
            json!({"fields": {"@path": "/fields"}});
        assert!(!validate_surface(&s)); // dismiss_form 不接受非空 context

        let mut s = valid_surface();
        components_mut(&mut s)[6]["variant"] = json!("danger");
        assert!(!validate_surface(&s));
    }

    #[test]
    fn rejects_unbound_field_path() {
        let mut s = valid_surface();
        components_mut(&mut s)[4]["value"]["@path"] = json!("/fields/missing");
        assert!(!validate_surface(&s));
    }

    #[test]
    fn rejects_duplicate_id() {
        let mut s = valid_surface();
        components_mut(&mut s).push(json!({"id": "title", "component": "Text", "text": "dup"}));
        assert!(!validate_surface(&s));
    }

    #[test]
    fn rejects_missing_root() {
        let mut s = valid_surface();
        components_mut(&mut s)[0]["id"] = json!("root2");
        assert!(!validate_surface(&s));
    }

    #[test]
    fn rejects_dangling_ref_and_cycle() {
        let mut s = valid_surface();
        components_mut(&mut s)[0]["children"] = json!(["nope"]);
        assert!(!validate_surface(&s));

        let mut s = valid_surface();
        components_mut(&mut s)[2]["children"] = json!(["title", "field_0", "card"]);
        assert!(!validate_surface(&s)); // card → body → card
    }

    #[test]
    fn rejects_oversized_fields() {
        let mut s = valid_surface();
        for i in 0..MAX_FIELDS {
            s[1]["updateDataModel"]["value"]["fields"][format!("k{i}")] = json!("v");
        }
        // 1 + MAX_FIELDS > MAX_FIELDS
        assert!(!validate_surface(&s));

        let mut s = valid_surface();
        s[1]["updateDataModel"]["value"]["fields"]["customer"] = json!("x".repeat(MAX_STRING + 1));
        assert!(!validate_surface(&s));

        let mut s = valid_surface();
        s[1]["updateDataModel"]["value"]["fields"]["customer"] = json!(42);
        assert!(!validate_surface(&s));
    }

    #[test]
    fn rejects_oversized_components() {
        let mut s = valid_surface();
        let extra = MAX_COMPONENTS - 9; // 现有 10 个，补到 65 触发越界
        for i in 0..extra {
            components_mut(&mut s)
                .push(json!({"id": format!("extra_{i}"), "component": "Text", "text": "x"}));
        }
        assert_eq!(components_mut(&mut s).len(), MAX_COMPONENTS + 1);
        assert!(!validate_surface(&s));
    }

    /// 与 `surface_validation_allowlist.rs`（生成物）逐字段对齐：真源 = catalog JSON。
    fn expected_kind_json(kind: &PropKind) -> Value {
        match kind {
            PropKind::Str => json!({"kind": "string"}),
            PropKind::Boolean => json!({"kind": "boolean"}),
            PropKind::Number => json!({"kind": "number"}),
            PropKind::Ref => json!({"kind": "ref"}),
            PropKind::RefArray => json!({"kind": "ref-array"}),
            PropKind::Binding => json!({"kind": "binding"}),
            PropKind::Action => json!({"kind": "action"}),
            PropKind::StringArray => json!({"kind": "string-array"}),
            PropKind::NumberArray => json!({"kind": "number-array"}),
            PropKind::ObjectArray => json!({"kind": "object-array"}),
            PropKind::RecordArray(fields) => {
                let mut item = serde_json::Map::new();
                let mut required = Vec::new();
                for (name, field_kind, is_required) in *fields {
                    item.insert((*name).to_string(), expected_kind_json(field_kind));
                    if *is_required {
                        required.push(*name);
                    }
                }
                json!({
                    "kind": "record-array",
                    "item": item,
                    "itemRequired": required,
                })
            }
            PropKind::Enum(values) => json!({"kind": "enum", "enum": *values}),
        }
    }

    #[test]
    fn catalog_contract_matches_generated_allowlist() {
        let path = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../Framework/frontend/components/src/components/ai/a2ui/alioth-catalog.v1.json"
        );
        let raw = std::fs::read_to_string(path).expect("read alioth-catalog.v1.json");
        let contract: Value = serde_json::from_str(&raw).expect("parse contract");

        assert_eq!(contract["id"], ALIOTH_CATALOG_ID);
        assert_eq!(contract["protocolVersion"], PROTOCOL_VERSION);

        let comps = contract["components"].as_object().expect("components");
        assert_eq!(comps.len(), COMPONENTS.len());
        for spec in COMPONENTS.iter() {
            let entry = comps
                .get(spec.name)
                .unwrap_or_else(|| panic!("contract component {}", spec.name));

            let props: Vec<&str> = entry["props"]
                .as_array()
                .unwrap_or_else(|| panic!("{} props", spec.name))
                .iter()
                .map(|v| v.as_str().expect("prop string"))
                .collect();
            assert_eq!(props, spec.props.to_vec(), "component {} props", spec.name);

            let required: Vec<&str> = entry["required"]
                .as_array()
                .unwrap_or_else(|| panic!("{} required", spec.name))
                .iter()
                .map(|v| v.as_str().expect("required string"))
                .collect();
            assert_eq!(
                required,
                spec.required.to_vec(),
                "component {} required",
                spec.name
            );

            let kinds = entry["kinds"]
                .as_object()
                .unwrap_or_else(|| panic!("{} kinds", spec.name));
            assert_eq!(
                kinds.len(),
                spec.kinds.len(),
                "component {} kinds",
                spec.name
            );
            for (prop, kind) in spec.kinds {
                let actual = kinds
                    .get(*prop)
                    .unwrap_or_else(|| panic!("component {} kind {prop}", spec.name));
                assert_eq!(
                    *actual,
                    expected_kind_json(kind),
                    "component {} prop {prop} kind",
                    spec.name
                );
            }
        }

        let actions = contract["actions"].as_object().expect("actions");
        assert_eq!(actions.len(), ACTIONS.len(), "action count");
        let mut actual_names: Vec<&str> = actions.keys().map(String::as_str).collect();
        actual_names.sort_unstable();
        let mut expected_names: Vec<&str> = ACTIONS.iter().map(|spec| spec.name).collect();
        expected_names.sort_unstable();
        assert_eq!(actual_names, expected_names);
        for spec in ACTIONS.iter() {
            let entry = actions
                .get(spec.name)
                .unwrap_or_else(|| panic!("contract action {}", spec.name));
            let required: Vec<&str> = entry["required"]
                .as_array()
                .unwrap_or_else(|| panic!("{} required", spec.name))
                .iter()
                .map(|value| value.as_str().expect("required string"))
                .collect();
            assert_eq!(
                required,
                spec.required.to_vec(),
                "action {} required",
                spec.name
            );

            let context = entry["context"]
                .as_object()
                .unwrap_or_else(|| panic!("{} context", spec.name));
            assert_eq!(
                context.len(),
                spec.context.len(),
                "action {} context keys",
                spec.name
            );
            for (key, kind) in spec.context {
                let actual = context
                    .get(*key)
                    .unwrap_or_else(|| panic!("action {} context {key}", spec.name));
                let expected = match kind {
                    ActionContextKind::Path => "path",
                    ActionContextKind::Str => "string",
                    ActionContextKind::Object => "object",
                };
                assert_eq!(
                    actual.as_str(),
                    Some(expected),
                    "action {} context {key} kind",
                    spec.name
                );
            }
        }

        let msgs: Vec<&str> = contract["messages"]
            .as_array()
            .expect("messages")
            .iter()
            .map(|v| v.as_str().expect("message string"))
            .collect();
        assert_eq!(msgs, MESSAGES.to_vec());

        let limits = &contract["limits"];
        assert_eq!(limits["components"], MAX_COMPONENTS as u64);
        assert_eq!(limits["fields"], MAX_FIELDS as u64);
        assert_eq!(limits["fieldKey"], MAX_FIELD_KEY as u64);
        assert_eq!(limits["stringLength"], MAX_STRING as u64);
        assert_eq!(limits["actionString"], MAX_ACTION_STRING as u64);
        assert_eq!(limits["actionParamsBytes"], MAX_ACTION_PARAMS_BYTES as u64);
        assert_eq!(limits["dataBytes"], MAX_DATA_BYTES as u64);
        assert_eq!(limits["dataDepth"], MAX_DATA_DEPTH as u64);
    }

    #[test]
    fn accepts_basic_catalog_components() {
        let s = extended_surface();
        assert!(validate_surface(&s));
    }

    #[test]
    fn rejects_basic_catalog_component_contract_violations() {
        // Tabs.child 是 ref，必须指向已声明组件。
        let mut s = extended_surface();
        components_mut(&mut s)[7]["tabs"][0]["child"] = json!("missing_tab");
        assert!(!validate_surface(&s));

        // CheckBox.value / Slider.max / ChoicePicker.value 类型。
        let mut s = extended_surface();
        components_mut(&mut s)[15]["value"] = json!("yes");
        assert!(!validate_surface(&s));

        let mut s = extended_surface();
        components_mut(&mut s)[17]["max"] = json!("10");
        assert!(!validate_surface(&s));

        let mut s = extended_surface();
        components_mut(&mut s)[16]["value"] = json!("a");
        assert!(!validate_surface(&s));

        // Image.fit 枚举。
        let mut s = extended_surface();
        components_mut(&mut s)[1]["fit"] = json!("zoom");
        assert!(!validate_surface(&s));
    }

    /// 12 个 Basic v1 组件（Image/Icon/Video/AudioPlayer/List/Tabs/Modal/
    /// Divider/CheckBox/ChoicePicker/Slider/DateTimeInput）的完整 surface。
    fn extended_surface() -> Value {
        json!([
            {"version": "1.0", "createSurface": {"surfaceId": "extended", "catalogId": ALIOTH_CATALOG_ID}},
            {"version": "1.0", "updateDataModel": {"surfaceId": "extended", "path": "/", "value": {"checkbox": true, "choice": ["a"], "slider": 5, "datetime": "2026-12-06"}}},
            {"version": "1.0", "updateComponents": {"surfaceId": "extended", "components": [
                {"id": "root", "component": "Column", "children": ["image", "icon", "video", "audio", "list", "tabs", "modal", "divider", "checkbox", "choice", "slider", "datetime"]},
                {"id": "image", "component": "Image", "url": "https://example.com/a.png", "description": "图", "fit": "cover", "variant": "avatar"},
                {"id": "icon", "component": "Icon", "name": "check"},
                {"id": "video", "component": "Video", "url": "https://example.com/a.mp4"},
                {"id": "audio", "component": "AudioPlayer", "url": "https://example.com/a.mp3", "description": "音频"},
                {"id": "list", "component": "List", "children": ["list_item"], "direction": "horizontal", "align": "center"},
                {"id": "list_item", "component": "Text", "text": "列表项"},
                {"id": "tabs", "component": "Tabs", "tabs": [
                    {"title": "一", "child": "tab_one"},
                    {"title": "二", "child": "tab_two"}
                ]},
                {"id": "tab_one", "component": "Text", "text": "内容一"},
                {"id": "tab_two", "component": "Text", "text": "内容二"},
                {"id": "modal", "component": "Modal", "trigger": "modal_trigger", "content": "modal_content"},
                {"id": "modal_trigger", "component": "Button", "child": "modal_label", "variant": "primary", "action": {"event": {"name": "dismiss_form", "context": {}}}},
                {"id": "modal_label", "component": "Text", "text": "打开"},
                {"id": "modal_content", "component": "Text", "text": "弹窗内容"},
                {"id": "divider", "component": "Divider", "axis": "horizontal"},
                {"id": "checkbox", "component": "CheckBox", "label": "同意", "value": {"@path": "/checkbox"}},
                {"id": "choice", "component": "ChoicePicker", "options": [{"label": "A", "value": "a"}, {"label": "B", "value": "b"}], "value": {"@path": "/choice"}, "variant": "multipleSelection", "displayStyle": "checkbox", "filterable": false},
                {"id": "slider", "component": "Slider", "label": "数量", "min": 0, "max": 10, "value": {"@path": "/slider"}, "steps": 5},
                {"id": "datetime", "component": "DateTimeInput", "label": "日期", "value": {"@path": "/datetime"}, "enableDate": true}
            ]}}
        ])
    }

    /// StatCard/DataTable/Chart 走同一泛化白名单（M267 契约；渲染语义归 M268+）。
    fn readonly_surface() -> Value {
        json!([
            {"version": "1.0", "createSurface": {"surfaceId": "readonly", "catalogId": ALIOTH_CATALOG_ID}},
            {"version": "1.0", "updateDataModel": {"surfaceId": "readonly", "path": "/", "value": {"fields": {"headline": "Q3"}}}},
            {"version": "1.0", "updateComponents": {"surfaceId": "readonly", "components": [
                {"id": "root", "component": "Column", "children": ["stat", "table", "chart"]},
                {"id": "stat", "component": "StatCard", "label": "营收", "value": "1200", "unit": "万元", "change": "+8%", "trend": "up"},
                {"id": "table", "component": "DataTable", "title": "明细", "columns": [{"key": "name", "label": "名称"}], "rows": [{"name": "华东"}], "emptyText": "无数据"},
                {"id": "chart", "component": "Chart", "type": "bar", "title": "趋势", "categories": ["Q1", "Q2"], "series": [{"name": "营收", "data": [1, 2]}]}
            ]}}
        ])
    }

    #[test]
    fn accepts_readonly_components() {
        assert!(validate_surface(&readonly_surface()));
    }

    /// 动态值：字符串/数组属性可用 `@path` 指向 updateDataModel.value。
    fn dynamic_surface() -> Value {
        json!([
            {"version": "1.0", "createSurface": {"surfaceId": "dynamic", "catalogId": ALIOTH_CATALOG_ID}},
            {"version": "1.0", "updateDataModel": {"surfaceId": "dynamic", "path": "/", "value": {
                "headline": "Q3",
                "table": {
                    "columns": [{"key": "name", "label": "名称"}],
                    "rows": [{"name": "华东"}]
                },
                "chart": {
                    "categories": ["Q1", "Q2"],
                    "series": [{"name": "营收", "data": [1, 2]}]
                }
            }}},
            {"version": "1.0", "updateComponents": {"surfaceId": "dynamic", "components": [
                {"id": "root", "component": "Column", "children": ["stat", "table", "chart", "caption"]},
                {"id": "stat", "component": "StatCard", "label": {"@path": "/headline"}, "value": "1200"},
                {"id": "table", "component": "DataTable", "title": "明细", "columns": {"@path": "/table/columns"}, "rows": {"@path": "/table/rows"}},
                {"id": "chart", "component": "Chart", "type": "bar", "categories": {"@path": "/chart/categories"}, "series": {"@path": "/chart/series"}},
                {"id": "caption", "component": "Text", "text": {"@path": "/headline"}}
            ]}}
        ])
    }

    #[test]
    fn accepts_dynamic_bindings() {
        assert!(validate_surface(&dynamic_surface()));
    }

    #[test]
    fn rejects_dynamic_binding_failures() {
        // 路径不存在 / 解析类型不符。
        let mut s = dynamic_surface();
        components_mut(&mut s)[1]["label"] = json!({"@path": "/missing"});
        assert!(!validate_surface(&s));

        let mut s = dynamic_surface();
        components_mut(&mut s)[1]["label"] = json!({"@path": "/table/columns"});
        assert!(!validate_surface(&s));

        let mut s = dynamic_surface();
        components_mut(&mut s)[3]["series"] = json!({"@path": "/headline"});
        assert!(!validate_surface(&s));

        // 解析后的数组元素仍须符合元素级 schema。
        let mut s = dynamic_surface();
        s[1]["updateDataModel"]["value"]["table"]["columns"] = json!(["bad"]);
        assert!(!validate_surface(&s));

        // 数据模型字节/深度上限。
        let mut s = dynamic_surface();
        s[1]["updateDataModel"]["value"]["blob"] = json!("x".repeat(MAX_DATA_BYTES + 1));
        assert!(!validate_surface(&s));

        let mut s = dynamic_surface();
        let mut nested = json!("x");
        for _ in 0..MAX_DATA_DEPTH + 2 {
            nested = json!({"n": nested});
        }
        s[1]["updateDataModel"]["value"]["deep"] = nested;
        assert!(!validate_surface(&s));

        // TextField.value 是表单字段，绑定必须落在 /fields/*，不能指向通用数据集。
        let mut s = dynamic_surface();
        components_mut(&mut s)[0]["children"] =
            json!(["stat", "table", "chart", "caption", "field"]);
        components_mut(&mut s).push(json!({
            "id": "field",
            "component": "TextField",
            "label": "标题",
            "value": {"@path": "/headline"}
        }));
        assert!(!validate_surface(&s));
    }

    #[test]
    fn rejects_readonly_component_contract_violations() {
        // 未知枚举值（trend / Chart.type）
        let mut s = readonly_surface();
        components_mut(&mut s)[1]["trend"] = json!("sideways");
        assert!(!validate_surface(&s));

        let mut s = readonly_surface();
        components_mut(&mut s)[3]["type"] = json!("pie");
        assert!(!validate_surface(&s));

        // 数组元素级形状：列缺 key、行非对象、系列缺 data、data 非数字。
        let mut s = readonly_surface();
        components_mut(&mut s)[2]["columns"] = json!([{"label": "名称"}]);
        assert!(!validate_surface(&s));

        let mut s = readonly_surface();
        components_mut(&mut s)[2]["columns"] =
            json!([{"key": "name", "label": "名称", "extra": 1}]);
        assert!(!validate_surface(&s));

        let mut s = readonly_surface();
        components_mut(&mut s)[2]["rows"] = json!([["华东"]]);
        assert!(!validate_surface(&s));

        let mut s = readonly_surface();
        components_mut(&mut s)[3]["series"] = json!([{"name": "营收"}]);
        assert!(!validate_surface(&s));

        let mut s = readonly_surface();
        components_mut(&mut s)[3]["series"] = json!([{"name": "营收", "data": ["1"]}]);
        assert!(!validate_surface(&s));

        let mut s = readonly_surface();
        components_mut(&mut s)[3]["categories"] = json!([1]);
        assert!(!validate_surface(&s));

        // 布局/文本/占位符：契约已放行的属性仍按枚举/类型校验。
        let mut s = readonly_surface();
        components_mut(&mut s)[0]["justify"] = json!("spaceAround");
        assert!(!validate_surface(&s));

        let mut s = readonly_surface();
        components_mut(&mut s)[0]["align"] = json!("baseline");
        assert!(!validate_surface(&s));

        let mut s = readonly_surface();
        components_mut(&mut s)[0]["children"] = json!(["stat"]);
        components_mut(&mut s).push(
            json!({"id": "caption", "component": "Text", "text": "说明", "variant": "heading"}),
        );
        components_mut(&mut s)[0]["children"] = json!(["stat", "caption"]);
        assert!(!validate_surface(&s));

        // 缺必填（StatCard.value / Chart.series）
        let mut s = readonly_surface();
        components_mut(&mut s)[1]
            .as_object_mut()
            .unwrap()
            .remove("value");
        assert!(!validate_surface(&s));

        let mut s = readonly_surface();
        components_mut(&mut s)[3]
            .as_object_mut()
            .unwrap()
            .remove("series");
        assert!(!validate_surface(&s));

        // 未知属性（StatCard.icon 留给渲染侧注入，不属于契约）
        let mut s = readonly_surface();
        components_mut(&mut s)[1]["icon"] = json!("trending-up");
        assert!(!validate_surface(&s));

        // kind 不符（DataTable.columns 必须是数组）
        let mut s = readonly_surface();
        components_mut(&mut s)[2]["columns"] = json!({"key": "name"});
        assert!(!validate_surface(&s));
    }

    /// execute_action surface：按钮动作只声明 `{action_id, params}` context。
    fn execute_action_surface(context: Value) -> Value {
        json!([
            {"version": "1.0", "createSurface": {"surfaceId": "exec", "catalogId": ALIOTH_CATALOG_ID}},
            {"version": "1.0", "updateDataModel": {"surfaceId": "exec", "path": "/", "value": {"fields": {"customer": "华东电力"}}}},
            {"version": "1.0", "updateComponents": {"surfaceId": "exec", "components": [
                {"id": "root", "component": "Column", "children": ["btn"]},
                {"id": "btn", "component": "Button", "child": "label", "action": {"event": {"name": "execute_action", "context": context}}},
                {"id": "label", "component": "Text", "text": "执行"}
            ]}}
        ])
    }

    fn execute_context(surface: &mut Value) -> &mut Map<String, Value> {
        surface[2]["updateComponents"]["components"][1]["action"]["event"]["context"]
            .as_object_mut()
            .expect("execute_action context")
    }

    #[test]
    fn executes_only_llm_exposed_capabilities() {
        // 目录事实 pin：LLM 可见两项；ngac/system 动作只经提案可达。
        assert!(ActionCatalogue::is_llm_exposed("status_transition"));
        assert!(ActionCatalogue::is_llm_exposed("batch_approve"));
        assert!(!ActionCatalogue::is_llm_exposed("ngac_org_policy_apply"));
        assert!(!ActionCatalogue::is_llm_exposed("system_config_apply"));
        assert!(!ActionCatalogue::is_llm_exposed("delete_all"));
        let exposed = ActionCatalogue::llm_exposed_ids();
        assert!(exposed.contains(&"status_transition"));
        assert!(exposed.contains(&"batch_approve"));
    }

    #[test]
    fn rejects_execute_action_unknown_or_non_exposed_action_id() {
        // 完全未知的 action_id
        let s = execute_action_surface(json!({"action_id": "delete_all", "params": {}}));
        assert!(!validate_surface(&s));

        // 目录存在但未暴露给 LLM（ngac_* / system_* 只经提案 actions[] 可达）
        for id in [
            "ngac_org_policy_apply",
            "ngac_strategy_apply",
            "system_config_apply",
        ] {
            assert!(ActionCatalogue::get(id).is_some(), "{id} 应在动作目录中");
            let s = execute_action_surface(json!({"action_id": id, "params": {}})); // id-json-ok
            assert!(!validate_surface(&s), "{id} 非 LLM 可见，MUST 被拒绝");
        }
    }

    #[test]
    fn accepts_execute_action_shape() {
        assert!(validate_surface(&execute_action_surface(json!({
            "action_id": "status_transition",
            "params": {"table": "zc_id_prod-order", "status": "done"}
        }))));
        // params 允许空对象（动作无参数）
        assert!(validate_surface(&execute_action_surface(json!({
            "action_id": "batch_approve",
            "params": {}
        }))));
    }

    #[test]
    fn rejects_execute_action_missing_or_empty_action_id() {
        let mut s = execute_action_surface(json!({
            "action_id": "status_transition",
            "params": {}
        }));
        execute_context(&mut s).remove("action_id");
        assert!(!validate_surface(&s));

        let s = execute_action_surface(json!({
            "action_id": "",
            "params": {}
        }));
        assert!(!validate_surface(&s));

        let s = execute_action_surface(json!({
            "action_id": "   ",
            "params": {}
        }));
        assert!(!validate_surface(&s));

        let s = execute_action_surface(json!({
            "action_id": "x".repeat(MAX_ACTION_STRING + 1),
            "params": {}
        }));
        assert!(!validate_surface(&s));
    }

    #[test]
    fn rejects_execute_action_bad_params() {
        // 非对象 params
        for bad in [json!(null), json!([1]), json!("x"), json!(42)] {
            let s = execute_action_surface(json!({
                "action_id": "status_transition",
                "params": bad
            }));
            assert!(!validate_surface(&s));
        }

        // 缺 params（必填）
        let mut s = execute_action_surface(json!({
            "action_id": "status_transition",
            "params": {}
        }));
        execute_context(&mut s).remove("params");
        assert!(!validate_surface(&s));

        // 序列化超限
        let s = execute_action_surface(json!({
            "action_id": "status_transition",
            "params": {"blob": "x".repeat(MAX_ACTION_PARAMS_BYTES + 1)}
        }));
        assert!(!validate_surface(&s));
    }

    #[test]
    fn rejects_execute_action_unknown_contract_and_extra_context() {
        // 动作名不在生成契约中
        let mut s = execute_action_surface(json!({
            "action_id": "status_transition",
            "params": {}
        }));
        s[2]["updateComponents"]["components"][1]["action"]["event"]["name"] = json!("delete_all");
        assert!(!validate_surface(&s));

        // 未知 context 键（不得夹带整个数据模型/任意字段）
        let mut s = execute_action_surface(json!({
            "action_id": "status_transition",
            "params": {}
        }));
        execute_context(&mut s).insert("fields".to_string(), json!({"customer": "x"}));
        assert!(!validate_surface(&s));
    }

    #[test]
    fn rejects_send_data_model_on_create_surface() {
        // createSurface 不允许 sendDataModel：动作 payload 不得携带整个数据模型。
        let mut s = execute_action_surface(json!({
            "action_id": "status_transition",
            "params": {}
        }));
        s[0]["createSurface"]["sendDataModel"] = json!(true);
        assert!(!validate_surface(&s));
    }
}
