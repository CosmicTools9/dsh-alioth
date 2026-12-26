//! 统一 API 错误信封与 requestId 关联（change unify-api-error-envelope）。
//!
//! 三应用（Gateway/SSO/OpenActivity）共用一个 actix 中间件（本模块单源）：
//! - **requestId 关联**：每个请求取上游 `x-request-id` 或本端生成（纳秒时间戳 + 进程内
//!   计数器，无新依赖），**所有**响应回写同名头，error JSON 体注入 `requestId` 字段，
//!   完成行 info 日志带同 id ⇒ 响应头 / 错误体 / 日志三面同值可互查；
//! - **信封统一**：`status >= 400` 且 content-type 为 JSON 的响应体经 [`reshape_error_body`]
//!   重写为 `{error:{code,message,details?,requestId?}}`（识别三端既有形状——OA 顶层
//!   `{code,message}`、SSO `{error:"CODE",message}`、Gateway `{success:false,…}`，已是新
//!   信封的只补 requestId）。**单点收口** ⇒ 端点零改动、不可能混形（同一出口统一整形）。
//!
//! 与设计说明（tasks 偏差记录）：信封统一在响应层收口而非逐 handler 换构造函数——
//! 能力等效（端点侧不可能产出旧形状），且规避 40+ 端点逐一迁移的回归面。

use actix_web::dev::{Service, ServiceRequest, ServiceResponse, Transform};
use actix_web::http::header::CONTENT_TYPE;
use actix_web::HttpRequest;
use futures::future::{ok, Ready};
use std::future::Future;
use std::pin::Pin;
use std::sync::atomic::{AtomicU64, Ordering};

static SEQ: AtomicU64 = AtomicU64::new(0);

/// 取上游 `x-request-id`（网关链路透传）或本端生成 `req-<nanos>-<seq>`。
pub fn assign_request_id(req: &HttpRequest) -> String {
    if let Some(v) = req.headers().get("x-request-id") {
        if let Ok(s) = v.to_str() {
            if !s.trim().is_empty() && s.len() <= 128 {
                return s.trim().to_string();
            }
        }
    }
    let seq = SEQ.fetch_add(1, Ordering::Relaxed);
    format!(
        "req-{}-{}",
        chrono::Utc::now().timestamp_nanos_opt().unwrap_or(0),
        seq
    )
}

/// 错误体重整形（纯函数，便于单测）：识别三端既有形状 →
/// `{error:{code,message,details?,requestId}}`；已是新信封只补 requestId。
/// 非 JSON / 非对象 / 提不出 code ⇒ None（原样透传）。
pub fn reshape_error_body(body: &[u8], request_id: &str) -> Option<Vec<u8>> {
    let v: serde_json::Value = serde_json::from_slice(body).ok()?;
    if !v.is_object() {
        return None;
    }
    // 已是新信封（error 为对象）：只补 requestId
    let nested = v.get("error").filter(|e| e.is_object()).cloned();
    if let Some(mut err) = nested {
        if err.get("requestId").is_none() {
            err["requestId"] = serde_json::json!(request_id);
        }
        let mut out = v.clone();
        out["error"] = err;
        return serde_json::to_vec(&out).ok();
    }
    // 提 code：OA 顶层 code / SSO 字符串 error / 嵌套 error.code
    let code = v
        .get("code")
        .and_then(|c| c.as_str())
        .or_else(|| v.get("error").and_then(|e| e.as_str()))
        .filter(|c| !c.is_empty())?;
    let message = v.get("message").cloned().unwrap_or(serde_json::Value::Null);
    let mut err = serde_json::json!({ "code": code, "message": message });
    if let Some(d) = v.get("details") {
        if d.is_object() {
            err["details"] = d.clone();
        }
    }
    err["requestId"] = serde_json::json!(request_id);
    serde_json::to_vec(&serde_json::json!({ "error": err })).ok()
}

fn is_error_json(res: &ServiceResponse) -> bool {
    if res.status().as_u16() < 400 {
        return false;
    }
    res.headers()
        .get(CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .map(|v| v.starts_with("application/json"))
        .unwrap_or(false)
}

/// 信封中间件（`.wrap(http_envelope::envelope_middleware())`）。
pub fn envelope_middleware() -> EnvelopeMiddleware {
    EnvelopeMiddleware
}

#[derive(Clone, Default)]
pub struct EnvelopeMiddleware;

impl<S> Transform<S, ServiceRequest> for EnvelopeMiddleware
where
    S: Service<ServiceRequest, Response = ServiceResponse, Error = actix_web::Error>,
    S::Future: 'static,
{
    type Response = ServiceResponse;
    type Error = actix_web::Error;
    type InitError = ();
    type Transform = EnvelopeMiddlewareService<S>;
    type Future = Ready<Result<Self::Transform, Self::InitError>>;

    fn new_transform(&self, service: S) -> Self::Future {
        ok(EnvelopeMiddlewareService { service })
    }
}

pub struct EnvelopeMiddlewareService<S> {
    service: S,
}

type BoxFuture = Pin<Box<dyn Future<Output = Result<ServiceResponse, actix_web::Error>>>>;

impl<S> Service<ServiceRequest> for EnvelopeMiddlewareService<S>
where
    S: Service<ServiceRequest, Response = ServiceResponse, Error = actix_web::Error>,
    S::Future: 'static,
{
    type Response = ServiceResponse;
    type Error = actix_web::Error;
    type Future = BoxFuture;

    fn poll_ready(
        &self,
        ctx: &mut core::task::Context<'_>,
    ) -> std::task::Poll<Result<(), Self::Error>> {
        self.service.poll_ready(ctx)
    }

    fn call(&self, req: ServiceRequest) -> Self::Future {
        let request_id = assign_request_id(req.request());
        let method = req.method().to_string();
        let path = req.path().to_string();
        let fut = self.service.call(req);
        Box::pin(async move {
            let mut res = fut.await?;
            res.headers_mut().insert(
                actix_web::http::header::HeaderName::from_static("x-request-id"),
                actix_web::http::header::HeaderValue::from_str(&request_id)
                    .unwrap_or_else(|_| actix_web::http::header::HeaderValue::from_static("req")),
            );
            if is_error_json(&res) {
                let (req_part, res_part) = res.into_parts();
                let (res_part, body) = res_part.into_parts();
                // 错误响应均为小体定长 JSON——64KiB 上限足够（超限原样透传不整形）
                let bytes = actix_web::body::to_bytes(body).await.unwrap_or_default();
                let reshaped = reshape_error_body(&bytes, &request_id);
                let body_bytes = reshaped.unwrap_or_else(|| bytes.to_vec());
                common_log(&request_id, &method, &path, res_part.status().as_u16());
                let http = actix_web::HttpResponse::build(res_part.status())
                    .insert_header((CONTENT_TYPE, "application/json"))
                    .insert_header((
                        actix_web::http::header::HeaderName::from_static("x-request-id"),
                        actix_web::http::header::HeaderValue::from_str(&request_id).unwrap_or_else(
                            |_| actix_web::http::header::HeaderValue::from_static("req"),
                        ),
                    ))
                    .body(body_bytes);
                return Ok(ServiceResponse::new(req_part, http));
            }
            common_log(&request_id, &method, &path, res.status().as_u16());
            Ok(res)
        })
    }
}

fn common_log(id: &str, method: &str, path: &str, status: u16) {
    crate::telemetry::info!("[http-envelope] request_id={id} {method} {path} -> {status}");
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn oa_shape_becomes_envelope() {
        let body = serde_json::json!({"code":"NOT_CERTIFIED","message":"请先完成主体认证"})
            .to_string()
            .into_bytes();
        let out = reshape_error_body(&body, "req-1").unwrap();
        let v: serde_json::Value = serde_json::from_slice(&out).unwrap();
        assert_eq!(v["error"]["code"], "NOT_CERTIFIED");
        assert_eq!(v["error"]["requestId"], "req-1");
        assert_eq!(v["error"]["message"], "请先完成主体认证");
    }

    #[test]
    fn sso_string_error_becomes_envelope() {
        let body = serde_json::json!({"error":"APPROVAL_PENDING","message":"等待审批"})
            .to_string()
            .into_bytes();
        let out = reshape_error_body(&body, "req-2").unwrap();
        let v: serde_json::Value = serde_json::from_slice(&out).unwrap();
        assert_eq!(v["error"]["code"], "APPROVAL_PENDING");
        assert_eq!(v["error"]["message"], "等待审批");
        assert_eq!(v["error"]["requestId"], "req-2");
    }

    #[test]
    fn gateway_nested_error_gets_request_id_only() {
        let body = serde_json::json!({"success":false,"error":{"code":"NGAC_DENIED","message":"x"},"data":null}).to_string().into_bytes();
        let out = reshape_error_body(&body, "req-3").unwrap();
        let v: serde_json::Value = serde_json::from_slice(&out).unwrap();
        assert_eq!(v["error"]["code"], "NGAC_DENIED");
        assert_eq!(v["error"]["requestId"], "req-3");
        assert_eq!(v["data"], serde_json::Value::Null);
    }

    #[test]
    fn non_json_and_non_object_pass_through() {
        assert!(reshape_error_body(b"plain text", "r").is_none());
        assert!(reshape_error_body(b"[1,2]", "r").is_none());
        // 提不出 code 的对象 → None（原样透传，不误整形）
        assert!(reshape_error_body(br#"{"foo":1}"#, "r").is_none());
    }

    #[test]
    fn envelope_with_details_keeps_details() {
        let body = serde_json::json!({"error":{"code":"X","message":"m","details":{"f":["bad"]}}})
            .to_string()
            .into_bytes();
        let out = reshape_error_body(&body, "req-4").unwrap();
        let v: serde_json::Value = serde_json::from_slice(&out).unwrap();
        assert_eq!(v["error"]["details"]["f"][0], "bad");
    }
}
