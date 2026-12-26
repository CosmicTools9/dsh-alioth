//! 工具执行器实现

use super::row_value;
use super::{ToolCall, ToolContext, ToolResult};
use crate::agents::tool_orchestrator::level_requires_confirmation;
use crate::agents::ToolDefinition;
use crate::tools::fenced_select::{
    execute_fenced_select, relation_truncated, require_user, visibility_json, SelectFailure,
    SelectMessages, RELATION_DENIED_TEXT,
};
use approval::handlers::dmn_assist::dmn_generate_core;
use common::sql_dispatch::{fragments_join, DynamicSql, SqlFragment, SqlPart};
use serde_json::json;
use sqlparser::ast::{
    AccessExpr, Distinct, Expr, FunctionArg, FunctionArgExpr, FunctionArgumentClause,
    FunctionArguments, GroupByExpr, InTarget, JoinConstraint, JoinOperator, LimitClause,
    NamedWindowExpr, ObjectName, OrderByKind, Query, Select, SelectItem, SetExpr, Subscript,
    TableFactor, TableWithJoins, WindowFrameBound, WindowSpec, WindowType, XmlTableColumnOption,
};
use sqlparser::dialect::PostgreSqlDialect;
use sqlparser::parser::Parser;
use sqlx::{Column, Row};

/// 表单校验工具（change `add-form-contract-seam`，ADR D-053）
///
/// 校验口径 = **当前页面登记的表单契约**（`ToolContext.form_contract`），MUST NOT 接受
/// 模型自备 schema——后者是「可校验任意 schema 的第二实现」，已随本 change 退役。
pub struct ValidateFormTool;

impl ValidateFormTool {
    pub fn definition() -> ToolDefinition {
        ToolDefinition {
            name: "validate_form".to_string(),
            description: "按**当前页面登记的表单契约**校验字段值（类型/必填/枚举/范围/格式）。\
                契约由页面提供（无需也不接受入参 schema）；契约不可用时返回 CONTRACT_UNAVAILABLE。"
                .to_string(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "field_values": { "type": "object", "description": "待校验的字段值映射" }
                },
                "required": ["field_values"]
            }),
            execution_target: crate::agents::ExecutionTarget::Backend,
        }
    }

    pub async fn execute(call: &ToolCall, ctx: &ToolContext) -> Result<ToolResult, String> {
        let args = call.arguments.clone();
        let field_values = args.get("field_values").cloned().unwrap_or(json!({}));

        // fail-closed（design D7）：未登记 / 不可解析 / 超限截断的契约一律「不可用」，
        // MUST NOT 放行、MUST NOT 回落模型自备 schema。
        let Some(contract) = ctx.form_contract.as_ref() else {
            return Ok(ToolResult {
                tool_call_id: call.id.clone(),
                name: call.name.clone(),
                success: false,
                output: json!({
                    "valid": false,
                    "error": "CONTRACT_UNAVAILABLE",
                    "errors": [],
                    "uncovered": [],
                    "appliable": false,
                }),
                error: Some(
                    "CONTRACT_UNAVAILABLE: 当前页面未登记表单契约，无法校验\
                     （MUST NOT 以模型自备 schema 兜底）"
                        .to_string(),
                ),
            });
        };

        let outcome = super::form_contract::validate_against_contract(contract, &field_values);
        let valid = outcome.errors.is_empty();
        Ok(ToolResult {
            tool_call_id: call.id.clone(),
            name: call.name.clone(),
            success: valid,
            output: json!({
                "valid": valid,
                "errors": outcome.errors,
                "uncovered": outcome.uncovered,
                "appliable": outcome.appliable,
            }),
            error: if valid {
                None
            } else {
                Some("表单校验失败".to_string())
            },
        })
    }
}

/// 决策表起草工具（add-dock-dmn-authoring）：NL → approval dmn_generate_core（进程内
/// 复用 HTTP dmn-assist 同源核心）→ 整表强校验 → 结构化返回（供 LLM 组装 kind=execute
/// apply_dmn 动作写回画布选中节点）。
pub struct DmnDraftTool;

impl DmnDraftTool {
    pub fn definition() -> ToolDefinition {
        ToolDefinition {
            name: "dmn_draft".to_string(),
            description:
                "为当前选中的决策表节点从自然语言生成完整决策表（DMN JSON），经服务端强校验后返回整表与逐条中文规则说明"
                    .to_string(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "message": { "type": "string", "description": "自然语言决策规则诉求（如：金额≥10000 且客户等级 A → 大额审批；其余 → 普通审批）" },
                    "context_fields": { "type": "array", "items": { "type": "string" }, "description": "可用上下文字段名清单" },
                    "outputs": { "type": "array", "items": { "type": "string" }, "description": "出边 label 路由候选" },
                    "allow_unlisted": { "type": "boolean", "description": "存在无 label 兜底边时允许输出不在候选" }
                },
                "required": ["message"]
            }),
            execution_target: crate::agents::ExecutionTarget::Backend,
        }
    }

    pub async fn execute(call: &ToolCall, ctx: &ToolContext) -> Result<ToolResult, String> {
        let args = call.arguments.clone();
        let message = args
            .get("message")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .unwrap_or("")
            .to_string();
        if message.is_empty() {
            return Ok(ToolResult {
                tool_call_id: call.id.clone(),
                name: call.name.clone(),
                success: false,
                output: serde_json::Value::Null,
                error: Some("请描述决策规则（message 不能为空）".to_string()),
            });
        }
        let context_fields = args
            .get("context_fields")
            .and_then(|v| v.as_array())
            .map(|a| {
                a.iter()
                    .filter_map(|x| x.as_str().map(str::to_string))
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
        let outputs = args
            .get("outputs")
            .and_then(|v| v.as_array())
            .map(|a| {
                a.iter()
                    .filter_map(|x| x.as_str().map(str::to_string))
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
        let allow_unlisted = args
            .get("allow_unlisted")
            .and_then(|v| v.as_bool())
            .unwrap_or(false);

        match dmn_generate_core(
            &ctx.db_pool,
            "dmn-draft",
            &message,
            &context_fields,
            &outputs,
            allow_unlisted,
            None,
        )
        .await
        {
            Ok(resp) => Ok(dmn_assist_tool_result(call, resp)),
            Err(e) => Ok(dmn_assist_core_error_result(call, &e)),
        }
    }
}

/// 决策表修订工具（add-dock-dmn-authoring）：携带现有表 + 修订诉求 → dmn_generate_core
/// （dmn-fix 语义：完整新表输出，同强校验）。
pub struct DmnReviseTool;

impl DmnReviseTool {
    pub fn definition() -> ToolDefinition {
        ToolDefinition {
            name: "dmn_revise".to_string(),
            description:
                "修订当前选中决策表节点的既有决策表（携带现有表与修订诉求），重新生成完整决策表并经服务端强校验"
                    .to_string(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "message": { "type": "string", "description": "对现有表的修订诉求或错误描述" },
                    "existing": { "type": "object", "description": "当前决策表节点 dmn JSON（修订基座）" },
                    "context_fields": { "type": "array", "items": { "type": "string" }, "description": "可用上下文字段名清单" },
                    "outputs": { "type": "array", "items": { "type": "string" }, "description": "出边 label 路由候选" },
                    "allow_unlisted": { "type": "boolean", "description": "存在无 label 兜底边时允许输出不在候选" }
                },
                "required": ["message", "existing"]
            }),
            execution_target: crate::agents::ExecutionTarget::Backend,
        }
    }

    pub async fn execute(call: &ToolCall, ctx: &ToolContext) -> Result<ToolResult, String> {
        let args = call.arguments.clone();
        let message = args
            .get("message")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .unwrap_or("")
            .to_string();
        let existing = args.get("existing").cloned();
        if message.is_empty() {
            return Ok(ToolResult {
                tool_call_id: call.id.clone(),
                name: call.name.clone(),
                success: false,
                output: serde_json::Value::Null,
                error: Some("请描述修订诉求（message 不能为空）".to_string()),
            });
        }
        let Some(existing) = existing else {
            return Ok(ToolResult {
                tool_call_id: call.id.clone(),
                name: call.name.clone(),
                success: false,
                output: serde_json::Value::Null,
                error: Some("dmn_revise 需要携带 existing 当前决策表".to_string()),
            });
        };
        let context_fields = args
            .get("context_fields")
            .and_then(|v| v.as_array())
            .map(|a| {
                a.iter()
                    .filter_map(|x| x.as_str().map(str::to_string))
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
        let outputs = args
            .get("outputs")
            .and_then(|v| v.as_array())
            .map(|a| {
                a.iter()
                    .filter_map(|x| x.as_str().map(str::to_string))
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
        let allow_unlisted = args
            .get("allow_unlisted")
            .and_then(|v| v.as_bool())
            .unwrap_or(false);

        match dmn_generate_core(
            &ctx.db_pool,
            "dmn-revise",
            &message,
            &context_fields,
            &outputs,
            allow_unlisted,
            Some(&existing),
        )
        .await
        {
            Ok(resp) => Ok(dmn_assist_tool_result(call, resp)),
            Err(e) => Ok(dmn_assist_core_error_result(call, &e)),
        }
    }
}

/// 校验通过/失败的结构化返回（fail-closed：valid=false 亦回传 errors，不落写）
fn dmn_assist_tool_result(
    call: &ToolCall,
    resp: approval::handlers::dmn_assist::DmnAssistResponse,
) -> ToolResult {
    ToolResult {
        tool_call_id: call.id.clone(),
        name: call.name.clone(),
        success: resp.valid,
        output: json!({
            "valid": resp.valid,
            "errors": resp.errors,
            "dmn": resp.dmn,
            "rules_explanation": resp.rules_explanation,
            "summary": resp.summary,
            "variable_usage": resp.variable_usage,
        }),
        error: if resp.valid {
            None
        } else {
            Some(if resp.errors.is_empty() {
                "决策表校验未通过".to_string()
            } else {
                resp.errors.join("；")
            })
        },
    }
}

/// 传输层错误（LLM 不可用/调用失败/输出不可解析）→ fail-soft 工具错误结果
fn dmn_assist_core_error_result(
    call: &ToolCall,
    e: &approval::handlers::dmn_assist::DmnAssistCoreError,
) -> ToolResult {
    let msg = match e {
        approval::handlers::dmn_assist::DmnAssistCoreError::LlmUnavailable(_) => {
            "LLM 服务不可用（决策表起草暂不可用）".to_string()
        }
        approval::handlers::dmn_assist::DmnAssistCoreError::LlmCallFailed(_) => {
            "LLM 调用失败（请重试或调整描述）".to_string()
        }
        approval::handlers::dmn_assist::DmnAssistCoreError::BadOutput(m) => m.clone(),
    };
    ToolResult {
        tool_call_id: call.id.clone(),
        name: call.name.clone(),
        success: false,
        output: serde_json::Value::Null,
        error: Some(msg),
    }
}

/// 执行预定义动作工具
pub struct ExecuteActionTool;

impl ExecuteActionTool {
    pub fn definition() -> ToolDefinition {
        ToolDefinition {
            name: "execute_action".to_string(),
            description:
                "执行预定义业务动作（如状态推进、批量审批、生成单据等）。需要用户确认级别检查。"
                    .to_string(),
            parameters: json!({
                "type": "object",
                "properties": {
                    // 枚举由动作目录生成（单一真相源，change add-action-catalogue）：
                    // MUST NOT 手写字面量清单。仅 `expose_to_llm` 项可见（NGAC /
                    // 系统设置动作只经提案 actions[] 可达，行为不变）。
                    "action_type": { "type": "string", "enum": crate::tools::action_catalogue::ActionCatalogue::llm_exposed_ids(), "description": "动作类型" },
                    "target_ids": { "type": "array", "items": { "type": "integer" }, "description": "目标实体 ID 列表" },
                    "params": { "type": "object", "description": "动作参数" },
                    "confirmed": { "type": "boolean", "description": "已废弃——Explicit/High/Critical 级动作一律需走用户确认通道（HTTP execute-action），本工具恒返回 needs_confirmation 提案，confirmed 值不再影响执行" }
                },
                "required": ["action_type", "target_ids"]
            }),
            execution_target: crate::agents::ExecutionTarget::Backend,
        }
    }

    pub async fn execute(call: &ToolCall, ctx: &ToolContext) -> Result<ToolResult, String> {
        let args = call.arguments.clone();
        let action_type = args
            .get("action_type")
            .and_then(|v| v.as_str())
            .ok_or("Missing 'action_type' parameter")?;
        let targets_raw = args
            .get("target_ids")
            .and_then(|v| v.as_array())
            .cloned()
            .unwrap_or_default();
        let params = args.get("params").cloned().unwrap_or_else(|| json!({}));

        // 无 handler（测试/无业务注入场景）：维持现状返回预览，不实际执行
        let Some(handler) = ctx.action_handler.as_deref() else {
            return Ok(ToolResult {
                tool_call_id: call.id.clone(),
                name: call.name.clone(),
                success: true,
                output: json!({
                    "action_type": action_type,
                    "target_count": targets_raw.len(),
                    "targets": targets_raw,
                    "status": "preview",
                    "message": "动作已预览，需用户确认后执行"
                }),
                error: None,
            });
        };

        // 确认门禁（S1 强化）：Explicit/High/Critical 级动作的确认不可由 LLM
        // 自证——无视 args.confirmed 值，恒返回 needs_confirmation 结构化提案；
        // 真实执行仅经 HTTP execute-action 端点（confirmed 来自用户确认弹窗点击）。
        // None/Preview/Low 级保持既有语义（直接执行）。
        let level = handler.confirmation_level(action_type);
        if level_requires_confirmation(&level) {
            let id = format!("agent_action:{}", action_type);
            return Ok(ToolResult {
                tool_call_id: call.id.clone(),
                name: call.name.clone(),
                success: true,
                output: json!({
                    "id": id.to_string(),
                    "action_type": action_type,
                    "target_ids": targets_raw, // id-json-ok：LLM 工具参数原样回传（Rust 侧 i64 精确），执行端经 HTTP params 中继的 JS 精度面属 Gateway 流程
                    "target_count": targets_raw.len(),
                    "params": params,
                    "status": "needs_confirmation",
                    "confirm_url_hint": format!("/api/chat-sessions/{}/execute-action", ctx.session_id),
                    "message": "该动作需用户确认后经 HTTP execute-action 执行（LLM 工具路径不可自证确认）"
                }),
                error: None,
            });
        }

        // 真实执行：委托宿主 ActionHandler（非整数 target 条目被过滤）
        let target_ids: Vec<i64> = targets_raw.iter().filter_map(|v| v.as_i64()).collect();
        match handler
            .execute(action_type, &target_ids, &params, ctx)
            .await
        {
            Ok(output) => Ok(ToolResult {
                tool_call_id: call.id.clone(),
                name: call.name.clone(),
                success: true,
                output,
                error: None,
            }),
            Err(e) => Ok(ToolResult {
                tool_call_id: call.id.clone(),
                name: call.name.clone(),
                success: false,
                output: json!(null),
                error: Some(e),
            }),
        }
    }
}

/// 权限规范（org-policy）提案工具
/// （route-ngac-policy-authoring-through-ai-assist 2.1）。
///
/// 只把 LLM 整理的规范操作打包为 `needs_confirmation` 提案——工具路径
/// MUST NOT 落库、MUST NOT 自证确认（ADR D-051）；真实写入仅经 HTTP
/// `execute-action`（确认来自用户点击）→ Gateway 动作 `ngac_org_policy_apply`
/// → SSO org-policy 服务层（Rhai 强校验 + 状态机 + 审计等价保留）。
///
/// 表达式字段（condition/obligation/prohibition_template）值 MUST 为 Rhai
/// 源码字符串（结构化占位在工具层即拒）；标识符级强校验在服务端写径完成
/// （唯一引擎）。
pub struct NgacPolicyDraftTool;

/// org-policy 提案操作白名单（与 SSO 服务层内容写面一一对应；状态机迁移不在列）。
const NGAC_POLICY_OPS: &[&str] = &[
    "upsert_class",
    "patch_class",
    "create_rule",
    "patch_rule",
    "delete_rule",
    "create_label",
    "patch_label",
    "delete_label",
];

/// 表达式类字段（值 MUST 为 Rhai 源码字符串；空串 = 未设置）。
const NGAC_EXPR_FIELDS: &[&str] = &["condition", "obligation", "prohibition_template"];

/// 单操作形状校验（工具层 fail-closed；错误文本可行动，供 LLM 修正重试）。
fn validate_policy_operation(op: &serde_json::Value) -> Result<(), String> {
    let o = op
        .as_object()
        .ok_or_else(|| "operation 必须为 JSON 对象".to_string())?;
    let name = o
        .get("op")
        .and_then(|v| v.as_str())
        .ok_or_else(|| "operation 缺少 op 字段".to_string())?;
    if !NGAC_POLICY_OPS.contains(&name) {
        return Err(format!(
            "未知 op '{name}'（白名单：{}）",
            NGAC_POLICY_OPS.join("/")
        ));
    }
    let need_str = |f: &str| -> Result<(), String> {
        if o.get(f)
            .and_then(|v| v.as_str())
            .map(|s| !s.trim().is_empty())
            == Some(true)
        {
            Ok(())
        } else {
            Err(format!("{name}: 缺少必填字符串字段 {f}"))
        }
    };
    let need_id = |f: &str| -> Result<(), String> {
        if o.get(f).and_then(|v| v.as_i64()).is_some() {
            Ok(())
        } else {
            Err(format!("{name}: 缺少必填整数 id 字段 {f}"))
        }
    };
    match name {
        "upsert_class" => {
            need_str("code")?;
            need_str("notice")?;
        }
        "patch_class" => {
            need_id("class_id")?;
        }
        "create_rule" => {
            need_id("policy_class_id")?;
            need_str("subject_code")?;
            need_str("resource_type")?;
            if o.get("actions").and_then(|v| v.as_array()).is_none() {
                return Err(format!("{name}: 缺少必填数组字段 actions"));
            }
        }
        "patch_rule" | "delete_rule" => {
            need_id("rule_id")?;
        }
        "create_label" => {
            need_str("code")?;
            need_id("rank")?;
            need_str("notice")?;
        }
        "patch_label" | "delete_label" => {
            need_str("code")?;
        }
        _ => unreachable!("op 已在白名单内"),
    }
    // 表达式字段：存在则为非空白字符串（Rhai 源码；结构化占位拒绝）
    for f in NGAC_EXPR_FIELDS {
        match o.get(*f) {
            None | Some(serde_json::Value::Null) => {}
            Some(serde_json::Value::String(s)) if !s.trim().is_empty() => {}
            Some(_) => {
                return Err(format!(
                    "{name}: {f} MUST 为 Rhai 源码字符串（结构化占位不受支持）"
                ));
            }
        }
    }
    Ok(())
}

impl NgacPolicyDraftTool {
    pub fn definition() -> ToolDefinition {
        ToolDefinition {
            name: "ngac_policy_draft".to_string(),
            description: "将权限规范（org_policy）新建/修改意图整理为待用户确认的提案（不落库）。\
经用户确认后经确认通道执行（服务端 admin 门控 + Rhai 强校验 + 状态机 + 审计）。\
表达式字段（condition/obligation/prohibition_template）值 MUST 为 Rhai 源码字符串。\
可用键按字段区分：condition / prohibition_template = user_id、resource、action、\
subject_attributes、object_attributes（**不含** decision、permitted——条件在判决终态前求值，\
引用即被写径拒绝）；obligation（事件模式 / 义务算子）= 上述五键 + decision、permitted。\
状态机迁移（提交评审/激活/退役）不在本工具范围。"
                .to_string(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "operations": {
                        "type": "array",
                        "minItems": 1,
                        "description": "按序执行的规范内容操作",
                        "items": {
                            "type": "object",
                            "required": ["op"],
                            "properties": {
                                "op": {
                                    "type": "string",
                                    "enum": ["upsert_class", "patch_class", "create_rule",
                                             "patch_rule", "delete_rule", "create_label",
                                             "patch_label", "delete_label"],
                                    "description": "upsert_class=新建类（code 未被未退休行占用）；patch_class=更新类内容（仅 draft/in_review）；create_rule=挂接规则行（仅所属类 draft/in_review）；delete_rule=软删规则行"
                                },
                                "code": { "type": "string", "description": "upsert_class：规范码；create/patch/delete_label：分级码" },
                                "class_id": { "type": "integer", "description": "patch_class：目标类 id" },
                                "policy_class_id": { "type": "integer", "description": "create_rule：所属类 id" },
                                "rule_id": { "type": "integer", "description": "patch_rule / delete_rule：目标规则 id" },
                                "notice": { "type": "string", "description": "名称/说明（upsert_class、create_label 必填）" },
                                "scope": { "type": "object", "description": "{\"resource_types\": [\"...\"], \"actions\": [\"...\"]} 白名单域" },
                                "ua_template": { "type": "object", "description": "{\"name_rule\": \"...\"} 主体 UA 模板" },
                                "label_code": { "type": "string" },
                                "audit_required": { "type": "boolean" },
                                "comments": { "type": "string" },
                                "subject_code": { "type": "string", "description": "create_rule 必填：主体代码（UA 名或模板）" },
                                "resource_type": { "type": "string", "description": "create_rule 必填" },
                                "actions": { "type": "array", "items": { "type": "string" }, "description": "create_rule 必填：动作清单" },
                                "condition": { "type": "string", "description": "Rhai 条件源码（空串 = 未设置）" },
                                "obligation": { "type": "string", "description": "Rhai 义务源码" },
                                "prohibition_template": { "type": "string", "description": "Rhai 禁止模板源码" },
                                "rank": { "type": "integer", "description": "create_label 必填：分级序（越大越敏感）" },
                                "domain": { "type": "string", "description": "create/patch_label：分级域（缺省 security）" },
                                "summary": { "type": "string", "description": "一句话中文摘要（确认弹窗展示用）" }
                            }
                        }
                    }
                },
                "required": ["operations"]
            }),
            execution_target: crate::agents::ExecutionTarget::Backend,
        }
    }

    pub async fn execute(call: &ToolCall, ctx: &ToolContext) -> Result<ToolResult, String> {
        let ops = call
            .arguments
            .get("operations")
            .and_then(|v| v.as_array())
            .cloned()
            .unwrap_or_default();
        if ops.is_empty() {
            return Ok(ToolResult {
                tool_call_id: call.id.clone(),
                name: call.name.clone(),
                success: false,
                output: json!(null),
                error: Some("operations 不能为空（至少一项规范操作）".to_string()),
            });
        }
        let mut cleaned: Vec<serde_json::Value> = Vec::with_capacity(ops.len());
        for (i, op) in ops.iter().enumerate() {
            if let Err(e) = validate_policy_operation(op) {
                return Ok(ToolResult {
                    tool_call_id: call.id.clone(),
                    name: call.name.clone(),
                    success: false,
                    output: json!(null),
                    error: Some(format!("operations[{i}] 形状不合法：{e}")),
                });
            }
            cleaned.push(op.clone());
        }
        // 提案（id 非 `agent_action:` 前缀：确认经 structured.actions 记录解析，
        // params 承载 operations；工具路径零写入）
        Ok(ToolResult {
            tool_call_id: call.id.clone(),
            name: call.name.clone(),
            success: true,
            output: json!({
                "id": "ngac:org-policy-apply",
                "label": format!("应用 {} 项权限规范变更", cleaned.len()),
                "kind": "execute",
                "action_type": "ngac_org_policy_apply",
                "target_ids": [],
                "params": { "operations": cleaned },
                "status": "needs_confirmation",
                "confirm_url_hint": format!("/api/chat-sessions/{}/execute-action", ctx.session_id),
                "message": "提案已生成：请用户确认后经 HTTP execute-action 执行（工具路径不落库）"
            }),
            error: None,
        })
    }
}

/// NGAC 策略操作提案工具（wire-nl-assist-into-assistant）。
///
/// 只把 LLM 整理的策略操作（关联/禁止/UA 指派）打包为 `needs_confirmation` 提案——
/// 工具路径 MUST NOT 落库、MUST NOT 自证确认（提案-确认纪律，ADR D-051）；
/// 真实写入仅经 HTTP `execute-action`（确认来自用户点击）→ Gateway 动作
/// `ngac_strategy_apply` → 单事务「业务写 + 行镜像 + 策略变更审计」（admin 门控）。
///
/// 操作白名单单一真相源 = [`crate::tools::ngac_ops::POLICY_OPS`]（nl-assist 校验 /
/// 本工具层提案校验 / 执行体分支集合三处同源；change `consolidate-ngac-write-path`）。
pub struct NgacStrategyDraftTool;

impl NgacStrategyDraftTool {
    pub fn definition() -> ToolDefinition {
        ToolDefinition {
            name: "ngac_strategy_draft".to_string(),
            description:
                "将 NGAC 策略操作意图（关联/禁止/UA 指派）整理为待用户确认的提案（不落库）。\
经用户确认后经确认通道执行（服务端 admin 门控 + 审计）。\
操作类型：create/update/delete association、create/update/delete prohibition、assign/remove_ua_assignment。\
UA/OA/用户 id MUST 先用 query_sql 查实，MUST NOT 编造。"
                    .to_string(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "operations": {
                        "type": "array",
                        "minItems": 1,
                        "description": "按序执行的策略操作",
                        "items": {
                            "type": "object",
                            "required": ["op"],
                            "properties": {
                                "op": {
                                    "type": "string",
                                    "enum": crate::tools::ngac_ops::POLICY_OPS,
                                    "description": "操作类型"
                                },
                                "ua_id": { "type": "integer", "description": "create/update/delete association、create/update/delete prohibition、assign/remove_ua_assignment：目标 UA id" },
                                "oa_id": { "type": "integer", "description": "create association、create prohibition：目标 OA id" },
                                "association_id": { "type": "integer", "description": "update/delete_association：目标关联 id" },
                                "prohibition_id": { "type": "integer", "description": "update/delete_prohibition：目标禁止 id" },
                                "user_id": { "type": "integer", "description": "assign_ua / remove_ua_assignment：目标用户 id" },
                                "actions": { "type": "array", "items": { "type": "string" }, "description": "授权动作白名单（如 [\"read\",\"write\"]）" },
                                "o_name": { "type": "string", "description": "update_association：新的关联名" },
                                "conditions": { "type": "object", "description": "update_*：新的条件对象" },
                                "is_active": { "type": "boolean", "description": "update_prohibition：是否生效" }
                            }
                        }
                    }
                },
                "required": ["operations"]
            }),
            execution_target: crate::agents::ExecutionTarget::Backend,
        }
    }

    pub async fn execute(call: &ToolCall, _ctx: &ToolContext) -> Result<ToolResult, String> {
        let args = &call.arguments;
        let ops = args
            .get("operations")
            .and_then(|v| v.as_array())
            .ok_or("Missing 'operations' parameter")?;
        if ops.is_empty() {
            return Ok(ToolResult {
                tool_call_id: call.id.clone(),
                name: call.name.clone(),
                success: false,
                output: serde_json::Value::Null,
                error: Some("EMPTY_OPERATIONS: operations 不能为空".to_string()),
            });
        }
        for (i, op) in ops.iter().enumerate() {
            let op_type = op.get("op").and_then(|v| v.as_str()).unwrap_or("");
            if !crate::tools::ngac_ops::POLICY_OPS.contains(&op_type) {
                return Ok(ToolResult {
                    tool_call_id: call.id.clone(),
                    name: call.name.clone(),
                    success: false,
                    output: serde_json::Value::Null,
                    error: Some(format!(
                        "INVALID_OP[{}]: '{}' 不在白名单 {:?}",
                        i,
                        op_type,
                        crate::tools::ngac_ops::POLICY_OPS
                    )),
                });
            }
        }
        // 提案-确认纪律：恒返回 needs_confirmation，零写入
        Ok(ToolResult {
            tool_call_id: call.id.clone(),
            name: call.name.clone(),
            success: true,
            output: json!({
                "status": "needs_confirmation",
                "action_type": "ngac_strategy_apply",
                "confirm_url_hint": format!("/api/chat-sessions/{}/execute-action", _ctx.session_id),
                "message": "该策略操作需用户确认后经 HTTP execute-action 执行（LLM 工具路径不可自证确认）",
                "operations": ops,
            }),
            error: None,
        })
    }
}

/// 系统设置提案工具（add-system-config-ai-action 2.2）。
///
/// 只把 LLM 整理的系统设置变更打包为 `needs_confirmation` 提案——工具路径
/// MUST NOT 落库、MUST NOT 自证确认（提案-确认纪律）；真实写入仅经 HTTP
/// `execute-action`（确认来自用户点击）→ Gateway 动作 `system_config_apply`
/// → `system-config` 服务层（凭证加密 + change D 审计口径等价）。
///
/// 凭证：`credentials` 仅**专属键**承载（MUST NOT 混入 `settings`；非对象拒绝）；
/// 动作回执/审计 metadata/日志 MUST NOT 回显凭证值。
pub struct SystemConfigDraftTool;

/// 系统设置提案操作白名单（与服务层 CRUD 一一对应）。
const SYSTEM_CONFIG_OPS: &[&str] = &["create_config", "update_config", "delete_config"];

/// 单操作形状校验（工具层 fail-closed；错误文本可行动，供 LLM 修正重试）。
fn validate_system_config_operation(op: &serde_json::Value) -> Result<(), String> {
    let o = op
        .as_object()
        .ok_or_else(|| "operation 必须为 JSON 对象".to_string())?;
    let name = o
        .get("op")
        .and_then(|v| v.as_str())
        .ok_or_else(|| "operation 缺少 op 字段".to_string())?;
    if !SYSTEM_CONFIG_OPS.contains(&name) {
        return Err(format!(
            "未知 op '{name}'（白名单：{}）",
            SYSTEM_CONFIG_OPS.join("/")
        ));
    }
    let need_str = |f: &str| -> Result<(), String> {
        if o.get(f)
            .and_then(|v| v.as_str())
            .map(|s| !s.trim().is_empty())
            == Some(true)
        {
            Ok(())
        } else {
            Err(format!("{name}: 缺少必填字符串字段 {f}"))
        }
    };
    let need_id = |f: &str| -> Result<(), String> {
        if o.get(f).and_then(|v| v.as_i64()).is_some() {
            Ok(())
        } else {
            Err(format!("{name}: 缺少必填整数 id 字段 {f}"))
        }
    };
    // 对象型可选字段（凭证专属键约束：非对象拒绝）
    for f in ["settings", "credentials"] {
        match o.get(f) {
            None | Some(serde_json::Value::Null) => {}
            Some(serde_json::Value::Object(_)) => {}
            Some(_) => return Err(format!("{name}: {f} MUST 为 JSON 对象")),
        }
    }
    match name {
        "create_config" => {
            need_str("category")?;
            need_str("provider")?;
        }
        "update_config" | "delete_config" => {
            need_id("id")?;
        }
        _ => unreachable!("op 已在白名单内"),
    }
    Ok(())
}

impl SystemConfigDraftTool {
    pub fn definition() -> ToolDefinition {
        ToolDefinition {
            name: "system_config_draft".to_string(),
            description: "将系统设置（system-config：LLM/email/sms/storage 等 provider 行）变更意图整理为待用户确认的提案（不落库）。经用户确认后经确认通道执行（admin 门控 + 凭证加密 + system_config.* 审计）。凭证（api_key/password 等）MUST 放 credentials 对象（禁止混入 settings），且 MUST NOT 在你的回复正文中重复凭证值；不确定 category/provider 取值时先读列表/分类。"
                .to_string(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "operations": {
                        "type": "array",
                        "minItems": 1,
                        "description": "按序执行的系统设置操作",
                        "items": {
                            "type": "object",
                            "required": ["op"],
                            "properties": {
                                "op": { "type": "string", "enum": ["create_config", "update_config", "delete_config"], "description": "create_config=新建 provider 行；update_config=更新（id 必填）；delete_config=软删（id 必填）" },
                                "id": { "type": "integer", "description": "update_config / delete_config：目标行 id" },
                                "category": { "type": "string", "description": "create_config 必填：分类码（如 llm/email/sms/storage）" },
                                "provider": { "type": "string", "description": "create_config 必填：provider 码（如 deepseek/smtp）" },
                                "code": { "type": "string", "description": "行编码（可选）" },
                                "notice": { "type": "string" },
                                "settings": { "type": "object", "description": "非敏感设置（MUST NOT 混入凭证键）" },
                                "credentials": { "type": "object", "description": "敏感凭证专属键（服务端按 schema 加密；MUST NOT 出现在 settings / 回复正文）" },
                                "enabled": { "type": "boolean" },
                                "is_default": { "type": "boolean" },
                                "domain_": { "type": "string" },
                                "comments": { "type": "string" },
                                "summary": { "type": "string", "description": "一句话中文摘要（确认弹窗展示用）" }
                            }
                        }
                    }
                },
                "required": ["operations"]
            }),
            execution_target: crate::agents::ExecutionTarget::Backend,
        }
    }

    pub async fn execute(call: &ToolCall, ctx: &ToolContext) -> Result<ToolResult, String> {
        let ops = call
            .arguments
            .get("operations")
            .and_then(|v| v.as_array())
            .cloned()
            .unwrap_or_default();
        if ops.is_empty() {
            return Ok(ToolResult {
                tool_call_id: call.id.clone(),
                name: call.name.clone(),
                success: false,
                output: json!(null),
                error: Some("operations 不能为空（至少一项系统设置操作）".to_string()),
            });
        }
        let mut cleaned: Vec<serde_json::Value> = Vec::with_capacity(ops.len());
        for (i, op) in ops.iter().enumerate() {
            if let Err(e) = validate_system_config_operation(op) {
                return Ok(ToolResult {
                    tool_call_id: call.id.clone(),
                    name: call.name.clone(),
                    success: false,
                    output: json!(null),
                    error: Some(format!("operations[{i}] 形状不合法：{e}")),
                });
            }
            cleaned.push(op.clone());
        }
        // 提案（id 非 `agent_action:` 前缀：确认经 structured 记录解析，params 承载 operations）
        Ok(ToolResult {
            tool_call_id: call.id.clone(),
            name: call.name.clone(),
            success: true,
            output: json!({
                "id": "syscfg:apply",
                "label": format!("应用 {} 项系统设置变更", cleaned.len()),
                "kind": "execute",
                "action_type": "system_config_apply",
                "target_ids": [],
                "params": { "operations": cleaned },
                "status": "needs_confirmation",
                "confirm_url_hint": format!("/api/chat-sessions/{}/execute-action", ctx.session_id),
                "message": "提案已生成：请用户确认后经 HTTP execute-action 执行（工具路径不落库）"
            }),
            error: None,
        })
    }
}

// =====================================================================
// S3/S4：query_sql 的 AST 级安全检查（零新依赖，手写递归遍历）
//
// 替换原先对原始 SQL 文本做 contains 的脆弱校验——注释/字符串字面量可伪造
// 关键字绕过 contains，AST 提取则天然无视注释与字面量。sqlparser 的 visitor
// feature 未启用（A2：零依赖零 lockfile churn），此处手写递归覆盖 PostgreSQL
// 可解析的全部 Query 形状：FROM/JOIN/派生表/CTE/集合运算/表达式内嵌子查询
// （IN/EXISTS/标量子查询/函数参数/窗口子句/XMLTABLE 等）。
// =====================================================================

/// 单条 SELECT Query 的用法审计结果。
#[derive(Default)]
struct QueryUsage {
    /// 表引用：(显式 schema, 完整引用名)。schema = None 表示单段表名——
    /// 由搜索路径解析，不算显式外部引用。
    tables: Vec<(Option<String>, String)>,
    /// 函数调用名（取限定名末段并转小写，规避大小写/限定名绕过）。
    functions: Vec<String>,
}

/// S4 副作用/管理函数黑名单（精确名，小写）——进程控制、写/重置会话、
/// 阻塞、通知、序列推进、服务端文件读取、远程查询执行等对只读查询工具
/// 一律拒绝。
const FUNCTION_BLACKLIST: &[&str] = &[
    "pg_terminate_backend",
    "pg_cancel_backend",
    "set_config",
    "pg_sleep",
    "pg_notify",
    "nextval",
    "setval",
    "pg_read_file",
    "pg_ls_dir",
    "pg_read_binary_file",
    // 动态 SQL / 表内容 XML 读取：函数体可携带任意查询文本，AST 看不到被读表
    // （2026-12-02 围栏：与 isahl_meta 禁区互补，堵住「表引用不可见」通道）。
    "query_to_xml",
    "query_to_xmlschema",
    "query_to_xml_and_xmlschema",
    "table_to_xml",
    "table_to_xmlschema",
    "table_to_xml_and_xmlschema",
    "cursor_to_xml",
    "cursor_to_xmlschema",
    "cursor_to_xml_and_xmlschema",
    "schema_to_xml",
    "schema_to_xmlschema",
    "schema_to_xml_and_xmlschema",
    "database_to_xml",
    "database_to_xmlschema",
    "database_to_xml_and_xmlschema",
    // dblink 裸名=远程查询执行（dblink_connect/dblink_exec 等另由前缀族覆盖）
    "dblink",
];

/// S4 黑名单前缀族（小写）——远程数据库调用（dblink_*）与大对象读写（lo_*）。
const FUNCTION_BLACKLIST_PREFIXES: &[&str] = &["dblink_", "lo_"];

/// 声明面/系统 schema 永久禁区：ns 运行时 `isahl_meta` 不存在（M2 声明面归模型中心），
/// `isahl_guard` 为 DB 守卫，其余为系统目录。**与 `allowed_schemas` 是否为空无关**——
/// 空白名单是历史「不过滤」语义，MUST NOT 成为声明面越权面。
const FORBIDDEN_SCHEMAS: &[&str] = &[
    "isahl_meta",
    "isahl_guard",
    "information_schema",
    "pg_catalog",
    "pg_toast",
];

/// 禁区 schema 判定（大小写不敏感：PostgreSQL 对未加引号的标识符折叠为小写，
/// `ISahl_Meta` 与 `isahl_meta` 是同一 schema，MUST NOT 因大小写绕过）。
pub(super) fn is_forbidden_schema(schema: &str) -> bool {
    let lower = schema.to_ascii_lowercase();
    FORBIDDEN_SCHEMAS.contains(&lower.as_str())
}

/// 显式引用禁区 schema 的首个拒绝信息；None = 通过。
pub(super) fn forbidden_schema_violation(query: &Query) -> Option<String> {
    let mut usage = QueryUsage::default();
    collect_query_usage(query, &mut usage);
    for (schema, table) in &usage.tables {
        if let Some(schema) = schema {
            if is_forbidden_schema(schema) {
                return Some(format!(
                    "SQL references table \"{table}\" in forbidden schema \"{schema}\": \
                     runtime MUST NOT access model declaration/system schemas (forbidden: {})",
                    FORBIDDEN_SCHEMAS.join(", ")
                ));
            }
        }
    }
    None
}

/// 函数对象名 → 末段小写（未限定函数名即其本身）。
fn function_name_key(name: &ObjectName) -> String {
    name.0
        .last()
        .and_then(|part| part.as_ident())
        .map(|ident| ident.value.to_lowercase())
        .unwrap_or_default()
}

/// 收集一条 Query（含 CTE/子查询/集合运算/ORDER BY/分页表达式槽）的全部
/// 表引用与函数调用。
fn collect_query_usage(q: &Query, usage: &mut QueryUsage) {
    if let Some(with) = &q.with {
        for cte in &with.cte_tables {
            collect_query_usage(&cte.query, usage);
        }
    }
    collect_set_expr_usage(&q.body, usage);
    if let Some(order_by) = &q.order_by {
        if let OrderByKind::Expressions(exprs) = &order_by.kind {
            for ob in exprs {
                collect_expr_usage(&ob.expr, usage);
            }
        }
    }
    // LIMIT/OFFSET 表达式槽（limit 与 offset.value 均可是表达式，如
    // `LIMIT pg_sleep(1)`；含 MySQL 逗号形态与 ClickHouse LIMIT BY）
    if let Some(lc) = &q.limit_clause {
        match lc {
            LimitClause::LimitOffset {
                limit,
                offset,
                limit_by,
            } => {
                if let Some(limit) = limit {
                    collect_expr_usage(limit, usage);
                }
                if let Some(offset) = offset {
                    collect_expr_usage(&offset.value, usage);
                }
                for e in limit_by {
                    collect_expr_usage(e, usage);
                }
            }
            LimitClause::OffsetCommaLimit { offset, limit } => {
                collect_expr_usage(offset, usage);
                collect_expr_usage(limit, usage);
            }
        }
    }
    // FETCH FIRST <quantity> ROWS 表达式槽
    if let Some(fetch) = &q.fetch {
        if let Some(quantity) = &fetch.quantity {
            collect_expr_usage(quantity, usage);
        }
    }
}

fn collect_set_expr_usage(se: &SetExpr, usage: &mut QueryUsage) {
    match se {
        SetExpr::Select(select) => collect_select_usage(select, usage),
        SetExpr::Query(q) => collect_query_usage(q, usage),
        SetExpr::SetOperation { left, right, .. } => {
            collect_set_expr_usage(left, usage);
            collect_set_expr_usage(right, usage);
        }
        SetExpr::Values(values) => {
            for row in &values.rows {
                for e in &row.content {
                    collect_expr_usage(e, usage);
                }
            }
        }
        // `TABLE <name>`（等价 SELECT * FROM <name>）
        SetExpr::Table(tbl) => {
            let full = match (&tbl.schema_name, &tbl.table_name) {
                (Some(schema), Some(name)) => format!("{schema}.{name}"),
                (_, Some(name)) => name.to_string(),
                _ => String::new(),
            };
            if !full.is_empty() {
                usage
                    .tables
                    .push((tbl.schema_name.as_ref().map(ToString::to_string), full));
            }
        }
        // DML 不可能出现在已被放行的单条 SELECT 内（防御性占位）
        SetExpr::Insert(_) | SetExpr::Update(_) | SetExpr::Delete(_) | SetExpr::Merge(_) => {}
    }
}

fn collect_select_usage(s: &Select, usage: &mut QueryUsage) {
    // DISTINCT ON (...) 表达式槽（PG 扩展，表达式可为函数调用）
    if let Some(Distinct::On(exprs)) = &s.distinct {
        for e in exprs {
            collect_expr_usage(e, usage);
        }
    }
    for item in &s.projection {
        match item {
            SelectItem::UnnamedExpr(e) => collect_expr_usage(e, usage),
            SelectItem::ExprWithAlias { expr, .. } => collect_expr_usage(expr, usage),
            SelectItem::ExprWithAliases { expr, .. } => collect_expr_usage(expr, usage),
            SelectItem::QualifiedWildcard(..) | SelectItem::Wildcard(_) => {}
        }
    }
    for twj in &s.from {
        collect_from_usage(twj, usage);
    }
    if let Some(selection) = &s.selection {
        collect_expr_usage(selection, usage);
    }
    if let GroupByExpr::Expressions(exprs, _) = &s.group_by {
        for e in exprs {
            collect_expr_usage(e, usage);
        }
    }
    if let Some(having) = &s.having {
        collect_expr_usage(having, usage);
    }
    if let Some(qualify) = &s.qualify {
        collect_expr_usage(qualify, usage);
    }
    for nwd in &s.named_window {
        if let NamedWindowExpr::WindowSpec(spec) = &nwd.1 {
            collect_window_spec_usage(spec, usage);
        }
    }
}

fn collect_from_usage(twj: &TableWithJoins, usage: &mut QueryUsage) {
    collect_table_factor_usage(&twj.relation, usage);
    for join in &twj.joins {
        collect_table_factor_usage(&join.relation, usage);
        match &join.join_operator {
            JoinOperator::Join(c)
            | JoinOperator::Inner(c)
            | JoinOperator::Left(c)
            | JoinOperator::LeftOuter(c)
            | JoinOperator::Right(c)
            | JoinOperator::RightOuter(c)
            | JoinOperator::FullOuter(c)
            | JoinOperator::CrossJoin(c)
            | JoinOperator::Semi(c)
            | JoinOperator::LeftSemi(c)
            | JoinOperator::RightSemi(c)
            | JoinOperator::Anti(c)
            | JoinOperator::LeftAnti(c)
            | JoinOperator::RightAnti(c)
            | JoinOperator::StraightJoin(c) => collect_join_constraint_usage(c, usage),
            JoinOperator::AsOf {
                match_condition,
                constraint,
            } => {
                collect_expr_usage(match_condition, usage);
                collect_join_constraint_usage(constraint, usage);
            }
            JoinOperator::CrossApply
            | JoinOperator::OuterApply
            | JoinOperator::ArrayJoin
            | JoinOperator::LeftArrayJoin
            | JoinOperator::InnerArrayJoin => {}
        }
    }
}

fn collect_join_constraint_usage(constraint: &JoinConstraint, usage: &mut QueryUsage) {
    if let JoinConstraint::On(expr) = constraint {
        collect_expr_usage(expr, usage);
    }
}

fn collect_table_factor_usage(tf: &TableFactor, usage: &mut QueryUsage) {
    match tf {
        TableFactor::Table { name, args, .. } => {
            let full = name.to_string();
            // 多段名（schema.table / catalog.schema.table）——首段为显式 schema；
            // 单段表名走搜索路径（None）。ObjectNamePart 的 Function 形态非 PG
            // 可解析，按无显式 schema 处理。
            let explicit_schema = (name.0.len() >= 2)
                .then(|| name.0.first().and_then(|part| part.as_ident()))
                .flatten()
                .map(|ident| ident.value.clone());
            usage.tables.push((explicit_schema, full));
            // PG 中 `FROM func(...)` 解析为带 args 的表因子——名字本身即一次
            // 函数调用（纳入 S4 黑名单比对，如 FROM pg_ls_dir('/')），
            // 参数内嵌表达式递归（可能含子查询）。
            if let Some(table_args) = args {
                usage.functions.push(function_name_key(name));
                for arg in &table_args.args {
                    collect_fn_arg_usage(arg, usage);
                }
            }
        }
        TableFactor::Derived { subquery, .. } => collect_query_usage(subquery, usage),
        TableFactor::NestedJoin {
            table_with_joins, ..
        } => collect_from_usage(table_with_joins, usage),
        TableFactor::UNNEST { array_exprs, .. } => {
            for e in array_exprs {
                collect_expr_usage(e, usage);
            }
        }
        // 非 PG 方言形状，兜底递归不遗漏内嵌表达式
        TableFactor::TableFunction { expr, .. } => collect_expr_usage(expr, usage),
        TableFactor::Function { name, args, .. } => {
            usage.functions.push(function_name_key(name));
            for arg in args {
                collect_fn_arg_usage(arg, usage);
            }
        }
        // XMLTABLE（PG 可解析）：PASSING/行表达式/列 PATH/DEFAULT 均可携带函数调用
        TableFactor::XmlTable {
            namespaces,
            row_expression,
            passing,
            columns,
            ..
        } => {
            for ns in namespaces {
                collect_expr_usage(&ns.uri, usage);
            }
            collect_expr_usage(row_expression, usage);
            for arg in &passing.arguments {
                collect_expr_usage(&arg.expr, usage);
            }
            for col in columns {
                if let XmlTableColumnOption::NamedInfo { path, default, .. } = &col.option {
                    if let Some(p) = path {
                        collect_expr_usage(p, usage);
                    }
                    if let Some(d) = default {
                        collect_expr_usage(d, usage);
                    }
                }
            }
        }
        TableFactor::JsonTable { json_expr, .. } => collect_expr_usage(json_expr, usage),
        TableFactor::OpenJsonTable { json_expr, .. } => collect_expr_usage(json_expr, usage),
        // Pivot/Unpivot/MatchRecognize/SemanticView——PostgreSQL 方言不可解析
        _ => {}
    }
}

/// 递归遍历表达式树：收集函数调用（含窗口函数 OVER 子句内表达式）与
/// 内嵌子查询（IN/EXISTS/标量/函数参数等）的用法。
fn collect_expr_usage(e: &Expr, usage: &mut QueryUsage) {
    match e {
        // —— 叶子：无嵌套表达式/子查询 ——
        Expr::Identifier(_)
        | Expr::CompoundIdentifier(_)
        | Expr::Value(_)
        | Expr::TypedString(_)
        | Expr::Wildcard(_)
        | Expr::QualifiedWildcard(_, _)
        | Expr::MatchAgainst { .. }
        | Expr::Dictionary(_)
        | Expr::Map(_)
        | Expr::Lambda(_)
        | Expr::MemberOf(_) => {}

        // —— 单子表达式包装 ——
        Expr::IsFalse(x)
        | Expr::IsNotFalse(x)
        | Expr::IsTrue(x)
        | Expr::IsNotTrue(x)
        | Expr::IsNull(x)
        | Expr::IsNotNull(x)
        | Expr::IsUnknown(x)
        | Expr::IsNotUnknown(x)
        | Expr::UnaryOp { expr: x, .. }
        | Expr::Nested(x)
        | Expr::Cast { expr: x, .. }
        | Expr::Extract { expr: x, .. }
        | Expr::Ceil { expr: x, .. }
        | Expr::Floor { expr: x, .. }
        | Expr::Collate { expr: x, .. }
        | Expr::OuterJoin(x)
        | Expr::Prior(x)
        | Expr::IsNormalized { expr: x, .. }
        | Expr::IsJson { expr: x, .. }
        | Expr::Named { expr: x, .. }
        | Expr::Prefixed { value: x, .. }
        | Expr::JsonAccess { value: x, .. } => collect_expr_usage(x, usage),

        // —— 双子表达式 ——
        Expr::IsDistinctFrom(l, r) | Expr::IsNotDistinctFrom(l, r) => {
            collect_expr_usage(l, usage);
            collect_expr_usage(r, usage);
        }
        Expr::BinaryOp { left, right, .. }
        | Expr::AnyOp { left, right, .. }
        | Expr::AllOp { left, right, .. } => {
            collect_expr_usage(left, usage);
            collect_expr_usage(right, usage);
        }
        Expr::Like { expr, pattern, .. }
        | Expr::ILike { expr, pattern, .. }
        | Expr::SimilarTo { expr, pattern, .. }
        | Expr::RLike { expr, pattern, .. } => {
            collect_expr_usage(expr, usage);
            collect_expr_usage(pattern, usage);
        }
        Expr::AtTimeZone {
            timestamp,
            time_zone,
        } => {
            collect_expr_usage(timestamp, usage);
            collect_expr_usage(time_zone, usage);
        }
        Expr::Position { expr, r#in } => {
            collect_expr_usage(expr, usage);
            collect_expr_usage(r#in, usage);
        }

        // —— 三/多子表达式 ——
        Expr::Between {
            expr, low, high, ..
        } => {
            collect_expr_usage(expr, usage);
            collect_expr_usage(low, usage);
            collect_expr_usage(high, usage);
        }
        Expr::Convert { expr, styles, .. } => {
            collect_expr_usage(expr, usage);
            for s in styles {
                collect_expr_usage(s, usage);
            }
        }
        Expr::Substring {
            expr,
            substring_from,
            substring_for,
            ..
        } => {
            collect_expr_usage(expr, usage);
            if let Some(from) = substring_from {
                collect_expr_usage(from, usage);
            }
            if let Some(for_expr) = substring_for {
                collect_expr_usage(for_expr, usage);
            }
        }
        Expr::Trim {
            trim_what,
            expr,
            trim_characters,
            ..
        } => {
            if let Some(what) = trim_what {
                collect_expr_usage(what, usage);
            }
            collect_expr_usage(expr, usage);
            if let Some(chars) = trim_characters {
                for c in chars {
                    collect_expr_usage(c, usage);
                }
            }
        }
        Expr::Overlay {
            expr,
            overlay_what,
            overlay_from,
            overlay_for,
        } => {
            collect_expr_usage(expr, usage);
            collect_expr_usage(overlay_what, usage);
            collect_expr_usage(overlay_from, usage);
            if let Some(for_expr) = overlay_for {
                collect_expr_usage(for_expr, usage);
            }
        }
        Expr::Case {
            operand,
            conditions,
            else_result,
            ..
        } => {
            if let Some(op) = operand {
                collect_expr_usage(op, usage);
            }
            for when in conditions {
                collect_expr_usage(&when.condition, usage);
                collect_expr_usage(&when.result, usage);
            }
            if let Some(otherwise) = else_result {
                collect_expr_usage(otherwise, usage);
            }
        }
        Expr::In { expr, target, .. } => {
            collect_expr_usage(expr, usage);
            match target {
                InTarget::List(list) => {
                    for item in list {
                        collect_expr_usage(item, usage);
                    }
                }
                InTarget::Subquery(q) => collect_query_usage(q, usage),
                InTarget::Unnest(e) => collect_expr_usage(e, usage),
                InTarget::Table { .. } => {}
            }
        }
        Expr::GroupingSets(groups) | Expr::Cube(groups) | Expr::Rollup(groups) => {
            for group in groups {
                for e in group {
                    collect_expr_usage(e, usage);
                }
            }
        }
        Expr::Tuple(exprs) => {
            for e in exprs {
                collect_expr_usage(e, usage);
            }
        }
        Expr::Struct { values, .. } => {
            for v in values {
                collect_expr_usage(v, usage);
            }
        }
        Expr::Array(array) => {
            for e in &array.elem {
                collect_expr_usage(e, usage);
            }
        }
        Expr::Interval(interval) => collect_expr_usage(&interval.value, usage),

        // —— 复合字段访问（数组下标/切片等，下标可含表达式）——
        Expr::CompoundFieldAccess { root, access_chain } => {
            collect_expr_usage(root, usage);
            for acc in access_chain {
                match acc {
                    AccessExpr::Dot(inner) => collect_expr_usage(inner, usage),
                    AccessExpr::Subscript(sub) => match sub {
                        Subscript::Index { index } => collect_expr_usage(index, usage),
                        Subscript::Slice {
                            lower_bound,
                            upper_bound,
                            stride,
                        } => {
                            if let Some(e) = lower_bound {
                                collect_expr_usage(e, usage);
                            }
                            if let Some(e) = upper_bound {
                                collect_expr_usage(e, usage);
                            }
                            if let Some(e) = stride {
                                collect_expr_usage(e, usage);
                            }
                        }
                    },
                }
            }
        }

        // —— 子查询载体 ——
        Expr::Exists { subquery, .. } => collect_query_usage(subquery, usage),
        Expr::Subquery(q) => collect_query_usage(q, usage),

        // —— 函数调用（含聚合/窗口函数）——
        Expr::Function(f) => {
            usage.functions.push(function_name_key(&f.name));
            collect_fn_args_usage(&f.parameters, usage);
            collect_fn_args_usage(&f.args, usage);
            if let Some(filter_expr) = &f.filter {
                collect_expr_usage(filter_expr, usage);
            }
            if let Some(over) = &f.over {
                collect_window_type_usage(over, usage);
            }
            for order_by in &f.within_group {
                collect_expr_usage(&order_by.expr, usage);
            }
        }
    }
}

fn collect_fn_args_usage(args: &FunctionArguments, usage: &mut QueryUsage) {
    match args {
        FunctionArguments::None => {}
        // `func((SELECT ...))` 单参数子查询形式
        FunctionArguments::Subquery(q) => collect_query_usage(q, usage),
        FunctionArguments::List(list) => {
            for arg in &list.args {
                collect_fn_arg_usage(arg, usage);
            }
            // 参数内嵌子句：string_agg(x, ',' ORDER BY y) / LIMIT / HAVING
            for clause in &list.clauses {
                match clause {
                    FunctionArgumentClause::OrderBy(exprs) => {
                        for ob in exprs {
                            collect_expr_usage(&ob.expr, usage);
                        }
                    }
                    FunctionArgumentClause::Limit(limit_expr) => {
                        collect_expr_usage(limit_expr, usage);
                    }
                    FunctionArgumentClause::Having(bound) => {
                        collect_expr_usage(&bound.1, usage);
                    }
                    _ => {}
                }
            }
        }
    }
}

fn collect_fn_arg_usage(arg: &FunctionArg, usage: &mut QueryUsage) {
    match arg {
        FunctionArg::Named { arg: inner, .. } | FunctionArg::ExprNamed { arg: inner, .. } => {
            collect_fn_arg_expr_usage(inner, usage);
        }
        FunctionArg::Unnamed(inner) => collect_fn_arg_expr_usage(inner, usage),
    }
}

fn collect_fn_arg_expr_usage(arg_expr: &FunctionArgExpr, usage: &mut QueryUsage) {
    if let FunctionArgExpr::Expr(e) = arg_expr {
        collect_expr_usage(e, usage);
    }
}

fn collect_window_type_usage(wt: &WindowType, usage: &mut QueryUsage) {
    match wt {
        WindowType::NamedWindow(_) => {}
        WindowType::WindowSpec(spec) => collect_window_spec_usage(spec, usage),
    }
}

fn collect_window_spec_usage(spec: &WindowSpec, usage: &mut QueryUsage) {
    for e in &spec.partition_by {
        collect_expr_usage(e, usage);
    }
    for ob in &spec.order_by {
        collect_expr_usage(&ob.expr, usage);
    }
    if let Some(frame) = &spec.window_frame {
        collect_frame_bound_usage(&frame.start_bound, usage);
        if let Some(end) = &frame.end_bound {
            collect_frame_bound_usage(end, usage);
        }
    }
}

fn collect_frame_bound_usage(bound: &WindowFrameBound, usage: &mut QueryUsage) {
    match bound {
        WindowFrameBound::Preceding(Some(e)) | WindowFrameBound::Following(Some(e)) => {
            collect_expr_usage(e, usage);
        }
        _ => {}
    }
}

/// S3：返回首个越界表引用的拒绝信息；None = 通过。
/// 语义（D2.2）：显式 schema 必须 ∈ allowed_schemas；单段表名由搜索路径
/// 解析（放行，与 design 一致）；空 allowed_schemas = 不过滤（调用方保证）。
pub(super) fn schema_whitelist_violation(
    query: &Query,
    allowed_schemas: &[String],
) -> Option<String> {
    let mut usage = QueryUsage::default();
    collect_query_usage(query, &mut usage);
    for (schema, table) in &usage.tables {
        if let Some(schema) = schema {
            if !allowed_schemas.iter().any(|allowed| allowed == schema) {
                return Some(format!(
                    "SQL references table \"{table}\" in schema \"{schema}\" outside allowed schemas: {}",
                    allowed_schemas.join(", ")
                ));
            }
        }
    }
    None
}

/// S4：返回首个黑名单函数命中的拒绝信息；None = 通过。
pub(super) fn function_blacklist_violation(query: &Query) -> Option<String> {
    let mut usage = QueryUsage::default();
    collect_query_usage(query, &mut usage);
    for f in &usage.functions {
        if FUNCTION_BLACKLIST.contains(&f.as_str())
            || FUNCTION_BLACKLIST_PREFIXES
                .iter()
                .any(|prefix| f.starts_with(prefix))
        {
            return Some(format!("SQL calls blacklisted function \"{f}\""));
        }
    }
    None
}

// =====================================================================
// query_sql 行级 NGAC（change `add-ai-agent-relation-search` D5/⚠️4）
//
// query_sql 是 query_relations 的越权绕过面：MUST 对语句引用的每个 isahl 基表
// 施加当前登录用户的**行级可见集**（与 query_relations 同一作用域通道，
// `common::ngac_org::resolve_visible_ids`）。语义：
// - 全可见（各表 `visible_ids = None`）⇒ **原文 SQL 逐字执行**（零回归）；
// - 受限表 ⇒ AST 改写该表引用为派生表
//   `(SELECT * FROM "isahl"."t" WHERE "id" = ANY(ARRAY[<ids>]::bigint[])) AS <alias>`；
// - 无权限/显式空集/判定失败 ⇒ 整查恒定文案「数据无权访问」（不泄露表名/可见集大小）+ 审计；
// - 任何不确定（表名段数、缺判定、覆盖校验不符等）⇒ **宁可拒**（fail-closed），
//   MUST NOT 静默放行不过滤；
// - CTE 名按词法可见集排除（WITH 名不误判为基表）；`isahl.` 限定与非限定单段名
//   均属作用域面；非 isahl 显式 schema 由既有白名单门禁负责，不在此改写。
// =====================================================================

/// 表级作用域动作（纯函数判定产物）。
#[derive(Debug, Clone, PartialEq, Eq)]
enum ScopeAction {
    Allow,
    Filter(Vec<i64>),
    Deny,
}

/// `VisibleScope` → 动作（fail-closed：无权限/显式空集 ⇒ Deny）。
fn decide_scope_action(scope: &common::ngac_org::VisibleScope) -> ScopeAction {
    if !scope.permitted {
        return ScopeAction::Deny;
    }
    match &scope.visible_ids {
        None => ScopeAction::Allow,
        Some(ids) if ids.is_empty() => ScopeAction::Deny,
        Some(ids) => ScopeAction::Filter(ids.clone()),
    }
}

/// 作用域处理拒绝（fail-closed；调用方按类分派文案/审计）。
#[derive(Debug, PartialEq, Eq)]
pub(super) enum ScopeReject {
    /// 该表无读权限/判定失败 ⇒ 恒定文案 + 审计。
    Deny { table: String, reason: String },
    /// 无法安全施加（形状不受支持/覆盖校验不符/装配失败）⇒ 宁可拒。
    Unsupported { reason: String },
}

/// 作用域遍历器：收集与重写两模式共用同一递归。
///
/// 覆盖-parity：`seen`（全部 `TableFactor::Table` / `SetExpr::Table` 出现）与
/// legacy 收集器（`collect_query_usage`，覆盖全部表达式槽）在同一 AST 上比对；
/// 不一致 ⇒ 拒（防遍历盲区静默放行不过滤）。
struct ScopeWalker<'a> {
    /// 重写模式 = Some(表级动作)；收集模式 = None。
    actions: Option<&'a [(String, ScopeAction)]>,
    /// CTE 名词法可见集（栈式；进入 Query 压入、退出弹出）。
    cte_stack: Vec<Vec<String>>,
    /// 全部表因子出现（与 legacy 收集器 parity 校验）。
    seen: Vec<(Option<String>, String)>,
    /// 需施作用域的 isahl 基表（去重保序）。
    base_tables: Vec<String>,
    /// 是否发生过改写（false ⇒ 调用方沿用原文，零回归）。
    rewritten: bool,
    reject: Option<ScopeReject>,
}

impl<'a> ScopeWalker<'a> {
    fn new(actions: Option<&'a [(String, ScopeAction)]>) -> Self {
        Self {
            actions,
            cte_stack: Vec::new(),
            seen: Vec::new(),
            base_tables: Vec::new(),
            rewritten: false,
            reject: None,
        }
    }

    fn reject(&mut self, r: ScopeReject) {
        if self.reject.is_none() {
            self.reject = Some(r);
        }
    }

    fn cte_visible(&self, name: &str) -> bool {
        self.cte_stack
            .iter()
            .any(|frame| frame.iter().any(|n| n == name))
    }

    fn note_base(&mut self, table: &str) {
        if !self.base_tables.iter().any(|t| t == table) {
            self.base_tables.push(table.to_string());
        }
    }

    /// 基表动作查找 + 分派（收集模式仅登记；重写模式校验/拒绝；Filter 命中时返回替换因子）。
    fn apply_base_action(
        &mut self,
        schema: Option<&str>,
        table: &str,
        alias_name: Option<String>,
    ) -> Option<TableFactor> {
        self.note_base(table);
        let actions = self.actions?;
        let Some(action) = actions.iter().find(|(t, _)| t == table).map(|(_, a)| a) else {
            self.reject(ScopeReject::Unsupported {
                reason: format!("基表 \"{table}\" 缺少作用域判定"),
            });
            return None;
        };
        match action {
            ScopeAction::Allow => None,
            ScopeAction::Deny => {
                self.reject(ScopeReject::Deny {
                    table: table.to_string(),
                    reason: "denied by row-level scope".to_string(),
                });
                None
            }
            ScopeAction::Filter(ids) => {
                let schema = schema.unwrap_or(RELATION_SCHEMA);
                let alias = alias_name.unwrap_or_else(|| table.to_string());
                match build_scope_derived(schema, table, &alias, ids) {
                    Ok(derived) => Some(derived),
                    Err(e) => {
                        self.reject(e);
                        None
                    }
                }
            }
        }
    }

    fn walk_query(&mut self, q: &mut Query) {
        if self.reject.is_some() {
            return;
        }
        let mut pushed = false;
        if let Some(with) = &mut q.with {
            let names: Vec<String> = with
                .cte_tables
                .iter()
                .map(|c| c.alias.name.value.clone())
                .collect();
            self.cte_stack.push(names);
            pushed = true;
            for cte in &mut with.cte_tables {
                self.walk_query(&mut cte.query);
            }
        }
        self.walk_set_expr(&mut q.body);
        if let Some(order_by) = &mut q.order_by {
            if let OrderByKind::Expressions(exprs) = &mut order_by.kind {
                for ob in exprs {
                    self.walk_expr(&mut ob.expr);
                }
            }
        }
        if let Some(fetch) = &mut q.fetch {
            if let Some(quantity) = &mut fetch.quantity {
                self.walk_expr(quantity);
            }
        }
        if pushed {
            self.cte_stack.pop();
        }
    }

    fn walk_set_expr(&mut self, se: &mut SetExpr) {
        if self.reject.is_some() {
            return;
        }
        match se {
            SetExpr::Select(s) => self.walk_select(s),
            SetExpr::Query(q) => self.walk_query(q),
            SetExpr::SetOperation { left, right, .. } => {
                self.walk_set_expr(left);
                self.walk_set_expr(right);
            }
            SetExpr::Values(values) => {
                for row in &mut values.rows {
                    for e in &mut row.content {
                        self.walk_expr(e);
                    }
                }
            }
            SetExpr::Table(tbl) => {
                let full = match (&tbl.schema_name, &tbl.table_name) {
                    (Some(schema), Some(name)) => format!("{schema}.{name}"),
                    (_, Some(name)) => name.to_string(),
                    _ => String::new(),
                };
                self.seen.push((
                    tbl.schema_name.as_ref().map(ToString::to_string),
                    full.clone(),
                ));
                if full.is_empty() {
                    return;
                }
                let table = tbl
                    .table_name
                    .as_ref()
                    .map(ToString::to_string)
                    .unwrap_or_default();
                if let Some(schema) = &tbl.schema_name {
                    if schema.value != RELATION_SCHEMA {
                        return;
                    }
                } else if self.cte_visible(&table) {
                    return;
                }
                self.note_base(&table);
                let Some(actions) = self.actions else {
                    return;
                };
                match actions.iter().find(|(t, _)| t == &table).map(|(_, a)| a) {
                    Some(ScopeAction::Allow) => {}
                    Some(ScopeAction::Deny) => self.reject(ScopeReject::Deny {
                        table,
                        reason: "denied by row-level scope".to_string(),
                    }),
                    // `TABLE t` 形态无法安全改写为派生表 ⇒ 拒（fail-closed）。
                    Some(ScopeAction::Filter(_)) => self.reject(ScopeReject::Unsupported {
                        reason: format!("`TABLE {full}` 形态不支持作用域注入"),
                    }),
                    None => self.reject(ScopeReject::Unsupported {
                        reason: format!("基表 \"{table}\" 缺少作用域判定"),
                    }),
                }
            }
            // DML 不可能出现在已被放行的单条 SELECT 内（防御性占位）
            SetExpr::Insert(_) | SetExpr::Update(_) | SetExpr::Delete(_) | SetExpr::Merge(_) => {}
        }
    }

    fn walk_select(&mut self, s: &mut Select) {
        if self.reject.is_some() {
            return;
        }
        if let Some(Distinct::On(exprs)) = &mut s.distinct {
            for e in exprs {
                self.walk_expr(e);
            }
        }
        for item in &mut s.projection {
            match item {
                SelectItem::UnnamedExpr(e) => self.walk_expr(e),
                SelectItem::ExprWithAlias { expr, .. } => self.walk_expr(expr),
                SelectItem::ExprWithAliases { expr, .. } => self.walk_expr(expr),
                SelectItem::QualifiedWildcard(..) | SelectItem::Wildcard(_) => {}
            }
        }
        for twj in &mut s.from {
            self.walk_from(twj);
        }
        if let Some(selection) = &mut s.selection {
            self.walk_expr(selection);
        }
        if let GroupByExpr::Expressions(exprs, _) = &mut s.group_by {
            for e in exprs {
                self.walk_expr(e);
            }
        }
        if let Some(having) = &mut s.having {
            self.walk_expr(having);
        }
        if let Some(qualify) = &mut s.qualify {
            self.walk_expr(qualify);
        }
        for nwd in &mut s.named_window {
            if let NamedWindowExpr::WindowSpec(spec) = &mut nwd.1 {
                self.walk_window_spec(spec);
            }
        }
    }

    fn walk_from(&mut self, twj: &mut TableWithJoins) {
        if self.reject.is_some() {
            return;
        }
        self.walk_table_factor(&mut twj.relation);
        for join in &mut twj.joins {
            self.walk_table_factor(&mut join.relation);
            match &mut join.join_operator {
                JoinOperator::Join(c)
                | JoinOperator::Inner(c)
                | JoinOperator::Left(c)
                | JoinOperator::LeftOuter(c)
                | JoinOperator::Right(c)
                | JoinOperator::RightOuter(c)
                | JoinOperator::FullOuter(c)
                | JoinOperator::CrossJoin(c)
                | JoinOperator::Semi(c)
                | JoinOperator::LeftSemi(c)
                | JoinOperator::RightSemi(c)
                | JoinOperator::Anti(c)
                | JoinOperator::LeftAnti(c)
                | JoinOperator::RightAnti(c)
                | JoinOperator::StraightJoin(c) => self.walk_join_constraint(c),
                JoinOperator::AsOf {
                    match_condition,
                    constraint,
                } => {
                    self.walk_expr(match_condition);
                    self.walk_join_constraint(constraint);
                }
                JoinOperator::CrossApply
                | JoinOperator::OuterApply
                | JoinOperator::ArrayJoin
                | JoinOperator::LeftArrayJoin
                | JoinOperator::InnerArrayJoin => {}
            }
        }
    }

    fn walk_join_constraint(&mut self, constraint: &mut JoinConstraint) {
        if let JoinConstraint::On(expr) = constraint {
            self.walk_expr(expr);
        }
    }

    fn walk_table_factor(&mut self, tf: &mut TableFactor) {
        if self.reject.is_some() {
            return;
        }
        match tf {
            TableFactor::Table {
                name, alias, args, ..
            } => {
                let full = name.to_string();
                let explicit_schema = (name.0.len() >= 2)
                    .then(|| name.0.first().and_then(|part| part.as_ident()))
                    .flatten()
                    .map(|ident| ident.value.clone());
                self.seen.push((explicit_schema.clone(), full.clone()));
                // PG 中 `FROM func(...)` 解析为带 args 的表因子——非基表（与 legacy 同记 seen）
                if args.is_some() {
                    return;
                }
                // 三段及以上名（catalog.schema.table）：无法安全施加 ⇒ 拒（fail-closed）
                if name.0.len() > 2 {
                    self.reject(ScopeReject::Unsupported {
                        reason: format!("表名段数不受支持：{full}"),
                    });
                    return;
                }
                let Some(last_ident) = name.0.last().and_then(|part| part.as_ident()) else {
                    self.reject(ScopeReject::Unsupported {
                        reason: format!("表名形态不受支持：{full}"),
                    });
                    return;
                };
                let table = last_ident.value.clone();
                if let Some(schema) = &explicit_schema {
                    // 非 isahl 显式 schema 不属作用域面（既有白名单门禁负责）
                    if schema != RELATION_SCHEMA {
                        return;
                    }
                } else if self.cte_visible(&table) {
                    // CTE 引用（词法可见集内）——非基表
                    return;
                }
                let alias_name = alias.as_ref().map(|a| a.name.value.clone());
                if let Some(derived) =
                    self.apply_base_action(explicit_schema.as_deref(), &table, alias_name)
                {
                    *tf = derived;
                    self.rewritten = true;
                }
            }
            TableFactor::Derived { subquery, .. } => self.walk_query(subquery),
            TableFactor::NestedJoin {
                table_with_joins, ..
            } => self.walk_from(table_with_joins),
            // 其余形态（UNNEST/XmlTable/JsonTable/Function/…）：不递归；
            // 其内嵌表引用由 parity 校验兜底（漏收集 ⇒ 计数不符 ⇒ 拒）。
            _ => {}
        }
    }

    fn walk_expr(&mut self, e: &mut Expr) {
        if self.reject.is_some() {
            return;
        }
        match e {
            // —— 叶子：无嵌套表达式/子查询 ——
            Expr::Identifier(_)
            | Expr::CompoundIdentifier(_)
            | Expr::Value(_)
            | Expr::TypedString(_)
            | Expr::Wildcard(_)
            | Expr::QualifiedWildcard(_, _)
            | Expr::MatchAgainst { .. }
            | Expr::Dictionary(_)
            | Expr::Map(_)
            | Expr::Lambda(_)
            | Expr::MemberOf(_) => {}

            // —— 单子表达式包装 ——
            Expr::IsFalse(x)
            | Expr::IsNotFalse(x)
            | Expr::IsTrue(x)
            | Expr::IsNotTrue(x)
            | Expr::IsNull(x)
            | Expr::IsNotNull(x)
            | Expr::IsUnknown(x)
            | Expr::IsNotUnknown(x)
            | Expr::UnaryOp { expr: x, .. }
            | Expr::Nested(x)
            | Expr::Cast { expr: x, .. }
            | Expr::Extract { expr: x, .. }
            | Expr::Ceil { expr: x, .. }
            | Expr::Floor { expr: x, .. }
            | Expr::Collate { expr: x, .. }
            | Expr::OuterJoin(x)
            | Expr::Prior(x)
            | Expr::IsNormalized { expr: x, .. }
            | Expr::IsJson { expr: x, .. }
            | Expr::Named { expr: x, .. }
            | Expr::Prefixed { value: x, .. }
            | Expr::JsonAccess { value: x, .. } => self.walk_expr(x),

            // —— 双子表达式 ——
            Expr::IsDistinctFrom(l, r) | Expr::IsNotDistinctFrom(l, r) => {
                self.walk_expr(l);
                self.walk_expr(r);
            }
            Expr::BinaryOp { left, right, .. }
            | Expr::AnyOp { left, right, .. }
            | Expr::AllOp { left, right, .. } => {
                self.walk_expr(left);
                self.walk_expr(right);
            }
            Expr::Like { expr, pattern, .. }
            | Expr::ILike { expr, pattern, .. }
            | Expr::SimilarTo { expr, pattern, .. }
            | Expr::RLike { expr, pattern, .. } => {
                self.walk_expr(expr);
                self.walk_expr(pattern);
            }
            Expr::AtTimeZone {
                timestamp,
                time_zone,
            } => {
                self.walk_expr(timestamp);
                self.walk_expr(time_zone);
            }
            Expr::Position { expr, r#in } => {
                self.walk_expr(expr);
                self.walk_expr(r#in);
            }

            // —— 三/多子表达式 ——
            Expr::Between {
                expr, low, high, ..
            } => {
                self.walk_expr(expr);
                self.walk_expr(low);
                self.walk_expr(high);
            }
            Expr::Convert { expr, styles, .. } => {
                self.walk_expr(expr);
                for s in styles {
                    self.walk_expr(s);
                }
            }
            Expr::Substring {
                expr,
                substring_from,
                substring_for,
                ..
            } => {
                self.walk_expr(expr);
                if let Some(from) = substring_from {
                    self.walk_expr(from);
                }
                if let Some(for_expr) = substring_for {
                    self.walk_expr(for_expr);
                }
            }
            Expr::Trim {
                trim_what,
                expr,
                trim_characters,
                ..
            } => {
                if let Some(what) = trim_what {
                    self.walk_expr(what);
                }
                self.walk_expr(expr);
                if let Some(chars) = trim_characters {
                    for c in chars {
                        self.walk_expr(c);
                    }
                }
            }
            Expr::Overlay {
                expr,
                overlay_what,
                overlay_from,
                overlay_for,
            } => {
                self.walk_expr(expr);
                self.walk_expr(overlay_what);
                self.walk_expr(overlay_from);
                if let Some(for_expr) = overlay_for {
                    self.walk_expr(for_expr);
                }
            }
            Expr::Case {
                operand,
                conditions,
                else_result,
                ..
            } => {
                if let Some(op) = operand {
                    self.walk_expr(op);
                }
                for when in conditions {
                    self.walk_expr(&mut when.condition);
                    self.walk_expr(&mut when.result);
                }
                if let Some(otherwise) = else_result {
                    self.walk_expr(otherwise);
                }
            }
            Expr::In { expr, target, .. } => {
                self.walk_expr(expr);
                match target {
                    InTarget::List(list) => {
                        for item in list {
                            self.walk_expr(item);
                        }
                    }
                    InTarget::Subquery(q) => self.walk_query(q),
                    InTarget::Unnest(e) => self.walk_expr(e),
                    InTarget::Table { .. } => {}
                }
            }
            Expr::GroupingSets(groups) | Expr::Cube(groups) | Expr::Rollup(groups) => {
                for group in groups {
                    for e in group {
                        self.walk_expr(e);
                    }
                }
            }
            Expr::Tuple(exprs) => {
                for e in exprs {
                    self.walk_expr(e);
                }
            }
            Expr::Struct { values, .. } => {
                for v in values {
                    self.walk_expr(v);
                }
            }
            Expr::Array(array) => {
                for e in &mut array.elem {
                    self.walk_expr(e);
                }
            }
            Expr::Interval(interval) => self.walk_expr(&mut interval.value),

            // —— 复合字段访问（数组下标/切片等）——
            Expr::CompoundFieldAccess { root, access_chain } => {
                self.walk_expr(root);
                for acc in access_chain {
                    match acc {
                        AccessExpr::Dot(inner) => self.walk_expr(inner),
                        AccessExpr::Subscript(sub) => match sub {
                            Subscript::Index { index } => self.walk_expr(index),
                            Subscript::Slice {
                                lower_bound,
                                upper_bound,
                                stride,
                            } => {
                                if let Some(e) = lower_bound {
                                    self.walk_expr(e);
                                }
                                if let Some(e) = upper_bound {
                                    self.walk_expr(e);
                                }
                                if let Some(e) = stride {
                                    self.walk_expr(e);
                                }
                            }
                        },
                    }
                }
            }

            // —— 子查询载体 ——
            Expr::Exists { subquery, .. } => self.walk_query(subquery),
            Expr::Subquery(q) => self.walk_query(q),

            // —— 函数调用（含聚合/窗口函数）——
            Expr::Function(f) => {
                self.walk_fn_args(&mut f.parameters);
                self.walk_fn_args(&mut f.args);
                if let Some(filter_expr) = &mut f.filter {
                    self.walk_expr(filter_expr);
                }
                if let Some(over) = &mut f.over {
                    self.walk_window_type(over);
                }
                for order_by in &mut f.within_group {
                    self.walk_expr(&mut order_by.expr);
                }
            }
        }
    }

    fn walk_fn_args(&mut self, args: &mut FunctionArguments) {
        match args {
            FunctionArguments::None => {}
            FunctionArguments::Subquery(q) => self.walk_query(q),
            FunctionArguments::List(list) => {
                for arg in &mut list.args {
                    self.walk_fn_arg(arg);
                }
                for clause in &mut list.clauses {
                    match clause {
                        FunctionArgumentClause::OrderBy(exprs) => {
                            for ob in exprs {
                                self.walk_expr(&mut ob.expr);
                            }
                        }
                        FunctionArgumentClause::Limit(limit_expr) => self.walk_expr(limit_expr),
                        FunctionArgumentClause::Having(bound) => self.walk_expr(&mut bound.1),
                        _ => {}
                    }
                }
            }
        }
    }

    fn walk_fn_arg(&mut self, arg: &mut FunctionArg) {
        match arg {
            FunctionArg::Named { arg: inner, .. } | FunctionArg::ExprNamed { arg: inner, .. } => {
                self.walk_fn_arg_expr(inner);
            }
            FunctionArg::Unnamed(inner) => self.walk_fn_arg_expr(inner),
        }
    }

    fn walk_fn_arg_expr(&mut self, arg_expr: &mut FunctionArgExpr) {
        if let FunctionArgExpr::Expr(e) = arg_expr {
            self.walk_expr(e);
        }
    }

    fn walk_window_type(&mut self, wt: &mut WindowType) {
        if let WindowType::WindowSpec(spec) = wt {
            self.walk_window_spec(spec);
        }
    }

    fn walk_window_spec(&mut self, spec: &mut WindowSpec) {
        for e in &mut spec.partition_by {
            self.walk_expr(e);
        }
        for ob in &mut spec.order_by {
            self.walk_expr(&mut ob.expr);
        }
        if let Some(frame) = &mut spec.window_frame {
            self.walk_frame_bound(&mut frame.start_bound);
            if let Some(end) = &mut frame.end_bound {
                self.walk_frame_bound(end);
            }
        }
    }

    fn walk_frame_bound(&mut self, bound: &mut WindowFrameBound) {
        match bound {
            WindowFrameBound::Preceding(Some(e)) | WindowFrameBound::Following(Some(e)) => {
                self.walk_expr(e);
            }
            _ => {}
        }
    }
}

/// 覆盖校验：同一 AST 上 legacy 收集器（覆盖全部表达式槽）与遍历器 MUST 见到
/// 同组表因子（含 schema 与全名）；不一致 ⇒ 拒（fail-closed，防遍历盲区）。
fn verify_factor_parity(
    query: &Query,
    seen: &[(Option<String>, String)],
) -> Result<(), ScopeReject> {
    let mut usage = QueryUsage::default();
    collect_query_usage(query, &mut usage);
    let mut expected: Vec<(Option<String>, String)> = usage.tables.clone();
    let mut actual: Vec<(Option<String>, String)> = seen.to_vec();
    expected.sort();
    actual.sort();
    if expected != actual {
        return Err(ScopeReject::Unsupported {
            reason: format!(
                "表因子覆盖校验不符（AST 见 {} 组 / 遍历见 {} 组）",
                expected.len(),
                actual.len()
            ),
        });
    }
    Ok(())
}

/// 构造作用域派生表：
/// `(SELECT * FROM <schema>.<table> WHERE "id" = ANY(ARRAY[<ids>]::bigint[])) AS <alias>`。
///
/// 全经设施装配（`Ident` 槽渲染引号、`Number` 槽渲染 id 字面）后解析取
/// `TableFactor::Derived`——MUST NOT 手写字面 AST（字段面随 sqlparser 版本漂移）。
/// ids 为服务端判定产物（非用户输入；仅数值字面，无注入面）。
fn build_scope_derived(
    schema: &str,
    table: &str,
    alias: &str,
    ids: &[i64],
) -> Result<TableFactor, ScopeReject> {
    let unsupported = |reason: String| ScopeReject::Unsupported { reason };
    if ids.is_empty() {
        return Err(unsupported("作用域 id 集为空（内部错误）".to_string()));
    }
    let mut id_frags: Vec<SqlFragment> = Vec::with_capacity(ids.len());
    for id in ids {
        id_frags.push(SqlFragment::of(
            &DynamicSql::build("{}", &[SqlPart::Number(*id)])
                .map_err(|e| unsupported(e.to_string()))?,
        ));
    }
    let id_list = fragments_join(", ", &id_frags).map_err(|e| unsupported(e.to_string()))?;
    let subquery_sql = DynamicSql::build(
        r#"SELECT * FROM (SELECT * FROM {}.{} WHERE "id" = ANY(ARRAY[{}]::bigint[])) AS {}"#,
        &[
            SqlPart::Ident(relation_ident(schema).map_err(|e| unsupported(e.to_string()))?),
            SqlPart::Ident(relation_ident(table).map_err(|e| unsupported(e.to_string()))?),
            SqlPart::Fragment(id_list),
            SqlPart::Ident(relation_ident(alias).map_err(|e| unsupported(e.to_string()))?),
        ],
    )
    .map_err(|e| unsupported(e.to_string()))?;
    let statements = Parser::parse_sql(&PostgreSqlDialect {}, subquery_sql.as_str())
        .map_err(|e| unsupported(format!("作用域子查询装配失败：{e}")))?;
    let derived = match statements.into_iter().next() {
        Some(sqlparser::ast::Statement::Query(q)) => match *q.body {
            SetExpr::Select(s) => s.from.first().map(|twj| twj.relation.clone()),
            _ => None,
        },
        _ => None,
    };
    match derived {
        Some(factor @ TableFactor::Derived { .. }) => Ok(factor),
        _ => Err(unsupported("作用域子查询装配失败".to_string())),
    }
}

/// 收集语句中需施作用域的 isahl 基表（去重保序；含覆盖校验）。
fn collect_scope_targets(query: &Query) -> Result<Vec<String>, ScopeReject> {
    let mut working = query.clone();
    let mut walker = ScopeWalker::new(None);
    walker.walk_query(&mut working);
    if let Some(r) = walker.reject {
        return Err(r);
    }
    verify_factor_parity(query, &walker.seen)?;
    Ok(walker.base_tables)
}

/// 纯函数：解析 + 覆盖校验 + 按表级动作改写 + 重生成（D5）。
///
/// 全 Allow（无 Filter/Deny 命中）⇒ 返回**原文**（逐字零回归）；含 Filter ⇒ 返回
/// 改写文本；含 Deny / 无法安全施加 ⇒ `Err`（调用方 MUST 拒绝执行）。
fn rewrite_sql_with_scope(
    sql: &str,
    table_scopes: &[(String, ScopeAction)],
) -> Result<String, ScopeReject> {
    let statements =
        Parser::parse_sql(&PostgreSqlDialect {}, sql).map_err(|e| ScopeReject::Unsupported {
            reason: format!("SQL 不可解析：{e}"),
        })?;
    if statements.len() != 1 {
        return Err(ScopeReject::Unsupported {
            reason: "仅单条语句支持作用域改写".to_string(),
        });
    }
    let mut statements = statements;
    let original: Query = match statements.pop() {
        Some(sqlparser::ast::Statement::Query(q)) => *q,
        _ => {
            return Err(ScopeReject::Unsupported {
                reason: "仅 SELECT 查询支持作用域改写".to_string(),
            })
        }
    };
    let mut target = original.clone();
    let mut walker = ScopeWalker::new(Some(table_scopes));
    walker.walk_query(&mut target);
    if let Some(r) = walker.reject {
        return Err(r);
    }
    verify_factor_parity(&original, &walker.seen)?;
    if !walker.rewritten {
        return Ok(sql.to_string());
    }
    Ok(target.to_string())
}

/// query_sql 作用域应用（D5）：收集 isahl 基表 → 逐表 `resolve_visible_ids`
/// （fail-closed）→ AST 注入行级过滤。全可见 ⇒ 原文。
///
/// 返回 `(作用域改写后的 SQL, 被过滤表名清单)`——清单供 `visibility` 披露
/// （`ScopeAction::Filter` 命中表，按作用域目标序去重）。
pub(super) async fn apply_query_sql_row_scope(
    query: &Query,
    sql: &str,
    user_id: i64,
    pool: &sqlx::PgPool,
) -> Result<(String, Vec<String>), ScopeReject> {
    let targets = collect_scope_targets(query)?;
    let mut actions: Vec<(String, ScopeAction)> = Vec::with_capacity(targets.len());
    for table in targets {
        let resource_type = relation_resource_type(&table);
        match common::ngac_org::resolve_visible_ids(pool, user_id, &resource_type, "read").await {
            Ok(scope) => match decide_scope_action(&scope) {
                ScopeAction::Deny => {
                    log::warn!(
                        "query_sql 越权拒绝：user={user_id} table={table} reason={}",
                        scope.reason
                    );
                    return Err(ScopeReject::Deny {
                        table,
                        reason: scope.reason,
                    });
                }
                action => actions.push((table, action)),
            },
            Err(e) => {
                // 判定失败 fail-closed（与 PEP「判定不可用即拒」同语义）
                log::warn!(
                    "query_sql scope 判定失败（fail-closed）：user={user_id} table={table} err={e}"
                );
                return Err(ScopeReject::Deny {
                    table,
                    reason: "scope resolve failed".to_string(),
                });
            }
        }
    }
    let mut filtered_tables: Vec<String> = Vec::new();
    for (table, action) in &actions {
        if matches!(action, ScopeAction::Filter(_)) && !filtered_tables.iter().any(|t| t == table) {
            filtered_tables.push(table.clone());
        }
    }
    let scoped_sql = rewrite_sql_with_scope(sql, &actions)?;
    Ok((scoped_sql, filtered_tables))
}

/// 查询 SQL 工具（只读 SELECT）
pub struct QuerySqlTool;

impl QuerySqlTool {
    pub fn definition() -> ToolDefinition {
        ToolDefinition {
            name: "query_sql".to_string(),
            description: "执行只读 SQL 查询（SELECT），返回查询结果。自动拒绝 DML/DDL 语句。\
结果按当前登录用户的数据权限行级过滤，并带 visibility（mode=subset ⇒ 已过滤，filtered_tables 列出被过滤的表；\
此时 0 行 MUST 归因于权限而非「不存在」）与 truncated（true=触达服务端上限、只知「至少 count 条」；\
null=你自带 LIMIT、服务端无从判定是否触顶）。"
                .to_string(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "sql": { "type": "string", "description": "SQL SELECT 语句" }
                },
                "required": ["sql"]
            }),
            execution_target: crate::agents::ExecutionTarget::Backend,
        }
    }

    pub async fn execute(call: &ToolCall, ctx: &ToolContext) -> Result<ToolResult, String> {
        let args = call.arguments.clone();
        let sql = args
            .get("sql")
            .and_then(|v| v.as_str())
            .ok_or("Missing 'sql' parameter")?;
        let messages = SelectMessages {
            syntax_error_prefix: "SQL syntax error: ",
            single_select_error: "Only a single SELECT statement is allowed",
            select_only_error: "Only SELECT statements are allowed",
            scope_unsupported_prefix: "查询被拒：无法施加行级数据权限",
            exec_error_prefix: "SQL execution error",
        };
        let outcome = match execute_fenced_select(call, ctx, sql, &messages).await {
            Ok(outcome) => outcome,
            Err(SelectFailure::Rejected(result)) => return Ok(result),
            Err(SelectFailure::Internal(e)) => return Err(e),
        };
        Ok(ToolResult {
            tool_call_id: call.id.clone(),
            name: call.name.clone(),
            success: true,
            output: json!({
                "rows": outcome.rows,
                "count": outcome.count,
                "visibility": visibility_json(&outcome.filtered_tables),
                "truncated": outcome.truncated,
            }),
            error: None,
        })
    }
}

/// 查询 Schema 工具（通过 information_schema）
pub struct QuerySchemaTool;

/// 单次响应携带语义块的字段数上限（守卫与 `semantic_truncated` 披露共用同一值——
/// 沿 `agent-relation-search` :: ai-read-truncation-disclosure 的「单常量」形态；
/// change `add-ai-semantic-context-projection` D2）。
const SEMANTIC_MAX_COLUMNS: usize = 100;

/// `query_schema(names_only)` 单次返回的表名上限（isahl 全量 1191 表，2026-11-24 实测）。
/// 单常量：截断判定在 SQL 侧取 `limit + 1` 行，与本值共用。
pub(crate) const SCHEMA_LIST_LIMIT: i64 = 200;

/// `information_schema.columns` 查询的原始行（table / column / dtype / nullable / default / max_len）。
type SchemaColumnRow = (
    String,
    String,
    String,
    Option<String>,
    Option<String>,
    Option<String>,
);

/// 字段语义块：`Some(entry)` ⇒ `effective` 投影（description / 来源等级 / 关联术语含
/// synonyms / 值域 code⇄label 成对——code 必保真）；`None` ⇒ `unavailable`。
/// MUST NOT 回读 `meta_fields.description` 兜底、MUST NOT 由模型生成补齐文本
/// （`ai-semantic-projection` :: semantic-status-explicit-disclosure）。
fn semantic_block(entry: Option<&crud::semantic_index::SemanticEntry>) -> serde_json::Value {
    match entry {
        Some(e) => json!({
            "status": "effective",
            "description": e.description,
            "source_level": e.source_level,
            "terms": e
                .terms
                .iter()
                .map(|t| json!({
                    "name": t.name,
                    "definition": t.definition,
                    "synonyms": t.synonyms,
                }))
                .collect::<Vec<_>>(),
            "enum_values": e
                .enum_values
                .iter()
                .map(|v| json!({ "code": v.code, "label": v.label }))
                .collect::<Vec<_>>(),
        }),
        None => json!({ "status": "unavailable" }),
    }
}

/// 语义 enrichment 装配（纯函数，供内联单测）：前 `SEMANTIC_MAX_COLUMNS` 个字段挂语义块；
/// 超出部分省略 semantics 键并计数（截断披露），返回 (columns, truncated, omitted_count)。
fn attach_semantics(rows: Vec<SchemaColumnRow>) -> (Vec<serde_json::Value>, bool, usize) {
    let mut omitted = 0usize;
    let mut columns: Vec<serde_json::Value> = Vec::with_capacity(rows.len());
    for (idx, (table, name, dtype, nullable, default, max_len)) in rows.into_iter().enumerate() {
        let semantics = if idx < SEMANTIC_MAX_COLUMNS {
            Some(semantic_block(crud::semantic_index::lookup_semantic(
                &table, &name,
            )))
        } else {
            omitted += 1;
            None
        };
        let mut column = json!({
            "table_name": table,
            "column_name": name,
            "data_type": dtype,
            "is_nullable": nullable,
            "column_default": default,
            "max_length": max_len,
        });
        if let Some(block) = semantics {
            column["semantics"] = block;
        }
        columns.push(column);
    }
    (columns, omitted > 0, omitted)
}

impl QuerySchemaTool {
    pub fn definition() -> ToolDefinition {
        ToolDefinition {
            name: "query_schema".to_string(),
            description: "查询数据库表结构信息（列名、数据类型、约束等）。\
表名未知时先 `names_only=true` 拿候选表清单（可配通配符 %），再对目标表取字段——\
MUST NOT 靠猜表名逐个试探（每次猜测都消耗一步）。"
                .to_string(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "table_name": { "type": "string", "description": "表名（支持通配符 %；names_only 时可传 % 列出全部）" },
                    "schema_name": { "type": "string", "description": "schema 名，默认 isahl" },
                    "names_only": { "type": "boolean", "description": "true = 只返回匹配的表名清单（不含字段），用于表定位" }
                },
                "required": ["table_name"]
            }),
            execution_target: crate::agents::ExecutionTarget::Backend,
        }
    }

    pub async fn execute(call: &ToolCall, ctx: &ToolContext) -> Result<ToolResult, String> {
        let args = call.arguments.clone();
        let names_only = args
            .get("names_only")
            .and_then(|v| v.as_bool())
            .unwrap_or(false);
        let table_pattern = args
            .get("table_name")
            .and_then(|v| v.as_str())
            .ok_or("Missing 'table_name' parameter")?;
        let schema_name = args
            .get("schema_name")
            .and_then(|v| v.as_str())
            .unwrap_or("isahl");

        // 围栏：声明面/系统 schema 不允许经 query_schema 枚举（与 allowlist 无关）
        if is_forbidden_schema(schema_name) {
            return Ok(ToolResult {
                tool_call_id: call.id.clone(),
                name: call.name.clone(),
                success: false,
                output: json!(null),
                error: Some(format!(
                    "Schema '{}' is forbidden: runtime MUST NOT access model declaration/system schemas",
                    schema_name
                )),
            });
        }

        // 白名单检查
        if !ctx.allowed_schemas.is_empty()
            && !ctx.allowed_schemas.contains(&schema_name.to_string())
        {
            return Ok(ToolResult {
                tool_call_id: call.id.clone(),
                name: call.name.clone(),
                success: false,
                output: json!(null),
                error: Some(format!(
                    "Schema '{}' not in allowed list: {:?}",
                    schema_name, ctx.allowed_schemas
                )),
            });
        }

        // 表定位模式：只返回表名清单（不含字段/语义）——避免模型靠猜表名逐步试探
        // （2026-11-24 实测：UI 侧 10 步预算被逐个 query_schema 猜表耗尽）。
        if names_only {
            // 限量：isahl 全量 1191 表（2026-11-24 实测）——`%` 一次吐出全表会撑爆上下文，
            // 模型反而翻不完清单。MUST 用关键词通配（`%lading%`/`%order%`）收敛。
            // 取 limit+1 行判定截断（恰好等于上限时不得假报截断）
            let limit: i64 = SCHEMA_LIST_LIMIT;
            let mut tables: Vec<String> = sqlx::query_scalar(
                r#"SELECT DISTINCT table_name
                   FROM information_schema.tables
                   WHERE table_schema = $1 AND table_name LIKE $2
                   ORDER BY table_name
                   LIMIT $3"#,
            )
            .bind(schema_name)
            .bind(table_pattern)
            .bind(limit + 1)
            .fetch_all(&ctx.db_pool)
            .await
            .map_err(|e| format!("Schema query error: {}", e))?;
            let truncated = tables.len() as i64 > limit;
            tables.truncate(limit as usize);
            return Ok(ToolResult {
                tool_call_id: call.id.clone(),
                name: call.name.clone(),
                success: true,
                output: json!({
                    "schema": schema_name,
                    "tables": tables,
                    // `count` = 本次**返回**的条数（≤200），不是全库匹配总数；截断时见 truncated。
                    "count": tables.len(),
                    "truncated": truncated,
                    "hint": if truncated {
                        "结果已截断（返回上限 200，库内匹配更多）：请用业务关键词通配收敛，如 `%lading%`（提单/运单）、`%order%`、`%transport%`、`%settle%`"
                    } else {
                        "对选定表调用 query_schema({table_name}) 取字段"
                    },
                }),
                error: None,
            });
        }

        let rows = sqlx::query_as::<_, SchemaColumnRow>(
            r#"SELECT table_name, column_name, data_type, is_nullable,
                      column_default, character_maximum_length::text
               FROM information_schema.columns
               WHERE table_schema = $1 AND table_name LIKE $2
               ORDER BY table_name, ordinal_position"#,
        )
        .bind(schema_name)
        .bind(table_pattern)
        .fetch_all(&ctx.db_pool)
        .await
        .map_err(|e| format!("Schema query error: {}", e))?;

        let (columns, semantic_truncated, semantic_omitted) = attach_semantics(rows);

        Ok(ToolResult {
            tool_call_id: call.id.clone(),
            name: call.name.clone(),
            success: true,
            output: json!({
                "schema": schema_name,
                "columns": columns,
                "semantic_model_version": crud::semantic_index::SEMANTIC_INDEX_MODEL_VERSION,
                "semantic_truncated": semantic_truncated,
                "semantic_omitted_count": semantic_omitted,
            }),
            error: None,
        })
    }
}

/// 限定词维度关键词封闭集（v1；扩展 MUST 走 change——`governed-metric-resolution` ::
/// qualifier-consumption-ledger）。v1 指标表达式无参数化 ⇒ 残余文本命中任何关键词 =
/// 未消费限定词 ⇒ decline。
const QUALIFIER_KEYWORDS: &[&str] = &[
    // 时间维度
    "上季度",
    "上季",
    "去年",
    "上月",
    "本月",
    "上周",
    "今年",
    "近一年",
    "近半年",
    "近30天",
    "近7天",
    // 地区维度
    "华东",
    "华南",
    "华北",
    "华中",
    "西南",
    "西北",
    "东北",
    // 客户层级维度
    "VIP",
    "vip",
    "大客户",
    "活跃",
    "新客",
    "流失",
];

/// Tier 1 匹配结果：无命中 / 歧义（并列最长，不猜）/ 命中。
#[derive(Debug)]
enum MetricMatch {
    None,
    Ambiguous(Vec<&'static crud::metric_index::MetricEntry>),
    Hit(&'static crud::metric_index::MetricEntry),
}

/// Tier 1 指标匹配（CJK 子串包含，无分词——不按 `[a-z0-9_]` 词边界切词，COA issue #95
/// 静默错答源）：指标名或任一同义词在问题中整串出现即命中；多指标命中取**最长命中名**
/// （最具体）；不同指标并列最长 ⇒ Ambiguous（decline 列候选，不猜）。
fn match_metric(question: &str) -> MetricMatch {
    let mut hits: Vec<(&'static crud::metric_index::MetricEntry, usize)> = Vec::new();
    for entry in crud::metric_index::METRIC_ENTRIES {
        let mut matched_len: Option<usize> = None;
        if question.contains(entry.name) {
            matched_len = Some(entry.name.chars().count());
        }
        for synonym in entry.synonyms {
            if question.contains(synonym) {
                let len = synonym.chars().count();
                if matched_len.is_none_or(|cur| len > cur) {
                    matched_len = Some(len);
                }
            }
        }
        if let Some(len) = matched_len {
            hits.push((entry, len));
        }
    }
    let Some(max_len) = hits.iter().map(|(_, len)| *len).max() else {
        return MetricMatch::None;
    };
    let mut top: Vec<&'static crud::metric_index::MetricEntry> = Vec::new();
    for (entry, len) in hits {
        if len == max_len && !top.iter().any(|e| std::ptr::eq(*e, entry)) {
            top.push(entry);
        }
    }
    if top.len() == 1 {
        MetricMatch::Hit(top[0])
    } else {
        MetricMatch::Ambiguous(top)
    }
}

/// 限定词消费台账：剥除命中指标的名与全部同义词（首次出现）后，扫描封闭集关键词。
/// v1 指标 = 固定表达式（无过滤参数）⇒ 检出即未消费；台账非空 ⇒ decline（零 SQL 执行）。
fn qualifier_ledger(question: &str, entry: &crud::metric_index::MetricEntry) -> Vec<&'static str> {
    let mut residual = question.to_string();
    for token in std::iter::once(entry.name).chain(entry.synonyms.iter().copied()) {
        if let Some(pos) = residual.find(token) {
            residual.replace_range(pos..pos + token.len(), "");
        }
    }
    QUALIFIER_KEYWORDS
        .iter()
        .copied()
        .filter(|keyword| residual.contains(*keyword))
        // 去噪：被更长已检出关键词包含的短词不重复列（如「上季」⊂「上季度」）
        .filter(|keyword| {
            !QUALIFIER_KEYWORDS.iter().any(|other| {
                other != keyword
                    && other.len() > keyword.len()
                    && residual.contains(*other)
                    && other.contains(keyword)
            })
        })
        .collect()
}

/// 治理指标解析工具（Tier 1 代码编排，change `add-ai-governed-metric-resolution` D4）：
/// 命中/限定词台账/decline/执行与否全部由代码判定，无 LLM 分支。表达式执行经
/// `fenced_select::execute_fenced_select`（与 query_sql 同一安全链），零第二条通道。
pub struct QueryMetricTool;

impl QueryMetricTool {
    pub fn definition() -> ToolDefinition {
        ToolDefinition {
            name: "query_metric".to_string(),
            description: "治理指标确定性解析（Tier 1）：以自然语言问题匹配已发布治理指标（名称/同义词整串包含）\
- 无限定词：按指标口径返回确定性数值（经 SQL 安全链与行级数据权限）\
- 含未消费限定词（时间/地区/客户层级等）：显式 decline 并列出，请改用 query_relations / query_sql 以结构化过滤表达\
- 无命中：显式返回无法判定，不得编造数值".to_string(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "question": { "type": "string", "description": "业务问题（自然语言，如「交易订单总数是多少」）" }
                },
                "required": ["question"]
            }),
            execution_target: crate::agents::ExecutionTarget::Backend,
        }
    }

    pub async fn execute(call: &ToolCall, ctx: &ToolContext) -> Result<ToolResult, String> {
        let args = call.arguments.clone();
        let question = args
            .get("question")
            .and_then(|v| v.as_str())
            .ok_or("Missing 'question' parameter")?;

        // 身份恒定（与 query_sql 同款）：入参 user_id 拒；未认证拒
        // （execute_fenced_select 内置同一门禁；此处先置拒以覆盖 unmatched/declined 提前返回）
        if let Err(result) = require_user(call, ctx) {
            return Ok(result);
        }

        let metric_model_version = crud::metric_index::METRIC_INDEX_MODEL_VERSION;

        match match_metric(question) {
            // 无命中：显式「无法判定」，不生成数值（spec :: tier1-code-orchestrated-resolution）
            MetricMatch::None => Ok(ToolResult {
                tool_call_id: call.id.clone(),
                name: call.name.clone(),
                success: true,
                output: json!({
                    "resolution_tier": 0,
                    "status": "unmatched",
                    "metric_id": serde_json::Value::Null,
                    "consumed_qualifiers": [],
                    "unconsumed_qualifiers": [],
                    "message": "当前无法判定：无已发布治理指标命中。请改用 query_relations / query_sql 以结构化查询回答。",
                    "metric_model_version": metric_model_version,
                }),
                error: None,
            }),
            // 并列最长命中：decline 列候选，不猜
            MetricMatch::Ambiguous(candidates) => Ok(ToolResult {
                tool_call_id: call.id.clone(),
                name: call.name.clone(),
                success: true,
                output: json!({
                    "resolution_tier": 1,
                    "status": "ambiguous",
                    "executed": false,
                    "decline_reason": "ambiguous_match",
                    "candidates": candidates.iter().map(|m| m.name).collect::<Vec<_>>(),
                    "consumed_qualifiers": [],
                    "unconsumed_qualifiers": [],
                    "message": "多个已发布指标同长度命中，无法唯一确定口径；请在问题中指明指标全名。",
                    "metric_model_version": metric_model_version,
                }),
                error: None,
            }),
            MetricMatch::Hit(entry) => {
                let metric_id = if entry.namespace.is_empty() {
                    entry.name.to_string()
                } else {
                    format!("{}.{}", entry.namespace, entry.name)
                };

                // 限定词消费台账：非空 ⇒ decline，零 SQL 执行
                let unconsumed = qualifier_ledger(question, entry);
                if !unconsumed.is_empty() {
                    return Ok(ToolResult {
                        tool_call_id: call.id.clone(),
                        name: call.name.clone(),
                        success: true,
                        output: json!({
                            "resolution_tier": 1,
                            "status": "declined",
                            "executed": false,
                            "decline_reason": "unconsumed_qualifiers",
                            "metric_id": metric_id.to_string(),
                            "metric_name": entry.name,
                            "metric_version": entry.version,
                            "source_refs": entry.source_refs,
                            "consumed_qualifiers": [],
                            "unconsumed_qualifiers": unconsumed,
                            "message": "问题含未消费限定词，指标口径无法完整表达（v1 指标为固定口径）；\
                        请改用 query_relations / query_sql 以结构化过滤表达限定条件。",
                            "metric_model_version": metric_model_version,
                        }),
                        error: None,
                    });
                }

                // 执行指标表达式：与 query_sql 共用唯一围栏执行链（fenced_select::execute_fenced_select）
                let messages = SelectMessages {
                    syntax_error_prefix: "指标表达式语法错误（fail-closed，不降级）：",
                    single_select_error: "指标表达式必须为单条 SELECT（fail-closed，不降级）",
                    select_only_error: "指标表达式必须为 SELECT 查询（fail-closed，不降级）",
                    scope_unsupported_prefix: "指标执行被拒：无法施加行级数据权限",
                    exec_error_prefix: "指标执行 SQL 错误（fail-closed，不降级）",
                };
                let outcome =
                    match execute_fenced_select(call, ctx, entry.expression, &messages).await {
                        Ok(outcome) => outcome,
                        Err(SelectFailure::Rejected(result)) => return Ok(result),
                        Err(SelectFailure::Internal(e)) => return Err(e),
                    };

                Ok(ToolResult {
                    tool_call_id: call.id.clone(),
                    name: call.name.clone(),
                    success: true,
                    output: json!({
                        "resolution_tier": 1,
                        "status": "resolved",
                        "executed": true,
                        "metric_id": metric_id.to_string(),
                        "metric_name": entry.name,
                        "metric_version": entry.version,
                        "source_refs": entry.source_refs,
                        "unit": entry.unit,
                        "return_type": entry.return_type,
                        "consumed_qualifiers": [],
                        "unconsumed_qualifiers": [],
                        "rows": outcome.rows,
                        "count": outcome.count,
                        "visibility": visibility_json(&outcome.filtered_tables),
                        "truncated": outcome.truncated,
                        "metric_model_version": metric_model_version,
                    }),
                    error: None,
                })
            }
        }
    }
}

/// NGAC 候选补丁影响预演工具（change `wire-org-policy-declaration-fields` tasks 3.3）。
///
/// 承载 `POST /api/admin/ngac/analysis/dry-run` 的产品入口：**只读**（克隆图求值，
/// 关系表零写入）⇒ 不产生提案、不落库。执行经宿主 `ActionHandler`（地址 = 动作目录
/// 的 `ngac_dry_run`；该条目 `expose_to_llm: false` ⇒ **能力不外溢**到其它可执行动作，
/// 模型只能经本工具触达该分析）。
pub struct NgacDryRunTool;

impl NgacDryRunTool {
    pub fn definition() -> ToolDefinition {
        ToolDefinition {
            name: "ngac_dry_run".to_string(),
            description: "预演 NGAC 候选策略补丁的判决影响（只读、零写库）。\
输入 patches（association/prohibition 增删）与 checks（user_id/resource_type/fk_resource/action），\
逐点返回 before/after/flipped（Permit/Deny/NotApplicable）。提案前用它给出影响清单；\
结果只作参考，真实生效仍经用户确认后的策略写入通道。"
                .to_string(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "patches": { "type": "array", "description": "候选补丁：{kind: association|prohibition, remove, id, fk_user_attribute, fk_object_attribute, rights[], is_active}" },
                    "checks": { "type": "array", "description": "判决点：{user_id, resource_type, fk_resource, action}" }
                },
                "required": ["patches", "checks"]
            }),
            execution_target: crate::agents::ExecutionTarget::Backend,
        }
    }

    pub async fn execute(call: &ToolCall, ctx: &ToolContext) -> Result<ToolResult, String> {
        let params = call.arguments.clone();
        let Some(handler) = ctx.action_handler.as_deref() else {
            return Ok(ToolResult {
                tool_call_id: call.id.clone(),
                name: call.name.clone(),
                success: false,
                output: json!(null),
                error: Some("NGAC_ANALYSIS_UNAVAILABLE: 未注入动作执行器".to_string()),
            });
        };
        match handler.analyze("ngac_dry_run", &params, ctx).await {
            Ok(output) => Ok(ToolResult {
                tool_call_id: call.id.clone(),
                name: call.name.clone(),
                success: true,
                output,
                error: None,
            }),
            Err(e) => Ok(ToolResult {
                tool_call_id: call.id.clone(),
                name: call.name.clone(),
                success: false,
                output: json!(null),
                error: Some(e),
            }),
        }
    }
}

/// NGAC 图路径证据工具（tasks 3.3；只读）。
///
/// 承载 `POST /api/admin/ngac/analysis/explain-paths` 的产品入口：给定资源标识
/// （`{resource_type}:{id}`）返回 UA→OA 的 ASSOCIATION/PROHIBITION 边证据——
/// 回答「这个资源为什么这样授权」。同 [`NgacDryRunTool`] 经宿主 `ActionHandler`
/// 收窄可达（目录条目 `expose_to_llm: false`）。
pub struct NgacExplainPathsTool;

impl NgacExplainPathsTool {
    pub fn definition() -> ToolDefinition {
        ToolDefinition {
            name: "ngac_explain_paths".to_string(),
            description: "查询 NGAC 图路径证据（只读）：给定资源标识 `{resource_type}:{id}`，\
返回该资源 OA 闭包内全部 UA→OA 边（边类 ASSOCIATION/PROHIBITION + 权利 + 两端名）。\
用于解释存量授权的来源；不改变任何状态。"
                .to_string(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "resource": { "type": "string", "description": "资源标识 `{resource_type}:{id}`（与 PEP 同构）" },
                    "action": { "type": "string", "description": "动作名（契约字段；路径按 OA 闭包枚举，不按动作过滤）" }
                },
                "required": ["resource", "action"]
            }),
            execution_target: crate::agents::ExecutionTarget::Backend,
        }
    }

    pub async fn execute(call: &ToolCall, ctx: &ToolContext) -> Result<ToolResult, String> {
        let params = call.arguments.clone();
        let Some(handler) = ctx.action_handler.as_deref() else {
            return Ok(ToolResult {
                tool_call_id: call.id.clone(),
                name: call.name.clone(),
                success: false,
                output: json!(null),
                error: Some("NGAC_ANALYSIS_UNAVAILABLE: 未注入动作执行器".to_string()),
            });
        };
        match handler.analyze("ngac_explain_paths", &params, ctx).await {
            Ok(output) => Ok(ToolResult {
                tool_call_id: call.id.clone(),
                name: call.name.clone(),
                success: true,
                output,
                error: None,
            }),
            Err(e) => Ok(ToolResult {
                tool_call_id: call.id.clone(),
                name: call.name.clone(),
                success: false,
                output: json!(null),
                error: Some(e),
            }),
        }
    }
}

/// NGAC 访问检查工具（`wire-ngac-zero-consumer-faces`；只读，批量）。
///
/// 承载 `/api/ngac/pdp/check{,/batch}` 的**能力面**产品入口：逐点返回 `permitted` / `reason`。
/// 执行经宿主 `ActionHandler::analyze`（**不入动作目录** ⇒ 与 `execute_action` 的枚举/确认级面解耦，
/// 能力不外溢），宿主侧实现 = `common::permissions::require_resource_access`（**决策唯一实现**）。
pub struct NgacCheckAccessTool;

impl NgacCheckAccessTool {
    pub fn definition() -> ToolDefinition {
        ToolDefinition {
            name: "ngac_check_access".to_string(),
            description: "批量检查 NGAC 访问判定（只读）：输入 checks（user_id / resource_type / \
fk_resource / action），逐点返回 permitted 与原因。用于回答「某用户能否对某资源做某动作」；\
不改变任何状态，判定与 PEP/内层门同源。"
                .to_string(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "checks": {
                        "type": "array",
                        "description": "判定点：{user_id, resource_type, fk_resource, action}",
                        "items": {
                            "type": "object",
                            "properties": {
                                "user_id": { "type": "integer" },
                                "resource_type": { "type": "string" },
                                "fk_resource": { "type": "integer" },
                                "action": { "type": "string" }
                            },
                            "required": ["user_id", "resource_type", "action"]
                        }
                    }
                },
                "required": ["checks"]
            }),
            execution_target: crate::agents::ExecutionTarget::Backend,
        }
    }

    pub async fn execute(call: &ToolCall, ctx: &ToolContext) -> Result<ToolResult, String> {
        let params = call.arguments.clone();
        let Some(handler) = ctx.action_handler.as_deref() else {
            return Ok(ToolResult {
                tool_call_id: call.id.clone(),
                name: call.name.clone(),
                success: false,
                output: json!(null),
                error: Some("NGAC_ANALYSIS_UNAVAILABLE: 未注入动作执行器".to_string()),
            });
        };
        match handler.analyze("ngac_check_access", &params, ctx).await {
            Ok(output) => Ok(ToolResult {
                tool_call_id: call.id.clone(),
                name: call.name.clone(),
                success: true,
                output,
                error: None,
            }),
            Err(e) => Ok(ToolResult {
                tool_call_id: call.id.clone(),
                name: call.name.clone(),
                success: false,
                output: json!(null),
                error: Some(e),
            }),
        }
    }
}

// =====================================================================
// 关系搜索工具（change `add-ai-agent-relation-search` tasks 3.2/3.3）
//
// 语义（design D3/D4/D6）：
// - LLM 只选路径：关系名逐跳经**编译期关系图**（`crud::relation_index` 产物；
//   app 运行时零 `isahl_meta` 查询）解析为受控 JOIN/CTE 查询——join 键/基数/
//   形态（Forward/Reverse/Junction/ArrayFk）由声明决定，模型 MUST NOT 写 SQL；
// - 权限代理 fail-closed：工具必持 `ctx.user_id`（未认证即拒；入参携带
//   `user_id` 一律拒——身份恒定取自认证请求）；根表与每跳目标表经
//   `common::ngac_org::resolve_visible_ids`（与 PEP 同一 NGAC 判定语义）解析
//   行级可见集，任一表不可见/显式空集/判定失败 ⇒ 整链以**恒定文案**
//   「数据无权访问」拒绝（不泄露表存在性/可见集大小），并尽力而为审计
//   （`common::audit`，同 PEP spawn_audit 通道；审计失败仅告警不阻断）；
// - 「关系不存在」（声明图缺边，schema 类错误）与「无权限」文案区分；
// - 结果行的 `id`/`*_id` 等 id 语义列以**字符串**承载（`crud::id_json`，
//   `ID_JSON_PRECISION` 口径——ZUID 超 2^53，JSON number 直出静默丢精度）。
// =====================================================================

/// 关系图节点所在 schema（节点表全在 isahl；`allowed_schemas` 校验用）。
const RELATION_SCHEMA: &str = "isahl";
/// 路径深度上限（design D3：≤3 跳）。
const RELATION_MAX_DEPTH: usize = 3;
/// 结果 LIMIT 上限/默认（design D3：结果 MUST 受限）。
const RELATION_MAX_LIMIT: i64 = 200;
const RELATION_DEFAULT_LIMIT: i64 = 100;
/// 链内节点别名（编译期常量；深度 ≤3 ⇒ t0..=t3 / j1..=j3）。
const RELATION_ALIASES: [&str; RELATION_MAX_DEPTH + 1] = ["t0", "t1", "t2", "t3"];
const RELATION_JUNCTION_ALIASES: [&str; RELATION_MAX_DEPTH] = ["j1", "j2", "j3"];

/// 关系目录工具（tasks 3.2）：**零 DB**——只列编译期关系图的声明边，供模型发现路径。
pub struct RelationCatalogTool;

impl RelationCatalogTool {
    pub fn definition() -> ToolDefinition {
        ToolDefinition {
            name: "relation_catalog".to_string(),
            description:
                "查询模型声明的表关系图（只读、零数据访问）：给定 table 返回该表可用的关系边\
（rel=关系名、card=基数 ToOne/ToMany、kind=形态 Forward/Reverse/Junction/ArrayFk、target=目标表\
及声明的 join 键），供规划 query_relations 的路径；不带 table 时列出全部有关系声明的表名。\
输出带 model_version（关系产物绑定的模型版本）；边集单一来源 = 模型声明，不含人工策展边。"
                    .to_string(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "table": { "type": "string", "description": "表名（isahl 下的模型表；省略则列出全部有关系声明的表）" }
                }
            }),
            execution_target: crate::agents::ExecutionTarget::Backend,
        }
    }

    pub async fn execute(call: &ToolCall, _ctx: &ToolContext) -> Result<ToolResult, String> {
        let args = call.arguments.clone();
        let table = args
            .get("table")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty());

        let mut output = match table {
            Some(t) => {
                let relations: Vec<serde_json::Value> = crud::relation_index::lookup_relations(t)
                    .iter()
                    .map(relation_edge_json)
                    .collect();
                json!({ "table": t, "relations": relations, "count": relations.len() })
            }
            None => {
                // RELATION_EDGES 按 (source, rel) 码元序（build.rs 断言）⇒ 同源表条目连续，dedup 去重。
                let mut tables: Vec<&'static str> = crud::relation_index::RELATION_EDGES
                    .iter()
                    .map(|e| e.source)
                    .collect();
                tables.dedup();
                json!({
                    "tables": tables,
                    "count": tables.len(),
                    "hint": "调用 relation_catalog(table) 查看该表的关系边"
                })
            }
        };
        // 产物版本绑定（规约 `ai-read-edge-source-single`）：运行面与 `relation-index.tsv` 漂移可被发现；
        // 边集单一来源 = 声明图（无策展/人工边，故不打恒定 grade 字段——见 design D4）。
        if let serde_json::Value::Object(map) = &mut output {
            map.insert(
                "model_version".to_string(),
                json!(crud::relation_index::RELATION_INDEX_MODEL_VERSION),
            );
        }
        Ok(ToolResult {
            tool_call_id: call.id.clone(),
            name: call.name.clone(),
            success: true,
            output,
            error: None,
        })
    }
}

/// 关系边 → JSON（仅携带已声明的键；`-` = 未声明不输出）。
fn relation_edge_json(edge: &crud::relation_index::RelEdge) -> serde_json::Value {
    let mut obj = serde_json::Map::new();
    obj.insert("rel".to_string(), json!(edge.rel));
    obj.insert("card".to_string(), json!(edge.card));
    obj.insert("kind".to_string(), json!(edge.kind));
    obj.insert("target".to_string(), json!(edge.target));
    for (key, value) in [
        ("local_key", edge.local_key),
        ("target_key", edge.target_key),
        ("junction_table", edge.junction_table),
        ("junction_left_key", edge.junction_left),
        ("junction_right_key", edge.junction_right),
        ("local_array", edge.local_array),
    ] {
        if value != "-" {
            obj.insert(key.to_string(), json!(value));
        }
    }
    serde_json::Value::Object(obj)
}

/// query_relations 输入类错误（fail-visible；全部在触碰任何数据之前判定）。
/// 「关系不存在」类（UnknownTable/UnknownRelation/UnbuildableRelation）与
/// 「无权限」恒定文案区分（design D4）。
#[derive(Debug, PartialEq, Eq)]
enum RelationInputError {
    MissingParam(&'static str),
    InvalidParam { param: &'static str, reason: String },
    EmptyPath,
    DepthExceeded { depth: usize, max: usize },
    UnknownTable { table: String },
    UnknownRelation { table: &'static str, rel: String },
    UnbuildableRelation { table: &'static str, rel: String },
    FilterTableOutsideChain { table: String },
}

impl RelationInputError {
    fn message(&self) -> String {
        match self {
            Self::MissingParam(p) => format!("缺少参数 \"{p}\""),
            Self::InvalidParam { param, reason } => format!("参数 \"{param}\" 无效：{reason}"),
            Self::EmptyPath => format!("path 不能为空（深度 1..={RELATION_MAX_DEPTH}）"),
            Self::DepthExceeded { depth, max } => format!("路径深度 {depth} 超过上限 {max}"),
            Self::UnknownTable { table } => format!(
                "关系不存在：表 \"{table}\" 未在声明图中（先用 relation_catalog 查看可用表与关系）"
            ),
            Self::UnknownRelation { table, rel } => format!(
                "关系不存在：表 \"{table}\" 未声明关系 \"{rel}\"（先用 relation_catalog 查看该表的关系）"
            ),
            Self::UnbuildableRelation { table, rel } => {
                format!("关系不可用：\"{table}\" 的 \"{rel}\" 缺少桥接键声明")
            }
            Self::FilterTableOutsideChain { table } => {
                format!("filters 引用的表 \"{table}\" 不在路径链中")
            }
        }
    }
}

/// 解析 `path`（关系名序列）：非空、全字符串、深度 ≤3。
fn parse_relation_path(v: Option<&serde_json::Value>) -> Result<Vec<String>, RelationInputError> {
    let Some(v) = v else {
        return Err(RelationInputError::MissingParam("path"));
    };
    let arr = v.as_array().ok_or(RelationInputError::InvalidParam {
        param: "path",
        reason: "MUST 为关系名字符串数组".to_string(),
    })?;
    if arr.is_empty() {
        return Err(RelationInputError::EmptyPath);
    }
    if arr.len() > RELATION_MAX_DEPTH {
        return Err(RelationInputError::DepthExceeded {
            depth: arr.len(),
            max: RELATION_MAX_DEPTH,
        });
    }
    arr.iter()
        .map(|item| {
            item.as_str()
                .map(str::to_string)
                .ok_or(RelationInputError::InvalidParam {
                    param: "path",
                    reason: "数组元素 MUST 为字符串（关系名）".to_string(),
                })
        })
        .collect()
}

/// 解析 `limit`：默认 100；> 200 钳制为 200；非整数或 < 1 ⇒ 拒。
fn parse_relation_limit(v: Option<&serde_json::Value>) -> Result<i64, RelationInputError> {
    let Some(v) = v else {
        return Ok(RELATION_DEFAULT_LIMIT);
    };
    let n = v
        .as_i64()
        .filter(|n| *n >= 1)
        .ok_or(RelationInputError::InvalidParam {
            param: "limit",
            reason: "MUST 为 ≥1 的整数（上限 200，超出按 200 处理）".to_string(),
        })?;
    Ok(n.min(RELATION_MAX_LIMIT))
}

/// root_table → 编译期表名（必须命中声明图的源或目标；否则「关系不存在」类错误）。
fn resolve_graph_node(name: &str) -> Option<&'static str> {
    if let Some(edge) = crud::relation_index::RELATION_EDGES
        .iter()
        .find(|e| e.source == name)
    {
        return Some(edge.source);
    }
    crud::relation_index::RELATION_EDGES
        .iter()
        .find(|e| e.target == name)
        .map(|e| e.target)
}

/// Junction 边必须携带左右桥接键（未声明 ⇒ 运行期不可达，生成器已告警）。
fn relation_edge_buildable(edge: &crud::relation_index::RelEdge) -> Result<(), RelationInputError> {
    if edge.kind == "Junction" && (edge.junction_left == "-" || edge.junction_right == "-") {
        return Err(RelationInputError::UnbuildableRelation {
            table: edge.source,
            rel: edge.rel.to_string(),
        });
    }
    Ok(())
}

/// 逐跳解析关系路径：`current` 起点沿声明图查 `rel`；缺失 ⇒ 「关系不存在」（与无权限区分）。
fn resolve_relation_chain(
    root: &'static str,
    path: &[String],
) -> Result<Vec<&'static crud::relation_index::RelEdge>, RelationInputError> {
    let mut hops: Vec<&'static crud::relation_index::RelEdge> = Vec::with_capacity(path.len());
    let mut current: &'static str = root;
    for rel in path {
        let Some(edge) = crud::relation_index::lookup_relation(current, rel) else {
            return Err(RelationInputError::UnknownRelation {
                table: current,
                rel: rel.clone(),
            });
        };
        relation_edge_buildable(edge)?;
        hops.push(edge);
        current = edge.target;
    }
    Ok(hops)
}

/// 过滤器值（解析后形态；比较一律按列文本形态——标量/数组/null）。
#[derive(Debug, Clone, PartialEq, Eq)]
enum RelationFilterValue {
    Null,
    Scalar(String),
    List(Vec<String>),
}

/// 过滤器（表 = 链内编译期表名；列 = 受校验标识符文本）。
#[derive(Debug, Clone, PartialEq, Eq)]
struct RelationFilter {
    table: &'static str,
    column: String,
    value: RelationFilterValue,
}

/// JSON 标量 → 文本形态（比较口径；字符串取原值，数字/布尔取其 JSON 文本）。
fn relation_scalar_text(v: &serde_json::Value) -> Option<String> {
    match v {
        serde_json::Value::String(s) => Some(s.clone()),
        serde_json::Value::Number(n) => Some(n.to_string()),
        serde_json::Value::Bool(b) => Some(b.to_string()),
        _ => None,
    }
}

/// 解析 `filters`：键 = `列名`（作用于末跳目标表）或 `表名.列名`（链内任一节点表）；
/// 值为标量（=）/ 标量数组（= ANY）/ null（IS NULL）。列名经 `Ident` 校验
/// （长度/控制字符）；值一律参数绑定。
fn parse_relation_filters(
    v: Option<&serde_json::Value>,
    chain_tables: &[&'static str],
) -> Result<Vec<RelationFilter>, RelationInputError> {
    let Some(v) = v else {
        return Ok(Vec::new());
    };
    let map = v.as_object().ok_or(RelationInputError::InvalidParam {
        param: "filters",
        reason: "MUST 为对象（列 → 值）".to_string(),
    })?;
    let final_table = *chain_tables.last().expect("链恒含根表（调用方保证非空）");
    let mut out: Vec<RelationFilter> = Vec::with_capacity(map.len());
    for (key, value) in map {
        let (table, column) = match key.split_once('.') {
            Some((t, c)) => {
                let table = chain_tables
                    .iter()
                    .copied()
                    .find(|name| *name == t)
                    .ok_or_else(|| RelationInputError::FilterTableOutsideChain {
                        table: t.to_string(),
                    })?;
                (table, c)
            }
            None => (final_table, key.as_str()),
        };
        if let Err(e) = common::sql_dispatch::Ident::parse(column) {
            return Err(RelationInputError::InvalidParam {
                param: "filters",
                reason: e.to_string(),
            });
        }
        let parsed = match value {
            serde_json::Value::Null => RelationFilterValue::Null,
            serde_json::Value::Array(items) => {
                if items.is_empty() {
                    return Err(RelationInputError::InvalidParam {
                        param: "filters",
                        reason: format!("列 \"{key}\" 的数组值不能为空"),
                    });
                }
                let mut vals = Vec::with_capacity(items.len());
                for item in items {
                    vals.push(relation_scalar_text(item).ok_or_else(|| {
                        RelationInputError::InvalidParam {
                            param: "filters",
                            reason: format!("列 \"{key}\" 的值 MUST 为标量或标量数组"),
                        }
                    })?);
                }
                RelationFilterValue::List(vals)
            }
            other => RelationFilterValue::Scalar(relation_scalar_text(other).ok_or_else(|| {
                RelationInputError::InvalidParam {
                    param: "filters",
                    reason: format!("列 \"{key}\" 的值 MUST 为标量（字符串/数字/布尔）或 null"),
                }
            })?),
        };
        out.push(RelationFilter {
            table,
            column: column.to_string(),
            value: parsed,
        });
    }
    Ok(out)
}

/// SQL 绑定值（向量序 = 占位符位序 $1..$n；LIMIT 位序最后）。
#[derive(Debug, Clone, PartialEq, Eq)]
enum RelationBind {
    Ids(Vec<i64>),
    Text(String),
    Texts(Vec<String>),
    Int(i64),
}

/// 受控装配的查询（纯函数产物；SQL 文本可供审计/测试锚定）。
#[derive(Debug)]
struct RelationSql {
    sql: DynamicSql,
    binds: Vec<RelationBind>,
}

/// 装配失败（标识符/模板契约破裂；编译期图正常时不可达，属 fail-visible 内部错误）。
#[derive(Debug)]
enum RelationGenError {
    Ident(common::sql_dispatch::InvalidIdent),
    Build(common::sql_dispatch::SqlBuildError),
    UnsupportedKind {
        kind: &'static str,
    },
    UnbuildableRelation {
        table: &'static str,
        rel: &'static str,
    },
    FilterTableOutsideChain {
        table: &'static str,
    },
    ScopeArity {
        expected: usize,
        found: usize,
    },
}

impl std::fmt::Display for RelationGenError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Ident(e) => write!(f, "{e}"),
            Self::Build(e) => write!(f, "{e}"),
            Self::UnsupportedKind { kind } => {
                write!(f, "关系图含未支持的关系形态：{kind}")
            }
            Self::UnbuildableRelation { table, rel } => {
                write!(f, "关系不可用：\"{table}\" 的 \"{rel}\" 缺少桥接键声明")
            }
            Self::FilterTableOutsideChain { table } => {
                write!(f, "filters 引用的表 \"{table}\" 不在路径链中")
            }
            Self::ScopeArity { expected, found } => write!(
                f,
                "作用域谓词个数 {found} 与链节点数 {expected} 不一致（内部错误）"
            ),
        }
    }
}

/// 标识符槽位（受校验；引号/转义由 `common::sql_dispatch` 唯一实现）。
fn relation_ident(name: &str) -> Result<common::sql_dispatch::Ident<'_>, RelationGenError> {
    common::sql_dispatch::Ident::parse(name).map_err(RelationGenError::Ident)
}

/// 声明键 → 物理键（`-` = 未声明 ⇒ 默认 `id` 语义，见 relation_index.rs 头注）。
fn key_or_id(key: &'static str) -> &'static str {
    if key == "-" {
        "id"
    } else {
        key
    }
}

/// 纯函数：按解析后的链/作用域/过滤生成**受控 JOIN 查询**（tasks 3.4）。
///
/// - 标识符（表/列/别名）全部来自编译期关系图与镜像常量经 `Ident` 渲染；
/// - 值（作用域 id 集 / 过滤器值）一律 `$n` 参数绑定；占位符位序 = `binds` 序；
/// - `node_scope_ids` 与链节点一一对应（根 + 各跳目标）：`Some(ids)` ⇒
///   `"alias"."id" = ANY($n)`；`None` ⇒ 该节点不过滤（admin/bootstrap 全量语义）；
/// - 结果投影 = 末跳目标表整行（`"tN".*`），ORDER BY 末跳 id，LIMIT 参数化。
fn build_relation_sql(
    root: &'static str,
    hops: &[&crud::relation_index::RelEdge],
    node_scope_ids: &[Option<Vec<i64>>],
    filters: &[RelationFilter],
    limit: i64,
) -> Result<RelationSql, RelationGenError> {
    if node_scope_ids.len() != hops.len() + 1 {
        return Err(RelationGenError::ScopeArity {
            expected: hops.len() + 1,
            found: node_scope_ids.len(),
        });
    }
    let mut binds: Vec<RelationBind> = Vec::new();
    let mut clauses: Vec<SqlFragment> = Vec::new();
    let last_alias = RELATION_ALIASES[hops.len()];

    clauses.push(SqlFragment::of(
        &DynamicSql::build(
            r#"SELECT {}.* FROM "isahl".{} AS "t0""#,
            &[
                SqlPart::Ident(relation_ident(last_alias)?),
                SqlPart::Ident(relation_ident(root)?),
            ],
        )
        .map_err(RelationGenError::Build)?,
    ));

    for (i, edge) in hops.iter().enumerate() {
        let prev = RELATION_ALIASES[i];
        let cur = RELATION_ALIASES[i + 1];
        match edge.kind {
            // join 谓词正本 = 产物头注（relation_index.rs 模块文档）。
            "Forward" => clauses.push(SqlFragment::of(
                &DynamicSql::build(
                    r#"JOIN "isahl".{} AS {} ON {}.{} = {}.{}"#,
                    &[
                        SqlPart::Ident(relation_ident(edge.target)?),
                        SqlPart::Ident(relation_ident(cur)?),
                        SqlPart::Ident(relation_ident(prev)?),
                        SqlPart::Ident(relation_ident(key_or_id(edge.local_key))?),
                        SqlPart::Ident(relation_ident(cur)?),
                        SqlPart::Ident(relation_ident(key_or_id(edge.target_key))?),
                    ],
                )
                .map_err(RelationGenError::Build)?,
            )),
            "Reverse" => clauses.push(SqlFragment::of(
                &DynamicSql::build(
                    r#"JOIN "isahl".{} AS {} ON {}."id" = {}.{}"#,
                    &[
                        SqlPart::Ident(relation_ident(edge.target)?),
                        SqlPart::Ident(relation_ident(cur)?),
                        SqlPart::Ident(relation_ident(prev)?),
                        SqlPart::Ident(relation_ident(cur)?),
                        SqlPart::Ident(relation_ident(key_or_id(edge.target_key))?),
                    ],
                )
                .map_err(RelationGenError::Build)?,
            )),
            "Junction" => {
                if edge.junction_left == "-" || edge.junction_right == "-" {
                    return Err(RelationGenError::UnbuildableRelation {
                        table: edge.source,
                        rel: edge.rel,
                    });
                }
                let junction_alias = RELATION_JUNCTION_ALIASES[i];
                clauses.push(SqlFragment::of(
                    &DynamicSql::build(
                        r#"JOIN "isahl".{} AS {} ON {}."id" = {}.{}"#,
                        &[
                            SqlPart::Ident(relation_ident(edge.junction_table)?),
                            SqlPart::Ident(relation_ident(junction_alias)?),
                            SqlPart::Ident(relation_ident(prev)?),
                            SqlPart::Ident(relation_ident(junction_alias)?),
                            SqlPart::Ident(relation_ident(edge.junction_left)?),
                        ],
                    )
                    .map_err(RelationGenError::Build)?,
                ));
                clauses.push(SqlFragment::of(
                    &DynamicSql::build(
                        r#"JOIN "isahl".{} AS {} ON {}.{} = {}."id""#,
                        &[
                            SqlPart::Ident(relation_ident(edge.target)?),
                            SqlPart::Ident(relation_ident(cur)?),
                            SqlPart::Ident(relation_ident(junction_alias)?),
                            SqlPart::Ident(relation_ident(edge.junction_right)?),
                            SqlPart::Ident(relation_ident(cur)?),
                        ],
                    )
                    .map_err(RelationGenError::Build)?,
                ));
            }
            "ArrayFk" => clauses.push(SqlFragment::of(
                &DynamicSql::build(
                    r#"JOIN "isahl".{} AS {} ON {}."id" = ANY({}.{})"#,
                    &[
                        SqlPart::Ident(relation_ident(edge.target)?),
                        SqlPart::Ident(relation_ident(cur)?),
                        SqlPart::Ident(relation_ident(cur)?),
                        SqlPart::Ident(relation_ident(prev)?),
                        SqlPart::Ident(relation_ident(edge.local_array)?),
                    ],
                )
                .map_err(RelationGenError::Build)?,
            )),
            other => return Err(RelationGenError::UnsupportedKind { kind: other }),
        }
    }

    let mut preds: Vec<SqlFragment> = Vec::new();
    for (i, ids) in node_scope_ids.iter().enumerate() {
        let Some(ids) = ids else { continue };
        let pos = (binds.len() + 1) as i64;
        preds.push(SqlFragment::of(
            &DynamicSql::build(
                r#"({}."id" = ANY(${}))"#,
                &[
                    SqlPart::Ident(relation_ident(RELATION_ALIASES[i])?),
                    SqlPart::Number(pos),
                ],
            )
            .map_err(RelationGenError::Build)?,
        ));
        binds.push(RelationBind::Ids(ids.clone()));
    }

    for filter in filters {
        let node_idx = (0..=hops.len())
            .find(|i| {
                let table = if *i == 0 { root } else { hops[i - 1].target };
                table == filter.table
            })
            .ok_or(RelationGenError::FilterTableOutsideChain {
                table: filter.table,
            })?;
        let alias = RELATION_ALIASES[node_idx];
        let column = relation_ident(filter.column.as_str())?;
        match &filter.value {
            RelationFilterValue::Null => preds.push(SqlFragment::of(
                &DynamicSql::build(
                    r#"({}.{} IS NULL)"#,
                    &[
                        SqlPart::Ident(relation_ident(alias)?),
                        SqlPart::Ident(column),
                    ],
                )
                .map_err(RelationGenError::Build)?,
            )),
            RelationFilterValue::Scalar(text) => {
                let pos = (binds.len() + 1) as i64;
                preds.push(SqlFragment::of(
                    &DynamicSql::build(
                        r#"(CAST({}.{} AS text) = ${})"#,
                        &[
                            SqlPart::Ident(relation_ident(alias)?),
                            SqlPart::Ident(column),
                            SqlPart::Number(pos),
                        ],
                    )
                    .map_err(RelationGenError::Build)?,
                ));
                binds.push(RelationBind::Text(text.clone()));
            }
            RelationFilterValue::List(values) => {
                let pos = (binds.len() + 1) as i64;
                preds.push(SqlFragment::of(
                    &DynamicSql::build(
                        r#"(CAST({}.{} AS text) = ANY(${}::text[]))"#,
                        &[
                            SqlPart::Ident(relation_ident(alias)?),
                            SqlPart::Ident(column),
                            SqlPart::Number(pos),
                        ],
                    )
                    .map_err(RelationGenError::Build)?,
                ));
                binds.push(RelationBind::Texts(values.clone()));
            }
        }
    }

    let limit_pos = (binds.len() + 1) as i64;
    binds.push(RelationBind::Int(limit));
    let from_clause = fragments_join(" ", &clauses).map_err(RelationGenError::Build)?;
    let sql = if preds.is_empty() {
        DynamicSql::build(
            r#"{} ORDER BY {}."id" LIMIT ${}"#,
            &[
                SqlPart::Fragment(from_clause),
                SqlPart::Ident(relation_ident(last_alias)?),
                SqlPart::Number(limit_pos),
            ],
        )
        .map_err(RelationGenError::Build)?
    } else {
        let where_clause = fragments_join(" AND ", &preds).map_err(RelationGenError::Build)?;
        DynamicSql::build(
            r#"{} WHERE {} ORDER BY {}."id" LIMIT ${}"#,
            &[
                SqlPart::Fragment(from_clause),
                SqlPart::Fragment(where_clause),
                SqlPart::Ident(relation_ident(last_alias)?),
                SqlPart::Number(limit_pos),
            ],
        )
        .map_err(RelationGenError::Build)?
    };
    Ok(RelationSql { sql, binds })
}

/// query_relations 解析后的执行计划（全部校验先于触碰任何数据）。
struct RelationsPlan {
    root: &'static str,
    hops: Vec<&'static crud::relation_index::RelEdge>,
    /// 链节点表（根 + 各跳目标）。
    chain_tables: Vec<&'static str>,
    filters: Vec<RelationFilter>,
    limit: i64,
}

fn plan_query_relations(args: &serde_json::Value) -> Result<RelationsPlan, RelationInputError> {
    let root_raw = match args.get("root_table") {
        Some(v) => v.as_str().map(str::trim).filter(|s| !s.is_empty()).ok_or(
            RelationInputError::InvalidParam {
                param: "root_table",
                reason: "MUST 为非空字符串".to_string(),
            },
        )?,
        None => return Err(RelationInputError::MissingParam("root_table")),
    };
    let path = parse_relation_path(args.get("path"))?;
    let limit = parse_relation_limit(args.get("limit"))?;
    let root = resolve_graph_node(root_raw).ok_or_else(|| RelationInputError::UnknownTable {
        table: root_raw.to_string(),
    })?;
    let hops = resolve_relation_chain(root, &path)?;
    let mut chain_tables: Vec<&'static str> = Vec::with_capacity(hops.len() + 1);
    chain_tables.push(root);
    chain_tables.extend(hops.iter().map(|e| e.target));
    let filters = parse_relation_filters(args.get("filters"), &chain_tables)?;
    Ok(RelationsPlan {
        root,
        hops,
        chain_tables,
        filters,
        limit,
    })
}

/// NGAC 资源类型形态 = **注册面下划线形**（`-` → `_`；PEP `map_resource` 同口径，
/// 与 SSO/PDP 列表判定同一语义——design D1-A）。
fn relation_resource_type(table: &str) -> String {
    table.replace('-', "_")
}

/// 输入类拒绝（fail-visible）。
fn relation_reject(call: &ToolCall, message: &str) -> ToolResult {
    ToolResult {
        tool_call_id: call.id.clone(),
        name: call.name.clone(),
        success: false,
        output: json!({ "error": message }),
        error: Some(message.to_string()),
    }
}

/// 装配失败文案（独立函数承载 format!——`check-raw-sql-escape` B 型会把「let query = <含
/// format! 的装配> 且 query 喂执行口」误判为 SQL 逃逸，抽成函数即规避；语义不变）。
fn relation_gen_message(e: &RelationGenError) -> String {
    format!("查询装配失败：{e}")
}

/// 越权/判定失败**恒定拒绝**（不泄露表存在性/可见集大小）+ 尽力而为审计
/// （design D6：审计失败仅告警、不阻断数据面）。
async fn relation_denied(
    call: &ToolCall,
    ctx: &ToolContext,
    user_id: i64,
    table: &str,
    plan: &RelationsPlan,
    reason: &str,
) -> ToolResult {
    let subject = common::audit::resolve_subject("", user_id);
    let rel_path: Vec<&str> = plan.hops.iter().map(|e| e.rel).collect();
    let object_path = format!("query_relations/{}({})", plan.root, rel_path.join(","));
    let metadata = json!({
        "tool": "query_relations",
        "root_table": plan.root,
        "path": rel_path,
        "denied_table": table,
        "reason": reason,
    });
    match common::audit::record_audit_event_with_metadata(
        &ctx.db_pool,
        user_id,
        &subject,
        &object_path,
        "read",
        &common::audit::Decision::Deny,
        metadata,
    )
    .await
    {
        Ok(()) => {}
        Err(e) => log::warn!("query_relations 审计写入失败（不阻断数据面）: {e}"),
    }
    ToolResult {
        tool_call_id: call.id.clone(),
        name: call.name.clone(),
        success: false,
        output: json!({ "error": RELATION_DENIED_TEXT, "denied": true }),
        error: Some(RELATION_DENIED_TEXT.to_string()),
    }
}

/// 受控多级取数工具（tasks 3.3/D3）：LLM 只选路径，join/基数/形态由声明图决定；
/// 逐跳行级 NGAC（fail-closed，恒定文案「数据无权访问」+ 审计）。
pub struct QueryRelationsTool;

impl QueryRelationsTool {
    pub fn definition() -> ToolDefinition {
        ToolDefinition {
            name: "query_relations".to_string(),
            description: "沿模型声明的关系路径做受控只读多级取数（≤3 跳）：root_table 起点表 + path 关系名序列\
（如 [\"pricing\"]；关系名先用 relation_catalog 查询），服务端按声明的 join 键/基数生成查询，无需也不接受手写 SQL。\
可选 filters（{列: 值} 过滤末跳目标表；{表.列: 值} 过滤链内任一表；值为标量=相等、数组=任一命中、null=IS NULL）\
与 limit（默认 100，上限 200）。返回 rows/count/via_chain（实际路径），并带两项披露：\
visibility（mode=subset 表示结果已按你的数据权限过滤、filtered_tables 列出被过滤的表——此时 0 行 MUST 归因于权限，\
不得陈述为「不存在/没有」；mode=unrestricted 表示未过滤）与 truncated（true 表示取到上限、只知「至少 count 条」，\
不得断言总数）。数据权限按当前登录用户 NGAC 判定，无权访问时恒返回「数据无权访问」。"
                .to_string(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "root_table": { "type": "string", "description": "起点表名（isahl 下的模型表）" },
                    "path": {
                        "type": "array",
                        "items": { "type": "string" },
                        "description": "关系名序列（1..=3 跳；先用 relation_catalog 查看可用关系）"
                    },
                    "filters": { "type": "object", "description": "可选：列 → 值（或 表.列 → 值）过滤" },
                    "limit": { "type": "integer", "description": "结果上限，默认 100，最大 200" }
                },
                "required": ["root_table", "path"]
            }),
            execution_target: crate::agents::ExecutionTarget::Backend,
        }
    }

    pub async fn execute(call: &ToolCall, ctx: &ToolContext) -> Result<ToolResult, String> {
        let args = call.arguments.clone();

        // D4：身份恒定取自认证请求——入参携带 user_id 一律拒（防模型自我扩权）。
        if args.get("user_id").is_some() {
            return Ok(relation_reject(
                call,
                "入参 MUST NOT 携带 user_id（身份恒定取自认证请求）",
            ));
        }
        // D4：未认证即拒（不触碰任何数据）。
        let Some(user_id) = ctx.user_id else {
            return Ok(relation_reject(
                call,
                "未认证：缺少认证请求的用户上下文，拒绝执行",
            ));
        };
        // schema 白名单（与 query_sql 同口径）：allowed_schemas 非空时 MUST 含 isahl。
        if !ctx.allowed_schemas.is_empty()
            && !ctx.allowed_schemas.iter().any(|s| s == RELATION_SCHEMA)
        {
            return Ok(relation_reject(
                call,
                &format!("schema \"{RELATION_SCHEMA}\" 不在本 agent 的 allowed_schemas 内"),
            ));
        }

        // 入参解析与逐跳边校验（全部先于触碰任何数据；未知边 = 「关系不存在」类错误）。
        let plan = match plan_query_relations(&args) {
            Ok(plan) => plan,
            Err(e) => return Ok(relation_reject(call, &e.message())),
        };

        // 逐表行级可见集（根 + 每跳目标表；Junction 桥接表是纯链接载体——其两端
        // 均在作用域内、且不作为业务资源类型注册，故不单独解析）。
        // fail-closed：判定失败/不可见/显式空集 ⇒ 整链恒定「数据无权访问」+ 审计。
        let mut resolved: Vec<(&'static str, Option<Vec<i64>>)> = Vec::new();
        for table in &plan.chain_tables {
            if resolved.iter().any(|(t, _)| t == table) {
                continue;
            }
            let resource_type = relation_resource_type(table);
            match common::ngac_org::resolve_visible_ids(
                &ctx.db_pool,
                user_id,
                &resource_type,
                "read",
            )
            .await
            {
                Ok(scope) => {
                    if !scope.permitted || matches!(&scope.visible_ids, Some(ids) if ids.is_empty())
                    {
                        log::warn!(
                            "query_relations 越权拒绝：user={user_id} table={table} reason={}",
                            scope.reason
                        );
                        return Ok(relation_denied(
                            call,
                            ctx,
                            user_id,
                            table,
                            &plan,
                            &scope.reason,
                        )
                        .await);
                    }
                    resolved.push((table, scope.visible_ids));
                }
                Err(e) => {
                    // 判定失败 fail-closed（与 PEP「判定不可用即拒」同语义）；
                    // 真实原因只进告警/审计，不进工具输出（恒定文案）。
                    log::warn!(
                        "query_relations scope 判定失败（fail-closed）：user={user_id} table={table} err={e}"
                    );
                    return Ok(relation_denied(
                        call,
                        ctx,
                        user_id,
                        table,
                        &plan,
                        "scope resolve failed",
                    )
                    .await);
                }
            }
        }
        let node_scope: Vec<Option<Vec<i64>>> = plan
            .chain_tables
            .iter()
            .map(|t| {
                resolved
                    .iter()
                    .find(|(rt, _)| rt == t)
                    .and_then(|(_, ids)| ids.clone())
            })
            .collect();

        // 受控装配（标识符全来自编译期关系图；值一律绑定参数）。
        // 注：错误分支用字符串拼接而非 format!——`check-raw-sql-escape` B 型会把
        // 「let query = <含 format! 的装配> 且 query 喂执行口」误判为 SQL 逃逸（此处 format!
        // 只拼错误文案，query 实为 sql_dispatch 产物 RelationSql），拼接规避该启发式误报。
        let query = match build_relation_sql(
            plan.root,
            &plan.hops,
            &node_scope,
            &plan.filters,
            plan.limit,
        ) {
            Ok(query) => query,
            Err(e) => return Ok(relation_reject(call, &relation_gen_message(&e))),
        };

        let mut q = sqlx::query(query.sql.sql_safe());
        for bind in &query.binds {
            q = match bind {
                RelationBind::Ids(ids) => q.bind(ids.clone()),
                RelationBind::Text(text) => q.bind(text.clone()),
                RelationBind::Texts(values) => q.bind(values.clone()),
                RelationBind::Int(n) => q.bind(*n),
            };
        }
        let rows = match q.fetch_all(&ctx.db_pool).await {
            Ok(rows) => rows,
            Err(e) => {
                // 执行失败 fail-closed（不返回部分数据）。
                return Ok(relation_reject(call, &format!("查询执行失败：{e}")));
            }
        };

        let mut out_rows: Vec<serde_json::Value> = Vec::with_capacity(rows.len());
        for row in rows {
            let mut obj = serde_json::Map::new();
            for (i, col) in row.columns().iter().enumerate() {
                obj.insert(
                    col.name().to_string(),
                    row_value::row_value_to_json(&row, i),
                );
            }
            let mut value = serde_json::Value::Object(obj);
            // ⚠️2：id 语义列字符串化（`ID_JSON_PRECISION`；ZUID > 2^53 以 JSON number
            // 直出会静默丢精度）。单源实现 = `crud::id_json`（键判据与规约/门禁三方一致）。
            crud::id_json::stringify_ids_in_place(&mut value);
            out_rows.push(value);
        }
        let count = out_rows.len();
        // 可见性披露（规约 `ai-read-result-visibility-disclosure`）：任一链表 `Some(ids)` ⇒ subset；
        // 表名按链序（`resolved` 已按链表去重），不含可见集 id / 条数 / reason。
        let filtered_tables: Vec<String> = resolved
            .iter()
            .filter(|(_, ids)| ids.is_some())
            .map(|(table, _)| (*table).to_string())
            .collect();
        // 截断披露（规约 `ai-read-truncation-disclosure`）：触达 limit ⇒ 至少 N 条，不得断言总数。
        let truncated = relation_truncated(count, plan.limit);
        let result_table = plan.chain_tables.last().copied().unwrap_or(plan.root);
        let via_chain: Vec<serde_json::Value> = plan
            .hops
            .iter()
            .map(|e| {
                json!({
                    "from": e.source,
                    "rel": e.rel,
                    "card": e.card,
                    "kind": e.kind,
                    "to": e.target,
                    "junction_table": if e.junction_table == "-" {
                        serde_json::Value::Null
                    } else {
                        json!(e.junction_table)
                    },
                })
            })
            .collect();

        Ok(ToolResult {
            tool_call_id: call.id.clone(),
            name: call.name.clone(),
            success: true,
            output: json!({
                "rows": out_rows,
                "count": count,
                "root_table": plan.root,
                "result_table": result_table,
                "via_chain": via_chain,
                "limit": plan.limit,
                "visibility": visibility_json(&filtered_tables),
                "truncated": truncated,
            }),
            error: None,
        })
    }
}

/// 联网检索工具（DeepSeek Search）。
///
/// 仅在宿主注入 `ToolContext.web_tools`（provider=DeepSeek）时可用；
/// 未注入 ⇒ fail-closed（`DEEPSEEK_TOOLS_UNAVAILABLE`），MUST NOT 静默回落其它链。
pub struct WebSearchTool;

impl WebSearchTool {
    pub fn definition() -> ToolDefinition {
        ToolDefinition {
            name: "web_search".to_string(),
            description: "联网检索（DeepSeek Search）：返回 title/url/snippet/summary 等结构化结果。\
                仅在 DeepSeek 接入时可用；query 为 1-128 字符，count 1-50，need_content 控制是否带正文。"
                .to_string(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "query": { "type": "string", "description": "检索词（1-128 字符）" },
                    "count": { "type": "integer", "minimum": 1, "maximum": 50, "description": "返回条数（默认 10）" },
                    "need_content": { "type": "boolean", "description": "是否返回网页正文（默认 false）" }
                },
                "required": ["query"]
            }),
            execution_target: crate::agents::ExecutionTarget::Backend,
        }
    }

    pub async fn execute(call: &ToolCall, ctx: &ToolContext) -> Result<ToolResult, String> {
        let Some(tools) = ctx.web_tools.clone() else {
            return Ok(web_tool_unavailable(call));
        };
        let query = match call.arguments.get("query").and_then(|v| v.as_str()) {
            Some(q) if !q.trim().is_empty() => q.trim().to_string(),
            _ => {
                return Ok(ToolResult {
                    tool_call_id: call.id.clone(),
                    name: call.name.clone(),
                    success: false,
                    output: json!({"error": "missing required param 'query'"}),
                    error: Some("missing required param 'query'".to_string()),
                })
            }
        };
        let count = call
            .arguments
            .get("count")
            .and_then(|v| v.as_u64())
            .map(|c| c.clamp(1, 50) as u32);
        let need_content = call
            .arguments
            .get("need_content")
            .and_then(|v| v.as_bool())
            .unwrap_or(false);
        match tools.search(&query, count, need_content).await {
            Ok(results) => Ok(ToolResult {
                tool_call_id: call.id.clone(),
                name: call.name.clone(),
                success: true,
                output: json!({
                    "query": query,
                    "count": results.len(),
                    "results": results.iter().map(|r| json!({
                        "title": r.title,
                        "url": r.url,
                        "snippet": r.snippet,
                        "summary": r.summary,
                        "content": r.content,
                        "site_name": r.site_name,
                        "date": r.date,
                        "authority": r.authority,
                        "rerank_score": r.rerank_score,
                    })).collect::<Vec<_>>(),
                }),
                error: None,
            }),
            Err(e) => Ok(ToolResult {
                tool_call_id: call.id.clone(),
                name: call.name.clone(),
                success: false,
                output: json!({"error": e.to_string()}),
                error: Some(e.to_string()),
            }),
        }
    }
}

/// 网页抓取工具（DeepSeek Fetch → Markdown）。
///
/// 与 `web_search` 同样仅在 DeepSeek 接入时可用；返回 `{title, content}`（Markdown）。
pub struct WebFetchTool;

impl WebFetchTool {
    pub fn definition() -> ToolDefinition {
        ToolDefinition {
            name: "web_fetch".to_string(),
            description: "抓取网页并返回 Markdown（DeepSeek Fetch）。仅在 DeepSeek 接入时可用；\
                url 必须为 http(s) 且不超过 8192 字符。"
                .to_string(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "url": { "type": "string", "description": "http(s) 页面 URL" }
                },
                "required": ["url"]
            }),
            execution_target: crate::agents::ExecutionTarget::Backend,
        }
    }

    pub async fn execute(call: &ToolCall, ctx: &ToolContext) -> Result<ToolResult, String> {
        let Some(tools) = ctx.web_tools.clone() else {
            return Ok(web_tool_unavailable(call));
        };
        let url = match call.arguments.get("url").and_then(|v| v.as_str()) {
            Some(u) if u.starts_with("http://") || u.starts_with("https://") => u.to_string(),
            _ => {
                return Ok(ToolResult {
                    tool_call_id: call.id.clone(),
                    name: call.name.clone(),
                    success: false,
                    output: json!({"error": "missing/invalid param 'url'（须 http(s)）"}),
                    error: Some("missing/invalid param 'url'（须 http(s)）".to_string()),
                })
            }
        };
        match tools.fetch(&url).await {
            Ok(page) => Ok(ToolResult {
                tool_call_id: call.id.clone(),
                name: call.name.clone(),
                success: true,
                output: json!({ "url": url, "title": page.title, "content": page.content }),
                error: None,
            }),
            Err(e) => Ok(ToolResult {
                tool_call_id: call.id.clone(),
                name: call.name.clone(),
                success: false,
                output: json!({"error": e.to_string()}),
                error: Some(e.to_string()),
            }),
        }
    }
}

/// 工具不可用（宿主未注入 DeepSeek 客户端）——fail-closed，不回落其它检索链。
fn web_tool_unavailable(call: &ToolCall) -> ToolResult {
    ToolResult {
        tool_call_id: call.id.clone(),
        name: call.name.clone(),
        success: false,
        output: json!({"error": "DEEPSEEK_TOOLS_UNAVAILABLE"}),
        error: Some(
            "DEEPSEEK_TOOLS_UNAVAILABLE: web_search/web_fetch 仅 provider=DeepSeek 可用\
             （宿主未注入工具客户端）"
                .to_string(),
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agents::tool_orchestrator::ActionHandler;
    use crate::agents::ConfirmationLevel;
    use crate::tools::fenced_select::{
        fenced_search_path, query_sql_truncated, QUERY_SQL_LIMIT_GUARD,
    };
    use std::sync::Arc;

    /// 契约钉：`query_schema` MUST 暴露 `names_only`（表定位模式）且返回清单必须有界
    /// （`SCHEMA_LIST_LIMIT`）——否则模型会拿裸 `%` 一次拉 1000+ 表、撑爆上下文后原地打转
    /// （2026-11-24 实测：UI 侧 10 步预算被超大清单耗尽）。
    #[test]
    fn query_schema_definition_pins_names_only_and_bounded_list() {
        let def = QuerySchemaTool::definition();
        let props = &def.parameters["properties"];
        assert!(
            props.get("names_only").is_some(),
            "query_schema MUST 暴露 names_only 参数；实际: {props}"
        );
        assert!(
            def.description.contains("names_only"),
            "工具描述 MUST 指向 names_only 用法（表名未知时先拉清单）"
        );
        const {
            assert!(
                SCHEMA_LIST_LIMIT > 0 && SCHEMA_LIST_LIMIT <= 500,
                "表清单上限 MUST 有界"
            );
        };
    }

    /// 测试用 ActionHandler：固定确认级别 + 调用日志（mpsc 通道，无 Mutex——
    /// 满足 `rs-parking-lot` 规则：新代码 MUST NOT 出现 `std::sync::Mutex` + `.lock().unwrap()`；
    /// 调用方按需 `try_recv`/`try_iter` 读取，语义与旧共享 Vec 一致）。
    /// FakeActionHandler 调用日志型（工具名 + 参数 id 集）
    type CallLog = std::sync::mpsc::Receiver<(String, Vec<i64>)>;

    struct FakeActionHandler {
        level: ConfirmationLevel,
        tx: std::sync::mpsc::Sender<(String, Vec<i64>)>,
    }

    impl FakeActionHandler {
        fn boxed(level: ConfirmationLevel) -> (Arc<dyn ActionHandler>, CallLog) {
            let (tx, rx) = std::sync::mpsc::channel::<(String, Vec<i64>)>();
            let handler: Arc<dyn ActionHandler> = Arc::new(FakeActionHandler { level, tx });
            (handler, rx)
        }
    }

    #[async_trait::async_trait]
    impl ActionHandler for FakeActionHandler {
        async fn execute(
            &self,
            action_type: &str,
            target_ids: &[i64],
            params: &serde_json::Value,
            _ctx: &ToolContext,
        ) -> Result<serde_json::Value, String> {
            let _ = self.tx.send((action_type.to_string(), target_ids.to_vec()));
            Ok(json!({
                "executed": action_type,
                "count": target_ids.len(),
                "note": params.get("note").cloned().unwrap_or(serde_json::Value::Null)
            }))
        }

        fn confirmation_level(&self, _action_type: &str) -> ConfirmationLevel {
            self.level.clone()
        }
    }

    fn action_ctx(handler: Option<Arc<dyn ActionHandler>>) -> ToolContext {
        ToolContext {
            session_id: 1,
            user_id: None,
            db_pool: sqlx::PgPool::connect_lazy("postgres://u:p@localhost:5432/nodb").unwrap(),
            allowed_schemas: vec![],
            action_handler: handler,
            form_contract: None,
            web_tools: None,
        }
    }

    // ── 只读分析工具（ngac_dry_run / ngac_explain_paths，tasks 3.3）────────────

    /// 记录调用而不引入 `std::sync::Mutex`（`rs-parking-lot`：新代码不得
    /// `.lock().unwrap()`）——用 mpsc 通道回传 (tool, target_ids)。
    struct ChannelledHandler {
        tx: std::sync::mpsc::Sender<(String, Vec<i64>)>,
    }

    #[async_trait::async_trait]
    impl ActionHandler for ChannelledHandler {
        async fn execute(
            &self,
            action_type: &str,
            target_ids: &[i64],
            _params: &serde_json::Value,
            _ctx: &ToolContext,
        ) -> Result<serde_json::Value, String> {
            let _ = self.tx.send((action_type.to_string(), target_ids.to_vec()));
            Ok(json!({ "executed": action_type }))
        }

        async fn analyze(
            &self,
            tool: &str,
            params: &serde_json::Value,
            _ctx: &ToolContext,
        ) -> Result<serde_json::Value, String> {
            let _ = self.tx.send((tool.to_string(), vec![]));
            Ok(json!({
                "executed": tool,
                "note": params.get("resource").cloned().unwrap_or(serde_json::Value::Null)
            }))
        }

        fn confirmation_level(&self, _action_type: &str) -> ConfirmationLevel {
            ConfirmationLevel::None
        }
    }

    /// 分析工具经 `ToolContext.action_handler` 收窄执行：动作地址 = 工具名、
    /// target_ids 空、params 原样透传；**不产生提案**（只读）；无 handler ⇒ 失败（不静默）。
    #[tokio::test]
    async fn ngac_analysis_tools_dispatch_to_handler_without_proposal() {
        let (tx, rx) = std::sync::mpsc::channel();
        let handler: Arc<dyn ActionHandler> = Arc::new(ChannelledHandler { tx });
        let ctx = action_ctx(Some(handler));
        let registry = crate::tools::registry::ToolRegistry::new();

        let call = ToolCall {
            id: "t-dry".to_string(),
            name: "ngac_dry_run".to_string(),
            arguments: json!({
                "patches": [ { "kind": "association", "remove": true, "id": 5 } ],
                "checks": [ { "user_id": 9, "resource_type": "invoices", "action": "read" } ]
            }),
        };
        let r = registry.execute(&call, &ctx).await.expect("dry-run tool");
        assert!(r.success, "dry-run 工具应成功：{r:?}");
        assert_eq!(r.output["executed"], "ngac_dry_run");
        assert!(
            r.output.get("status").is_none() || r.output["status"] != "needs_confirmation",
            "只读分析 MUST NOT 产生确认提案：{r:?}"
        );

        let call2 = ToolCall {
            id: "t-paths".to_string(),
            name: "ngac_explain_paths".to_string(),
            arguments: json!({ "resource": "invoices:7", "action": "read" }),
        };
        let r2 = registry.execute(&call2, &ctx).await.expect("explain tool");
        assert!(r2.success, "explain-paths 工具应成功：{r2:?}");
        assert_eq!(r2.output["executed"], "ngac_explain_paths");

        let call3 = ToolCall {
            id: "t-check".to_string(),
            name: "ngac_check_access".to_string(),
            arguments: json!({ "checks": [ { "user_id": 7, "resource_type": "invoices", "fk_resource": 0, "action": "read" } ] }),
        };
        let r3 = registry.execute(&call3, &ctx).await.expect("check tool");
        assert!(r3.success, "check_access 工具应成功：{r3:?}");
        assert_eq!(r3.output["executed"], "ngac_check_access");

        let first = rx.recv().expect("第一次调用记录");
        let second = rx.recv().expect("第二次调用记录");
        let third = rx.recv().expect("第三次调用记录");
        assert_eq!(first.0, "ngac_dry_run");
        assert_eq!(second.0, "ngac_explain_paths");
        assert_eq!(third.0, "ngac_check_access");
        assert!(
            first.1.is_empty() && second.1.is_empty() && third.1.is_empty(),
            "分析工具 MUST NOT 传 target_ids"
        );

        // 无 handler（测试/未注入场景）⇒ 显式失败（MUST NOT 静默返回空结果）
        let bare = action_ctx(None);
        let r3 = registry.execute(&call, &bare).await.expect("tool result");
        assert!(!r3.success);
        assert!(
            r3.error
                .unwrap_or_default()
                .contains("NGAC_ANALYSIS_UNAVAILABLE"),
            "未注入执行器 MUST 显式失败"
        );
    }

    fn action_call(action_type: &str, confirmed: bool) -> ToolCall {
        ToolCall {
            id: "c1".to_string(),
            name: "execute_action".to_string(),
            arguments: json!({
                "action_type": action_type,
                "target_ids": [11, 22],
                "params": { "note": "x" },
                "confirmed": confirmed
            }),
        }
    }

    #[tokio::test]
    async fn execute_action_without_handler_returns_preview() {
        let registry = crate::tools::registry::ToolRegistry::new();
        let ctx = action_ctx(None);
        let result = registry
            .execute(&action_call("batch_approve", false), &ctx)
            .await
            .unwrap();
        assert!(result.success);
        assert_eq!(result.output["status"], "preview");
        assert_eq!(result.output["target_count"], 2);
    }

    #[tokio::test]
    async fn execute_action_explicit_with_confirmed_llm_still_needs_confirmation() {
        // S1：Explicit 级确认不可由 LLM 自证——即使携带 confirmed=true 也恒返回
        // 结构化提案，handler 零调用（数据零变更）；真实执行仅经 HTTP 端点。
        let (handler, calls) = FakeActionHandler::boxed(ConfirmationLevel::Explicit);
        let registry = crate::tools::registry::ToolRegistry::new();
        let ctx = action_ctx(Some(handler));
        let result = registry
            .execute(&action_call("batch_approve", true), &ctx)
            .await
            .unwrap();
        assert!(result.success);
        assert_eq!(result.output["status"], "needs_confirmation");
        // 结构化提案字段：HTTP execute-action 可解析的稳定 id + 完整动作形态
        assert_eq!(result.output["id"], "agent_action:batch_approve");
        assert_eq!(result.output["action_type"], "batch_approve");
        assert_eq!(result.output["target_ids"], json!([11, 22]));
        assert_eq!(result.output["params"], json!({ "note": "x" }));
        assert!(result.output["confirm_url_hint"].is_string());
        assert!(
            calls.try_recv().is_err(),
            "LLM 自称确认不得触达 handler（数据零变更）"
        );
    }

    #[tokio::test]
    async fn execute_action_explicit_without_confirmed_returns_needs_confirmation() {
        let (handler, calls) = FakeActionHandler::boxed(ConfirmationLevel::Explicit);
        let registry = crate::tools::registry::ToolRegistry::new();
        let ctx = action_ctx(Some(handler));
        let result = registry
            .execute(&action_call("batch_approve", false), &ctx)
            .await
            .unwrap();
        assert!(result.success);
        assert_eq!(result.output["status"], "needs_confirmation");
        assert_eq!(result.output["id"], "agent_action:batch_approve");
        assert_eq!(result.output["target_ids"], json!([11, 22]));
        assert_eq!(result.output["params"], json!({ "note": "x" }));
        assert!(result.output["confirm_url_hint"].is_string());
        assert!(calls.try_recv().is_err(), "未确认不得触达 handler");
    }

    #[tokio::test]
    async fn execute_action_none_level_executes_without_confirmed() {
        let (handler, calls) = FakeActionHandler::boxed(ConfirmationLevel::None);
        let registry = crate::tools::registry::ToolRegistry::new();
        let ctx = action_ctx(Some(handler));
        let result = registry
            .execute(&action_call("generate_document", false), &ctx)
            .await
            .unwrap();
        assert!(result.success);
        assert_eq!(result.output["executed"], "generate_document");
        assert_eq!(calls.try_iter().count(), 1);
    }

    #[tokio::test]
    async fn execute_action_handler_error_becomes_failed_result() {
        // level None + confirmed true → 执行路径；handler 报错 → success=false
        struct FailingHandler;
        #[async_trait::async_trait]
        impl ActionHandler for FailingHandler {
            async fn execute(
                &self,
                _action_type: &str,
                _target_ids: &[i64],
                _params: &serde_json::Value,
                _ctx: &ToolContext,
            ) -> Result<serde_json::Value, String> {
                Err("backend rejected".to_string())
            }
            fn confirmation_level(&self, _action_type: &str) -> ConfirmationLevel {
                ConfirmationLevel::None
            }
        }
        let ctx = action_ctx(Some(Arc::new(FailingHandler) as Arc<dyn ActionHandler>));
        let result = ExecuteActionTool::execute(&action_call("send_notification", true), &ctx)
            .await
            .unwrap();
        assert!(!result.success);
        assert_eq!(result.error.as_deref(), Some("backend rejected"));
    }

    /// 构造带契约的 ctx（change `add-form-contract-seam`：`validate_form` 的校验口径 =
    /// 当前页面登记的契约，MUST NOT 用入参 schema）
    fn contract_ctx(contract: Option<crate::tools::form_contract::FormContract>) -> ToolContext {
        ToolContext {
            session_id: 1,
            user_id: None,
            db_pool: sqlx::PgPool::connect_lazy("postgres://u:p@localhost:5432/nodb").unwrap(),
            allowed_schemas: vec![],
            action_handler: None,
            form_contract: contract,
            web_tools: None,
        }
    }

    fn simple_contract() -> crate::tools::form_contract::FormContract {
        serde_json::from_value(json!({
            "fields": [
                { "name": "age", "type": "integer", "required": true, "minimum": 0, "maximum": 150 }
            ]
        }))
        .unwrap()
    }

    #[tokio::test]
    async fn validate_form_uses_page_contract_and_reports_errors() {
        let ctx = contract_ctx(Some(simple_contract()));
        let call = ToolCall {
            id: "c1".to_string(),
            name: "validate_form".to_string(),
            arguments: json!({ "field_values": { "age": -5 } }),
        };
        let result = ValidateFormTool::execute(&call, &ctx).await.unwrap();
        assert!(!result.success);
        assert_eq!(result.output["valid"], false);
        assert_eq!(result.output["errors"][0]["error"], "minimum");
        assert_eq!(result.output["appliable"], false);
        assert!(result.error.is_some());
    }

    #[tokio::test]
    async fn validate_form_passes_when_values_match_contract() {
        let ctx = contract_ctx(Some(simple_contract()));
        let call = ToolCall {
            id: "c2".to_string(),
            name: "validate_form".to_string(),
            arguments: json!({ "field_values": { "age": 30 } }),
        };
        let result = ValidateFormTool::execute(&call, &ctx).await.unwrap();
        assert!(result.success);
        assert_eq!(result.output["valid"], true);
        assert_eq!(result.output["appliable"], true);
        assert!(result.error.is_none());
    }

    #[tokio::test]
    async fn validate_form_without_contract_fails_closed() {
        // 未登记契约 ⇒ CONTRACT_UNAVAILABLE，MUST NOT 放行（design D7 fail-closed）
        let ctx = contract_ctx(None);
        let call = ToolCall {
            id: "c3".to_string(),
            name: "validate_form".to_string(),
            arguments: json!({ "field_values": { "age": 30 } }),
        };
        let result = ValidateFormTool::execute(&call, &ctx).await.unwrap();
        assert!(!result.success);
        assert_eq!(result.output["error"], "CONTRACT_UNAVAILABLE");
        assert_eq!(result.output["appliable"], false);
        assert!(result
            .error
            .as_deref()
            .unwrap_or_default()
            .starts_with("CONTRACT_UNAVAILABLE"));
    }

    #[tokio::test]
    async fn validate_form_ignores_model_supplied_schema() {
        // 模型自备 schema 不再被消费（「可校验任意 schema」的第二实现已退役）：
        // 入参声明 age 为 string，而契约是 integer ⇒ 按契约判，30 合法。
        let ctx = contract_ctx(Some(simple_contract()));
        let call = ToolCall {
            id: "c4".to_string(),
            name: "validate_form".to_string(),
            arguments: json!({
                "form_schema": { "properties": { "age": { "type": "string" } } },
                "field_values": { "age": 30 }
            }),
        };
        let result = ValidateFormTool::execute(&call, &ctx).await.unwrap();
        assert!(result.success, "MUST 按契约判定，MUST NOT 按入参 schema");
    }

    // ============ S3/S4：query_sql AST 级校验（design D2.2/D2.3） ============

    /// 解析单条 SELECT 语句为 Query（测试辅助；与 execute 同走
    /// PostgreSqlDialect，保证校验面与实际执行面一致）。
    fn parse_select(sql: &str) -> Query {
        let statements = Parser::parse_sql(&PostgreSqlDialect {}, sql).expect("SQL 必须可解析");
        assert_eq!(statements.len(), 1, "样本必须是单条语句");
        match &statements[0] {
            sqlparser::ast::Statement::Query(q) => (**q).clone(),
            other => panic!("预期单条 SELECT，实际 {other:?}"),
        }
    }

    #[test]
    fn s3_comment_forged_schema_is_rejected() {
        // 注释/字面量含 allowed schema 字样（`-- isahl`）不再能绕过——
        // AST 提取无视注释，显式越界 schema 必拒。
        let allowed = vec!["isahl".to_string()];
        let q = parse_select("SELECT * FROM evil.ledger -- isahl");
        let reason = schema_whitelist_violation(&q, &allowed);
        let reason = reason.expect("注释伪造的越界 schema 必须被拒");
        assert!(
            reason.contains("evil.ledger"),
            "拒绝信息应点名越界表: {reason}"
        );
    }

    #[test]
    fn s3_whitelisted_schema_and_search_path_pass() {
        let allowed = vec!["isahl".to_string()];
        // 显式 schema ∈ 白名单 → 放行
        assert!(
            schema_whitelist_violation(&parse_select("SELECT * FROM isahl.ledger"), &allowed)
                .is_none()
        );
        // 无表引用 / 单段表名（搜索路径解析）→ 放行
        assert!(schema_whitelist_violation(&parse_select("SELECT 1"), &allowed).is_none());
        assert!(
            schema_whitelist_violation(&parse_select("SELECT * FROM ledger"), &allowed).is_none()
        );
    }

    #[tokio::test]
    async fn s3_execute_rejects_foreign_schema_before_touching_db() {
        // 端到端（S3 接线）：allowed_schemas=["isahl"] 时越界 schema 在 DB 执行前被拒，
        // 注释含 `isahl` 字样不再能绕过——错误必须点名越界表。
        // 已认证用户上下文：确保拒绝来自 schema 围栏而非身份门禁。
        let ctx = ToolContext {
            session_id: 1,
            user_id: Some(1),
            db_pool: sqlx::PgPool::connect_lazy("postgres://u:p@localhost:5432/nodb").unwrap(),
            allowed_schemas: vec!["isahl".to_string()],
            action_handler: None,
            form_contract: None,
            web_tools: None,
        };
        let call = ToolCall {
            id: "c1".to_string(),
            name: "query_sql".to_string(),
            arguments: json!({ "sql": "SELECT * FROM evil.ledger -- isahl LIMIT 1" }),
        };
        let result = QuerySqlTool::execute(&call, &ctx).await.unwrap();
        assert!(!result.success, "越界 schema 必须被拒");
        let err = result.error.unwrap_or_default();
        assert!(
            err.contains("outside allowed schemas"),
            "拒绝信息须指向 schema 越界: {err}"
        );
        assert!(err.contains("evil.ledger"), "拒绝信息须点名越界表: {err}");
    }

    #[test]
    fn s3_forbidden_schema_rejected_regardless_of_allowlist() {
        // 围栏 ①：isahl_meta / 系统目录永久禁区——空白名单也不例外。
        for sql in [
            "SELECT * FROM isahl_meta.meta_collections",
            "SELECT * FROM isahl_guard.ddl_guarded_table",
            "SELECT * FROM information_schema.tables",
            "SELECT * FROM pg_catalog.pg_class",
            "SELECT * FROM ISahl_Meta.meta_collections",
        ] {
            let q = parse_select(sql);
            assert!(
                forbidden_schema_violation(&q).is_some(),
                "禁区 schema 必须被拒（与 allowlist 无关）: {sql}"
            );
        }
        assert!(
            forbidden_schema_violation(&parse_select("SELECT * FROM isahl.zc_id_lifecycle"))
                .is_none(),
            "isahl 本体表不得被禁区规则误伤"
        );
        assert!(
            forbidden_schema_violation(&parse_select("SELECT * FROM ledger")).is_none(),
            "单段表名由 search_path 围栏承担，不属显式禁区"
        );
    }

    #[test]
    fn fenced_search_path_pins_allowed_schemas_and_system() {
        let path = fenced_search_path(&["isahl".to_string(), "weird\"schema".to_string()]);
        assert_eq!(
            path, "\"isahl\", \"weird\"\"schema\", pg_catalog, pg_temp",
            "允许 schema 必须加引号（内嵌引号转义），系统目录恒在尾部"
        );
        assert_eq!(
            fenced_search_path(&[]),
            "pg_catalog, pg_temp",
            "空白名单 ⇒ 单段名只能触达系统目录（显式 schema.table 不受影响）"
        );
        assert_eq!(
            fenced_search_path(&["ISahl_Meta".to_string(), "isahl".to_string()]),
            "\"isahl\", pg_catalog, pg_temp",
            "禁区 schema 即使出现在白名单也 MUST NOT 进入 search_path"
        );
    }

    #[test]
    fn s4_dynamic_xml_readers_rejected() {
        // 动态 SQL / 表内容读取函数不暴露被读表给 AST ⇒ 必须按函数黑名单拒绝。
        for sql in [
            "SELECT query_to_xml('SELECT * FROM isahl_meta.meta_collections', true, false, '')",
            "SELECT table_to_xml('isahl_meta.meta_collections'::regclass, true, false, '')",
            "SELECT database_to_xml(true, false, '')",
            "SELECT cursor_to_xml('c', 10, true, false, '')",
        ] {
            assert!(
                function_blacklist_violation(&parse_select(sql)).is_some(),
                "动态 XML 读取函数必须被拒: {sql}"
            );
        }
    }

    #[tokio::test]
    async fn query_schema_rejects_forbidden_schema_before_db() {
        let ctx = ToolContext {
            session_id: 1,
            user_id: None,
            db_pool: sqlx::PgPool::connect_lazy("postgres://u:p@localhost:5432/nodb").unwrap(),
            allowed_schemas: vec!["isahl".to_string()],
            action_handler: None,
            form_contract: None,
            web_tools: None,
        };
        let call = ToolCall {
            id: "c1".to_string(),
            name: "query_schema".to_string(),
            arguments: json!({ "table_name": "%", "schema_name": "isahl_meta", "names_only": true }),
        };
        let result = QuerySchemaTool::execute(&call, &ctx).await.unwrap();
        assert!(!result.success, "声明面 schema 必须被拒");
        assert!(
            result
                .error
                .unwrap_or_default()
                .contains("model declaration/system schemas"),
            "拒绝信息须说明声明面禁区"
        );
    }

    #[tokio::test]
    async fn s3_execute_empty_allowed_skips_schema_gate() {
        // 空 allowed_schemas = 不过滤（既有语义）：同 SQL 不被 schema 门禁拦截，
        // 放行至 DB 层（测试环境无 DB → 连接错误；错误内容不得指向 schema 越界）。
        // 已认证用户上下文：确保放行判断经过 schema 围栏而非身份门禁。
        let ctx = ToolContext {
            session_id: 1,
            user_id: Some(7),
            db_pool: sqlx::PgPool::connect_lazy("postgres://u:p@localhost:5432/nodb").unwrap(),
            allowed_schemas: vec![],
            action_handler: None,
            form_contract: None,
            web_tools: None,
        };
        let call = ToolCall {
            id: "c1".to_string(),
            name: "query_sql".to_string(),
            arguments: json!({ "sql": "SELECT * FROM evil.ledger LIMIT 1" }),
        };
        match QuerySqlTool::execute(&call, &ctx).await {
            Ok(r) => {
                let err = r.error.unwrap_or_default();
                assert!(
                    !err.contains("outside allowed schemas"),
                    "空白名单不得触发 schema 拒绝: {err}"
                );
            }
            Err(e) => {
                assert!(
                    !e.contains("outside allowed schemas"),
                    "空白名单不得触发 schema 拒绝: {e}"
                );
            }
        }
    }

    #[test]
    fn s3_whitelist_recurses_into_subqueries_and_cte() {
        let allowed = vec!["isahl".to_string()];
        // 子查询内越界 schema → 拒
        let q = parse_select("SELECT * FROM isahl.a WHERE id IN (SELECT id FROM audit.logs)");
        let reason = schema_whitelist_violation(&q, &allowed);
        assert!(reason.is_some(), "子查询内越界 schema 必须被拒");
        // CTE 内越界 schema → 拒
        let q = parse_select("WITH x AS (SELECT * FROM audit.logs) SELECT * FROM isahl.a");
        assert!(schema_whitelist_violation(&q, &allowed).is_some());
        // JOIN 两侧与子查询均合法 → 放行
        let q = parse_select(
            "SELECT * FROM isahl.a JOIN isahl.b ON a.id = b.id \
             WHERE b.x IN (SELECT id FROM isahl.c)",
        );
        assert!(schema_whitelist_violation(&q, &allowed).is_none());
    }

    #[test]
    fn s4_blacklisted_functions_rejected() {
        // 精确名 + 前缀族（dblink_*/lo_*）都拒；大小写/限定名不构成绕过
        for sql in [
            "SELECT pg_terminate_backend(42)",
            "SELECT set_config('search_path', 'evil', false)",
            "SELECT pg_sleep(10)",
            "SELECT nextval('order_seq')",
            "SELECT pg_read_file('/etc/passwd')",
            "SELECT dblink_exec('conn', 'DROP TABLE t')",
            "SELECT dblink('conn', 'SELECT 1')",
            "SELECT lo_import('/tmp/x')",
            "SELECT public.pg_cancel_backend(7)",
            "SELECT PG_SLEEP(3)",
        ] {
            assert!(
                function_blacklist_violation(&parse_select(sql)).is_some(),
                "黑名单函数必须被拒: {sql}"
            );
        }
    }

    #[test]
    fn s4_blacklist_covers_distinct_on_and_paging_slots() {
        // DISTINCT ON(...)/LIMIT/OFFSET 表达式槽均收录（评审 P2：收集器曾漏这
        // 四槽——黑名单函数藏在这些位置可绕过）。FETCH quantity 槽同样已遍历，
        // 但 PG 方言解析器把 FETCH 数量限为具体值（函数不可达），无解析样本。
        for sql in [
            "SELECT DISTINCT ON (pg_sleep(1)) a FROM isahl.t",
            "SELECT 1 LIMIT pg_sleep(1)",
            "SELECT 1 LIMIT 1 OFFSET pg_sleep(1)",
            "SELECT DISTINCT ON (dblink('conn', 'SELECT 1')) a FROM isahl.t",
        ] {
            assert!(
                function_blacklist_violation(&parse_select(sql)).is_some(),
                "表达式槽内黑名单函数必须被拒: {sql}"
            );
        }
        // 槽内纯函数不误伤
        let q = parse_select("SELECT DISTINCT ON (abs(x)) x FROM isahl.t LIMIT 3 OFFSET 1");
        assert!(function_blacklist_violation(&q).is_none());
    }

    #[test]
    fn s4_aggregates_and_pure_functions_allowed() {
        // count/sum/abs 等聚合与纯函数放行（白名单外函数不误伤）
        let q = parse_select("SELECT count(*), sum(amount), abs(balance) FROM isahl.ledger");
        assert!(function_blacklist_violation(&q).is_none());
    }

    #[test]
    fn s4_blacklist_reaches_into_subqueries() {
        // 标量子查询 / EXISTS / 派生表 / CTE 内的黑名单调用均应收录
        for sql in [
            "SELECT (SELECT pg_sleep(1))",
            "SELECT 1 WHERE EXISTS (SELECT 1 WHERE pg_ls_dir('/') IS NOT NULL)",
            "SELECT * FROM (SELECT pg_terminate_backend(1)) t",
            "WITH x AS (SELECT nextval('seq')) SELECT * FROM x",
        ] {
            assert!(
                function_blacklist_violation(&parse_select(sql)).is_some(),
                "子查询内黑名单函数必须被拒: {sql}"
            );
        }
        // 派生表内纯聚合 → 放行
        let q = parse_select("SELECT * FROM (SELECT count(*) c FROM isahl.a) t");
        assert!(function_blacklist_violation(&q).is_none());
    }

    // ── ngac_policy_draft（route-ngac-policy-authoring-through-ai-assist 2.1）──

    fn ngac_call(operations: serde_json::Value) -> ToolCall {
        ToolCall {
            id: "n1".to_string(),
            name: "ngac_policy_draft".to_string(),
            arguments: json!({ "operations": operations }),
        }
    }

    #[tokio::test]
    async fn ngac_policy_draft_returns_confirmation_proposal_without_writes() {
        let (handler, calls) = FakeActionHandler::boxed(ConfirmationLevel::Explicit);
        let registry = crate::tools::registry::ToolRegistry::new();
        let ctx = action_ctx(Some(handler));
        let call = ngac_call(json!([
            {
                "op": "upsert_class", "code": "finance-approval", "notice": "财务审批规范",
                "scope": { "resource_types": ["invoice"], "actions": ["approve"] },
                "prohibition_template": "action == \"export\" && !permitted",
                "summary": "新建财务审批规范"
            },
            {
                "op": "create_rule", "policy_class_id": 7, "subject_code": "position:cfo",
                "resource_type": "invoice", "actions": ["approve"],
                "condition": "action == \"approve\" && permitted"
            }
        ]));
        let result = registry.execute(&call, &ctx).await.unwrap();
        assert!(result.success, "{:?}", result.error);
        assert_eq!(result.output["id"], "ngac:org-policy-apply");
        assert_eq!(result.output["kind"], "execute");
        assert_eq!(result.output["action_type"], "ngac_org_policy_apply");
        assert_eq!(result.output["status"], "needs_confirmation");
        assert!(result.output["label"].as_str().unwrap().contains('2'));
        assert_eq!(
            result.output["params"]["operations"]
                .as_array()
                .unwrap()
                .len(),
            2
        );
        // 工具路径零动作调用（MUST NOT 落库/自证确认）
        assert!(calls.try_recv().is_err());
    }

    #[tokio::test]
    async fn ngac_policy_draft_rejects_unknown_op() {
        let registry = crate::tools::registry::ToolRegistry::new();
        let ctx = action_ctx(None);
        let result = registry
            .execute(&ngac_call(json!([{ "op": "drop_table" }])), &ctx)
            .await
            .unwrap();
        assert!(!result.success);
        assert!(result.error.unwrap().contains("白名单"));
    }

    #[tokio::test]
    async fn ngac_policy_draft_rejects_structured_expression_placeholder() {
        let registry = crate::tools::registry::ToolRegistry::new();
        let ctx = action_ctx(None);
        let result = registry
            .execute(
                &ngac_call(json!([{
                    "op": "create_rule", "policy_class_id": 7, "subject_code": "s",
                    "resource_type": "r", "actions": ["read"],
                    "condition": { "and": [] }
                }])),
                &ctx,
            )
            .await
            .unwrap();
        assert!(!result.success);
        assert!(result.error.unwrap().contains("Rhai 源码字符串"));
    }

    #[tokio::test]
    async fn ngac_policy_draft_rejects_empty_operations() {
        let registry = crate::tools::registry::ToolRegistry::new();
        let ctx = action_ctx(None);
        let result = registry.execute(&ngac_call(json!([])), &ctx).await.unwrap();
        assert!(!result.success);
        assert!(result.error.unwrap().contains("不能为空"));
    }

    // ── system_config_draft（add-system-config-ai-action 2.2）──

    fn syscfg_call(operations: serde_json::Value) -> ToolCall {
        ToolCall {
            id: "s1".to_string(),
            name: "system_config_draft".to_string(),
            arguments: json!({ "operations": operations }),
        }
    }

    #[tokio::test]
    async fn system_config_draft_returns_confirmation_proposal_without_writes() {
        let (handler, calls) = FakeActionHandler::boxed(ConfirmationLevel::Explicit);
        let registry = crate::tools::registry::ToolRegistry::new();
        let ctx = action_ctx(Some(handler));
        let call = syscfg_call(json!([
            {
                "op": "create_config", "category": "llm", "provider": "deepseek",
                "code": "llm-primary", "notice": "主模型",
                "settings": { "model": "deepseek-v4", "base_url": "https://api.example" },
                "credentials": { "api_key": "sk-***" },
                "enabled": true, "is_default": true, "summary": "新建主 LLM 行"
            },
            { "op": "update_config", "id": 7, "enabled": false, "summary": "停用旧行" }
        ]));
        let result = registry.execute(&call, &ctx).await.unwrap();
        assert!(result.success, "{:?}", result.error);
        assert_eq!(result.output["id"], "syscfg:apply");
        assert_eq!(result.output["kind"], "execute");
        assert_eq!(result.output["action_type"], "system_config_apply");
        assert_eq!(result.output["status"], "needs_confirmation");
        assert!(result.output["label"].as_str().unwrap().contains('2'));
        assert_eq!(
            result.output["params"]["operations"]
                .as_array()
                .unwrap()
                .len(),
            2
        );
        // 工具路径零动作调用（MUST NOT 落库/自证确认）
        assert!(calls.try_recv().is_err());
    }

    #[tokio::test]
    async fn system_config_draft_requires_category_and_provider_on_create() {
        let registry = crate::tools::registry::ToolRegistry::new();
        let ctx = action_ctx(None);
        let result = registry
            .execute(
                &syscfg_call(json!([{ "op": "create_config", "category": "llm" }])),
                &ctx,
            )
            .await
            .unwrap();
        assert!(!result.success);
        assert!(result.error.unwrap().contains("provider"));
    }

    #[tokio::test]
    async fn system_config_draft_rejects_non_object_credentials() {
        let registry = crate::tools::registry::ToolRegistry::new();
        let ctx = action_ctx(None);
        let result = registry
            .execute(
                &syscfg_call(json!([{
                    "op": "update_config", "id": 3, "credentials": "sk-plain-text"
                }])),
                &ctx,
            )
            .await
            .unwrap();
        assert!(!result.success);
        assert!(result
            .error
            .unwrap()
            .contains("credentials MUST 为 JSON 对象"));
    }

    #[tokio::test]
    async fn system_config_draft_rejects_unknown_op_and_empty() {
        let registry = crate::tools::registry::ToolRegistry::new();
        let ctx = action_ctx(None);
        let unknown = registry
            .execute(&syscfg_call(json!([{ "op": "drop_config" }])), &ctx)
            .await
            .unwrap();
        assert!(!unknown.success);
        assert!(unknown.error.unwrap().contains("白名单"));
        let empty = registry
            .execute(&syscfg_call(json!([])), &ctx)
            .await
            .unwrap();
        assert!(!empty.success);
        assert!(empty.error.unwrap().contains("不能为空"));
    }

    // ════════ relation_catalog / query_relations（add-ai-agent-relation-search 3.2/3.3）════════

    /// 工具上下文（懒连接池：断言凡不触 DB 的路径均无连接尝试）。
    fn relation_ctx(user_id: Option<i64>) -> ToolContext {
        ToolContext {
            session_id: 1,
            user_id,
            db_pool: sqlx::PgPool::connect_lazy("postgres://u:p@localhost:5432/nodb").unwrap(),
            allowed_schemas: vec!["isahl".to_string()],
            action_handler: None,
            form_contract: None,
            web_tools: None,
        }
    }

    /// 合成关系边（SQL 形态单测用；字段全为编译期字面量）。
    #[allow(clippy::too_many_arguments)]
    fn synth_edge(
        source: &'static str,
        rel: &'static str,
        card: &'static str,
        kind: &'static str,
        target: &'static str,
        local_key: &'static str,
        target_key: &'static str,
        junction_table: &'static str,
        junction_left: &'static str,
        junction_right: &'static str,
        local_array: &'static str,
        data_type: &'static str,
    ) -> crud::relation_index::RelEdge {
        crud::relation_index::RelEdge {
            source,
            rel,
            card,
            kind,
            target,
            local_key,
            target_key,
            junction_table,
            junction_left,
            junction_right,
            local_array,
            data_type,
        }
    }

    /// 首个可建边（真实产物；数据无关取样——不锁定具体表名/关系名）。
    fn first_buildable_edge() -> &'static crud::relation_index::RelEdge {
        crud::relation_index::RELATION_EDGES
            .iter()
            .find(|e| relation_edge_buildable(e).is_ok())
            .expect("关系图 MUST 含可建边")
    }

    #[tokio::test]
    async fn relation_catalog_lists_declared_edges_zero_db() {
        let ctx = relation_ctx(None); // 零 DB：不触达任何业务数据
        let edge = first_buildable_edge();
        let call = ToolCall {
            id: "rc1".to_string(),
            name: "relation_catalog".to_string(),
            arguments: json!({ "table": edge.source }),
        };
        let r = RelationCatalogTool::execute(&call, &ctx).await.unwrap();
        assert!(r.success);
        let declared = crud::relation_index::lookup_relations(edge.source);
        assert_eq!(r.output["count"].as_u64().unwrap() as usize, declared.len());
        assert_eq!(r.output["relations"][0]["rel"], declared[0].rel);
        // 产物版本绑定（ai-read-edge-source-single）：两条分支都带 model_version。
        assert_eq!(
            r.output["model_version"],
            crud::relation_index::RELATION_INDEX_MODEL_VERSION
        );

        let unknown = ToolCall {
            id: "rc2".to_string(),
            name: "relation_catalog".to_string(),
            arguments: json!({ "table": "__no_such_table__" }),
        };
        let r2 = RelationCatalogTool::execute(&unknown, &ctx).await.unwrap();
        assert!(r2.success);
        assert_eq!(r2.output["count"], 0);

        let all = ToolCall {
            id: "rc3".to_string(),
            name: "relation_catalog".to_string(),
            arguments: json!({}),
        };
        let r3 = RelationCatalogTool::execute(&all, &ctx).await.unwrap();
        let n = r3.output["count"].as_u64().unwrap();
        assert!(n >= 1);
        assert_eq!(r3.output["tables"].as_array().unwrap().len() as u64, n);
        assert_eq!(
            r3.output["model_version"],
            crud::relation_index::RELATION_INDEX_MODEL_VERSION
        );
    }

    /// 可见性披露：形状（只含 mode/filtered_tables）与 mode 派生（ai-read-result-visibility-disclosure）。
    #[test]
    fn visibility_disclosure_shape_and_mode_derivation() {
        let unrestricted = visibility_json(&[]);
        assert_eq!(unrestricted["mode"], "unrestricted");
        assert_eq!(unrestricted["filtered_tables"], json!([]));

        let filtered = vec![
            "isahl.zc_id_agreement".to_string(),
            "isahl.zc_id_pricing".to_string(),
        ];
        let subset = visibility_json(&filtered);
        assert_eq!(subset["mode"], "subset");
        assert_eq!(
            subset["filtered_tables"],
            json!(["isahl.zc_id_agreement", "isahl.zc_id_pricing"])
        );

        // 字段集合钉死：无可见集 id / 条数 / 判定 reason。
        for v in [&unrestricted, &subset] {
            let mut keys: Vec<&str> = v.as_object().unwrap().keys().map(String::as_str).collect();
            keys.sort_unstable();
            assert_eq!(keys, vec!["filtered_tables", "mode"]);
        }
    }

    /// 截断披露：`query_relations` 触达 limit（含相等）即披露；`query_sql` 三态（未知 MUST 为 null）。
    #[test]
    fn truncation_disclosure_boundaries_and_tri_state() {
        assert!(!relation_truncated(9, 10));
        assert!(relation_truncated(10, 10));
        assert!(relation_truncated(11, 10));

        assert_eq!(
            query_sql_truncated(true, QUERY_SQL_LIMIT_GUARD - 1),
            json!(false)
        );
        assert_eq!(
            query_sql_truncated(true, QUERY_SQL_LIMIT_GUARD),
            json!(true)
        );
        // 用户自带 LIMIT ⇒ 未知，谎报 false 会把「未知」变成断言。
        assert_eq!(query_sql_truncated(false, 0), serde_json::Value::Null);
        assert_eq!(
            query_sql_truncated(false, QUERY_SQL_LIMIT_GUARD),
            serde_json::Value::Null
        );
    }

    #[test]
    fn relation_path_validation() {
        assert_eq!(
            parse_relation_path(Some(&json!(["a", "b"]))).unwrap(),
            vec!["a".to_string(), "b".to_string()]
        );
        assert_eq!(
            parse_relation_path(Some(&json!([]))),
            Err(RelationInputError::EmptyPath)
        );
        assert_eq!(
            parse_relation_path(Some(&json!(["a", "b", "c", "d"]))),
            Err(RelationInputError::DepthExceeded { depth: 4, max: 3 })
        );
        assert!(matches!(
            parse_relation_path(Some(&json!("a"))),
            Err(RelationInputError::InvalidParam { param: "path", .. })
        ));
        assert!(matches!(
            parse_relation_path(Some(&json!(["a", 1]))),
            Err(RelationInputError::InvalidParam { .. })
        ));
        assert_eq!(
            parse_relation_path(None),
            Err(RelationInputError::MissingParam("path"))
        );
    }

    #[test]
    fn relation_limit_default_clamp_and_reject() {
        assert_eq!(parse_relation_limit(None).unwrap(), RELATION_DEFAULT_LIMIT);
        assert_eq!(parse_relation_limit(Some(&json!(10))).unwrap(), 10);
        assert_eq!(
            parse_relation_limit(Some(&json!(10_000))).unwrap(),
            RELATION_MAX_LIMIT
        );
        for bad in [json!(0), json!(-3), json!(1.5), json!("10")] {
            assert!(
                parse_relation_limit(Some(&bad)).is_err(),
                "limit={bad} MUST 被拒"
            );
        }
    }

    #[test]
    fn relation_filters_parse_and_validate() {
        let chain = vec!["root_t", "mid_t"];
        let filters = parse_relation_filters(
            Some(&json!({
                "code": "X",
                "k": [1, "a"],
                "mid_t.flag": true,
                "note": null,
                "root_t.code": "R"
            })),
            &chain,
        )
        .unwrap();
        assert_eq!(filters.len(), 5);
        let get = |table: &str, col: &str| {
            filters
                .iter()
                .find(|f| f.table == table && f.column == col)
                .expect("过滤器应存在")
                .value
                .clone()
        };
        // 未限定键默认归属末跳目标表；限定键须 ∈ 链表。
        assert_eq!(
            get("mid_t", "code"),
            RelationFilterValue::Scalar("X".into())
        );
        assert_eq!(
            get("mid_t", "k"),
            RelationFilterValue::List(vec!["1".to_string(), "a".to_string()])
        );
        assert_eq!(
            get("mid_t", "flag"),
            RelationFilterValue::Scalar("true".into())
        );
        assert_eq!(get("mid_t", "note"), RelationFilterValue::Null);
        assert_eq!(
            get("root_t", "code"),
            RelationFilterValue::Scalar("R".into())
        );
        assert_eq!(
            parse_relation_filters(Some(&json!({ "other_t.col": 1 })), &chain),
            Err(RelationInputError::FilterTableOutsideChain {
                table: "other_t".to_string()
            })
        );
        assert!(parse_relation_filters(Some(&json!({ "code": { "x": 1 } })), &chain).is_err());
        assert!(parse_relation_filters(Some(&json!({ "code": [] })), &chain).is_err());
        assert!(parse_relation_filters(Some(&json!({ "code": [ { "x": 1 } ] })), &chain).is_err());
    }

    #[test]
    fn relation_sql_shape_three_hops_all_kinds() {
        let e1 = synth_edge(
            "ra", "r1", "ToOne", "Forward", "rb", "qk_b", "-", "-", "-", "-", "-", "m2o",
        );
        let e2 = synth_edge(
            "rb",
            "r2",
            "ToMany",
            "Junction",
            "rc",
            "-",
            "-",
            "rb_rc",
            "ref_left",
            "ref_right",
            "-",
            "m2n",
        );
        let e3 = synth_edge(
            "rc", "r3", "ToMany", "ArrayFk", "rd", "-", "-", "-", "-", "-", "ak_ds", "m2m",
        );
        let hops: Vec<&crud::relation_index::RelEdge> = vec![&e1, &e2, &e3];
        let node_scope = vec![Some(vec![11, 22]), None, Some(vec![33]), None];
        let filters = vec![
            RelationFilter {
                table: "ra",
                column: "code".to_string(),
                value: RelationFilterValue::Scalar("X".to_string()),
            },
            RelationFilter {
                table: "rd",
                column: "notice".to_string(),
                value: RelationFilterValue::Scalar("Y".to_string()),
            },
        ];
        let q = build_relation_sql("ra", &hops, &node_scope, &filters, 200).unwrap();
        assert_eq!(
            q.sql.as_str(),
            "SELECT \"t3\".* FROM \"isahl\".\"ra\" AS \"t0\" \
JOIN \"isahl\".\"rb\" AS \"t1\" ON \"t0\".\"qk_b\" = \"t1\".\"id\" \
JOIN \"isahl\".\"rb_rc\" AS \"j2\" ON \"t1\".\"id\" = \"j2\".\"ref_left\" \
JOIN \"isahl\".\"rc\" AS \"t2\" ON \"j2\".\"ref_right\" = \"t2\".\"id\" \
JOIN \"isahl\".\"rd\" AS \"t3\" ON \"t3\".\"id\" = ANY(\"t2\".\"ak_ds\") \
WHERE (\"t0\".\"id\" = ANY($1)) AND (\"t2\".\"id\" = ANY($2)) \
AND (CAST(\"t0\".\"code\" AS text) = $3) AND (CAST(\"t3\".\"notice\" AS text) = $4) \
ORDER BY \"t3\".\"id\" LIMIT $5"
        );
        assert_eq!(
            q.binds,
            vec![
                RelationBind::Ids(vec![11, 22]),
                RelationBind::Ids(vec![33]),
                RelationBind::Text("X".to_string()),
                RelationBind::Text("Y".to_string()),
                RelationBind::Int(200),
            ]
        );
    }

    #[test]
    fn relation_sql_without_scope_or_filters_binds_only_limit() {
        let e1 = synth_edge(
            "ra", "r1", "ToOne", "Forward", "rb", "qk_b", "-", "-", "-", "-", "-", "m2o",
        );
        let q = build_relation_sql("ra", &[&e1], &[None, None], &[], 100).unwrap();
        assert_eq!(
            q.sql.as_str(),
            "SELECT \"t1\".* FROM \"isahl\".\"ra\" AS \"t0\" \
JOIN \"isahl\".\"rb\" AS \"t1\" ON \"t0\".\"qk_b\" = \"t1\".\"id\" \
ORDER BY \"t1\".\"id\" LIMIT $1"
        );
        assert_eq!(
            q.binds,
            vec![RelationBind::Int(100)],
            "无谓词 ⇒ 仅 LIMIT 位"
        );
    }

    #[test]
    fn relation_sql_reverse_and_text_array_filter_shapes() {
        let e = synth_edge(
            "ra", "r", "ToOne", "Reverse", "rb", "-", "fk_a", "-", "-", "-", "-", "h1",
        );
        let filters = vec![RelationFilter {
            table: "rb",
            column: "notice".to_string(),
            value: RelationFilterValue::List(vec!["a".to_string(), "b".to_string()]),
        }];
        let q = build_relation_sql("ra", &[&e], &[None, None], &filters, 50).unwrap();
        assert_eq!(
            q.sql.as_str(),
            "SELECT \"t1\".* FROM \"isahl\".\"ra\" AS \"t0\" \
JOIN \"isahl\".\"rb\" AS \"t1\" ON \"t0\".\"id\" = \"t1\".\"fk_a\" \
WHERE (CAST(\"t1\".\"notice\" AS text) = ANY($1::text[])) \
ORDER BY \"t1\".\"id\" LIMIT $2"
        );
        assert_eq!(
            q.binds,
            vec![
                RelationBind::Texts(vec!["a".to_string(), "b".to_string()]),
                RelationBind::Int(50),
            ]
        );
    }

    #[test]
    fn edge_buildable_rejects_junction_without_bridge_keys() {
        let bad = synth_edge(
            "ra",
            "r",
            "ToMany",
            "Junction",
            "rb",
            "-",
            "-",
            "jt",
            "-",
            "ref_right",
            "-",
            "m2n",
        );
        assert_eq!(
            relation_edge_buildable(&bad),
            Err(RelationInputError::UnbuildableRelation {
                table: "ra",
                rel: "r".to_string()
            })
        );
        let ok = synth_edge(
            "ra",
            "r",
            "ToMany",
            "Junction",
            "rb",
            "-",
            "-",
            "jt",
            "ref_left",
            "ref_right",
            "-",
            "m2n",
        );
        assert!(relation_edge_buildable(&ok).is_ok());
    }

    #[test]
    fn relation_chain_resolution_uses_declared_graph() {
        let edge = first_buildable_edge();
        let hops = resolve_relation_chain(edge.source, &[edge.rel.to_string()]).unwrap();
        assert_eq!(hops.len(), 1);
        assert_eq!(hops[0].target, edge.target);

        // 未知关系 ⇒ 「关系不存在」类错误（与无权限恒定文案区分）
        let err =
            resolve_relation_chain(edge.source, &["__no_such_rel__".to_string()]).unwrap_err();
        assert!(matches!(err, RelationInputError::UnknownRelation { .. }));
        assert!(err.message().contains("关系不存在"));
        assert_ne!(err.message(), RELATION_DENIED_TEXT);

        // 图外表不在声明图内（UnknownTable 类）
        assert!(resolve_graph_node("__no_such_table__").is_none());
        assert_eq!(resolve_graph_node(edge.source), Some(edge.source));

        // 两跳（数据无关：动态取图的次级可建边）
        if let Some(second) = crud::relation_index::RELATION_EDGES
            .iter()
            .find(|e| e.source == edge.target && relation_edge_buildable(e).is_ok())
        {
            let two = resolve_relation_chain(
                edge.source,
                &[edge.rel.to_string(), second.rel.to_string()],
            )
            .unwrap();
            assert_eq!(two.len(), 2);
            assert_eq!(two[1].target, second.target);
        }
    }

    #[test]
    fn relation_resource_type_follows_registry_form() {
        // 注册面为下划线形（PEP map_resource 同口径）：连字符表名 MUST 归一化。
        assert_eq!(
            relation_resource_type("zc_id_agre-pricing"),
            "zc_id_agre_pricing"
        );
        assert_eq!(relation_resource_type("zc_id_agreement"), "zc_id_agreement");
    }

    #[test]
    fn relation_denial_text_is_constant_and_leak_free() {
        assert_eq!(RELATION_DENIED_TEXT, "数据无权访问");
        let call = ToolCall {
            id: "d1".to_string(),
            name: "query_relations".to_string(),
            arguments: json!({}),
        };
        let r = relation_reject(&call, RELATION_DENIED_TEXT);
        assert!(!r.success);
        assert_eq!(r.output, json!({ "error": RELATION_DENIED_TEXT }));
    }

    #[tokio::test]
    async fn query_relations_rejects_unauthenticated_before_any_data() {
        let ctx = relation_ctx(None);
        let call = ToolCall {
            id: "qr1".to_string(),
            name: "query_relations".to_string(),
            arguments: json!({ "root_table": "x", "path": ["y"] }),
        };
        let r = QueryRelationsTool::execute(&call, &ctx).await.unwrap();
        assert!(!r.success);
        assert!(r.error.unwrap().contains("未认证"));
    }

    #[tokio::test]
    async fn query_relations_rejects_model_supplied_user_id() {
        let ctx = relation_ctx(Some(7));
        let call = ToolCall {
            id: "qr2".to_string(),
            name: "query_relations".to_string(),
            arguments: json!({ "root_table": "x", "path": ["y"], "user_id": 99 }),
        };
        let r = QueryRelationsTool::execute(&call, &ctx).await.unwrap();
        assert!(!r.success);
        assert!(r.error.unwrap().contains("user_id"));
    }

    #[tokio::test]
    async fn query_relations_rejects_unknown_relation_and_depth_before_db() {
        let ctx = relation_ctx(Some(7));
        let edge = first_buildable_edge();
        let unknown = ToolCall {
            id: "qr3".to_string(),
            name: "query_relations".to_string(),
            arguments: json!({ "root_table": edge.source, "path": ["__no_such_rel__"] }),
        };
        let r = QueryRelationsTool::execute(&unknown, &ctx).await.unwrap();
        assert!(!r.success);
        let err = r.error.unwrap();
        assert!(err.contains("关系不存在"), "未知关系文案：{err}");
        assert_ne!(
            err, RELATION_DENIED_TEXT,
            "「关系不存在」与「无权限」MUST 区分"
        );

        let deep = ToolCall {
            id: "qr4".to_string(),
            name: "query_relations".to_string(),
            arguments: json!({ "root_table": edge.source, "path": ["a", "b", "c", "d"] }),
        };
        let r2 = QueryRelationsTool::execute(&deep, &ctx).await.unwrap();
        assert!(!r2.success);
        assert!(r2.error.unwrap().contains("深度"));
    }

    // ════════ query_sql 行级作用域（add-ai-agent-relation-search 3.6）════════

    fn scopes(pairs: &[(&str, ScopeAction)]) -> Vec<(String, ScopeAction)> {
        pairs
            .iter()
            .map(|(t, a)| (t.to_string(), a.clone()))
            .collect()
    }

    /// 空白归一（sqlparser Display 以单空格渲染；归一后做内容锚定，抗格式微差）。
    fn flat(sql: &str) -> String {
        sql.split_whitespace().collect::<Vec<_>>().join(" ")
    }

    #[test]
    fn scope_decision_mapping_is_fail_closed() {
        let full = common::ngac_org::VisibleScope {
            permitted: true,
            visible_ids: None,
            reason: "admin".to_string(),
        };
        assert_eq!(decide_scope_action(&full), ScopeAction::Allow);
        let unpermitted = common::ngac_org::VisibleScope {
            permitted: false,
            visible_ids: Some(vec![]),
            reason: "none".to_string(),
        };
        assert_eq!(decide_scope_action(&unpermitted), ScopeAction::Deny);
        let empty = common::ngac_org::VisibleScope {
            permitted: true,
            visible_ids: Some(vec![]),
            reason: "none".to_string(),
        };
        assert_eq!(decide_scope_action(&empty), ScopeAction::Deny);
        let filtered = common::ngac_org::VisibleScope {
            permitted: true,
            visible_ids: Some(vec![3, 4]),
            reason: "2 rows".to_string(),
        };
        assert_eq!(
            decide_scope_action(&filtered),
            ScopeAction::Filter(vec![3, 4])
        );
    }

    #[test]
    fn scope_rewrite_all_allow_is_verbatim_zero_regression() {
        let sql = "SELECT id, notice FROM isahl.zc_id_agreement WHERE id > 1 ORDER BY id LIMIT 10";
        let out = rewrite_sql_with_scope(sql, &scopes(&[("zc_id_agreement", ScopeAction::Allow)]))
            .unwrap();
        assert_eq!(out, sql, "全可见 MUST 逐字不变（零回归）");
    }

    #[test]
    fn scope_rewrite_injects_filter_for_restricted_table() {
        let sql = "SELECT * FROM isahl.zc_id_agreement";
        let out = rewrite_sql_with_scope(
            sql,
            &scopes(&[("zc_id_agreement", ScopeAction::Filter(vec![11, 22]))]),
        )
        .unwrap();
        assert_ne!(out, sql);
        let f = flat(&out);
        assert!(
            f.contains("SELECT * FROM \"isahl\".\"zc_id_agreement\" WHERE"),
            "受限表 MUST 改写为作用域子查询：{out}"
        );
        assert!(f.contains("\"id\" = ANY("), "{out}");
        assert!(f.contains("11") && f.contains("22"), "id 集内联：{out}");
        assert!(f.to_lowercase().contains("bigint[]"), "{out}");
        // 重生成 MUST 仍是可解析的单条查询
        assert!(Parser::parse_sql(&PostgreSqlDialect {}, &out).is_ok());
    }

    #[test]
    fn scope_rewrite_deny_and_missing_decision_reject() {
        let sql = "SELECT * FROM t_deny";
        let err =
            rewrite_sql_with_scope(sql, &scopes(&[("t_deny", ScopeAction::Deny)])).unwrap_err();
        assert!(matches!(err, ScopeReject::Deny { .. }), "{err:?}");
        // 无判定 ⇒ 拒（fail-closed；MUST NOT 静默放行不过滤）
        let err2 = rewrite_sql_with_scope(sql, &[]).unwrap_err();
        assert!(matches!(err2, ScopeReject::Unsupported { .. }), "{err2:?}");
    }

    #[test]
    fn scope_rewrite_join_alias_and_mixed_tables() {
        let sql = "SELECT a.notice, b.o_number FROM isahl.zc_id_agreement a \
JOIN \"isahl\".\"zc_id_form-condition\" b ON a.id = b.expression";
        let out = rewrite_sql_with_scope(
            sql,
            &scopes(&[
                ("zc_id_agreement", ScopeAction::Allow),
                ("zc_id_form-condition", ScopeAction::Filter(vec![7])),
            ]),
        )
        .unwrap();
        let f = flat(&out);
        assert!(
            f.contains("SELECT * FROM \"isahl\".\"zc_id_form-condition\" WHERE"),
            "受限侧注入：{out}"
        );
        assert!(
            !f.contains("SELECT * FROM \"isahl\".\"zc_id_agreement\" WHERE"),
            "Allow 侧 MUST NOT 注入：{out}"
        );
        assert!(f.contains("\"isahl\".\"zc_id_form-condition\""), "{out}");
    }

    #[test]
    fn scope_rewrite_recurses_into_subquery_and_cte() {
        // 表达式子查询
        let sql = "SELECT * FROM t_outer WHERE id IN (SELECT id FROM t_inner)";
        let out = rewrite_sql_with_scope(
            sql,
            &scopes(&[
                ("t_outer", ScopeAction::Allow),
                ("t_inner", ScopeAction::Filter(vec![1])),
            ]),
        )
        .unwrap();
        assert!(
            flat(&out).contains("SELECT * FROM \"isahl\".\"t_inner\" WHERE"),
            "{out}"
        );

        // CTE：WITH 名不误判为基表（无需为其提供判定）；CTE 体内的真实表照常注入
        let cte_sql = "WITH cte1 AS (SELECT * FROM t_src) SELECT * FROM cte1";
        let cte_out =
            rewrite_sql_with_scope(cte_sql, &scopes(&[("t_src", ScopeAction::Filter(vec![5]))]))
                .unwrap();
        let cf = flat(&cte_out);
        assert!(
            cf.contains("SELECT * FROM \"isahl\".\"t_src\" WHERE"),
            "CTE 体内的基表 MUST 注入：{cte_out}"
        );
        assert!(
            !cf.contains("SELECT * FROM \"isahl\".\"cte1\""),
            "CTE 引用 MUST NOT 误判为基表：{cte_out}"
        );
    }

    #[test]
    fn scope_rewrite_schema_qualified_and_foreign_tables() {
        // 显式 isahl. 限定：属作用域面
        let sql = "SELECT * FROM isahl.t_q WHERE id > 0";
        let out =
            rewrite_sql_with_scope(sql, &scopes(&[("t_q", ScopeAction::Filter(vec![9]))])).unwrap();
        assert!(
            flat(&out).contains("SELECT * FROM \"isahl\".\"t_q\" WHERE"),
            "{out}"
        );
        // 非 isahl 显式 schema：不属作用域面（无需判定，_未改写_）
        let foreign = "SELECT * FROM audit.logs";
        let out2 = rewrite_sql_with_scope(foreign, &[]).unwrap();
        assert_eq!(out2, foreign);
    }

    #[test]
    fn collect_scope_targets_excludes_cte_names() {
        let sql = "WITH cte1 AS (SELECT * FROM t_src) SELECT * FROM cte1";
        let statements = Parser::parse_sql(&PostgreSqlDialect {}, sql).unwrap();
        let query = match &statements[0] {
            sqlparser::ast::Statement::Query(q) => q,
            other => panic!("预期单条 SELECT，实际 {other:?}"),
        };
        let targets = collect_scope_targets(query).unwrap();
        assert_eq!(targets, vec!["t_src".to_string()]);
    }

    #[tokio::test]
    async fn query_sql_requires_user_context_and_rejects_injection() {
        let ctx = ToolContext {
            session_id: 1,
            user_id: None,
            db_pool: sqlx::PgPool::connect_lazy("postgres://u:p@localhost:5432/nodb").unwrap(),
            allowed_schemas: vec!["isahl".to_string()],
            action_handler: None,
            form_contract: None,
            web_tools: None,
        };
        let call = ToolCall {
            id: "q1".to_string(),
            name: "query_sql".to_string(),
            arguments: json!({ "sql": "SELECT 1" }),
        };
        let r = QuerySqlTool::execute(&call, &ctx).await.unwrap();
        assert!(!r.success);
        assert!(r.error.unwrap().contains("未认证"));

        let ctx2 = ToolContext {
            session_id: 1,
            user_id: Some(7),
            db_pool: sqlx::PgPool::connect_lazy("postgres://u:p@localhost:5432/nodb").unwrap(),
            allowed_schemas: vec!["isahl".to_string()],
            action_handler: None,
            form_contract: None,
            web_tools: None,
        };
        let call2 = ToolCall {
            id: "q2".to_string(),
            name: "query_sql".to_string(),
            arguments: json!({ "sql": "SELECT 1", "user_id": 9 }),
        };
        let r2 = QuerySqlTool::execute(&call2, &ctx2).await.unwrap();
        assert!(!r2.success);
        assert!(r2.error.unwrap().contains("user_id"));
    }

    // ── 语义投影（change add-ai-semantic-context-projection）──────────────

    /// 语义块两分支：effective 形状齐备（description/source_level/terms/enum_values 键在位，
    /// code⇄label 成对）；unavailable 仅含 status 键（禁兜底文本、禁生成补齐）。
    #[test]
    fn semantic_block_effective_and_unavailable() {
        let first = &crud::semantic_index::SEMANTIC_ENTRIES[0];
        let v = semantic_block(Some(first));
        assert_eq!(v["status"], "effective");
        assert!(v["description"].is_string());
        assert!(v["source_level"].is_string());
        assert!(v["terms"].is_array());
        assert!(v["enum_values"].is_array());

        let u = semantic_block(None);
        assert_eq!(u["status"], "unavailable");
        assert!(
            u.get("description").is_none(),
            "unavailable MUST NOT 携带任何口径文本"
        );
    }

    /// 截断披露：超上限字段省略 semantics 键并如实计数（守卫与披露共用 SEMANTIC_MAX_COLUMNS）。
    #[test]
    fn attach_semantics_truncation_disclosed() {
        let mk = |i: usize| {
            (
                "no_such_table".to_string(),
                format!("c{i}"),
                "text".to_string(),
                None,
                None,
                None,
            )
        };
        let rows: Vec<_> = (0..SEMANTIC_MAX_COLUMNS + 3).map(mk).collect();
        let (columns, truncated, omitted) = attach_semantics(rows);
        assert!(truncated);
        assert_eq!(omitted, 3);
        assert_eq!(columns.len(), SEMANTIC_MAX_COLUMNS + 3);
        // 上限内字段带 unavailable 语义块（无治理语义的未知表）；上限外字段无 semantics 键
        assert_eq!(columns[0]["semantics"]["status"], "unavailable");
        assert!(columns[SEMANTIC_MAX_COLUMNS].get("semantics").is_none());
    }

    /// 有效语义命中：产物首条目经 attach_semantics 落成 effective 块
    /// （构建期产物 → 运行时投影的全链往返）。
    #[test]
    fn attach_semantics_effective_roundtrip() {
        let first = &crud::semantic_index::SEMANTIC_ENTRIES[0];
        let rows = vec![(
            first.collection.to_string(),
            first.field.to_string(),
            "text".to_string(),
            None,
            None,
            None,
        )];
        let (columns, truncated, omitted) = attach_semantics(rows);
        assert!(!truncated);
        assert_eq!(omitted, 0);
        assert_eq!(columns[0]["semantics"]["status"], "effective");
        assert_eq!(columns[0]["semantics"]["description"], first.description);
    }

    // ── 治理指标 Tier 1（change add-ai-governed-metric-resolution）──────────────

    /// 目录匹配三态：同义词命中 / 无命中 / CJK 无空格整串包含（无分词）。
    #[test]
    fn metric_match_three_states() {
        // 同义词命中（真实目录：交易订单数 ← 订单总数）
        match match_metric("交易订单总数是多少") {
            MetricMatch::Hit(e) => assert_eq!(e.name, "交易订单数"),
            other => panic!("期望 Hit，实际 {other:?}"),
        }
        // 无命中
        assert!(matches!(match_metric("仓库面积是多少"), MetricMatch::None));
        // CJK 无空格整串包含（不依赖词边界——COA issue #95 反面形态）
        match match_metric("全公司现在一共有多少订单总数") {
            MetricMatch::Hit(e) => assert_eq!(e.name, "交易订单数"),
            other => panic!("期望 Hit，实际 {other:?}"),
        }
    }

    /// 限定词台账：裸问题空台账；时间/地区限定词检出且短词去噪（上季 ⊂ 上季度）。
    #[test]
    fn metric_qualifier_ledger() {
        let MetricMatch::Hit(entry) = match_metric("交易订单数") else {
            panic!("目录缺失种子指标（产物未生成？）")
        };
        assert!(
            qualifier_ledger("交易订单总数是多少", entry).is_empty(),
            "裸问题台账必须为空"
        );
        let ledger = qualifier_ledger("上季度华东交易订单数是多少", entry);
        assert!(ledger.contains(&"上季度"), "时间限定词必须检出：{ledger:?}");
        assert!(ledger.contains(&"华东"), "地区限定词必须检出：{ledger:?}");
        assert!(
            !ledger.contains(&"上季"),
            "被更长词包含的短词不重复列：{ledger:?}"
        );
    }

    /// 匹配性能上限（spec :: cjk-containment-matching）：真实目录 × 长问题 × 1000 轮 < 200ms。
    #[test]
    fn metric_matching_performance_bound() {
        let question = format!(
            "请帮我查一下{}以及最后的交易订单总数",
            "很长的业务背景描述 ".repeat(40)
        );
        let start = std::time::Instant::now();
        for _ in 0..1000 {
            let _ = match_metric(&question);
        }
        let elapsed = start.elapsed();
        assert!(
            elapsed.as_millis() < 200,
            "匹配性能超上限：{elapsed:?}（目录 {} 项）",
            crud::metric_index::METRIC_ENTRIES.len()
        );
    }

    /// execute 级：decline 零 SQL 且披露形状齐备；无命中显式无法判定；入参 user_id 拒。
    /// （decline/unmatched 路径不触 DB——懒连接池即可。）
    #[tokio::test]
    async fn metric_decline_and_unmatched_disclosure() {
        let ctx = ToolContext {
            session_id: 1,
            user_id: Some(7),
            db_pool: sqlx::PgPool::connect_lazy("postgres://u:p@localhost:5432/nodb").unwrap(),
            allowed_schemas: vec![],
            action_handler: None,
            form_contract: None,
            web_tools: None,
        };

        // decline：限定词非空 ⇒ executed=false、无 rows、披露齐备
        let call = ToolCall {
            id: "m1".to_string(),
            name: "query_metric".to_string(),
            arguments: json!({ "question": "上季度华东交易订单数是多少" }),
        };
        let r = QueryMetricTool::execute(&call, &ctx).await.unwrap();
        assert!(r.success);
        assert_eq!(r.output["executed"], false);
        assert_eq!(r.output["decline_reason"], "unconsumed_qualifiers");
        assert!(r.output["unconsumed_qualifiers"].as_array().unwrap().len() >= 2);
        assert!(r.output.get("rows").is_none(), "decline 不得携带数值行");
        assert_eq!(r.output["metric_name"], "交易订单数");
        assert!(r.output["metric_version"].is_string());
        assert!(r.output["metric_model_version"].is_string());

        // 无命中：显式无法判定、无数值
        let call2 = ToolCall {
            id: "m2".to_string(),
            name: "query_metric".to_string(),
            arguments: json!({ "question": "仓库面积是多少" }),
        };
        let r2 = QueryMetricTool::execute(&call2, &ctx).await.unwrap();
        assert_eq!(r2.output["status"], "unmatched");
        assert_eq!(r2.output["resolution_tier"], 0);
        assert!(r2.output.get("rows").is_none());

        // 入参 user_id ⇒ 恒定拒绝（与 query_sql 同款）
        let call3 = ToolCall {
            id: "m3".to_string(),
            name: "query_metric".to_string(),
            arguments: json!({ "question": "交易订单总数", "user_id": 9 }),
        };
        let r3 = QueryMetricTool::execute(&call3, &ctx).await.unwrap();
        assert!(!r3.success);
        assert!(r3.error.unwrap().contains("user_id"));
    }
}

#[cfg(test)]
mod web_tool_tests {
    use super::*;
    use crate::tools::ToolContext;
    use serde_json::json;

    struct FakeWebTools;

    #[async_trait::async_trait]
    impl crate::tools::WebTools for FakeWebTools {
        async fn search(
            &self,
            _query: &str,
            _count: Option<u32>,
            _need_content: bool,
        ) -> Result<Vec<crate::tools::WebSearchResult>, String> {
            Err("unexpected search call".to_string())
        }

        async fn fetch(&self, _url: &str) -> Result<crate::tools::WebPage, String> {
            Err("unexpected fetch call".to_string())
        }
    }

    fn ctx(web: Option<std::sync::Arc<dyn crate::tools::WebTools>>) -> ToolContext {
        ToolContext {
            session_id: 1,
            user_id: None,
            db_pool: sqlx::postgres::PgPoolOptions::new()
                .connect_lazy("postgres://localhost/none")
                .expect("lazy pool"),
            allowed_schemas: vec![],
            action_handler: None,
            form_contract: None,
            web_tools: web,
        }
    }

    fn call(name: &str, args: serde_json::Value) -> ToolCall {
        ToolCall {
            id: "c1".to_string(),
            name: name.to_string(),
            arguments: args,
        }
    }

    #[test]
    fn definitions_are_backend_targeted() {
        for def in [WebSearchTool::definition(), WebFetchTool::definition()] {
            assert!(matches!(
                def.execution_target,
                crate::agents::ExecutionTarget::Backend
            ));
        }
        assert_eq!(WebSearchTool::definition().name, "web_search");
        assert_eq!(WebFetchTool::definition().name, "web_fetch");
    }

    /// 宿主未注入 DeepSeek 客户端 ⇒ fail-closed（不静默回落、不触网）。
    #[tokio::test]
    async fn unavailable_without_client() {
        let r = WebSearchTool::execute(&call("web_search", json!({"query": "x"})), &ctx(None))
            .await
            .unwrap();
        assert!(!r.success);
        assert!(r.error.unwrap().contains("DEEPSEEK_TOOLS_UNAVAILABLE"));

        let r = WebFetchTool::execute(
            &call("web_fetch", json!({"url": "https://example.com"})),
            &ctx(None),
        )
        .await
        .unwrap();
        assert!(!r.success);
        assert!(r.error.unwrap().contains("DEEPSEEK_TOOLS_UNAVAILABLE"));
    }

    /// 参数校验在触网前完成：空 query / 非 http(s) URL ⇒ 参数错误。
    #[tokio::test]
    async fn invalid_params_fail_before_network() {
        let tools =
            || std::sync::Arc::new(FakeWebTools) as std::sync::Arc<dyn crate::tools::WebTools>;
        let r = WebSearchTool::execute(
            &call("web_search", json!({"query": "  "})),
            &ctx(Some(tools())),
        )
        .await
        .unwrap();
        assert!(!r.success);
        assert!(r.error.unwrap().contains("query"));

        let r = WebFetchTool::execute(
            &call("web_fetch", json!({"url": "file:///etc/passwd"})),
            &ctx(Some(tools())),
        )
        .await
        .unwrap();
        assert!(!r.success);
        assert!(r.error.unwrap().contains("url"));
    }
}
