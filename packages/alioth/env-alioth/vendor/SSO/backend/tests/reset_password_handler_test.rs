//! REQ-62 request-side behavior: 30-minute TTL, 3/24h cap, admin-contact prompt, audit trail.
use actix_web::web;
use sha2::Digest;
mod common;
use ::common::testing::connect_test_db;
use sqlx::PgPool;

struct NoopEmail;
#[async_trait::async_trait]
impl ::common::EmailService for NoopEmail {
    async fn send(&self, _to: &str, _subject: &str, _body: &str) -> ::common::Result<()> {
        Ok(())
    }
    async fn send_html(&self, _to: &str, _subject: &str, _html: &str) -> ::common::Result<()> {
        Ok(())
    }
}

async fn fixture(pool: &PgPool) -> (i64, String) {
    let email = format!(
        "req62-{}@test.local",
        chrono::Utc::now().timestamp_nanos_opt().unwrap_or(0)
    );
    let user: i64 = sqlx::query_scalar(
        "INSERT INTO isahl_auth.auth_users (id, username, password_hash, status, created_at, updated_at) VALUES (isahl.gen_next_zuid(), $1, 'old_hash', 'active', NOW(), NOW()) RETURNING id",
    ).bind(&email).fetch_one(pool).await.expect("user");
    sqlx::query("INSERT INTO isahl_auth.auth_user_emails (fk_user, email, is_primary, created_at, updated_at) VALUES ($1,$2,TRUE,NOW(),NOW())")
        .bind(user).bind(&email).execute(pool).await.expect("email");
    (user, email)
}

#[tokio::test]
async fn fourth_request_is_rejected_and_audited() {
    let pool = connect_test_db().await;
    self::common::setup_schema(&pool).await.expect("schema");
    let (user, email) = fixture(&pool).await;
    sqlx::query("DELETE FROM isahl_auth.password_reset_tokens WHERE user_id=$1")
        .bind(user)
        .execute(&pool)
        .await
        .ok();
    let data = web::Data::new(pool.clone());
    let mail: web::Data<Box<dyn ::common::EmailService>> = web::Data::new(Box::new(NoopEmail));
    for _ in 0..3 {
        let resp = gateway_sso::auth::reset_password::request_reset(
            data.clone(),
            mail.clone(),
            web::Json(gateway_sso::auth::reset_password::ResetRequest {
                email: email.clone(),
            }),
        )
        .await;
        assert_eq!(resp.status(), 200);
    }
    let expires: chrono::DateTime<chrono::Utc> = sqlx::query_scalar(
        "SELECT MAX(expires_at) FROM isahl_auth.password_reset_tokens WHERE user_id=$1",
    )
    .bind(user)
    .fetch_one(&pool)
    .await
    .expect("exp");
    let ttl = expires - (chrono::Utc::now() - chrono::Duration::seconds(5));
    assert!(
        ttl <= chrono::Duration::minutes(31),
        "TTL must be 30 minutes, got {ttl}"
    );
    let fourth = gateway_sso::auth::reset_password::request_reset(
        data.clone(),
        mail,
        web::Json(gateway_sso::auth::reset_password::ResetRequest {
            email: email.clone(),
        }),
    )
    .await;
    assert_eq!(fourth.status(), 429);
    let body = actix_web::body::to_bytes(fourth.into_body())
        .await
        .expect("body");
    assert!(String::from_utf8_lossy(&body).contains("联系管理员"));
    let audits: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM isahl_audit.audit_events WHERE user_id=$1 AND object_path='password_reset'").bind(user).fetch_one(&pool).await.expect("audit");
    assert!(
        audits >= 4,
        "request attempts must be auditable, got {audits}"
    );
}

#[tokio::test]
async fn confirm_is_single_use() {
    let pool = connect_test_db().await;
    self::common::setup_schema(&pool).await.expect("schema");
    let (user, _email) = fixture(&pool).await;
    let token = "one-time-token";
    let hash = hex::encode(sha2::Sha256::digest(token.as_bytes()));
    sqlx::query("INSERT INTO isahl_auth.password_reset_tokens(user_id,token_hash,expires_at) VALUES($1,$2,NOW()+INTERVAL '30 minutes')")
        .bind(user).bind(hash).execute(&pool).await.expect("token");
    let body = || {
        web::Json(gateway_sso::auth::reset_password::ResetConfirm {
            token: token.into(),
            new_password: "NewPass!234".into(),
        })
    };
    let first = gateway_sso::auth::reset_password::confirm_reset(
        actix_web::test::TestRequest::default().to_http_request(),
        web::Data::new(pool.clone()),
        body(),
    )
    .await;
    assert_eq!(first.status(), 200);
    let second = gateway_sso::auth::reset_password::confirm_reset(
        actix_web::test::TestRequest::default().to_http_request(),
        web::Data::new(pool.clone()),
        body(),
    )
    .await;
    assert_eq!(second.status(), 400);
}

#[tokio::test]
async fn confirm_revokes_refresh_tokens_and_sessions() {
    let pool = connect_test_db().await;
    self::common::setup_schema(&pool).await.expect("schema");
    let (user, _email) = fixture(&pool).await;
    let token = "confirm-revoke-token";
    let hash = hex::encode(sha2::Sha256::digest(token.as_bytes()));
    sqlx::query("INSERT INTO isahl_auth.password_reset_tokens(user_id,token_hash,expires_at) VALUES($1,$2,NOW()+INTERVAL '30 minutes')")
        .bind(user)
        .bind(&hash)
        .execute(&pool)
        .await
        .expect("reset token");
    let session_id: i64 = sqlx::query_scalar(
        "INSERT INTO isahl_auth.sso_sessions (user_id, session_token, status, expires_at) \
         VALUES ($1, $2, 'active', NOW() + INTERVAL '1 day') RETURNING id",
    )
    .bind(user)
    .bind(format!("sess-confirm-{user}"))
    .fetch_one(&pool)
    .await
    .expect("session");
    sqlx::query(
        "INSERT INTO isahl_auth.refresh_tokens (user_id, token_hash, expires_at) \
         VALUES ($1, $2, NOW() + INTERVAL '1 day')",
    )
    .bind(user)
    .bind(format!("rt-confirm-{user}"))
    .execute(&pool)
    .await
    .expect("refresh token");

    let resp = gateway_sso::auth::reset_password::confirm_reset(
        actix_web::test::TestRequest::default().to_http_request(),
        web::Data::new(pool.clone()),
        web::Json(gateway_sso::auth::reset_password::ResetConfirm {
            token: token.into(),
            new_password: "NewPass!234".into(),
        }),
    )
    .await;
    assert_eq!(resp.status(), 200);

    let revoked: bool = sqlx::query_scalar(
        "SELECT revoked FROM isahl_auth.refresh_tokens WHERE user_id = $1 AND token_hash = $2",
    )
    .bind(user)
    .bind(format!("rt-confirm-{user}"))
    .fetch_one(&pool)
    .await
    .expect("refresh row");
    assert!(revoked, "confirm MUST revoke existing refresh tokens");

    let status: String =
        sqlx::query_scalar("SELECT status FROM isahl_auth.sso_sessions WHERE id = $1")
            .bind(session_id)
            .fetch_one(&pool)
            .await
            .expect("session row");
    assert_eq!(status, "revoked", "confirm MUST revoke active sessions");

    let reason: Option<String> = sqlx::query_scalar(
        "SELECT revocation_reason FROM isahl_auth.session_revocations WHERE session_id = $1",
    )
    .bind(session_id)
    .fetch_one(&pool)
    .await
    .expect("session revocation audit row");
    assert_eq!(reason.as_deref(), Some("password_reset"));

    sqlx::query("DELETE FROM isahl_auth.session_revocations WHERE session_id = $1")
        .bind(session_id)
        .execute(&pool)
        .await
        .ok();
    sqlx::query("DELETE FROM isahl_auth.sso_sessions WHERE id = $1")
        .bind(session_id)
        .execute(&pool)
        .await
        .ok();
    sqlx::query("DELETE FROM isahl_auth.refresh_tokens WHERE user_id = $1")
        .bind(user)
        .execute(&pool)
        .await
        .ok();
    sqlx::query("DELETE FROM isahl_auth.auth_user_emails WHERE fk_user = $1")
        .bind(user)
        .execute(&pool)
        .await
        .ok();
    sqlx::query("DELETE FROM isahl_auth.auth_users WHERE id = $1")
        .bind(user)
        .execute(&pool)
        .await
        .ok();
}
