//! LLM Provider-specific backends.
//!
//! Each Provider (DeepSeek, Kimi, MiniMax, GLM, Bailian) implements its own HTTP
//! client that calls the Provider's native API directly. There is no shared
//! "OpenAI compatible" layer; each backend handles its own request/response
//! format, authentication header, error mapping, and rate-limit reporting.

pub mod bailian;
pub mod deepseek;
pub mod deepseek_anthropic;
pub mod deepseek_responses;
pub mod glm;
pub mod kimi;
pub mod minimax;
pub mod sse;

use async_trait::async_trait;
use futures_util::StreamExt;
use serde::{Deserialize, Serialize};

use crate::types::{LlmProvider, ReasoningEffort, TokenUsage, ToolDefinition};

/// Provider-agnostic completion request.
///
/// Each backend maps this struct to its own request body via `serialize_body`.
#[derive(Debug, Clone)]
pub struct CompletionRequest {
    /// Model identifier as the backend should pass to its API.
    /// Usually the user-selected model (e.g. `deepseek-v4-pro`).
    pub model: String,
    /// System / developer prompt. Backend may map to its native key
    /// (`system` for OpenAI-compatible, `preamble` for rig, etc.).
    pub system: Option<String>,
    /// User prompt.
    pub prompt: String,
    /// Prior conversation turns as (role, content) pairs ("assistant" | "user"),
    /// inserted between system and the current user prompt. Empty = single-turn
    /// (existing behavior). Prefix-cache friendly: backends MUST append-only.
    pub history: Vec<(String, String)>,
    pub tools: Vec<ToolDefinition>,
    /// Sampling temperature.
    pub temperature: f64,
    /// Maximum output tokens.
    pub max_tokens: u64,
    /// Top-p nucleus sampling.
    pub top_p: f64,
    /// Frequency penalty.
    pub frequency_penalty: f64,
    /// Presence penalty.
    pub presence_penalty: f64,
    /// Reasoning effort hint (semantic level). Backend may translate to its
    /// native format (DeepSeek accepts `low|medium|high`; others may use
    /// thinking variants or different keys).
    pub reasoning_effort: Option<ReasoningEffort>,
    /// Response format hint. Backend may translate to its native type
    /// (`json_object`, `{"type":"json_schema",...}`).
    pub response_format: Option<String>,
    /// 思考模式控制（DeepSeek enabled|disabled、MiniMax-M3 adaptive|disabled、
    /// Kimi K2.7 enabled）。None = 不显式发送。
    pub thinking: Option<String>,
    /// MiniMax 专属:请求准入服务层级 standard|priority。
    pub service_tier: Option<String>,
    /// MiniMax-M3 专属:输出拆分开关（thinking 拆分到 reasoning_content）。
    pub reasoning_split: Option<bool>,
    /// 内容安全审阅层级（DeepSeek `safety_check.level`：`low|high`）。
    /// None = 不发送（默认检查）。非法值由 backend 丢弃，不得原样发送。
    pub safety_check: Option<String>,
    /// 图像输入（多模态）。非空时 backend 将用户消息编码为
    /// OpenAI 兼容 content 数组（text + image_url data URL）；空时保持纯文本。
    pub images: Vec<ImageContent>,
    /// 富历史消息（优先于 `history`）：携带 CoT（`reasoning_content`）、客户端工具调用与
    /// 服务端工具调用（`server_tool_calls`，含 `kind`/`signature`）。空 = 用 `history`。
    pub history_rich: Vec<ChatMessage>,
    /// 服务端 web 工具开关（MUST NOT 与函数工具同请求；上游 400）。
    pub web_tools: WebTools,
    /// 让本轮响应携带会话标题（DeepSeek `title` 扩展；建议仅会话首轮启用）。
    pub title: bool,
    /// 终端用户标识（上游 `user_id` / Anthropic `metadata.user_id` / Responses `user`）：
    /// 用于内容安全归因与 KV 缓存隔离；MUST NOT 含隐私信息。
    pub user_tag: Option<String>,
    /// 用户元信息标记（`latest_reminder` 消息内容，格式
    /// `<date>,<weekday>,<location>,<platform>,<language>`）；仅 Chat/Anthropic 支持。
    pub reminder: Option<String>,
    /// 结构化输出 schema（Responses `text.format`）；`response_format` 非空时优先本字段。
    /// Chat/Anthropic 不支持 ⇒ 调用层 MUST fail-closed。
    pub response_schema: Option<serde_json::Value>,
    /// 工具严格模式（Chat `tools[].strict`，beta 端点）：全部函数工具按 JSON Schema 校验输出。
    pub strict_tools: bool,
    /// Chat Prefix Completion（beta）：最后一条 assistant 消息作为前缀续写。
    pub prefix_completion: bool,
}

/// 富历史消息：多轮对话的完整一轮（DeepSeek Chat Completions 语义）。
///
/// - `tool_calls` + `tool_call_id`：客户端函数调用与其结果（role=`tool`）；
/// - `server_tool_calls`：服务端工具调用（web tools）**原样回传**——上游据此恢复已读页面
///   （页面正文以 `signature` 加密承载）；丢弃它请求仍成功，但先前页面不再进上下文；
/// - `reasoning_content`：thinking + tools 请求 MUST 回传（含未发生工具调用的轮次），
///   缺失上游返回 400。
#[derive(Debug, Clone, Default)]
pub struct ChatMessage {
    /// system | user | assistant | tool
    pub role: String,
    pub content: String,
    pub reasoning_content: Option<String>,
    pub tool_calls: Vec<ToolCallResult>,
    /// role=`tool` 时对应的工具调用 id
    pub tool_call_id: Option<String>,
    /// DeepSeek 扩展：`server_tool_calls` 原样回传
    pub server_tool_calls: Option<serde_json::Value>,
}

/// 服务端 web 工具开关（DeepSeek `deepseek_web_search` / `deepseek_read_url`）。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct WebTools {
    pub web_search: bool,
    pub read_url: bool,
    /// Responses 内建 `web_search`（仅 `deepseek-v4-pro`；与上面两项互斥）
    pub builtin_web_search: bool,
}

impl WebTools {
    pub fn any(&self) -> bool {
        self.web_search || self.read_url
    }

    /// 是否声明了任一联网工具（含 Responses 内建形态）
    pub fn any_web(&self) -> bool {
        self.any() || self.builtin_web_search
    }
}

/// 引用（DeepSeek `annotations[].url_citation`）：索引按 **Unicode 码点** 计
/// （与 Rust `char_indices` 一致）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UrlCitation {
    pub url: String,
    pub title: String,
    pub start_index: usize,
    pub end_index: usize,
}

/// 图像内容：原始字节（→ base64 data URL）或外部 http(s) URL；`detail` 控制解码精度。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ImageContent {
    /// MIME 类型，如 `image/png` / `image/jpeg`（`url` 提供时可留空）
    pub mime: String,
    /// 图像原始字节
    pub data: Vec<u8>,
    /// 外部 http(s) URL（与 `data` 二选一；上游支持 8192 字符内的公网地址）
    pub url: Option<String>,
    /// 解码精度：`low` / `high` / `original` / `auto`（缺省 = 上游默认）
    pub detail: Option<String>,
}

/// 用量明细（provider 扩展；缺失字段为 None，不伪装成 0）。
///
/// 与 [`TokenUsage`] 互补：后者是「输入/输出」二值口径（预算/计费主口径），
/// 本结构承载缓存命中、思考 token 与服务端工具计数（观测面）。
#[derive(Debug, Clone, Default, PartialEq)]
pub struct UsageDetails {
    /// 命中上下文缓存的输入 token（Chat `prompt_cache_hit_tokens` / Anthropic
    /// `cache_read_input_tokens` / Responses `input_tokens_details.cached_tokens`）
    pub cached_input_tokens: Option<u64>,
    /// 思考 token（Chat `completion_tokens_details.reasoning_tokens` / Anthropic
    /// `output_tokens_details.thinking_tokens` / Responses `output_tokens_details.reasoning_tokens`）
    pub reasoning_tokens: Option<u64>,
    /// 服务端工具用量（web search/fetch 计数等，原样 JSON）
    pub server_tool_use: Option<serde_json::Value>,
}

/// Provider-agnostic completion response.
#[derive(Debug, Clone)]
pub struct CompletionResponse {
    /// Plain text content (if no tool calls).
    pub text: Option<String>,
    /// Tool/function calls requested by the model.
    pub tool_calls: Vec<ToolCallResult>,
    /// token 用量（provider 返回；缺失或解析失败时为 None，不得报错）
    pub usage: Option<TokenUsage>,
    /// 用量明细（缓存命中 / 思考 token / 服务端工具计数）
    pub usage_details: UsageDetails,
    /// Provider 停止原因（choices[0].finish_reason：normal/stop/length/tool_calls…）。
    /// "length" = 输出达 max_tokens 上限被截断——调用方据此续写/标记。
    /// 流式路径不填充（流按块消费）；非流 complete 填充。
    pub finish_reason: Option<String>,
    /// Raw provider response (for logging / debugging).
    pub raw: serde_json::Value,
    /// thinking 模式下的 CoT（多轮工具调用 MUST 回传；非工具轮可丢弃）。
    pub reasoning_content: Option<String>,
    /// 服务端工具调用（web tools）原样记录，供下一轮回传。
    pub server_tool_calls: Option<serde_json::Value>,
    /// 正文引用（web tools 命中时由上游给出位置）
    pub annotations: Vec<UrlCitation>,
    /// 会话标题（`title` 扩展启用时返回；不保证存在）
    pub title: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ToolCallResult {
    pub id: String,
    pub name: String,
    pub arguments: serde_json::Value,
}

/// 流式工具调用累积结果（SSE `delta.tool_calls` 分片拼接完成后的产物）。
///
/// 后端 SSE 解析器在流消费过程中就地累积：`index` 区分并发工具、
/// `function.arguments` 跨 chunk 追加。流消费完毕（BoxStream 返回 None）
/// 后读取槽位；槽位恒 None = 后端未实现工具流式（不支持），调用方须报错。
#[derive(Debug, Clone, Default)]
pub struct StreamToolCallOutcome {
    pub tool_calls: Vec<ToolCallResult>,
    /// provider 最终帧 usage（多数 provider 需 stream_options.include_usage
    /// 才下发；缺失为 None——不得伪装成 0）
    pub usage: Option<TokenUsage>,
    /// 用量明细（缓存命中 / 思考 token / 服务端工具计数）
    pub usage_details: UsageDetails,
    /// 服务端工具进度事件（`server_tool_event` 原样累积；供消费方展示检索进度）
    pub server_tool_events: Vec<serde_json::Value>,
    /// 停止原因（"length" = 输出达 max_tokens 上限被截断）
    pub finish_reason: Option<String>,
    /// 累积的 CoT（thinking 流式帧拼接；多轮工具回传用）
    pub reasoning_content: Option<String>,
    /// 末帧下发的服务端工具调用（web tools；原样回传用）
    pub server_tool_calls: Option<serde_json::Value>,
    /// 正文引用（末帧 annotations）
    pub annotations: Vec<UrlCitation>,
    /// 会话标题（末帧 `delta.title`）
    pub title: Option<String>,
}

/// Rate-limit information reported by the backend (parsed from response headers).
#[derive(Debug, Clone, Default)]
pub struct RateLimitInfo {
    pub remaining_requests: Option<u64>,
    pub remaining_tokens: Option<u64>,
    pub reset_seconds: Option<u64>,
}

/// 消息内容：纯文本或 OpenAI 兼容多部分（文本 + 图像）。
/// `Text` 序列化为字符串（与既有请求逐字节一致）；`Parts` 序列化为 content 数组。
#[derive(Debug, Serialize)]
#[serde(untagged)]
pub enum MessageContent<'a> {
    Text(&'a str),
    Parts(Vec<ContentPart<'a>>),
}

/// OpenAI 兼容 content part（`type` 标签区分）
#[derive(Debug, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ContentPart<'a> {
    Text { text: &'a str },
    ImageUrl { image_url: ImageUrlPart<'a> },
}

/// `image_url` part：data URL（`data:{mime};base64,{b64}`）或 http(s) URL
#[derive(Debug, Serialize)]
pub struct ImageUrlPart<'a> {
    pub url: std::borrow::Cow<'a, str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub detail: Option<&'a str>,
}

/// 图像字节 → data URL（base64）
pub(crate) fn image_data_url(mime: &str, data: &[u8]) -> String {
    use base64::Engine as _;
    format!(
        "data:{};base64,{}",
        mime,
        base64::engine::general_purpose::STANDARD.encode(data)
    )
}

/// 按图像构造用户消息 content：无图像 → 纯文本（逐字节兼容）；有图像 → content 数组
pub(crate) fn build_user_content<'a>(
    prompt: &'a str,
    images: &'a [ImageContent],
) -> MessageContent<'a> {
    if images.is_empty() {
        return MessageContent::Text(prompt);
    }
    let mut parts = vec![ContentPart::Text { text: prompt }];
    for img in images {
        let url = match &img.url {
            Some(url) => std::borrow::Cow::Borrowed(url.as_str()),
            None => std::borrow::Cow::Owned(image_data_url(&img.mime, &img.data)),
        };
        parts.push(ContentPart::ImageUrl {
            image_url: ImageUrlPart {
                url,
                detail: img.detail.as_deref(),
            },
        });
    }
    MessageContent::Parts(parts)
}

/// Common error type for all backends.
#[derive(Debug, thiserror::Error)]
pub enum BackendError {
    #[error("HTTP transport error: {0}")]
    Transport(String),
    #[error("Request timeout after {0}s")]
    Timeout(u64),
    #[error("Provider returned status {status}: {body}")]
    ProviderStatus { status: u16, body: String },
    #[error("Failed to parse response: {0}")]
    Parse(String),
    #[error("Configuration error: {0}")]
    Config(String),
    #[error("Authentication error: {0}")]
    Auth(String),
    #[error("Rate limit exceeded; reset in {0}s")]
    RateLimit(u64),
    /// 上游已受理请求但生成失败（HTTP 200 携带顶层 `error`，或流内 `error` 帧）。
    /// 瞬态——可重试；`complete` 返回的此错误 MUST 保留上游 message 原文。
    #[error("Upstream generation failed: {0}")]
    Upstream(String),
    /// 内容安全拒绝（`finish_reason=content_filter` / 流内 `delta.refusal`）。
    /// 不可重试：同一内容重发必然再被拒。
    #[error("Content refused by provider: {0}")]
    Refused(String),
    /// 流式生成正常结束但从未产出任何非空 content（finish_reason 随错误携带，
    /// `length` = 思考耗尽 max_tokens 预算，其余 = 模型未输出正文）。
    #[error("Generation produced no content (finish_reason={0})")]
    NoContent(String),
}

/// 从 OpenAI 兼容的 usage 字段构造 TokenUsage。
/// prompt_tokens / completion_tokens 任一缺失时返回 None——不把缺失字段伪装成 0。
pub(crate) fn map_usage(
    prompt_tokens: Option<u64>,
    completion_tokens: Option<u64>,
) -> Option<TokenUsage> {
    match (prompt_tokens, completion_tokens) {
        (Some(input_tokens), Some(output_tokens)) => Some(TokenUsage {
            input_tokens,
            output_tokens,
        }),
        _ => None,
    }
}

/// Provider-specific HTTP backend.
#[async_trait]
pub trait LlmBackend: Send + Sync {
    /// Provider name (matches `LlmProvider::as_str()`).
    fn provider_name(&self) -> &'static str;

    /// Send a completion request to the provider.
    async fn complete(&self, req: CompletionRequest) -> Result<CompletionResponse, BackendError>;

    /// Stream a completion response chunk-by-chunk.
    ///
    /// 默认实现：调用 `complete` 后单 chunk 发完整文本（非流式后端零改动）。
    /// 支持 SSE 的后端（如 DeepSeek `stream: true`）应覆写为真流式。
    /// 每个 `Ok(String)` 为一个增量文本 chunk；流结束时正常结束。
    fn complete_stream(
        &self,
        req: CompletionRequest,
    ) -> futures_util::stream::BoxStream<'_, Result<String, BackendError>> {
        self.complete_stream_meta(req).0
    }

    /// `complete_stream` 的 finish_reason 槽位变体：返回文本流 + 消费完毕后可读的
    /// provider 停止原因槽位（"length" = 输出达 max_tokens 上限被截断）。默认实现
    /// 转发 `complete_stream` 且槽位恒 None（非流式/未接线后端）；SSE 后端覆写为
    /// 真实槽位（见 `spawn_sse_parser_with_finish`）。
    #[allow(clippy::type_complexity)]
    fn complete_stream_meta(
        &self,
        req: CompletionRequest,
    ) -> (
        futures_util::stream::BoxStream<'_, Result<String, BackendError>>,
        std::sync::Arc<std::sync::Mutex<Option<String>>>,
    ) {
        let slot = std::sync::Arc::new(std::sync::Mutex::new(None));
        let stream = {
            let backend = self;
            let stream_fut = async move {
                match backend.complete(req).await {
                    Ok(resp) => {
                        let text = resp.text.unwrap_or_default();
                        if text.is_empty() {
                            futures_util::stream::empty().boxed()
                        } else {
                            futures_util::stream::once(async move { Ok(text) }).boxed()
                        }
                    }
                    Err(e) => futures_util::stream::once(async move { Err(e) }).boxed(),
                }
            };
            futures_util::stream::once(stream_fut).flatten().boxed()
        };
        (stream, slot)
    }

    /// 流式 + 工具调用变体：文本 delta 逐 chunk 下发（与 `complete_stream_meta`
    /// 同形态），SSE 解析层把 `delta.tool_calls` 分片就地累积，流结束后写
    /// `outcome_slot`（[`StreamToolCallOutcome`]：完整 tool_calls + usage +
    /// finish_reason）。默认实现退化为纯文本流且槽位恒 None——后端覆写为
    /// 共享 `spawn_sse_tools_parser` 时槽位才会被填充。
    #[allow(clippy::type_complexity)]
    fn complete_stream_tools_meta(
        &self,
        req: CompletionRequest,
    ) -> (
        futures_util::stream::BoxStream<'_, Result<String, BackendError>>,
        std::sync::Arc<std::sync::Mutex<Option<StreamToolCallOutcome>>>,
    ) {
        let (stream, _finish_slot) = self.complete_stream_meta(req);
        (stream, std::sync::Arc::new(std::sync::Mutex::new(None)))
    }

    /// Probe with a tiny request to verify connectivity (e.g. on startup).
    /// 默认 top_p=1.0；kimi 会覆盖为 0.95（其 API 仅接受 0.95，否则 verify 误报 400）。
    async fn verify(&self) -> Result<(), BackendError> {
        self.verify_model(self.default_model()).await
    }

    /// 指定模型探测（默认档 Flash 由 `LlmService::verify` 传入；模型相关约束由各 backend 覆写）。
    async fn verify_model(&self, model: &str) -> Result<(), BackendError> {
        // Default: send a 1-token "ping" request.
        let req = CompletionRequest {
            model: model.to_string(),
            system: None,
            prompt: "ping".to_string(),
            tools: vec![],
            history: vec![],
            temperature: 0.0,
            max_tokens: 1,
            top_p: 1.0,
            frequency_penalty: 0.0,
            presence_penalty: 0.0,
            images: vec![],
            reasoning_effort: None,
            response_format: None,
            thinking: None,
            service_tier: None,
            reasoning_split: None,
            safety_check: None,
            history_rich: vec![],
            web_tools: Default::default(),
            title: false,
            user_tag: None,
            reminder: None,
            response_schema: None,
            strict_tools: false,
            prefix_completion: false,
        };
        self.complete(req).await.map(|_| ())
    }

    /// FIM（Fill In the Middle，beta）：补全 `prompt` 与 `suffix` 之间的内容。
    /// 默认不支持；仅 DeepSeek backend 覆写（`{base}/beta/completions`）。
    async fn fim(
        &self,
        _prompt: &str,
        _suffix: Option<&str>,
        _max_tokens: u64,
    ) -> Result<String, BackendError> {
        Err(BackendError::Config(
            "FIM completion is not supported by this backend".to_string(),
        ))
    }

    /// Default model name to use for verify() and as a fallback.
    fn default_model(&self) -> &str;
}

/// Build the appropriate backend for the given provider + config.
///
/// `protocol` 只对 DeepSeek 生效（上游同时提供 Chat Completions / Anthropic Messages /
/// Responses 三种等价接入面）；其它 provider 恒走 Chat Completions。
// 构造面参数集：provider 装配需要的能力单一入口；新增 provider 形参不改变调用约定。
#[allow(clippy::too_many_arguments)]
pub fn build_backend(
    provider: LlmProvider,
    api_key: String,
    base_url: Option<String>,
    default_model: String,
    #[allow(dead_code)] flash_model: String,
    timeout_seconds: u64,
    protocol: crate::types::LlmProtocol,
    provider_params: serde_json::Value,
) -> Result<Box<dyn LlmBackend>, BackendError> {
    use crate::types::LlmProtocol;
    let backend: Box<dyn LlmBackend> = match provider {
        LlmProvider::DeepSeek => match protocol {
            LlmProtocol::ChatCompletions => Box::new(deepseek::DeepSeekBackend::new(
                api_key,
                base_url,
                default_model,
                flash_model,
                timeout_seconds,
            )?),
            LlmProtocol::AnthropicMessages => {
                Box::new(deepseek_anthropic::DeepSeekAnthropicBackend::new(
                    api_key,
                    base_url,
                    default_model,
                    timeout_seconds,
                )?)
            }
            LlmProtocol::Responses => Box::new(deepseek_responses::DeepSeekResponsesBackend::new(
                api_key,
                base_url,
                default_model,
                timeout_seconds,
            )?),
        },
        LlmProvider::Kimi => Box::new(kimi::KimiBackend::new(
            api_key,
            base_url,
            default_model,
            flash_model,
            timeout_seconds,
        )?),
        LlmProvider::MiniMax => Box::new(minimax::MiniMaxBackend::new(
            api_key,
            base_url,
            default_model,
            flash_model,
            timeout_seconds,
        )?),
        LlmProvider::Glm => Box::new(glm::GlmBackend::new(
            api_key,
            base_url,
            default_model,
            flash_model,
            timeout_seconds,
        )?),
        LlmProvider::Bailian => Box::new(bailian::BailianBackend::new(
            api_key,
            base_url,
            default_model,
            flash_model,
            timeout_seconds,
            provider_params,
        )?),
    };
    Ok(backend)
}

#[cfg(test)]
mod provider_dispatch_tests {
    use super::*;
    use crate::types::LlmProtocol;

    #[test]
    fn build_backend_dispatches_bailian() {
        let backend = build_backend(
            LlmProvider::Bailian,
            "k".to_string(),
            None,
            "qwen4-max".to_string(),
            "qwen3.8-flash".to_string(),
            30,
            LlmProtocol::ChatCompletions,
            serde_json::json!({}),
        )
        .expect("bailian backend");
        assert_eq!(backend.provider_name(), "bailian");
        assert_eq!(backend.default_model(), "qwen4-max");
    }
}

#[cfg(test)]
mod usage_tests {
    use super::map_usage;

    #[test]
    fn test_map_usage_both_present() {
        let u = map_usage(Some(100), Some(50)).unwrap();
        assert_eq!(u.input_tokens, 100);
        assert_eq!(u.output_tokens, 50);
    }

    #[test]
    fn test_map_usage_missing_field_degrades_to_none() {
        assert!(map_usage(None, Some(50)).is_none());
        assert!(map_usage(Some(100), None).is_none());
        assert!(map_usage(None, None).is_none());
    }
}

#[cfg(test)]
mod image_tests {
    use super::*;

    #[test]
    fn empty_images_serialize_as_plain_string() {
        let c = build_user_content("hello", &[]);
        let json = serde_json::to_string(&c).unwrap();
        assert_eq!(json, r#""hello""#);
    }

    #[test]
    fn images_serialize_as_content_array_with_data_url() {
        let img = ImageContent {
            mime: "image/png".to_string(),
            data: vec![1u8, 2, 3],
            url: None,
            detail: None,
        };
        let imgs = [img];
        let c = build_user_content("describe", &imgs);
        let json: serde_json::Value = serde_json::to_value(&c).unwrap();
        let arr = json.as_array().unwrap();
        assert_eq!(arr.len(), 2);
        assert_eq!(arr[0]["type"], "text");
        assert_eq!(arr[0]["text"], "describe");
        assert_eq!(arr[1]["type"], "image_url");
        let url = arr[1]["image_url"]["url"].as_str().unwrap();
        assert_eq!(url, "data:image/png;base64,AQID");
    }

    #[test]
    fn data_url_encoding_matches_base64() {
        let url = image_data_url("image/jpeg", b"\xff\xd8");
        assert_eq!(url, "data:image/jpeg;base64,/9g=");
    }
}
