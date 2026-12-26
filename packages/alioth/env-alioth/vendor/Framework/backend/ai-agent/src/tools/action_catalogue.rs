//! 业务动作目录（**声明消费面**，change `externalize-action-dispatch`）。
//!
//! 唯一真相源 = 同目录 [`action-catalogue.json`]（模型侧 class/instance 声明：
//! id / 描述 / 参数 schema / 确认级 / 目标 / expose_to_llm / 执行体绑定 / NGAC 派生条款）。
//! 本模块经 `include_str!` 编译期消费并在首次访问时解析——**不存在第二份目录面**
//! （无生成物、无手工常量表，目录漂移结构性不可能；此前 change `add-action-catalogue`
//! 的三副本收拢由此从「常量表单源」升级为「声明单源」）。
//!
//! - LLM 可见枚举：`ExecuteActionTool::definition()` 由 [`ActionCatalogue::llm_exposed_ids`]
//!   生成（`expose_to_llm` 过滤）——NGAC 规范/策略、系统设置三个动作**只经提案
//!   `actions[]` 可达**（`ngac_*_draft` / `system_config_draft` 工具产出），
//!   MUST NOT 经 `execute_action` 的 `action_type` 枚举暴露给模型（否则改变行为）。
//! - Gateway 派发：`run_action` 按 id 查目录取执行体绑定（`local:<fn>` 平台本地执行体
//!   键冻结面 / `trigger_crud` 通用实体推进执行体）后路由——新增动作 = 加声明实例，
//!   复用既有执行体或通用执行体时零 Rust（协议/本地新语义仍属代码边界）。
//! - 确认级：`ActionHandler::confirmation_level` 默认实现由目录派生；未知 id（或声明
//!   缺失）fail-safe 归 `Explicit`（宁可多确认不裸执行）——无手写通配。

use std::sync::LazyLock;

use serde::Deserialize;
use serde_json::Value;

use crate::agents::ConfirmationLevel;

/// 声明文件（唯一真相源；编译期嵌入）。
const DECLARATION: &str = include_str!("action-catalogue.json");

/// 执行体绑定：`local`（平台本地执行体，`fn` = 执行体键，冻结面）| `trigger_crud`
/// （通用实体推进执行体，目标实体驱动——ns 复用零 Rust 的通道）。
#[derive(Debug, Clone, Deserialize, PartialEq, Eq)]
pub struct ExecutorBinding {
    pub kind: String,
    #[serde(rename = "fn")]
    pub fn_key: Option<String>,
}

/// surface `execute_action` 的生成期按用户过滤判据（`visibility`）。
///
/// 它只决定「生成时这条 surface 动作是否该发给当前用户」——**不是**授权正本：
/// 执行期权威判定仍是 execute-action 端点 + NGAC PEP（用户点击后的真实写径）。
/// 三类语义：
/// - `authenticated`：登录用户可见（无目标行判定）；
/// - `admin`：NGAC admin 用户可见（`is_admin_user`）；
/// - `target_rows`：按 `params.target_ids` 的每个目标行做行级 NGAC 判定，
///   资源类型与动作可由静态声明或参数派生（`resource_type_param` / `action_param`）。
#[derive(Debug, Clone, Deserialize, PartialEq, Eq)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum VisibilitySpec {
    Authenticated,
    Admin,
    TargetRows {
        /// 静态资源类型（与 `resource_type_param` 二选一）。
        #[serde(default)]
        resource_type: Option<String>,
        /// 从 `params[<param>]` 读取资源类型（与 `resource_type` 二选一）。
        #[serde(default)]
        resource_type_param: Option<String>,
        /// 行级 NGAC 动作（静态）。
        action: String,
        /// 从 `params[<param>]` 派生动作；派生值 MUST 落在 `allowed_actions`。
        #[serde(default)]
        action_param: Option<String>,
        /// 允许的动作集合（仅 `action_param` 存在时非空）。
        #[serde(default)]
        allowed_actions: Vec<String>,
    },
}

impl VisibilitySpec {
    /// 声明结构不变量（解析期 fail-loud；独立方法便于单测直接断言非法形态）。
    pub fn validate(&self) -> Result<(), String> {
        if let VisibilitySpec::TargetRows {
            resource_type,
            resource_type_param,
            action,
            action_param,
            allowed_actions,
        } = self
        {
            if action.trim().is_empty() {
                return Err("target_rows.action MUST 非空".to_string());
            }
            let static_type = resource_type
                .as_deref()
                .is_some_and(|s| !s.trim().is_empty());
            let param_type = resource_type_param
                .as_deref()
                .is_some_and(|s| !s.trim().is_empty());
            if static_type == param_type {
                return Err(
                    "target_rows MUST 恰声明 resource_type / resource_type_param 之一".to_string(),
                );
            }
            if let Some(param) = action_param {
                if param.trim().is_empty() {
                    return Err("target_rows.action_param MUST 非空".to_string());
                }
                if allowed_actions.is_empty() {
                    return Err("action_param 存在时 allowed_actions MUST 非空".to_string());
                }
                if !allowed_actions.iter().any(|a| a == action) {
                    return Err(format!("allowed_actions MUST 含默认动作 {action}"));
                }
            } else if !allowed_actions.is_empty() {
                return Err("allowed_actions MUST NOT 在无 action_param 时声明".to_string());
            }
            if allowed_actions.iter().any(|a| a.trim().is_empty()) {
                return Err("allowed_actions MUST NOT 含空项".to_string());
            }
        }
        Ok(())
    }
}

/// 动作 NGAC 判定面的派生条款（内层 PEP 派生源说明；非注册行——动作判定随目标
/// 实体/执行模块派生，MUST NOT 要求 `resource_registry.rs` 的 with_*_defaults 手工增量）。
#[derive(Debug, Clone, Deserialize, PartialEq, Eq)]
pub struct NgacBinding {
    pub derives_from: String,
    #[serde(default)]
    pub note: Option<String>,
}

/// 单个动作的目录条目（声明反序列化形态）。
#[derive(Debug, Clone, Deserialize)]
pub struct ActionSpec {
    /// 动作 id（线上协议字段 `action_type` 的值）。
    pub id: String,
    /// 面向 LLM / 文档的一句话描述。
    pub description: String,
    /// 作用目标（描述性：entity_record / approval / document / …）。
    pub target: String,
    /// 该动作 `params` 的 JSON Schema（对象；描述性元数据，供文档与一致性判据）。
    pub parameters: Value,
    /// 是否必须在 `target_ids` 上操作（true ⇒ 空目标 = 假成功，`execute_action`
    /// 必须 fail-closed `MISSING_TARGET_IDS`）。缺省 false（params 驱动的目标无关动作）。
    #[serde(default)]
    pub requires_targets: bool,
    /// 确认级（字符串声明：Explicit / Preview / None；唯一来源；未知 id fail-safe 见
    /// [`ActionCatalogue::confirmation_level`]）。
    confirmation: String,
    /// surface `execute_action` 的生成期按用户过滤判据（执行期 PEP 仍是授权权威）。
    pub visibility: VisibilitySpec,
    /// 是否经 `execute_action` 工具的 `action_type` 枚举暴露给 LLM。
    pub expose_to_llm: bool,
    /// 执行体绑定。
    pub executor: ExecutorBinding,
    /// NGAC 判定面派生条款（MUST 非空——动作无派生条款 = 声明不完整）。
    pub ngac: NgacBinding,
}

#[derive(Debug, Deserialize)]
struct Declaration {
    #[allow(dead_code)] // 版本字段：声明格式演进锚点（当前 1）
    version: u32,
    actions: Vec<ActionSpec>,
}

/// 解析声明（fail-loud：声明损坏 = panic，编译期资产损坏不可静默降级）。
fn parse_declaration() -> Vec<ActionSpec> {
    let decl: Declaration = serde_json::from_str(DECLARATION)
        .expect("action-catalogue.json 声明损坏：include_str! 编译期资产 MUST 可解析");
    // 结构不变量（声明面自检，fail-loud）：
    // ① id 唯一；② 确认级合法；③ executor 绑定良构（local 必带 fn 键；trigger_crud 不带）；
    // ④ ngac 派生条款非空；⑤ 参数 schema 为 object。
    let mut seen = std::collections::HashSet::new();
    for a in &decl.actions {
        assert!(seen.insert(a.id.as_str()), "动作 id MUST 唯一：{}", a.id);
        assert!(
            matches!(a.confirmation.as_str(), "Explicit" | "Preview" | "None"),
            "{} 确认级声明非法：{}",
            a.id,
            a.confirmation
        );
        match a.executor.kind.as_str() {
            "local" => assert!(
                a.executor.fn_key.as_deref().is_some_and(|k| !k.is_empty()),
                "{} local 执行体绑定 MUST 带 fn 键",
                a.id
            ),
            "trigger_crud" => assert!(
                a.executor.fn_key.is_none(),
                "{} trigger_crud 为通用执行体，MUST NOT 带 fn 键",
                a.id
            ),
            other => panic!("{} 执行体 kind 非法：{}", a.id, other),
        }
        assert!(
            !a.ngac.derives_from.is_empty(),
            "{} MUST 带 NGAC 派生条款（ngac.derives_from）",
            a.id
        );
        assert!(
            a.parameters.get("type").and_then(Value::as_str) == Some("object"),
            "{} 参数 schema MUST 为 object",
            a.id
        );
        a.visibility
            .validate()
            .unwrap_or_else(|e| panic!("{} visibility 声明非法：{}", a.id, e));
    }
    decl.actions
}

static CATALOGUE: LazyLock<Vec<ActionSpec>> = LazyLock::new(parse_declaration);

fn catalogue() -> &'static [ActionSpec] {
    &CATALOGUE
}

fn confirmation_of(s: &str) -> ConfirmationLevel {
    match s {
        "Preview" => ConfirmationLevel::Preview,
        "None" => ConfirmationLevel::None,
        _ => ConfirmationLevel::Explicit,
    }
}

/// 目录访问器。
pub struct ActionCatalogue;

impl ActionCatalogue {
    /// 全部条目（声明单源）。
    pub fn all() -> &'static [ActionSpec] {
        catalogue()
    }

    /// 按 id 查条目。
    pub fn get(id: &str) -> Option<&'static ActionSpec> {
        catalogue().iter().find(|s| s.id == id)
    }

    /// LLM 经 `execute_action` 的 `action_type` 枚举可见的 id（目录中 `expose_to_llm` 项）。
    pub fn llm_exposed_ids() -> Vec<&'static str> {
        catalogue()
            .iter()
            .filter(|s| s.expose_to_llm)
            .map(|s| s.id.as_str())
            .collect()
    }

    /// 单个 id 是否属于 LLM 可见能力集（与 [`Self::llm_exposed_ids`] 同一真源
    /// `expose_to_llm`，无中间 Vec 分配）。未知 id ⇒ `false`。
    pub fn is_llm_exposed(id: &str) -> bool {
        Self::get(id).is_some_and(|s| s.expose_to_llm)
    }

    /// surface 动作的生成期按用户过滤判据；未知 id ⇒ `None`（调用方 fail-closed）。
    pub fn visibility(id: &str) -> Option<&'static VisibilitySpec> {
        Self::get(id).map(|s| &s.visibility)
    }

    /// 确认级——目录派生；未知 id fail-safe 归 `Explicit`（无手写 match/通配）。
    pub fn confirmation_level(id: &str) -> ConfirmationLevel {
        Self::get(id)
            .map(|s| confirmation_of(&s.confirmation))
            .unwrap_or(ConfirmationLevel::Explicit)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tools::executor::ExecuteActionTool;

    /// 声明结构不变量（解析期 fail-loud 之外的显式断言面）：条数 / 暴露面 / 执行体键唯一。
    #[test]
    fn declaration_structure_invariants() {
        let all = ActionCatalogue::all();
        // 迁移 golden 下限（=7 存量动作）：新增动作经声明加入是合法增长（R2 零 Rust），
        // 收缩才是回归；暴露面恒 4 仍为行为 pin（新增 LLM 暴露动作 = 显式行为变更，须改 pin 过审）。
        assert!(
            all.len() >= 7,
            "目录条数 MUST ≥ 迁移的 7 个存量动作（实得 {}）",
            all.len()
        );

        // 执行体键唯一：local fn 键不重复（trigger_crud 可多实例复用）
        let mut local_fns: Vec<&str> = all
            .iter()
            .filter_map(|s| s.executor.fn_key.as_deref())
            .collect();
        local_fns.sort_unstable();
        let before = local_fns.len();
        local_fns.dedup();
        assert_eq!(before, local_fns.len(), "local 执行体键 MUST 唯一");

        // 每个动作带 NGAC 派生条款（无条款 = 声明不完整，禁止新增手工注册路径）
        for s in all {
            assert!(
                !s.ngac.derives_from.is_empty(),
                "{} MUST 带 NGAC 派生条款",
                s.id
            );
        }
    }

    /// execute_action 的 action_type 枚举 MUST 由目录生成，且 == 目录里暴露项集合。
    #[test]
    fn llm_enum_equals_exposed_catalogue_subset() {
        let def = ExecuteActionTool::definition();
        let enum_vals: Vec<String> = def.parameters["properties"]["action_type"]["enum"]
            .as_array()
            .expect("enum 数组")
            .iter()
            .map(|v| v.as_str().expect("字符串枚举项").to_string())
            .collect();

        let mut exposed: Vec<String> = ActionCatalogue::llm_exposed_ids()
            .into_iter()
            .map(String::from)
            .collect();
        exposed.sort();
        let mut got = enum_vals.clone();
        got.sort();
        assert_eq!(got, exposed, "LLM 枚举 MUST == 目录里 expose_to_llm 项");

        // 显式行为钉住：三个非暴露动作 MUST NOT 出现在枚举里
        for id in [
            "ngac_org_policy_apply",
            "ngac_strategy_apply",
            "system_config_apply",
        ] {
            assert!(
                !enum_vals.iter().any(|v| v == id),
                "{id} MUST NOT 经 execute_action 枚举暴露给 LLM（只经提案 actions[] 可达）"
            );
        }
        assert_eq!(enum_vals.len(), 4, "既有暴露面恒为 4 项（行为不变）");
    }

    /// catalog 每个动作的 visibility MUST 与平台语义钉住；解析不变量拒绝非法形态。
    #[test]
    fn visibility_declarations_are_pinned_and_invariants_enforced() {
        use VisibilitySpec::*;

        assert_eq!(
            ActionCatalogue::visibility("status_transition"),
            Some(&TargetRows {
                resource_type: None,
                resource_type_param: Some("table".to_string()),
                action: "update".to_string(),
                action_param: None,
                allowed_actions: vec![],
            })
        );
        assert_eq!(
            ActionCatalogue::visibility("batch_approve"),
            Some(&TargetRows {
                resource_type: Some("approval_instances".to_string()),
                resource_type_param: None,
                action: "approve".to_string(),
                action_param: Some("action".to_string()),
                allowed_actions: vec!["approve".to_string(), "reject".to_string()],
            })
        );
        for id in ["generate_document", "send_notification"] {
            assert_eq!(
                ActionCatalogue::visibility(id),
                Some(&Authenticated),
                "{id}"
            );
        }
        for id in [
            "ngac_org_policy_apply",
            "ngac_strategy_apply",
            "system_config_apply",
        ] {
            assert_eq!(ActionCatalogue::visibility(id), Some(&Admin), "{id}");
        }
        assert_eq!(ActionCatalogue::visibility("no_such_action"), None);

        // 目录内每条都有合法 visibility（解析期已断言，此处显式复核）。
        for spec in ActionCatalogue::all() {
            spec.visibility
                .validate()
                .unwrap_or_else(|e| panic!("{} visibility 非法：{e}", spec.id));
        }

        // 解析不变量：target_rows 的资源类型/动作派生形态 MUST 自洽。
        let bad = |spec: VisibilitySpec| spec.validate().is_err();
        assert!(bad(TargetRows {
            resource_type: Some("t".into()),
            resource_type_param: Some("table".into()),
            action: "update".into(),
            action_param: None,
            allowed_actions: vec![],
        }));
        assert!(bad(TargetRows {
            resource_type: None,
            resource_type_param: None,
            action: "update".into(),
            action_param: None,
            allowed_actions: vec![],
        }));
        assert!(bad(TargetRows {
            resource_type: Some("t".into()),
            resource_type_param: None,
            action: "update".into(),
            action_param: Some("op".into()),
            allowed_actions: vec![],
        }));
        assert!(bad(TargetRows {
            resource_type: Some("t".into()),
            resource_type_param: None,
            action: "update".into(),
            action_param: None,
            allowed_actions: vec!["update".into()],
        }));
        assert!(bad(TargetRows {
            resource_type: Some("t".into()),
            resource_type_param: None,
            action: "update".into(),
            action_param: Some("op".into()),
            allowed_actions: vec!["other".into()],
        }));
    }

    /// 确认级 MUST 由目录派生且无通配依赖：每条与目录一致，未知 id fail-safe。
    #[test]
    fn confirmation_level_derived_from_catalogue_no_wildcard() {
        // 既有映射保持不变
        assert!(matches!(
            ActionCatalogue::confirmation_level("send_notification"),
            ConfirmationLevel::Preview
        ));
        assert!(matches!(
            ActionCatalogue::confirmation_level("generate_document"),
            ConfirmationLevel::None
        ));
        for id in [
            "batch_approve",
            "status_transition",
            "ngac_org_policy_apply",
            "ngac_strategy_apply",
            "system_config_apply",
        ] {
            assert!(
                matches!(
                    ActionCatalogue::confirmation_level(id),
                    ConfirmationLevel::Explicit
                ),
                "{id} 确认级 MUST 为 Explicit"
            );
        }
        // 未知 id：fail-safe = Explicit（不裸执行）
        assert!(matches!(
            ActionCatalogue::confirmation_level("no_such_action"),
            ConfirmationLevel::Explicit
        ));
        // 目录内每条都能被 get 命中（id 唯一、查表正确）且执行体绑定自洽
        for spec in ActionCatalogue::all() {
            let found = ActionCatalogue::get(spec.id.as_str()).expect("目录内 id MUST 可查");
            assert_eq!(found.executor, spec.executor, "{} 执行体绑定自洽", spec.id);
        }
    }
}
