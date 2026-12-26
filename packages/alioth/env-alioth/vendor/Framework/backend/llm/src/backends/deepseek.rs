//! DeepSeek provider backend.
//!
//! 上游现状（官方文档 2026-11-13）：
//! - Chat completions: `POST {base_url}/v1/chat/completions`（`/chat/completions` 亦为官方形态，
//!   `/v1` 前缀是路径而非模型版本——base 已带 `/v1` 时 MUST NOT 重复拼段）。
//! - 模型：`deepseek-flash`（V4.1-Flash，多模态）/ `deepseek-v4-pro`；旧名 `deepseek-v4-flash`
//!   仅由上游临时转发，MUST NOT 作为默认值。
//! - thinking：默认 enabled，`reasoning_effort` 档位 `low|high|max`（`medium` 映射 high，省略即默认）；
//!   thinking 生效时 `temperature` 无效，`frequency_penalty`/`presence_penalty` 已废弃。
//! - 携带 `tools` 的请求 MUST 回传前序 `reasoning_content`（含未发生工具调用的轮次），否则 400；
//!   本 client 的 history 只携带 role/content ⇒ 工具请求显式 `thinking: disabled`（未显式配置时），
//!   MUST NOT 依赖「API 默认 enabled」这一隐含状态。
//! - 失败面：非流式 HTTP 200 可携带顶层 `error`；流式末帧可携带 `error`（`choices` 为空、无 `[DONE]`）；
//!   `finish_reason=content_filter` / `delta.refusal` = 内容审核拒绝。

use async_trait::async_trait;
use futures_util::StreamExt;
use reqwest::header::{HeaderMap, AUTHORIZATION, CONTENT_TYPE};
use serde::{Deserialize, Serialize};

use super::{BackendError, CompletionRequest, CompletionResponse, LlmBackend, ToolCallResult};

const DEFAULT_BASE_URL: &str = "https://api.deepseek.com";
const DEFAULT_MODEL: &str = "deepseek-v4-pro";
const DEFAULT_FLASH_MODEL: &str = "deepseek-flash";
/// 内容安全审阅层级白名单（上游：非法 level 返回 400）
const SAFETY_LEVELS: [&str; 2] = ["low", "high"];

/// DeepSeek-specific request body.
///
/// 与通用 OpenAI 的差异（官方文档 2026-11-13）：
/// - `reasoning_effort` 档位 `none|low|high|max`（`minimal`/`medium`/`xhigh` 上游映射到 low/high）；
/// - thinking 生效时 `temperature` 无效 ⇒ 此时不发送（`Option` + skip）；
/// - `frequency_penalty` / `presence_penalty` 已废弃（不再发送）；
/// - `response_format` 走 `{"type": "json_object"}`；
/// - `tool_choice` 缺省 `auto`（MUST NOT 指定 web tools：上游 400）。
#[derive(Debug, Serialize)]
#[allow(dead_code)]
struct DeepSeekRequest<'a> {
    model: &'a str,
    messages: Vec<DeepSeekMessage<'a>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    tools: Option<Vec<DeepSeekToolEntry<'a>>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    tool_choice: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    temperature: Option<f64>,
    max_tokens: u64,
    top_p: f64,
    #[serde(skip_serializing_if = "Option::is_none")]
    reasoning_effort: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    response_format: Option<DeepSeekResponseFormat<'a>>,
    /// thinking 开关:{"type":"enabled"|"disabled"}。None = 不发送(默认 enabled)
    #[serde(skip_serializing_if = "Option::is_none")]
    thinking: Option<DeepSeekThinking<'a>>,
    /// 内容安全审阅层级（DeepSeek 扩展；与函数工具可共存）
    #[serde(skip_serializing_if = "Option::is_none")]
    safety_check: Option<DeepSeekSafetyCheck<'a>>,
    /// 会话标题（DeepSeek 扩展；建议仅会话首轮启用）
    #[serde(skip_serializing_if = "Option::is_none")]
    title: Option<DeepSeekTitle>,
    /// 终端用户标识（内容安全归因 / KV 缓存隔离）
    #[serde(skip_serializing_if = "Option::is_none")]
    user_id: Option<&'a str>,
    #[serde(default)]
    stream: bool,
}

#[derive(Debug, Serialize)]
#[allow(dead_code)]
struct DeepSeekMessage<'a> {
    role: &'a str,
    content: super::MessageContent<'a>,
    /// thinking 模式下 assistant 消息的 CoT；携带 `tools` 的多轮请求 MUST 回传
    #[serde(skip_serializing_if = "Option::is_none")]
    reasoning_content: Option<&'a str>,
    /// assistant 消息的客户端工具调用（回传历史）
    #[serde(skip_serializing_if = "Vec::is_empty")]
    tool_calls: Vec<DeepSeekOutToolCall<'a>>,
    /// role=`tool` 消息对应的调用 id
    #[serde(skip_serializing_if = "Option::is_none")]
    tool_call_id: Option<&'a str>,
    /// assistant 消息的服务端工具调用（web tools）——原样回传，上游据此恢复已读页面
    #[serde(skip_serializing_if = "Option::is_none")]
    server_tool_calls: Option<&'a serde_json::Value>,
    /// Chat Prefix Completion（beta）：最后一条 assistant 消息作为待续写前缀
    #[serde(skip_serializing_if = "Option::is_none")]
    prefix: Option<bool>,
}

/// tools 数组元素：函数工具 或 服务端 web 工具（`{"type":"deepseek_web_search"}`）。
#[derive(Debug, Serialize)]
#[serde(untagged)]
enum DeepSeekToolEntry<'a> {
    Function(DeepSeekTool<'a>),
    Server(DeepSeekServerTool<'a>),
}

#[derive(Debug, Serialize)]
#[allow(dead_code)]
struct DeepSeekServerTool<'a> {
    #[serde(rename = "type")]
    tool_type: &'a str,
}

#[derive(Debug, Serialize)]
#[allow(dead_code)]
struct DeepSeekOutToolCall<'a> {
    id: &'a str,
    #[serde(rename = "type")]
    call_type: &'static str,
    function: DeepSeekOutFunction<'a>,
}

#[derive(Debug, Serialize)]
#[allow(dead_code)]
struct DeepSeekOutFunction<'a> {
    name: &'a str,
    /// 回传形态 = JSON 编码字符串（与上游一致）
    arguments: String,
}

#[derive(Debug, Serialize)]
#[allow(dead_code)]
struct DeepSeekTool<'a> {
    #[serde(rename = "type")]
    tool_type: &'static str,
    function: DeepSeekFunction<'a>,
}

#[derive(Debug, Serialize)]
#[allow(dead_code)]
struct DeepSeekFunction<'a> {
    name: &'a str,
    description: &'a str,
    parameters: &'a serde_json::Value,
    /// strict 模式（beta）：上游按 JSON Schema 校验输出
    #[serde(skip_serializing_if = "Option::is_none")]
    strict: Option<bool>,
}

#[derive(Debug, Serialize)]
#[allow(dead_code)]
struct DeepSeekResponseFormat<'a> {
    #[serde(rename = "type")]
    format_type: &'a str,
}

#[derive(Debug, Serialize)]
#[allow(dead_code)]
struct DeepSeekThinking<'a> {
    #[serde(rename = "type")]
    thinking_type: &'a str,
}

#[derive(Debug, Serialize)]
#[allow(dead_code)]
struct DeepSeekSafetyCheck<'a> {
    level: &'a str,
}

#[derive(Debug, Serialize)]
#[allow(dead_code)]
struct DeepSeekTitle {
    enabled: bool,
}

#[derive(Debug, Deserialize)]
#[allow(dead_code)]
struct DeepSeekResponse {
    id: Option<String>,
    model: Option<String>,
    #[serde(default)]
    choices: Vec<DeepSeekChoice>,
    usage: Option<DeepSeekUsage>,
    /// HTTP 200 但生成失败时上游携带顶层 `error`（`choices` 为空）
    #[serde(default)]
    error: Option<DeepSeekErrorDetail>,
}

#[derive(Debug, Deserialize)]
#[allow(dead_code)]
struct DeepSeekChoice {
    index: u32,
    message: DeepSeekAssistantMessage,
    finish_reason: Option<String>,
}

#[derive(Debug, Deserialize)]
#[allow(dead_code)]
struct DeepSeekAssistantMessage {
    role: String,
    /// Main answer content.
    content: Option<String>,
    /// DeepSeek-specific reasoning trace (chain-of-thought).
    reasoning_content: Option<String>,
    /// Tool calls requested by the model.
    tool_calls: Option<Vec<DeepSeekToolCall>>,
    /// 内容审核拒绝说明（`safety_check` 命中时上游下发）
    refusal: Option<String>,
    /// 正文引用（web tools）
    #[serde(default)]
    annotations: Option<Vec<DeepSeekAnnotation>>,
    /// 服务端工具调用（web tools）——原样回传
    #[serde(default)]
    server_tool_calls: Option<serde_json::Value>,
    /// 会话标题（`title` 扩展）
    #[serde(default)]
    title: Option<String>,
}

#[derive(Debug, Deserialize)]
#[allow(dead_code)]
struct DeepSeekAnnotation {
    #[serde(rename = "type")]
    kind: String,
    url_citation: DeepSeekUrlCitation,
}

#[derive(Debug, Deserialize)]
#[allow(dead_code)]
struct DeepSeekUrlCitation {
    url: String,
    title: Option<String>,
    start_index: u64,
    end_index: u64,
}

#[derive(Debug, Deserialize)]
#[allow(dead_code)]
struct DeepSeekToolCall {
    id: String,
    #[serde(rename = "type")]
    call_type: String,
    function: DeepSeekFunctionCall,
}

#[derive(Debug, Deserialize)]
#[allow(dead_code)]
struct DeepSeekFunctionCall {
    name: String,
    /// DeepSeek returns the arguments as a JSON-encoded string.
    arguments: String,
}

#[derive(Debug, Deserialize)]
#[allow(dead_code)]
struct DeepSeekUsage {
    prompt_tokens: Option<u64>,
    completion_tokens: Option<u64>,
    total_tokens: Option<u64>,
    /// 缓存命中的输入 token
    #[serde(default)]
    prompt_cache_hit_tokens: Option<u64>,
    #[serde(default)]
    prompt_tokens_details: Option<DeepSeekPromptDetails>,
    /// 思考 token 明细
    #[serde(default)]
    completion_tokens_details: Option<DeepSeekCompletionDetails>,
    /// 服务端工具用量（web tools）
    #[serde(default)]
    server_tool_use: Option<serde_json::Value>,
}

#[derive(Debug, Deserialize)]
#[allow(dead_code)]
struct DeepSeekPromptDetails {
    #[serde(default)]
    cached_tokens: Option<u64>,
}

#[derive(Debug, Deserialize)]
#[allow(dead_code)]
struct DeepSeekCompletionDetails {
    #[serde(default)]
    reasoning_tokens: Option<u64>,
}

#[derive(Debug, Deserialize)]
#[allow(dead_code)]
struct DeepSeekCompletionResponse {
    choices: Vec<DeepSeekCompletionChoice>,
}

#[derive(Debug, Deserialize)]
#[allow(dead_code)]
struct DeepSeekCompletionChoice {
    text: Option<String>,
}

/// DeepSeek error response body.
#[derive(Debug, Deserialize)]
#[allow(dead_code)]
struct DeepSeekErrorBody {
    error: Option<DeepSeekErrorDetail>,
}

#[derive(Debug, Deserialize)]
#[allow(dead_code)]
struct DeepSeekErrorDetail {
    #[serde(default)]
    message: String,
    #[serde(rename = "type")]
    err_type: Option<String>,
    code: Option<String>,
}

impl DeepSeekErrorDetail {
    /// 可诊断文案：`message` 优先，缺失时退回 `type`/`code`（MUST NOT 返回空串）。
    fn describe(&self) -> String {
        if !self.message.is_empty() {
            return self.message.clone();
        }
        match (&self.err_type, &self.code) {
            (Some(t), Some(c)) => format!("{} ({})", t, c),
            (Some(t), None) => t.clone(),
            (None, Some(c)) => c.clone(),
            (None, None) => "upstream error without message".to_string(),
        }
    }
}

/// 图像能力守卫：上游仅 `deepseek-flash` 原生支持图像输入（`deepseek-v4-pro` 在 Anthropic 形态下
/// 会把图像替换为 `[Unsupported Image]`、Chat 形态由上游拒绝）。携带图像且模型为 pro ⇒ fail-fast，
/// MUST NOT 静默丢弃图像或把它发给不支持的模型。
pub(crate) fn ensure_vision_supported(
    model: &str,
    images: &[super::ImageContent],
) -> Result<(), BackendError> {
    if images.is_empty() {
        return Ok(());
    }
    if model.starts_with("deepseek-v4-pro") {
        return Err(BackendError::Config(format!(
            "model '{model}' does not accept image input (vision is supported on deepseek-flash only); \
             route vision requests to the flash tier (Vision role / LLM_MODEL_VISION)"
        )));
    }
    Ok(())
}

/// 用量明细映射（缺失字段保持 None，不伪装成 0）。
fn chat_usage_details(u: Option<&DeepSeekUsage>) -> super::UsageDetails {
    super::UsageDetails {
        cached_input_tokens: u.and_then(|u| {
            u.prompt_cache_hit_tokens.or_else(|| {
                u.prompt_tokens_details
                    .as_ref()
                    .and_then(|d| d.cached_tokens)
            })
        }),
        reasoning_tokens: u.and_then(|u| {
            u.completion_tokens_details
                .as_ref()
                .and_then(|d| d.reasoning_tokens)
        }),
        server_tool_use: u.and_then(|u| u.server_tool_use.clone()),
    }
}

/// 终止原因 → 失败分类（官方 `finish_reason` 枚举）：
/// - `content_filter` = 内容审核拒绝（不可重试）；
/// - `insufficient_system_resource` / `aborted` = 上游生成中断（瞬态，可重试）；
/// - 其余（`stop` / `length` / `tool_calls`）= 正常结束，由调用方按文本/工具处理。
fn classify_finish_reason(
    finish_reason: Option<&str>,
    refusal: Option<&str>,
) -> Option<BackendError> {
    match finish_reason {
        Some("content_filter") => Some(BackendError::Refused(
            refusal
                .filter(|r| !r.is_empty())
                .unwrap_or("content_filter")
                .to_string(),
        )),
        Some(interrupted @ ("insufficient_system_resource" | "aborted")) => {
            Some(BackendError::Upstream(format!(
                "generation interrupted (finish_reason={interrupted})"
            )))
        }
        _ => None,
    }
}

pub struct DeepSeekBackend {
    client: reqwest::Client,
    base_url: String,
    api_key: String,
    default_model: String,
    #[allow(dead_code)]
    flash_model: String,
    timeout_seconds: u64,
}

impl DeepSeekBackend {
    pub fn new(
        api_key: String,
        base_url: Option<String>,
        default_model: String,
        flash_model: String,
        timeout_seconds: u64,
    ) -> Result<Self, BackendError> {
        if api_key.is_empty() {
            return Err(BackendError::Auth("DeepSeek API key is empty".to_string()));
        }
        Ok(Self {
            client: reqwest::Client::builder()
                .timeout(std::time::Duration::from_secs(timeout_seconds))
                // 防御性优化：reqwest 的 .timeout() 已是总请求超时（含 connect/首字节/
                // 响应体）；connect_timeout 仅额外限制 TCP 连接建立阶段的等待上限，
                // 避免个别网络环境下 connect 阶段异常拖长。非根因修复——AppAgent
                // 观测到的 15 分钟挂起来自外层 call_with_retry 900s 预算 + 300s×重试链。
                .connect_timeout(std::time::Duration::from_secs(15))
                .build()
                .map_err(|e| BackendError::Config(e.to_string()))?,
            base_url: base_url.unwrap_or_else(|| DEFAULT_BASE_URL.to_string()),
            api_key,
            default_model,
            flash_model,
            timeout_seconds,
        })
    }

    /// `/v1` 前缀是路径（非模型版本）：base 已带 `/v1` 时不再重复拼段，
    /// 否则 OpenAI 习惯的 `…/v1` 会产出 `/v1/v1/chat/completions`（404）。
    /// `beta` = strict 工具 / Prefix Completion 专用（官方 base `/beta`）。
    fn endpoint_with(&self, beta: bool) -> String {
        let base = self.base_url.trim_end_matches('/');
        let base = base.trim_end_matches("/beta").trim_end_matches("/v1");
        if beta {
            format!("{}/beta/chat/completions", base)
        } else {
            format!("{}/v1/chat/completions", base)
        }
    }

    /// FIM 端点（beta）：`/beta/completions`
    fn fim_endpoint(&self) -> String {
        let base = self
            .base_url
            .trim_end_matches('/')
            .trim_end_matches("/beta")
            .trim_end_matches("/v1");
        format!("{}/beta/completions", base)
    }

    fn build_headers(&self) -> HeaderMap {
        let mut h = HeaderMap::new();
        h.insert(CONTENT_TYPE, "application/json".parse().unwrap());
        h.insert(
            AUTHORIZATION,
            format!("Bearer {}", self.api_key).parse().unwrap(),
        );
        // DeepSeek-specific user agent helps with API tier classification.
        h.insert("User-Agent", "AliothStudio/0.1 (deepseek)".parse().unwrap());
        h
    }

    fn build_body<'a>(&'a self, req: &'a CompletionRequest, stream: bool) -> DeepSeekRequest<'a> {
        let mut messages = Vec::new();
        if let Some(sys) = &req.system {
            if !sys.is_empty() {
                messages.push(DeepSeekMessage {
                    role: "system",
                    content: super::MessageContent::Text(sys.as_str()),
                    reasoning_content: None,
                    tool_calls: vec![],
                    tool_call_id: None,
                    server_tool_calls: None,
                    prefix: None,
                });
            }
        }
        if req.history_rich.is_empty() {
            // 旧版纯文本历史（role/content 对）：行为不变
            for (role, content) in &req.history {
                messages.push(DeepSeekMessage {
                    role: role.as_str(),
                    content: super::MessageContent::Text(content.as_str()),
                    reasoning_content: None,
                    tool_calls: vec![],
                    tool_call_id: None,
                    server_tool_calls: None,
                    prefix: None,
                });
            }
        } else {
            // 富历史：携带 CoT / 客户端工具调用 / 服务端工具调用（web 页面恢复依赖 signature）
            for m in &req.history_rich {
                let tool_calls = m
                    .tool_calls
                    .iter()
                    .map(|tc| DeepSeekOutToolCall {
                        id: tc.id.as_str(),
                        call_type: "function",
                        function: DeepSeekOutFunction {
                            name: tc.name.as_str(),
                            // 回传形态 = JSON 编码字符串（与上游一致）
                            arguments: serde_json::to_string(&tc.arguments)
                                .unwrap_or_else(|_| "{}".to_string()),
                        },
                    })
                    .collect();
                messages.push(DeepSeekMessage {
                    role: m.role.as_str(),
                    content: super::MessageContent::Text(m.content.as_str()),
                    reasoning_content: m.reasoning_content.as_deref(),
                    tool_calls,
                    tool_call_id: m.tool_call_id.as_deref(),
                    server_tool_calls: m.server_tool_calls.as_ref(),
                    prefix: None,
                });
            }
        }
        if req.prefix_completion {
            // Chat Prefix Completion：最后一条 assistant 消息作为待续写前缀（不再追加 user 消息）
            if let Some(last) = messages.last_mut() {
                if last.role == "assistant" {
                    last.prefix = Some(true);
                }
            }
        } else {
            // latest_reminder MUST 紧邻其所属 user 消息之前（Chat/Anthropic 支持；Responses 不支持）
            if let Some(reminder) = req.reminder.as_deref() {
                messages.push(DeepSeekMessage {
                    role: "latest_reminder",
                    content: super::MessageContent::Text(reminder),
                    reasoning_content: None,
                    tool_calls: vec![],
                    tool_call_id: None,
                    server_tool_calls: None,
                    prefix: None,
                });
            }
            messages.push(DeepSeekMessage {
                role: "user",
                content: super::build_user_content(req.prompt.as_str(), &req.images),
                reasoning_content: None,
                tool_calls: vec![],
                tool_call_id: None,
                server_tool_calls: None,
                prefix: None,
            });
        }

        // tools 数组：函数工具与服务端 web 工具共用（上游禁止两者同请求 ⇒ service 已校验）
        let mut tool_entries: Vec<DeepSeekToolEntry> = Vec::new();
        for t in &req.tools {
            tool_entries.push(DeepSeekToolEntry::Function(DeepSeekTool {
                tool_type: "function",
                function: DeepSeekFunction {
                    name: t.name.as_str(),
                    description: t.description.as_str(),
                    parameters: &t.parameters,
                    strict: req.strict_tools.then_some(true),
                },
            }));
        }
        if req.web_tools.web_search {
            tool_entries.push(DeepSeekToolEntry::Server(DeepSeekServerTool {
                tool_type: "deepseek_web_search",
            }));
        }
        if req.web_tools.read_url {
            tool_entries.push(DeepSeekToolEntry::Server(DeepSeekServerTool {
                tool_type: "deepseek_read_url",
            }));
        }
        let has_function_tools = !req.tools.is_empty();
        let tools = if tool_entries.is_empty() {
            None
        } else {
            Some(tool_entries)
        };

        // thinking 生效判定：`thinking` 显式配置优先（上游：thinking 优先于 reasoning_effort）；
        // 两者皆缺省 ⇒ 上游默认 enabled。**函数工具**路径 MUST 显式 disabled：
        // 上游要求携带 tools 的请求回传 reasoning_content，而函数工具链的历史由调用方
        // 以 (role, content) 提供（无 CoT）；2026-08-22 实测 high effort + tools + 长 prompt
        // 返回全空响应。web tools 不强制——rich 历史会回传 CoT（thinking enabled =
        // 深度检索 deep thinking search）。
        let thinking_type: Option<&'static str> = match req.thinking.as_deref() {
            Some("enabled") => Some("enabled"),
            Some("disabled") => Some("disabled"),
            _ if has_function_tools => Some("disabled"),
            _ => None,
        };
        let thinking_enabled = thinking_type != Some("disabled");

        // 档位映射 low/high/max（medium 省略 = 上游默认 high）；thinking 未生效时该字段无意义
        let reasoning_effort: Option<&'static str> = if thinking_enabled {
            req.reasoning_effort.as_ref().and_then(|e| e.as_api_value())
        } else {
            None
        };

        // thinking 生效时 temperature 无效果（上游明确）⇒ 不发送，避免配置面误导；
        // frequency_penalty / presence_penalty 已废弃，请求体不再携带。
        let temperature = if thinking_enabled {
            None
        } else {
            Some(req.temperature)
        };

        let response_format: Option<DeepSeekResponseFormat> = req
            .response_format
            .as_deref()
            .map(|t| DeepSeekResponseFormat { format_type: t });

        // 内容安全层级：仅白名单取值可发送（上游对非法 level 返回 400 —— 配置拼写错误
        // 不得放大为对话全挂，故非法值丢弃而非原样透传）
        let safety_check = req
            .safety_check
            .as_deref()
            .and_then(|l| {
                let l = l.trim();
                SAFETY_LEVELS
                    .iter()
                    .copied()
                    .find(|ok| l.eq_ignore_ascii_case(ok))
            })
            .map(|level| DeepSeekSafetyCheck { level });

        let thinking = thinking_type.map(|t| DeepSeekThinking { thinking_type: t });
        let title = req.title.then_some(DeepSeekTitle { enabled: true });

        DeepSeekRequest {
            model: req.model.as_str(),
            messages,
            tools,
            // 仅函数工具可指定 auto；服务端 web 工具 MUST NOT 被 tool_choice 指定（上游 400）
            tool_choice: if has_function_tools {
                Some("auto")
            } else {
                None
            },
            temperature,
            max_tokens: req.max_tokens,
            top_p: req.top_p,
            reasoning_effort,
            response_format,
            thinking,
            safety_check,
            title,
            user_id: req.user_tag.as_deref(),
            stream,
        }
    }

    /// Chat 协议能力守卫：json_schema 仅 Responses 支持；Prefix Completion 要求
    /// 空 prompt + 最后一条历史为 assistant（上游 beta 约束）。
    fn ensure_chat_capabilities(req: &CompletionRequest) -> Result<(), BackendError> {
        if req.response_schema.is_some() {
            return Err(BackendError::Config(
                "structured json_schema 输出仅 Responses 协议支持（LLM_PROTOCOL=responses）".into(),
            ));
        }
        if req.prefix_completion {
            if !req.prompt.is_empty() {
                return Err(BackendError::Config(
                    "prefix_completion 要求 prompt 为空：待续写前缀 MUST 作为最后一条 assistant 历史消息"
                        .into(),
                ));
            }
            if req.history_rich.last().map(|m| m.role.as_str()) != Some("assistant") {
                return Err(BackendError::Config(
                    "prefix_completion 要求最后一条历史消息 role = assistant".into(),
                ));
            }
        }
        if req.web_tools.builtin_web_search {
            return Err(BackendError::Config(
                "Responses 内建 web_search 仅 responses 协议支持（LLM_PROTOCOL=responses）".into(),
            ));
        }
        Ok(())
    }

    fn parse_error(status: u16, body: &str) -> BackendError {
        // Try to parse DeepSeek's error envelope.
        if let Ok(parsed) = serde_json::from_str::<DeepSeekErrorBody>(body) {
            if let Some(detail) = parsed.error {
                let message = detail.describe();
                return match status {
                    401 | 403 => BackendError::Auth(message),
                    429 => BackendError::RateLimit(60),
                    _ => BackendError::ProviderStatus {
                        status,
                        body: message,
                    },
                };
            }
        }
        // 429 with no JSON body still indicates rate limit.
        if status == 429 {
            return BackendError::RateLimit(60);
        }
        if status == 401 || status == 403 {
            return BackendError::Auth(body.to_string());
        }
        BackendError::ProviderStatus {
            status,
            body: body.to_string(),
        }
    }
}

#[async_trait]
impl LlmBackend for DeepSeekBackend {
    fn provider_name(&self) -> &'static str {
        "deepseek"
    }

    fn default_model(&self) -> &str {
        &self.default_model
    }

    async fn complete(&self, req: CompletionRequest) -> Result<CompletionResponse, BackendError> {
        ensure_vision_supported(&req.model, &req.images)?;
        Self::ensure_chat_capabilities(&req)?;
        let url = self.endpoint_with(req.strict_tools || req.prefix_completion);
        let body = self.build_body(&req, false);
        let headers = self.build_headers();

        let response = self
            .client
            .post(&url)
            .headers(headers)
            .json(&body)
            .send()
            .await
            .map_err(|e| {
                if e.is_timeout() {
                    BackendError::Timeout(self.timeout_seconds)
                } else {
                    BackendError::Transport(e.to_string())
                }
            })?;

        let status = response.status().as_u16();
        if !response.status().is_success() {
            let body = response.text().await.unwrap_or_default();
            return Err(Self::parse_error(status, &body));
        }

        let raw: serde_json::Value = response
            .json()
            .await
            .map_err(|e| BackendError::Parse(format!("response body: {}", e)))?;

        let parsed: DeepSeekResponse = serde_json::from_value(raw.clone())
            .map_err(|e| BackendError::Parse(format!("DeepSeek envelope: {}", e)))?;

        // HTTP 200 携带顶层 error = 上游受理后生成失败（推理中断等）——瞬态可重试，
        // MUST NOT 退化为 Parse 或空文本成功。
        if let Some(err) = parsed.error.as_ref() {
            return Err(BackendError::Upstream(err.describe()));
        }

        let choice = parsed
            .choices
            .first()
            .ok_or_else(|| BackendError::Parse("no choices in response".to_string()))?;

        // 内容审核拒绝 / 上游中断：按可诊断语义上报（拒绝不可重试、中断可重试）
        if let Some(err) = classify_finish_reason(
            choice.finish_reason.as_deref(),
            choice.message.refusal.as_deref(),
        ) {
            return Err(err);
        }

        let text = choice.message.content.clone().unwrap_or_default();
        // DeepSeek v4 may include reasoning_content. It is NOT prepended to the
        // returned text: mixed reasoning + JSON breaks callers that parse the
        // payload directly (Planning first-try failures, judge score scans).
        // Reasoning stays observable via `raw` on CompletionResponse.
        let _reasoning = choice.message.reasoning_content.as_deref();

        let tool_calls: Vec<ToolCallResult> = choice
            .message
            .tool_calls
            .as_ref()
            .map(|tcs| {
                tcs.iter()
                    .map(|tc| ToolCallResult {
                        id: tc.id.clone(),
                        name: tc.function.name.clone(),
                        arguments: serde_json::from_str(&tc.function.arguments)
                            .unwrap_or(serde_json::Value::String(tc.function.arguments.clone())),
                    })
                    .collect()
            })
            .unwrap_or_default();

        let usage = parsed
            .usage
            .as_ref()
            .and_then(|u| super::map_usage(u.prompt_tokens, u.completion_tokens));
        let usage_details = chat_usage_details(parsed.usage.as_ref());

        // 引用：上游按 Unicode 码点给位置（title 缺失时以 URL 兜底）
        let annotations: Vec<super::UrlCitation> = choice
            .message
            .annotations
            .as_ref()
            .map(|list| {
                list.iter()
                    .filter(|a| a.kind == "url_citation")
                    .map(|a| super::UrlCitation {
                        url: a.url_citation.url.clone(),
                        title: a
                            .url_citation
                            .title
                            .clone()
                            .filter(|t| !t.is_empty())
                            .unwrap_or_else(|| a.url_citation.url.clone()),
                        start_index: a.url_citation.start_index as usize,
                        end_index: a.url_citation.end_index as usize,
                    })
                    .collect()
            })
            .unwrap_or_default();

        Ok(CompletionResponse {
            text: if text.is_empty() { None } else { Some(text) },
            tool_calls,
            usage,
            finish_reason: choice.finish_reason.clone(),
            raw,
            reasoning_content: choice.message.reasoning_content.clone(),
            server_tool_calls: choice.message.server_tool_calls.clone(),
            annotations,
            title: choice.message.title.clone(),
            usage_details,
        })
    }

    /// 真流式（SSE）：`stream: true` + 逐 `delta.content` yield。
    /// 流内错误以 `Err` 项发出；`[DONE]` 标记正常结束。
    fn complete_stream_meta(
        &self,
        req: CompletionRequest,
    ) -> (
        futures_util::stream::BoxStream<'_, Result<String, BackendError>>,
        std::sync::Arc<std::sync::Mutex<Option<String>>>,
    ) {
        let client = self.client.clone();
        let url = self.endpoint_with(req.strict_tools || req.prefix_completion);
        let headers = self.build_headers();
        let timeout = self.timeout_seconds;
        let finish_slot = std::sync::Arc::new(std::sync::Mutex::new(None));
        let slot_task = finish_slot.clone();
        if let Err(err) = ensure_vision_supported(&req.model, &req.images)
            .and_then(|_| Self::ensure_chat_capabilities(&req))
        {
            return (
                futures_util::stream::once(async move { Err(err) }).boxed(),
                finish_slot,
            );
        }

        let stream = futures_util::stream::once(async move {
            // 与 complete()/工具流式共用 build_body：messages 拼装、model_override、
            // response_format（JSON mode）、reasoning_effort、thinking 等参数不在流式路径
            // 单独手拼（2026-10-19 实测：手拼 body 缺 response_format ⇒ 需求抽取 SSE
            // 未启用 json_object ⇒ 模型输出非 JSON ⇒ 解析失败）。
            // build_body 借用 req，仅在 .json() 序列化前存活（无跨 await 借用）。
            let body = self.build_body(&req, true);

            let response = match client.post(&url).headers(headers).json(&body).send().await {
                Ok(r) => r,
                Err(e) => {
                    let err = if e.is_timeout() {
                        BackendError::Timeout(timeout)
                    } else {
                        BackendError::Transport(e.to_string())
                    };
                    return futures_util::stream::once(async move { Err(err) }).boxed();
                }
            };

            let status = response.status().as_u16();
            if !response.status().is_success() {
                let err_body = response.text().await.unwrap_or_default();
                let err = Self::parse_error(status, &err_body);
                return futures_util::stream::once(async move { Err(err) }).boxed();
            }

            // 共享 SSE 解析：response → channel → BoxStream
            let rx = super::sse::spawn_sse_parser_with_finish_slot(response, slot_task);
            super::sse::channel_to_stream(rx)
        })
        .flatten()
        .boxed();
        (stream, finish_slot)
    }

    /// 流式 + 工具调用（D2.3）：复用 `build_body`（与 complete() 同语义，
    /// 含 tools/tool_choice/参数修正）+ `stream:true`；`delta.tool_calls`
    /// 分片由共享 `spawn_sse_tools_parser` 就地累积进 outcome 槽位。
    #[allow(clippy::type_complexity)]
    fn complete_stream_tools_meta(
        &self,
        req: CompletionRequest,
    ) -> (
        futures_util::stream::BoxStream<'_, Result<String, BackendError>>,
        std::sync::Arc<std::sync::Mutex<Option<super::StreamToolCallOutcome>>>,
    ) {
        let client = self.client.clone();
        let url = self.endpoint_with(req.strict_tools || req.prefix_completion);
        let headers = self.build_headers();
        let timeout = self.timeout_seconds;
        let outcome_slot = std::sync::Arc::new(std::sync::Mutex::new(None));
        let slot_task = outcome_slot.clone();
        if let Err(err) = ensure_vision_supported(&req.model, &req.images)
            .and_then(|_| Self::ensure_chat_capabilities(&req))
        {
            return (
                futures_util::stream::once(async move { Err(err) }).boxed(),
                outcome_slot,
            );
        }

        let stream = futures_util::stream::once(async move {
            // build_body 借用 req，仅在 .json() 序列化前存活（无跨 await 借用）
            let body = self.build_body(&req, true);
            let response = match client.post(&url).headers(headers).json(&body).send().await {
                Ok(r) => r,
                Err(e) => {
                    let err = if e.is_timeout() {
                        BackendError::Timeout(timeout)
                    } else {
                        BackendError::Transport(e.to_string())
                    };
                    return futures_util::stream::once(async move { Err(err) }).boxed();
                }
            };

            let status = response.status().as_u16();
            if !response.status().is_success() {
                let err_body = response.text().await.unwrap_or_default();
                let err = Self::parse_error(status, &err_body);
                return futures_util::stream::once(async move { Err(err) }).boxed();
            }

            let rx = super::sse::spawn_sse_tools_parser(response, slot_task);
            super::sse::channel_to_stream(rx)
        })
        .flatten()
        .boxed();
        (stream, outcome_slot)
    }

    /// FIM（Fill In the Middle，beta）：`POST {base}/beta/completions`，`prompt` 与可选 `suffix`
    /// 之间补全；上游上限 4K 输出。
    async fn fim(
        &self,
        prompt: &str,
        suffix: Option<&str>,
        max_tokens: u64,
    ) -> Result<String, BackendError> {
        let url = self.fim_endpoint();
        let mut body = serde_json::json!({
            "model": &self.default_model,
            "prompt": prompt,
            "max_tokens": max_tokens.clamp(1, 4096),
        });
        if let Some(suffix) = suffix {
            body["suffix"] = serde_json::json!(suffix);
        }
        let response = self
            .client
            .post(&url)
            .headers(self.build_headers())
            .json(&body)
            .send()
            .await
            .map_err(|e| {
                if e.is_timeout() {
                    BackendError::Timeout(self.timeout_seconds)
                } else {
                    BackendError::Transport(e.to_string())
                }
            })?;
        let status = response.status().as_u16();
        if !response.status().is_success() {
            let body = response.text().await.unwrap_or_default();
            return Err(Self::parse_error(status, &body));
        }
        let parsed: DeepSeekCompletionResponse = response
            .json()
            .await
            .map_err(|e| BackendError::Parse(format!("FIM response body: {}", e)))?;
        Ok(parsed
            .choices
            .into_iter()
            .next()
            .and_then(|c| c.text)
            .unwrap_or_default())
    }
}

pub const fn default_model() -> &'static str {
    DEFAULT_MODEL
}

pub const fn default_flash_model() -> &'static str {
    DEFAULT_FLASH_MODEL
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::backends::ToolDefinition;
    use crate::types::ReasoningEffort;

    fn backend(base_url: Option<&str>) -> DeepSeekBackend {
        DeepSeekBackend::new(
            "test-key".to_string(),
            base_url.map(str::to_string),
            DEFAULT_MODEL.to_string(),
            DEFAULT_FLASH_MODEL.to_string(),
            60,
        )
        .expect("backend 构造")
    }

    fn request(tools: Vec<ToolDefinition>, thinking: Option<&str>) -> CompletionRequest {
        CompletionRequest {
            model: DEFAULT_MODEL.to_string(),
            system: None,
            prompt: "ping".to_string(),
            history: vec![],
            tools,
            temperature: 0.7,
            max_tokens: 1024,
            top_p: 1.0,
            frequency_penalty: 0.5,
            presence_penalty: 0.3,
            reasoning_effort: Some(ReasoningEffort::High),
            response_format: None,
            thinking: thinking.map(str::to_string),
            service_tier: None,
            reasoning_split: None,
            safety_check: None,
            images: vec![],
            history_rich: vec![],
            web_tools: Default::default(),
            title: false,
            user_tag: None,
            reminder: None,
            response_schema: None,
            strict_tools: false,
            prefix_completion: false,
        }
    }

    fn one_tool() -> Vec<ToolDefinition> {
        vec![ToolDefinition {
            name: "query_sql".to_string(),
            description: "run sql".to_string(),
            parameters: serde_json::json!({"type": "object", "properties": {}}),
        }]
    }

    fn body_json(req: &CompletionRequest) -> serde_json::Value {
        let b = backend(None);
        serde_json::to_value(b.build_body(req, false)).expect("serialize")
    }

    #[test]
    fn tool_requests_default_to_explicit_non_thinking() {
        let json = body_json(&request(one_tool(), None));
        assert_eq!(json["thinking"]["type"], "disabled");
        assert!(
            json.get("reasoning_effort").is_none(),
            "non-thinking 下 reasoning_effort 无意义，MUST NOT 发送"
        );
        assert_eq!(
            json["temperature"].as_f64(),
            Some(0.7),
            "thinking 已被显式关闭 ⇒ temperature 生效，MUST 发送"
        );
    }

    #[test]
    fn explicit_thinking_overrides_tool_default() {
        let json = body_json(&request(one_tool(), Some("enabled")));
        assert_eq!(json["thinking"]["type"], "enabled");
        assert_eq!(json["reasoning_effort"], "high");
        assert!(
            json.get("temperature").is_none(),
            "thinking 生效时 temperature 无效果，MUST NOT 发送"
        );
        assert!(json.get("frequency_penalty").is_none());
        assert!(json.get("presence_penalty").is_none());
    }

    #[test]
    fn non_tool_request_without_thinking_config_omits_sampling_params() {
        // thinking 缺省 = 上游默认 enabled
        let json = body_json(&request(vec![], None));
        assert!(json.get("thinking").is_none(), "未配置时不发送 thinking");
        assert_eq!(json["reasoning_effort"], "high");
        assert!(json.get("temperature").is_none());
    }

    #[test]
    fn non_thinking_request_keeps_temperature() {
        let json = body_json(&request(vec![], Some("disabled")));
        assert_eq!(json["thinking"]["type"], "disabled");
        assert_eq!(json["temperature"].as_f64(), Some(0.7));
        assert!(json.get("reasoning_effort").is_none());
        // 废弃字段恒定不发送
        assert!(json.get("frequency_penalty").is_none());
        assert!(json.get("presence_penalty").is_none());
    }

    #[test]
    fn medium_effort_is_omitted() {
        let mut req = request(vec![], None);
        req.reasoning_effort = Some(ReasoningEffort::Medium);
        let json = body_json(&req);
        assert!(
            json.get("reasoning_effort").is_none(),
            "medium = 上游默认 high"
        );
    }

    #[test]
    fn safety_check_passthrough_and_invalid_dropped() {
        let mut req = request(vec![], Some("disabled"));
        req.safety_check = Some("HIGH".to_string());
        let json = body_json(&req);
        assert_eq!(json["safety_check"]["level"], "high");

        req.safety_check = Some("bogus".to_string());
        let json = body_json(&req);
        assert!(
            json.get("safety_check").is_none(),
            "非法 level 上游返回 400 ⇒ 本地丢弃"
        );
    }

    #[test]
    fn endpoint_is_idempotent_about_v1_segment() {
        assert_eq!(
            backend(None).endpoint_with(false),
            "https://api.deepseek.com/v1/chat/completions"
        );
        assert_eq!(
            backend(Some("https://api.deepseek.com/v1")).endpoint_with(false),
            "https://api.deepseek.com/v1/chat/completions"
        );
        assert_eq!(
            backend(Some("https://api.deepseek.com/v1/")).endpoint_with(false),
            "https://api.deepseek.com/v1/chat/completions"
        );
        assert_eq!(
            backend(Some("https://proxy.internal/deepseek")).endpoint_with(false),
            "https://proxy.internal/deepseek/v1/chat/completions"
        );
    }

    #[test]
    fn web_tools_are_declared_as_server_tools() {
        let mut req = request(vec![], None);
        req.web_tools = crate::backends::WebTools {
            web_search: true,
            read_url: true,
            builtin_web_search: false,
        };
        let json = body_json(&req);
        let tools = json["tools"].as_array().expect("tools 数组");
        assert_eq!(tools[0]["type"], "deepseek_web_search");
        assert_eq!(tools[1]["type"], "deepseek_read_url");
        assert!(
            json.get("tool_choice").is_none(),
            "server tool MUST NOT 被 tool_choice 指定（上游 400）"
        );
    }

    #[test]
    fn web_tools_keep_thinking_default() {
        let mut req = request(vec![], None);
        req.web_tools = crate::backends::WebTools {
            web_search: true,
            read_url: false,
            builtin_web_search: false,
        };
        let json = body_json(&req);
        assert!(
            json.get("thinking").is_none(),
            "web tools 不强制 non-thinking（深度检索依赖 thinking）"
        );
        assert_eq!(json["reasoning_effort"], "high");
    }

    #[test]
    fn title_flag_is_sent_and_parsed() {
        let mut req = request(vec![], Some("disabled"));
        req.title = true;
        let json = body_json(&req);
        assert_eq!(json["title"]["enabled"], true);

        let raw = serde_json::json!({
            "choices": [{
                "index": 0,
                "message": {"role": "assistant", "content": "x", "title": "T"},
                "finish_reason": "stop"
            }]
        });
        let parsed: DeepSeekResponse = serde_json::from_value(raw).expect("envelope");
        assert_eq!(parsed.choices[0].message.title.as_deref(), Some("T"));
    }

    #[test]
    fn strict_tools_use_beta_endpoint_and_flag() {
        let mut req = request(one_tool(), Some("disabled"));
        req.strict_tools = true;
        let json = body_json(&req);
        assert_eq!(json["tools"][0]["function"]["strict"], true);
        let b = backend(None);
        assert_eq!(
            b.endpoint_with(true),
            "https://api.deepseek.com/beta/chat/completions"
        );
        assert_eq!(
            b.endpoint_with(false),
            "https://api.deepseek.com/v1/chat/completions"
        );
        // 非 strict 时请求体不携带 strict
        let json = body_json(&{
            let mut plain = request(one_tool(), Some("disabled"));
            plain.strict_tools = false;
            plain
        });
        assert!(json["tools"][0]["function"].get("strict").is_none());
    }

    #[test]
    fn prefix_completion_sets_flag_and_validates_shape() {
        let mut req = request(vec![], Some("disabled"));
        req.prefix_completion = true;
        req.prompt = String::new();
        req.history_rich = vec![crate::backends::ChatMessage {
            role: "assistant".into(),
            content: "```python\n".into(),
            ..Default::default()
        }];
        assert!(DeepSeekBackend::ensure_chat_capabilities(&req).is_ok());
        let json = body_json(&req);
        let msgs = json["messages"].as_array().expect("messages");
        assert_eq!(msgs.last().unwrap()["prefix"], true);
        assert_eq!(
            msgs.last().unwrap()["role"],
            "assistant",
            "prefix 模式下不追加 user 消息"
        );

        // 非空 prompt / 末条非 assistant ⇒ fail-closed
        let mut bad = req.clone();
        bad.prompt = "continue".into();
        assert!(DeepSeekBackend::ensure_chat_capabilities(&bad).is_err());
        let mut bad = req;
        bad.history_rich.clear();
        assert!(DeepSeekBackend::ensure_chat_capabilities(&bad).is_err());
    }

    #[test]
    fn reminder_precedes_user_message_and_user_id_is_sent() {
        let mut req = request(vec![], Some("disabled"));
        req.reminder = Some("2026-11-14,Saturday,Singapore,Web,English".into());
        req.user_tag = Some("user-1".into());
        let json = body_json(&req);
        let msgs = json["messages"].as_array().expect("messages");
        let n = msgs.len();
        assert_eq!(msgs[n - 2]["role"], "latest_reminder");
        assert_eq!(
            msgs[n - 2]["content"],
            "2026-11-14,Saturday,Singapore,Web,English"
        );
        assert_eq!(msgs[n - 1]["role"], "user");
        assert_eq!(json["user_id"], "user-1");
    }

    #[test]
    fn usage_details_map_cache_and_reasoning() {
        let u: DeepSeekUsage = serde_json::from_value(serde_json::json!({
            "prompt_tokens": 10,
            "completion_tokens": 5,
            "prompt_cache_hit_tokens": 8,
            "prompt_tokens_details": {"cached_tokens": 7},
            "completion_tokens_details": {"reasoning_tokens": 3},
            "server_tool_use": {"tool_search": 2}
        }))
        .unwrap();
        let d = chat_usage_details(Some(&u));
        assert_eq!(d.cached_input_tokens, Some(8), "cache hit 字段优先");
        assert_eq!(d.reasoning_tokens, Some(3));
        assert_eq!(d.server_tool_use.unwrap()["tool_search"], 2);
        // 缺失字段保持 None
        let d = chat_usage_details(None);
        assert_eq!(d.cached_input_tokens, None);
        assert_eq!(d.reasoning_tokens, None);
    }

    #[test]
    fn json_schema_is_rejected_on_chat_protocol() {
        let mut req = request(vec![], Some("disabled"));
        req.response_schema = Some(serde_json::json!({"type": "json_schema"}));
        assert!(DeepSeekBackend::ensure_chat_capabilities(&req).is_err());
    }

    #[test]
    fn fim_endpoint_normalizes_base() {
        let b = |url: Option<&str>| backend(url).fim_endpoint();
        assert_eq!(b(None), "https://api.deepseek.com/beta/completions");
        assert_eq!(
            b(Some("https://api.deepseek.com/v1")),
            "https://api.deepseek.com/beta/completions"
        );
        assert_eq!(
            b(Some("https://proxy.internal/deepseek")),
            "https://proxy.internal/deepseek/beta/completions"
        );
    }

    #[test]
    fn builtin_web_search_rejected_on_chat_protocol() {
        let mut req = request(vec![], Some("disabled"));
        req.web_tools = crate::backends::WebTools {
            builtin_web_search: true,
            ..Default::default()
        };
        assert!(DeepSeekBackend::ensure_chat_capabilities(&req).is_err());
    }

    #[test]
    fn vision_guard_rejects_pro_model() {
        let img = super::super::ImageContent {
            mime: "image/png".into(),
            data: vec![1, 2, 3],
            url: None,
            detail: None,
        };
        let err =
            ensure_vision_supported("deepseek-v4-pro", std::slice::from_ref(&img)).unwrap_err();
        assert!(matches!(err, BackendError::Config(m) if m.contains("deepseek-flash")));
        // flash 支持；无图像时任何模型都放行
        assert!(ensure_vision_supported("deepseek-flash", std::slice::from_ref(&img)).is_ok());
        assert!(ensure_vision_supported("deepseek-v4-pro", &[]).is_ok());
        // 未知模型不臆造能力表：放行，由上游裁决
        assert!(ensure_vision_supported("some-proxy-model", std::slice::from_ref(&img)).is_ok());
    }

    #[test]
    fn default_flash_model_is_current_official_name() {
        assert_eq!(default_flash_model(), "deepseek-flash");
        assert_eq!(default_model(), "deepseek-v4-pro");
    }

    #[test]
    fn classify_finish_reason_maps_refusal_and_interruption() {
        assert!(matches!(
            classify_finish_reason(Some("content_filter"), Some("blocked images")),
            Some(BackendError::Refused(m)) if m == "blocked images"
        ));
        assert!(matches!(
            classify_finish_reason(Some("content_filter"), None),
            Some(BackendError::Refused(m)) if m == "content_filter"
        ));
        for fr in ["insufficient_system_resource", "aborted"] {
            assert!(
                matches!(
                    classify_finish_reason(Some(fr), None),
                    Some(BackendError::Upstream(_))
                ),
                "{fr} 必须归类为可重试的上游中断"
            );
        }
        for fr in [Some("stop"), Some("length"), Some("tool_calls"), None] {
            assert!(
                classify_finish_reason(fr, None).is_none(),
                "{fr:?} 是正常结束，不得报错"
            );
        }
    }

    #[test]
    fn error_detail_describe_never_empty() {
        let d: DeepSeekErrorDetail = serde_json::from_value(serde_json::json!({
            "type": "api_error",
            "code": "insufficient_system_resource"
        }))
        .unwrap();
        assert_eq!(d.describe(), "api_error (insufficient_system_resource)");
        let d: DeepSeekErrorDetail =
            serde_json::from_value(serde_json::json!({"message": "boom"})).unwrap();
        assert_eq!(d.describe(), "boom");
    }
}
