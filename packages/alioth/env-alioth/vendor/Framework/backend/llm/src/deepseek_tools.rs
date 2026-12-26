//! DeepSeek 工具型 API（OCR / ASR / TTS / Search / Fetch / Files）。
//!
//! 与对话协议解耦：这些端点只做「字节/文本 → 文本/音频」的确定性转换，不走 `LlmBackend`。
//! 仅在 **provider = DeepSeek** 时可用（其它 provider 保留各自既有链路；见
//! [`crate::LlmService::deepseek_tools`]）。官方文档 2026-11-13：
//! - OCR `POST {base}/v1/tools/ocr`（multipart：`purpose` + `file`）
//! - ASR `POST {base}/v1/tools/asr`（multipart：`file`）
//! - TTS `POST {base}/v1/tools/tts`（JSON：`text`/`voice_id`/`format`）
//! - Search `POST {base}/v1/tools/search` / Fetch `POST {base}/v1/tools/fetch`（JSON）
//! - Files `POST {base}/files`（multipart：`purpose` + `file`）

use serde_json::Value;

use super::BackendError;

const DEFAULT_BASE_URL: &str = "https://api.deepseek.com";

/// DeepSeek 工具端点客户端（复用 provider 的 key/base_url/timeout）。
#[derive(Clone)]
pub struct DeepSeekTools {
    client: reqwest::Client,
    base_url: String,
    api_key: String,
    timeout_seconds: u64,
}

/// OCR 单页结果
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OcrPage {
    pub index: u32,
    pub text: String,
    /// `stop` = 完整；`length` = 达输出上限被截断
    pub finish_reason: Option<String>,
}

/// OCR 结果（按页）
#[derive(Debug, Clone, Default)]
pub struct OcrResult {
    pub id: String,
    pub page_count: u32,
    pub pages: Vec<OcrPage>,
}

impl OcrResult {
    /// 全部页面文本（页间以换行拼接；调用方负责 PDF 头/空页过滤）
    pub fn text(&self) -> String {
        self.pages
            .iter()
            .map(|p| p.text.as_str())
            .collect::<Vec<_>>()
            .join("\n")
    }
}

/// ASR 结果
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AsrResult {
    pub text: String,
    pub duration_ms: Option<u64>,
}

/// 搜索结果条目
#[derive(Debug, Clone, Default)]
pub struct SearchResult {
    pub title: String,
    pub url: String,
    pub snippet: String,
    pub summary: String,
    pub content: String,
    pub site_name: Option<String>,
    pub date: Option<String>,
    pub authority: Option<i64>,
    pub rerank_score: Option<f64>,
}

/// Fetch 结果（Markdown）
#[derive(Debug, Clone, Default)]
pub struct FetchedPage {
    pub title: String,
    pub content: String,
}

/// Files 上传结果
#[derive(Debug, Clone, Default)]
pub struct UploadedFile {
    pub id: String,
    pub filename: Option<String>,
    pub purpose: Option<String>,
}

impl DeepSeekTools {
    pub fn new(
        api_key: &str,
        base_url: Option<&str>,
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
            base_url: base_url.unwrap_or(DEFAULT_BASE_URL).to_string(),
            api_key: api_key.to_string(),
            timeout_seconds,
        })
    }

    /// `{base}` 归一（剥离 `/v1`、`/beta` 尾巴，避免 `/v1/v1/...`）
    fn base(&self) -> String {
        self.base_url
            .trim_end_matches('/')
            .trim_end_matches("/beta")
            .trim_end_matches("/v1")
            .trim_end_matches("/anthropic")
            .to_string()
    }

    fn map_status(&self, status: u16, body: &str) -> BackendError {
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
            429 => BackendError::RateLimit(5),
            _ => BackendError::ProviderStatus {
                status,
                body: detail,
            },
        }
    }

    async fn post_multipart(
        &self,
        path: &str,
        form: reqwest::multipart::Form,
    ) -> Result<Value, BackendError> {
        let url = format!("{}{}", self.base(), path);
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
            .map_err(|e| BackendError::Parse(format!("{} response: {}", path, e)))?;
        // 200 但识别失败（OCR 文档：开始识别后状态已 200，错误对象在 body）
        if let Some(err) = value.get("error") {
            let msg = err
                .get("message")
                .and_then(|m| m.as_str())
                .unwrap_or("tool endpoint error");
            return Err(BackendError::Upstream(msg.to_string()));
        }
        Ok(value)
    }

    /// 低层 JSON POST（协议实现方的传输缝）：只做 HTTP/认证/超时；路径与报文由调用方决定。
    pub async fn post_json(&self, path: &str, body: &Value) -> Result<Value, BackendError> {
        let url = format!("{}{}", self.base(), path);
        let response = self
            .client
            .post(&url)
            .bearer_auth(&self.api_key)
            .json(body)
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
        let text = response.text().await.unwrap_or_default();
        if !(200..300).contains(&status) {
            return Err(self.map_status(status, &text));
        }
        serde_json::from_str(&text)
            .map_err(|e| BackendError::Parse(format!("{} response: {}", path, e)))
    }

    fn file_part(&self, filename: &str, mime: &str, bytes: &[u8]) -> reqwest::multipart::Part {
        reqwest::multipart::Part::bytes(bytes.to_vec())
            .file_name(filename.to_string())
            .mime_str(mime)
            .unwrap_or_else(|_| reqwest::multipart::Part::bytes(bytes.to_vec()))
    }

    /// OCR：按页识别 PDF/Word/PPT/图片。`purpose` = `text_recognition`（仅文字）或
    /// `rich_layout_recognition`（含版面图）。
    pub async fn ocr(
        &self,
        filename: &str,
        mime: &str,
        bytes: &[u8],
        purpose: &str,
    ) -> Result<OcrResult, BackendError> {
        if !matches!(purpose, "text_recognition" | "rich_layout_recognition") {
            return Err(BackendError::Config(format!(
                "OCR purpose 非法: {purpose}（仅 text_recognition / rich_layout_recognition）"
            )));
        }
        // 上游要求 purpose 字段先于 file
        let form = reqwest::multipart::Form::new()
            .text("purpose", purpose.to_string())
            .part("file", self.file_part(filename, mime, bytes));
        let value = self.post_multipart("/v1/tools/ocr", form).await?;
        Ok(parse_ocr(&value))
    }

    /// ASR：16-bit PCM WAV / Ogg Opus → 转写文本（语言自动识别）。
    pub async fn asr(&self, filename: &str, bytes: &[u8]) -> Result<AsrResult, BackendError> {
        let form = reqwest::multipart::Form::new().part(
            "file",
            self.file_part(filename, "application/octet-stream", bytes),
        );
        let value = self.post_multipart("/v1/tools/asr", form).await?;
        Ok(AsrResult {
            text: value
                .get("text")
                .and_then(|t| t.as_str())
                .unwrap_or_default()
                .to_string(),
            duration_ms: value.get("duration_ms").and_then(|d| d.as_u64()),
        })
    }

    /// TTS：完整文本 → 音频字节（`wav` 默认 / `pcm` 24kHz 16-bit mono）。
    pub async fn tts(
        &self,
        text: &str,
        voice_id: Option<&str>,
        format: Option<&str>,
    ) -> Result<Vec<u8>, BackendError> {
        if text.trim().is_empty() {
            return Err(BackendError::Config("TTS 文本不得为空".to_string()));
        }
        let mut body = serde_json::json!({ "text": text });
        if let Some(voice) = voice_id {
            body["voice_id"] = serde_json::json!(voice);
        }
        if let Some(fmt) = format {
            body["format"] = serde_json::json!(fmt);
        }
        let url = format!("{}/v1/tools/tts", self.base());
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

    /// Search：查询 → 结构化结果（`need_content` 控制是否带正文）。
    pub async fn search(
        &self,
        query: &str,
        count: Option<u32>,
        need_content: bool,
    ) -> Result<Vec<SearchResult>, BackendError> {
        if query.trim().is_empty() {
            return Err(BackendError::Config("search query 不得为空".to_string()));
        }
        let mut body = serde_json::json!({
            "query": query,
            "need_content": need_content,
        });
        if let Some(count) = count {
            body["count"] = serde_json::json!(count.clamp(1, 50));
        }
        let value = self.post_json("/v1/tools/search", &body).await?;
        Ok(value
            .get("results")
            .and_then(|r| r.as_array())
            .map(|arr| arr.iter().map(parse_search_result).collect())
            .unwrap_or_default())
    }

    /// Fetch：单页 → Markdown。
    pub async fn fetch(&self, url: &str) -> Result<FetchedPage, BackendError> {
        let value = self
            .post_json("/v1/tools/fetch", &serde_json::json!({ "url": url }))
            .await?;
        Ok(FetchedPage {
            title: value
                .get("title")
                .and_then(|t| t.as_str())
                .unwrap_or_default()
                .to_string(),
            content: value
                .get("content")
                .and_then(|c| c.as_str())
                .unwrap_or_default()
                .to_string(),
        })
    }

    /// Files 上传：返回 `file_id`（文档 purpose 会在上传期完成解析）。
    pub async fn upload_file(
        &self,
        filename: &str,
        mime: &str,
        bytes: &[u8],
        purpose: &str,
    ) -> Result<UploadedFile, BackendError> {
        let form = reqwest::multipart::Form::new()
            .text("purpose", purpose.to_string())
            .part("file", self.file_part(filename, mime, bytes));
        let value = self.post_multipart("/files", form).await?;
        Ok(UploadedFile {
            id: value
                .get("id")
                .and_then(|i| i.as_str())
                .unwrap_or_default()
                .to_string(),
            filename: value
                .get("filename")
                .and_then(|f| f.as_str())
                .map(str::to_string),
            purpose: value
                .get("purpose")
                .and_then(|p| p.as_str())
                .map(str::to_string),
        })
    }
}

fn parse_ocr(value: &Value) -> OcrResult {
    let pages = value
        .get("pages")
        .and_then(|p| p.as_array())
        .map(|arr| {
            arr.iter()
                .map(|p| OcrPage {
                    index: p.get("index").and_then(|i| i.as_u64()).unwrap_or(0) as u32,
                    text: p
                        .get("text")
                        .and_then(|t| t.as_str())
                        .unwrap_or_default()
                        .to_string(),
                    finish_reason: p
                        .get("finish_reason")
                        .and_then(|f| f.as_str())
                        .map(str::to_string),
                })
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    OcrResult {
        id: value
            .get("id")
            .and_then(|i| i.as_str())
            .unwrap_or_default()
            .to_string(),
        page_count: value
            .get("page_count")
            .and_then(|c| c.as_u64())
            .unwrap_or(pages.len() as u64) as u32,
        pages,
    }
}

fn parse_search_result(v: &Value) -> SearchResult {
    SearchResult {
        title: v
            .get("title")
            .and_then(|t| t.as_str())
            .unwrap_or_default()
            .to_string(),
        url: v
            .get("url")
            .and_then(|u| u.as_str())
            .unwrap_or_default()
            .to_string(),
        snippet: v
            .get("snippet")
            .and_then(|s| s.as_str())
            .unwrap_or_default()
            .to_string(),
        summary: v
            .get("summary")
            .and_then(|s| s.as_str())
            .unwrap_or_default()
            .to_string(),
        content: v
            .get("content")
            .and_then(|c| c.as_str())
            .unwrap_or_default()
            .to_string(),
        site_name: v
            .get("site_name")
            .and_then(|s| s.as_str())
            .map(str::to_string),
        date: v.get("date").and_then(|d| d.as_str()).map(str::to_string),
        authority: v.get("authority").and_then(|a| a.as_i64()),
        rerank_score: v.get("rerank_score").and_then(|r| r.as_f64()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn tools() -> DeepSeekTools {
        DeepSeekTools::new("k", None, 30).expect("tools")
    }

    #[test]
    fn base_normalizes_v1_beta_anthropic_suffixes() {
        let b = |url: &str| DeepSeekTools::new("k", Some(url), 5).unwrap().base();
        assert_eq!(b("https://api.deepseek.com"), "https://api.deepseek.com");
        assert_eq!(b("https://api.deepseek.com/v1"), "https://api.deepseek.com");
        assert_eq!(
            b("https://api.deepseek.com/beta"),
            "https://api.deepseek.com"
        );
        assert_eq!(
            b("https://api.deepseek.com/anthropic/"),
            "https://api.deepseek.com"
        );
    }

    #[test]
    fn empty_key_is_rejected() {
        assert!(DeepSeekTools::new("", None, 5).is_err());
    }

    #[test]
    fn ocr_parsing_maps_pages_and_text() {
        let v = json!({
            "id": "ocr-1", "page_count": 2,
            "pages": [
                {"index": 0, "text": "一", "finish_reason": "stop"},
                {"index": 1, "text": "二", "finish_reason": "length"}
            ]
        });
        let r = parse_ocr(&v);
        assert_eq!(r.id, "ocr-1");
        assert_eq!(r.page_count, 2);
        assert_eq!(r.pages[1].finish_reason.as_deref(), Some("length"));
        assert_eq!(r.text(), "一\n二");
    }

    #[test]
    fn search_result_parsing_tolerates_nulls() {
        let v = json!({
            "title": "T", "url": "https://a", "snippet": "s", "summary": "m",
            "content": "", "site_name": null, "date": null, "authority": 3,
            "rerank_score": 2.5
        });
        let r = parse_search_result(&v);
        assert_eq!(r.title, "T");
        assert_eq!(r.site_name, None);
        assert_eq!(r.authority, Some(3));
        assert_eq!(r.rerank_score, Some(2.5));
    }

    #[test]
    fn invalid_ocr_purpose_is_rejected_before_network() {
        let rt = tokio::runtime::Runtime::new().unwrap();
        let err = rt
            .block_on(tools().ocr("a.pdf", "application/pdf", b"x", "bogus"))
            .unwrap_err();
        assert!(matches!(err, BackendError::Config(_)));
    }

    #[test]
    fn empty_tts_text_is_rejected() {
        let rt = tokio::runtime::Runtime::new().unwrap();
        let err = rt.block_on(tools().tts("  ", None, None)).unwrap_err();
        assert!(matches!(err, BackendError::Config(_)));
    }
}
