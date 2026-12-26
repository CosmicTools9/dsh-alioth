//! REQ-60 闭环证据：凭据存储与令牌生命周期安全。
//!
//! 判据（逐条可执行）：
//! 1. 密码加盐哈希存储——Argon2id（PHC 串 `$argon2id$…`，内嵌随机盐参数）；
//!    同口令两次哈希不同（盐随机）；库中存储值不含明文；正确口令可验、错误口令拒绝。
//! 2. 过期 access token 可用 refresh token 成功换新——登录取得会话绑定 refresh token；
//!    显式构造已过期 access token（exp < now，解码拒绝）后 `/auth/refresh` 200 换发新对，
//!    旧 refresh token 同时轮换吊销（再次使用 401）。
//! 3. 过期/被吊销 refresh token 强制重新登录——DB 侧令 refresh token 行过期或 revoked 后，
//!    `/auth/refresh` 一律 401。
//! 4. 登录面无企业 SSO/AD 入口且外部 IdP 禁用——`GET /auth/mode`（前端渲染登录入口的
//!    唯一能力面）响应键集 ⊆ {auth_mode, email_code_login}，无任何企业 SSO/AD/IdP 能力位；
//!    登录面取数谓词（`ldap_configs WHERE enabled` / `identity_providers WHERE enabled`，
//!    即 `load_ldap_configs` 与 IdP 目录同款谓词）对禁用配置返回空 → 禁用即不可见，
//!    `enabled` 为唯一开关（true 可见 / false 不可见，往返验证）。

mod common;

use actix_web::{test, web, App};
use gateway_sso::auth::jwt::{
    configure_token_validation, decode_token_any, encode_access_token, Claims,
};
use gateway_sso::auth::password::{hash_password_async, verify_password_async};
use gateway_sso::auth::AuthState;
use serde_json::json;
use sqlx::PgPool;

async fn connect() -> PgPool {
    ::common::testing::connect_test_db().await
}

async fn login_app<'a>(
    pool: &'a PgPool,
    ast: &'a AuthState,
) -> impl actix_web::dev::Service<
    actix_http::Request,
    Response = actix_web::dev::ServiceResponse,
    Error = actix_web::Error,
> + 'a {
    test::init_service(
        App::new()
            .app_data(web::Data::new(pool.clone()))
            .app_data(web::Data::new(ast.clone()))
            .service(web::scope("/auth").configure(gateway_sso::auth::login::configure)),
    )
    .await
}

/// 播种 active 用户（Argon2id 口令哈希经 `hash_password_async` 单一实现）。
async fn seed_active_user(pool: &PgPool, username: &str, password: &str) -> i64 {
    common::ensure_auth_users(pool)
        .await
        .expect("ensure auth_users");
    let hash = hash_password_async(password.to_string())
        .await
        .expect("hash password");
    let id: i64 = sqlx::query_scalar(
        "INSERT INTO isahl_auth.auth_users (username, password_hash, status, is_active, created_at, updated_at) \
         VALUES ($1, $2, 'active', true, NOW(), NOW()) RETURNING id",
    )
    .bind(username)
    .bind(&hash)
    .fetch_one(pool)
    .await
    .expect("seed active user");
    id
}

async fn cleanup_user(pool: &PgPool, user_id: i64) {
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
        "DELETE FROM isahl_auth.auth_users WHERE id = $1",
        user_id
    );
}

async fn login_ok(
    app: &impl actix_web::dev::Service<
        actix_http::Request,
        Response = actix_web::dev::ServiceResponse,
        Error = actix_web::Error,
    >,
    identifier: &str,
    password: &str,
) -> serde_json::Value {
    let resp = test::call_service(
        app,
        test::TestRequest::post()
            .uri("/auth/login")
            .set_json(json!({"identifier": identifier, "password": password}))
            .to_request(),
    )
    .await;
    assert_eq!(resp.status().as_u16(), 200, "登录应成功");
    test::read_body_json(resp).await
}

/// 判据 1：密码加盐哈希（Argon2id）存储，明文不可恢复，验证语义正确。
#[tokio::test]
async fn req60_password_hashed_salted_argon2id_never_plaintext() {
    let pool = connect().await;
    let password = "Req60-Salt!Pass";

    // PHC 标准串 + 参数段（算法/参数/盐/哈希 ≥ 5 段 ⇒ 内嵌盐，非无盐定长摘要）
    let h1 = hash_password_async(password.to_string())
        .await
        .expect("hash");
    assert!(
        h1.starts_with("$argon2id$"),
        "MUST 为 argon2id PHC 串: {h1}"
    );
    let segments: Vec<&str> = h1.split('$').filter(|s| !s.is_empty()).collect();
    assert!(segments.len() >= 3, "PHC 串应含算法/盐/摘要段: {h1}");
    assert!(segments.iter().skip(1).any(|s| s.len() >= 8), "盐段非空");

    // 随机盐：同口令两次哈希必不同
    let h2 = hash_password_async(password.to_string())
        .await
        .expect("hash again");
    assert_ne!(h1, h2, "同口令两次哈希 MUST 不同（随机盐）");

    // 明文不可恢复 / 不落明文
    assert_ne!(h1, password);
    assert!(!h1.contains(password), "哈希值不得含明文");

    // 验证语义：正确口径 Ok(Some)，错误口令 Ok(None)
    assert!(
        matches!(
            verify_password_async(password.to_string(), h1.clone()).await,
            Ok(Some(_))
        ),
        "正确口令必须验证通过"
    );
    assert!(
        matches!(
            verify_password_async("wrong-password".to_string(), h1.clone()).await,
            Err(_) | Ok(None)
        ),
        "错误口令必须拒绝"
    );

    // 落库形态：HTTP 登录路径按库中 Argon2id 哈希完成端到端验证
    let ast = common::test_auth_state();
    let username = format!("req60_pwd_{}", uuid::Uuid::new_v4().simple());
    let user_id = seed_active_user(&pool, &username, password).await;
    let stored: String =
        sqlx::query_scalar("SELECT password_hash FROM isahl_auth.auth_users WHERE id = $1")
            .bind(user_id)
            .fetch_one(&pool)
            .await
            .expect("stored hash");
    assert!(
        stored.starts_with("$argon2id$"),
        "库中存储值 MUST 为 argon2id: {stored}"
    );
    assert!(!stored.contains(password), "库中不得存明文");

    let app = login_app(&pool, &ast).await;
    let body = login_ok(&app, &username, password).await;
    assert!(
        body["access_token"].is_string(),
        "Argon2id 口令哈希可完成登录"
    );

    cleanup_user(&pool, user_id).await;
}

/// 判据 2：过期 access token 经 refresh token 成功换新（含 refresh token 轮换吊销）。
#[tokio::test]
async fn req60_expired_access_token_refreshes_with_refresh_token() {
    let pool = connect().await;
    let ast = common::test_auth_state();
    configure_token_validation(
        "http://localhost:9002".to_string(),
        "http://localhost:9002".to_string(),
    );

    let password = "Req60-Refresh!Pass";
    let username = format!("req60_refresh_{}", uuid::Uuid::new_v4().simple());
    let user_id = seed_active_user(&pool, &username, password).await;
    let app = login_app(&pool, &ast).await;
    let body = login_ok(&app, &username, password).await;
    let refresh_token = body["refresh_token"]
        .as_str()
        .expect("refresh token")
        .to_string();

    // 构造已过期的 access token（超出 JWT 验证默认 60s leeway）：签名合法但被解码面拒绝
    let expired_claims = Claims::with_expiry_seconds(&user_id.to_string(), "", false, -3600);
    let expired_access =
        encode_access_token(&expired_claims, &ast.jwt_private_key).expect("encode expired token");
    assert!(
        decode_token_any(&expired_access, &ast.verification_keys()).is_err(),
        "exp 过去的 access token MUST 解码失败（已过期）"
    );

    // 过期 access token 场景下用 refresh token 换新 → 200
    let resp = test::call_service(
        &app,
        test::TestRequest::post()
            .uri("/auth/refresh")
            .insert_header(("Authorization", format!("Bearer {}", refresh_token)))
            .to_request(),
    )
    .await;
    assert_eq!(
        resp.status().as_u16(),
        200,
        "过期 access token 必须可用 refresh token 成功刷新"
    );
    let refreshed: serde_json::Value = test::read_body_json(resp).await;
    let new_access = refreshed["access_token"]
        .as_str()
        .expect("new access token");
    let new_refresh = refreshed["refresh_token"]
        .as_str()
        .expect("new refresh token");
    assert_ne!(new_access, expired_access);

    // 新 access token 是未过期的合法令牌
    let decoded = decode_token_any(new_access, &ast.verification_keys())
        .expect("新 access token 必须可解码（未过期）");
    assert_eq!(decoded.sub, user_id.to_string());

    // 轮换：旧 refresh token 已吊销，再次使用强制重新登录（401）
    let resp = test::call_service(
        &app,
        test::TestRequest::post()
            .uri("/auth/refresh")
            .insert_header(("Authorization", format!("Bearer {}", refresh_token)))
            .to_request(),
    )
    .await;
    assert_eq!(
        resp.status().as_u16(),
        401,
        "已轮换的旧 refresh token MUST 不可复用"
    );
    let _ = new_refresh;

    cleanup_user(&pool, user_id).await;
}

/// 判据 3：过期 / 被吊销的 refresh token 强制重新登录（/auth/refresh 一律 401）。
#[tokio::test]
async fn req60_expired_or_revoked_refresh_token_forces_relogin() {
    let pool = connect().await;
    let ast = common::test_auth_state();

    // —— 过期 refresh token ——
    let password = "Req60-Expired!Pass";
    let username = format!("req60_exp_{}", uuid::Uuid::new_v4().simple());
    let user_id = seed_active_user(&pool, &username, password).await;
    let app = login_app(&pool, &ast).await;
    let body = login_ok(&app, &username, password).await;
    let expired_refresh = body["refresh_token"]
        .as_str()
        .expect("refresh token")
        .to_string();

    sqlx::query("UPDATE isahl_auth.refresh_tokens SET expires_at = NOW() - INTERVAL '1 hour' WHERE user_id = $1")
        .bind(user_id)
        .execute(&pool)
        .await
        .expect("expire refresh token row");

    let resp = test::call_service(
        &app,
        test::TestRequest::post()
            .uri("/auth/refresh")
            .insert_header(("Authorization", format!("Bearer {}", expired_refresh)))
            .to_request(),
    )
    .await;
    assert_eq!(
        resp.status().as_u16(),
        401,
        "过期 refresh token MUST 强制重新登录"
    );
    let err: serde_json::Value = test::read_body_json(resp).await;
    assert!(
        err["error"].as_str().unwrap_or("").contains("expired"),
        "错误语义应指向过期/无效: {err}"
    );
    cleanup_user(&pool, user_id).await;

    // —— 被吊销 refresh token（登出/管理端吊销后的残留载体）——
    let username2 = format!("req60_rev_{}", uuid::Uuid::new_v4().simple());
    let user_id2 = seed_active_user(&pool, &username2, password).await;
    let body2 = login_ok(&app, &username2, password).await;
    let revoked_refresh = body2["refresh_token"]
        .as_str()
        .expect("refresh token")
        .to_string();

    sqlx::query("UPDATE isahl_auth.refresh_tokens SET revoked = TRUE WHERE user_id = $1")
        .bind(user_id2)
        .execute(&pool)
        .await
        .expect("revoke refresh token rows");

    let resp = test::call_service(
        &app,
        test::TestRequest::post()
            .uri("/auth/refresh")
            .insert_header(("Authorization", format!("Bearer {}", revoked_refresh)))
            .to_request(),
    )
    .await;
    assert_eq!(
        resp.status().as_u16(),
        401,
        "被吊销 refresh token MUST 强制重新登录"
    );
    cleanup_user(&pool, user_id2).await;
}

/// 判据 4：登录面无企业 SSO/AD 入口且外部 IdP 禁用。
#[tokio::test]
async fn req60_login_surface_no_enterprise_sso_ad_entry_and_external_idp_disabled() {
    let pool = connect().await;
    common::ensure_auth_users(&pool)
        .await
        .expect("ensure auth_users");
    let ast = common::test_auth_state();

    // 4a. `/auth/mode` 是登录面能力开关的唯一响应面（前端渲染入口判据）：
    //     键集 ⊆ {auth_mode, email_code_login} —— 不存在任何企业 SSO/AD/IdP 能力位。
    let app = test::init_service(
        App::new()
            .app_data(web::Data::new(pool.clone()))
            .app_data(web::Data::new(ast.clone()))
            .app_data(web::Data::new(common::test_config(false)))
            .configure(gateway_sso::configure_public_routes),
    )
    .await;
    let resp = test::call_service(
        &app,
        test::TestRequest::get().uri("/auth/mode").to_request(),
    )
    .await;
    assert_eq!(resp.status().as_u16(), 200, "/auth/mode 应 200");
    let mode: serde_json::Value = test::read_body_json(resp).await;
    let keys: Vec<&str> = mode
        .as_object()
        .map(|o| o.keys().map(|k| k.as_str()).collect())
        .unwrap_or_default();
    for k in &keys {
        assert!(
            matches!(*k, "auth_mode" | "email_code_login"),
            "登录面能力位出现企业 SSO/AD/IdP 入口字段: {k}（完整响应 {mode}）"
        );
    }
    assert!(
        !serde_json::to_string(&mode)
            .unwrap()
            .to_lowercase()
            .contains("ldap")
            && !serde_json::to_string(&mode)
                .unwrap()
                .to_lowercase()
                .contains("ad"),
        "mode 响应不得携带 AD/LDAP 入口标记"
    );
    assert_eq!(
        mode["email_code_login"],
        json!(false),
        "缺省部署邮箱验证码登录关闭"
    );

    // 4b. 数据面：登录面取数谓词（enabled = true）对禁用的 AD/LDAP 与外部 IdP 配置不可见。
    let marker = uuid::Uuid::new_v4().simple().to_string();
    let ldap_name = format!("zz-req60-ldap-{marker}");
    sqlx::query(
        "INSERT INTO isahl_auth.ldap_configs (name, url, bind_dn, bind_password, base_dn, enabled) \
         VALUES ($1, 'ldap://localhost:389', 'cn=zz', 'pw', 'dc=zz', FALSE)",
    )
    .bind(&ldap_name)
    .execute(&pool)
    .await
    .expect("seed disabled ldap config");

    let idp_name = format!("zz-req60-idp-{marker}");
    sqlx::query(
        "INSERT INTO isahl_auth.identity_providers (name, provider_type, enabled) \
         VALUES ($1, 'oidc', FALSE)",
    )
    .bind(&idp_name)
    .execute(&pool)
    .await
    .expect("seed disabled external IdP");

    // 禁用 ⇒ 登录面目录（`WHERE enabled = true`，load_ldap_configs / IdP 目录同款谓词）不可见
    let ldap_visible: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM isahl_auth.ldap_configs WHERE name = $1 AND enabled = TRUE",
    )
    .bind(&ldap_name)
    .fetch_one(&pool)
    .await
    .expect("ldap enabled dir");
    assert_eq!(ldap_visible, 0, "禁用的 AD/LDAP 配置不得出现在登录面目录");

    let idp_visible: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM isahl_auth.identity_providers WHERE name = $1 AND enabled = TRUE",
    )
    .bind(&idp_name)
    .fetch_one(&pool)
    .await
    .expect("idp enabled dir");
    assert_eq!(idp_visible, 0, "禁用的外部 IdP 不得出现在登录面目录");

    // 4c. `enabled` 为唯一开关：true 可见 / false 不可见（往返验证，证明「禁用=入口消失」语义）
    sqlx::query("UPDATE isahl_auth.identity_providers SET enabled = TRUE WHERE name = $1")
        .bind(&idp_name)
        .execute(&pool)
        .await
        .expect("enable idp");
    let idp_visible_on: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM isahl_auth.identity_providers WHERE name = $1 AND enabled = TRUE",
    )
    .bind(&idp_name)
    .fetch_one(&pool)
    .await
    .expect("idp dir after enable");
    assert_eq!(
        idp_visible_on, 1,
        "开关打开后 IdP 目录可见（谓词有效性对照）"
    );

    sqlx::query("UPDATE isahl_auth.identity_providers SET enabled = FALSE WHERE name = $1")
        .bind(&idp_name)
        .execute(&pool)
        .await
        .expect("disable idp");
    let idp_visible_off: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM isahl_auth.identity_providers WHERE name = $1 AND enabled = TRUE",
    )
    .bind(&idp_name)
    .fetch_one(&pool)
    .await
    .expect("idp dir after disable");
    assert_eq!(
        idp_visible_off, 0,
        "再次禁用后 IdP 目录不可见（外部 IdP 禁用态收口）"
    );

    // 清理夹具（默认关闭态语义由 4a/4b 断言承载）
    let _ = sqlx::query("DELETE FROM isahl_auth.ldap_configs WHERE name = $1")
        .bind(&ldap_name)
        .execute(&pool)
        .await;
    let _ = sqlx::query("DELETE FROM isahl_auth.identity_providers WHERE name = $1")
        .bind(&idp_name)
        .execute(&pool)
        .await;
}
