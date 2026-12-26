//! CORS configuration helper
//!
//! Reads `ALLOWED_ORIGINS` environment variable to configure CORS.
//! Format: comma-separated origins, or `*` for any origin (dev only, incompatible with credentials).
//! - `ALLOWED_ORIGINS=*` → permissive mode (only matches localhost origins with credentials)
//! - `ALLOWED_ORIGINS=http://a.com,http://b.com` → allow listed origins only
//!
//! # Usage
//! ```rust
//! std::env::set_var("ALLOWED_ORIGINS", "http://localhost:3000");
//! use common::build_cors;
//! let cors = build_cors().expect("ALLOWED_ORIGINS must be set");
//! ```
//!

use actix_cors::Cors;
use actix_web::http::header;

fn is_localhost_origin(origin: &str) -> bool {
    origin.starts_with("http://localhost:")
        || origin.starts_with("https://localhost:")
        || origin.starts_with("http://127.0.0.1:")
        || origin.starts_with("https://127.0.0.1:")
        || origin.starts_with("http://0.0.0.0:")
        || origin.starts_with("https://0.0.0.0:")
}

/// Build CORS configuration from environment.
pub fn build_cors() -> Result<Cors, String> {
    // 键名前缀兼容（2026-11-11 实测）：部署面用 `ALLOWED_ORIGINS`，而 dev 的 `.env` 落的是
    // `CORS_ALLOWED_ORIGINS`（release-to-namespace 两者都写）。只认前者会让「只套了 .env 的
    // 启动器」在每个 worker 里 panic（`build_cors().expect(...)` ⇒ PoisonError 崩溃环）。
    // 语义：显式 `ALLOWED_ORIGINS` 优先；缺省回退 `CORS_ALLOWED_ORIGINS`；两者皆无才报错。
    let allowed_origins = std::env::var("ALLOWED_ORIGINS")
        .or_else(|_| std::env::var("CORS_ALLOWED_ORIGINS"))
        .map_err(|e| format!("ALLOWED_ORIGINS / CORS_ALLOWED_ORIGINS must be set: {}", e))?;

    let mut cors = Cors::default()
        .allowed_methods(vec!["GET", "POST", "PUT", "DELETE", "PATCH", "OPTIONS"])
        .allowed_headers(vec![
            header::AUTHORIZATION,
            header::ACCEPT,
            header::CONTENT_TYPE,
            // change implement-csrf-protection（design.md §8）：
            // ① X-CSRF-Token —— 前端携带面，缺此则跨域写请求 preflight 失败；
            // ② x-auth-cookie-scope —— 既有 scoped cookie 隔离特性所需（此前遗漏，OA 跨域直连 preflight 失败）。
            header::HeaderName::from_static(crate::csrf::CSRF_HEADER),
            header::HeaderName::from_static(crate::csrf::SCOPE_HEADER),
        ])
        .supports_credentials()
        .max_age(3600);

    if allowed_origins.trim() == "*" || allowed_origins.trim().is_empty() {
        // allow_any_origin() is incompatible with supports_credentials() per CORS spec.
        // Use a permissive origin function for localhost dev instead.
        cors = cors.allowed_origin_fn(|origin, _req_head| {
            is_localhost_origin(origin.to_str().unwrap_or(""))
        });
    } else {
        for origin in allowed_origins.split(',') {
            let origin = origin.trim();
            if !origin.is_empty() {
                cors = cors.allowed_origin(origin);
            }
        }
    }

    Ok(cors)
}
