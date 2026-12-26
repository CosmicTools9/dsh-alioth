//! 阿里云百炼（Bailian / DashScope / Model Studio）provider backend。
//!
//! 接入面 = 百炼**按量计费**的 OpenAI 兼容端点（模型调用默认按量计费）：
//! - Chat completions: `POST {base_url}/chat/completions`（base 已含 `/v1`，故不追加）
//! - 默认端点：`https://dashscope.aliyuncs.com/compatible-mode/v1`（北京）；新加坡/
//!   法兰克福/香港为 `https://{WorkspaceId}.{region}.maas.aliyuncs.com/compatible-mode/v1`，
//!   专属部署同样经 `base_url` + `model` 覆盖（不另建 provider）。
//! - Bearer token 认证；工具 schema 与 OpenAI 同形（`type: "function"`）。
//! - `max_tokens` 已废弃（2026-05-30 生效）⇒ 请求体恒发 `max_completion_tokens`；
//!   该值口径 = **思维链 + 回答总长**，故 qwen 家族按 `thinking_budget` 计划分配
//!   （正文预留 + 思考预算，见 [`plan_token_budget`]），避免思维链吃光正文（空回复）。
//! - `thinking_budget` 与 `reasoning_effort` **互斥**（官方：qwen4-max / qwen3.8 系列同时设置即报错）
//!   ⇒ 本 backend **恒不发** `reasoning_effort`：qwen 家族由 `thinking_budget` 控档（预算区间决定档位），
//!   百炼托管的第三方家族合法集互不一致（glm-5.3 / kimi-k3 阿里云直供无 medium/xhigh；
//!   deepseek-v4-pro 只列 high/max；月之暗面直供 kimi-k3 仅 max）——发任何固定值都可能 400。
//! - 思考开关 = 顶层布尔 `enable_thinking`（非 OpenAI 标准参数，HTTP 直连放 body 顶层）。
//! - `reasoning_effort`: **不发送**。官方档位集合按模型族分叉且互不兼容（见上）；
//!   显式档位一律经 `thinking_budget`（qwen 家族）或走上游默认（其它家族）。
//! - `tool_choice` 仅 `auto`/`none`（Qwen 系列不支持 `required`）。
//! - `stream_options.include_usage` 仅流式请求可带（非流式传会报错）。
//! - 错误响应形如 `{"error":{"code","message"}}`（OpenAI 兼容形）。
//! - Streaming via SSE（`stream: true`，复用共享 SSE 解析器）。
//!
//! 依据：官方文档 `model-studio/qwen-api-via-openai-chat-completions`。

// Specs: openspec/specs/llm-bailian-integration/spec.md, openspec/specs/llm-provider-params/spec.md
use async_trait::async_trait;
use futures_util::StreamExt;
use reqwest::header::{HeaderMap, AUTHORIZATION, CONTENT_TYPE};
use serde::{Deserialize, Serialize};

use super::{
    BackendError, CompletionRequest, CompletionResponse, LlmBackend, ToolCallResult, UsageDetails,
};

const DEFAULT_BASE_URL: &str = "https://dashscope.aliyuncs.com/compatible-mode/v1";
const DEFAULT_MODEL: &str = "qwen4-max";
const DEFAULT_FLASH_MODEL: &str = "qwen3.8-flash";

/// 总长安全上限：qwen3.5+/3.7/3.8/4 家族最大输出均为 128k（qwen4-max 非思考 131072；
/// 思考档 262144 未开放——统一上限避免按模型维护表）。见官方「文本生成模型」表。
const MAX_COMPLETION_TOKENS_CEILING: u64 = 131_072;

/// 思考预算下限 = 官方 low 档上界（1–4096 → low）。取它保证 `thinking_budget` 为正且成档。
const MIN_THINKING_BUDGET: u64 = 4_096;

/// qwen 家族（`thinking_budget` 语义与互斥条款已核验的模型族）——其它家族不代管预算。
fn is_qwen_family(model: &str) -> bool {
    model.to_ascii_lowercase().starts_with("qwen")
}

/// 档位 → 思考预算目标。官方只给出 low/medium/xhigh 的换算（qwen3.8 系列
/// low=4096 / medium=16384 / xhigh=262144）；High 与高两档取「high」区间内的保守值，
/// 避免 262144 预算顶穿 131072 总长上限。
fn thinking_budget_target(effort: Option<&crate::types::ReasoningEffort>) -> u64 {
    use crate::types::ReasoningEffort::{High, Low, Max, Medium, Minimal, XHigh};
    match effort {
        Some(Minimal) | Some(Low) => 4_096,
        Some(Medium) | None => 16_384,
        Some(High) => 32_768,
        Some(XHigh) | Some(Max) => 65_536,
    }
}

/// `enable_thinking` 的家族合法集（官方文档，2026-11 快照）。
///
/// - `qwen4-max` **不在**适用清单（其思考由 `thinking_budget`/档位决定）⇒ 不发送；
/// - GLM 系列（尤其 glm-5.3）始终思考且**仅支持 true**，传 false 即 400 ⇒ 只发 true；
/// - 清单内家族（Qwen3.x / Qwen3-VL / DeepSeek-V4.x 阿里云直供 / Kimi-K2.5-2.7 / kimi-k3）
///   支持布尔两值。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ThinkingSwitch {
    Both,
    OnlyTrue,
    Unsupported,
}

fn thinking_switch(model: &str) -> ThinkingSwitch {
    let m = model.to_ascii_lowercase();
    if m.starts_with("qwen4") {
        return ThinkingSwitch::Unsupported;
    }
    if m.starts_with("glm") || m.starts_with("zhipu/glm") {
        return ThinkingSwitch::OnlyTrue;
    }
    if m.starts_with("qwen3") || m.starts_with("deepseek-") || m.starts_with("kimi-k") {
        return ThinkingSwitch::Both;
    }
    ThinkingSwitch::Unsupported
}

/// token 预算计划：`(max_completion_tokens, thinking_budget)`。
///
/// 关键不变量：`max_completion_tokens` 是**思维链 + 回答**总长（官方口径），而上游思考预算
/// 默认可达 131072（qwen4-max）——不做预算控制时思维链会吃光正文（空回复）。
/// 故 qwen 家族且思考未关闭时：正文预留 `text_room`，预算 `min(目标, 上限 - 正文预留)`，
/// 总长 = 两者之和；同时 `build_body` MUST 抑制 `reasoning_effort`（官方互斥）。
///
/// 上游硬约束（活体实测 400：`max_completion_tokens [32] must be greater than thinking_budget
/// [16384]`）⇒ `text_room` MUST ≥ 1，使 `total` **严格大于** `budget`；单测
/// `budget_plan_keeps_total_strictly_above_budget` 锁定该不变量。
fn plan_token_budget(
    model: &str,
    effort: Option<&crate::types::ReasoningEffort>,
    max_tokens: u64,
    thinking_enabled: bool,
    budget_override: Option<u64>,
) -> (u64, Option<u64>) {
    if !thinking_enabled || !is_qwen_family(model) {
        return (max_tokens.clamp(1, MAX_COMPLETION_TOKENS_CEILING), None);
    }
    let text_room = max_tokens.clamp(1, MAX_COMPLETION_TOKENS_CEILING - MIN_THINKING_BUDGET);
    let target = budget_override.unwrap_or_else(|| thinking_budget_target(effort));
    let budget = target.min(MAX_COMPLETION_TOKENS_CEILING - text_room);
    (text_room + budget, Some(budget))
}

/// 百炼请求体（OpenAI-compatible；`max_tokens` 已废弃，长度恒走 `max_completion_tokens`）。
#[derive(Debug, Serialize)]
#[allow(dead_code)]
struct BailianRequest<'a> {
    model: &'a str,
    messages: Vec<BailianMessage<'a>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    tools: Option<Vec<BailianTool<'a>>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    tool_choice: Option<&'a str>,
    temperature: f64,
    /// 现行长度字段（含思维链 + 回答）；`max_tokens` 已废弃不再发送。
    max_completion_tokens: u64,
    top_p: f64,
    #[serde(skip_serializing_if = "Option::is_none")]
    frequency_penalty: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    presence_penalty: Option<f64>,
    /// 思考预算（思维链上限）；与 `reasoning_effort` **互斥**（官方：同时设置即报错）。
    #[serde(skip_serializing_if = "Option::is_none")]
    thinking_budget: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    response_format: Option<BailianResponseFormat<'a>>,
    /// 思考开关（顶层布尔；None = 不发送，走模型默认）。
    #[serde(skip_serializing_if = "Option::is_none")]
    enable_thinking: Option<bool>,
    /// 仅 `stream: true` 时发送（非流式传 `stream_options` 上游报错）。
    #[serde(skip_serializing_if = "Option::is_none")]
    stream_options: Option<BailianStreamOptions>,
    #[serde(default)]
    stream: bool,
}

#[derive(Debug, Serialize)]
#[allow(dead_code)]
struct BailianStreamOptions {
    include_usage: bool,
}

#[derive(Debug, Serialize)]
#[allow(dead_code)]
struct BailianMessage<'a> {
    role: &'a str,
    content: super::MessageContent<'a>,
}

#[derive(Debug, Serialize)]
#[allow(dead_code)]
struct BailianTool<'a> {
    #[serde(rename = "type")]
    tool_type: &'a str,
    function: BailianFunction<'a>,
}

#[derive(Debug, Serialize)]
#[allow(dead_code)]
struct BailianFunction<'a> {
    name: &'a str,
    description: &'a str,
    parameters: &'a serde_json::Value,
}

#[derive(Debug, Serialize)]
#[allow(dead_code)]
struct BailianResponseFormat<'a> {
    #[serde(rename = "type")]
    format_type: &'a str,
}

#[derive(Debug, Deserialize)]
#[allow(dead_code)]
struct BailianResponse {
    choices: Vec<BailianChoice>,
    #[serde(default)]
    usage: Option<BailianUsage>,
}

#[derive(Debug, Deserialize)]
#[allow(dead_code)]
struct BailianChoice {
    message: BailianAssistantMessage,
    #[serde(default)]
    finish_reason: Option<String>,
}

#[derive(Debug, Deserialize)]
#[allow(dead_code)]
struct BailianAssistantMessage {
    content: Option<String>,
    /// 思考模式下上游单独下发思维链（非工具轮可丢弃，工具轮须回传）。
    #[serde(default)]
    reasoning_content: Option<String>,
    #[serde(default)]
    tool_calls: Option<Vec<BailianToolCall>>,
}

#[derive(Debug, Deserialize)]
#[allow(dead_code)]
struct BailianToolCall {
    #[serde(default)]
    id: String,
    function: BailianFunctionCall,
}

#[derive(Debug, Deserialize)]
#[allow(dead_code)]
struct BailianFunctionCall {
    name: String,
    arguments: String,
}

#[derive(Debug, Deserialize)]
#[allow(dead_code)]
struct BailianUsage {
    #[serde(default)]
    prompt_tokens: Option<u64>,
    #[serde(default)]
    completion_tokens: Option<u64>,
    #[serde(default)]
    prompt_tokens_details: Option<BailianPromptTokensDetails>,
    #[serde(default)]
    completion_tokens_details: Option<BailianCompletionTokensDetails>,
}

#[derive(Debug, Deserialize)]
#[allow(dead_code)]
struct BailianPromptTokensDetails {
    #[serde(default)]
    cached_tokens: Option<u64>,
}

#[derive(Debug, Deserialize)]
#[allow(dead_code)]
struct BailianCompletionTokensDetails {
    #[serde(default)]
    reasoning_tokens: Option<u64>,
}

/// 百炼错误响应体：`{"error": {"code": "...", "message": "..."}}`。
#[derive(Debug, Deserialize)]
#[allow(dead_code)]
struct BailianErrorBody {
    error: Option<BailianErrorDetail>,
}

#[derive(Debug, Deserialize)]
#[allow(dead_code)]
struct BailianErrorDetail {
    #[serde(default)]
    code: String,
    #[serde(default)]
    message: String,
}

pub struct BailianBackend {
    client: reqwest::Client,
    base_url: String,
    api_key: String,
    default_model: String,
    #[allow(dead_code)]
    flash_model: String,
    timeout_seconds: u64,
    /// provider 专属参数（settings.provider_params 原样）；本 backend 只识别
    /// `thinking_budget`（qwen 家族预算覆盖，仍受总长上限与 >budget 不变量约束）。
    provider_params: serde_json::Value,
}

impl BailianBackend {
    pub fn new(
        api_key: String,
        base_url: Option<String>,
        default_model: String,
        flash_model: String,
        timeout_seconds: u64,
        provider_params: serde_json::Value,
    ) -> Result<Self, BackendError> {
        if api_key.is_empty() {
            return Err(BackendError::Auth("Bailian API key is empty".to_string()));
        }
        Ok(Self {
            client: reqwest::Client::builder()
                .timeout(std::time::Duration::from_secs(timeout_seconds))
                .connect_timeout(std::time::Duration::from_secs(15))
                .build()
                .map_err(|e| BackendError::Config(e.to_string()))?,
            base_url: base_url.unwrap_or_else(|| DEFAULT_BASE_URL.to_string()),
            api_key,
            default_model,
            flash_model,
            timeout_seconds,
            provider_params,
        })
    }

    /// 百炼端点：`{base}/chat/completions`（base 已含 `/v1`，不再追加）
    fn endpoint(&self) -> String {
        format!("{}/chat/completions", self.base_url.trim_end_matches('/'))
    }

    fn build_headers(&self) -> HeaderMap {
        let mut h = HeaderMap::new();
        h.insert(CONTENT_TYPE, "application/json".parse().unwrap());
        h.insert(
            AUTHORIZATION,
            format!("Bearer {}", self.api_key).parse().unwrap(),
        );
        h.insert("User-Agent", "AliothStudio/0.1 (bailian)".parse().unwrap());
        h
    }

    fn build_body<'a>(&'a self, req: &'a CompletionRequest, stream: bool) -> BailianRequest<'a> {
        let mut messages = Vec::new();
        if let Some(sys) = &req.system {
            if !sys.is_empty() {
                messages.push(BailianMessage {
                    role: "system",
                    content: super::MessageContent::Text(sys.as_str()),
                });
            }
        }
        for (role, content) in &req.history {
            messages.push(BailianMessage {
                role: role.as_str(),
                content: super::MessageContent::Text(content.as_str()),
            });
        }
        messages.push(BailianMessage {
            role: "user",
            content: super::build_user_content(req.prompt.as_str(), &req.images),
        });

        let tools: Option<Vec<BailianTool>> = if req.tools.is_empty() {
            None
        } else {
            Some(
                req.tools
                    .iter()
                    .map(|t| BailianTool {
                        tool_type: "function",
                        function: BailianFunction {
                            name: t.name.as_str(),
                            description: t.description.as_str(),
                            parameters: &t.parameters,
                        },
                    })
                    .collect(),
            )
        };

        let response_format: Option<BailianResponseFormat> = req
            .response_format
            .as_deref()
            .map(|t| BailianResponseFormat { format_type: t });

        // thinking 配置 → 顶层布尔，但仅在该模型家族的合法集内发送（否则 400）：
        // qwen4-max 不适用该字段；GLM 仅接受 true；清单外家族一律不发送。
        let enable_thinking = match (req.thinking.as_deref(), thinking_switch(req.model.as_str())) {
            (Some("enabled"), ThinkingSwitch::Both | ThinkingSwitch::OnlyTrue) => Some(true),
            (Some("disabled"), ThinkingSwitch::Both) => Some(false),
            _ => None,
        };
        // 预算是否分配 = 思考是否**确实被关闭**（只有成功发出 enable_thinking=false 才算）。
        // 不支持关闭的家族（qwen4-max / GLM / 未列）收到 disabled 时 enable_thinking=None，
        // 仍按预算计划约束思考——否则默认预算(131072)会吃穿正文。
        let thinking_enabled = enable_thinking != Some(false);
        // provider 专属参数（settings.provider_params）：仅识别 thinking_budget；
        // 其余键忽略（不同 provider 的参数表不共享）。
        // 已识别键的非法形态 MUST 可见（warn）后回退自动预算；未识别键才静默忽略。
        let budget_override = match self.provider_params.get("thinking_budget") {
            None => None,
            Some(v) => match v.as_u64() {
                Some(n) if n > 0 => Some(n),
                _ => {
                    log::warn!(
                        "bailian provider_params.thinking_budget 非法（需正整数，实际 {v}）——已忽略并回退自动预算"
                    );
                    None
                }
            },
        };
        let (max_completion_tokens, thinking_budget) = plan_token_budget(
            req.model.as_str(),
            req.reasoning_effort.as_ref(),
            req.max_tokens,
            thinking_enabled,
            budget_override,
        );
        BailianRequest {
            model: req.model.as_str(),
            messages,
            tools,
            // Qwen 系列不支持 required，有工具时固定 auto。
            tool_choice: if req.tools.is_empty() {
                None
            } else {
                Some("auto")
            },
            temperature: req.temperature,
            max_completion_tokens,
            top_p: req.top_p,
            frequency_penalty: if req.frequency_penalty == 0.0 {
                None
            } else {
                Some(req.frequency_penalty)
            },
            presence_penalty: if req.presence_penalty == 0.0 {
                None
            } else {
                Some(req.presence_penalty)
            },
            thinking_budget,
            response_format,
            enable_thinking,
            stream_options: if stream {
                Some(BailianStreamOptions {
                    include_usage: true,
                })
            } else {
                None
            },
            stream,
        }
    }

    fn parse_error(status: u16, body: &str) -> BackendError {
        if let Ok(parsed) = serde_json::from_str::<BailianErrorBody>(body) {
            if let Some(detail) = parsed.error {
                return match status {
                    401 | 403 => BackendError::Auth(detail.message),
                    429 => BackendError::RateLimit(60),
                    _ => BackendError::ProviderStatus {
                        status,
                        body: detail.message,
                    },
                };
            }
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
}

#[async_trait]
impl LlmBackend for BailianBackend {
    fn provider_name(&self) -> &'static str {
        "bailian"
    }

    fn default_model(&self) -> &str {
        &self.default_model
    }

    async fn complete(&self, req: CompletionRequest) -> Result<CompletionResponse, BackendError> {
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
            let body = response.text().await.unwrap_or_default();
            return Err(Self::parse_error(status, &body));
        }

        let raw: serde_json::Value = response
            .json()
            .await
            .map_err(|e| BackendError::Parse(format!("response body: {}", e)))?;

        let parsed: BailianResponse = serde_json::from_value(raw.clone())
            .map_err(|e| BackendError::Parse(format!("bailian envelope: {}", e)))?;

        let choice = parsed
            .choices
            .first()
            .ok_or_else(|| BackendError::Parse("no choices in response".to_string()))?;

        let text = choice.message.content.clone().unwrap_or_default();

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

        let (usage, usage_details) = match parsed.usage.as_ref() {
            Some(u) => (
                super::map_usage(u.prompt_tokens, u.completion_tokens),
                UsageDetails {
                    cached_input_tokens: u
                        .prompt_tokens_details
                        .as_ref()
                        .and_then(|d| d.cached_tokens),
                    reasoning_tokens: u
                        .completion_tokens_details
                        .as_ref()
                        .and_then(|d| d.reasoning_tokens),
                    server_tool_use: None,
                },
            ),
            None => (None, UsageDetails::default()),
        };

        Ok(CompletionResponse {
            text: if text.is_empty() { None } else { Some(text) },
            tool_calls,
            usage,
            usage_details,
            finish_reason: choice.finish_reason.clone(),
            raw,
            reasoning_content: choice.message.reasoning_content.clone(),
            server_tool_calls: None,
            annotations: vec![],
            title: None,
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
        let url = self.endpoint();
        let headers = self.build_headers();
        let timeout = self.timeout_seconds;
        let finish_slot = std::sync::Arc::new(std::sync::Mutex::new(None));
        let slot_task = finish_slot.clone();

        let stream = futures_util::stream::once(async move {
            // 与 complete() 同一 build_body（字段面不漂移）。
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

    fn backend() -> BailianBackend {
        BailianBackend::new(
            "k".to_string(),
            None,
            DEFAULT_MODEL.to_string(),
            DEFAULT_FLASH_MODEL.to_string(),
            30,
            serde_json::json!({}),
        )
        .expect("backend")
    }

    fn request(
        thinking: Option<&str>,
        effort: Option<crate::types::ReasoningEffort>,
    ) -> CompletionRequest {
        CompletionRequest {
            model: DEFAULT_MODEL.to_string(),
            system: Some("sys".to_string()),
            history: vec![("user".into(), "hi".to_string())],
            prompt: "ping".to_string(),
            images: vec![],
            tools: vec![],
            temperature: 0.7,
            max_tokens: 16384,
            top_p: 1.0,
            frequency_penalty: 0.0,
            presence_penalty: 0.0,
            reasoning_effort: effort,
            response_format: None,
            thinking: thinking.map(|s| s.to_string()),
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
    fn endpoint_uses_compatible_mode_v1_chat_completions() {
        assert_eq!(
            backend().endpoint(),
            "https://dashscope.aliyuncs.com/compatible-mode/v1/chat/completions"
        );
    }

    #[test]
    fn endpoint_respects_base_url_override_and_strips_trailing_slash() {
        let b = BailianBackend::new(
            "k".to_string(),
            Some("https://ws-1.ap-southeast-1.maas.aliyuncs.com/compatible-mode/v1/".to_string()),
            DEFAULT_MODEL.to_string(),
            DEFAULT_FLASH_MODEL.to_string(),
            30,
            serde_json::json!({}),
        )
        .expect("backend");
        assert_eq!(
            b.endpoint(),
            "https://ws-1.ap-southeast-1.maas.aliyuncs.com/compatible-mode/v1/chat/completions"
        );
    }

    #[test]
    fn empty_api_key_rejected() {
        let err = match BailianBackend::new(
            String::new(),
            None,
            DEFAULT_MODEL.to_string(),
            DEFAULT_FLASH_MODEL.to_string(),
            30,
            serde_json::json!({}),
        ) {
            Err(e) => e,
            Ok(_) => panic!("empty api key must be rejected"),
        };
        assert!(matches!(err, BackendError::Auth(_)));
    }

    #[test]
    fn request_body_uses_max_completion_tokens_not_max_tokens() {
        use crate::types::ReasoningEffort;
        let b = backend();
        let req = request(None, Some(ReasoningEffort::High));
        let json = serde_json::to_value(b.build_body(&req, false)).expect("serialize");
        // 正文预留 16384 + 思考预算 32768（High 目标）
        assert_eq!(json["max_completion_tokens"], 16384 + 32768);
        assert_eq!(json["thinking_budget"], 32768);
        assert!(
            json.get("max_tokens").is_none(),
            "max_tokens 已废弃，MUST NOT 发送"
        );
        assert!(
            json.get("reasoning_effort").is_none(),
            "预算模式 MUST NOT 同时发 reasoning_effort（官方互斥）"
        );
        assert_eq!(json["messages"].as_array().map(Vec::len), Some(3));
        // 空 optional 不序列化
        assert!(json.get("tools").is_none());
        assert!(json.get("tool_choice").is_none());
        assert!(json.get("enable_thinking").is_none());
        assert!(json.get("frequency_penalty").is_none());
        assert_eq!(json["stream"], false);
    }

    #[test]
    fn body_never_emits_reasoning_effort() {
        use crate::types::ReasoningEffort::*;
        let b = backend();
        // 百炼托管的模型家族合法档位集合互不兼容（glm-5.3/kimi-k3 无 medium/xhigh；
        // 月之暗面 kimi-k3 仅 max）⇒ 任何模型、任何档位都 MUST NOT 出现该字段。
        let variants = [Minimal, Low, Medium, High, XHigh, Max];
        for model in [
            "qwen4-max",
            "qwen3.8-flash",
            "deepseek-v4-pro",
            "glm-5.3",
            "kimi-k3",
        ] {
            for effort in variants.clone() {
                let mut req = request(None, Some(effort.clone()));
                req.model = model.to_string();
                for thinking in [None, Some("enabled"), Some("disabled")] {
                    req.thinking = thinking.map(str::to_string);
                    let json = serde_json::to_value(b.build_body(&req, false)).expect("serialize");
                    assert!(
                        json.get("reasoning_effort").is_none(),
                        "model={model} effort={effort:?} thinking={thinking:?}: MUST NOT 发 reasoning_effort"
                    );
                }
            }
        }
    }

    #[test]
    fn non_qwen_model_omits_effort_and_budget() {
        use crate::types::ReasoningEffort;
        let b = backend();
        let mut req = request(None, Some(ReasoningEffort::High));
        req.model = "deepseek-v4-pro".to_string();
        let json = serde_json::to_value(b.build_body(&req, false)).expect("serialize");
        assert!(json.get("reasoning_effort").is_none());
        assert!(json.get("thinking_budget").is_none());
        assert_eq!(json["max_completion_tokens"], 16384);
    }

    #[test]
    fn qwen_default_reserves_thinking_budget_out_of_total() {
        use crate::types::ReasoningEffort;
        let b = backend();
        let req = request(None, Some(ReasoningEffort::Medium));
        let json = serde_json::to_value(b.build_body(&req, false)).expect("serialize");
        assert_eq!(json["thinking_budget"], 16384);
        assert_eq!(json["max_completion_tokens"], 32768);
        assert!(json.get("enable_thinking").is_none());
        assert!(json.get("reasoning_effort").is_none());
    }

    #[test]
    fn thinking_disabled_sends_no_budget_and_no_effort() {
        use crate::types::ReasoningEffort;
        let b = backend();
        let mut req = request(Some("disabled"), Some(ReasoningEffort::High));
        req.model = "qwen3.8-flash".to_string();
        let json = serde_json::to_value(b.build_body(&req, false)).expect("serialize");
        assert_eq!(json["enable_thinking"], false);
        assert!(json.get("thinking_budget").is_none());
        assert!(json.get("reasoning_effort").is_none());
        assert_eq!(json["max_completion_tokens"], 16384);
    }

    #[test]
    fn provider_params_thinking_budget_overrides_plan() {
        use crate::types::ReasoningEffort;
        let make = |pp: serde_json::Value| {
            BailianBackend::new(
                "k".to_string(),
                None,
                DEFAULT_MODEL.to_string(),
                DEFAULT_FLASH_MODEL.to_string(),
                30,
                pp,
            )
            .expect("backend")
        };

        // 覆盖值生效，且总长 = text_room + budget（仍严格大于 budget）
        let b = make(serde_json::json!({"thinking_budget": 8192}));
        let req = request(None, Some(ReasoningEffort::Medium));
        let json = serde_json::to_value(b.build_body(&req, false)).expect("serialize");
        assert_eq!(json["thinking_budget"], 8192);
        assert_eq!(json["max_completion_tokens"], 16384 + 8192);

        // 超大覆盖被 131072 上限夹取
        let b = make(serde_json::json!({"thinking_budget": 500000}));
        let json = serde_json::to_value(b.build_body(&req, false)).expect("serialize");
        assert_eq!(json["thinking_budget"], 131072 - 16384);
        assert_eq!(json["max_completion_tokens"], 131072);

        // 非 qwen 家族忽略该键（不代管预算）
        let b = make(serde_json::json!({"thinking_budget": 8192}));
        let mut req2 = request(None, Some(ReasoningEffort::Medium));
        req2.model = "deepseek-v4-pro".to_string();
        let json = serde_json::to_value(b.build_body(&req2, false)).expect("serialize");
        assert!(json.get("thinking_budget").is_none());

        // 已识别键的非法形态：回退自动预算（不静默生效、也不 panic）
        let b = make(serde_json::json!({"thinking_budget": "8192"}));
        let json = serde_json::to_value(b.build_body(&req, false)).expect("serialize");
        assert_eq!(json["thinking_budget"], 16384);

        // 未识别键不改变任何请求字段
        let b = make(serde_json::json!({"unknown_key": true}));
        let json = serde_json::to_value(b.build_body(&req, false)).expect("serialize");
        assert_eq!(json["thinking_budget"], 16384);
    }

    #[test]
    fn thinking_disabled_on_undisableable_family_keeps_budget() {
        use crate::types::ReasoningEffort;
        let b = backend();
        // qwen4-max：enable_thinking 不适用 ⇒ disabled 无法关闭思考，MUST 仍按预算计划限思考
        let mut req = request(Some("disabled"), Some(ReasoningEffort::Medium));
        req.model = "qwen4-max".to_string();
        let json = serde_json::to_value(b.build_body(&req, false)).expect("serialize");
        assert!(json.get("enable_thinking").is_none());
        assert_eq!(json["thinking_budget"], 16384);
        assert_eq!(json["max_completion_tokens"], 32768);

        // glm-5.3：非 qwen 家族 ⇒ 不代管预算（disable 也不发 false）
        req.model = "glm-5.3".to_string();
        let json = serde_json::to_value(b.build_body(&req, false)).expect("serialize");
        assert!(json.get("enable_thinking").is_none());
        assert!(json.get("thinking_budget").is_none());
        assert_eq!(json["max_completion_tokens"], 16384);
    }

    #[test]
    fn budget_targets_by_effort() {
        use crate::types::ReasoningEffort::*;
        assert_eq!(thinking_budget_target(Some(&Minimal)), 4096);
        assert_eq!(thinking_budget_target(Some(&Low)), 4096);
        assert_eq!(thinking_budget_target(Some(&Medium)), 16384);
        assert_eq!(thinking_budget_target(Some(&High)), 32768);
        assert_eq!(thinking_budget_target(Some(&XHigh)), 65536);
        assert_eq!(thinking_budget_target(Some(&Max)), 65536);
        assert_eq!(thinking_budget_target(None), 16384);
    }

    #[test]
    fn huge_text_request_keeps_minimum_thinking_budget() {
        use crate::types::ReasoningEffort;
        let b = backend();
        let mut req = request(None, Some(ReasoningEffort::XHigh));
        req.max_tokens = 200_000;
        let json = serde_json::to_value(b.build_body(&req, false)).expect("serialize");
        assert_eq!(json["max_completion_tokens"], 131_072);
        assert_eq!(json["thinking_budget"], 4096);
    }

    #[test]
    fn budget_plan_keeps_total_strictly_above_budget() {
        use crate::types::ReasoningEffort::*;
        // 上游 400 判据（活体实测）：max_completion_tokens MUST 严格大于 thinking_budget。
        let efforts = [None, Some(&Minimal), Some(&Medium), Some(&High), Some(&Max)];
        for max_tokens in [1u64, 512, 4096, 16_384, 126_976, 200_000, u64::MAX] {
            for effort in efforts {
                let (total, budget) =
                    plan_token_budget("qwen4-max", effort, max_tokens, true, None);
                let budget = budget.expect("qwen 家族思考开启必须产出预算");
                assert!(
                    total > budget,
                    "max_tokens={max_tokens} effort={effort:?}: total({total}) MUST > budget({budget})"
                );
                assert!(budget >= MIN_THINKING_BUDGET);
                assert!(total <= MAX_COMPLETION_TOKENS_CEILING);
            }
        }
    }

    #[test]
    fn xhigh_budget_capped_within_ceiling() {
        use crate::types::ReasoningEffort;
        let b = backend();
        let req = request(None, Some(ReasoningEffort::XHigh));
        let json = serde_json::to_value(b.build_body(&req, false)).expect("serialize");
        assert_eq!(json["thinking_budget"], 65536);
        assert_eq!(json["max_completion_tokens"], 65536 + 16384);
    }

    #[test]
    fn thinking_maps_to_enable_thinking_boolean() {
        let b = backend();
        // 清单内家族（qwen3.8-flash）：布尔两值都发送
        let mut req = request(Some("enabled"), None);
        req.model = "qwen3.8-flash".to_string();
        let json = serde_json::to_value(b.build_body(&req, false)).expect("serialize");
        assert_eq!(json["enable_thinking"], true);

        req.thinking = Some("disabled".to_string());
        let json = serde_json::to_value(b.build_body(&req, false)).expect("serialize");
        assert_eq!(json["enable_thinking"], false);

        // 非本 provider 取值（MiniMax adaptive）丢弃，走上游默认
        req.thinking = Some("adaptive".to_string());
        let json = serde_json::to_value(b.build_body(&req, false)).expect("serialize");
        assert!(json.get("enable_thinking").is_none());
    }

    #[test]
    fn thinking_switch_matrix_by_family() {
        assert_eq!(thinking_switch("qwen4-max"), ThinkingSwitch::Unsupported);
        assert_eq!(thinking_switch("qwen3.8-flash"), ThinkingSwitch::Both);
        assert_eq!(thinking_switch("qwen3-vl-plus"), ThinkingSwitch::Both);
        assert_eq!(thinking_switch("glm-5.3"), ThinkingSwitch::OnlyTrue);
        assert_eq!(thinking_switch("ZHIPU/GLM-5.3"), ThinkingSwitch::OnlyTrue);
        assert_eq!(thinking_switch("deepseek-v4-pro"), ThinkingSwitch::Both);
        assert_eq!(thinking_switch("kimi-k3"), ThinkingSwitch::Both);
        assert_eq!(
            thinking_switch("mystery-model"),
            ThinkingSwitch::Unsupported
        );
    }

    #[test]
    fn thinking_switch_never_sends_illegal_values() {
        let b = backend();
        // qwen4-max：不在 enable_thinking 适用清单 ⇒ enabled/disabled 都不发
        for mode in ["enabled", "disabled"] {
            let req = request(Some(mode), None);
            let json = serde_json::to_value(b.build_body(&req, false)).expect("serialize");
            assert!(
                json.get("enable_thinking").is_none(),
                "qwen4-max + {mode} MUST NOT 发 enable_thinking"
            );
        }
        // glm-5.3：仅支持 true；disabled 必须不发（发 false 即 400）
        let mut req = request(Some("enabled"), None);
        req.model = "glm-5.3".to_string();
        let json = serde_json::to_value(b.build_body(&req, false)).expect("serialize");
        assert_eq!(json["enable_thinking"], true);

        req.thinking = Some("disabled".to_string());
        let json = serde_json::to_value(b.build_body(&req, false)).expect("serialize");
        assert!(
            json.get("enable_thinking").is_none(),
            "glm-5.3 + disabled MUST NOT 发 false"
        );
    }

    #[test]
    fn stream_options_only_on_streaming_requests() {
        let b = backend();
        let req = request(None, None);

        let json = serde_json::to_value(b.build_body(&req, false)).expect("serialize");
        assert!(
            json.get("stream_options").is_none(),
            "非流式 MUST NOT 传 stream_options"
        );

        let json = serde_json::to_value(b.build_body(&req, true)).expect("serialize");
        assert_eq!(json["stream"], true);
        assert_eq!(json["stream_options"]["include_usage"], true);
    }

    #[test]
    fn tool_choice_is_auto_never_required() {
        let b = backend();
        let mut req = request(None, None);
        req.tools = vec![crate::types::ToolDefinition {
            name: "search_web".to_string(),
            description: "search".to_string(),
            parameters: serde_json::json!({"type": "object", "properties": {}}),
        }];
        let json = serde_json::to_value(b.build_body(&req, false)).expect("serialize");
        assert_eq!(json["tools"][0]["type"], "function");
        assert_eq!(json["tool_choice"], "auto");
    }

    #[test]
    fn parse_error_maps_auth_rate_limit_and_status() {
        let auth = BailianBackend::parse_error(
            401,
            r#"{"error":{"code":"InvalidApiKey","message":"Invalid API-key"}}"#,
        );
        assert!(matches!(auth, BackendError::Auth(msg) if msg.contains("Invalid API-key")));

        let limited = BailianBackend::parse_error(
            429,
            r#"{"error":{"code":"Throttling","message":"rate limited"}}"#,
        );
        assert!(matches!(limited, BackendError::RateLimit(_)));

        let bad = BailianBackend::parse_error(
            400,
            r#"{"error":{"code":"InvalidParameter","message":"bad max_tokens"}}"#,
        );
        assert!(matches!(
            bad,
            BackendError::ProviderStatus { status: 400, .. }
        ));
    }

    #[test]
    fn response_parses_text_usage_and_reasoning() {
        let raw = serde_json::json!({
            "choices": [{
                "message": {"content": "pong", "reasoning_content": "think"},
                "finish_reason": "stop"
            }],
            "usage": {
                "prompt_tokens": 10,
                "completion_tokens": 5,
                "prompt_tokens_details": {"cached_tokens": 4},
                "completion_tokens_details": {"reasoning_tokens": 2}
            }
        });
        let parsed: BailianResponse = serde_json::from_value(raw).expect("envelope");
        let choice = parsed.choices.first().expect("choice");
        assert_eq!(choice.message.content.as_deref(), Some("pong"));
        assert_eq!(choice.message.reasoning_content.as_deref(), Some("think"));
        let u = parsed.usage.as_ref().expect("usage");
        let usage = super::super::map_usage(u.prompt_tokens, u.completion_tokens).expect("usage");
        assert_eq!((usage.input_tokens, usage.output_tokens), (10, 5));
        assert_eq!(
            u.prompt_tokens_details
                .as_ref()
                .and_then(|d| d.cached_tokens),
            Some(4)
        );
        assert_eq!(
            u.completion_tokens_details
                .as_ref()
                .and_then(|d| d.reasoning_tokens),
            Some(2)
        );
    }
}
