//! DeepSeek over the OpenAI Responses protocol (`POST {base}/responses`).
//!
//! 与 Chat Completions / Anthropic Messages 能力等价（官方文档 2026-11-13）：
//! thinking（`reasoning.effort`，`none` = 关闭）、函数工具（`function`）、服务端 web 工具
//! （`deepseek_web_search` / `deepseek_read_url`）、`safety_check`、`title`、图像。
//!
//! 回传语义：上一轮 `output` items **原样回传**（含 `reasoning` / `function_call` /
//! `web_search_call` 的 `kind`/`signature`）；本实现把它存进
//! [`crate::backends::ChatMessage::server_tool_calls`]（协议私有载荷）。

use async_trait::async_trait;
use futures_util::StreamExt;
use reqwest::header::{HeaderMap, AUTHORIZATION, CONTENT_TYPE};
use serde_json::{json, Value};

use super::{BackendError, CompletionRequest, CompletionResponse, LlmBackend, ToolCallResult};

const DEFAULT_BASE_URL: &str = "https://api.deepseek.com";
const SAFETY_LEVELS: [&str; 2] = ["low", "high"];

pub struct DeepSeekResponsesBackend {
    client: reqwest::Client,
    base_url: String,
    api_key: String,
    default_model: String,
    timeout_seconds: u64,
}

impl DeepSeekResponsesBackend {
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

    fn endpoint(&self) -> String {
        let base = self.base_url.trim_end_matches('/');
        if base.ends_with("/responses") {
            base.to_string()
        } else {
            format!("{}/responses", base)
        }
    }

    fn build_headers(&self) -> HeaderMap {
        let mut h = HeaderMap::new();
        h.insert(CONTENT_TYPE, "application/json".parse().unwrap());
        h.insert(
            AUTHORIZATION,
            format!("Bearer {}", self.api_key).parse().unwrap(),
        );
        h.insert(
            "User-Agent",
            "AliothStudio/0.1 (deepseek-responses)".parse().unwrap(),
        );
        h
    }

    fn build_body(&self, req: &CompletionRequest, stream: bool) -> Value {
        let mut input: Vec<Value> = Vec::new();
        if req.history_rich.is_empty() {
            for (role, content) in &req.history {
                input.push(json!({ "role": role, "content": content }));
            }
        } else {
            for m in &req.history_rich {
                match m.role.as_str() {
                    "assistant" => {
                        // 原样回传（reasoning / function_call / web_search_call 等 items）
                        if let Some(items) = &m.server_tool_calls {
                            if let Some(arr) = items.as_array() {
                                input.extend(arr.iter().cloned());
                                continue;
                            }
                        }
                        if let Some(reasoning) = &m.reasoning_content {
                            if !reasoning.is_empty() {
                                input.push(json!({
                                    "type": "reasoning",
                                    "content": [{"type": "reasoning_text", "text": reasoning}],
                                }));
                            }
                        }
                        for tc in &m.tool_calls {
                            input.push(json!({
                                "type": "function_call",
                                "call_id": tc.id,
                                "name": tc.name,
                                "arguments": serde_json::to_string(&tc.arguments)
                                    .unwrap_or_else(|_| "{}".into()),
                            }));
                        }
                        if !m.content.is_empty() {
                            input.push(json!({
                                "role": "assistant",
                                "content": [{"type": "output_text", "text": m.content}],
                            }));
                        }
                    }
                    "tool" => {
                        input.push(json!({
                            "type": "function_call_output",
                            "call_id": m.tool_call_id,
                            "output": m.content,
                        }));
                    }
                    role => input.push(json!({ "role": role, "content": m.content })),
                }
            }
        }

        // 当前用户消息（+ 图像：URL 优先，否则 data URL；detail 控制解码精度）
        let mut parts: Vec<Value> = vec![json!({ "type": "input_text", "text": req.prompt })];
        for img in &req.images {
            use base64::Engine as _;
            let url = match &img.url {
                Some(url) => url.clone(),
                None => format!(
                    "data:{};base64,{}",
                    img.mime,
                    base64::engine::general_purpose::STANDARD.encode(&img.data)
                ),
            };
            let mut part = json!({ "type": "input_image", "image_url": url });
            if let Some(detail) = img.detail.as_deref() {
                part["detail"] = json!(detail);
            }
            parts.push(part);
        }
        input.push(json!({ "role": "user", "content": parts }));

        let mut tools: Vec<Value> = Vec::new();
        for t in &req.tools {
            tools.push(json!({
                "type": "function",
                "name": t.name,
                "description": t.description,
                "parameters": t.parameters,
            }));
        }
        if req.web_tools.web_search {
            tools.push(json!({"type": "deepseek_web_search"}));
        }
        if req.web_tools.read_url {
            tools.push(json!({"type": "deepseek_read_url"}));
        }
        if req.web_tools.builtin_web_search {
            tools.push(json!({"type": "web_search"}));
        }

        // thinking：`reasoning.effort = none` 关闭；显式优先；函数工具路径默认关闭
        let thinking_type: Option<&'static str> = match req.thinking.as_deref() {
            Some("enabled") => Some("enabled"),
            Some("disabled") => Some("disabled"),
            _ if !req.tools.is_empty() => Some("disabled"),
            _ => None,
        };
        let thinking_enabled = thinking_type != Some("disabled");

        let mut body = json!({
            "model": req.model,
            "input": input,
            "max_output_tokens": req.max_tokens,
            "stream": stream,
        });
        if let Some(sys) = &req.system {
            if !sys.is_empty() {
                body["instructions"] = json!(sys);
            }
        }
        if !tools.is_empty() {
            body["tools"] = json!(tools);
        }
        if thinking_enabled {
            if let Some(effort) = req.reasoning_effort.as_ref().and_then(|e| e.as_api_value()) {
                body["reasoning"] = json!({"effort": effort});
            }
        } else {
            body["reasoning"] = json!({"effort": "none"});
            body["temperature"] = json!(req.temperature);
        }
        body["top_p"] = json!(req.top_p);
        if let Some(schema) = &req.response_schema {
            // json_schema / json_object 原样进 text.format（Responses 独有能力）
            body["text"] = json!({"format": schema});
        } else if let Some(fmt) = &req.response_format {
            body["text"] = json!({"format": {"type": fmt}});
        }
        if let Some(level) = req.safety_check.as_deref().and_then(valid_safety_level) {
            body["safety_check"] = json!({"level": level});
        }
        if req.title {
            body["title"] = json!({"enabled": true});
        }
        if let Some(tag) = req.user_tag.as_deref() {
            body["user"] = json!(tag);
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

/// Responses 形态不支持 `latest_reminder` 消息（官方：Responses API 不接受）。
fn ensure_responses_capabilities(req: &CompletionRequest) -> Result<(), BackendError> {
    if req.reminder.is_some() {
        return Err(BackendError::Config(
            "latest_reminder 仅 Chat / Anthropic 协议支持（Responses API 不接受）".into(),
        ));
    }
    if req.prefix_completion {
        return Err(BackendError::Config(
            "Chat Prefix Completion 仅 Chat Completions 协议支持".into(),
        ));
    }
    if req.web_tools.builtin_web_search {
        if req.web_tools.any() {
            return Err(BackendError::Config(
                "builtin web_search 与 deepseek_web_search/deepseek_read_url 互斥（上游 400）"
                    .into(),
            ));
        }
        if !req.model.starts_with("deepseek-v4-pro") {
            return Err(BackendError::Config(format!(
                "builtin web_search 仅 deepseek-v4-pro 支持（当前模型 {}；flash 会被上游忽略）",
                req.model
            )));
        }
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

#[derive(Debug, Default)]
struct ParsedResponse {
    text: String,
    reasoning: String,
    tool_calls: Vec<ToolCallResult>,
    annotations: Vec<super::UrlCitation>,
    finish_reason: Option<String>,
    provider_blocks: Option<Value>,
    title: Option<String>,
}

fn finish_from_status(status: Option<&str>, incomplete_reason: Option<&str>) -> Option<String> {
    match (status, incomplete_reason) {
        (Some("completed"), _) => Some("stop".to_string()),
        (Some("incomplete"), Some("max_output_tokens")) => Some("length".to_string()),
        (Some("incomplete"), other) => other.map(str::to_string),
        (Some("failed"), _) => None,
        (other, _) => other.map(str::to_string),
    }
}

fn parse_response(v: &Value) -> Result<ParsedResponse, BackendError> {
    let status = v.get("status").and_then(|s| s.as_str());
    let incomplete = v
        .get("incomplete_details")
        .and_then(|d| d.get("reason"))
        .and_then(|r| r.as_str());
    match (status, incomplete) {
        (Some("failed"), _) => {
            let msg = v
                .get("error")
                .and_then(|e| e.get("message"))
                .and_then(|m| m.as_str())
                .unwrap_or("response failed");
            return Err(BackendError::Upstream(msg.to_string()));
        }
        (_, Some("content_filter")) => {
            return Err(BackendError::Refused("content_filter".to_string()))
        }
        _ => {}
    }

    let mut out = ParsedResponse {
        finish_reason: finish_from_status(status, incomplete),
        provider_blocks: v.get("output").cloned(),
        title: v.get("title").and_then(|t| t.as_str()).map(str::to_string),
        ..Default::default()
    };
    let mut saw_function_call = false;
    if let Some(items) = v.get("output").and_then(|o| o.as_array()) {
        for item in items {
            collect_item(item, &mut out, &mut saw_function_call);
        }
    }
    if saw_function_call && out.finish_reason.as_deref() == Some("stop") {
        out.finish_reason = Some("tool_calls".to_string());
    }
    Ok(out)
}

/// output item → 规范字段（非流式与流式 final 共用）。
fn collect_item(item: &Value, out: &mut ParsedResponse, saw_function_call: &mut bool) {
    match item.get("type").and_then(|t| t.as_str()) {
        Some("reasoning") => {
            if let Some(parts) = item.get("content").and_then(|c| c.as_array()) {
                for p in parts {
                    if let Some(t) = p.get("text").and_then(|t| t.as_str()) {
                        out.reasoning.push_str(t);
                    }
                }
            }
        }
        Some("message") => {
            if let Some(parts) = item.get("content").and_then(|c| c.as_array()) {
                for p in parts {
                    if let Some(t) = p.get("text").and_then(|t| t.as_str()) {
                        out.text.push_str(t);
                    }
                    if let Some(anns) = p.get("annotations").and_then(|a| a.as_array()) {
                        for a in anns {
                            out.annotations.push(annotation_of(a));
                        }
                    }
                }
            }
        }
        Some("function_call") => {
            *saw_function_call = true;
            out.tool_calls.push(ToolCallResult {
                id: item
                    .get("call_id")
                    .or_else(|| item.get("id"))
                    .and_then(|i| i.as_str())
                    .unwrap_or("call_0")
                    .to_string(),
                name: item
                    .get("name")
                    .and_then(|n| n.as_str())
                    .unwrap_or_default()
                    .to_string(),
                arguments: serde_json::from_str(
                    item.get("arguments")
                        .and_then(|a| a.as_str())
                        .unwrap_or("{}"),
                )
                .unwrap_or(Value::Null),
            });
        }
        // web_search_call / tool_search_call 等：随 provider_blocks 原样回传
        _ => {}
    }
}

fn annotation_of(a: &Value) -> super::UrlCitation {
    let body = a.get("url_citation").unwrap_or(a);
    let url = body.get("url").and_then(|u| u.as_str()).unwrap_or_default();
    super::UrlCitation {
        url: url.to_string(),
        title: body
            .get("title")
            .and_then(|t| t.as_str())
            .filter(|t| !t.is_empty())
            .unwrap_or(url)
            .to_string(),
        start_index: body
            .get("start_index")
            .and_then(|v| v.as_u64())
            .unwrap_or(0) as usize,
        end_index: body.get("end_index").and_then(|v| v.as_u64()).unwrap_or(0) as usize,
    }
}

fn usage_details_of(v: &Value) -> super::UsageDetails {
    let Some(u) = v.get("usage") else {
        return super::UsageDetails::default();
    };
    super::UsageDetails {
        cached_input_tokens: u
            .get("input_tokens_details")
            .and_then(|d| d.get("cached_tokens"))
            .and_then(|x| x.as_u64()),
        reasoning_tokens: u
            .get("output_tokens_details")
            .and_then(|d| d.get("reasoning_tokens"))
            .and_then(|x| x.as_u64()),
        server_tool_use: u.get("server_tool_use").cloned(),
    }
}

fn usage_of(v: &Value) -> Option<super::TokenUsage> {
    let u = v.get("usage")?;
    let input = u.get("input_tokens").and_then(|x| x.as_u64())?;
    let output = u.get("output_tokens").and_then(|x| x.as_u64())?;
    Some(super::TokenUsage {
        input_tokens: input,
        output_tokens: output,
    })
}

#[async_trait]
impl LlmBackend for DeepSeekResponsesBackend {
    fn provider_name(&self) -> &'static str {
        "deepseek"
    }

    fn default_model(&self) -> &str {
        &self.default_model
    }

    async fn complete(&self, req: CompletionRequest) -> Result<CompletionResponse, BackendError> {
        super::deepseek::ensure_vision_supported(&req.model, &req.images)?;
        ensure_responses_capabilities(&req)?;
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
        let parsed = parse_response(&raw)?;
        let usage_details = usage_details_of(&raw);
        Ok(CompletionResponse {
            text: if parsed.text.is_empty() {
                None
            } else {
                Some(parsed.text)
            },
            tool_calls: parsed.tool_calls,
            usage: usage_of(&raw),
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
            .and_then(|_| ensure_responses_capabilities(&req))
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
            let rx = spawn_responses_sse(response, slot_task);
            super::sse::channel_to_stream(rx)
        })
        .flatten()
        .boxed();
        (stream, slot)
    }
}

#[derive(Debug, Default)]
struct ResponsesStreamState {
    text: String,
    reasoning: String,
    got_content: bool,
    finish_reason: Option<String>,
    title: Option<String>,
    usage: Option<super::TokenUsage>,
    /// output_index → function_call 累积
    calls: std::collections::BTreeMap<u64, super::ToolCallResult>,
    /// output_index → 原始 arguments 分片
    call_args: std::collections::BTreeMap<u64, String>,
    output_items: Vec<Value>,
    annotations: Vec<super::UrlCitation>,
    saw_function_call: bool,
    /// 用量明细（final response）
    usage_details: super::UsageDetails,
    /// web_search_call 等进度/结果 item（原样累积）
    server_tool_events: Vec<Value>,
}

fn apply_responses_event(
    data: &Value,
    st: &mut ResponsesStreamState,
) -> Result<Vec<String>, BackendError> {
    let ty = data.get("type").and_then(|t| t.as_str()).unwrap_or("");
    let mut chunks: Vec<String> = Vec::new();
    match ty {
        "response.output_text.delta" => {
            if let Some(d) = data.get("delta").and_then(|d| d.as_str()) {
                if !d.is_empty() {
                    st.got_content = true;
                    st.text.push_str(d);
                    chunks.push(d.to_string());
                }
            }
        }
        "response.reasoning_text.delta" => {
            if let Some(d) = data.get("delta").and_then(|d| d.as_str()) {
                st.reasoning.push_str(d);
            }
        }
        "response.output_item.added" => {
            let idx = data
                .get("output_index")
                .and_then(|i| i.as_u64())
                .unwrap_or(0);
            if let Some(item) = data.get("item") {
                if item.get("type").and_then(|t| t.as_str()) == Some("function_call") {
                    st.saw_function_call = true;
                    st.calls.insert(
                        idx,
                        ToolCallResult {
                            id: item
                                .get("call_id")
                                .or_else(|| item.get("id"))
                                .and_then(|i| i.as_str())
                                .unwrap_or("call_0")
                                .to_string(),
                            name: item
                                .get("name")
                                .and_then(|n| n.as_str())
                                .unwrap_or_default()
                                .to_string(),
                            arguments: Value::Null,
                        },
                    );
                    st.call_args.insert(idx, String::new());
                }
                if item.get("type").and_then(|t| t.as_str()) == Some("web_search_call") {
                    st.server_tool_events.push(item.clone());
                }
                st.output_items.push(item.clone());
            }
        }
        "response.output_item.done" => {
            if let Some(item) = data.get("item") {
                if item.get("type").and_then(|t| t.as_str()) == Some("web_search_call") {
                    st.server_tool_events.push(item.clone());
                }
                st.output_items.push(item.clone());
            }
        }
        "response.function_call_arguments.delta" => {
            let idx = data
                .get("output_index")
                .and_then(|i| i.as_u64())
                .unwrap_or(0);
            if let Some(d) = data.get("delta").and_then(|d| d.as_str()) {
                st.call_args.entry(idx).or_default().push_str(d);
            }
        }
        "response.output_text.annotation.added" => {
            if let Some(ann) = data.get("annotation") {
                st.annotations.push(annotation_of(ann));
            }
        }
        "response.completed" | "response.incomplete" | "response.failed" => {
            let resp = data.get("response").cloned().unwrap_or(Value::Null);
            st.finish_reason = finish_from_status(
                resp.get("status").and_then(|s| s.as_str()),
                resp.get("incomplete_details")
                    .and_then(|d| d.get("reason"))
                    .and_then(|r| r.as_str()),
            );
            st.title = resp
                .get("title")
                .and_then(|t| t.as_str())
                .map(str::to_string)
                .or(st.title.take());
            st.usage = usage_of(&resp).or(st.usage.take());
            st.usage_details = usage_details_of(&resp);
            if let Some(items) = resp.get("output").and_then(|o| o.as_array()) {
                st.output_items = items.clone();
            }
            let status = resp.get("status").and_then(|s| s.as_str());
            let incomplete = resp
                .get("incomplete_details")
                .and_then(|d| d.get("reason"))
                .and_then(|r| r.as_str());
            if status == Some("failed") {
                let msg = resp
                    .get("error")
                    .and_then(|e| e.get("message"))
                    .and_then(|m| m.as_str())
                    .unwrap_or("response failed");
                return Err(BackendError::Upstream(msg.to_string()));
            }
            if incomplete == Some("content_filter") {
                return Err(BackendError::Refused("content_filter".to_string()));
            }
        }
        _ => {}
    }
    Ok(chunks)
}

fn finalize_responses(st: &ResponsesStreamState) -> super::StreamToolCallOutcome {
    let mut tool_calls: Vec<ToolCallResult> = Vec::new();
    for (idx, call) in &st.calls {
        let raw = st.call_args.get(idx).cloned().unwrap_or_default();
        tool_calls.push(ToolCallResult {
            id: call.id.clone(),
            name: call.name.clone(),
            arguments: serde_json::from_str(&raw).unwrap_or(Value::Null),
        });
    }
    let mut finish = st.finish_reason.clone();
    if st.saw_function_call && finish.as_deref() == Some("stop") {
        finish = Some("tool_calls".to_string());
    }
    super::StreamToolCallOutcome {
        tool_calls,
        usage: st.usage,
        finish_reason: finish,
        reasoning_content: if st.reasoning.is_empty() {
            None
        } else {
            Some(st.reasoning.clone())
        },
        server_tool_calls: if st.output_items.is_empty() {
            None
        } else {
            Some(Value::Array(st.output_items.clone()))
        },
        annotations: st.annotations.clone(),
        title: st.title.clone(),
        usage_details: st.usage_details.clone(),
        server_tool_events: st.server_tool_events.clone(),
    }
}

/// Responses SSE：`event: x\ndata: {...}`，无 `[DONE]`；`response.completed|incomplete|failed` 结束。
fn spawn_responses_sse(
    response: reqwest::Response,
    slot: std::sync::Arc<std::sync::Mutex<Option<super::StreamToolCallOutcome>>>,
) -> tokio::sync::mpsc::Receiver<Result<String, BackendError>> {
    let (tx, rx) = tokio::sync::mpsc::channel::<Result<String, BackendError>>(64);
    tokio::spawn(async move {
        let mut bytes_stream = response.bytes_stream();
        let mut buf: Vec<u8> = Vec::new();
        let mut st = ResponsesStreamState::default();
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
                let Some(data) = line.strip_prefix("data:") else {
                    continue; // `event:` 行由 JSON 内的 `type` 判型
                };
                let data = data.trim();
                if data.is_empty() {
                    continue;
                }
                let Ok(value) = serde_json::from_str::<Value>(data) else {
                    continue;
                };
                let is_final = matches!(
                    value.get("type").and_then(|t| t.as_str()),
                    Some("response.completed")
                        | Some("response.incomplete")
                        | Some("response.failed")
                );
                match apply_responses_event(&value, &mut st) {
                    Ok(chunks) => {
                        for c in chunks {
                            if tx.send(Ok(c)).await.is_err() {
                                done = true;
                                break;
                            }
                        }
                    }
                    Err(e) => terminal = Some(e),
                }
                if done || terminal.is_some() || is_final {
                    done = true;
                    break;
                }
            }
            if done || terminal.is_some() {
                break;
            }
        }

        if let Ok(mut guard) = slot.lock() {
            *guard = Some(finalize_responses(&st));
        }
        if let Some(err) = terminal {
            let _ = tx.send(Err(err)).await;
            return;
        }
        if !st.got_content && st.calls.is_empty() {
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

    fn backend() -> DeepSeekResponsesBackend {
        DeepSeekResponsesBackend::new(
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
            temperature: 0.4,
            max_tokens: 200,
            top_p: 1.0,
            frequency_penalty: 0.0,
            presence_penalty: 0.0,
            reasoning_effort: Some(ReasoningEffort::Max),
            response_format: Some("json_object".to_string()),
            thinking: None,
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

    #[test]
    fn user_schema_and_image_detail_are_forwarded() {
        let mut req = request();
        req.user_tag = Some("user-9".into());
        req.response_schema = Some(json!({"type": "json_schema", "name": "x", "schema": {}}));
        req.images = vec![crate::backends::ImageContent {
            mime: String::new(),
            data: vec![],
            url: Some("https://example.com/a.png".into()),
            detail: Some("low".into()),
        }];
        let body = backend().build_body(&req, false);
        assert_eq!(body["user"], "user-9");
        assert_eq!(body["text"]["format"]["type"], "json_schema");
        let input = body["input"].as_array().expect("input");
        let image = &input.last().unwrap()["content"][1];
        assert_eq!(image["image_url"], "https://example.com/a.png");
        assert_eq!(image["detail"], "low");
    }

    #[test]
    fn builtin_web_search_requires_pro_and_is_exclusive() {
        let mut req = request();
        req.model = "deepseek-v4-pro".to_string();
        req.web_tools = crate::backends::WebTools {
            builtin_web_search: true,
            ..Default::default()
        };
        assert!(ensure_responses_capabilities(&req).is_ok());
        let body = backend().build_body(&req, false);
        let tools = body["tools"].as_array().expect("tools");
        assert_eq!(tools.last().unwrap()["type"], "web_search");

        // 互斥：与 deepseek_web_search 同真 ⇒ Config
        req.web_tools.web_search = true;
        assert!(ensure_responses_capabilities(&req).is_err());

        // 模型限制：flash 会被上游忽略 ⇒ Config
        req.web_tools.web_search = false;
        req.model = "deepseek-flash".to_string();
        assert!(ensure_responses_capabilities(&req).is_err());
    }

    #[test]
    fn latest_reminder_is_rejected_on_responses_protocol() {
        let mut req = request();
        req.reminder = Some("2026-11-14,Saturday,Singapore,Web,English".into());
        assert!(ensure_responses_capabilities(&req).is_err());
        let mut req = request();
        req.prefix_completion = true;
        assert!(ensure_responses_capabilities(&req).is_err());
    }

    #[test]
    fn usage_details_and_web_events_are_captured() {
        let v = json!({"usage": {
            "input_tokens": 10, "output_tokens": 5,
            "input_tokens_details": {"cached_tokens": 4},
            "output_tokens_details": {"reasoning_tokens": 3},
            "server_tool_use": {"tool_search": 2}
        }});
        let d = usage_details_of(&v);
        assert_eq!(d.cached_input_tokens, Some(4));
        assert_eq!(d.reasoning_tokens, Some(3));
        assert_eq!(d.server_tool_use.unwrap()["tool_search"], 2);

        let mut st = ResponsesStreamState::default();
        apply_responses_event(
            &json!({"type":"response.output_item.added","output_index":0,
                    "item":{"type":"web_search_call","id":"s1","kind":"search","status":"in_progress"}}),
            &mut st,
        )
        .unwrap();
        apply_responses_event(
            &json!({"type":"response.completed","response":{"status":"completed","output":[],
                    "usage":{"input_tokens":1,"output_tokens":2}}}),
            &mut st,
        )
        .unwrap();
        let out = finalize_responses(&st);
        assert_eq!(out.server_tool_events.len(), 1);
        assert_eq!(out.usage_details.cached_input_tokens, None);
    }

    #[test]
    fn body_maps_input_tools_and_reasoning() {
        let mut req = request();
        req.tools = vec![ToolDefinition {
            name: "query".into(),
            description: "d".into(),
            parameters: json!({"type": "object"}),
        }];
        let body = backend().build_body(&req, false);
        assert_eq!(body["model"], "deepseek-flash");
        assert_eq!(body["instructions"], "sys");
        assert_eq!(body["max_output_tokens"], 200);
        assert_eq!(body["tools"][0]["type"], "function");
        assert_eq!(body["tools"][0]["name"], "query");
        assert_eq!(body["text"]["format"]["type"], "json_object");
        assert_eq!(body["reasoning"]["effort"], "none");
        assert_eq!(body["temperature"], 0.4);
        assert_eq!(body["input"][0]["role"], "user");

        req.tools.clear();
        req.web_tools = crate::backends::WebTools {
            web_search: true,
            read_url: true,
            builtin_web_search: false,
        };
        let body = backend().build_body(&req, true);
        assert_eq!(body["tools"][0]["type"], "deepseek_web_search");
        assert_eq!(body["tools"][1]["type"], "deepseek_read_url");
        assert_eq!(body["reasoning"]["effort"], "max");
        assert!(body.get("temperature").is_none());
    }

    #[test]
    fn body_passes_back_output_items_and_function_outputs() {
        let mut req = request();
        let items = json!([
            {"type": "reasoning", "content": [{"type": "reasoning_text", "text": "cot"}]},
            {"type": "function_call", "call_id": "c1", "name": "query", "arguments": "{}"},
            {"type": "web_search_call", "id": "s1", "kind": "search"}
        ]);
        req.history_rich = vec![
            crate::backends::ChatMessage {
                role: "assistant".into(),
                server_tool_calls: Some(items.clone()),
                ..Default::default()
            },
            crate::backends::ChatMessage {
                role: "tool".into(),
                content: "42".into(),
                tool_call_id: Some("c1".into()),
                ..Default::default()
            },
        ];
        let body = backend().build_body(&req, false);
        assert_eq!(body["input"][0], items[0]);
        assert_eq!(body["input"][1], items[1]);
        assert_eq!(body["input"][2], items[2]);
        assert_eq!(body["input"][3]["type"], "function_call_output");
        assert_eq!(body["input"][3]["call_id"], "c1");
    }

    #[test]
    fn parse_response_extracts_all_fields() {
        let v = json!({
            "status": "completed",
            "output": [
                {"type": "reasoning", "content": [{"type": "reasoning_text", "text": "cot"}]},
                {"type": "message", "role": "assistant", "content": [{
                    "type": "output_text", "text": "answer",
                    "annotations": [{"type": "url_citation", "url": "https://a",
                        "title": "A", "start_index": 0, "end_index": 6}]
                }]},
                {"type": "function_call", "call_id": "c1", "name": "query", "arguments": "{\"q\":1}"}
            ],
            "usage": {"input_tokens": 10, "output_tokens": 5},
            "title": "T"
        });
        let parsed = parse_response(&v).unwrap();
        assert_eq!(parsed.text, "answer");
        assert_eq!(parsed.reasoning, "cot");
        assert_eq!(parsed.tool_calls.len(), 1);
        assert_eq!(parsed.tool_calls[0].arguments["q"], 1);
        assert_eq!(parsed.annotations[0].end_index, 6);
        assert_eq!(parsed.finish_reason.as_deref(), Some("tool_calls"));
        assert_eq!(parsed.title.as_deref(), Some("T"));
        assert_eq!(usage_of(&v).unwrap().input_tokens, 10);
    }

    #[test]
    fn failed_and_refused_statuses_map_to_errors() {
        let failed = json!({"status": "failed", "error": {"code": "server_error", "message": "boom"}, "output": []});
        assert!(matches!(parse_response(&failed), Err(BackendError::Upstream(m)) if m == "boom"));
        let refused = json!({"status": "incomplete", "incomplete_details": {"reason": "content_filter"}, "output": []});
        assert!(
            matches!(parse_response(&refused), Err(BackendError::Refused(m)) if m == "content_filter")
        );
    }

    #[test]
    fn stream_events_accumulate_text_and_function_call() {
        let mut st = ResponsesStreamState::default();
        let chunks = apply_responses_event(
            &json!({"type":"response.output_text.delta","delta":"hi"}),
            &mut st,
        )
        .unwrap();
        assert_eq!(chunks, vec!["hi".to_string()]);
        apply_responses_event(
            &json!({"type":"response.reasoning_text.delta","delta":"cot"}),
            &mut st,
        )
        .unwrap();
        apply_responses_event(
            &json!({"type":"response.output_item.added","output_index":1,
                    "item":{"type":"function_call","call_id":"c1","name":"query","arguments":""}}),
            &mut st,
        )
        .unwrap();
        apply_responses_event(
            &json!({"type":"response.function_call_arguments.delta","output_index":1,"delta":"{\"q\":1}"}),
            &mut st,
        )
        .unwrap();
        apply_responses_event(
            &json!({"type":"response.output_text.annotation.added",
                    "annotation":{"type":"url_citation","url":"https://a","title":"A","start_index":0,"end_index":2}}),
            &mut st,
        )
        .unwrap();
        apply_responses_event(
            &json!({"type":"response.completed","response":{"status":"completed","title":"T",
                    "usage":{"input_tokens":3,"output_tokens":4},"output":[]}}),
            &mut st,
        )
        .unwrap();
        let out = finalize_responses(&st);
        assert_eq!(out.reasoning_content.as_deref(), Some("cot"));
        assert_eq!(out.finish_reason.as_deref(), Some("tool_calls"));
        assert_eq!(out.tool_calls[0].arguments["q"], 1);
        assert_eq!(out.annotations.len(), 1);
        assert_eq!(out.title.as_deref(), Some("T"));
        let u = out.usage.unwrap();
        assert_eq!((u.input_tokens, u.output_tokens), (3, 4));
    }

    #[test]
    fn stream_failed_event_maps_to_upstream() {
        let mut st = ResponsesStreamState::default();
        let err = apply_responses_event(
            &json!({"type":"response.failed","response":{"status":"failed",
                    "error":{"code":"server_error","message":"boom"},"output":[]}}),
            &mut st,
        )
        .unwrap_err();
        assert!(matches!(err, BackendError::Upstream(m) if m == "boom"));
    }
}
