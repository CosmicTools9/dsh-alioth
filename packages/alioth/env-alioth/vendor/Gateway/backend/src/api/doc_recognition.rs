//! 文档识别服务端点（doc-recognition，Framework 基础能力的 Gateway 接入面）。
//!
//! 用户裁决（2026-09-16）：**OA 等外部门户不接大模型**——识别/转换/类型提取能力
//! 嵌合于 Framework（`doc-recognition` crate），LLM 接入点复用 Gateway：
//! 能力逻辑在 crate（收注入的 `LlmService`，配置源无关——Meta 多模态可同源消费），
//! 本模块只做 HTTP 组合：`X-Service-Key` 服务身份（fail-closed，先例
//! `transport-operations::carrier_portal::verify_service_key`）→ base64 文件 →
//! 转换（PDF 文本层）→ 类别白名单（`zc_id_cate-certification` 活动行——企业类目
//! 落库后自动纳入）→ LLM 结构化（`DbLlmConfigAdapter` 解析 `LlmService`：DB 优先 env 兜底）。
//!
//! 消费方：OA 门户证照制式分析（`POST /api/external/subject/mine/certificates/analyze`
//! 转调本端点）。

use actix_web::{web, HttpRequest, HttpResponse};
use base64::Engine;
use log::{error, warn};
use serde::Deserialize;
use sqlx::PgPool;

use crate::api::chat_sessions::turn;

/// base64 载荷上限：解后 10MB → 编码后约 13.4MB，取 16MB（同 OA documents 上限先例量级）。
const MAX_B64_BYTES: usize = 16 * 1024 * 1024;

#[derive(Debug, Deserialize)]
pub struct AnalyzeRequest {
    /// 证书 PDF 文件内容（base64 标准编码）
    pub file_base64: String,
}

/// 共享密钥校验（fail-closed，照 `transport-operations::carrier_portal` 同形）。
///
/// Err = boxed 响应：`HttpResponse` 直接作 `Err` 会撑大每个 `Result`（128B，
/// `clippy::result_large_err`）；Box 后 8B，调用方解引用即原响应（语义不变）。
fn verify_service_key(req: &HttpRequest) -> Result<(), Box<HttpResponse>> {
    let expected = std::env::var("PLATFORM_SERVICE_KEY")
        .ok()
        .filter(|k| !k.is_empty());
    let Some(expected) = expected else {
        return Err(Box::new(HttpResponse::Unauthorized().json(
            serde_json::json!({
                "code": "SERVICE_KEY_UNCONFIGURED",
                "message": "PLATFORM_SERVICE_KEY 未配置——识别服务拒绝（fail-closed）",
            }),
        )));
    };
    let provided = req
        .headers()
        .get("x-service-key")
        .and_then(|v| v.to_str().ok());
    match provided {
        Some(k) if k == expected => Ok(()),
        _ => Err(Box::new(HttpResponse::Unauthorized().json(
            serde_json::json!({ "code": "INVALID_SERVICE_KEY", "message": "Invalid service key" }),
        ))),
    }
}

/// POST /api/service/doc-recognition/analyze — 证照制式分析（服务间；不落库）。
async fn analyze(
    req: HttpRequest,
    pool: web::Data<PgPool>,
    body: web::Json<AnalyzeRequest>,
) -> HttpResponse {
    if let Err(resp) = verify_service_key(&req) {
        return *resp;
    }
    if body.file_base64.len() > MAX_B64_BYTES {
        return HttpResponse::BadRequest()
            .json(serde_json::json!({ "code": "TOO_LARGE", "message": "文件超过 10MB 上限" }));
    }
    let bytes = match base64::engine::general_purpose::STANDARD.decode(body.file_base64.trim()) {
        Ok(b) => b,
        Err(e) => return HttpResponse::BadRequest().json(
            serde_json::json!({ "code": "BAD_BASE64", "message": format!("base64 解码失败: {e}") }),
        ),
    };
    if bytes.is_empty() {
        return HttpResponse::BadRequest()
            .json(serde_json::json!({ "code": "EMPTY_FILE", "message": "文件内容为空" }));
    }

    // 转换：PDF → 文本层（扫描件无文本层显式 400）
    let (text, truncated) = match doc_recognition::extract_pdf_text(&bytes) {
        Ok(out) => out,
        Err(e) => {
            return HttpResponse::BadRequest()
                .json(serde_json::json!({ "code": "NO_TEXT_LAYER", "message": e.to_string() }))
        }
    };

    // 类别白名单（活动行；企业类目 A3② 落库后自动纳入）
    let whitelist: Vec<(String, String)> = match sqlx::query_as(
        r#"SELECT code, notice FROM isahl."zc_id_cate-certification"
           WHERE deleted_at IS NULL AND code IS NOT NULL ORDER BY code"#,
    )
    .fetch_all(pool.get_ref())
    .await
    {
        Ok(rows) => rows,
        Err(e) => {
            error!("识别白名单查询失败: {e}");
            return HttpResponse::InternalServerError()
                .json(serde_json::json!({ "code": "DB_ERROR" }));
        }
    };

    // LLM 接入点（turn seam 单入口：llm::assist 单实现；不可用 fail-closed）
    let service = match turn::load_llm(pool.get_ref()).await {
        Ok(s) => s,
        Err(e) => {
            let msg = e.to_string();
            warn!("识别服务 LLM 配置不可用: {msg}");
            return HttpResponse::ServiceUnavailable().json(serde_json::json!({
                "code": "LLM_NOT_CONFIGURED",
                "message": format!("LLM 配置不可用：{msg}"),
            }));
        }
    };

    match doc_recognition::structure_certificate(&service, &text, &whitelist).await {
        Ok(draft) => HttpResponse::Ok().json(serde_json::json!({
            "draft": draft,
            "warning": truncated.then(|| "证书文本过长已截断，请核对识别结果".to_string()),
        })),
        Err(e) => {
            error!("证书制式分析失败: {e}");
            // 失败面判定单源（change consolidate-authoring-channel）：结论由作者通道类型承载；
            // 响应形状保持既有对外契约（code=LLM_FAILED / 502）。
            let verdict = common::authoring::AuthoringVerdict::from_messages(
                "doc-recognition",
                vec![e.to_string()],
            );
            debug_assert!(
                verdict.is_blocking(),
                "单据成形失败 MUST 属整体性（阻断）问题"
            );
            let _ = verdict.into_http_error();
            HttpResponse::BadGateway().json(serde_json::json!({
                "code": "LLM_FAILED",
                "message": e.to_string(),
            }))
        }
    }
}

#[derive(Debug, Deserialize)]
pub struct OcrRecognizeRequest {
    pub image_base64: String,
    #[serde(default)]
    pub mime: Option<String>,
    #[serde(default)]
    pub image_no: Option<String>,
    /// 业务单据类型（缺省 `invoice`；`/recognize` 支持发票与证件类型码；磅单/保单走各自专用端点）。
    #[serde(default)]
    pub document_type: Option<String>,
}

/// GET /ocr/status — 当前 OCR 路由（引擎/模型/设备/准确率）。
async fn ocr_status(req: HttpRequest, pool: web::Data<PgPool>) -> HttpResponse {
    if let Err(resp) = verify_service_key(&req) {
        return *resp;
    }
    let client = match ocr::shared(pool.get_ref()).await {
        Ok(client) => client,
        Err(e) => return ocr_unavailable(e),
    };
    match client.status().await {
        Ok(status) => HttpResponse::Ok().json(status),
        Err(e) => ocr_unavailable(e),
    }
}

/// POST /ocr/recognize — 图像识别（返回 OcrDocument，含 fields）。
async fn ocr_recognize(
    req: HttpRequest,
    pool: web::Data<PgPool>,
    body: web::Json<OcrRecognizeRequest>,
) -> HttpResponse {
    if let Err(resp) = verify_service_key(&req) {
        return *resp;
    }
    if body.image_base64.len() > MAX_B64_BYTES {
        return HttpResponse::BadRequest()
            .json(serde_json::json!({ "code": "TOO_LARGE", "message": "图像超过 10MB 上限" }));
    }
    let bytes = match base64::engine::general_purpose::STANDARD.decode(body.image_base64.trim()) {
        Ok(bytes) => bytes,
        Err(e) => return HttpResponse::BadRequest().json(
            serde_json::json!({ "code": "BAD_BASE64", "message": format!("base64 解码失败: {e}") }),
        ),
    };
    if bytes.is_empty() {
        return HttpResponse::BadRequest()
            .json(serde_json::json!({ "code": "EMPTY_IMAGE", "message": "图像内容为空" }));
    }
    let client = match ocr::shared(pool.get_ref()).await {
        Ok(client) => client,
        Err(e) => return ocr_unavailable(e),
    };
    match client
        .recognize_document(
            &bytes,
            body.mime.as_deref().unwrap_or("image/png"),
            body.image_no.as_deref().unwrap_or(""),
            body.document_type.as_deref().unwrap_or("invoice"),
        )
        .await
    {
        Ok(document) => HttpResponse::Ok().json(document),
        Err(e) => ocr_unavailable(e),
    }
}

/// POST /ocr/reload — 重读 `env_config` 并重新探测 sidecar。
async fn ocr_reload(req: HttpRequest, pool: web::Data<PgPool>) -> HttpResponse {
    if let Err(resp) = verify_service_key(&req) {
        return *resp;
    }
    match ocr::reload_shared(pool.get_ref()).await {
        Ok(_) => HttpResponse::Ok().json(serde_json::json!({ "ok": true })),
        Err(e) => ocr_unavailable(e),
    }
}

fn ocr_unavailable(error: common::AliothError) -> HttpResponse {
    HttpResponse::ServiceUnavailable().json(serde_json::json!({
        "code": "OCR_UNAVAILABLE",
        "message": error.to_string(),
    }))
}

pub fn configure_routes(cfg: &mut web::ServiceConfig) {
    cfg.service(
        web::scope("/service/doc-recognition")
            // base64 载荷放宽（actix 默认 2MB 会拒收常见扫描件；仅此子域生效）
            .app_data(web::JsonConfig::default().limit(MAX_B64_BYTES))
            .service(web::resource("/analyze").route(web::post().to(analyze)))
            .service(web::resource("/ocr/status").route(web::get().to(ocr_status)))
            .service(web::resource("/ocr/recognize").route(web::post().to(ocr_recognize)))
            .service(web::resource("/ocr/reload").route(web::post().to(ocr_reload))),
    );
}
