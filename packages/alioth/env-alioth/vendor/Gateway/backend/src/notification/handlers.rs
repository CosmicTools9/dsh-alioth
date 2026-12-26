//! 通知模块 REST API Handlers
//!
//! 路由前缀: /api/notifications/*

use actix_web::{web, HttpMessage, HttpRequest, HttpResponse, Result};
use serde_json::json;
use sqlx::Row;

use crate::notification::models::{
    CreateSubscriptionRequest, SubscriptionListResponse, UpdateSubscriptionRequest,
};
use crate::notification::repository::SubscriptionRepository;

/// 从请求中提取 user_id（仅受信通道：RequestContext，禁止 X-User-Id header 回退——
/// 入站伪造 header 不可作为身份来源，fix-pep-rls-column-fail-open 4.1）。
fn extract_user_id(req: &HttpRequest) -> Option<i64> {
    req.extensions()
        .get::<common::context::RequestContext>()
        .map(|ctx| ctx.user_id)
        .or_else(|| req.extensions().get::<i64>().copied())
}

/// GET /api/notifications/subscriptions
/// 获取当前用户的订阅列表。
pub async fn list_subscriptions(
    pool: web::Data<sqlx::PgPool>,
    req: HttpRequest,
) -> Result<HttpResponse> {
    let user_id = match extract_user_id(&req) {
        Some(id) => id,
        None => {
            return Ok(HttpResponse::Unauthorized().json(json!({
                "success": false,
                "error": "Unauthorized"
            })));
        }
    };

    let repo = SubscriptionRepository::from(pool.get_ref().clone());
    let items = match repo.list_by_user(user_id).await {
        Ok(v) => v,
        Err(e) => {
            return Ok(HttpResponse::InternalServerError().json(json!({
                "success": false,
                "error": format!("Database error: {}", e)
            })));
        }
    };

    Ok(HttpResponse::Ok().json(json!({
        "success": true,
        "data": SubscriptionListResponse { items }
    })))
}

/// POST /api/notifications/subscriptions
/// 添加订阅。
pub async fn create_subscription(
    pool: web::Data<sqlx::PgPool>,
    req: HttpRequest,
    body: web::Json<CreateSubscriptionRequest>,
) -> Result<HttpResponse> {
    let user_id = match extract_user_id(&req) {
        Some(id) => id,
        None => {
            return Ok(HttpResponse::Unauthorized().json(json!({
                "success": false,
                "error": "Unauthorized"
            })));
        }
    };

    let repo = SubscriptionRepository::from(pool.get_ref().clone());
    match repo.create(user_id, body.into_inner()).await {
        Ok(sub) => Ok(HttpResponse::Created().json(json!({
            "success": true,
            "data": sub
        }))),
        Err(e) => Ok(HttpResponse::InternalServerError().json(json!({
            "success": false,
            "error": format!("Database error: {}", e)
        }))),
    }
}

/// PUT /api/notifications/subscriptions/{id}
/// 更新订阅。
pub async fn update_subscription(
    pool: web::Data<sqlx::PgPool>,
    req: HttpRequest,
    path: web::Path<String>,
    body: web::Json<UpdateSubscriptionRequest>,
) -> Result<HttpResponse> {
    let user_id = match extract_user_id(&req) {
        Some(id) => id,
        None => {
            return Ok(HttpResponse::Unauthorized().json(json!({
                "success": false,
                "error": "Unauthorized"
            })));
        }
    };

    let sub_id = path.into_inner();
    let repo = SubscriptionRepository::from(pool.get_ref().clone());

    // 校验所有权
    match repo.get_by_id(user_id, &sub_id).await {
        Ok(Some(_)) => {}
        Ok(None) => {
            return Ok(HttpResponse::Forbidden().json(json!({
                "success": false,
                "error": "Forbidden"
            })));
        }
        Err(e) => {
            return Ok(HttpResponse::InternalServerError().json(json!({
                "success": false,
                "error": format!("Database error: {}", e)
            })));
        }
    }

    match repo.update(user_id, &sub_id, body.into_inner()).await {
        Ok(Some(sub)) => Ok(HttpResponse::Ok().json(json!({
            "success": true,
            "data": sub
        }))),
        Ok(None) => Ok(HttpResponse::NotFound().json(json!({
            "success": false,
            "error": "Subscription not found"
        }))),
        Err(e) => Ok(HttpResponse::InternalServerError().json(json!({
            "success": false,
            "error": format!("Database error: {}", e)
        }))),
    }
}

/// DELETE /api/notifications/subscriptions/{id}
/// 移除订阅。
pub async fn delete_subscription(
    pool: web::Data<sqlx::PgPool>,
    req: HttpRequest,
    path: web::Path<String>,
) -> Result<HttpResponse> {
    let user_id = match extract_user_id(&req) {
        Some(id) => id,
        None => {
            return Ok(HttpResponse::Unauthorized().json(json!({
                "success": false,
                "error": "Unauthorized"
            })));
        }
    };

    let sub_id = path.into_inner();
    let repo = SubscriptionRepository::from(pool.get_ref().clone());

    match repo.delete(user_id, &sub_id).await {
        Ok(true) => Ok(HttpResponse::Ok().json(json!({
            "success": true,
            "message": "Subscription removed"
        }))),
        Ok(false) => Ok(HttpResponse::NotFound().json(json!({
            "success": false,
            "error": "Subscription not found"
        }))),
        Err(e) => Ok(HttpResponse::InternalServerError().json(json!({
            "success": false,
            "error": format!("Database error: {}", e)
        }))),
    }
}

/// GET /api/notifications/admin/deliveries — 投递日志查询（admin，add-notification-channel-abstraction）。
/// 守卫 = `common::permissions::is_admin_user`（admin_ngac_assist 同款）；筛选 channel/ok/user，
/// `page/page_size` clamp 1..=100（缺省 1/50），按 created_at 降序。
pub async fn admin_list_deliveries(
    pool: web::Data<sqlx::PgPool>,
    req: HttpRequest,
    query: web::Query<std::collections::HashMap<String, String>>,
) -> Result<HttpResponse> {
    let user_id = match extract_user_id(&req) {
        Some(id) => id,
        None => {
            return Ok(HttpResponse::Unauthorized()
                .json(json!({ "success": false, "error": "Unauthorized" })));
        }
    };
    match common::permissions::is_admin_user(pool.get_ref(), user_id).await {
        Ok(true) => {}
        Ok(false) => {
            return Ok(
                HttpResponse::Forbidden().json(json!({ "success": false, "error": "Forbidden" }))
            );
        }
        Err(e) => {
            common::telemetry::error!("投递日志守卫查询失败: {e}");
            return Ok(HttpResponse::InternalServerError()
                .json(json!({ "success": false, "error": "DB_ERROR" })));
        }
    }

    let page = query
        .get("page")
        .and_then(|v| v.trim().parse::<i64>().ok())
        .unwrap_or(1)
        .clamp(1, 10_000_000);
    let page_size = query
        .get("page_size")
        .and_then(|v| v.trim().parse::<i64>().ok())
        .unwrap_or(50)
        .clamp(1, 100);
    let offset = (page - 1) * page_size;
    // 过滤面全静态 SQL + 可空绑定（NULL = 不过滤）——零拼接，raw-sql-escape 合规形态
    let channel = query.get("channel").map(|v| v.trim().to_string());
    let ok_flag = match query.get("ok").map(|v| v.trim().to_ascii_lowercase()) {
        Some(v) if v == "true" || v == "1" => Some(true),
        Some(v) if v == "false" || v == "0" => Some(false),
        _ => None,
    };
    let user_filter = query.get("user").and_then(|v| v.trim().parse::<i64>().ok());

    // 全静态语句 + 可空绑定（NULL = 不过滤）；LIMIT/OFFSET 走绑定值位
    const PAGE_SQL: &str =
        "SELECT id, created_at, fk_user, channel, category, subject, ok, detail \
         FROM isahl_audit.gateway_notification_deliveries \
         WHERE ($1::text IS NULL OR channel = $1) \
           AND ($2::boolean IS NULL OR ok = $2) \
           AND ($3::bigint IS NULL OR fk_user = $3) \
         ORDER BY created_at DESC LIMIT $4 OFFSET $5";
    const COUNT_SQL: &str = "SELECT count(*) FROM isahl_audit.gateway_notification_deliveries \
         WHERE ($1::text IS NULL OR channel = $1) \
           AND ($2::boolean IS NULL OR ok = $2) \
           AND ($3::bigint IS NULL OR fk_user = $3)";

    let total: i64 = sqlx::query_scalar(COUNT_SQL)
        .bind(&channel)
        .bind(ok_flag)
        .bind(user_filter)
        .fetch_one(pool.get_ref())
        .await
        .unwrap_or(0);
    let rows = sqlx::query(PAGE_SQL)
        .bind(&channel)
        .bind(ok_flag)
        .bind(user_filter)
        .bind(page_size)
        .bind(offset)
        .fetch_all(pool.get_ref())
        .await
        .map_err(|_| actix_web::error::ErrorInternalServerError("DB_ERROR"))?;

    let items: Vec<serde_json::Value> = rows
        .iter()
        .map(|r| {
            json!({
                "id": r.try_get::<i64, _>("id").map(|v| v.to_string()).unwrap_or_default(),
                "createdAt": r.try_get::<Option<chrono::DateTime<chrono::Utc>>, _>("created_at").ok().flatten(),
                "user": r.try_get::<i64, _>("fk_user").map(|v| v.to_string()).unwrap_or_default(),
                "channel": r.try_get::<String, _>("channel").unwrap_or_default(),
                "category": r.try_get::<String, _>("category").unwrap_or_default(),
                "subject": r.try_get::<String, _>("subject").unwrap_or_default(),
                "ok": r.try_get::<bool, _>("ok").unwrap_or(false),
                "detail": r.try_get::<String, _>("detail").unwrap_or_default(),
            })
        })
        .collect();
    let total_pages = std::cmp::max(1, (total + page_size - 1) / page_size);
    Ok(HttpResponse::Ok().json(json!({
        "data": items,
        "total": total,
        "page": page,
        "page_size": page_size,
        "total_pages": total_pages,
    })))
}

pub fn configure_routes(cfg: &mut web::ServiceConfig) {
    cfg.service(
        web::scope("/notifications")
            .route("/subscriptions", web::get().to(list_subscriptions))
            .route("/subscriptions", web::post().to(create_subscription))
            .route("/subscriptions/{id}", web::put().to(update_subscription))
            .route("/subscriptions/{id}", web::delete().to(delete_subscription))
            .route("/admin/deliveries", web::get().to(admin_list_deliveries)),
    );
}
