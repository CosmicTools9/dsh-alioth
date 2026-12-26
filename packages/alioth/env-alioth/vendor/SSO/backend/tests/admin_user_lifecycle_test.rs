//! 管理端登录用户删除 / 禁用权限边界与软删除行为集成测试。
//!
//! 判据：
//! - 非 isahl/system 管理员调用删除、禁用、PUT 禁用旁路 → 403 且目标不变；
//! - isahl 调用 `POST /users/{id}/disable` → 软禁用（保留于列表）；
//! - isahl 调用 `DELETE /users/{id}` → 软删除（settings.deleted_at 写入、列表/详情隐藏）。

mod common;

use actix_web::{http::StatusCode, test, web, App};
use gateway_sso::auth::jwt::{configure_token_validation, encode_access_token, Claims};
use gateway_sso::auth::AuthState;
use serde_json::json;
use sqlx::PgPool;

async fn seed_admin(pool: &PgPool, username: &str) -> i64 {
    sqlx::query_scalar(
        "INSERT INTO isahl_auth.auth_users (id, username, status, is_active, created_at, updated_at) \
         VALUES (isahl.gen_next_zuid(), $1, 'active', true, NOW(), NOW()) \
         ON CONFLICT (username) DO UPDATE SET status = 'active', is_active = true, updated_at = NOW() \
         RETURNING id",
    )
    .bind(username)
    .fetch_one(pool)
    .await
    .expect("seed admin user")
}

async fn ensure_admin_binding(pool: &PgPool, admin_id: i64) {
    sqlx::query(
        "INSERT INTO isahl_auth.ngac_policy_class (o_name) VALUES ('default') ON CONFLICT DO NOTHING",
    )
    .execute(pool)
    .await
    .ok();
    let pc: i64 = sqlx::query_scalar(
        "SELECT id FROM isahl_auth.ngac_policy_class WHERE o_name='default' LIMIT 1",
    )
    .fetch_one(pool)
    .await
    .expect("policy class");
    sqlx::query(
        "INSERT INTO isahl_auth.ngac_user_attribute (o_name, fk_policy_class, created_at, updated_at) \
         VALUES ('admin', $1, NOW(), NOW()) \
         ON CONFLICT (o_name, fk_policy_class) WHERE (deleted_at IS NULL) DO NOTHING",
    )
    .bind(pc)
    .execute(pool)
    .await
    .ok();
    let admin_ua: i64 = sqlx::query_scalar(
        "SELECT id FROM isahl_auth.ngac_user_attribute \
         WHERE o_name='admin' AND fk_policy_class = $1 AND deleted_at IS NULL LIMIT 1",
    )
    .bind(pc)
    .fetch_one(pool)
    .await
    .expect("admin UA");
    sqlx::query(
        "INSERT INTO isahl_auth.ngac_user_rr_attribute (fk_user, fk_user_attribute, created_at, updated_at) \
         VALUES ($1, $2, NOW(), NOW()) ON CONFLICT DO NOTHING",
    )
    .bind(admin_id)
    .bind(admin_ua)
    .execute(pool)
    .await
    .ok();
}

fn mint_token(ast: &AuthState, user_id: i64) -> String {
    configure_token_validation(
        "http://localhost:9002".to_string(),
        "http://localhost:9002".to_string(),
    );
    encode_access_token(
        &Claims::new(&user_id.to_string(), "", false),
        &ast.jwt_private_key,
    )
    .expect("mint token")
}

async fn ensure_api_tokens_table(pool: &PgPool) {
    sqlx::query(
        r#"
        CREATE TABLE IF NOT EXISTS isahl_auth.api_tokens (
            id bigint PRIMARY KEY DEFAULT isahl.gen_next_zuid(),
            user_id bigint NOT NULL,
            notice text,
            token_hash character varying(128) NOT NULL,
            scopes jsonb NOT NULL DEFAULT '{}'::jsonb,
            expires_at timestamptz,
            last_used_at timestamptz,
            revoked boolean NOT NULL DEFAULT false,
            created_at timestamptz NOT NULL DEFAULT now(),
            updated_at timestamptz NOT NULL DEFAULT now()
        )
        "#,
    )
    .execute(pool)
    .await
    .expect("ensure api_tokens table");
}

async fn cleanup_user(pool: &PgPool, user_id: i64) {
    let _ = ::common::testing::cleanup_exec!(
        pool,
        "DELETE FROM isahl_auth.api_tokens WHERE user_id = $1",
        user_id
    );
    let _ = ::common::testing::cleanup_exec!(
        pool,
        "DELETE FROM isahl_auth.refresh_tokens WHERE user_id = $1",
        user_id
    );
    let _ = ::common::testing::cleanup_exec!(
        pool,
        "DELETE FROM isahl_auth.sso_sessions WHERE user_id = $1",
        user_id
    );
    let _ = ::common::testing::cleanup_exec!(
        pool,
        "DELETE FROM isahl_auth.auth_user_emails WHERE fk_user = $1",
        user_id
    );
    let _ = ::common::testing::cleanup_exec!(
        pool,
        "DELETE FROM isahl_auth.ngac_user_rr_attribute WHERE fk_user = $1",
        user_id
    );
    let _ = ::common::testing::cleanup_exec!(
        pool,
        "DELETE FROM isahl_auth.auth_users WHERE id = $1",
        user_id
    );
}

#[tokio::test]
async fn admin_user_delete_and_disable_require_isahl_or_system_actor() {
    let pool = ::common::testing::connect_test_db().await;
    common::ensure_auth_users(&pool)
        .await
        .expect("ensure auth_users");
    gateway_sso::ngac::ensure::ensure_ngac_extension_tables(&pool).await;
    let ast = common::test_auth_state();

    ensure_api_tokens_table(&pool).await;
    let suffix = uuid::Uuid::new_v4().simple().to_string();
    let regular_admin_name = format!("regular_admin_{suffix}");
    let regular_admin_id = seed_admin(&pool, &regular_admin_name).await;
    ensure_admin_binding(&pool, regular_admin_id).await;

    let isahl_id = seed_admin(&pool, "isahl").await;
    ensure_admin_binding(&pool, isahl_id).await;

    let target_disabled_id = seed_admin(&pool, &format!("target_disable_{suffix}")).await;
    let target_deleted_id = seed_admin(&pool, &format!("target_delete_{suffix}")).await;

    let app = test::init_service(
        App::new()
            .app_data(web::Data::new(pool.clone()))
            .app_data(web::Data::new(ast.clone()))
            .configure(gateway_sso::admin::configure),
    )
    .await;

    let regular_token = mint_token(&ast, regular_admin_id);
    let isahl_token = mint_token(&ast, isahl_id);

    // 1) 非特权管理员：删除 / 禁用 / PUT 禁用旁路均 403。
    let resp = test::call_service(
        &app,
        test::TestRequest::delete()
            .uri(&format!("/api/admin/users/{target_deleted_id}"))
            .insert_header(("Authorization", format!("Bearer {regular_token}")))
            .to_request(),
    )
    .await;
    assert_eq!(
        resp.status(),
        StatusCode::FORBIDDEN,
        "non-privileged delete must be 403"
    );

    let resp = test::call_service(
        &app,
        test::TestRequest::post()
            .uri(&format!("/api/admin/users/{target_disabled_id}/disable"))
            .insert_header(("Authorization", format!("Bearer {regular_token}")))
            .to_request(),
    )
    .await;
    assert_eq!(
        resp.status(),
        StatusCode::FORBIDDEN,
        "non-privileged disable must be 403"
    );

    let resp = test::call_service(
        &app,
        test::TestRequest::put()
            .uri(&format!("/api/admin/users/{target_disabled_id}"))
            .insert_header(("Authorization", format!("Bearer {regular_token}")))
            .set_json(json!({"is_active": false}))
            .to_request(),
    )
    .await;
    assert_eq!(
        resp.status(),
        StatusCode::FORBIDDEN,
        "non-privileged disable via PUT must be 403"
    );

    let active: bool =
        sqlx::query_scalar("SELECT is_active FROM isahl_auth.auth_users WHERE id = $1")
            .bind(target_disabled_id)
            .fetch_one(&pool)
            .await
            .expect("target row");
    assert!(active, "target must remain active after rejected requests");

    // 2) isahl：显式禁用成功且仍在列表中（disabled）。
    let resp = test::call_service(
        &app,
        test::TestRequest::post()
            .uri(&format!("/api/admin/users/{target_disabled_id}/disable"))
            .insert_header(("Authorization", format!("Bearer {isahl_token}")))
            .to_request(),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK, "isahl disable must succeed");
    let row: (String, bool) =
        sqlx::query_as("SELECT status::text, is_active FROM isahl_auth.auth_users WHERE id = $1")
            .bind(target_disabled_id)
            .fetch_one(&pool)
            .await
            .expect("disabled row");
    assert_eq!(row, ("disabled".to_string(), false));

    // 3) isahl：硬删除成功；账号行物理移除、凭据清理、详情 404（change-auth-user-hard-delete）。
    sqlx::query(
        "INSERT INTO isahl_auth.api_tokens (user_id, notice, token_hash) VALUES ($1, 'delete-test', $2)",
    )
    .bind(target_deleted_id)
    .bind(format!("delete-test-hash-{suffix}"))
    .execute(&pool)
    .await
    .expect("seed api token");
    let resp = test::call_service(
        &app,
        test::TestRequest::delete()
            .uri(&format!("/api/admin/users/{target_deleted_id}"))
            .insert_header(("Authorization", format!("Bearer {isahl_token}")))
            .to_request(),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK, "isahl delete must succeed");

    let remaining: i64 =
        sqlx::query_scalar("SELECT count(*) FROM isahl_auth.auth_users WHERE id = $1")
            .bind(target_deleted_id)
            .fetch_one(&pool)
            .await
            .expect("deleted row must be physically removed");
    assert_eq!(remaining, 0, "hard delete must remove the auth_users row");

    let leftover_tokens: i64 =
        sqlx::query_scalar("SELECT count(*) FROM isahl_auth.api_tokens WHERE user_id = $1")
            .bind(target_deleted_id)
            .fetch_one(&pool)
            .await
            .expect("count api tokens");
    assert_eq!(
        leftover_tokens, 0,
        "hard delete must clean api_tokens rows (no FK cascade)"
    );

    let resp = test::call_service(
        &app,
        test::TestRequest::get()
            .uri(&format!("/api/admin/users/{target_deleted_id}"))
            .insert_header(("Authorization", format!("Bearer {isahl_token}")))
            .to_request(),
    )
    .await;
    assert_eq!(
        resp.status(),
        StatusCode::NOT_FOUND,
        "deleted user detail must be 404"
    );

    let resp = test::call_service(
        &app,
        test::TestRequest::get()
            .uri(&format!(
                "/api/admin/users?limit=500&q=target_delete_{suffix}"
            ))
            .insert_header(("Authorization", format!("Bearer {isahl_token}")))
            .to_request(),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);
    let body: serde_json::Value = test::read_body_json(resp).await;
    assert_eq!(
        body["users"].as_array().map(Vec::len),
        Some(0),
        "deleted user must be hidden from list"
    );

    cleanup_user(&pool, target_disabled_id).await;
    cleanup_user(&pool, target_deleted_id).await;
    cleanup_user(&pool, regular_admin_id).await;
}

#[tokio::test]
async fn admin_reset_password_revokes_refresh_tokens_and_sessions() {
    let pool = ::common::testing::connect_test_db().await;
    common::ensure_auth_users(&pool)
        .await
        .expect("ensure auth_users");
    gateway_sso::ngac::ensure::ensure_ngac_extension_tables(&pool).await;
    let ast = common::test_auth_state();

    let suffix = uuid::Uuid::new_v4().simple().to_string();
    let isahl_id = seed_admin(&pool, "isahl").await;
    ensure_admin_binding(&pool, isahl_id).await;
    let target_id = seed_admin(&pool, &format!("target_reset_{suffix}")).await;

    let session_token = format!("sess-reset-{suffix}");
    let session_id: i64 = sqlx::query_scalar(
        "INSERT INTO isahl_auth.sso_sessions (user_id, session_token, status, expires_at) \
         VALUES ($1, $2, 'active', NOW() + INTERVAL '1 day') RETURNING id",
    )
    .bind(target_id)
    .bind(&session_token)
    .fetch_one(&pool)
    .await
    .expect("seed session");
    sqlx::query(
        "INSERT INTO isahl_auth.refresh_tokens (user_id, token_hash, expires_at) \
         VALUES ($1, $2, NOW() + INTERVAL '1 day')",
    )
    .bind(target_id)
    .bind(format!("rt-reset-hash-{suffix}"))
    .execute(&pool)
    .await
    .expect("seed refresh token");

    let app = test::init_service(
        App::new()
            .app_data(web::Data::new(pool.clone()))
            .app_data(web::Data::new(ast.clone()))
            .configure(gateway_sso::admin::configure),
    )
    .await;
    let isahl_token = mint_token(&ast, isahl_id);
    let resp = test::call_service(
        &app,
        test::TestRequest::post()
            .uri(&format!("/api/admin/users/{target_id}/reset-password"))
            .insert_header(("Authorization", format!("Bearer {isahl_token}")))
            .set_json(json!({"new_password": "NewPass!234"}))
            .to_request(),
    )
    .await;
    assert_eq!(
        resp.status(),
        StatusCode::OK,
        "admin reset password must succeed"
    );

    let revoked: bool = sqlx::query_scalar(
        "SELECT revoked FROM isahl_auth.refresh_tokens WHERE user_id = $1 AND token_hash = $2",
    )
    .bind(target_id)
    .bind(format!("rt-reset-hash-{suffix}"))
    .fetch_one(&pool)
    .await
    .expect("refresh row");
    assert!(revoked, "admin reset MUST revoke existing refresh tokens");

    let status: String =
        sqlx::query_scalar("SELECT status FROM isahl_auth.sso_sessions WHERE id = $1")
            .bind(session_id)
            .fetch_one(&pool)
            .await
            .expect("session row");
    assert_eq!(status, "revoked", "admin reset MUST revoke active sessions");

    let reason: Option<String> = sqlx::query_scalar(
        "SELECT revocation_reason FROM isahl_auth.session_revocations WHERE session_id = $1",
    )
    .bind(session_id)
    .fetch_one(&pool)
    .await
    .expect("session revocation audit row");
    assert_eq!(reason.as_deref(), Some("admin_reset_password"));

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
        .bind(target_id)
        .execute(&pool)
        .await
        .ok();
    cleanup_user(&pool, target_id).await;
}

#[tokio::test]
async fn admin_revoke_session_sets_revoked_status() {
    let pool = ::common::testing::connect_test_db().await;
    common::ensure_auth_users(&pool)
        .await
        .expect("ensure auth_users");
    gateway_sso::ngac::ensure::ensure_ngac_extension_tables(&pool).await;
    let ast = common::test_auth_state();

    let suffix = uuid::Uuid::new_v4().simple().to_string();
    let isahl_id = seed_admin(&pool, "isahl").await;
    ensure_admin_binding(&pool, isahl_id).await;
    let target_id = seed_admin(&pool, &format!("target_session_{suffix}")).await;
    let session_token = format!("sess-admin-revoke-{suffix}");
    let session_id: i64 = sqlx::query_scalar(
        "INSERT INTO isahl_auth.sso_sessions (user_id, session_token, status, expires_at) \
         VALUES ($1, $2, 'active', NOW() + INTERVAL '1 day') RETURNING id",
    )
    .bind(target_id)
    .bind(&session_token)
    .fetch_one(&pool)
    .await
    .expect("seed session");

    let app = test::init_service(
        App::new()
            .app_data(web::Data::new(pool.clone()))
            .app_data(web::Data::new(ast.clone()))
            .configure(gateway_sso::admin::configure),
    )
    .await;
    let isahl_token = mint_token(&ast, isahl_id);
    let resp = test::call_service(
        &app,
        test::TestRequest::delete()
            .uri(&format!("/api/admin/sessions/{session_token}"))
            .insert_header(("Authorization", format!("Bearer {isahl_token}")))
            .to_request(),
    )
    .await;
    assert_eq!(
        resp.status(),
        StatusCode::OK,
        "admin session revoke must succeed"
    );

    let status: String =
        sqlx::query_scalar("SELECT status FROM isahl_auth.sso_sessions WHERE id = $1")
            .bind(session_id)
            .fetch_one(&pool)
            .await
            .expect("session row");
    assert_eq!(status, "revoked");

    sqlx::query("DELETE FROM isahl_auth.sso_sessions WHERE id = $1")
        .bind(session_id)
        .execute(&pool)
        .await
        .ok();
    cleanup_user(&pool, target_id).await;
}
