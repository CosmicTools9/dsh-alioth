//! DeepSeek over the Anthropic Messages protocol (`POST {base}/anthropic/v1/messages`).
//!
//! 与 Chat Completions 接入面**能力等价**（官方文档 2026-11-13）：thinking / 函数工具 /
//! 服务端 web 工具（`deepseek_web_search` / `deepseek_read_url`）/ `safety_check` /
//! `title` / 图像（仅 `deepseek-flash`）。选它 = 选协议形态，不是选能力。
//!
//! 回传语义：assistant 消息的 `content` 数组**必须原样回传**（含 `thinking`、`tool_use`、
//! `server_tool_use`、`web_fetch_tool_result` 的 `signature`）——本实现把该数组存进
//! [`crate::backends::ChatMessage::server_tool_calls`]（协议私有载荷，跨协议切换时不兼容，
//! 见字段文档）。

use async_trait::async_trait;
use futures_util::StreamExt;
use reqwest::header::{HeaderMap, CONTENT_TYPE};
use serde_json::{json, Value};

use super::{BackendError, CompletionRequest, CompletionResponse, LlmBackend, ToolCallResult};

const DEFAULT_BASE_URL: &str = "https://api.deepseek.com";
const SAFETY_LEVELS: [&str; 2] = ["low", "high"];

pub struct DeepSeekAnthropicBackend {
    client: reqwest::Client,
    base_url: String,
    api_key: String,
    default_model: String,
    timeout_seconds: u64,
}

impl DeepSeekAnthropicBackend {
    pub fn new(
        api_key: String,
        base_url: Option<String>,
        default_model: String,
        timeout_seconds: u64,
    ) -> Result<Self, BackendError> {
        if api_key.is_empty() {
            return Err(BackendError::Auth("DeepSeek API key is empty".to_string()));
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
            timeout_seconds,
        })
    }

    /// base 已带 `/anthropic` 时不再重复；否则补 `/anthropic/v1/messages`
    fn endpoint(&self) -> String {
        let base = self.base_url.trim_end_matches('/');
        if base.ends_with("/anthropic") {
            format!("{}/v1/messages", base)
        } else {
            format!("{}/anthropic/v1/messages", base)
        }
    }

    fn build_headers(&self) -> HeaderMap {
        let mut h = HeaderMap::new();
        h.insert(CONTENT_TYPE, "application/json".parse().unwrap());
        // 上游同时接受 `x-api-key` 与 `Authorization: Bearer`
        h.insert("x-api-key", self.api_key.parse().unwrap());
        h.insert("anthropic-version", "2023-06-01".parse().unwrap());
        h.insert(
            "User-Agent",
            "AliothStudio/0.1 (deepseek-anthropic)".parse().unwrap(),
        );
        h
    }

    fn build_body(&self, req: &CompletionRequest, stream: bool) -> Value {
        let mut messages: Vec<Value> = Vec::new();
        if req.history_rich.is_empty() {
            for (role, content) in &req.history {
                messages.push(json!({ "role": role, "content": content }));
            }
        } else {
            for m in &req.history_rich {
                match m.role.as_str() {
                    "assistant" => {
                        // 原样回传（含 thinking / server_tool_use / signature）
                        if let Some(blocks) = &m.server_tool_calls {
                            messages.push(json!({ "role": "assistant", "content": blocks }));
                            continue;
                        }
                        let mut blocks: Vec<Value> = Vec::new();
                        if let Some(reasoning) = &m.reasoning_content {
                            if !reasoning.is_empty() {
                                blocks.push(json!({ "type": "thinking", "thinking": reasoning }));
                            }
                        }
                        if !m.content.is_empty() {
                            blocks.push(json!({ "type": "text", "text": m.content }));
                        }
                        for tc in &m.tool_calls {
                            blocks.push(json!({
                                "type": "tool_use",
                                "id": tc.id,
                                "name": tc.name,
                                "input": tc.arguments,
                            }));
                        }
                        messages.push(json!({ "role": "assistant", "content": blocks }));
                    }
                    "tool" => {
                        messages.push(json!({
                            "role": "user",
                            "content": [{
                                "type": "tool_result",
                                "tool_use_id": m.tool_call_id,
                                "content": m.content,
                            }],
                        }));
                    }
                    role => messages.push(json!({ "role": role, "content": m.content })),
                }
            }
        }

        // 当前用户消息（+ 图像：仅 deepseek-flash 处理；URL 优先，否则 base64）
        if let Some(reminder) = req.reminder.as_deref() {
            // latest_reminder MUST 紧邻其所属 user 消息之前
            messages.push(json!({ "role": "latest_reminder", "content": reminder }));
        }
        let mut user_blocks: Vec<Value> = vec![json!({ "type": "text", "text": req.prompt })];
        for img in &req.images {
            use base64::Engine as _;
            let source = match &img.url {
                Some(url) => json!({"type": "url", "url": url}),
                None => json!({
                    "type": "base64",
                    "media_type": img.mime,
                    "data": base64::engine::general_purpose::STANDARD.encode(&img.data),
                }),
            };
            user_blocks.push(json!({ "type": "image", "source": source }));
        }
        messages.push(json!({ "role": "user", "content": user_blocks }));

        // tools：函数工具（name/input_schema）与 server tools（type+name）
        let mut tools: Vec<Value> = Vec::new();
        for t in &req.tools {
            tools.push(json!({
                "name": t.name,
                "description": t.description,
                "input_schema": t.parameters,
            }));
        }
        if req.web_tools.web_search {
            tools.push(json!({"type": "deepseek_web_search", "name": "deepseek_web_search"}));
        }
        if req.web_tools.read_url {
            tools.push(json!({"type": "deepseek_read_url", "name": "deepseek_read_url"}));
        }

        // thinking：显式优先；函数工具路径（无 CoT 回传通道）默认 disabled（与 Chat 同策略）
        let thinking_type: Option<&'static str> = match req.thinking.as_deref() {
            Some("enabled") => Some("enabled"),
            Some("disabled") => Some("disabled"),
            _ if !req.tools.is_empty() => Some("disabled"),
            _ => None,
        };
        let thinking_enabled = thinking_type != Some("disabled");

        let mut body = json!({
            "model": req.model,
            "max_tokens": req.max_tokens,
            "messages": messages,
            "stream": stream,
        });
        if let Some(sys) = &req.system {
            if !sys.is_empty() {
                body["system"] = json!(sys);
            }
        }
        if !tools.is_empty() {
            body["tools"] = json!(tools);
        }
        if let Some(t) = thinking_type {
            body["thinking"] = json!({"type": t});
        }
        if thinking_enabled {
            if let Some(effort) = req.reasoning_effort.as_ref().and_then(|e| e.as_api_value()) {
                body["output_config"] = json!({"effort": effort});
            }
        } else {
            // thinking 模式 fixed 1.0；非 thinking 才发送 temperature
            body["temperature"] = json!(req.temperature);
        }
        body["top_p"] = json!(req.top_p);
        if let Some(fmt) = &req.response_format {
            body["text"] = json!({"format": {"type": fmt}});
        }
        if let Some(level) = req.safety_check.as_deref().and_then(valid_safety_level) {
            body["safety_check"] = json!({"level": level});
        }
        if req.title {
            body["title"] = json!({"enabled": true});
        }
        if let Some(tag) = req.user_tag.as_deref() {
            // 内容安全归因 / KV 缓存隔离（MUST NOT 含隐私信息）
            body["metadata"] = json!({"user_id": tag}); // id-json-ok：user_tag 为归因标签字符串，非模型 id
        }
        body
    }

    fn parse_error(status: u16, body: &str) -> BackendError {
        let detail = serde_json::from_str::<Value>(body)
            .ok()
            .and_then(|v| {
                v.get("error")
                    .and_then(|e| e.get("message"))
                    .and_then(|m| m.as_str())
                    .map(str::to_string)
            })
            .unwrap_or_else(|| body.to_string());
        match status {
            401 | 403 => BackendError::Auth(detail),
            429 => BackendError::RateLimit(60),
            _ => BackendError::ProviderStatus {
                status,
                body: detail,
            },
        }
    }
}

/// Anthropic 形态不支持 json_schema 输出（上游仅 Chat 的 json_object / text）。
fn ensure_anthropic_capabilities(req: &CompletionRequest) -> Result<(), BackendError> {
    if req.response_schema.is_some() {
        return Err(BackendError::Config(
            "structured json_schema 输出仅 Responses 协议支持（LLM_PROTOCOL=responses）".into(),
        ));
    }
    if req.prefix_completion {
        return Err(BackendError::Config(
            "Chat Prefix Completion 仅 Chat Completions 协议支持".into(),
        ));
    }
    if req.web_tools.builtin_web_search {
        return Err(BackendError::Config(
            "Responses 内建 web_search 仅 responses 协议支持".into(),
        ));
    }
    Ok(())
}

fn valid_safety_level(raw: &str) -> Option<&'static str> {
    let trimmed = raw.trim();
    SAFETY_LEVELS
        .iter()
        .copied()
        .find(|ok| trimmed.eq_ignore_ascii_case(ok))
}

/// 响应内容块 → 规范字段（非流式与流式共用同一 shape）。
#[derive(Debug, Default)]
struct ParsedMessage {
    text: String,
    reasoning: String,
    tool_calls: Vec<ToolCallResult>,
    annotations: Vec<super::UrlCitation>,
    finish_reason: Option<String>,
    provider_blocks: Option<Value>,
    title: Option<String>,
}

fn finish_from_stop_reason(stop: Option<&str>) -> Option<String> {
    match stop {
        Some("end_turn") | Some("stop_sequence") => Some("stop".to_string()),
        Some("max_tokens") => Some("length".to_string()),
        Some("tool_use") => Some("tool_calls".to_string()),
        Some("refusal") => Some("content_filter".to_string()),
        other => other.map(str::to_string),
    }
}

fn parse_message(v: &Value) -> Result<ParsedMessage, BackendError> {
    let stop = v.get("stop_reason").and_then(|s| s.as_str());
    if stop == Some("refusal") {
        let explanation = v
            .get("stop_details")
            .and_then(|d| d.get("explanation"))
            .and_then(|e| e.as_str())
            .unwrap_or("content_filter");
        return Err(BackendError::Refused(explanation.to_string()));
    }
    let mut out = ParsedMessage {
        finish_reason: finish_from_stop_reason(stop),
        provider_blocks: v.get("content").cloned(),
        title: v.get("title").and_then(|t| t.as_str()).map(str::to_string),
        ..Default::default()
    };
    if let Some(blocks) = v.get("content").and_then(|c| c.as_array()) {
        for block in blocks {
            match block.get("type").and_then(|t| t.as_str()) {
                Some("text") => {
                    if let Some(t) = block.get("text").and_then(|t| t.as_str()) {
                        out.text.push_str(t);
                    }
                    if let Some(cites) = block.get("citations").and_then(|c| c.as_array()) {
                        for c in cites {
                            if let Some(url) = c.get("url").and_then(|u| u.as_str()) {
                                out.annotations.push(super::UrlCitation {
                                    url: url.to_string(),
                                    title: c
                                        .get("title")
                                        .and_then(|t| t.as_str())
                                        .unwrap_or(url)
                                        .to_string(),
                                    start_index: 0,
                                    end_index: 0,
                                });
                            }
                        }
                    }
                }
                Some("thinking") => {
                    if let Some(t) = block.get("thinking").and_then(|t| t.as_str()) {
                        out.reasoning.push_str(t);
                    }
                }
                Some("tool_use") => {
                    out.tool_calls.push(ToolCallResult {
                        id: block
                            .get("id")
                            .and_then(|i| i.as_str())
                            .unwrap_or("call_0")
                            .to_string(),
                        name: block
                            .get("name")
                            .and_then(|n| n.as_str())
                            .unwrap_or_default()
                            .to_string(),
                        arguments: block.get("input").cloned().unwrap_or(Value::Null),
                    });
                }
                // server_tool_use / web_search_tool_result / web_fetch_tool_result 等：
                // 无需解释，随 provider_blocks 原样回传
                _ => {}
            }
        }
    }
    Ok(out)
}

fn usage_details_from(v: &Value) -> super::UsageDetails {
    let Some(u) = v.get("usage") else {
        return super::UsageDetails::default();
    };
    super::UsageDetails {
        cached_input_tokens: u.get("cache_read_input_tokens").and_then(|x| x.as_u64()),
        reasoning_tokens: u
            .get("output_tokens_details")
            .and_then(|d| d.get("thinking_tokens"))
            .and_then(|x| x.as_u64()),
        server_tool_use: u.get("server_tool_use").cloned(),
    }
}

fn usage_from(v: &Value) -> Option<super::TokenUsage> {
    let u = v.get("usage")?;
    let input = u.get("input_tokens").and_then(|x| x.as_u64())?;
    // message_delta 的 usage 可能只带 output_tokens；缺失时保留 None 语义
    let output = u.get("output_tokens").and_then(|x| x.as_u64()).unwrap_or(0);
    Some(super::TokenUsage {
        input_tokens: input,
        output_tokens: output,
    })
}

#[async_trait]
impl LlmBackend for DeepSeekAnthropicBackend {
    fn provider_name(&self) -> &'static str {
        "deepseek"
    }

    fn default_model(&self) -> &str {
        &self.default_model
    }

    async fn complete(&self, req: CompletionRequest) -> Result<CompletionResponse, BackendError> {
        super::deepseek::ensure_vision_supported(&req.model, &req.images)?;
        ensure_anthropic_capabilities(&req)?;
        let url = self.endpoint();
        let body = self.build_body(&req, false);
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
        let raw: Value = response
            .json()
            .await
            .map_err(|e| BackendError::Parse(format!("response body: {}", e)))?;
        // 流式才有的失败形态（非流式为顶层 error + status 200 之外的场景）
        if let Some(err) = raw.get("error") {
            let msg = err
                .get("message")
                .and_then(|m| m.as_str())
                .unwrap_or("provider error");
            return Err(BackendError::Upstream(msg.to_string()));
        }
        let parsed = parse_message(&raw)?;
        let usage = usage_from(&raw);
        let usage_details = usage_details_from(&raw);
        Ok(CompletionResponse {
            text: if parsed.text.is_empty() {
                None
            } else {
                Some(parsed.text)
            },
            tool_calls: parsed.tool_calls,
            usage,
            finish_reason: parsed.finish_reason,
            raw,
            reasoning_content: if parsed.reasoning.is_empty() {
                None
            } else {
                Some(parsed.reasoning)
            },
            server_tool_calls: parsed.provider_blocks,
            annotations: parsed.annotations,
            title: parsed.title,
            usage_details,
        })
    }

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
        let slot = std::sync::Arc::new(std::sync::Mutex::new(None));
        let slot_task = slot.clone();
        if let Err(err) = super::deepseek::ensure_vision_supported(&req.model, &req.images)
            .and_then(|_| ensure_anthropic_capabilities(&req))
        {
            return (
                futures_util::stream::once(async move { Err(err) }).boxed(),
                slot,
            );
        }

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
                let body = response.text().await.unwrap_or_default();
                let err = Self::parse_error(status, &body);
                return futures_util::stream::once(async move { Err(err) }).boxed();
            }
            let rx = spawn_anthropic_sse(response, slot_task);
            super::sse::channel_to_stream(rx)
        })
        .flatten()
        .boxed();
        (stream, slot)
    }
}

/// 流式状态：事件名 + 增量累加。
#[derive(Debug, Default)]
struct AnthropicStreamState {
    text: String,
    reasoning: String,
    got_content: bool,
    finish_reason: Option<String>,
    title: Option<String>,
    input_tokens: Option<u64>,
    output_tokens: Option<u64>,
    /// 内容块序号 → 工具调用累积（input_json_delta 拼接）
    tools: std::collections::BTreeMap<u64, ToolAccum>,
    annotations: Vec<super::UrlCitation>,
    /// 是否出现过工具/服务端块（决定是否把 content 作为回传载荷）
    saw_tool_blocks: bool,
    /// 缓存命中的输入 token（message_start usage）
    cached_input_tokens: Option<u64>,
    /// 思考 token（message_delta usage.output_tokens_details.thinking_tokens）
    reasoning_tokens: Option<u64>,
    /// 服务端工具计数（message_delta usage.server_tool_use）
    server_tool_use: Option<Value>,
    /// 服务端工具进度/结果块（原样累积，供消费方展示）
    server_tool_events: Vec<Value>,
}

#[derive(Debug, Clone, Default)]
struct ToolAccum {
    id: String,
    name: String,
    partial_json: String,
}

fn apply_event(
    event: &str,
    data: &Value,
    st: &mut AnthropicStreamState,
) -> Result<Vec<String>, BackendError> {
    let ty = data.get("type").and_then(|t| t.as_str()).unwrap_or(event);
    // 无 `event` 名的 error 帧（等待生成超时后上游直接下发 `{"error":{...}}` 并关连接）
    if data.get("error").is_some() {
        let msg = data
            .get("error")
            .and_then(|e| e.get("message"))
            .and_then(|m| m.as_str())
            .unwrap_or("stream error");
        return Err(BackendError::Upstream(msg.to_string()));
    }
    let mut chunks: Vec<String> = Vec::new();
    match ty {
        "message_start" => {
            if let Some(usage) = data.get("message").and_then(|m| m.get("usage")) {
                if let Some(u) = usage.get("input_tokens").and_then(|v| v.as_u64()) {
                    st.input_tokens = Some(u);
                }
                st.cached_input_tokens = usage
                    .get("cache_read_input_tokens")
                    .and_then(|v| v.as_u64());
            }
        }
        "content_block_start" => {
            let block = data.get("content_block").cloned().unwrap_or(Value::Null);
            match block.get("type").and_then(|t| t.as_str()) {
                Some("tool_use") => {
                    st.saw_tool_blocks = true;
                    let idx = data.get("index").and_then(|i| i.as_u64()).unwrap_or(0);
                    st.tools.insert(
                        idx,
                        ToolAccum {
                            id: block
                                .get("id")
                                .and_then(|i| i.as_str())
                                .unwrap_or_default()
                                .to_string(),
                            name: block
                                .get("name")
                                .and_then(|n| n.as_str())
                                .unwrap_or_default()
                                .to_string(),
                            partial_json: String::new(),
                        },
                    );
                }
                Some("server_tool_use")
                | Some("web_search_tool_result")
                | Some("web_fetch_tool_result") => {
                    st.saw_tool_blocks = true;
                    st.server_tool_events.push(block.clone());
                }
                _ => {}
            }
        }
        "content_block_delta" => {
            let delta = data.get("delta").cloned().unwrap_or(Value::Null);
            match delta.get("type").and_then(|t| t.as_str()) {
                Some("text_delta") => {
                    if let Some(t) = delta.get("text").and_then(|t| t.as_str()) {
                        if !t.is_empty() {
                            st.got_content = true;
                            st.text.push_str(t);
                            chunks.push(t.to_string());
                        }
                    }
                }
                Some("thinking_delta") => {
                    if let Some(t) = delta.get("thinking").and_then(|t| t.as_str()) {
                        st.reasoning.push_str(t);
                    }
                }
                Some("input_json_delta") => {
                    if let Some(p) = delta.get("partial_json").and_then(|p| p.as_str()) {
                        let idx = data.get("index").and_then(|i| i.as_u64()).unwrap_or(0);
                        if let Some(acc) = st.tools.get_mut(&idx) {
                            acc.partial_json.push_str(p);
                        }
                    }
                }
                Some("citations_delta") => {
                    if let Some(c) = delta.get("citation") {
                        if let Some(url) = c.get("url").and_then(|u| u.as_str()) {
                            st.annotations.push(super::UrlCitation {
                                url: url.to_string(),
                                title: c
                                    .get("title")
                                    .and_then(|t| t.as_str())
                                    .unwrap_or(url)
                                    .to_string(),
                                start_index: 0,
                                end_index: 0,
                            });
                        }
                    }
                }
                _ => {}
            }
        }
        "message_delta" => {
            let delta = data.get("delta").cloned().unwrap_or(Value::Null);
            if let Some(stop) = delta.get("stop_reason").and_then(|s| s.as_str()) {
                if stop == "refusal" {
                    return Err(BackendError::Refused(
                        delta
                            .get("stop_details")
                            .and_then(|d| d.get("explanation"))
                            .and_then(|e| e.as_str())
                            .unwrap_or("content_filter")
                            .to_string(),
                    ));
                }
                st.finish_reason = finish_from_stop_reason(Some(stop));
            }
            if let Some(title) = delta.get("title").and_then(|t| t.as_str()) {
                st.title = Some(title.to_string());
            }
            if let Some(usage) = data.get("usage") {
                if let Some(out) = usage.get("output_tokens").and_then(|v| v.as_u64()) {
                    st.output_tokens = Some(out);
                }
                st.reasoning_tokens = usage
                    .get("output_tokens_details")
                    .and_then(|d| d.get("thinking_tokens"))
                    .and_then(|v| v.as_u64())
                    .or(st.reasoning_tokens.take());
                st.server_tool_use = usage
                    .get("server_tool_use")
                    .cloned()
                    .or(st.server_tool_use.take());
            }
        }
        "error" => {
            let msg = data
                .get("error")
                .and_then(|e| e.get("message"))
                .and_then(|m| m.as_str())
                .unwrap_or("stream error");
            return Err(BackendError::Upstream(msg.to_string()));
        }
        _ => {}
    }
    Ok(chunks)
}

fn finalize(st: &AnthropicStreamState) -> super::StreamToolCallOutcome {
    let mut blocks: Vec<Value> = Vec::new();
    if !st.reasoning.is_empty() {
        blocks.push(json!({"type": "thinking", "thinking": st.reasoning}));
    }
    if !st.text.is_empty() {
        blocks.push(json!({"type": "text", "text": st.text}));
    }
    let tool_calls: Vec<ToolCallResult> = st
        .tools
        .values()
        .map(|acc| ToolCallResult {
            id: if acc.id.is_empty() {
                "call_0".to_string()
            } else {
                acc.id.clone()
            },
            name: acc.name.clone(),
            arguments: serde_json::from_str(&acc.partial_json)
                .unwrap_or_else(|_| Value::String(acc.partial_json.clone())),
        })
        .collect();
    for tc in &tool_calls {
        blocks
            .push(json!({"type": "tool_use", "id": tc.id, "name": tc.name, "input": tc.arguments}));
    }
    super::StreamToolCallOutcome {
        tool_calls,
        usage: match (st.input_tokens, st.output_tokens) {
            (Some(i), Some(o)) => Some(super::TokenUsage {
                input_tokens: i,
                output_tokens: o,
            }),
            (Some(i), None) => Some(super::TokenUsage {
                input_tokens: i,
                output_tokens: 0,
            }),
            _ => None,
        },
        finish_reason: st.finish_reason.clone(),
        reasoning_content: if st.reasoning.is_empty() {
            None
        } else {
            Some(st.reasoning.clone())
        },
        server_tool_calls: if st.saw_tool_blocks || !blocks.is_empty() {
            Some(Value::Array(blocks))
        } else {
            None
        },
        annotations: st.annotations.clone(),
        title: st.title.clone(),
        usage_details: super::UsageDetails {
            cached_input_tokens: st.cached_input_tokens,
            reasoning_tokens: st.reasoning_tokens,
            server_tool_use: st.server_tool_use.clone(),
        },
        server_tool_events: st.server_tool_events.clone(),
    }
}

/// Anthropic SSE：`event: x\ndata: {...}`，无 `[DONE]`；`message_stop` 结束。
fn spawn_anthropic_sse(
    response: reqwest::Response,
    slot: std::sync::Arc<std::sync::Mutex<Option<super::StreamToolCallOutcome>>>,
) -> tokio::sync::mpsc::Receiver<Result<String, BackendError>> {
    let (tx, rx) = tokio::sync::mpsc::channel::<Result<String, BackendError>>(64);
    tokio::spawn(async move {
        let mut bytes_stream = response.bytes_stream();
        let mut buf: Vec<u8> = Vec::new();
        let mut st = AnthropicStreamState::default();
        let mut event_name = String::new();
        let mut done = false;
        let mut terminal: Option<BackendError> = None;

        while let Some(chunk) = bytes_stream.next().await {
            let bytes = match chunk {
                Ok(b) => b,
                Err(e) => {
                    terminal = Some(BackendError::Transport(e.to_string()));
                    break;
                }
            };
            buf.extend_from_slice(&bytes);
            while let Some(pos) = buf.iter().position(|&b| b == b'\n') {
                let line: Vec<u8> = buf.drain(..=pos).collect();
                let line = String::from_utf8_lossy(&line);
                let line = line.trim_end_matches(['\r', '\n']);
                if line.is_empty() {
                    continue;
                }
                if let Some(rest) = line.strip_prefix("event:") {
                    event_name = rest.trim().to_string();
                    continue;
                }
                let Some(data) = line.strip_prefix("data:") else {
                    continue;
                };
                let data = data.trim();
                if data.is_empty() {
                    continue;
                }
                let Ok(value) = serde_json::from_str::<Value>(data) else {
                    continue;
                };
                match apply_event(&event_name, &value, &mut st) {
                    Ok(chunks) => {
                        for c in chunks {
                            if tx.send(Ok(c)).await.is_err() {
                                done = true;
                                break;
                            }
                        }
                    }
                    Err(e) => {
                        terminal = Some(e);
                    }
                }
                if done || terminal.is_some() {
                    break;
                }
                if event_name == "message_stop" {
                    done = true;
                    break;
                }
            }
            if done || terminal.is_some() {
                break;
            }
        }

        if let Ok(mut guard) = slot.lock() {
            *guard = Some(finalize(&st));
        }
        if let Some(err) = terminal {
            let _ = tx.send(Err(err)).await;
            return;
        }
        if !st.got_content && st.tools.is_empty() {
            let fr = st
                .finish_reason
                .clone()
                .unwrap_or_else(|| "unknown".to_string());
            let _ = tx.send(Err(BackendError::NoContent(fr))).await;
        }
    });
    rx
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::backends::ToolDefinition;
    use crate::types::ReasoningEffort;

    fn backend() -> DeepSeekAnthropicBackend {
        DeepSeekAnthropicBackend::new(
            "k".to_string(),
            Some("https://api.deepseek.com".to_string()),
            "deepseek-v4-pro".to_string(),
            60,
        )
        .unwrap()
    }

    fn request() -> CompletionRequest {
        CompletionRequest {
            model: "deepseek-flash".to_string(),
            system: Some("sys".to_string()),
            prompt: "hi".to_string(),
            history: vec![],
            tools: vec![],
            temperature: 0.3,
            max_tokens: 100,
            top_p: 1.0,
            frequency_penalty: 0.0,
            presence_penalty: 0.0,
            reasoning_effort: Some(ReasoningEffort::High),
            response_format: None,
            thinking: None,
            service_tier: None,
            reasoning_split: None,
            safety_check: Some("HIGH".to_string()),
            images: vec![],
            history_rich: vec![],
            web_tools: Default::default(),
            title: true,
            user_tag: None,
            reminder: None,
            response_schema: None,
            strict_tools: false,
            prefix_completion: false,
        }
    }

    #[test]
    fn endpoint_avoids_duplicate_anthropic_segment() {
        assert_eq!(
            backend().endpoint(),
            "https://api.deepseek.com/anthropic/v1/messages"
        );
        let b = DeepSeekAnthropicBackend::new(
            "k".into(),
            Some("https://api.deepseek.com/anthropic".into()),
            "m".into(),
            5,
        )
        .unwrap();
        assert_eq!(
            b.endpoint(),
            "https://api.deepseek.com/anthropic/v1/messages"
        );
    }

    #[test]
    fn metadata_reminder_and_image_url_are_forwarded() {
        let mut req = request();
        req.user_tag = Some("user-7".into());
        req.reminder = Some("2026-11-14,Saturday,Singapore,Web,English".into());
        req.images = vec![crate::backends::ImageContent {
            mime: String::new(),
            data: vec![],
            url: Some("https://example.com/a.png".into()),
            detail: None,
        }];
        let body = backend().build_body(&req, false);
        assert_eq!(body["metadata"]["user_id"], "user-7");
        let msgs = body["messages"].as_array().expect("messages");
        let n = msgs.len();
        assert_eq!(msgs[n - 2]["role"], "latest_reminder");
        assert_eq!(msgs[n - 1]["role"], "user");
        assert_eq!(msgs[n - 1]["content"][1]["source"]["type"], "url");
        assert_eq!(
            msgs[n - 1]["content"][1]["source"]["url"],
            "https://example.com/a.png"
        );
    }

    #[test]
    fn json_schema_and_prefix_are_rejected_on_anthropic_protocol() {
        let mut req = request();
        req.response_schema = Some(json!({"type": "json_schema"}));
        assert!(ensure_anthropic_capabilities(&req).is_err());
        let mut req = request();
        req.prefix_completion = true;
        assert!(ensure_anthropic_capabilities(&req).is_err());
    }

    #[test]
    fn usage_details_map_cache_and_thinking() {
        let v = json!({"usage": {
            "input_tokens": 10, "output_tokens": 5,
            "cache_read_input_tokens": 4,
            "output_tokens_details": {"thinking_tokens": 3},
            "server_tool_use": {"tool_search": 1}
        }});
        let d = usage_details_from(&v);
        assert_eq!(d.cached_input_tokens, Some(4));
        assert_eq!(d.reasoning_tokens, Some(3));
        assert_eq!(d.server_tool_use.unwrap()["tool_search"], 1);
    }

    #[test]
    fn stream_records_server_tool_events() {
        let mut st = AnthropicStreamState::default();
        apply_event(
            "content_block_start",
            &json!({"type":"content_block_start","index":1,
                    "content_block":{"type":"server_tool_use","id":"s1","name":"deepseek_web_search"}}),
            &mut st,
        )
        .unwrap();
        apply_event(
            "message_delta",
            &json!({"type":"message_delta","delta":{"stop_reason":"end_turn"},
                    "usage":{"output_tokens":2,"server_tool_use":{"tool_search":1}}}),
            &mut st,
        )
        .unwrap();
        let out = finalize(&st);
        assert_eq!(out.server_tool_events.len(), 1);
        assert_eq!(out.usage_details.server_tool_use.unwrap()["tool_search"], 1);
    }

    #[test]
    fn body_maps_tools_web_tools_title_and_thinking() {
        let mut req = request();
        req.tools = vec![ToolDefinition {
            name: "query".into(),
            description: "d".into(),
            parameters: json!({"type": "object"}),
        }];
        let body = backend().build_body(&req, false);
        assert_eq!(body["model"], "deepseek-flash");
        assert_eq!(body["system"], "sys");
        assert_eq!(body["max_tokens"], 100);
        assert_eq!(body["tools"][0]["name"], "query");
        assert_eq!(body["tools"][0]["input_schema"]["type"], "object");
        assert_eq!(body["title"]["enabled"], true);
        assert_eq!(body["safety_check"]["level"], "high");
        // 函数工具 ⇒ thinking disabled 且不发 output_config / temperature 之外无输出
        assert_eq!(body["thinking"]["type"], "disabled");
        assert_eq!(body["temperature"], 0.3);
        assert!(body.get("output_config").is_none());

        // web tools（无函数工具）⇒ thinking 不强制关闭，effort 走 output_config
        req.tools.clear();
        req.web_tools = crate::backends::WebTools {
            web_search: true,
            read_url: true,
            builtin_web_search: false,
        };
        let body = backend().build_body(&req, true);
        assert_eq!(body["tools"][0]["type"], "deepseek_web_search");
        assert_eq!(body["tools"][1]["type"], "deepseek_read_url");
        // 未显式配置 ⇒ 不发送 thinking（上游默认 enabled），effort 走 output_config
        assert!(body.get("thinking").is_none());
        assert_eq!(body["output_config"]["effort"], "high");
        assert!(body.get("temperature").is_none());
        assert_eq!(body["stream"], true);
    }

    #[test]
    fn body_passes_back_assistant_blocks_and_tool_results() {
        let mut req = request();
        let blocks = json!([
            {"type": "thinking", "thinking": "cot"},
            {"type": "text", "text": "answer"},
            {"type": "server_tool_use", "id": "s1", "name": "deepseek_read_url"},
            {"type": "web_fetch_tool_result", "tool_use_id": "s1", "signature": "sig"}
        ]);
        req.history_rich = vec![
            crate::backends::ChatMessage {
                role: "user".into(),
                content: "q".into(),
                ..Default::default()
            },
            crate::backends::ChatMessage {
                role: "assistant".into(),
                content: "answer".into(),
                reasoning_content: Some("cot".into()),
                server_tool_calls: Some(blocks.clone()),
                ..Default::default()
            },
            crate::backends::ChatMessage {
                role: "tool".into(),
                content: "42".into(),
                tool_call_id: Some("t1".into()),
                ..Default::default()
            },
            crate::backends::ChatMessage {
                role: "assistant".into(),
                content: "".into(),
                tool_calls: vec![ToolCallResult {
                    id: "t2".into(),
                    name: "f".into(),
                    arguments: json!({"a": 1}),
                }],
                ..Default::default()
            },
        ];
        let body = backend().build_body(&req, false);
        assert_eq!(body["messages"][1]["content"], blocks);
        assert_eq!(body["messages"][2]["role"], "user");
        assert_eq!(body["messages"][2]["content"][0]["type"], "tool_result");
        assert_eq!(body["messages"][2]["content"][0]["tool_use_id"], "t1");
        assert_eq!(body["messages"][3]["content"][0]["type"], "tool_use");
        assert_eq!(body["messages"][3]["content"][0]["input"]["a"], 1);
    }

    #[test]
    fn parse_message_extracts_text_reasoning_tools_and_citations() {
        let v = json!({
            "id": "m1",
            "content": [
                {"type": "thinking", "thinking": "why"},
                {"type": "text", "text": "answer", "citations": [
                    {"url": "https://a", "title": "A", "cited_text": "x"}
                ]},
                {"type": "tool_use", "id": "c1", "name": "query", "input": {"q": 1}},
                {"type": "server_tool_use", "id": "s1", "name": "deepseek_web_search"}
            ],
            "stop_reason": "tool_use",
            "usage": {"input_tokens": 10, "output_tokens": 5},
            "title": "T"
        });
        let parsed = parse_message(&v).unwrap();
        assert_eq!(parsed.text, "answer");
        assert_eq!(parsed.reasoning, "why");
        assert_eq!(parsed.tool_calls.len(), 1);
        assert_eq!(parsed.tool_calls[0].id, "c1");
        assert_eq!(parsed.annotations.len(), 1);
        assert_eq!(parsed.finish_reason.as_deref(), Some("tool_calls"));
        assert_eq!(parsed.title.as_deref(), Some("T"));
        assert!(parsed.provider_blocks.is_some());
    }

    #[test]
    fn refusal_maps_to_refused() {
        let v = json!({"content": [], "stop_reason": "refusal",
            "stop_details": {"type": "refusal", "explanation": "blocked"}});
        assert!(matches!(parse_message(&v), Err(BackendError::Refused(m)) if m == "blocked"));
    }

    #[test]
    fn stream_events_accumulate_text_reasoning_and_tools() {
        let mut st = AnthropicStreamState::default();
        apply_event(
            "message_start",
            &json!({"type":"message_start","message":{"usage":{"input_tokens":3}}}),
            &mut st,
        )
        .unwrap();
        let chunks = apply_event(
            "content_block_delta",
            &json!({"type":"content_block_delta","index":0,"delta":{"type":"thinking_delta","thinking":"cot"}}),
            &mut st,
        )
        .unwrap();
        assert!(chunks.is_empty(), "thinking 不进入文本流");
        let chunks = apply_event(
            "content_block_delta",
            &json!({"type":"content_block_delta","index":1,"delta":{"type":"text_delta","text":"hi"}}),
            &mut st,
        )
        .unwrap();
        assert_eq!(chunks, vec!["hi".to_string()]);
        apply_event(
            "content_block_start",
            &json!({"type":"content_block_start","index":2,"content_block":{"type":"tool_use","id":"c1","name":"query","input":{}}}),
            &mut st,
        )
        .unwrap();
        apply_event(
            "content_block_delta",
            &json!({"type":"content_block_delta","index":2,"delta":{"type":"input_json_delta","partial_json":"{\"q\":"}}),
            &mut st,
        )
        .unwrap();
        apply_event(
            "content_block_delta",
            &json!({"type":"content_block_delta","index":2,"delta":{"type":"input_json_delta","partial_json":"1}"}}),
            &mut st,
        )
        .unwrap();
        apply_event(
            "message_delta",
            &json!({"type":"message_delta","delta":{"stop_reason":"tool_use","title":"T"},"usage":{"output_tokens":7}}),
            &mut st,
        )
        .unwrap();
        let out = finalize(&st);
        assert_eq!(out.finish_reason.as_deref(), Some("tool_calls"));
        assert_eq!(out.reasoning_content.as_deref(), Some("cot"));
        assert_eq!(out.title.as_deref(), Some("T"));
        assert_eq!(out.tool_calls.len(), 1);
        assert_eq!(out.tool_calls[0].arguments["q"], 1);
        let usage = out.usage.unwrap();
        assert_eq!((usage.input_tokens, usage.output_tokens), (3, 7));
        assert!(out.server_tool_calls.is_some());
    }

    #[test]
    fn stream_error_event_maps_to_upstream() {
        let mut st = AnthropicStreamState::default();
        let err = apply_event(
            "error",
            &json!({"type":"error","error":{"type":"api_error","message":"boom"}}),
            &mut st,
        )
        .unwrap_err();
        assert!(matches!(err, BackendError::Upstream(m) if m == "boom"));
    }

    #[test]
    fn invalid_safety_level_is_dropped() {
        let mut req = request();
        req.safety_check = Some("bogus".into());
        let body = backend().build_body(&req, false);
        assert!(body.get("safety_check").is_none());
    }
}
