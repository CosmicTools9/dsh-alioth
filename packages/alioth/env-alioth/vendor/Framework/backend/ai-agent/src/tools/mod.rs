//! Agent 工具调用基础设施
//!
//! 工具是 Agent 感知-推理-行动闭环中的「行动」层。
//! 每个工具是一个可执行函数，由 LLM 根据上下文决定是否调用。

pub mod action_catalogue;
pub mod exchange_ontology;
pub mod executor;
pub mod fenced_select;
pub mod form_contract;
pub mod ngac_ops;
pub mod proposal;
pub mod registry;
pub mod row_value;
pub mod web_tools;

pub use web_tools::{WebPage, WebSearchResult, WebTools};

use crate::agents::tool_orchestrator::ActionHandler;
use crate::agents::ToolDefinition;
use serde::{Deserialize, Serialize};

/// 工具调用请求（由 LLM 生成）
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ToolCall {
    pub id: String,
    pub name: String,
    pub arguments: serde_json::Value,
}

/// 工具执行结果
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ToolResult {
    pub tool_call_id: String,
    pub name: String,
    pub success: bool,
    pub output: serde_json::Value,
    pub error: Option<String>,
}

/// 工具执行器 trait
#[async_trait::async_trait]
pub trait ToolExecutor: Send + Sync {
    /// 执行单个工具调用
    async fn execute(&self, call: &ToolCall, ctx: &ToolContext) -> Result<ToolResult, String>;

    /// 列出此执行器支持的所有工具
    fn list_tools(&self) -> Vec<ToolDefinition>;
}

/// 工具执行上下文
///
/// 注：不派生 Debug/Clone——`action_handler` 是 `Arc<dyn ActionHandler>`
/// （trait 对象非 Debug/Clone）；需要时由持有方自行描述。
pub struct ToolContext {
    pub session_id: i64,
    pub user_id: Option<i64>,
    pub db_pool: sqlx::PgPool,
    pub allowed_schemas: Vec<String>,
    /// 业务动作处理器（fix-chat-ai-feature-gaps D2.1）：
    /// None = execute_action 维持预览行为（测试/未注入场景）；
    /// Some = 按 confirmation_level 门禁真实执行或返回「需确认」预览。
    pub action_handler: Option<std::sync::Arc<dyn ActionHandler>>,
    /// 表单契约（change `add-form-contract-seam`，ADR D-053）：页面登记后随本轮上下文注入。
    /// `None` = 本 turn 无可用契约 ⇒ `validate_form` MUST fail-closed（`CONTRACT_UNAVAILABLE`），
    /// MUST NOT 回落模型自备 schema。
    pub form_contract: Option<crate::tools::form_contract::FormContract>,
    /// 外部网页工具稳定端口（Search/Fetch）：由组合根注入；实现可包装 provider 客户端。
    /// `None` ⇒ `web_search`/`web_fetch` MUST fail-closed（不静默回落其它链）。
    pub web_tools: Option<std::sync::Arc<dyn WebTools>>,
}
