//! MiniMax provider backend.
//!
//! MiniMax M-series models are accessed at `https://api.minimax.cn/v1/chat/completions`
//! with OpenAI-compatible request/response schema. Provider-specific quirks
//! (platform.minimaxi.com/docs/guides/text-models-matrix, 2026-12-23 核实):
//! - `Authorization: Bearer <key>` (same as OpenAI)
//! - Models return `reasoning_content` in assistant message when reasoning is
//!   enabled (similar to DeepSeek).
//! - `tool_choice: "auto"` is the default.
//! - 现代模型（M3/M3.1/M4）用 `max_completion_tokens` 且要求 >= 1024；M2.x 用 `max_tokens`。
//! - M4 / M3.1-Flash 思考仅支持 `adaptive`（`disabled` 返回 2013）且支持 `reasoning_effort`
//!   low/medium/high/xhigh/max；M3 可 adaptive/disabled 且不支持深度调节。
//! - 官方系列 `temperature`/`top_p` 固定（不支持调参）⇒ 不发送；`service_tier` 仅 M3 支持。
//! - `response_format` accepts `{"type": "json_object"}` since 2026.

use async_trait::async_trait;
use futures_util::StreamExt;
use reqwest::header::{HeaderMap, AUTHORIZATION, CONTENT_TYPE};
use serde::{Deserialize, Serialize};

use super::{BackendError, CompletionRequest, CompletionResponse, LlmBackend, ToolCallResult};

const DEFAULT_BASE_URL: &str = "https://api.minimax.cn";
const DEFAULT_MODEL: &str = "MiniMax-M4";
const DEFAULT_FLASH_MODEL: &str = "MiniMax-M3.1-Flash";

/// 现代模型（M3/M3.1/M4）使用 `max_completion_tokens`；legacy M2.x 使用 `max_tokens`。
fn uses_max_completion_tokens(model: &str) -> bool {
    model.contains("MiniMax-M3") || model.contains("MiniMax-M4")
}

/// 仅 `adaptive` thinking 合法的模型（M4 / M3.1-Flash / Internal；`disabled` 会上游 2013）。
fn adaptive_only_thinking(model: &str) -> bool {
    model.contains("MiniMax-M4")
        || model.contains("MiniMax-M3.1")
        || model.contains("MiniMax-Internal")
}

/// 可调 `reasoning_effort` 的模型（M4 / M3.1-Flash；M3 不支持深度调节）。
fn supports_reasoning_effort(model: &str) -> bool {
    model.contains("MiniMax-M4") || model.contains("MiniMax-M3.1-Flash")
}

/// `service_tier` 仅 MiniMax-M3（非 M3.1 / M4）支持。
fn supports_service_tier(model: &str) -> bool {
    model.contains("MiniMax-M3") && !model.contains("MiniMax-M3.1")
}

#[derive(Debug, Serialize)]
#[allow(dead_code)]
struct MiniMaxRequest<'a> {
    model: &'a str,
    messages: Vec<MiniMaxMessage<'a>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    tools: Option<Vec<MiniMaxTool<'a>>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    tool_choice: Option<&'a str>,
    /// 官方系列固定 1（不支持调参）⇒ 不发送
    #[serde(skip_serializing_if = "Option::is_none")]
    temperature: Option<f64>,
    /// 现代模型（M3/M3.1/M4）使用 max_completion_tokens
    #[serde(skip_serializing_if = "Option::is_none")]
    max_completion_tokens: Option<u64>,
    /// legacy 模型（M2.x）使用 max_tokens
    #[serde(skip_serializing_if = "Option::is_none")]
    max_tokens: Option<u64>,
    /// 官方系列固定 0.95（不支持调参）⇒ 不发送
    #[serde(skip_serializing_if = "Option::is_none")]
    top_p: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    response_format: Option<MiniMaxResponseFormat<'a>>,
    /// thinking 控制：M4/M3.1-Flash 仅 adaptive；M3 adaptive/disabled；M2.x 不发送。
    #[serde(skip_serializing_if = "Option::is_none")]
    thinking: Option<MiniMaxThinking<'a>>,
    /// 请求准入服务层级 standard/priority（默认 standard）
    #[serde(skip_serializing_if = "Option::is_none")]
    service_tier: Option<&'a str>,
    /// 输出拆分开关：thinking 内容拆分到 reasoning_content / reasoning_details
    #[serde(skip_serializing_if = "Option::is_none")]
    reasoning_split: Option<bool>,
    /// 思考深度（仅 MiniMax-M3.1-Flash 生效；M3/M2.x 不发送）
    #[serde(skip_serializing_if = "Option::is_none")]
    reasoning_effort: Option<&'a str>,
    #[serde(default)]
    stream: bool,
}

#[derive(Debug, Serialize)]
#[allow(dead_code)]
struct MiniMaxThinking<'a> {
    #[serde(rename = "type")]
    thinking_type: &'a str,
}

#[derive(Debug, Serialize)]
#[allow(dead_code)]
struct MiniMaxMessage<'a> {
    role: &'a str,
    content: super::MessageContent<'a>,
}

#[derive(Debug, Serialize)]
#[allow(dead_code)]
struct MiniMaxTool<'a> {
    #[serde(rename = "type")]
    tool_type: &'static str,
    function: MiniMaxFunction<'a>,
}

#[derive(Debug, Serialize)]
#[allow(dead_code)]
struct MiniMaxFunction<'a> {
    name: &'a str,
    description: &'a str,
    parameters: &'a serde_json::Value,
}

#[derive(Debug, Serialize)]
#[allow(dead_code)]
struct MiniMaxResponseFormat<'a> {
    #[serde(rename = "type")]
    format_type: &'a str,
}

#[derive(Debug, Deserialize)]
#[allow(dead_code)]
struct MiniMaxResponse {
    id: Option<String>,
    model: Option<String>,
    choices: Vec<MiniMaxChoice>,
    usage: Option<MiniMaxUsage>,
    /// MiniMax-specific base_resp envelope (used for error reporting).
    base_resp: Option<MiniMaxBaseResp>,
}

#[derive(Debug, Deserialize)]
#[allow(dead_code)]
struct MiniMaxBaseResp {
    status_code: Option<i32>,
    status_msg: Option<String>,
}

#[derive(Debug, Deserialize)]
#[allow(dead_code)]
struct MiniMaxChoice {
    index: u32,
    message: MiniMaxAssistantMessage,
    finish_reason: Option<String>,
}

#[derive(Debug, Deserialize)]
#[allow(dead_code)]
struct MiniMaxAssistantMessage {
    role: String,
    content: Option<String>,
    /// MiniMax exposes reasoning trace for thinking-capable models (M3, M1).
    reasoning_content: Option<String>,
    tool_calls: Option<Vec<MiniMaxToolCall>>,
}

#[derive(Debug, Deserialize)]
#[allow(dead_code)]
struct MiniMaxToolCall {
    id: String,
    #[serde(rename = "type")]
    call_type: String,
    function: MiniMaxFunctionCall,
}

#[derive(Debug, Deserialize)]
#[allow(dead_code)]
struct MiniMaxFunctionCall {
    name: String,
    arguments: String,
}

#[derive(Debug, Deserialize)]
#[allow(dead_code)]
struct MiniMaxUsage {
    prompt_tokens: Option<u64>,
    completion_tokens: Option<u64>,
    total_tokens: Option<u64>,
}

/// MiniMax error response body (envelope-style).
#[derive(Debug, Deserialize)]
#[allow(dead_code)]
struct MiniMaxErrorBody {
    base_resp: Option<MiniMaxBaseResp>,
    error: Option<MiniMaxErrorDetail>,
    message: Option<String>,
}

#[derive(Debug, Deserialize)]
#[allow(dead_code)]
struct MiniMaxErrorDetail {
    message: String,
    #[serde(rename = "type")]
    err_type: Option<String>,
    code: Option<String>,
}

pub struct MiniMaxBackend {
    client: reqwest::Client,
    base_url: String,
    api_key: String,
    default_model: String,
    #[allow(dead_code)]
    flash_model: String,
    timeout_seconds: u64,
}

impl MiniMaxBackend {
    pub fn new(
        api_key: String,
        base_url: Option<String>,
        default_model: String,
        flash_model: String,
        timeout_seconds: u64,
    ) -> Result<Self, BackendError> {
        if api_key.is_empty() {
            return Err(BackendError::Auth("MiniMax API key is empty".to_string()));
        }
        Ok(Self {
            client: reqwest::Client::builder()
                .timeout(std::time::Duration::from_secs(timeout_seconds))
                // 防御性优化：同 deepseek/kimi——reqwest .timeout() 已是总请求超时，
                // connect_timeout 仅额外限制 TCP 连接建立等待上限，非根因修复。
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

    fn endpoint(&self) -> String {
        format!(
            "{}/v1/chat/completions",
            self.base_url.trim_end_matches('/')
        )
    }

    fn build_headers(&self) -> HeaderMap {
        let mut h = HeaderMap::new();
        h.insert(CONTENT_TYPE, "application/json".parse().unwrap());
        h.insert(
            AUTHORIZATION,
            format!("Bearer {}", self.api_key).parse().unwrap(),
        );
        h.insert("User-Agent", "AliothStudio/0.1 (minimax)".parse().unwrap());
        h
    }

    fn build_body<'a>(&'a self, req: &'a CompletionRequest, stream: bool) -> MiniMaxRequest<'a> {
        let mut messages = Vec::new();
        if let Some(sys) = &req.system {
            if !sys.is_empty() {
                messages.push(MiniMaxMessage {
                    role: "system",
                    content: super::MessageContent::Text(sys.as_str()),
                });
            }
        }
        for (role, content) in &req.history {
            messages.push(MiniMaxMessage {
                role: role.as_str(),
                content: super::MessageContent::Text(content.as_str()),
            });
        }
        messages.push(MiniMaxMessage {
            role: "user",
            content: super::build_user_content(req.prompt.as_str(), &req.images),
        });

        let tools: Option<Vec<MiniMaxTool>> = if req.tools.is_empty() {
            None
        } else {
            Some(
                req.tools
                    .iter()
                    .map(|t| MiniMaxTool {
                        tool_type: "function",
                        function: MiniMaxFunction {
                            name: t.name.as_str(),
                            description: t.description.as_str(),
                            parameters: &t.parameters,
                        },
                    })
                    .collect(),
            )
        };

        let response_format: Option<MiniMaxResponseFormat> = req
            .response_format
            .as_deref()
            .map(|t| MiniMaxResponseFormat { format_type: t });
        // Model capability branching: M3/M3.1/M4 use max_completion_tokens, legacy uses max_tokens.
        let uses_max_completion = uses_max_completion_tokens(&req.model);

        // reasoning_effort 仅 M4 / M3.1-Flash 生效（官方档位 low/medium/high/xhigh/max）。
        let reasoning_effort: Option<&'static str> = if supports_reasoning_effort(&req.model) {
            match req.reasoning_effort.as_ref() {
                Some(crate::types::ReasoningEffort::Minimal)
                | Some(crate::types::ReasoningEffort::Low) => Some("low"),
                Some(crate::types::ReasoningEffort::Medium) => Some("medium"),
                Some(crate::types::ReasoningEffort::High) => Some("high"),
                Some(crate::types::ReasoningEffort::XHigh) => Some("xhigh"),
                Some(crate::types::ReasoningEffort::Max) => Some("max"),
                None => None,
            }
        } else {
            None
        };

        // thinking：M4/M3.1-Flash 仅 adaptive；M3 可 adaptive/disabled；M2.x 不可配。
        let thinking: Option<MiniMaxThinking> = if adaptive_only_thinking(&req.model) {
            req.thinking
                .as_deref()
                .filter(|t| *t == "adaptive")
                .map(|t| MiniMaxThinking { thinking_type: t })
        } else if uses_max_completion {
            req.thinking
                .as_deref()
                .filter(|t| *t == "adaptive" || *t == "disabled")
                .map(|t| MiniMaxThinking { thinking_type: t })
        } else {
            None
        };

        MiniMaxRequest {
            model: req.model.as_str(),
            messages,
            tools,
            tool_choice: if req.tools.is_empty() {
                None
            } else {
                Some("auto")
            },
            temperature: None,
            max_completion_tokens: if uses_max_completion {
                Some(req.max_tokens)
            } else {
                None
            },
            max_tokens: if uses_max_completion {
                None
            } else {
                Some(req.max_tokens)
            },
            top_p: None,
            response_format,
            thinking,
            service_tier: req.service_tier.as_deref().filter(|t| {
                supports_service_tier(&req.model) && (*t == "standard" || *t == "priority")
            }),
            reasoning_split: req.reasoning_split,
            reasoning_effort,
            stream,
        }
    }

    fn parse_error(status: u16, body: &str) -> BackendError {
        if let Ok(parsed) = serde_json::from_str::<MiniMaxErrorBody>(body) {
            let msg = parsed
                .error
                .as_ref()
                .map(|e| e.message.clone())
                .or(parsed.message.clone())
                .or(parsed.base_resp.as_ref().and_then(|b| b.status_msg.clone()))
                .unwrap_or_else(|| body.to_string());

            // MiniMax uses base_resp.status_code for non-HTTP errors.
            if let Some(base) = &parsed.base_resp {
                if let Some(code) = base.status_code {
                    if code != 0 {
                        return match code {
                            1004..=1007 => BackendError::Auth(msg),
                            1008 | 1009 => BackendError::RateLimit(60),
                            _ => BackendError::ProviderStatus { status, body: msg },
                        };
                    }
                }
            }

            return match status {
                401 | 403 => BackendError::Auth(msg),
                429 => BackendError::RateLimit(60),
                _ => BackendError::ProviderStatus { status, body: msg },
            };
        }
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

    fn validate_max_tokens(model: &str, max_tokens: u64) -> Result<(), BackendError> {
        if uses_max_completion_tokens(model) && max_tokens < 1024 {
            return Err(BackendError::Config(format!(
                "{model} requires max_completion_tokens >= 1024, got {}",
                max_tokens
            )));
        }
        Ok(())
    }

    /// verify 探针的输出 token 预算：现代模型（M3/M3.1/M4）的 complete() 前置校验要求
    /// max_completion_tokens >= 1024，更小值在任何网络请求发出前即被拒绝；
    /// 该参数是输出上限而非消耗，探针取下限 1024，其余模型维持 1-token 探针。
    fn verify_max_tokens(model: &str) -> u64 {
        if uses_max_completion_tokens(model) {
            1024
        } else {
            1
        }
    }
}

#[async_trait]
impl LlmBackend for MiniMaxBackend {
    fn provider_name(&self) -> &'static str {
        "minimax"
    }

    fn default_model(&self) -> &str {
        &self.default_model
    }

    /// 覆盖 trait 默认 verify：默认 ping 发 max_tokens=1，会被 M3 的
    /// max_completion_tokens >= 1024 前置校验在本地直接拒绝（kimi 同类先例：
    /// 覆盖 verify 修正 top_p）。M3 用 verify_max_tokens 给出的合规预算。
    async fn verify_model(&self, model: &str) -> Result<(), BackendError> {
        let req = CompletionRequest {
            model: model.to_string(),
            system: None,
            prompt: "ping".to_string(),
            tools: vec![],
            history: vec![],
            temperature: 0.0,
            max_tokens: Self::verify_max_tokens(model),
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

    async fn complete(&self, req: CompletionRequest) -> Result<CompletionResponse, BackendError> {
        Self::validate_max_tokens(&req.model, req.max_tokens)?;
        let url = self.endpoint();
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
            let body_text = response.text().await.unwrap_or_default();
            return Err(Self::parse_error(status, &body_text));
        }

        let raw: serde_json::Value = response
            .json()
            .await
            .map_err(|e| BackendError::Parse(format!("response body: {}", e)))?;

        let parsed: MiniMaxResponse = serde_json::from_value(raw.clone())
            .map_err(|e| BackendError::Parse(format!("MiniMax envelope: {}", e)))?;

        // MiniMax sometimes returns 200 OK with a non-zero base_resp.status_code.
        if let Some(base) = &parsed.base_resp {
            if let Some(code) = base.status_code {
                if code != 0 {
                    let msg = base
                        .status_msg
                        .clone()
                        .unwrap_or_else(|| "unknown MiniMax error".to_string());
                    return Err(match code {
                        1004..=1007 => BackendError::Auth(msg),
                        1008 | 1009 => BackendError::RateLimit(60),
                        _ => BackendError::ProviderStatus {
                            status: 200,
                            body: msg,
                        },
                    });
                }
            }
        }

        let choice = parsed
            .choices
            .first()
            .ok_or_else(|| BackendError::Parse("no choices in response".to_string()))?;

        let text = choice.message.content.clone().unwrap_or_default();
        // reasoning_content 不拼入返回 text（与 deepseek.rs 同约定）：混合
        // reasoning + JSON 会破坏直接解析 payload 的调用方（Planning 首试必败、
        // judge 分数扫描）。reasoning 保留在 `raw` 中可观测。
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

        Ok(CompletionResponse {
            text: if text.is_empty() { None } else { Some(text) },
            tool_calls,
            usage,
            finish_reason: choice.finish_reason.clone(),
            raw,
            reasoning_content: None,
            server_tool_calls: None,
            annotations: vec![],
            title: None,
            usage_details: Default::default(),
        })
    }

    /// 真流式（SSE，OpenAI 兼容）：`stream: true` + 共享 SSE 解析。
    fn complete_stream_meta(
        &self,
        req: CompletionRequest,
    ) -> (
        futures_util::stream::BoxStream<'_, Result<String, BackendError>>,
        std::sync::Arc<std::sync::Mutex<Option<String>>>,
    ) {
        let client = self.client.clone();
        let url = self.endpoint();
        let headers = self.build_headers();
        let timeout = self.timeout_seconds;
        let finish_slot = std::sync::Arc::new(std::sync::Mutex::new(None));
        let slot_task = finish_slot.clone();

        let stream = futures_util::stream::once(async move {
            // 与 build_body 同口径（model_override / reasoning_effort / max_completion_tokens 等）。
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

            let rx = super::sse::spawn_sse_parser_with_finish_slot(response, slot_task);
            super::sse::channel_to_stream(rx)
        })
        .flatten()
        .boxed();
        (stream, finish_slot)
    }

    /// 流式 + 工具调用：复用 build_body（与 complete() 同语义）+ stream:true；
    /// delta.tool_calls 分片由共享 spawn_sse_tools_parser 累积进 outcome 槽位。
    #[allow(clippy::type_complexity)]
    fn complete_stream_tools_meta(
        &self,
        req: CompletionRequest,
    ) -> (
        futures_util::stream::BoxStream<'_, Result<String, BackendError>>,
        std::sync::Arc<std::sync::Mutex<Option<super::StreamToolCallOutcome>>>,
    ) {
        let client = self.client.clone();
        let url = self.endpoint();
        let headers = self.build_headers();
        let timeout = self.timeout_seconds;
        let outcome_slot = std::sync::Arc::new(std::sync::Mutex::new(None));
        let slot_task = outcome_slot.clone();

        let stream = futures_util::stream::once(async move {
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

    fn make_backend() -> MiniMaxBackend {
        MiniMaxBackend::new(
            "test-key".to_string(),
            None,
            DEFAULT_MODEL.to_string(),
            DEFAULT_FLASH_MODEL.to_string(),
            30,
        )
        .unwrap()
    }

    fn make_request(model: &str) -> CompletionRequest {
        CompletionRequest {
            model: model.to_string(),
            system: None,
            prompt: "hello".to_string(),
            tools: vec![],
            history: vec![],
            temperature: 1.0,
            max_tokens: 4096,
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
        }
    }

    #[test]
    fn m3_serializes_max_completion_tokens() {
        let backend = make_backend();
        let req = make_request("MiniMax-M3");
        let body = backend.build_body(&req, false);
        let json = serde_json::to_string(&body).unwrap();
        assert!(
            json.contains("max_completion_tokens"),
            "M3 should serialize max_completion_tokens"
        );
        assert!(
            !json.contains("max_tokens"),
            "M3 should NOT serialize max_tokens"
        );
    }

    #[test]
    fn stream_body_uses_request_model_and_max_completion_tokens() {
        let backend = make_backend();
        let mut req = make_request("MiniMax-M3.1-Flash");
        req.reasoning_effort = Some(crate::types::ReasoningEffort::High);
        let json = serde_json::to_value(backend.build_body(&req, true)).unwrap();
        assert_eq!(
            json["model"], "MiniMax-M3.1-Flash",
            "stream MUST honor model_override"
        );
        assert_eq!(json["stream"], true);
        assert!(json.get("max_completion_tokens").is_some());
        assert!(json.get("max_tokens").is_none());
        assert_eq!(json["reasoning_effort"], "high");
    }

    #[test]
    fn m27_serializes_max_tokens() {
        let backend = make_backend();
        let req = make_request("MiniMax-M2.7");
        let body = backend.build_body(&req, false);
        let json = serde_json::to_string(&body).unwrap();
        assert!(
            json.contains("max_tokens"),
            "M2.7 should serialize max_tokens"
        );
        assert!(
            !json.contains("max_completion_tokens"),
            "M2.7 should NOT serialize max_completion_tokens"
        );
    }

    #[test]
    fn m3_rejects_less_than_1024_tokens() {
        let result = MiniMaxBackend::validate_max_tokens("MiniMax-M3", 512);
        assert!(result.is_err(), "M3 with max_tokens=512 should be rejected");
        match result.unwrap_err() {
            BackendError::Config(msg) => {
                assert!(
                    msg.contains("1024"),
                    "Error should mention 1024 minimum, got: {}",
                    msg
                );
            }
            e => panic!("Expected BackendError::Config, got {:?}", e),
        }
    }

    #[test]
    fn m3_accepts_1024_tokens() {
        assert!(MiniMaxBackend::validate_max_tokens("MiniMax-M3", 1024).is_ok());
    }

    #[test]
    fn m3_accepts_over_1024_tokens() {
        assert!(MiniMaxBackend::validate_max_tokens("MiniMax-M3", 8192).is_ok());
    }

    #[test]
    fn m27_ignores_validation() {
        // M2.7 has no minimum requirement
        assert!(MiniMaxBackend::validate_max_tokens("MiniMax-M2.7", 512).is_ok());
    }

    #[test]
    fn verify_budget_passes_m3_min_token_validation() {
        // 回归：trait 默认 verify ping 发 max_tokens=1，现代模型 >= 1024 前置校验
        // 在网络请求前即拒绝，测试连接结构性必败。verify 预算必须过校验。
        for model in [
            "MiniMax-M3",
            "MiniMax-M3.1-Flash",
            "MiniMax-M4",
            "MiniMax-M2.7",
        ] {
            let budget = MiniMaxBackend::verify_max_tokens(model);
            assert!(
                MiniMaxBackend::validate_max_tokens(model, budget).is_ok(),
                "{model} verify budget {budget} must pass validate_max_tokens"
            );
        }
        assert_eq!(
            MiniMaxBackend::verify_max_tokens("MiniMax-M2.7"),
            1,
            "legacy verify stays 1-token probe"
        );
    }

    /// M4 / M3.1-Flash（2026-12 现行旗舰 / Flash 档）：
    /// max_completion_tokens、reasoning_effort 透传、thinking 仅 adaptive（disabled 丢弃）、
    /// 固定采样参数（temperature/top_p）不发送。
    #[test]
    fn m4_and_m31_flash_request_contract() {
        let backend = make_backend();
        for model in ["MiniMax-M4", "MiniMax-M3.1-Flash"] {
            let mut req = make_request(model);
            req.reasoning_effort = Some(crate::types::ReasoningEffort::XHigh);
            req.thinking = Some("disabled".to_string());
            let json = serde_json::to_value(backend.build_body(&req, false)).unwrap();
            assert_eq!(json["model"], model);
            assert!(json.get("max_completion_tokens").is_some(), "{model}");
            assert!(json.get("max_tokens").is_none(), "{model}");
            assert_eq!(json["reasoning_effort"], "xhigh", "{model}");
            assert!(
                json.get("thinking").is_none(),
                "{model}: disabled thinking 会触发上游 2013，MUST 丢弃"
            );
            assert!(json.get("temperature").is_none(), "{model}: 固定值不发送");
            assert!(json.get("top_p").is_none(), "{model}: 固定值不发送");
            assert!(json.get("service_tier").is_none(), "{model}: 不支持");
        }
    }

    /// M3（旧旗舰）thinking 仍可 disabled，service_tier 仍透传。
    #[test]
    fn m3_preserves_disabled_thinking_and_service_tier() {
        let backend = make_backend();
        let mut req = make_request("MiniMax-M3");
        req.thinking = Some("disabled".to_string());
        req.service_tier = Some("priority".to_string());
        let json = serde_json::to_value(backend.build_body(&req, false)).unwrap();
        assert_eq!(json["thinking"]["type"], "disabled");
        assert_eq!(json["service_tier"], "priority");
    }
}
