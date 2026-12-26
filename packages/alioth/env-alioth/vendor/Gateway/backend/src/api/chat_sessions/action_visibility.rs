//! surface `execute_action` 的生成期按用户可见性过滤（M270）。
//!
//! A2UI surface 落库/下发前，服务端按**当前用户**过滤包含 `execute_action` 的
//! surface：目录 `visibility` 声明（authenticated / admin / target_rows）决定其是否
//! 应发给该用户。**这不是授权**——执行期权威仍是 execute-action 端点 + NGAC PEP。
//!
//! 过滤语义（fail-closed，**整面剔除**）：
//! - 一个 surface（3 条消息组）内任一 `execute_action` 未知 / 非 LLM 可见 /
//!   被拒绝 / 无用户身份 ⇒ 整个 surface group 被剔除（`Button.action` 是契约必填，
//!   移除单个 `action` 会产出非法 surface）；
//! - `structured.surface` 被剔除时移除该键；`structured.surfaces` 只剔除被拒组，
//!   组空则移除键；
//! - `apply_form` / `dismiss_form` 等非 `execute_action` 动作不参与判定；无
//!   `execute_action` 的 surface 原样保留。

use async_trait::async_trait;
use serde_json::{Map, Value};
use sqlx::PgPool;

use ai_agent::tools::action_catalogue::{ActionCatalogue, ActionSpec, VisibilitySpec};

/// 单条 surface 动作的可见性判定（trait 化以便注入假实现做单测）。
#[async_trait]
pub trait ActionPermission: Send + Sync {
    /// `params` = surface 动作 context 的 `params`（可能为 `Null`）。
    async fn allows(&self, user_id: Option<i64>, spec: &ActionSpec, params: &Value) -> bool;
}

/// 生产实现：NGAC / admin 判定（唯一权威在 `common::permissions`）。
pub struct NgacActionPermission {
    pub pool: PgPool,
}

#[async_trait]
impl ActionPermission for NgacActionPermission {
    async fn allows(&self, user_id: Option<i64>, spec: &ActionSpec, params: &Value) -> bool {
        match &spec.visibility {
            VisibilitySpec::Authenticated => user_id.is_some(),
            VisibilitySpec::Admin => match user_id {
                Some(uid) => common::permissions::is_admin_user(&self.pool, uid)
                    .await
                    .unwrap_or(false),
                None => false,
            },
            VisibilitySpec::TargetRows { .. } => {
                let Some(uid) = user_id else {
                    return false;
                };
                let Some((resource_type, action, target_ids)) = resolve_target_rows(spec, params)
                else {
                    return false;
                };
                // 每个目标行 MUST 通过行级 NGAC；任一失败 ⇒ fail-closed。
                for id in target_ids {
                    if common::permissions::require_resource_access(
                        &self.pool,
                        uid,
                        &resource_type,
                        id,
                        &action,
                    )
                    .await
                    .is_err()
                    {
                        return false;
                    }
                }
                true
            }
        }
    }
}

/// `target_rows` 声明的纯解析（资源类型 / 动作 / 目标行）。
///
/// 资源类型：静态 `resource_type` 或 `params[resource_type_param]`；动作：静态
/// `action`，存在 `action_param` 时 `params[action_param]` 优先（MUST 落在
/// `allowed_actions`）；`target_ids` MUST 为非空数组，元素为整数或可解析字符串。
/// 任一不满足 ⇒ `None`（调用方 fail-closed）。
pub(crate) fn resolve_target_rows(
    spec: &ActionSpec,
    params: &Value,
) -> Option<(String, String, Vec<i64>)> {
    let VisibilitySpec::TargetRows {
        resource_type,
        resource_type_param,
        action,
        action_param,
        allowed_actions,
    } = &spec.visibility
    else {
        return None;
    };
    let params = params.as_object()?;

    let resource_type = match resource_type {
        Some(rt) => rt.clone(),
        None => params
            .get(resource_type_param.as_deref()?)?
            .as_str()?
            .trim()
            .to_string(),
    };
    if resource_type.is_empty() {
        return None;
    }

    let resolved_action = match action_param {
        Some(key) => match params.get(key) {
            None | Some(Value::Null) => action.clone(),
            Some(value) => {
                let value = value.as_str()?;
                if !allowed_actions.is_empty()
                    && !allowed_actions.iter().any(|allowed| allowed == value)
                {
                    return None;
                }
                value.to_string()
            }
        },
        None => action.clone(),
    };
    if resolved_action.trim().is_empty()
        || (!allowed_actions.is_empty()
            && !allowed_actions
                .iter()
                .any(|allowed| allowed == &resolved_action))
    {
        return None;
    }

    let target_ids = params.get("target_ids")?.as_array()?;
    if target_ids.is_empty() {
        return None;
    }
    let mut ids = Vec::with_capacity(target_ids.len());
    for value in target_ids {
        ids.push(match value {
            Value::Number(number) => number.as_i64()?,
            Value::String(text) => text.trim().parse::<i64>().ok()?,
            _ => return None,
        });
    }
    Some((resource_type, resolved_action, ids))
}

/// 收集 surface group 内全部 `execute_action` 的 `(action_id, params)`。
fn collect_execute_actions(node: &Value, out: &mut Vec<(String, Value)>) {
    match node {
        Value::Object(map) => {
            if is_execute_action(map) {
                let (action_id, params) =
                    execute_action_details(map).unwrap_or_else(|| (String::new(), Value::Null));
                out.push((action_id, params));
            }
            for (key, value) in map {
                // 动作对象子树不含业务组件，跳过以免重复命中。
                if key == "action" {
                    continue;
                }
                collect_execute_actions(value, out);
            }
        }
        Value::Array(items) => {
            for value in items {
                collect_execute_actions(value, out);
            }
        }
        _ => {}
    }
}

fn is_execute_action(map: &Map<String, Value>) -> bool {
    map.get("action")
        .and_then(|action| action.get("event"))
        .and_then(|event| event.get("name"))
        .and_then(Value::as_str)
        == Some("execute_action")
}

fn execute_action_details(map: &Map<String, Value>) -> Option<(String, Value)> {
    let context = map
        .get("action")?
        .get("event")?
        .get("context")?
        .as_object()?;
    let action_id = context.get("action_id")?.as_str()?.to_string();
    if action_id.trim().is_empty() {
        return None;
    }
    let params = context.get("params").cloned().unwrap_or(Value::Null);
    Some((action_id, params))
}

/// 返回该 surface group 内首个「用户不可见」的 `action_id`（`None` = 整组可见）。
///
/// 无用户身份 ⇒ 只要组内出现 `execute_action` 即不可见；未知 / 非暴露动作 ⇒
/// 不可见；其余走 [`ActionPermission::allows`]。无 `execute_action` 的组恒可见。
async fn first_invisible_action(
    group: &Value,
    user_id: Option<i64>,
    permission: &dyn ActionPermission,
) -> Option<String> {
    let mut entries = Vec::new();
    collect_execute_actions(group, &mut entries);
    if entries.is_empty() {
        return None;
    }
    if user_id.is_none() {
        return Some(entries[0].0.clone());
    }
    for (action_id, params) in entries {
        let visible = match ActionCatalogue::get(&action_id) {
            Some(spec) if spec.expose_to_llm => permission.allows(user_id, spec, &params).await,
            _ => false,
        };
        if !visible {
            return Some(action_id);
        }
    }
    None
}

fn warn_dropped(action_id: &str, user_id: Option<i64>, dropped: usize) {
    common::telemetry::warn!(
        "A2UI surface 按用户可见性整面剔除：action_id={}（user={:?}，累计剔除 {} 个 surface）",
        if action_id.is_empty() {
            "<missing>"
        } else {
            action_id
        },
        user_id,
        dropped
    );
}

/// 按用户可见性过滤 `structured` 中的 surface（**整面剔除**）。
///
/// - `surface`：包含用户不可见 `execute_action` ⇒ 移除 `surface` 键；
/// - `surfaces`：逐组判定，剔除不可见组；组空 ⇒ 移除 `surfaces` 键；
/// - 无 `execute_action` 的组 / 非 execute 动作原样保留。
///
/// 返回剔除的 surface group 数。过滤只裁剪整组，MUST NOT 改动组内组件/动作，
/// 因此保留下来的组仍满足 `validate_surface` 契约。
pub async fn filter_surface_visibility(
    structured: &mut Value,
    user_id: Option<i64>,
    permission: &dyn ActionPermission,
) -> usize {
    let mut dropped = 0;

    let denied_single = match structured.get("surface") {
        Some(surface) if surface.is_array() => {
            first_invisible_action(surface, user_id, permission).await
        }
        _ => None,
    };
    if let Some(action_id) = denied_single {
        if let Some(object) = structured.as_object_mut() {
            object.remove("surface");
        }
        dropped += 1;
        warn_dropped(&action_id, user_id, dropped);
    }

    let denied_groups: Vec<(usize, String)> = {
        let mut out = Vec::new();
        if let Some(Value::Array(groups)) = structured.get("surfaces") {
            for (index, group) in groups.iter().enumerate() {
                if let Some(action_id) = first_invisible_action(group, user_id, permission).await {
                    out.push((index, action_id));
                }
            }
        }
        out
    };
    if !denied_groups.is_empty() {
        let mut remove_key = false;
        if let Some(Value::Array(groups)) = structured.get_mut("surfaces") {
            // 倒序删除，索引不位移。
            for (index, action_id) in denied_groups.iter().rev() {
                if *index < groups.len() {
                    groups.remove(*index);
                    dropped += 1;
                    warn_dropped(action_id, user_id, dropped);
                }
            }
            remove_key = groups.is_empty();
        }
        if remove_key {
            if let Some(object) = structured.as_object_mut() {
                object.remove("surfaces");
            }
        }
    }
    dropped
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    use super::super::surface_validation::validate_surface;

    const CATALOG_ID: &str = "https://alioth.studio/a2ui/catalogs/v1/catalog.json";

    /// 假判定器：动作与目标行敏感（不触 DB）。
    struct FakePermission {
        allow_actions: Vec<&'static str>,
        allow_targets: Vec<i64>,
    }

    #[async_trait]
    impl ActionPermission for FakePermission {
        async fn allows(&self, _user_id: Option<i64>, spec: &ActionSpec, params: &Value) -> bool {
            if !self.allow_actions.contains(&spec.id.as_str()) {
                return false;
            }
            match &spec.visibility {
                VisibilitySpec::TargetRows { .. } => {
                    resolve_target_rows(spec, params).is_some_and(|(_, _, ids)| {
                        ids.iter().all(|id| self.allow_targets.contains(id))
                    })
                }
                _ => true,
            }
        }
    }

    fn allow(actions: &[&'static str], targets: &[i64]) -> FakePermission {
        FakePermission {
            allow_actions: actions.to_vec(),
            allow_targets: targets.to_vec(),
        }
    }

    /// 合法 surface：root Column + 若干 execute_action Button + 一个共享 Text 子节点。
    fn surface_with_actions(actions: &[(&str, Value)]) -> Value {
        let mut children = Vec::new();
        let mut components = vec![json!({"id": "label", "component": "Text", "text": "执行"})];
        for (index, (action_id, params)) in actions.iter().enumerate() {
            let button_id = format!("btn{index}");
            children.push(json!(button_id));
            components.push(json!({
                "id": button_id, // id-json-ok
                "component": "Button",
                "child": "label",
                "action": {"event": {"name": "execute_action", "context": {"action_id": action_id, "params": params}}}
            }));
        }
        let mut all = vec![json!({"id": "root", "component": "Column", "children": children})];
        all.extend(components);
        json!([
            {"version": "1.0", "createSurface": {"surfaceId": "exec", "catalogId": CATALOG_ID}},
            {"version": "1.0", "updateDataModel": {"surfaceId": "exec", "path": "/", "value": {"fields": {"customer": "华东电力"}}}},
            {"version": "1.0", "updateComponents": {"surfaceId": "exec", "components": all}}
        ])
    }

    fn status_params(targets: &[i64]) -> Value {
        json!({"target_ids": targets, "table": "zc_id_task", "status": "done"}) // id-json-ok
    }

    #[test]
    fn fixtures_are_valid_surfaces() {
        assert!(validate_surface(&surface_with_actions(&[(
            "generate_document",
            json!({})
        )])));
        assert!(validate_surface(&surface_with_actions(&[(
            "status_transition",
            status_params(&[1])
        )])));
    }

    #[tokio::test]
    async fn drops_denied_surface_group_keeps_allowed_group() {
        let allowed = surface_with_actions(&[("generate_document", json!({}))]);
        let denied = surface_with_actions(&[("status_transition", status_params(&[1]))]);
        let mut structured = json!({"surfaces": [allowed.clone(), denied]});

        let dropped = filter_surface_visibility(
            &mut structured,
            Some(7),
            &allow(&["generate_document"], &[1]),
        )
        .await;

        assert_eq!(dropped, 1);
        let groups = structured["surfaces"].as_array().expect("surfaces");
        assert_eq!(groups.len(), 1);
        assert_eq!(groups[0], allowed);
        assert!(validate_surface(&groups[0]));
    }

    #[tokio::test]
    async fn mixed_allowed_and_denied_in_same_group_drops_whole_group() {
        let mixed = surface_with_actions(&[
            ("generate_document", json!({})),
            ("status_transition", status_params(&[1])),
        ]);
        assert!(validate_surface(&mixed));
        let mut structured = json!({"surface": mixed});

        let dropped = filter_surface_visibility(
            &mut structured,
            Some(7),
            &allow(&["generate_document"], &[]),
        )
        .await;

        assert_eq!(dropped, 1);
        assert!(structured.get("surface").is_none());
        assert!(structured.as_object().is_some(), "structured 其余键保留");

        // 多组：混合组被剔除，纯合法组保留。
        let allowed = surface_with_actions(&[("generate_document", json!({}))]);
        let mut structured = json!({
            "surfaces": [surface_with_actions(&[
                ("generate_document", json!({})),
                ("status_transition", status_params(&[1])),
            ]), allowed.clone()]
        });
        let dropped = filter_surface_visibility(
            &mut structured,
            Some(7),
            &allow(&["generate_document"], &[]),
        )
        .await;
        assert_eq!(dropped, 1);
        let groups = structured["surfaces"].as_array().expect("surfaces");
        assert_eq!(groups.len(), 1);
        assert_eq!(groups[0], allowed);
        assert!(validate_surface(&groups[0]));
    }

    #[tokio::test]
    async fn multi_target_any_denied_drops_group() {
        let surface = surface_with_actions(&[("status_transition", status_params(&[1, 2]))]);
        assert!(validate_surface(&surface));

        // 仅部分目标可访问 ⇒ 整组剔除（fail-closed）。
        let mut partial = json!({"surface": surface.clone()});
        let dropped =
            filter_surface_visibility(&mut partial, Some(7), &allow(&["status_transition"], &[1]))
                .await;
        assert_eq!(dropped, 1);
        assert!(partial.get("surface").is_none());

        // 全部目标可访问 ⇒ 保留。
        let mut full = json!({"surface": surface});
        let dropped =
            filter_surface_visibility(&mut full, Some(7), &allow(&["status_transition"], &[1, 2]))
                .await;
        assert_eq!(dropped, 0);
        assert!(validate_surface(&full["surface"]));
    }

    #[tokio::test]
    async fn filtered_output_passes_validation() {
        let denied = surface_with_actions(&[("status_transition", status_params(&[9]))]);
        let allowed = surface_with_actions(&[("generate_document", json!({}))]);
        let mut structured = json!({"surfaces": [denied, allowed]});

        filter_surface_visibility(
            &mut structured,
            Some(7),
            &allow(&["generate_document"], &[]),
        )
        .await;

        let groups = structured["surfaces"].as_array().expect("surfaces");
        assert_eq!(groups.len(), 1);
        // 保留下来的组 MUST 仍是合法 surface（Button.action 未被移除）。
        assert!(validate_surface(&groups[0]));
        let components = groups[0][2]["updateComponents"]["components"]
            .as_array()
            .expect("components");
        assert!(components
            .iter()
            .any(|component| component["action"]["event"]["name"] == "execute_action"));
    }

    #[tokio::test]
    async fn leaves_non_execute_actions_untouched() {
        let surface = json!([
            {"version": "1.0", "createSurface": {"surfaceId": "forms", "catalogId": CATALOG_ID}},
            {"version": "1.0", "updateDataModel": {"surfaceId": "forms", "path": "/", "value": {"fields": {"customer": "华东电力"}}}},
            {"version": "1.0", "updateComponents": {"surfaceId": "forms", "components": [
                {"id": "root", "component": "Column", "children": ["apply", "dismiss"]},
                {"id": "apply", "component": "Button", "child": "label", "action": {"event": {"name": "apply_form", "context": {"fields": {"@path": "/fields"}}}}},
                {"id": "dismiss", "component": "Button", "child": "label", "action": {"event": {"name": "dismiss_form"}}},
                {"id": "label", "component": "Text", "text": "操作"}
            ]}}
        ]);
        assert!(validate_surface(&surface));
        let mut structured = json!({"surface": surface.clone()});

        // 假判定器拒绝一切动作：无 execute_action 的 surface 仍保留。
        let dropped = filter_surface_visibility(&mut structured, Some(7), &allow(&[], &[])).await;
        assert_eq!(dropped, 0);
        assert_eq!(structured["surface"], surface);
        assert_eq!(
            structured["surface"][2]["updateComponents"]["components"][1]["action"]["event"]
                ["name"],
            "apply_form"
        );
        assert_eq!(
            structured["surface"][2]["updateComponents"]["components"][2]["action"]["event"]
                ["name"],
            "dismiss_form"
        );
    }

    #[tokio::test]
    async fn removes_unknown_and_non_exposed_actions_by_dropping_group() {
        let unknown = surface_with_actions(&[("no_such_action", json!({}))]);
        // 非暴露动作（ngac_*）——validate_surface 本会剔除，但过滤层仍需 fail-closed。
        let non_exposed = surface_with_actions(&[("ngac_strategy_apply", json!({}))]);
        let missing_id = surface_with_actions(&[("", json!({}))]);
        let mut structured = json!({"surfaces": [unknown, non_exposed, missing_id]});

        // 假判定器全允许，但未知/非暴露/缺失 id 仍整组剔除。
        let dropped = filter_surface_visibility(
            &mut structured,
            Some(7),
            &allow(&["no_such_action", "ngac_strategy_apply"], &[]),
        )
        .await;

        assert_eq!(dropped, 3);
        assert!(structured.get("surfaces").is_none());
    }

    #[tokio::test]
    async fn no_user_drops_all_execute_action_surfaces() {
        let surface = surface_with_actions(&[("generate_document", json!({}))]);
        let mut structured = json!({
            "surface": surface.clone(),
            "surfaces": [surface.clone(), surface.clone()]
        });

        // 即使权限判定器全允许，无用户身份 ⇒ 全部整面剔除。
        let dropped = filter_surface_visibility(
            &mut structured,
            None,
            &allow(&["generate_document", "status_transition"], &[1]),
        )
        .await;

        assert_eq!(dropped, 3);
        assert!(structured.get("surface").is_none());
        assert!(structured.get("surfaces").is_none());
    }

    #[test]
    fn target_ids_extraction_and_action_parsing() {
        let status = ActionCatalogue::get("status_transition").expect("status_transition");
        assert_eq!(
            resolve_target_rows(
                status,
                &json!({"target_ids": [1, "2"], "table": "zc_id_task", "status": "done"})
            ),
            Some(("zc_id_task".to_string(), "update".to_string(), vec![1, 2]))
        );
        // 空目标 / 缺资源类型 / 非整数 id ⇒ None（fail-closed）
        assert_eq!(
            resolve_target_rows(
                status,
                &json!({"target_ids": [], "table": "zc_id_task", "status": "done"})
            ),
            None
        );
        assert_eq!(
            resolve_target_rows(status, &json!({"target_ids": [1], "status": "done"})),
            None
        );
        assert_eq!(
            resolve_target_rows(
                status,
                &json!({"target_ids": [true], "table": "zc_id_task", "status": "done"})
            ),
            None
        );

        let batch = ActionCatalogue::get("batch_approve").expect("batch_approve");
        assert_eq!(
            resolve_target_rows(batch, &json!({"target_ids": [3], "action": "reject"})),
            Some((
                "approval_instances".to_string(),
                "reject".to_string(),
                vec![3]
            ))
        );
        // 缺省动作 = 静态 approve
        assert_eq!(
            resolve_target_rows(batch, &json!({"target_ids": [3]})),
            Some((
                "approval_instances".to_string(),
                "approve".to_string(),
                vec![3]
            ))
        );
        // allowed_actions 外 / 非字符串动作 ⇒ None
        assert_eq!(
            resolve_target_rows(batch, &json!({"target_ids": [3], "action": "delete"})),
            None
        );
        assert_eq!(
            resolve_target_rows(batch, &json!({"target_ids": [3], "action": 1})),
            None
        );
    }

    fn lazy_pool() -> PgPool {
        sqlx::postgres::PgPoolOptions::new()
            .max_connections(1)
            .connect_lazy("postgres://postgres:postgres@127.0.0.1:1/alioth")
            .expect("lazy pool")
    }

    #[tokio::test]
    async fn missing_user_denies_and_authenticated_passes_without_db() {
        let permission = NgacActionPermission { pool: lazy_pool() };
        let status = ActionCatalogue::get("status_transition").expect("status_transition");
        let document = ActionCatalogue::get("generate_document").expect("generate_document");

        // 无用户：target_rows / authenticated / admin 全拒绝（不触 DB）
        assert!(!permission.allows(None, status, &status_params(&[1])).await);
        assert!(!permission.allows(None, document, &json!({})).await);
        let admin = ActionCatalogue::get("system_config_apply").expect("system_config_apply");
        assert!(
            !permission
                .allows(None, admin, &json!({"operations": []}))
                .await
        );

        // 有用户：authenticated 无目标行判定 ⇒ 直接放行（不触 DB）
        assert!(permission.allows(Some(7), document, &json!({})).await);
        // target_rows 缺 target_ids ⇒ 拒绝（不触 DB）
        assert!(
            !permission
                .allows(Some(7), status, &json!({"table": "t"}))
                .await
        );
    }
}
