//! 登录令牌有效期管理面（`/api/admin/token-settings`）。
//!
//! - `GET`：读取运行期单源（`auth::token_ttl`）。
//! - `PUT`：校验（管理面区间）→ 写持久化行 → 成功后更新运行期值 + 审计。
//! - `DELETE`：软删持久化行 → 恢复部署 env 默认值 + 审计。
//!
//! 门控：`NgacPep`（`sso_admin:0`）+ 本文件 `require_admin`（NGAC `admin` UA）双层。
//! 审计：复用 `system_config::operation::audit_write`（活规约 `config-change-audit`），
//! `object_path = system_config/auth/{id}`；metadata 只含 TTL 数值，不含任何凭据。

use actix_web::{web, HttpRequest, HttpResponse};
use sqlx::PgPool;

use crate::auth::{token_ttl, AuthState};

use super::handlers::require_admin;

async fn audit(
    pool: &PgPool,
    admin_id: i64,
    operation: &str,
    object_path: &str,
    metadata: serde_json::Value,
) {
    system_config::operation::audit_write(
        pool,
        admin_id,
        &format!("user:{admin_id}"),
        operation,
        object_path,
        metadata,
    )
    .await;
}

/// GET /api/admin/token-settings
pub async fn get_token_settings(
    req: HttpRequest,
    pool: web::Data<PgPool>,
    state: web::Data<AuthState>,
) -> HttpResponse {
    if let Err(resp) = require_admin(&req, pool.get_ref(), state.get_ref()).await {
        return resp;
    }
    HttpResponse::Ok().json(token_ttl::current())
}

/// PUT /api/admin/token-settings
pub async fn update_token_settings(
    req: HttpRequest,
    body: web::Json<token_ttl::UpdateTokenSettings>,
    pool: web::Data<PgPool>,
    state: web::Data<AuthState>,
) -> HttpResponse {
    let admin_id = match require_admin(&req, pool.get_ref(), state.get_ref()).await {
        Ok(id) => id,
        Err(resp) => return resp,
    };

    let update = body.into_inner();
    if let Err(reason) = token_ttl::validate(update.access_ttl_secs, update.refresh_ttl_secs) {
        return HttpResponse::BadRequest().json(serde_json::json!({ "error": reason }));
    }

    let outcome = match token_ttl::persist(
        pool.get_ref(),
        admin_id,
        update.access_ttl_secs,
        update.refresh_ttl_secs,
    )
    .await
    {
        Ok(outcome) => outcome,
        Err(e) => {
            log::error!("更新登录令牌 TTL 持久化失败：{e}");
            return HttpResponse::InternalServerError()
                .json(serde_json::json!({ "error": "failed to persist token settings" }));
        }
    };

    // 写库成功后才更新运行期值；校验已通过，仍防御性处理。
    if let Err(reason) = token_ttl::set(update.access_ttl_secs, update.refresh_ttl_secs) {
        log::error!("更新登录令牌 TTL 运行期值失败（已写库）：{reason}");
        return HttpResponse::InternalServerError().json(serde_json::json!({ "error": reason }));
    }

    audit(
        pool.get_ref(),
        admin_id,
        if outcome.created {
            "system_config.create"
        } else {
            "system_config.update"
        },
        &system_config::operation::object_path(Some("auth"), outcome.id),
        serde_json::json!({
            "category": "auth",
            "code": token_ttl::CONFIG_CODE,
            "provider": "platform",
            "summary": {
                "created": outcome.created,
                "access_ttl_secs": update.access_ttl_secs,
                "refresh_ttl_secs": update.refresh_ttl_secs,
            }
        }),
    )
    .await;

    HttpResponse::Ok().json(token_ttl::current())
}

/// DELETE /api/admin/token-settings —— 清除持久化覆盖，恢复部署 env 默认值。
pub async fn delete_token_settings(
    req: HttpRequest,
    pool: web::Data<PgPool>,
    state: web::Data<AuthState>,
) -> HttpResponse {
    let admin_id = match require_admin(&req, pool.get_ref(), state.get_ref()).await {
        Ok(id) => id,
        Err(resp) => return resp,
    };

    match token_ttl::clear_persisted(pool.get_ref(), admin_id).await {
        Ok(rows) => {
            token_ttl::reset_to_env();
            if rows > 0 {
                audit(
                    pool.get_ref(),
                    admin_id,
                    "system_config.delete",
                    "system_config/auth/token-ttl",
                    serde_json::json!({
                        "category": "auth",
                        "code": token_ttl::CONFIG_CODE,
                        "provider": "platform",
                        "summary": "restore deployment env defaults",
                    }),
                )
                .await;
            }
            HttpResponse::Ok().json(token_ttl::current())
        }
        Err(e) => {
            log::error!("清除登录令牌 TTL 持久化配置失败：{e}");
            HttpResponse::InternalServerError()
                .json(serde_json::json!({ "error": "failed to clear token settings" }))
        }
    }
}
