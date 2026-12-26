use actix_web::{web, HttpRequest, HttpResponse};
use chrono::{TimeDelta, Utc};
use rand::RngExt;
use sha2::{Digest, Sha256};
use sqlx::PgPool;

use crate::auth::login::AuthError;

/// POST /auth/reset-password/request
/// 接收 email，生成 token，hash 后存入 DB，记录日志供管理员调试
pub async fn request_reset(
    pool: web::Data<PgPool>,
    email_service: web::Data<Box<dyn common::EmailService>>,
    body: web::Json<ResetRequest>,
) -> HttpResponse {
    let email = &body.email;

    // 候选账号（allow-duplicate-email-accounts）：同一 email MAY 属于多个 active 账号
    // ⇒ 为每个匹配账号各生成独立 token 并各投一封（邮箱主人对其名下全部账号可恢复）；
    // 单请求投递上限 5 封（超出不投递并 warn）；对外恒返回同一成功文案（防枚举）。
    let mut user_ids: Vec<i64> = match crate::auth::identifier::resolve_candidate_ids(
        pool.get_ref(),
        crate::auth::identifier::IdentifierColumn::Email,
        email,
    )
    .await
    {
        Ok(ids) => ids,
        Err(e) => {
            log::error!("Password reset: candidate resolution failed: {}", e);
            Vec::new()
        }
    };
    if !user_ids.is_empty() {
        user_ids = sqlx::query_scalar::<_, i64>(
            "SELECT id FROM isahl_auth.auth_users \
             WHERE id = ANY($1) AND is_active = true ORDER BY id",
        )
        .bind(&user_ids)
        .fetch_all(pool.get_ref())
        .await
        .unwrap_or_default();
    }

    const MAX_RESET_ACCOUNTS_PER_REQUEST: usize = 5;
    if user_ids.len() > MAX_RESET_ACCOUNTS_PER_REQUEST {
        log::warn!(
            "Password reset: email 命中 {} 个 active 账号，超过单请求上限 {}，超出部分不投递",
            user_ids.len(),
            MAX_RESET_ACCOUNTS_PER_REQUEST
        );
        user_ids.truncate(MAX_RESET_ACCOUNTS_PER_REQUEST);
    }

    // Cleanup expired tokens (no periodic job exists, do it opportunistically)
    let _ = sqlx::query(
        "DELETE FROM isahl_auth.password_reset_tokens WHERE expires_at < NOW() - INTERVAL '1 day'",
    )
    .execute(pool.get_ref())
    .await;

    for user_id in user_ids {
        // REQ-62: at most 3 reset requests per account in 24 hours.
        let recent: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM isahl_auth.password_reset_tokens              WHERE user_id=$1 AND created_at > NOW() - INTERVAL '24 hours'",
        )
        .bind(user_id)
        .fetch_one(pool.get_ref())
        .await
        .unwrap_or(0);
        if recent >= 3 {
            log::warn!(
                "Password reset: account {} exceeded 3 requests in 24h",
                user_id
            );
            let _ = audit_reset(pool.get_ref(), user_id, "request", false).await;
            return HttpResponse::TooManyRequests().json(serde_json::json!({
                "error": "重置请求过于频繁，请联系管理员"
            }));
        }
        // 生成随机 token
        let token: String = rand::rng()
            .sample_iter(&rand::distr::Alphanumeric)
            .take(32)
            .map(char::from)
            .collect();

        let token_hash = hex::encode(Sha256::digest(token.as_bytes()));

        // 失效该账号所有未使用的 token
        let _ = sqlx::query(
            "UPDATE isahl_auth.password_reset_tokens SET used_at = NOW() WHERE user_id = $1 AND used_at IS NULL",
        )
        .bind(user_id)
        .execute(pool.get_ref())
        .await;

        // 存入新 token（30 分钟有效）
        let expires_at = Utc::now() + TimeDelta::minutes(30);
        let _ = sqlx::query(
            "INSERT INTO isahl_auth.password_reset_tokens (user_id, token_hash, expires_at) VALUES ($1, $2, $3)",
        )
        .bind(user_id)
        .bind(&token_hash)
        .bind(expires_at)
        .execute(pool.get_ref())
        .await;

        log::info!("Password reset token generated for user {}", user_id);
        let _ = audit_reset(pool.get_ref(), user_id, "request", true).await;

        // 发送重置邮件（收件地址 = 请求 email；该 email 可能对应多个账号，各账号独立 token）
        let subject = "密码重置";
        let reset_link = format!(
            "{}/auth/reset-password?token={}",
            super::oauth_callback::get_base_url(),
            token
        );
        let body_text = format!(
            "您的密码重置链接（30分钟内有效）：\n\n{}\n\n如果非您本人操作，请忽略此邮件。",
            reset_link
        );
        if let Err(e) = email_service.send(email, subject, &body_text).await {
            log::error!("Failed to send password reset email to {}: {}", email, e);
        } else {
            log::info!("Password reset email sent to {}", email);
        }
    }

    HttpResponse::Ok().json(serde_json::json!({
        "message": "If the email exists, a reset code has been sent"
    }))
}

async fn audit_reset(
    pool: &PgPool,
    user_id: i64,
    operation: &str,
    allowed: bool,
) -> Result<(), sqlx::Error> {
    let event = crate::epp::AccessEvent::new(
        user_id,
        Some(format!("user:{user_id}")),
        "password_reset".to_string(),
        operation.to_string(),
        if allowed {
            crate::ngac::pdp::Decision::NotApplicable
        } else {
            crate::ngac::pdp::Decision::Deny
        },
    );
    crate::epp::EventHandler::new(pool.clone())
        .record_access_event(event)
        .await
        .map(|_| ())
        .map_err(|e| sqlx::Error::Protocol(e.to_string()))
}

/// POST /auth/reset-password/confirm
/// 接收 token + new_password，验证后重置密码并撤销所有 session
pub async fn confirm_reset(
    _req: HttpRequest,
    pool: web::Data<PgPool>,
    body: web::Json<ResetConfirm>,
) -> HttpResponse {
    let token_hash = hex::encode(Sha256::digest(body.token.as_bytes()));

    // 原子占用一次性 token：并发 confirm 只有一个能拿到行。
    let token_row: Option<(i64, i64)> = sqlx::query_as(
        r#"
        UPDATE isahl_auth.password_reset_tokens
        SET used_at = NOW()
        WHERE token_hash = $1 AND used_at IS NULL AND expires_at > NOW()
        RETURNING id, user_id
        "#,
    )
    .bind(&token_hash)
    .fetch_optional(pool.get_ref())
    .await
    .unwrap_or(None);

    let Some((_token_id, user_id)) = token_row else {
        return HttpResponse::BadRequest().json(AuthError {
            error: "Invalid or expired reset token".to_string(),
        });
    };

    // 哈希新密码
    let password_hash =
        match crate::auth::password::hash_password_async(body.new_password.clone()).await {
            Ok(h) => h,
            Err(e) => {
                log::error!("Password hashing failed: {}", e);
                return HttpResponse::InternalServerError().json(AuthError {
                    error: "Password processing failed".to_string(),
                });
            }
        };

    // 更新密码（失败必须可见，不吞错）
    if let Err(e) = sqlx::query(
        "UPDATE isahl_auth.auth_users SET password_hash = $1, updated_at = NOW() WHERE id = $2",
    )
    .bind(&password_hash)
    .bind(user_id)
    .execute(pool.get_ref())
    .await
    {
        log::error!(
            "Password reset: failed to update password for user {}: {}",
            user_id,
            e
        );
        return HttpResponse::InternalServerError().json(AuthError {
            error: "Password reset failed".to_string(),
        });
    }

    let _ = audit_reset(pool.get_ref(), user_id, "confirm", true).await;

    // 撤销该用户全部 refresh token 与活跃会话（强制重新登录；吊销失败必须可见）
    if let Err(e) = crate::auth::revoke_all_user_refresh_tokens(pool.get_ref(), user_id).await {
        log::error!(
            "Password reset: failed to revoke refresh tokens for user {}: {}",
            user_id,
            e
        );
        return HttpResponse::InternalServerError().json(AuthError {
            error: "Password reset failed".to_string(),
        });
    }
    let session_manager = crate::auth::session::SessionManager::new(pool.get_ref().clone());
    if let Err(e) = session_manager
        .revoke_all_user_sessions(user_id, None, Some(user_id), "password_reset")
        .await
    {
        log::error!(
            "Password reset: failed to revoke sessions for user {}: {}",
            user_id,
            e
        );
        return HttpResponse::InternalServerError().json(AuthError {
            error: "Password reset failed".to_string(),
        });
    }

    // R9: Clear httpOnly cookies so the user's browser doesn't retain stale JWTs
    let response = HttpResponse::Ok().json(serde_json::json!({
        "message": "Password reset successful. Please log in again."
    }));
    let response = crate::auth::jwt::clear_access_cookie(response, None);
    let response = crate::auth::jwt::clear_refresh_cookie(response, None);

    // 同批清 CSRF（design.md §6：登出与吊销同批清除）
    crate::auth::jwt::clear_csrf_cookie(response, None)
}

#[derive(serde::Deserialize)]
pub struct ResetRequest {
    pub email: String,
}

#[derive(serde::Deserialize)]
pub struct ResetConfirm {
    pub token: String,
    pub new_password: String,
}

pub fn configure_routes(cfg: &mut web::ServiceConfig) {
    // 相对 scope（/reset-password）：挂载方决定前缀——scope("/auth") 内 = /auth/reset-password，
    // Gateway 反代 scope("/api/auth") 内 = /api/auth/reset-password（与 login "/login" 同一约定；
    // 此前绝对 "/auth/reset-password" 在两种挂法下都双重前缀，端点实际不可达）
    cfg.service(
        web::scope("/reset-password")
            .route("/request", web::post().to(request_reset))
            .route("/confirm", web::post().to(confirm_reset)),
    );
}
