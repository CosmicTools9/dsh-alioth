//! AI-Chat 语音端点（ASR / TTS）。
//!
//! 能力路由优先选 DeepSeek 行（`/v1/tools/{asr,tts}`）；无能力行时回落当前 active
//! LLM 配置，非 DeepSeek 已登记 provider 走 OpenAI 兼容 `/audio/{transcriptions,speech}`。
//!
//! - `POST /chat-sessions/voice/asr`：multipart `file`（16-bit PCM WAV / Ogg Opus，
//!   ≤ 8 MiB，≤ 120s）→ `{text, duration_ms}`
//! - `POST /chat-sessions/voice/tts`：JSON `{text, voice_id?, format?}` → 音频字节
//!   （`wav` 默认 / `pcm` 24kHz 16-bit mono）

use actix_multipart::Multipart;
use actix_web::{web, HttpRequest, HttpResponse};
use futures::StreamExt;
use serde::Deserialize;
use sqlx::PgPool;

/// ASR 上传上限（与上游 8 MiB 一致）
const ASR_MAX_BYTES: usize = 8 * 1024 * 1024;
/// TTS 文本上限（上游 10,000 billed characters）
const TTS_MAX_CHARS: usize = 10_000;

#[derive(Debug, Deserialize)]
pub struct TtsRequest {
    pub text: String,
    #[serde(default)]
    pub voice_id: Option<String>,
    /// `wav`（默认）或 `pcm`
    #[serde(default)]
    pub format: Option<String>,
}

fn unsupported() -> HttpResponse {
    HttpResponse::ServiceUnavailable().json(serde_json::json!({
        "code": "PROVIDER_UNSUPPORTED",
        "message": "语音能力不支持当前 provider（可用：deepseek / kimi / minimax / glm / bailian）",
    }))
}

/// 工具装配失败（小体积错误；`HttpResponse` 统一在此构造，避免
/// `clippy::result_large_err`——Err 变体 128B+）。
enum ToolsError {
    LlmUnavailable(String),
    Unsupported,
}

impl ToolsError {
    fn into_response(self) -> HttpResponse {
        match self {
            Self::LlmUnavailable(message) => {
                HttpResponse::ServiceUnavailable().json(serde_json::json!({
                    "code": "LLM_UNAVAILABLE",
                    "message": message,
                }))
            }
            Self::Unsupported => unsupported(),
        }
    }
}

/// 语音客户端：DeepSeek 专用工具端点 / 标准 OpenAI 兼容音频端点。
enum VoiceClient {
    DeepSeek(llm::DeepSeekTools),
    OpenAi(llm::OpenAiAudio),
}

impl VoiceClient {
    async fn asr(&self, filename: &str, bytes: &[u8]) -> Result<llm::AsrResult, String> {
        match self {
            Self::DeepSeek(tools) => tools.asr(filename, bytes).await.map_err(|e| e.to_string()),
            Self::OpenAi(audio) => audio
                .transcribe(filename, bytes)
                .await
                .map_err(|e| e.to_string()),
        }
    }

    async fn tts(
        &self,
        text: &str,
        voice_id: Option<&str>,
        format: Option<&str>,
    ) -> Result<Vec<u8>, String> {
        match self {
            Self::DeepSeek(tools) => tools
                .tts(text, voice_id, format)
                .await
                .map_err(|e| e.to_string()),
            Self::OpenAi(audio) => audio
                .synthesize(text, voice_id, format)
                .await
                .map_err(|e| e.to_string()),
        }
    }
}

fn voice_client_from_service(svc: &llm::LlmService) -> Result<VoiceClient, ToolsError> {
    let cfg = svc.config();
    if cfg.provider == llm::LlmProvider::DeepSeek {
        svc.deepseek_tools()
            .map(VoiceClient::DeepSeek)
            .map_err(|_| ToolsError::Unsupported)
    } else {
        llm::OpenAiAudio::new(
            &cfg.api_key,
            cfg.base_url.as_deref(),
            cfg.provider.clone(),
            cfg.timeout_seconds,
        )
        .map(VoiceClient::OpenAi)
        .map_err(|e| ToolsError::LlmUnavailable(e.to_string()))
    }
}

/// 按**能力**（asr/tts）取工具服务——与当前聊天 provider 解耦
/// （默认聊天切百炼时语音仍走 DeepSeek 行）；无能力行时回落 active 配置的
/// OpenAI 兼容音频端点。
async fn load_tools(pool: &PgPool, capability: llm::Capability) -> Result<VoiceClient, ToolsError> {
    if let Ok(svc) = llm::assist::load_llm_service_for_capability(pool, capability).await {
        return voice_client_from_service(&svc);
    }
    let svc = llm::assist::load_llm_service(pool).await.map_err(|e| {
        // 内部哨兵 MUST NOT 进用户可见文本（同 turn.rs 的 visible_message 口径）。
        ToolsError::LlmUnavailable(llm::assist::visible_message(&e).to_string())
    })?;
    voice_client_from_service(&svc)
}

/// `POST /chat-sessions/voice/asr`
pub async fn asr(
    req: HttpRequest,
    pool: web::Data<PgPool>,
    mut payload: Multipart,
) -> HttpResponse {
    if let Err(e) = super::extract_user_id(&req) {
        return HttpResponse::from_error(e);
    }
    let tools = match load_tools(pool.get_ref(), llm::Capability::Asr).await {
        Ok(tools) => tools,
        Err(err) => return err.into_response(),
    };

    let mut filename = "audio.wav".to_string();
    let mut bytes: Vec<u8> = Vec::new();
    while let Some(field) = payload.next().await {
        let mut field = match field {
            Ok(field) => field,
            Err(e) => {
                return HttpResponse::BadRequest()
                    .json(serde_json::json!({"code": "BAD_MULTIPART", "message": e.to_string()}))
            }
        };
        let name = field.name().unwrap_or_default().to_string();
        if name != "file" {
            // 仅接受 file 字段（其它字段丢弃，不报错）
            continue;
        }
        if let Some(name_header) = field.content_disposition().and_then(|cd| cd.get_filename()) {
            if !name_header.trim().is_empty() {
                filename = name_header.to_string();
            }
        }
        while let Some(chunk) = field.next().await {
            let chunk = match chunk {
                Ok(chunk) => chunk,
                Err(e) => {
                    return HttpResponse::BadRequest()
                        .json(serde_json::json!({"code": "READ_FAILED", "message": e.to_string()}))
                }
            };
            if bytes.len() + chunk.len() > ASR_MAX_BYTES {
                return HttpResponse::PayloadTooLarge().json(serde_json::json!({
                    "code": "TOO_LARGE",
                    "message": "音频超过 8 MiB 上限",
                }));
            }
            bytes.extend_from_slice(&chunk);
        }
    }
    if bytes.is_empty() {
        return HttpResponse::BadRequest()
            .json(serde_json::json!({"code": "EMPTY_AUDIO", "message": "音频内容为空"}));
    }
    match tools.asr(&filename, &bytes).await {
        Ok(result) => HttpResponse::Ok().json(serde_json::json!({
            "text": result.text,
            "duration_ms": result.duration_ms,
        })),
        Err(e) => HttpResponse::BadGateway().json(serde_json::json!({
            "code": "ASR_FAILED",
            "message": e.to_string(),
        })),
    }
}

/// `POST /chat-sessions/voice/tts`
pub async fn tts(
    req: HttpRequest,
    pool: web::Data<PgPool>,
    body: web::Json<TtsRequest>,
) -> HttpResponse {
    if let Err(e) = super::extract_user_id(&req) {
        return HttpResponse::from_error(e);
    }
    let text = body.text.trim();
    if text.is_empty() {
        return HttpResponse::BadRequest()
            .json(serde_json::json!({"code": "EMPTY_TEXT", "message": "文本不得为空"}));
    }
    if text.chars().count() > TTS_MAX_CHARS {
        return HttpResponse::BadRequest().json(serde_json::json!({
            "code": "TOO_LONG",
            "message": format!("文本超过 {TTS_MAX_CHARS} 字符上限"),
        }));
    }
    let tools = match load_tools(pool.get_ref(), llm::Capability::Tts).await {
        Ok(tools) => tools,
        Err(err) => return err.into_response(),
    };
    match tools
        .tts(text, body.voice_id.as_deref(), body.format.as_deref())
        .await
    {
        Ok(audio) => {
            let content_type = match body.format.as_deref() {
                Some("pcm") => "application/octet-stream",
                _ => "audio/wav",
            };
            HttpResponse::Ok().content_type(content_type).body(audio)
        }
        Err(e) => HttpResponse::BadGateway().json(serde_json::json!({
            "code": "TTS_FAILED",
            "message": e.to_string(),
        })),
    }
}
