//! OCR sidecar 客户端（Framework 能力；`env_config` code `integration:ocr` 驱动）。
//!
//! - 配置源 = `isahl."zc_id_prot-env_config"`（复用 `env_config`，无专项 ocr_config 表）；
//! - 启动/首次使用时探测每个候选 sidecar 的 `/capabilities`，按 `accuracy_score` 选路；
//! - 选路结果进程内缓存；sidecar 重启/换模型后经 `/ocr/reload` 或进程重启刷新；
//! - 无可用引擎 => `ServiceUnavailable`（503），绝不返回空识别结果。
//!
//! sidecar 契约见 `Pre-Proc/WZ/tools/ocr-sidecar-rs/README.md`。

use base64::Engine as _;
use common::AliothError as ApiError;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sqlx::PgPool;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::RwLock;

/// `env_config` 行 code（复用现有配置表，不新建专项 ocr_config）。
pub const OCR_CONFIG_CODE: &str = "integration:ocr";

const DEFAULT_TIMEOUT_MS: u64 = 30_000;
const DEFAULT_PROBE_TIMEOUT_MS: u64 = 2_000;

fn default_true() -> bool {
    true
}
fn default_timeout_ms() -> u64 {
    DEFAULT_TIMEOUT_MS
}
fn default_probe_timeout_ms() -> u64 {
    DEFAULT_PROBE_TIMEOUT_MS
}

/// `env_config.settings`（code `integration:ocr`）的结构。
#[derive(Debug, Clone, Deserialize)]
pub struct OcrSettings {
    #[serde(default = "default_true")]
    pub enabled: bool,
    /// 准确率优先（默认）；false 时按候选 priority 取首个可用。
    #[serde(default = "default_true")]
    pub accuracy_first: bool,
    #[serde(default = "default_timeout_ms")]
    pub timeout_ms: u64,
    #[serde(default = "default_probe_timeout_ms")]
    pub probe_timeout_ms: u64,
    /// 识别不可用时是否阻止业务启动（当前语义：false 时业务照常启动，OCR 端点返回 503）。
    #[serde(default)]
    pub required: bool,
    /// 单候选简写（与 candidates 二选一）。
    #[serde(default)]
    pub endpoint: Option<String>,
    #[serde(default)]
    pub token: Option<String>,
    #[serde(default)]
    pub candidates: Vec<CandidateEndpoint>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct CandidateEndpoint {
    pub id: String,
    pub endpoint: String,
    #[serde(default)]
    pub token: Option<String>,
    #[serde(default)]
    pub priority: i32,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct ResolvedRouteInfo {
    pub engine: String,
    pub model: String,
    pub device: String,
    #[serde(default)]
    pub accuracy_score: f64,
    #[serde(default)]
    pub warmup_ms: u64,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct Capabilities {
    #[serde(default)]
    pub service: String,
    #[serde(default)]
    pub accuracy_first: bool,
    #[serde(default)]
    pub host: Value,
    #[serde(default)]
    pub devices: Vec<Value>,
    #[serde(default)]
    pub engines: Vec<Value>,
    #[serde(default)]
    pub models: Vec<Value>,
    #[serde(default)]
    pub resolved: Option<ResolvedRouteInfo>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct OcrPage {
    #[serde(default)]
    pub width: u32,
    #[serde(default)]
    pub height: u32,
    #[serde(default)]
    pub lines: Vec<Value>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct OcrDocument {
    pub engine: String,
    pub model: String,
    pub device: String,
    #[serde(default)]
    pub accuracy_score: f64,
    #[serde(default)]
    pub elapsed_ms: u64,
    #[serde(default)]
    pub pages: Vec<OcrPage>,
    #[serde(default)]
    pub fields: Value,
}

#[derive(Debug, Clone)]
pub struct ResolvedRoute {
    pub candidate: CandidateEndpoint,
    pub capabilities: Capabilities,
}

/// 进程级客户端（每次 handler 构造成本低；解析结果缓存在实例内）。
pub struct OcrClient {
    http: reqwest::Client,
    settings: OcrSettings,
    resolved: RwLock<Option<Arc<ResolvedRoute>>>,
}

static GLOBAL_CLIENT: std::sync::LazyLock<RwLock<Option<Arc<OcrClient>>>> =
    std::sync::LazyLock::new(|| RwLock::new(None));

fn global_slot() -> &'static RwLock<Option<Arc<OcrClient>>> {
    &GLOBAL_CLIENT
}

/// 进程级共享客户端（首次构造后缓存；选路结果随之缓存）。
pub async fn shared(pool: &PgPool) -> Result<Arc<OcrClient>, ApiError> {
    if let Some(client) = global_slot().read().await.clone() {
        return Ok(client);
    }
    let client = Arc::new(OcrClient::from_pool(pool).await?);
    *global_slot().write().await = Some(client.clone());
    Ok(client)
}

/// 丢弃旧客户端并重新装载配置（sidecar 换模型/换设备/改端点后使用）。
pub async fn reload_shared(pool: &PgPool) -> Result<Arc<OcrClient>, ApiError> {
    let client = Arc::new(OcrClient::from_pool(pool).await?);
    *global_slot().write().await = Some(client.clone());
    client.resolve().await?;
    Ok(client)
}

/// 启动期预热：构造客户端并完成一次选路（失败向上返回，由组合根决定是否阻断）。
pub async fn warmup(pool: &PgPool) -> Result<(), ApiError> {
    let client = shared(pool).await?;
    client.resolve().await?;
    Ok(())
}

impl OcrClient {
    /// 从 `env_config`（code `integration:ocr`）取生效配置。
    pub async fn from_pool(pool: &PgPool) -> Result<Self, ApiError> {
        let raw = common::platform_config::get_json(pool, OCR_CONFIG_CODE)
            .await
            .map_err(ApiError::from_sqlx)?;
        let Some(raw) = raw else {
            return Err(ApiError::ServiceUnavailable(format!(
                "OCR 未配置：env_config code='{OCR_CONFIG_CODE}' 无生效行"
            )));
        };
        let settings: OcrSettings = serde_json::from_value(raw)
            .map_err(|e| ApiError::Internal(format!("OCR 配置解析失败: {e}")))?;
        if !settings.enabled {
            return Err(ApiError::ServiceUnavailable("OCR 配置已禁用".into()));
        }

        let http = reqwest::Client::builder()
            .timeout(Duration::from_millis(settings.timeout_ms))
            .build()
            .map_err(|e| ApiError::Internal(format!("OCR HTTP 客户端构造失败: {e}")))?;
        Ok(Self {
            http,
            settings,
            resolved: RwLock::new(None),
        })
    }

    pub fn settings(&self) -> &OcrSettings {
        &self.settings
    }

    /// 选路（进程内缓存）。准确率优先时取最高 `accuracy_score`；否则按 priority 首个可用。
    pub async fn resolve(&self) -> Result<Arc<ResolvedRoute>, ApiError> {
        if let Some(route) = self.resolved.read().await.clone() {
            return Ok(route);
        }
        let mut guard = self.resolved.write().await;
        if let Some(route) = guard.clone() {
            return Ok(route);
        }

        let mut candidates = self.candidates()?;
        candidates.sort_by_key(|candidate| candidate.priority);

        let mut best: Option<(Arc<ResolvedRoute>, f64)> = None;
        let mut failures: Vec<String> = Vec::new();
        for candidate in candidates {
            match self.probe(&candidate).await {
                Ok(capabilities) => {
                    let score = capabilities
                        .resolved
                        .as_ref()
                        .map(|resolved| resolved.accuracy_score)
                        .unwrap_or(0.0);
                    let route = Arc::new(ResolvedRoute {
                        candidate: candidate.clone(),
                        capabilities,
                    });
                    if !self.settings.accuracy_first {
                        best = Some((route, score));
                        break;
                    }
                    if best
                        .as_ref()
                        .map(|(_, current)| score > *current)
                        .unwrap_or(true)
                    {
                        best = Some((route, score));
                    }
                }
                Err(reason) => failures.push(format!("{}: {reason}", candidate.id)),
            }
        }

        let Some((route, _)) = best else {
            let detail = if failures.is_empty() {
                "未配置候选端点".to_string()
            } else {
                failures.join("; ")
            };
            return Err(ApiError::ServiceUnavailable(format!(
                "无可用 OCR sidecar：{detail}"
            )));
        };

        if let Some(resolved) = route.capabilities.resolved.as_ref() {
            log::info!(
                "[ocr] resolved endpoint={} engine={} model={} device={} accuracy={:.4}",
                route.candidate.id,
                resolved.engine,
                resolved.model,
                resolved.device,
                resolved.accuracy_score
            );
        }
        *guard = Some(route.clone());
        Ok(route)
    }

    /// 强制重新选路（sidecar 换模型/换设备后由运维端点触发）。
    pub async fn reload(&self) -> Result<Arc<ResolvedRoute>, ApiError> {
        *self.resolved.write().await = None;
        self.resolve().await
    }

    /// 识别单页图像并返回结构化字段（默认按发票类型，兼容既有调用方）。
    pub async fn recognize(
        &self,
        image: &[u8],
        mime: &str,
        image_no: &str,
    ) -> Result<OcrDocument, ApiError> {
        self.recognize_document(image, mime, image_no, "invoice")
            .await
    }

    /// 按业务单据类型识别（`invoice` / 证件类型码，透传 sidecar `/recognize` 的
    /// `document_type` 字段；磅单/保单等专用抽取仍走各自子端点，不在此冒充同构）。
    pub async fn recognize_document(
        &self,
        image: &[u8],
        mime: &str,
        image_no: &str,
        document_type: &str,
    ) -> Result<OcrDocument, ApiError> {
        if image.is_empty() {
            return Err(ApiError::BadRequest("图像为空".into()));
        }
        let route = self.resolve().await?;
        let payload = json!({
            "image_base64": base64::engine::general_purpose::STANDARD.encode(image),
            "mime": mime,
            "image_no": image_no,
            "document_type": document_type,
        });
        let url = format!(
            "{}/recognize",
            route.candidate.endpoint.trim_end_matches('/')
        );
        let mut request = self.http.post(&url).json(&payload);
        if let Some(token) = route
            .candidate
            .token
            .as_ref()
            .or(self.settings.token.as_ref())
        {
            request = request.header("X-OCR-Token", token);
        }
        let response = request.send().await.map_err(|e| {
            ApiError::ServiceUnavailable(format!("OCR sidecar 调用失败（{url}）: {e}"))
        })?;
        let status = response.status();
        let body = response.text().await.unwrap_or_default();
        if !status.is_success() {
            return Err(match status.as_u16() {
                400 => {
                    ApiError::BadRequest(format!("OCR sidecar 拒绝请求: {}", truncate(&body, 500)))
                }
                401 | 403 => {
                    ApiError::Forbidden(format!("OCR sidecar 鉴权失败: {}", truncate(&body, 500)))
                }
                503 => ApiError::ServiceUnavailable(format!(
                    "OCR sidecar 无可用引擎: {}",
                    truncate(&body, 500)
                )),
                _ => ApiError::External {
                    subsystem: "ocr-sidecar".into(),
                    message: format!("HTTP {status}: {}", truncate(&body, 500)),
                },
            });
        }
        serde_json::from_str::<OcrDocument>(&body).map_err(|e| {
            ApiError::Internal(format!(
                "OCR 响应解析失败: {e}; body={}",
                truncate(&body, 500)
            ))
        })
    }

    /// 路由状态（运维/前端只读）。
    pub async fn status(&self) -> Result<Value, ApiError> {
        let route = self.resolve().await?;
        Ok(json!({
            "endpoint": route.candidate.endpoint,
            "accuracyFirst": self.settings.accuracy_first,
            "required": self.settings.required,
            "resolved": route.capabilities.resolved,
            "host": route.capabilities.host,
            "devices": route.capabilities.devices,
            "engines": route.capabilities.engines,
            "models": route.capabilities.models,
        }))
    }

    fn candidates(&self) -> Result<Vec<CandidateEndpoint>, ApiError> {
        if !self.settings.candidates.is_empty() {
            return Ok(self.settings.candidates.clone());
        }
        if let Some(endpoint) = self.settings.endpoint.as_ref() {
            if !endpoint.trim().is_empty() {
                return Ok(vec![CandidateEndpoint {
                    id: "default".into(),
                    endpoint: endpoint.clone(),
                    token: None,
                    priority: 0,
                }]);
            }
        }
        Err(ApiError::ServiceUnavailable(
            "OCR 配置无候选端点（settings.endpoint / settings.candidates）".into(),
        ))
    }

    async fn probe(&self, candidate: &CandidateEndpoint) -> Result<Capabilities, String> {
        let url = format!("{}/capabilities", candidate.endpoint.trim_end_matches('/'));
        let mut request = self
            .http
            .get(&url)
            .timeout(Duration::from_millis(self.settings.probe_timeout_ms));
        if let Some(token) = candidate.token.as_ref().or(self.settings.token.as_ref()) {
            request = request.header("X-OCR-Token", token);
        }
        let response = request.send().await.map_err(|e| format!("{url}: {e}"))?;
        if !response.status().is_success() {
            return Err(format!("{url}: HTTP {}", response.status()));
        }
        response
            .json::<Capabilities>()
            .await
            .map_err(|e| format!("{url}: 响应解析失败 {e}"))
    }
}

fn truncate(text: &str, limit: usize) -> String {
    let mut clipped: String = text.chars().take(limit).collect();
    if text.chars().count() > limit {
        clipped.push('…');
    }
    clipped
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn settings_defaults_are_accuracy_first() {
        let settings: OcrSettings = serde_json::from_value(json!({
            "endpoint": "http://127.0.0.1:19111"
        }))
        .expect("settings");
        assert!(settings.accuracy_first);
        assert!(settings.enabled);
        assert!(!settings.required);
        assert_eq!(settings.timeout_ms, DEFAULT_TIMEOUT_MS);
    }

    #[test]
    fn candidates_prefer_explicit_list() {
        let client = OcrClient {
            http: reqwest::Client::new(),
            settings: OcrSettings {
                enabled: true,
                accuracy_first: true,
                timeout_ms: 1000,
                probe_timeout_ms: 100,
                required: false,
                endpoint: Some("http://ignored".into()),
                token: None,
                candidates: vec![CandidateEndpoint {
                    id: "a".into(),
                    endpoint: "http://a".into(),
                    token: None,
                    priority: 1,
                }],
            },
            resolved: RwLock::new(None),
        };
        let candidates = client.candidates().expect("candidates");
        assert_eq!(candidates.len(), 1);
        assert_eq!(candidates[0].id, "a");
    }

    #[test]
    fn empty_candidates_is_service_unavailable() {
        let client = OcrClient {
            http: reqwest::Client::new(),
            settings: OcrSettings {
                enabled: true,
                accuracy_first: true,
                timeout_ms: 1000,
                probe_timeout_ms: 100,
                required: false,
                endpoint: None,
                token: None,
                candidates: vec![],
            },
            resolved: RwLock::new(None),
        };
        assert!(matches!(
            client.candidates(),
            Err(ApiError::ServiceUnavailable(_))
        ));
    }

    #[tokio::test]
    async fn resolves_and_recognizes_against_sidecar_contract() {
        use std::io::{Read, Write};
        use std::net::TcpListener;

        // 与 Rust sidecar 的 /capabilities + /recognize 同形响应；验证客户端零改动兼容。
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
        let addr = listener.local_addr().expect("addr");
        let server = std::thread::spawn(move || {
            for _ in 0..2 {
                let (mut stream, _) = listener.accept().expect("accept");
                let mut buf = [0u8; 8192];
                let read = stream.read(&mut buf).expect("read");
                let request = String::from_utf8_lossy(&buf[..read]);
                let body = if request.starts_with("GET /capabilities") {
                    r#"{"service":"wz-ocr-sidecar-rs","accuracy_first":true,"devices":["cpu"],"models":[{"id":"ppocr-v5-server","accuracy_prior":0.965,"devices":["cpu"]}],"resolved":{"engine":"paddleocr-rs","model":"ppocr-v5-server","device":"cpu","accuracy_score":0.965,"warmup_ms":10,"rejected":[]}}"#
                } else {
                    r#"{"engine":"paddleocr-rs","model":"ppocr-v5-server","device":"cpu","accuracy_score":0.965,"elapsed_ms":12,"pages":[{"width":100,"height":100,"lines":[]}],"fields":{"invoice_no":"12345678","items":[]}}"#
                };
                let response = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                );
                stream.write_all(response.as_bytes()).expect("write");
            }
        });

        let client = OcrClient {
            http: reqwest::Client::new(),
            settings: OcrSettings {
                enabled: true,
                accuracy_first: true,
                timeout_ms: 2000,
                probe_timeout_ms: 2000,
                required: false,
                endpoint: Some(format!("http://{addr}")),
                token: None,
                candidates: vec![],
            },
            resolved: RwLock::new(None),
        };
        let document = client
            .recognize(b"fake-image", "image/png", "WZYF001")
            .await
            .expect("recognize");
        assert_eq!(document.model, "ppocr-v5-server");
        assert_eq!(document.device, "cpu");
        assert_eq!(document.fields["invoice_no"], "12345678");
        let status = client.status().await.expect("status");
        assert_eq!(status["models"][0]["id"], "ppocr-v5-server");
        server.join().expect("server");
    }
}
