//! # alioth-service-terminal-management
//!
//! 席位终端接入台账 + 注册唯一入口。
//!
//! - 读：`isahl.zc_id_device`（PostgreSQL 继承包含 `zc_id_devi-chess` 叶行）；
//! - 注册：`terminal-management` Service 事务内写 `isahl."zc_id_devi-chess"`，
//!   并同步 `isahl_auth.auth_users`（argon2id）；失败整笔回滚；
//! - MUST NOT 调用 R-Chess `DeviceService`，也不接受客户端自发注册。

pub mod live;
pub mod ops;
pub mod store;

use actix_web::{web, HttpRequest, HttpResponse};
use sqlx::PgPool;

pub fn register_service_routes(cfg: &mut web::ServiceConfig) {
    cfg.service(
        web::scope("/service/terminal-management")
            .route("/terminals", web::get().to(list_terminals))
            .route("/terminals", web::post().to(create_terminal))
            .route("/terminals/{id}", web::get().to(get_terminal))
            .route("/terminals/{id}", web::patch().to(update_terminal))
            .route("/terminals/{id}", web::delete().to(soft_delete_terminal))
            .route("/health", web::get().to(service_health))
            .route("/topology", web::get().to(service_topology))
            .route("/cluster", web::get().to(service_cluster))
            .route("/cluster/members", web::post().to(cluster_member_op))
            .route("/links", web::get().to(service_links)),
    );
}

fn extract_actor(req: &HttpRequest) -> Option<i64> {
    common::context::extract_user_id(req)
}

async fn service_health() -> HttpResponse {
    HttpResponse::Ok().json(ops::health().await)
}

async fn service_topology() -> HttpResponse {
    HttpResponse::Ok().json(ops::topology().await)
}

async fn service_cluster() -> HttpResponse {
    HttpResponse::Ok().json(ops::cluster().await)
}

/// 成员变更是破坏性动作：要求登录主体并留审计（token 永不记录/下发）。
async fn cluster_member_op(
    req: HttpRequest,
    body: web::Json<ops::MemberOpRequest>,
) -> HttpResponse {
    let Some(actor_id) = extract_actor(&req) else {
        return HttpResponse::Unauthorized().json(serde_json::json!({ "error": "需要登录主体" }));
    };
    let result = ops::member_op(&body).await;
    log::info!(
        "rchess cluster member op actor={actor_id} action={} node={} addr={:?} port={:?} status={}",
        body.action,
        body.node_id,
        body.addr,
        body.port,
        result.status
    );
    let status = actix_web::http::StatusCode::from_u16(result.status)
        .unwrap_or(actix_web::http::StatusCode::BAD_GATEWAY);
    HttpResponse::build(status).json(result)
}

async fn service_links() -> HttpResponse {
    HttpResponse::Ok().json(ops::links().await)
}

async fn list_terminals(
    pool: web::Data<PgPool>,
    query: web::Query<store::ListQuery>,
) -> HttpResponse {
    match store::list_terminals(pool.get_ref(), &query).await {
        Ok(items) => HttpResponse::Ok().json(store::TerminalListResponse { items }),
        Err(error) => bad_request_or_internal(error),
    }
}

async fn create_terminal(
    req: HttpRequest,
    pool: web::Data<PgPool>,
    body: web::Json<store::CreateTerminalRequest>,
) -> HttpResponse {
    let Some(actor_id) = extract_actor(&req) else {
        return HttpResponse::Unauthorized().json(serde_json::json!({ "error": "需要登录主体" }));
    };
    match store::register_terminal(pool.get_ref(), &body, actor_id).await {
        Ok(terminal) => HttpResponse::Created().json(store::TerminalResponse { data: terminal }),
        Err(error) => bad_request_or_internal(error),
    }
}

async fn update_terminal(
    req: HttpRequest,
    pool: web::Data<PgPool>,
    path: web::Path<String>,
    body: web::Json<store::UpdateTerminalRequest>,
) -> HttpResponse {
    let Some(actor_id) = extract_actor(&req) else {
        return HttpResponse::Unauthorized().json(serde_json::json!({ "error": "需要登录主体" }));
    };
    match store::update_terminal(pool.get_ref(), &path, &body, actor_id).await {
        Ok(Some(terminal)) => HttpResponse::Ok().json(store::TerminalResponse { data: terminal }),
        Ok(None) => HttpResponse::NotFound().json(serde_json::json!({ "error": "终端不存在" })),
        Err(error) => bad_request_or_internal(error),
    }
}

async fn soft_delete_terminal(
    req: HttpRequest,
    pool: web::Data<PgPool>,
    path: web::Path<String>,
) -> HttpResponse {
    let Some(actor_id) = extract_actor(&req) else {
        return HttpResponse::Unauthorized().json(serde_json::json!({ "error": "需要登录主体" }));
    };
    match store::soft_delete_terminal(pool.get_ref(), &path, actor_id).await {
        Ok(Some(deleted)) => {
            HttpResponse::Ok().json(store::TerminalDeleteResponse { data: deleted })
        }
        Ok(None) => HttpResponse::NotFound().json(serde_json::json!({ "error": "终端不存在" })),
        Err(error) => bad_request_or_internal(error),
    }
}

async fn get_terminal(pool: web::Data<PgPool>, path: web::Path<String>) -> HttpResponse {
    match store::get_terminal(pool.get_ref(), &path).await {
        Ok(Some(terminal)) => HttpResponse::Ok().json(store::TerminalResponse { data: terminal }),
        Ok(None) => HttpResponse::NotFound().json(serde_json::json!({ "error": "终端不存在" })),
        Err(error) => bad_request_or_internal(error),
    }
}

/// 校验错误 400；冲突 409；其余（DB/事务）500。注册冲突文案由 store 返回。
fn bad_request_or_internal(error: String) -> HttpResponse {
    let status = if error.starts_with("screenType 非法")
        || error.starts_with("terminal id 非法")
        || error.starts_with("invalidAt")
        || error.starts_with("fkUser")
        || error.starts_with("deviceId")
        || error.starts_with("code 不能为空")
        || error.starts_with("username 不能为空")
        || error.starts_with("新终端账号必须提供 password")
        || error.starts_with("profile 必须是对象")
    {
        actix_web::http::StatusCode::BAD_REQUEST
    } else if error.starts_with("终端叶表缺失") || error.starts_with("终端编码已占用")
    {
        actix_web::http::StatusCode::CONFLICT
    } else {
        log::error!("[terminal-management] {error}");
        actix_web::http::StatusCode::INTERNAL_SERVER_ERROR
    };
    HttpResponse::build(status).json(serde_json::json!({ "error": error }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn error_status_classification() {
        assert_eq!(
            bad_request_or_internal("screenType 非法：x".to_string()).status(),
            actix_web::http::StatusCode::BAD_REQUEST
        );
        assert_eq!(
            bad_request_or_internal("list terminals: db down".to_string()).status(),
            actix_web::http::StatusCode::INTERNAL_SERVER_ERROR
        );
        // 终端编码占用是状态冲突，MUST 落 409（否则会掉进 500 分支）。
        assert_eq!(
            bad_request_or_internal("终端编码已占用：T-1".to_string()).status(),
            actix_web::http::StatusCode::CONFLICT
        );
    }
}
