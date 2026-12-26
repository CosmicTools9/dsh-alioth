//! OpenAI-compatible audio client (ASR / TTS).
//!
//! Used for providers whose API follows the standard OpenAI audio endpoints:
//! - ASR `POST {base}/audio/transcriptions` (multipart: `model` + `file`)
//! - TTS `POST {base}/audio/speech` (JSON: `model`/`input`/`voice`/`response_format`)
//!
//! DeepSeek keeps its dedicated `/v1/tools/{asr,tts}` client in
//! [`crate::deepseek_tools::DeepSeekTools`]. Model names and voice can be
//! overridden with `META_VOICE_ASR_MODEL`, `META_VOICE_TTS_MODEL`, and
//! `META_VOICE_TTS_VOICE` (falling back to per-provider defaults).

use serde_json::Value;

use super::BackendError;
use crate::deepseek_tools::AsrResult;
use crate::types::LlmProvider;

/// OpenAI-compatible ASR/TTS client.
#[derive(Clone)]
pub struct OpenAiAudio {
    client: reqwest::Client,
    base_url: String,
    api_key: String,
    timeout_seconds: u64,
    asr_model: String,
    tts_model: String,
    tts_voice: String,
}

fn env_nonempty(key: &str) -> Option<String> {
    std::env::var(key)
        .ok()
        .map(|v| v.trim().to_string())
        .filter(|v| !v.is_empty())
}

/// Default audio models per provider (env overrides win when set).
pub fn default_audio_models(provider: LlmProvider) -> (&'static str, &'static str, &'static str) {
    match provider {
        LlmProvider::Bailian => ("qwen3-asr-flash", "qwen3-tts-flash", "Cherry"),
        LlmProvider::Glm => ("glm-asr", "cogtts", "alloy"),
        LlmProvider::MiniMax => ("speech-01", "speech-02-turbo", "alloy"),
        LlmProvider::Kimi => ("whisper-1", "tts-1", "alloy"),
        LlmProvider::DeepSeek => ("whisper-1", "tts-1", "alloy"),
    }
}

/// Normalize a provider base URL into the audio API namespace.
///
/// Standard OpenAI-compatible bases are used as-is when they already point at an
/// API version (`/v1`, `/v4`); bare hosts get `/v1`; GLM's Coding Plan endpoint
/// is switched to its general `/api/paas/v4` endpoint where audio lives.
pub fn audio_api_base(base_url: &str) -> String {
    let trimmed = base_url.trim().trim_end_matches('/');
    if trimmed.is_empty() {
        return String::new();
    }
    let base = if trimmed.contains("/api/coding/paas/v4") {
        trimmed.replace("/api/coding/paas/v4", "/api/paas/v4")
    } else if trimmed.contains("/coding/paas/v4") {
        trimmed.replace("/coding/paas/v4", "/paas/v4")
    } else {
        trimmed.to_string()
    };
    if base.ends_with("/v1") || base.ends_with("/v4") || base.contains("/compatible-mode/v1") {
        base
    } else {
        format!("{base}/v1")
    }
}

impl OpenAiAudio {
    pub fn new(
        api_key: &str,
        base_url: Option<&str>,
        provider: LlmProvider,
        timeout_seconds: u64,
    ) -> Result<Self, BackendError> {
        if api_key.trim().is_empty() {
            return Err(BackendError::Auth("audio API key is empty".to_string()));
        }
        let configured = base_url
            .map(str::trim)
            .filter(|b| !b.is_empty())
            .unwrap_or_else(|| provider.default_base_url());
        let (asr_default, tts_default, voice_default) = default_audio_models(provider);
        Ok(Self {
            client: reqwest::Client::builder()
                .timeout(std::time::Duration::from_secs(timeout_seconds.max(1)))
                .connect_timeout(std::time::Duration::from_secs(15))
                .build()
                .map_err(|e| BackendError::Config(e.to_string()))?,
            base_url: audio_api_base(configured),
            api_key: api_key.to_string(),
            timeout_seconds: timeout_seconds.max(1),
            asr_model: env_nonempty("META_VOICE_ASR_MODEL")
                .or_else(|| env_nonempty("APPAGENT_VOICE_ASR_MODEL"))
                .unwrap_or_else(|| asr_default.to_string()),
            tts_model: env_nonempty("META_VOICE_TTS_MODEL")
                .or_else(|| env_nonempty("APPAGENT_VOICE_TTS_MODEL"))
                .unwrap_or_else(|| tts_default.to_string()),
            tts_voice: env_nonempty("META_VOICE_TTS_VOICE")
                .or_else(|| env_nonempty("APPAGENT_VOICE_TTS_VOICE"))
                .unwrap_or_else(|| voice_default.to_string()),
        })
    }

    fn map_status(&self, status: u16, body: &str) -> BackendError {
        let detail = serde_json::from_str::<Value>(body)
            .ok()
            .and_then(|v| {
                v.get("error")
                    .and_then(|e| {
                        e.get("message")
                            .and_then(|m| m.as_str())
                            .or_else(|| e.as_str())
                    })
                    .map(str::to_string)
            })
            .unwrap_or_else(|| body.to_string());
        match status {
            401 | 403 => BackendError::Auth(detail),
            429 => BackendError::RateLimit(5),
            _ => BackendError::ProviderStatus {
                status,
                body: detail,
            },
        }
    }

    fn file_part(&self, filename: &str, bytes: &[u8]) -> reqwest::multipart::Part {
        reqwest::multipart::Part::bytes(bytes.to_vec())
            .file_name(filename.to_string())
            .mime_str("application/octet-stream")
            .unwrap_or_else(|_| reqwest::multipart::Part::bytes(bytes.to_vec()))
    }

    /// Transcribe audio bytes through `{base}/audio/transcriptions`.
    pub async fn transcribe(
        &self,
        filename: &str,
        bytes: &[u8],
    ) -> Result<AsrResult, BackendError> {
        if bytes.is_empty() {
            return Err(BackendError::Config("audio bytes are empty".to_string()));
        }
        let form = reqwest::multipart::Form::new()
            .text("model", self.asr_model.clone())
            .part("file", self.file_part(filename, bytes));
        let url = format!("{}/audio/transcriptions", self.base_url);
        let response = self
            .client
            .post(&url)
            .bearer_auth(&self.api_key)
            .multipart(form)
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
        let body = response.text().await.unwrap_or_default();
        if !(200..300).contains(&status) {
            return Err(self.map_status(status, &body));
        }
        let value: Value = serde_json::from_str(&body)
            .map_err(|e| BackendError::Parse(format!("audio transcriptions response: {e}")))?;
        let duration_ms = value
            .get("duration_ms")
            .and_then(|d| d.as_u64())
            .or_else(|| {
                value
                    .get("duration")
                    .and_then(|d| d.as_f64())
                    .map(|secs| (secs * 1000.0).round() as u64)
            });
        Ok(AsrResult {
            text: value
                .get("text")
                .and_then(|t| t.as_str())
                .unwrap_or_default()
                .to_string(),
            duration_ms,
        })
    }

    /// Synthesize speech through `{base}/audio/speech`.
    pub async fn synthesize(
        &self,
        text: &str,
        voice_id: Option<&str>,
        format: Option<&str>,
    ) -> Result<Vec<u8>, BackendError> {
        if text.trim().is_empty() {
            return Err(BackendError::Config("TTS text is empty".to_string()));
        }
        let voice = voice_id
            .map(str::trim)
            .filter(|v| !v.is_empty())
            .unwrap_or(&self.tts_voice);
        let response_format = format
            .map(str::trim)
            .filter(|f| !f.is_empty())
            .unwrap_or("wav");
        let body = serde_json::json!({
            "model": self.tts_model,
            "input": text,
            "voice": voice,
            "response_format": response_format,
        });
        let url = format!("{}/audio/speech", self.base_url);
        let response = self
            .client
            .post(&url)
            .bearer_auth(&self.api_key)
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
        if !(200..300).contains(&status) {
            let body = response.text().await.unwrap_or_default();
            return Err(self.map_status(status, &body));
        }
        response
            .bytes()
            .await
            .map(|b| b.to_vec())
            .map_err(|e| BackendError::Transport(e.to_string()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn audio_api_base_normalizes_known_providers() {
        assert_eq!(
            audio_api_base("https://dashscope.aliyuncs.com/compatible-mode/v1/"),
            "https://dashscope.aliyuncs.com/compatible-mode/v1"
        );
        assert_eq!(
            audio_api_base("https://open.bigmodel.cn/api/coding/paas/v4"),
            "https://open.bigmodel.cn/api/paas/v4"
        );
        assert_eq!(
            audio_api_base("https://api.minimaxi.com"),
            "https://api.minimaxi.com/v1"
        );
        assert_eq!(
            audio_api_base("https://api.kimi.com/coding"),
            "https://api.kimi.com/coding/v1"
        );
    }
}
