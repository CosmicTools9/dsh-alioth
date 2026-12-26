//! # M1-SEAM: depends on ai-agent M1 APIs (see design.md D2.1-D2.4)
//!
//! M1（ai-agent/llm）与 M2（Gateway）跨层契约的接缝文件：所有消费 M1 新
//! API 的代码集中在本文件（ActionHandler / with_allowed_tools /
//! with_event_sink / ToolRunResult.usage）。M1 已 merge（d34528ee7e），本文件
//! 必须真实编译通过。导出面保持 Gateway 内部类型为主，M1 类型仅经 trait
//! object / 工具端口适配使用。
//!
//! 内容：
//! - `GatewayActionHandler`：业务动作真实执行侧（batch_approve → approvals
//!   服务层；send_notification → system_push 落库服务；status_transition →
//!   trigger_crud 通用 UPDATE（agent allowed_schemas 域门禁 + 触发器 NGAC
//!   钩子）；generate_document → 草稿 assistant 消息落库）
//! - `GatewayToolPort`：DbToolAdapter 包装——为 execute_action 工具注入
//!   action_handler（M1 的 DbToolAdapter 面向纯 DB 工具，handler 为 None）
//! - `tool_result_usage`：ToolRunResult.usage（D2.4）→ canonical JSON
//!
//! 动作清单与确认级 MUST NOT 在本文件手工枚举——唯一真相源 = ai-agent 的
//! 动作目录（`ai_agent::tools::action_catalogue`，change `add-action-catalogue`）；
//! 流式事件类型 MUST NOT 逐变体对拷——`TurnStreamEvent` 已是 M1
//! `ToolStreamEvent` 的别名（change `retire-tool-passthrough`）。

use async_trait::async_trait;
use common::sql_dispatch::{DynamicSql, Ident, SqlPart};
use serde_json::{json, Value};
use sqlx::PgPool;
use std::collections::HashMap;
use std::sync::Arc;

use ai_agent::agents::tool_orchestrator::{
    ActionHandler, DbToolAdapter, ToolExecutionPort, ToolRunResult,
};
use ai_agent::tools::action_catalogue::ActionCatalogue;
use ai_agent::tools::form_contract::FormContract;
use ai_agent::tools::registry::ToolRegistry;
use ai_agent::tools::{ToolCall, ToolContext, ToolResult};

use common::messaging::MessagingService;
use framework_workspace_approval::{ApprovalActor, ApprovalService};

use crate::api::chat_sessions::ports::MessageStorePort;
use crate::notification::db_messaging::DbMessagingService;

/// 工具路径本轮 token 用量（D2.4）：ToolRunResult.usage 归一为
/// ai-agent TokenUsage JSON（prompt/completion/total，与 orchestrator
/// 无工具路径形态同构）。
pub fn tool_result_usage(result: &ToolRunResult) -> Option<Value> {
    serde_json::to_value(&result.usage).ok()
}

/// E7（upgrade-chat-ai-tool-surface）：本轮工具调用记录 → 落 `chat_message_meta.tool_calls`。
/// 每项含 `name` / `arguments` / `success` / `output`（按既有 4000 字符口径截断）；
/// 无工具调用 → None（不落该列）。落库供追溯与审计；读取侧由历史重建渲染
/// **有界注记**（单调用 ≤300 / 单条 ≤600 字符；批 ④ `tool-trace-cross-turn`），
/// MUST NOT 整体回灌原始输出。
pub fn tool_calls_json(result: &ToolRunResult) -> Option<Value> {
    if result.tool_calls.is_empty() {
        return None;
    }
    let calls: Vec<Value> = result
        .tool_calls
        .iter()
        .map(|c| {
            json!({
                "name": c.name,
                "arguments": c.arguments,
                "success": c.success,
                "output": truncate_tool_output(&c.output),
            })
        })
        .collect();
    Some(Value::Array(calls))
}

// ============================================
// C3 工具结果截断（fix-chat-ai-capability-gaps D2.2）
// ============================================

/// 工具结果序列化上限：超过即截断（LLM 看到的单工具结果正文 ≤4000 字符）。
const TOOL_OUTPUT_CAP: usize = 4000;

/// C3 纯函数：`text` 为工具 output 的序列化字符串。>4000 字符 → 保留前
/// 4000 字符 + 追加「…[结果截断，共 N 行 / 共 N 字符]」（N 从原文统计）；
/// ≤4000 原样返回。边界（恰 4000/超/行数统计）单测覆盖。
pub fn truncate_tool_output(text: &str) -> String {
    if text.chars().count() <= TOOL_OUTPUT_CAP {
        return text.to_string();
    }
    let head: String = text.chars().take(TOOL_OUTPUT_CAP).collect();
    let lines = text.lines().count();
    let chars = text.chars().count();
    format!("{}…[结果截断，共 {} 行 / 共 {} 字符]", head, lines, chars)
}

/// Gateway 包装层截断器：ToolResult 出向（回 ai-agent）前，output 序列化
/// 超限 → 以截断文本替换 output（ai-agent execute_one 仅 output.to_string()
/// 渲染——续问 prompt 与 ToolEnd 事件同受此限）。不达标原样返回。
fn cap_tool_result(mut result: ToolResult) -> ToolResult {
    let serialized = result.output.to_string();
    let capped = truncate_tool_output(&serialized);
    if capped != serialized {
        result.output = Value::String(capped);
    }
    result
}

/// C8/D2.4：审计 user_email 解析——会话属主主邮箱（`isahl_auth.auth_user_emails`
/// 主邮箱读径）；缺省（测试/历史用户、无邮箱等）回落 `user:{id}`
/// （audit user_email NOT NULL 且非空校验——保证审计行必可写、不因邮箱缺失静默丢行）。
pub(crate) async fn resolve_user_email(pool: &PgPool, user_id: i64) -> String {
    match sqlx::query_scalar::<_, String>(
        "SELECT (SELECT e.email FROM isahl_auth.auth_user_emails e \
          WHERE e.fk_user = u.id AND e.deleted_at IS NULL \
          ORDER BY e.is_primary DESC, e.id LIMIT 1) \
         FROM isahl_auth.auth_users u WHERE u.id = $1",
    )
    .bind(user_id)
    .fetch_optional(pool)
    .await
    {
        Ok(Some(email)) if !email.is_empty() => email,
        _ => format!("user:{}", user_id),
    }
}

// ============================================
// GatewayActionHandler
// ============================================

/// 业务动作真实执行侧（fix-chat-ai-feature-gaps D2.1）。
///
/// 确认级别映射（design D2.1 定）：batch_approve / status_transition = Explicit
/// （必须 confirmed=true）；send_notification = Preview；generate_document = None。
/// HTTP execute-action 端点与 LLM execute_action 工具（经 GatewayToolPort 注入
/// ToolContext.action_handler）共用本实现——单实现无 HTTP 自调用。
pub struct GatewayActionHandler {
    pool: PgPool,
}

impl GatewayActionHandler {
    pub fn new(pool: PgPool) -> Self {
        Self { pool }
    }

    /// HTTP 直接执行入口（orchestrator.execute_action 调用）：
    /// 与工具路径同实现，仅 ctx 由调用方构造（allowed_schemas 来自 agent 配置）。
    ///
    /// 派发 MUST 按 id 查**动作目录**（声明单源 action-catalogue.json）——未知 id 显式失败
    /// （`UNKNOWN_ACTION_TYPE`）。路由按声明的执行体绑定：`trigger_crud` = 通用实体推进
    /// 执行体；`local:<fn>` = 平台本地执行体键（冻结面）。动作清单数据驱动（新增动作 =
    /// 加声明实例，复用既有/通用执行体零 Rust）；本地执行体键解析 fail-closed
    /// （`UNRESOLVED_EXECUTOR*`），MUST NOT 静默回落。
    pub async fn run_action(
        &self,
        action_type: &str,
        target_ids: &[i64],
        params: &Value,
        ctx: &ToolContext,
    ) -> Result<Value, String> {
        let spec = ActionCatalogue::get(action_type)
            .ok_or_else(|| format!("UNKNOWN_ACTION_TYPE: {}", action_type))?;
        match spec.executor.kind.as_str() {
            "trigger_crud" => self.status_transition(target_ids, params, ctx).await,
            "local" => match spec.executor.fn_key.as_deref() {
                Some("batch_approve") => self.batch_approve(target_ids, params, ctx).await,
                Some("send_notification") => self.send_notification(target_ids, params, ctx).await,
                Some("generate_document") => self.generate_document(target_ids, params, ctx).await,
                Some("ngac_org_policy_apply") => self.ngac_org_policy_apply(params, ctx).await,
                Some("ngac_strategy_apply") => self.ngac_strategy_apply(params, ctx).await,
                Some("system_config_apply") => self.system_config_apply(params, ctx).await,
                other => Err(format!(
                    "UNRESOLVED_EXECUTOR: {} -> local:{:?}",
                    action_type, other
                )),
            },
            other => Err(format!(
                "UNRESOLVED_EXECUTOR_KIND: {} -> {}",
                action_type, other
            )),
        }
    }

    /// 系统设置动作（add-system-config-ai-action 2.3）：admin 门控 + 逐项执行在
    /// `system_config_action` 模块（凭证加密与 `system_config.*` 审计口径等价复刻）。
    /// 确认级沿用 fail-safe `Explicit`（orchestrator 已要求 confirmed）。
    async fn system_config_apply(
        &self,
        params: &Value,
        ctx: &ToolContext,
    ) -> Result<Value, String> {
        let user_id = ctx
            .user_id
            .ok_or_else(|| "UNAUTHENTICATED: 系统设置变更需要用户上下文".to_string())?;
        super::system_config_action::apply(&self.pool, user_id, params).await
    }

    /// 权限规范动作（route-ngac-policy-authoring-through-ai-assist 2.2）：
    /// admin 门控 + 逐项执行在 `org_policy_action` 模块（sso feature 面）。
    /// 确认级沿用 fail-safe `Explicit`（orchestrator 已要求 confirmed）。
    #[cfg(feature = "sso")]
    async fn ngac_org_policy_apply(
        &self,
        params: &Value,
        ctx: &ToolContext,
    ) -> Result<Value, String> {
        let user_id = ctx
            .user_id
            .ok_or_else(|| "UNAUTHENTICATED: 权限规范写入需要用户上下文".to_string())?;
        super::org_policy_action::apply(&self.pool, user_id, params).await
    }

    /// 非 sso 宿主：无 NGAC 权限规范面。
    #[cfg(not(feature = "sso"))]
    async fn ngac_org_policy_apply(
        &self,
        _params: &Value,
        _ctx: &ToolContext,
    ) -> Result<Value, String> {
        Err("NGAC_ORG_POLICY_UNAVAILABLE: 本部署未启用 sso feature".to_string())
    }

    /// NGAC 策略操作动作（wire-nl-assist-into-assistant）：
    /// admin 门控 + 逐项执行经 SSO PIP/管理面服务层（association/prohibition/UA 指派）。
    /// 确认级沿用 fail-safe `Explicit`（orchestrator 已要求 confirmed）。
    #[cfg(feature = "sso")]
    async fn ngac_strategy_apply(
        &self,
        params: &Value,
        ctx: &ToolContext,
    ) -> Result<Value, String> {
        let user_id = ctx
            .user_id
            .ok_or_else(|| "UNAUTHENTICATED: 策略操作需要用户上下文".to_string())?;
        super::strategy_action::apply(&self.pool, user_id, params).await
    }

    /// 非 sso 宿主：无 NGAC 策略面。
    #[cfg(not(feature = "sso"))]
    async fn ngac_strategy_apply(
        &self,
        _params: &Value,
        _ctx: &ToolContext,
    ) -> Result<Value, String> {
        Err("NGAC_STRATEGY_UNAVAILABLE: 本部署未启用 sso feature".to_string())
    }

    /// NGAC 只读分析：候选补丁影响预演（dry-run；克隆图求值、零写库）。
    ///
    /// 承载 `POST /api/admin/ngac/analysis/dry-run` 的产品入口（change
    /// `wire-org-policy-declaration-fields` tasks 3.3）：chat 提案前由模型按
    /// `{patches, checks}` 预演前后判决。**只读** ⇒ 无确认级（目录 `None`）。
    #[cfg(feature = "sso")]
    async fn ngac_dry_run(&self, params: &Value) -> Result<Value, String> {
        let req: gateway_sso::facade::ngac::analysis::DryRunRequest =
            serde_json::from_value(json!({
                "patches": params.get("patches").cloned().unwrap_or_else(|| json!([])),
                "checks": params.get("checks").cloned().unwrap_or_else(|| json!([])),
            }))
            .map_err(|e| format!("DRY_RUN_INVALID_PARAMS: {e}"))?;
        let resp = gateway_sso::facade::ngac::analysis::dry_run_impact(&self.pool, &req)
            .await
            .map_err(|e| match e {
                gateway_sso::facade::ngac::analysis::DryRunError::BadRequest(m) => {
                    format!("DRY_RUN_BAD_REQUEST: {m}")
                }
                gateway_sso::facade::ngac::analysis::DryRunError::Internal(m) => {
                    format!("DRY_RUN_FAILED: {m}")
                }
            })?;
        serde_json::to_value(resp).map_err(|e| format!("DRY_RUN_SERIALIZE: {e}"))
    }

    /// 非 sso 宿主：无 NGAC 分析面。
    #[cfg(not(feature = "sso"))]
    async fn ngac_dry_run(&self, _params: &Value) -> Result<Value, String> {
        Err("NGAC_ANALYSIS_UNAVAILABLE: 本部署未启用 sso feature".to_string())
    }

    /// NGAC 只读分析：图路径证据（explain-paths；关系单源枚举、零写库）。
    ///
    /// 承载 `POST /api/admin/ngac/analysis/explain-paths` 的产品入口（tasks 3.3）：
    /// 「为什么这个资源是这样授权的」由 `resource`（`{resource_type}:{id}`）+ `action`
    /// 求得 UA→OA 边证据。**只读** ⇒ 无确认级。
    #[cfg(feature = "sso")]
    async fn ngac_explain_paths(&self, params: &Value) -> Result<Value, String> {
        let req: gateway_sso::facade::ngac::analysis::ExplainPathsRequest =
            serde_json::from_value(json!({
                "resource": params.get("resource").cloned().unwrap_or(Value::Null),
                "action": params.get("action").cloned().unwrap_or_else(|| json!("")),
            }))
            .map_err(|e| format!("EXPLAIN_PATHS_INVALID_PARAMS: {e}"))?;
        match gateway_sso::facade::ngac::analysis::explain_paths_evidence(&self.pool, &req).await {
            Ok(resp) => {
                serde_json::to_value(resp).map_err(|e| format!("EXPLAIN_PATHS_SERIALIZE: {e}"))
            }
            Err(gateway_sso::facade::ngac::analysis::ExplainPathsError::BadRequest(m)) => {
                Err(format!("EXPLAIN_PATHS_BAD_REQUEST: {m}"))
            }
            Err(gateway_sso::facade::ngac::analysis::ExplainPathsError::Internal(m)) => {
                Err(format!("EXPLAIN_PATHS_FAILED: {m}"))
            }
        }
    }

    /// 非 sso 宿主：无 NGAC 分析面。
    #[cfg(not(feature = "sso"))]
    async fn ngac_explain_paths(&self, _params: &Value) -> Result<Value, String> {
        Err("NGAC_ANALYSIS_UNAVAILABLE: 本部署未启用 sso feature".to_string())
    }

    /// NGAC 访问检查（只读、批量；`wire-ngac-zero-consumer-faces`）。
    ///
    /// 承载 `/api/ngac/pdp/check{,/batch}` 的**能力面**产品入口：判定唯一实现 =
    /// `common::permissions::require_resource_access`（与 PEP / Framework 内层门同源，
    /// 含 ceiling / bootstrap / prohibition / creator 翻转全链）；逐点返回 `permitted` + `reason`。
    #[cfg(feature = "sso")]
    async fn ngac_check_access(&self, params: &Value) -> Result<Value, String> {
        let checks = params
            .get("checks")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        if checks.is_empty() {
            return Err("NGAC_CHECK_INVALID_PARAMS: checks 不能为空".to_string());
        }
        let mut results: Vec<Value> = Vec::with_capacity(checks.len());
        for c in checks {
            let user_id = c
                .get("user_id")
                .and_then(Value::as_i64)
                .ok_or_else(|| "NGAC_CHECK_INVALID_PARAMS: checks[].user_id 必填".to_string())?;
            let resource_type = c
                .get("resource_type")
                .and_then(Value::as_str)
                .ok_or_else(|| {
                    "NGAC_CHECK_INVALID_PARAMS: checks[].resource_type 必填".to_string()
                })?
                .to_string();
            let fk_resource = c.get("fk_resource").and_then(Value::as_i64).unwrap_or(0);
            let action = c
                .get("action")
                .and_then(Value::as_str)
                .ok_or_else(|| "NGAC_CHECK_INVALID_PARAMS: checks[].action 必填".to_string())?
                .to_string();
            let outcome = common::permissions::require_resource_access(
                &self.pool,
                user_id,
                &resource_type,
                fk_resource,
                &action,
            )
            .await;
            results.push(json!({
                "user_id": user_id.to_string(),
                "resource_type": resource_type,
                "fk_resource": fk_resource.to_string(),
                "action": action,
                "permitted": outcome.is_ok(),
                "reason": match &outcome {
                    Ok(()) => Value::Null,
                    Err(e) => Value::String(e.to_string()),
                },
            }));
        }
        Ok(json!({ "results": results }))
    }

    /// 非 sso 宿主：无 NGAC 分析面。
    #[cfg(not(feature = "sso"))]
    async fn ngac_check_access(&self, _params: &Value) -> Result<Value, String> {
        Err("NGAC_ANALYSIS_UNAVAILABLE: 本部署未启用 sso feature".to_string())
    }

    /// C8/D2.4：工具路径动作审计——成功 Permit / 失败 Deny + error；
    /// metadata{action_type,target_ids,target_count,confirmed:false,linked_work?}
    /// （工具路径无用户确认通道）；
    /// object_path=chat-sessions/{sid}/actions/agent_action:{type}。
    /// 目标标识与 durable 对象引用的归一/有界口径单源 = `super::super::linked_work`
    /// （与 HTTP execute-action 路同一实现，MUST NOT 各写一份）。
    /// 无用户上下文（仅测试/内部）不记；await + 错误仅 telemetry 不阻断主链。
    async fn audit_execution(
        &self,
        ctx: &ToolContext,
        action_type: &str,
        target_ids: &[i64],
        outcome: &Result<Value, String>,
    ) {
        use common::audit::{record_audit_event_with_metadata, Decision};
        let Some(user_id) = ctx.user_id else {
            return;
        };
        let email = resolve_user_email(&self.pool, user_id).await;
        // 归属引用：读径失败 ⇒ None + warn（审计载荷缺陷不阻断执行主链）
        let linked_work =
            super::super::linked_work::latest_declared_reference(&self.pool, ctx.session_id)
                .await
                .unwrap_or_else(|e| {
                    common::telemetry::warn!("linked_work 归属读取失败（审计不携引用）: {}", e);
                    None
                });
        let targets = super::super::linked_work::format_audit_targets(target_ids);
        let mut metadata = serde_json::Map::new();
        metadata.insert("action_type".to_string(), serde_json::json!(action_type));
        for (key, value) in super::super::linked_work::target_ids_metadata(&targets) {
            metadata.insert(key, value);
        }
        metadata.insert("confirmed".to_string(), serde_json::json!(false));
        if let Some(reference) = &linked_work {
            metadata.insert(
                super::super::linked_work::STRUCTURED_KEY.to_string(),
                reference.clone(),
            );
        }
        let decision = match outcome {
            Ok(_) => Decision::Permit,
            Err(e) => {
                metadata.insert("error".to_string(), serde_json::json!(e));
                Decision::Deny
            }
        };
        if let Err(e) = record_audit_event_with_metadata(
            &self.pool,
            user_id,
            &email,
            &format!(
                "chat-sessions/{}/actions/agent_action:{}",
                ctx.session_id, action_type
            ),
            "chat_ai.action.execute",
            &decision,
            Value::Object(metadata),
        )
        .await
        {
            common::telemetry::warn!("chat_ai.action.execute audit failed: {}", e);
        }
    }

    async fn batch_approve(
        &self,
        target_ids: &[i64],
        params: &Value,
        ctx: &ToolContext,
    ) -> Result<Value, String> {
        // action: "approve"（默认）| "reject"；opinion 可选意见
        let action = params
            .get("action")
            .and_then(|v| v.as_str())
            .unwrap_or("approve");
        let status_code = match action {
            "approve" => "approved",
            "reject" => "rejected",
            other => {
                return Err(format!(
                    "INVALID_PARAM: action must be approve|reject, got {}",
                    other
                ));
            }
        };
        let opinion = params
            .get("opinion")
            .and_then(|v| v.as_str())
            .map(String::from);
        let actor = ctx.user_id.map(|uid| ApprovalActor {
            user_id: uid,
            opinion: opinion.clone(),
        });

        let mut failed: Vec<Value> = Vec::new();
        for &approval_id in target_ids {
            // 服务层自带鉴权（fk_operator 非 NULL 时必须 == actor.user_id）；
            // actor=None（无用户上下文）时服务层跳过鉴权——仅测试/内部场景。
            let resp = ApprovalService::execute(
                &self.pool,
                approval_id,
                status_code,
                actor.clone(),
                None::<&dyn framework_workspace_approval::ApprovalHook>,
            )
            .await;
            if !resp.success {
                failed
                    .push(json!({ "approval_id": approval_id.to_string(), "error": resp.message }));
            }
        }
        if !failed.is_empty() {
            return Err(format!(
                "APPROVAL_FAILED: {}",
                serde_json::to_string(&failed).unwrap_or_default()
            ));
        }
        Ok(json!({
            "action": "batch_approve",
            "status": status_code,
            "processed": target_ids.len(),
        }))
    }

    async fn send_notification(
        &self,
        target_ids: &[i64],
        params: &Value,
        ctx: &ToolContext,
    ) -> Result<Value, String> {
        let title = params
            .get("title")
            .and_then(|v| v.as_str())
            .ok_or("MISSING_PARAM: title")?;
        let content = params
            .get("content")
            .and_then(|v| v.as_str())
            .ok_or("MISSING_PARAM: content")?;
        // 接收人：params.user_id > target_ids[0] > 当前用户
        let to = params
            .get("user_id")
            .and_then(|v| v.as_i64())
            .or_else(|| target_ids.first().copied())
            .or(ctx.user_id)
            .ok_or("MISSING_PARAM: no recipient (user_id / target_ids)")?;

        let messaging = DbMessagingService::new(self.pool.clone());
        messaging
            .send_system_notification(to as u64, title, content)
            .await
            .map_err(|e| format!("NOTIFY_FAILED: {}", e))?;
        Ok(json!({ "action": "send_notification", "sent_to": to, "title": title }))
    }

    async fn status_transition(
        &self,
        target_ids: &[i64],
        params: &Value,
        ctx: &ToolContext,
    ) -> Result<Value, String> {
        let table = params
            .get("table")
            .and_then(|v| v.as_str())
            .ok_or("MISSING_PARAM: table")?;
        if table.is_empty()
            || !table
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
        {
            return Err(format!("INVALID_PARAM: table name {}", table));
        }
        let status = params
            .get("status")
            .and_then(|v| v.as_str())
            .ok_or("MISSING_PARAM: status")?;
        let column = params
            .get("column")
            .and_then(|v| v.as_str())
            .unwrap_or("status");

        // agent 域门禁：allowed_schemas 为空拒绝；目标表必须落在白名单内
        // （isahl.* 或精确表名；与 query_sql 工具同语义的 schema 域约束）。
        // 行级 NGAC 由 trigger_crud before-update 触发器链承载（TriggerBlocked
        // 会冒泡为错误，不静默）。
        if ctx.allowed_schemas.is_empty() {
            return Err(
                "ACTION_DENIED: agent 无 allowed_schemas（status_transition 拒绝）".to_string(),
            );
        }
        let domain_ok = ctx
            .allowed_schemas
            .iter()
            .any(|s| s == "isahl" || s == table || table.starts_with(&format!("{}.", s)));
        if !domain_ok {
            return Err(format!(
                "ACTION_DENIED: 目标表 {} 不在 agent allowed_schemas {:?} 内",
                table, ctx.allowed_schemas
            ));
        }

        let mut updated = 0u32;
        for &id in target_ids {
            // 旧记录（update_with_triggers 前置输入；含 deleted_at 行级守卫）
            let table_ident =
                Ident::parse(table).map_err(|e| format!("INVALID_PARAM: table name {}", e))?;
            let old_sql = DynamicSql::build(
                r#"SELECT to_jsonb(e) AS record FROM isahl.{} AS e WHERE e.id = $1 AND e.deleted_at IS NULL"#,
                &[SqlPart::Ident(table_ident)],
            )
            // 模板为编译期常量、槽位数固定 ⇒ 装配失败不可达（错误经 Display 透传）
            .map_err(|e| e.to_string())?;
            let old_record: Option<(Value,)> = sqlx::query_as(old_sql.sql_safe())
                .bind(id)
                .fetch_optional(&self.pool)
                .await
                .map_err(|e| format!("DB_ERROR: {}", e))?;
            let Some((old_json,)) = old_record else {
                return Err(format!("TARGET_NOT_FOUND: {} {} 不存在或已删除", table, id));
            };
            let old_map: HashMap<String, Value> =
                serde_json::from_value(old_json).map_err(|e| format!("DB_ERROR: {}", e))?;

            let mut record = HashMap::new();
            record.insert(column.to_string(), Value::String(status.to_string()));
            crate::trigger_crud::update_with_triggers(
                &self.pool,
                table,
                id,
                record,
                &old_map,
                ctx.user_id,
            )
            .await
            .map_err(|e| format!("TRANSITION_FAILED: {} {} → {}: {}", table, id, status, e))?;
            updated += 1;
        }
        Ok(json!({
            "action": "status_transition",
            "table": table,
            "column": column,
            "status": status,
            "updated": updated,
        }))
    }

    async fn generate_document(
        &self,
        target_ids: &[i64],
        params: &Value,
        ctx: &ToolContext,
    ) -> Result<Value, String> {
        // 草稿正文：params.draft_text > params.content；target_ids[0] 可选关联 id
        let draft = params
            .get("draft_text")
            .and_then(|v| v.as_str())
            .or_else(|| params.get("content").and_then(|v| v.as_str()))
            .ok_or("MISSING_PARAM: draft_text/content")?;
        let doc_type = params
            .get("doc_type")
            .and_then(|v| v.as_str())
            .unwrap_or("document");
        let content = format!(
            "【{} 草稿】{}",
            doc_type,
            if target_ids.is_empty() {
                draft.to_string()
            } else {
                format!("{}（关联 {}", draft, target_ids[0])
            }
        );

        // 消息发送方 = 会话当前智能体主体的联系方式（D-3：每主体独立联系方式，
        // 无共享 llm-agent 兜底；未 materialize ⇒ 显式失败）
        let sender = crate::api::chat_sessions::memory_scope::session_agent_contact_id(
            &self.pool,
            ctx.session_id,
        )
        .await?
        .ok_or("AGENT_CONTACT_MISSING: 会话当前智能体无独立联系方式")?;

        // 草稿以 assistant 消息落库（经 MessageStorePort 适配器——叶表写入
        // 归口既有 db_message.rs 基线，不在本文件重复裸 INSERT）
        let msg_store = crate::api::chat_sessions::adapters::db_message::SqlxMessageAdapter::new(
            self.pool.clone(),
        );
        let row = msg_store
            .add_message(ctx.session_id, &content, Some(sender), &[])
            .await?;

        Ok(json!({
            "action": "generate_document",
            "session_id": ctx.session_id,
            "message_id": row.id.to_string(),
            "doc_type": doc_type,
        }))
    }
}

#[async_trait]
impl ActionHandler for GatewayActionHandler {
    async fn execute(
        &self,
        action_type: &str,
        target_ids: &[i64],
        params: &Value,
        ctx: &ToolContext,
    ) -> Result<Value, String> {
        let outcome = self.run_action(action_type, target_ids, params, ctx).await;
        // C8/D2.4：工具路径真实执行审计（Explicit/High/Critical 已被 S1 门禁
        // 挡在 needs_confirmation 提案——能到 handler 的仅 None/Preview/Low
        // 直接执行；预览不经本方法故不记）。await + 错误仅 telemetry。
        self.audit_execution(ctx, action_type, target_ids, &outcome)
            .await;
        outcome
    }

    // 确认级不再在本文件手工 match——`ActionHandler` 的默认实现由动作目录
    // 派生（`ActionCatalogue::confirmation_level`，未知 id fail-safe 归 Explicit）。

    /// **只读分析**执行口（tasks 3.3）：按工具名分派（MUST NOT 与可执行动作共枚举；
    /// 零副作用 ⇒ 无确认级、无审计行以外动作）。
    async fn analyze(
        &self,
        tool: &str,
        params: &Value,
        _ctx: &ToolContext,
    ) -> Result<Value, String> {
        match tool {
            "ngac_dry_run" => self.ngac_dry_run(params).await,
            "ngac_explain_paths" => self.ngac_explain_paths(params).await,
            "ngac_check_access" => self.ngac_check_access(params).await,
            _ => Err(format!("UNKNOWN_ANALYSIS_TOOL: {tool}")),
        }
    }
}

// ============================================
// GatewayToolPort（execute_action 工具注入 handler）
// ============================================

/// 只读分析工具名（tasks 3.3 / `wire-ngac-zero-consumer-faces`）：经 `ActionHandler::analyze`
/// 独立执行口可达（**不入动作目录** ⇒ 与 `execute_action` 的枚举/确认级面解耦，能力不外溢）。
const ANALYSIS_TOOL_NAMES: &[&str] = &["ngac_dry_run", "ngac_explain_paths", "ngac_check_access"];

/// DbToolAdapter 包装：DB 工具全委托（含 allowed_tools 过滤）；execute_action
/// 单独以带 action_handler 的 ToolContext 经 ToolRegistry 执行（M1 DbToolAdapter
/// 恒 action_handler: None，业务动作注入只能在此层完成）。
pub struct GatewayToolPort {
    inner: DbToolAdapter,
    handler: Arc<dyn ActionHandler>,
    pool: PgPool,
    /// 本 agent 的工具白名单（空 = 不过滤）：`execute_action` 与只读分析工具据此门控。
    allowed_names: Vec<String>,
    /// 表单契约（change `add-form-contract-seam`，ADR D-053）：由本轮页面上下文解析所得；
    /// 未登记 / 不可解析 ⇒ `None` ⇒ `validate_form` fail-closed（`CONTRACT_UNAVAILABLE`）。
    form_contract: Option<FormContract>,
}

impl GatewayToolPort {
    /// 工具是否在本 agent 白名单内（空白名单 = 不过滤）。
    fn tool_allowed(&self, name: &str) -> bool {
        self.allowed_names.is_empty() || self.allowed_names.iter().any(|n| n == name)
    }

    pub fn new(
        inner: DbToolAdapter,
        handler: Arc<dyn ActionHandler>,
        pool: PgPool,
        allowed_names: &[String],
        form_contract: Option<&Value>,
    ) -> Self {
        // 契约解析：**不可解析与未登记同语义**（均为「契约不可用」）⇒ 均落 None，
        // 由工具层以 `CONTRACT_UNAVAILABLE` 统一 fail-closed（MUST NOT 静默放行）。
        let parsed =
            form_contract.and_then(
                |v| match serde_json::from_value::<FormContract>(v.clone()) {
                    Ok(c) => Some(c),
                    Err(e) => {
                        common::telemetry::warn!(
                    "form contract 不可解析（按不可用处理，validate_form 将 fail-closed）：{}",
                    e
                );
                        None
                    }
                },
            );
        Self {
            inner: inner.with_form_contract(parsed.clone()),
            handler,
            pool,
            allowed_names: allowed_names.to_vec(),
            form_contract: parsed,
        }
    }
}

#[async_trait]
impl ToolExecutionPort for GatewayToolPort {
    fn list_tools(&self) -> Vec<ai_agent::agents::ToolDefinition> {
        let mut tools = self.inner.list_tools();
        if self.tool_allowed("run_code") {
            tools.push(Self::ptc_definition());
        }
        if self.tool_allowed("read_folder") {
            tools.push(Self::folder_definition());
        }
        if self.tool_allowed("query_database") {
            tools.push(Self::db_definition());
        }
        tools
    }

    async fn execute(
        &self,
        call: &ToolCall,
        session_id: i64,
        user_id: Option<i64>,
        allowed_schemas: &[String],
    ) -> Result<ToolResult, String> {
        // C3：所有出向 ToolResult（execute_action 与 DB 工具）统一经
        // cap_tool_result——output 序列化 >4000 字符截断 + 提示。exec Err
        //（<tool_error> 渲染路径）短小不进截断。
        if call.name == "read_folder" {
            let path = call
                .arguments
                .get("path")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            return self.execute_folder(call, &path, session_id, user_id).await;
        }
        if call.name == "query_database" {
            let code = call
                .arguments
                .get("code")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            let query = call
                .arguments
                .get("query")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            return self
                .execute_external_db(call, &code, &query, session_id, user_id)
                .await;
        }
        if call.name == "http_get" {
            let url = call
                .arguments
                .get("url")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            if url.starts_with("http://") || url.starts_with("https://") {
                return self
                    .execute_external_url(call, &url, session_id, user_id)
                    .await;
            }
        }
        if call.name == "run_code" {
            if !self.tool_allowed(&call.name) {
                return Ok(ToolResult {
                    tool_call_id: call.id.clone(),
                    name: call.name.clone(),
                    success: false,
                    output: Value::Null,
                    error: Some("tool not allowed for agent".to_string()),
                });
            }
            return self
                .execute_run_code(call, session_id, user_id, allowed_schemas)
                .await;
        }
        let needs_handler =
            call.name == "execute_action" || ANALYSIS_TOOL_NAMES.contains(&call.name.as_str());
        let outcome = if needs_handler {
            if !self.tool_allowed(&call.name) {
                Ok(ToolResult {
                    tool_call_id: call.id.clone(),
                    name: call.name.clone(),
                    success: false,
                    output: Value::Null,
                    error: Some("tool not allowed for agent".to_string()),
                })
            } else {
                let ctx = ToolContext {
                    session_id,
                    user_id,
                    db_pool: self.pool.clone(),
                    allowed_schemas: allowed_schemas.to_vec(),
                    action_handler: Some(self.handler.clone()),
                    form_contract: self.form_contract.clone(),
                    web_tools: None,
                };
                let registry = ToolRegistry::new();
                registry.execute(call, &ctx).await
            }
        } else {
            self.inner
                .execute(call, session_id, user_id, allowed_schemas)
                .await
        };
        outcome.map(cap_tool_result)
    }
}

// ============================================
// PTC（run_code）—— 沙箱执行 + 宿主窄 RPC（change add-sandboxed-external-source-execution）
// ============================================

const PTC_MAX_TOOL_CALLS: u32 = 20;
const PTC_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(120);
const PTC_OUTPUT_CAP: usize = 16_000;

/// PTC 嵌套工具闸：禁止递归 run_code；必须同时在白名单与已绑定集合内。
fn nested_tool_allowed(name: &str, nested: &[String], allowed_names: &[String]) -> bool {
    if name == "run_code" {
        return false;
    }
    let allowed = allowed_names.is_empty() || allowed_names.iter().any(|n| n == name);
    allowed && nested.iter().any(|n| n == name)
}

/// 投递 PTC 作业到 SES 并等待终态。
async fn submit_ptc_job(code: &str, tools: &[String], rpc_socket: &str) -> Result<String, String> {
    let spec = json!({
        "kind": "ptc",
        "source": {},
        "program": code,
        "tools": tools,
        "limits": { "max_chars": PTC_OUTPUT_CAP, "timeout_ms": 120_000 }
    });
    submit_job(spec, Some(json!({ "socket": rpc_socket }))).await
}

/// 投递外源 URL 作业（一次性授权已在调用侧消费）。
async fn submit_api_job(url: &str, grant_id: &str) -> Result<String, String> {
    let spec = json!({
        "kind": "api_url",
        "source": { "url": url },
        "grant_id": grant_id, // id-json-ok：grant_id 为字符串授权令牌
        "limits": { "max_chars": PTC_OUTPUT_CAP, "timeout_ms": 30_000 }
    });
    submit_job(spec, None).await
}

/// 投递 folder 作业（审批已在调用侧消费）。
async fn submit_folder_job(path: &str, approval_id: &str) -> Result<String, String> {
    let spec = json!({
        "kind": "folder",
        "source": { "paths": [path] },
        "approval_id": approval_id, // id-json-ok：approval_id 为字符串审批令牌
        "limits": { "max_chars": PTC_OUTPUT_CAP, "timeout_ms": 30_000 }
    });
    submit_job(spec, None).await
}

/// 通用作业投递 + 轮询（返回 artifacts 首条文本）。
async fn submit_job(spec: Value, rpc: Option<Value>) -> Result<String, String> {
    let base =
        std::env::var("SANDBOX_URL").unwrap_or_else(|_| "http://127.0.0.1:14748".to_string());
    let body = match rpc {
        Some(r) => json!({ "spec": spec, "rpc": r }),
        None => json!({ "spec": spec }),
    };
    let client = reqwest::Client::new();
    let mut req = client.post(format!("{base}/jobs")).json(&body);
    if let Ok(t) = std::env::var("SANDBOX_TOKEN") {
        if !t.is_empty() {
            req = req.header("x-sandbox-token", t);
        }
    }
    let resp = req
        .send()
        .await
        .map_err(|e| format!("沙箱不可用（SANDBOX_UNAVAILABLE）：{e}"))?;
    if !resp.status().is_success() {
        let status = resp.status().as_u16();
        let text = resp.text().await.unwrap_or_default();
        return Err(format!(
            "沙箱拒绝作业（HTTP {status}）：{}",
            text.chars().take(300).collect::<String>()
        ));
    }
    let created: Value = resp.json().await.map_err(|e| e.to_string())?;
    let job_id = created
        .get("job_id")
        .and_then(|v| v.as_str())
        .ok_or("作业响应缺 job_id")?
        .to_string();
    let deadline = std::time::Instant::now() + PTC_TIMEOUT + std::time::Duration::from_secs(15);
    loop {
        if std::time::Instant::now() > deadline {
            return Err("执行超时（沙箱作业未在预算内完成）".into());
        }
        let mut poll = client.get(format!("{base}/jobs/{job_id}"));
        if let Ok(t) = std::env::var("SANDBOX_TOKEN") {
            if !t.is_empty() {
                poll = poll.header("x-sandbox-token", t);
            }
        }
        let got = poll
            .send()
            .await
            .map_err(|e| format!("沙箱不可用（SANDBOX_UNAVAILABLE）：{e}"))?;
        let value: Value = got.json().await.map_err(|e| e.to_string())?;
        match value.get("status").and_then(|v| v.as_str()).unwrap_or("") {
            "queued" | "running" => tokio::time::sleep(std::time::Duration::from_millis(100)).await,
            "succeeded" => {
                return Ok(value
                    .get("result")
                    .and_then(|r| r.get("artifacts"))
                    .and_then(|a| a.as_array())
                    .and_then(|a| a.first())
                    .and_then(|x| x.get("text"))
                    .and_then(|t| t.as_str())
                    .unwrap_or("null")
                    .to_string())
            }
            "failed" | "cancelled" => {
                let msg = value
                    .get("result")
                    .and_then(|r| r.get("error"))
                    .and_then(|e| e.get("message"))
                    .and_then(|v| v.as_str())
                    .unwrap_or("沙箱作业失败");
                return Err(msg.to_string());
            }
            other => return Err(format!("未知作业状态：{other}")),
        }
    }
}

impl GatewayToolPort {
    async fn execute_external_url(
        &self,
        call: &ToolCall,
        url: &str,
        session_id: i64,
        user_id: Option<i64>,
    ) -> Result<ToolResult, String> {
        let denied = |message: &str| ToolResult {
            tool_call_id: call.id.clone(),
            name: call.name.clone(),
            success: false,
            output: Value::Null,
            error: Some(message.to_string()),
        };
        if !self.tool_allowed(&call.name) {
            return Ok(denied("tool not allowed for agent"));
        }
        let Some(uid) = user_id else {
            return Ok(denied(
                "external_source_confirmation_required: 需登录用户确认外源访问",
            ));
        };
        let grant = match crate::api::chat_sessions::external_source_grant::consume_for(
            uid, session_id, "api_url", url,
        ) {
            Ok(Some(id)) => id,
            Ok(None) => {
                crate::api::chat_sessions::external_source_requests::record(
                    uid, session_id, "api_url", url,
                );
                return Ok(denied(&format!(
                    "external_source_confirmation_required: 请先在对话中确认访问 {url}"
                )));
            }
            Err(e) => return Ok(denied(&format!("external_source_grant: {e}"))),
        };
        match submit_api_job(url, &grant).await {
            Ok(text) => Ok(ToolResult {
                tool_call_id: call.id.clone(),
                name: call.name.clone(),
                success: true,
                output: Value::String(text),
                error: None,
            }),
            Err(e) => Ok(ToolResult {
                tool_call_id: call.id.clone(),
                name: call.name.clone(),
                success: false,
                output: Value::Null,
                error: Some(e),
            }),
        }
    }

    async fn execute_external_db(
        &self,
        call: &ToolCall,
        code: &str,
        query: &str,
        session_id: i64,
        user_id: Option<i64>,
    ) -> Result<ToolResult, String> {
        let denied = |message: &str| ToolResult {
            tool_call_id: call.id.clone(),
            name: call.name.clone(),
            success: false,
            output: Value::Null,
            error: Some(message.to_string()),
        };
        if !self.tool_allowed(&call.name) {
            return Ok(denied("tool not allowed for agent"));
        }
        if code.trim().is_empty() || query.trim().is_empty() {
            return Ok(denied("query_database 需 code 与 query"));
        }
        let Some(uid) = user_id else {
            return Ok(denied(
                "external_source_confirmation_required: 需登录用户确认外源 DB 查询",
            ));
        };
        let grant = match crate::api::chat_sessions::external_source_grant::consume_for(
            uid, session_id, "db_url", code,
        ) {
            Ok(Some(id)) => id,
            Ok(None) => {
                crate::api::chat_sessions::external_source_requests::record(
                    uid, session_id, "db_url", code,
                );
                return Ok(denied(&format!(
                    "external_source_confirmation_required: 请先在对话中确认查询出向注册方 {code}"
                )));
            }
            Err(e) => return Ok(denied(&format!("external_source_grant: {e}"))),
        };
        let _ = grant;
        match crate::api::chat_sessions::external_source_db::run(&self.pool, code, query).await {
            Ok(text) => Ok(ToolResult {
                tool_call_id: call.id.clone(),
                name: call.name.clone(),
                success: true,
                output: Value::String(text),
                error: None,
            }),
            Err(e) => Ok(denied(&format!("DB_QUERY_FAILED: {e}"))),
        }
    }

    fn db_definition() -> ai_agent::agents::ToolDefinition {
        ai_agent::agents::ToolDefinition {
            name: "query_database".to_string(),
            description: "对**用户已确认**的出向注册方执行一条只读查询（人在回路）：\
                DSN 由注册表解密后仅经宿主内存传给沙箱；同一次确认仅可使用一次。"
                .to_string(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "code": { "type": "string", "description": "出向注册方 code" },
                    "query": { "type": "string", "description": "单条 SELECT/WITH 查询" }
                },
                "required": ["code", "query"]
            }),
            execution_target: ai_agent::agents::ExecutionTarget::Backend,
        }
    }

    fn folder_definition() -> ai_agent::agents::ToolDefinition {
        ai_agent::agents::ToolDefinition {
            name: "read_folder".to_string(),
            description: "读取用户**已审批**的目录（人在回路）：需用户先在对话中批准该路径范围，\
                同一次审批仅可使用一次。内容在沙箱容器内文本化，宿主不解析。"
                .to_string(),
            parameters: json!({
                "type": "object",
                "properties": { "path": { "type": "string", "description": "绝对目录路径" } },
                "required": ["path"]
            }),
            execution_target: ai_agent::agents::ExecutionTarget::Backend,
        }
    }

    async fn execute_folder(
        &self,
        call: &ToolCall,
        path: &str,
        session_id: i64,
        user_id: Option<i64>,
    ) -> Result<ToolResult, String> {
        let denied = |message: &str| ToolResult {
            tool_call_id: call.id.clone(),
            name: call.name.clone(),
            success: false,
            output: Value::Null,
            error: Some(message.to_string()),
        };
        if !self.tool_allowed(&call.name) {
            return Ok(denied("tool not allowed for agent"));
        }
        let Some(uid) = user_id else {
            return Ok(denied(
                "folder_access_approval_required: 需登录用户批准目录访问",
            ));
        };
        let approval = match crate::api::chat_sessions::folder_approval::consume_for_path(
            uid, session_id, path,
        ) {
            Ok(Some(id)) => id,
            Ok(None) => {
                crate::api::chat_sessions::external_source_requests::record(
                    uid, session_id, "folder", path,
                );
                return Ok(denied(&format!(
                    "folder_access_approval_required: 请先批准目录范围 {path}"
                )));
            }
            Err(e) => return Ok(denied(&format!("folder_approval: {e}"))),
        };
        match submit_folder_job(path, &approval).await {
            Ok(text) => Ok(ToolResult {
                tool_call_id: call.id.clone(),
                name: call.name.clone(),
                success: true,
                output: Value::String(text),
                error: None,
            }),
            Err(e) => Ok(ToolResult {
                tool_call_id: call.id.clone(),
                name: call.name.clone(),
                success: false,
                output: Value::Null,
                error: Some(e),
            }),
        }
    }

    fn ptc_definition() -> ai_agent::agents::ToolDefinition {
        ai_agent::agents::ToolDefinition {
            name: "run_code".to_string(),
            description: "执行一段 JS 程序（程序化工具调用）：程序内用 tools.call(name, args) \
                完成多步操作，最后 tools.finish(result) 返回汇总。程序在**隔离沙箱容器**内执行\
                （宿主不执行模型代码），工具调用经窄 RPC 回到宿主既有管线（gate/白名单/权限/审计）。"
                .to_string(),
            parameters: json!({
                "type": "object",
                "properties": { "code": { "type": "string", "description": "JS 程序体" } },
                "required": ["code"]
            }),
            execution_target: ai_agent::agents::ExecutionTarget::Backend,
        }
    }

    async fn execute_run_code(
        &self,
        call: &ToolCall,
        session_id: i64,
        user_id: Option<i64>,
        allowed_schemas: &[String],
    ) -> Result<ToolResult, String> {
        let code = call
            .arguments
            .get("code")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        if code.trim().is_empty() {
            return Ok(ToolResult {
                tool_call_id: call.id.clone(),
                name: call.name.clone(),
                success: false,
                output: Value::Null,
                error: Some("缺 code".to_string()),
            });
        }
        if code.chars().count() > PTC_OUTPUT_CAP {
            return Ok(ToolResult {
                tool_call_id: call.id.clone(),
                name: call.name.clone(),
                success: false,
                output: Value::Null,
                error: Some(format!("程序码超长（上限 {PTC_OUTPUT_CAP} 字符）")),
            });
        }

        let socket_path =
            std::env::temp_dir().join(format!("gw-ptc-{}.sock", uuid::Uuid::new_v4()));
        let listener = tokio::net::UnixListener::bind(&socket_path)
            .map_err(|e| format!("PTC 宿主 RPC 启动失败：{e}"))?;
        let (tx, mut rx) =
            tokio::sync::mpsc::unbounded_channel::<(Value, tokio::sync::oneshot::Sender<String>)>();
        let stop = Arc::new(tokio::sync::Notify::new());
        let server_stop = stop.clone();
        let server = tokio::spawn(async move {
            loop {
                let accepted = tokio::select! {
                    r = listener.accept() => r,
                    _ = server_stop.notified() => return,
                };
                let Ok((mut sock, _)) = accepted else {
                    return;
                };
                let tx = tx.clone();
                tokio::spawn(async move {
                    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
                    let mut reader = BufReader::new(&mut sock);
                    let mut line = String::new();
                    if reader.read_line(&mut line).await.unwrap_or(0) == 0 {
                        return;
                    }
                    let reply = match serde_json::from_str::<Value>(line.trim()) {
                        Ok(v) => {
                            let (rtx, rrx) = tokio::sync::oneshot::channel();
                            if tx.send((v, rtx)).is_err() {
                                return;
                            }
                            rrx.await
                                .unwrap_or_else(|_| json!({"error":"宿主已退出"}).to_string())
                        }
                        Err(e) => json!({"error": format!("RPC 请求非法：{e}")}).to_string(),
                    };
                    let _ = sock.write_all(format!("{reply}\n").as_bytes()).await;
                });
            }
        });

        let nested_tools: Vec<String> = self
            .inner
            .list_tools()
            .into_iter()
            .map(|t| t.name)
            .filter(|n| n != "run_code" && self.tool_allowed(n))
            .collect();
        let socket_str = socket_path.to_string_lossy().to_string();
        let job_tools = nested_tools.clone();
        let code_for_job = code.clone();
        let job =
            tokio::spawn(
                async move { submit_ptc_job(&code_for_job, &job_tools, &socket_str).await },
            );

        let deadline = std::time::Instant::now() + PTC_TIMEOUT + std::time::Duration::from_secs(15);
        let mut tool_calls = 0u32;
        let mut job = job;
        let payload: Result<String, String> = loop {
            tokio::select! {
                done = &mut job => {
                    break match done {
                        Ok(Ok(p)) => Ok(p),
                        Ok(Err(e)) => Err(e),
                        Err(e) => Err(format!("PTC 作业任务失败：{e}")),
                    };
                }
                req = rx.recv() => {
                    let Some((value, reply_tx)) = req else { continue };
                    let reply = match value.get("kind").and_then(|k| k.as_str()) {
                        Some("tool") => {
                            let name = value.get("name").and_then(|v| v.as_str()).unwrap_or("").to_string();
                            if tool_calls >= PTC_MAX_TOOL_CALLS {
                                json!({"error": format!("工具调用次数超限（上限 {PTC_MAX_TOOL_CALLS}）")}).to_string()
                            } else if !nested_tool_allowed(&name, &nested_tools, &self.allowed_names) {
                                json!({"error": format!("工具未绑定：{name}")}).to_string()
                            } else {
                                tool_calls += 1;
                                let args = value
                                    .get("args")
                                    .and_then(|v| v.as_str())
                                    .and_then(|s| serde_json::from_str::<Value>(s).ok())
                                    .unwrap_or(Value::Null);
                                let nested = ToolCall {
                                    id: format!("ptc-{tool_calls}"),
                                    name: name.clone(),
                                    arguments: args,
                                };
                                let res = tokio::time::timeout_at(
                                    tokio::time::Instant::from_std(deadline),
                                    self.execute(&nested, session_id, user_id, allowed_schemas),
                                )
                                .await;
                                match res {
                                    Ok(Ok(r)) if r.success => json!({"result": r.output}).to_string(),
                                    Ok(Ok(r)) => json!({"error": r.error.unwrap_or_else(|| "工具失败".to_string())}).to_string(),
                                    Ok(Err(e)) => json!({"error": e}).to_string(),
                                    Err(_) => json!({"error": "工具调用超时"}).to_string(),
                                }
                            }
                        }
                        Some("llm") => {
                            json!({"error": "模型桥不可用（Gateway PTC 未接 LLM）"}).to_string()
                        }
                        _ => json!({"error": "未知 RPC 调用类型"}).to_string(),
                    };
                    let _ = reply_tx.send(reply);
                }
            }
        };
        stop.notify_waiters();
        server.abort();
        let _ = std::fs::remove_file(&socket_path);

        match payload {
            Ok(text) => {
                let truncated = if text.chars().count() > PTC_OUTPUT_CAP {
                    text.chars().take(PTC_OUTPUT_CAP).collect::<String>()
                } else {
                    text
                };
                Ok(ToolResult {
                    tool_call_id: call.id.clone(),
                    name: call.name.clone(),
                    success: true,
                    output: json!({
                        "result": serde_json::from_str::<Value>(&truncated).unwrap_or(Value::String(truncated)),
                        "tool_calls": tool_calls,
                    }),
                    error: None,
                })
            }
            Err(e) => Ok(ToolResult {
                tool_call_id: call.id.clone(),
                name: call.name.clone(),
                success: false,
                output: Value::Null,
                error: Some(e),
            }),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::api::chat_sessions::context_envelope::ChatContextEnvelope;
    use ai_agent::agents::tool_orchestrator::ExecutedToolCall;
    use ai_agent::agents::ConfirmationLevel;
    use ai_agent::agents::TokenUsage;
    use sqlx::PgPool;

    fn result_with(output: Value) -> ToolResult {
        ToolResult {
            tool_call_id: "t1".to_string(),
            name: "query_sql".to_string(),
            success: true,
            output,
            error: None,
        }
    }

    fn tool_run_with(calls: Vec<ExecutedToolCall>) -> ToolRunResult {
        ToolRunResult {
            final_text: String::new(),
            tool_calls: calls,
            steps_taken: 0,
            truncated: false,
            usage: TokenUsage {
                prompt_tokens: 0,
                completion_tokens: 0,
                total_tokens: 0,
            },
        }
    }

    // ── C3 工具结果截断（fix-chat-ai-capability-gaps D2.2）────────────

    #[test]
    fn test_tool_calls_json_records_fields_and_truncates_output() {
        // 空调用 → None（无工具轮次 meta 保持 NULL）
        assert!(tool_calls_json(&tool_run_with(Vec::new())).is_none());

        let result = tool_run_with(vec![ExecutedToolCall {
            id: "call-1".to_string(),
            name: "query_sql".to_string(),
            arguments: json!({ "query": "SELECT 1" }),
            success: true,
            output: "z".repeat(5000),
        }]);
        let stored = tool_calls_json(&result).expect("记录非空");
        let first = &stored[0];
        assert_eq!(first["name"], "query_sql");
        assert_eq!(first["arguments"]["query"], "SELECT 1");
        assert_eq!(first["success"], true);
        let output = first["output"].as_str().expect("output 为字符串");
        assert!(
            output.ends_with("…[结果截断，共 1 行 / 共 5000 字符]"),
            "留存输出 MUST 按 4000 字符口径截断: {output}"
        );
        assert_eq!(
            first.as_object().expect("对象").len(),
            4,
            "字段集固定为 4 项"
        );
    }

    #[test]
    fn test_truncate_under_cap_unchanged() {
        let text = "x".repeat(4000);
        assert_eq!(truncate_tool_output(&text), text, "恰 4000 原样返回");
        let short = "{\"rows\":[1,2,3]}";
        assert_eq!(truncate_tool_output(short), short);
    }

    #[test]
    fn test_truncate_over_cap_with_marker() {
        let text = "y".repeat(5000);
        let out = truncate_tool_output(&text);
        assert!(out.ends_with("…[结果截断，共 1 行 / 共 5000 字符]"));
        assert_eq!(
            out.chars().count(),
            4000 + "…[结果截断，共 1 行 / 共 5000 字符]".chars().count()
        );
        assert!(out.starts_with(&"y".repeat(4000)));
    }

    #[test]
    fn test_truncate_line_count_stats() {
        // 1000 行 × 5 字符（含换行）= 5000 字符 > 4000；行数从原文统计
        let text = "row-\n".repeat(1000);
        let out = truncate_tool_output(&text);
        assert!(out.contains("共 1000 行"), "行数提示: {}", out);
        assert!(out.contains("共 5000 字符"));
    }

    #[test]
    fn test_cap_tool_result_small_untouched() {
        let small = json!({ "rows": 3, "ok": true });
        let capped = cap_tool_result(result_with(small.clone()));
        assert_eq!(capped.output, small, "≤4000 原样（Value 结构保留）");
        assert!(capped.success);
    }

    #[test]
    fn test_cap_tool_result_large_replaced_with_notice() {
        // 1000 行 × 每行 ~20 字符 → 序列化远超 4000 → 替换为截断文本
        let big_rows: Vec<Value> = (0..1000)
            .map(|i| json!({ "id": i.to_string(), "payload": "some-long-row-value-abcdefgh" }))
            .collect();
        let capped = cap_tool_result(result_with(Value::Array(big_rows)));
        match &capped.output {
            Value::String(s) => {
                assert!(s.contains("结果截断"), "必须含截断提示");
                assert!(s.chars().count() <= 4200, "截断结果整体 ≤4000+提示尾巴");
            }
            other => panic!("大结果必须替换为截断字符串，实际 {:?}", other),
        }
    }

    // ============================================
    // 表单契约链端到端（change add-form-contract-seam，task 5.3）
    //
    // 覆盖「线上载荷 → 单一形状发现点 → 端口装配 → 工具执行」全链（**进程内**；
    // HTTP/WS 传输层未改动故不重复覆盖）。契约 MUST 只在页面登记时可用；
    // 未登记 ⇒ 工具 MUST fail-closed（`CONTRACT_UNAVAILABLE`），MUST NOT 放行。
    // ============================================

    fn chain_pool() -> PgPool {
        // connect_lazy 不发起连接：本链只读契约/字段值，不需要 DB
        PgPool::connect_lazy("postgres://u:p@localhost:5432/nodb").expect("lazy pool")
    }

    fn chain_port(contract: Option<&Value>, allowed: &[String]) -> GatewayToolPort {
        let pool = chain_pool();
        let db = DbToolAdapter::new(pool.clone()).with_allowed_tools(allowed.to_vec());
        GatewayToolPort::new(
            db,
            Arc::new(GatewayActionHandler::new(pool.clone())),
            pool,
            allowed,
            contract,
        )
    }

    /// 与前端 `AIChatContext.pageContext.formContract` 同形的线上载荷
    fn wire_with_contract() -> Value {
        json!({
            "module": "income-wz",
            "page": "收款单",
            "formContract": {
                "fields": [
                    { "name": "transNo", "type": "string", "required": true, "minLength": 1, "maxLength": 8 },
                    { "name": "amount", "type": "string", "required": true, "nonPortable": true }
                ]
            }
        })
    }

    #[tokio::test]
    async fn contract_travels_wire_to_tool_and_validates() {
        let wire = wire_with_contract();
        // 单一形状发现点
        let env = ChatContextEnvelope::from_raw(Some(&wire));
        assert!(
            env.form_contract.is_some(),
            "信封 MUST 取到 pageContext.formContract"
        );

        let allowed = vec!["validate_form".to_string()];
        let port = chain_port(env.form_contract.as_ref(), &allowed);

        // 合法值：通过，且 amount 为 nonPortable ⇒ 未受覆盖 ⇒ appliable=false
        let ok = ToolCall {
            id: "c1".to_string(),
            name: "validate_form".to_string(),
            arguments: json!({ "field_values": { "transNo": "T-1", "amount": "5" } }),
        };
        let r = port.execute(&ok, 1, Some(1), &[]).await.expect("execute");
        assert!(r.success, "合法值应通过：{:?}", r);
        assert_eq!(r.output["valid"], true);
        assert_eq!(r.output["appliable"], false, "存在未覆盖字段 ⇒ 不可应用");
        assert_eq!(r.output["uncovered"][0], "amount");

        // 非法值：错误定位到字段（按**契约**判，非模型自备 schema）
        let bad = ToolCall {
            id: "c2".to_string(),
            name: "validate_form".to_string(),
            arguments: json!({ "field_values": { "transNo": "", "amount": "5" } }),
        };
        let r2 = port.execute(&bad, 1, Some(1), &[]).await.expect("execute");
        assert!(!r2.success);
        assert_eq!(r2.output["errors"][0]["field"], "transNo");
        assert_eq!(r2.output["errors"][0]["error"], "minLength");
    }

    #[tokio::test]
    async fn unregistered_contract_fails_closed_through_the_whole_chain() {
        // 页面未登记契约（无 formContract 键）
        let wire = json!({ "module": "m", "page": "列表页" });
        let env = ChatContextEnvelope::from_raw(Some(&wire));
        assert!(env.form_contract.is_none());

        let allowed = vec!["validate_form".to_string()];
        let port = chain_port(env.form_contract.as_ref(), &allowed);

        // 即便字段值完全合法，MUST NOT 放行（fail-closed）
        let call = ToolCall {
            id: "c3".to_string(),
            name: "validate_form".to_string(),
            arguments: json!({ "field_values": { "transNo": "T-1" } }),
        };
        let r = port.execute(&call, 1, Some(1), &[]).await.expect("execute");
        assert!(!r.success, "无契约 MUST NOT 放行");
        assert_eq!(r.output["error"], "CONTRACT_UNAVAILABLE");
        assert_eq!(r.output["appliable"], false);
        assert!(r
            .error
            .as_deref()
            .unwrap_or_default()
            .starts_with("CONTRACT_UNAVAILABLE"));
    }

    #[tokio::test]
    async fn unparseable_contract_is_treated_as_unavailable() {
        // 形状坏的契约：与「未登记」同语义（均为不可用），MUST NOT 静默放行
        let wire = json!({
            "module": "m", "page": "p",
            "formContract": { "fields": "not-an-array" }
        });
        let env = ChatContextEnvelope::from_raw(Some(&wire));
        let allowed = vec!["validate_form".to_string()];
        let port = chain_port(env.form_contract.as_ref(), &allowed);
        let call = ToolCall {
            id: "c4".to_string(),
            name: "validate_form".to_string(),
            arguments: json!({ "field_values": { "transNo": "T-1" } }),
        };
        let r = port.execute(&call, 1, Some(1), &[]).await.expect("execute");
        assert!(!r.success);
        assert_eq!(r.output["error"], "CONTRACT_UNAVAILABLE");
    }

    // ============================================
    // 动作目录单源（change add-action-catalogue）
    //
    // 派发按 id 查目录（未知 id 显式失败）；确认级由 `ActionHandler` 默认实现
    // 从目录派生（无手写 match + 通配）。此处只验证 Gateway 侧接线。
    // ============================================

    #[tokio::test]
    async fn run_action_rejects_unknown_action_type_via_catalogue() {
        let pool = chain_pool();
        let handler = GatewayActionHandler::new(pool.clone());
        let ctx = ToolContext {
            session_id: 1,
            user_id: Some(1),
            db_pool: pool,
            allowed_schemas: vec!["isahl".to_string()],
            action_handler: None,
            form_contract: None,
            web_tools: None,
        };
        let err = handler
            .run_action("no_such_action", &[], &json!({}), &ctx)
            .await
            .expect_err("目录无该 id MUST 显式失败");
        assert!(
            err.starts_with("UNKNOWN_ACTION_TYPE:"),
            "未知动作 MUST 返回 UNKNOWN_ACTION_TYPE，实际 {err}"
        );
    }

    #[tokio::test]
    async fn confirmation_level_derives_from_catalogue() {
        let handler = GatewayActionHandler::new(chain_pool());
        assert!(matches!(
            handler.confirmation_level("send_notification"),
            ConfirmationLevel::Preview
        ));
        assert!(matches!(
            handler.confirmation_level("generate_document"),
            ConfirmationLevel::None
        ));
        assert!(matches!(
            handler.confirmation_level("batch_approve"),
            ConfirmationLevel::Explicit
        ));
        assert!(matches!(
            handler.confirmation_level("status_transition"),
            ConfirmationLevel::Explicit
        ));
        assert!(
            matches!(
                handler.confirmation_level("totally_unknown"),
                ConfirmationLevel::Explicit
            ),
            "未知动作 MUST fail-safe 归 Explicit"
        );
    }
}

#[cfg(test)]
mod ptc_tests {
    use super::*;

    #[test]
    fn nested_tool_gate_denies_unbound_and_recursive() {
        let nested = vec!["query".to_string()];
        assert!(!nested_tool_allowed("run_code", &nested, &[]));
        assert!(!nested_tool_allowed("other", &nested, &[]));
        assert!(!nested_tool_allowed(
            "query",
            &nested,
            &["other".to_string()]
        ));
        assert!(nested_tool_allowed("query", &nested, &[]));
        assert!(nested_tool_allowed(
            "query",
            &nested,
            &["query".to_string()]
        ));
    }

    #[test]
    fn ptc_tool_definition_is_backend_scoped() {
        let def = GatewayToolPort::ptc_definition();
        assert_eq!(def.name, "run_code");
        assert!(matches!(
            def.execution_target,
            ai_agent::agents::ExecutionTarget::Backend
        ));
        assert_eq!(def.parameters["required"][0], "code");
    }
}
