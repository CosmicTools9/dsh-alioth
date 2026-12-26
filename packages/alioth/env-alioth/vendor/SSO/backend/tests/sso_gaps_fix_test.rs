//! fix-sso-auth-gaps 缺口修复集成测试
//!
//! 覆盖：
//! - G4 housekeeping 周期清理（超保留期会话/刷新令牌物理删除 + 子表级联 + 有效行保留）
//! - G6c 签发订阅门禁（/auth/token client_credentials 无/有激活订阅）
//! - P1 注册邮箱验证（原门禁已废）：未验证 email 直接注册 → 201（不再 400 EMAIL_NOT_VERIFIED）
//! - P2 SCIM Groups PATCH（add/remove/replace/非法请求 400）
//!
//! 注：运行需共享测试库（aliothstudio_test）已含 isahl_auth 基础表与 isahl schema
//! 审批链（与既有 sso-gap 系列测试同假设）。测试数据用完即清，不残留。

mod common;

use actix_web::{test, web, App};
use serde_json::json;
use sqlx::PgPool;

async fn setup_pool() -> PgPool {
    ::common::testing::connect_test_db().await
}

async fn create_test_user(pool: &PgPool, tag: &str) -> i64 {
    let email = format!("gaps_{}_{}@test.local", tag, uuid::Uuid::new_v4().simple());
    // name/email 冗余列已下线：username 为唯一身份基点，email 唯一存储 = auth_user_emails
    let user_id: i64 = sqlx::query_scalar(
        "INSERT INTO isahl_auth.auth_users (username, password_hash, status, user_type, is_active, created_at, updated_at) \
         VALUES ($1, 'hash', 'active', 'standard', true, NOW(), NOW()) RETURNING id",
    )
    .bind(format!("{}_{}", tag, uuid::Uuid::new_v4().simple()))
    .fetch_one(pool)
    .await
    .expect("create test user");
    sqlx::query(
        "INSERT INTO isahl_auth.auth_user_emails (fk_user, email, is_primary, created_at, updated_at) \
         VALUES ($1, $2, TRUE, NOW(), NOW()) ON CONFLICT DO NOTHING",
    )
    .bind(user_id)
    .bind(&email)
    .execute(pool)
    .await
    .ok();
    user_id
}

async fn delete_user(pool: &PgPool, user_id: i64) {
    sqlx::query("DELETE FROM isahl_auth.sso_sessions WHERE user_id = $1")
        .bind(user_id)
        .execute(pool)
        .await
        .ok();
    sqlx::query("DELETE FROM isahl_auth.refresh_tokens WHERE user_id = $1")
        .bind(user_id)
        .execute(pool)
        .await
        .ok();
    sqlx::query("DELETE FROM isahl_auth.auth_user_emails WHERE fk_user = $1")
        .bind(user_id)
        .execute(pool)
        .await
        .ok();
    sqlx::query("DELETE FROM isahl_auth.auth_users WHERE id = $1")
        .bind(user_id)
        .execute(pool)
        .await
        .ok();
}

// ── G4：housekeeping 周期清理 ─────────────────────────────────────────────────

#[tokio::test]
async fn housekeeping_purges_expired_sessions_and_tokens() {
    let pool = setup_pool().await;
    common::setup_schema(&pool).await.ok();

    let user_id = create_test_user(&pool, "hk").await;

    // 超保留期（40 天前过期）expired 会话 + 关联 revocation 行
    let old_session: i64 = sqlx::query_scalar(
        "INSERT INTO isahl_auth.sso_sessions (user_id, session_token, status, created_at, last_activity_at, expires_at) \
         VALUES ($1, $2, 'expired', NOW() - INTERVAL '45 days', NOW() - INTERVAL '45 days', NOW() - INTERVAL '40 days') RETURNING id",
    )
    .bind(user_id)
    .bind(format!("old-expired-{}", uuid::Uuid::new_v4().simple()))
    .fetch_one(&pool)
    .await
    .expect("insert old expired session");
    sqlx::query(
        "INSERT INTO isahl_auth.session_revocations (id, session_id, user_id, revoked_at) \
         VALUES (isahl.gen_next_zuid(), $1, $2, NOW() - INTERVAL '40 days')",
    )
    .bind(old_session)
    .bind(user_id)
    .execute(&pool)
    .await
    .expect("insert revocation child row");

    // 超保留期 revoked 会话
    let old_revoked: i64 = sqlx::query_scalar(
        "INSERT INTO isahl_auth.sso_sessions (user_id, session_token, status, created_at, last_activity_at, expires_at) \
         VALUES ($1, $2, 'revoked', NOW() - INTERVAL '45 days', NOW() - INTERVAL '45 days', NOW() - INTERVAL '40 days') RETURNING id",
    )
    .bind(user_id)
    .bind(format!("old-revoked-{}", uuid::Uuid::new_v4().simple()))
    .fetch_one(&pool)
    .await
    .expect("insert old revoked session");

    // 保留：active 未过期会话
    let active_session: i64 = sqlx::query_scalar(
        "INSERT INTO isahl_auth.sso_sessions (user_id, session_token, status, expires_at) \
         VALUES ($1, $2, 'active', NOW() + INTERVAL '1 hour') RETURNING id",
    )
    .bind(user_id)
    .bind(format!("active-{}", uuid::Uuid::new_v4().simple()))
    .fetch_one(&pool)
    .await
    .expect("insert active session");

    // 超保留期 revoked / 过期 refresh token + 保留的活跃 token
    let old_token = format!("old-rt-{}", uuid::Uuid::new_v4().simple());
    sqlx::query(
        "INSERT INTO isahl_auth.refresh_tokens (user_id, token_hash, expires_at, revoked, created_at) \
         VALUES ($1, $2, NOW() - INTERVAL '40 days', TRUE, NOW() - INTERVAL '45 days')",
    )
    .bind(user_id)
    .bind(&old_token)
    .execute(&pool)
    .await
    .expect("insert old revoked token");
    let live_token = format!("live-rt-{}", uuid::Uuid::new_v4().simple());
    sqlx::query(
        "INSERT INTO isahl_auth.refresh_tokens (user_id, token_hash, expires_at, revoked, created_at) \
         VALUES ($1, $2, NOW() + INTERVAL '7 days', FALSE, NOW())",
    )
    .bind(user_id)
    .bind(&live_token)
    .execute(&pool)
    .await
    .expect("insert live token");

    gateway_sso::housekeeping::run_once(&pool)
        .await
        .expect("housekeeping round");

    let old_session_gone: bool = sqlx::query_scalar(
        "SELECT NOT EXISTS(SELECT 1 FROM isahl_auth.sso_sessions WHERE id = $1)",
    )
    .bind(old_session)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert!(old_session_gone, "expired>retention session must be purged");
    let revocation_gone: bool = sqlx::query_scalar(
        "SELECT NOT EXISTS(SELECT 1 FROM isahl_auth.session_revocations WHERE session_id = $1)",
    )
    .bind(old_session)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert!(revocation_gone, "child revocation row must cascade-delete");
    let old_revoked_gone: bool = sqlx::query_scalar(
        "SELECT NOT EXISTS(SELECT 1 FROM isahl_auth.sso_sessions WHERE id = $1)",
    )
    .bind(old_revoked)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert!(old_revoked_gone, "revoked>retention session must be purged");
    let active_kept: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM isahl_auth.sso_sessions WHERE id = $1 AND status = 'active')",
    )
    .bind(active_session)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert!(active_kept, "active session must be kept");
    let old_token_gone: bool = sqlx::query_scalar(
        "SELECT NOT EXISTS(SELECT 1 FROM isahl_auth.refresh_tokens WHERE token_hash = $1)",
    )
    .bind(old_token)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert!(old_token_gone, "revoked>retention token must be purged");
    let live_token_kept: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM isahl_auth.refresh_tokens WHERE token_hash = $1)",
    )
    .bind(live_token)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert!(live_token_kept, "live token must be kept");

    // 清理：先删会话行与 token，再删用户（FK 顺序）
    sqlx::query("DELETE FROM isahl_auth.sso_sessions WHERE user_id = $1")
        .bind(user_id)
        .execute(&pool)
        .await
        .ok();
    sqlx::query("DELETE FROM isahl_auth.refresh_tokens WHERE user_id = $1")
        .bind(user_id)
        .execute(&pool)
        .await
        .ok();
    delete_user(&pool, user_id).await;
}

// ── G6c：/auth/token 签发订阅门禁 ─────────────────────────────────────────────

#[tokio::test]
async fn client_credentials_requires_active_subscription() {
    let pool = setup_pool().await;
    common::setup_schema(&pool).await.ok();

    let auth_state = common::test_auth_state();
    let app = test::init_service(
        App::new()
            .app_data(web::Data::new(pool.clone()))
            .app_data(web::Data::new(auth_state.clone()))
            .route(
                "/auth/token",
                web::post().to(gateway_sso::auth::token::token_handler),
            ),
    )
    .await;

    // client 数据准备（无订阅）
    let user_id = create_test_user(&pool, "sub").await;
    let client_uuid = format!("gaps-{}", uuid::Uuid::new_v4().simple());
    let secret = uuid::Uuid::new_v4().to_string();
    let secret_hash = gateway_sso::auth::client_secret::hash_client_secret_async(secret.clone())
        .await
        .expect("hash secret");
    let client_id_i64: i64 = sqlx::query_scalar(
        "INSERT INTO isahl_auth.api_clients (client_id, client_type, client_name, secret_hash, scopes, fk_service_user, enabled) \
         VALUES ($1, 'oauth2', 'gaps-test', $2, ARRAY['read'], $3, true) RETURNING id",
    )
    .bind(&client_uuid)
    .bind(&secret_hash)
    .bind(user_id)
    .fetch_one(&pool)
    .await
    .expect("insert client");

    let token_req = |client_id: &str, client_secret: &str| {
        test::TestRequest::post()
            .uri("/auth/token")
            .set_form(json!({
                "grant_type": "client_credentials",
                "client_id": client_id,
                "client_secret": client_secret,
                "scope": "read",
            }))
            .to_request()
    };

    // 1. 无订阅 → 401 SUBSCRIPTION_INACTIVE
    let resp = test::call_service(&app, token_req(&client_uuid, &secret)).await;
    assert_eq!(
        resp.status().as_u16(),
        401,
        "no-subscription client must be rejected"
    );
    let body: serde_json::Value = test::read_body_json(resp).await;
    assert!(
        body["error_description"]
            .as_str()
            .unwrap_or("")
            .contains("SUBSCRIPTION_INACTIVE"),
        "expected SUBSCRIPTION_INACTIVE, got {:?}",
        body
    );
    // 失败路径 MUST NOT 记录使用时间（审计列语义：只有成功签发才算「用过」）
    let after_reject: Option<chrono::DateTime<chrono::Utc>> =
        sqlx::query_scalar("SELECT last_used_at FROM isahl_auth.api_clients WHERE id = $1")
            .bind(client_id_i64)
            .fetch_one(&pool)
            .await
            .expect("read last_used_at");
    assert!(
        after_reject.is_none(),
        "401 路径 MUST NOT 更新 last_used_at，实得 {after_reject:?}"
    );

    // 2. 补激活订阅 → 200 签发
    let plan_id: i64 = sqlx::query_scalar(
        "INSERT INTO isahl_auth.api_plans (code, tier, rate_limit_rps, burst, quota_daily, quota_monthly, enabled) \
         VALUES ('gaps-test-plan', 0, 1.0, 5, 1000, 30000, true) RETURNING id",
    )
    .fetch_one(&pool)
    .await
    .expect("insert plan");
    sqlx::query(
        "INSERT INTO isahl_auth.api_subscriptions (fk_client, fk_plan, status, starts_at) VALUES ($1, $2, 'active', NOW())",
    )
    .bind(client_id_i64)
    .bind(plan_id)
    .execute(&pool)
    .await
    .expect("insert subscription");

    let resp = test::call_service(&app, token_req(&client_uuid, &secret)).await;
    assert_eq!(
        resp.status().as_u16(),
        200,
        "active-subscription client must be issued"
    );
    let body: serde_json::Value = test::read_body_json(resp).await;
    assert!(body["access_token"].as_str().is_some());
    // 成功签发 MUST 记录 last_used_at（管理面凭此识别长期未用/僵尸凭据）
    let issued_at: Option<chrono::DateTime<chrono::Utc>> =
        sqlx::query_scalar("SELECT last_used_at FROM isahl_auth.api_clients WHERE id = $1")
            .bind(client_id_i64)
            .fetch_one(&pool)
            .await
            .expect("read last_used_at");
    assert!(
        issued_at.is_some(),
        "200 签发路径 MUST 更新 last_used_at（审计列）"
    );

    // 3. 订阅过期 → 再次 401
    sqlx::query("UPDATE isahl_auth.api_subscriptions SET expires_at = NOW() - INTERVAL '1 day' WHERE fk_client = $1")
        .bind(client_id_i64)
        .execute(&pool)
        .await
        .expect("expire subscription");
    let resp = test::call_service(&app, token_req(&client_uuid, &secret)).await;
    assert_eq!(
        resp.status().as_u16(),
        401,
        "expired subscription must be rejected"
    );
    // 失败路径 MUST NOT 覆盖已记录的使用时间
    let after_expiry: Option<chrono::DateTime<chrono::Utc>> =
        sqlx::query_scalar("SELECT last_used_at FROM isahl_auth.api_clients WHERE id = $1")
            .bind(client_id_i64)
            .fetch_one(&pool)
            .await
            .expect("read last_used_at");
    assert_eq!(
        after_expiry, issued_at,
        "401（订阅过期）MUST NOT 更新 last_used_at"
    );

    // 清理
    sqlx::query("DELETE FROM isahl_auth.api_subscriptions WHERE fk_client = $1")
        .bind(client_id_i64)
        .execute(&pool)
        .await
        .ok();
    sqlx::query("DELETE FROM isahl_auth.api_plans WHERE id = $1")
        .bind(plan_id)
        .execute(&pool)
        .await
        .ok();
    sqlx::query("DELETE FROM isahl_auth.api_clients WHERE id = $1")
        .bind(client_id_i64)
        .execute(&pool)
        .await
        .ok();
    delete_user(&pool, user_id).await;
}

// ── P1：注册不再要求邮箱验证（原门禁已废） ────────────────────────────────────

#[tokio::test]
async fn register_accepts_unverified_email() {
    let pool = setup_pool().await;
    common::setup_schema(&pool).await.ok();

    let auth_state = common::test_auth_state();
    let app = test::init_service(
        App::new()
            .app_data(web::Data::new(pool.clone()))
            .app_data(web::Data::new(auth_state.clone()))
            .service(web::scope("/auth").configure(gateway_sso::auth::login::configure)),
    )
    .await;

    let email = format!("unverified_{}@test.local", uuid::Uuid::new_v4().simple());
    let req = test::TestRequest::post()
        .uri("/auth/register")
        .set_json(json!({
            "email": email,
            "username": format!("uv_{}", uuid::Uuid::new_v4().simple()),
            "password": "TestPass123!"
        }))
        .to_request();
    let resp = test::call_service(&app, req).await;
    assert_eq!(
        resp.status().as_u16(),
        201,
        "unverified email registration must succeed"
    );
    let body: serde_json::Value = test::read_body_json(resp).await;
    assert!(
        !body["error"]
            .as_str()
            .unwrap_or("")
            .contains("EMAIL_NOT_VERIFIED"),
        "EMAIL_NOT_VERIFIED must not be returned, got {:?}",
        body
    );
    // 用户行已落库（email 唯一存储 = auth_user_emails）
    let user_id: Option<i64> = sqlx::query_scalar(
        "SELECT id FROM isahl_auth.auth_users \
          WHERE id IN (SELECT fk_user FROM isahl_auth.auth_user_emails WHERE email = $1) LIMIT 1",
    )
    .bind(&email)
    .fetch_optional(&pool)
    .await
    .unwrap();
    let user_id = user_id.expect("user row must be created for unverified email");

    // 清理
    delete_user(&pool, user_id).await;
}

// ── P2：SCIM Groups PATCH ─────────────────────────────────────────────────────
#[tokio::test]
async fn scim_groups_replace_restores_soft_deleted_members() {
    let pool = setup_pool().await;
    common::setup_schema(&pool).await.ok();

    std::env::set_var("SCIM_BEARER_TOKEN", "gaps-test-scim-token");

    let app = test::init_service(
        App::new()
            .app_data(web::Data::new(pool.clone()))
            .service(web::scope("/scim/v2").configure(gateway_sso::scim::configure)),
    )
    .await;

    // 确保 default policy class 存在（create_group 依赖）
    let existing: Option<i64> = sqlx::query_scalar(
        "SELECT id FROM isahl_auth.ngac_policy_class WHERE o_name = 'default' LIMIT 1",
    )
    .fetch_optional(&pool)
    .await
    .unwrap();
    if existing.is_none() {
        sqlx::query("INSERT INTO isahl_auth.ngac_policy_class (o_name) VALUES ('default')")
            .execute(&pool)
            .await
            .expect("insert default policy class");
    }

    let user_a = create_test_user(&pool, "scim_put_a").await;
    let user_b = create_test_user(&pool, "scim_put_b").await;
    let group_name = format!("gaps-put-group-{}", uuid::Uuid::new_v4().simple());
    let auth_header = ("Authorization", "Bearer gaps-test-scim-token");

    // 1. create_group：同一成员重复出现走 upsert（幂等，不产生重复行）
    let req = test::TestRequest::post()
        .uri("/scim/v2/Groups")
        .insert_header(auth_header)
        .set_json(json!({
            "displayName": group_name,
            "members": [
                {"value": user_a.to_string()},
                {"value": user_a.to_string()},
                {"value": user_b.to_string()}
            ]
        }))
        .to_request();
    let resp = test::call_service(&app, req).await;
    assert_eq!(resp.status().as_u16(), 201, "create group must succeed");
    let body: serde_json::Value = test::read_body_json(resp).await;
    let group_id: i64 = body["id"]
        .as_str()
        .expect("group id string")
        .parse()
        .expect("group id i64");

    let binding_ids: Vec<(i64, i64)> = sqlx::query_as(
        "SELECT fk_user, id FROM isahl_auth.ngac_user_rr_attribute \
         WHERE fk_user_attribute = $1 ORDER BY fk_user",
    )
    .bind(group_id)
    .fetch_all(&pool)
    .await
    .expect("member rows");
    assert_eq!(binding_ids.len(), 2, "duplicate member must collapse");
    let id_a = binding_ids
        .iter()
        .find(|(u, _)| *u == user_a)
        .map(|(_, id)| *id)
        .expect("row for user_a");
    let id_b = binding_ids
        .iter()
        .find(|(u, _)| *u == user_b)
        .map(|(_, id)| *id)
        .expect("row for user_b");

    // 2. replace_group 仅保留 A：A 恢复为同一有效行，B 软删（行保留）
    let put = |members: serde_json::Value| {
        test::TestRequest::put()
            .uri(&format!("/scim/v2/Groups/{}", group_id))
            .insert_header(auth_header)
            .set_json(json!({"displayName": group_name, "members": members}))
            .to_request()
    };
    let resp = test::call_service(&app, put(json!([{"value": user_a.to_string()}]))).await;
    assert_eq!(resp.status().as_u16(), 201, "replace group must succeed");
    let body: serde_json::Value = test::read_body_json(resp).await;
    let returned: Vec<String> = body["members"]
        .as_array()
        .map(|arr| {
            arr.iter()
                .filter_map(|m| m["value"].as_str().map(|s| s.to_string()))
                .collect()
        })
        .unwrap_or_default();
    assert_eq!(returned, vec![user_a.to_string()]);

    let (a_id, a_active): (i64, bool) = sqlx::query_as(
        "SELECT id, deleted_at IS NULL FROM isahl_auth.ngac_user_rr_attribute \
         WHERE fk_user = $1 AND fk_user_attribute = $2",
    )
    .bind(user_a)
    .bind(group_id)
    .fetch_one(&pool)
    .await
    .expect("row a after replace");
    assert_eq!(a_id, id_a, "retained member keeps same row id");
    assert!(a_active, "retained member stays active");
    let (b_id, b_deleted): (i64, bool) = sqlx::query_as(
        "SELECT id, deleted_at IS NOT NULL FROM isahl_auth.ngac_user_rr_attribute \
         WHERE fk_user = $1 AND fk_user_attribute = $2",
    )
    .bind(user_b)
    .bind(group_id)
    .fetch_one(&pool)
    .await
    .expect("row b after replace");
    assert_eq!(b_id, id_b, "removed member row kept for soft delete");
    assert!(b_deleted, "removed member must be soft-deleted");

    // 3. replace_group 重新加入 B：恢复同一软删行
    let resp = test::call_service(
        &app,
        put(json!([
            {"value": user_a.to_string()},
            {"value": user_b.to_string()}
        ])),
    )
    .await;
    assert_eq!(resp.status().as_u16(), 201, "replace re-add must succeed");
    let (b_id, b_active): (i64, bool) = sqlx::query_as(
        "SELECT id, deleted_at IS NULL FROM isahl_auth.ngac_user_rr_attribute \
         WHERE fk_user = $1 AND fk_user_attribute = $2",
    )
    .bind(user_b)
    .bind(group_id)
    .fetch_one(&pool)
    .await
    .expect("row b after re-add");
    assert_eq!(b_id, id_b, "re-added member restores same row id");
    assert!(b_active, "re-added member must be active");

    // 4. replace_group 仅保留 B：A 被软删
    let resp = test::call_service(&app, put(json!([{"value": user_b.to_string()}]))).await;
    assert_eq!(resp.status().as_u16(), 201, "replace drop A must succeed");
    let (a_id, a_deleted): (i64, bool) = sqlx::query_as(
        "SELECT id, deleted_at IS NOT NULL FROM isahl_auth.ngac_user_rr_attribute \
         WHERE fk_user = $1 AND fk_user_attribute = $2",
    )
    .bind(user_a)
    .bind(group_id)
    .fetch_one(&pool)
    .await
    .expect("row a after drop");
    assert_eq!(a_id, id_a, "dropped member row kept for soft delete");
    assert!(a_deleted, "dropped member must be soft-deleted");

    // 清理
    sqlx::query("DELETE FROM isahl_auth.ngac_user_rr_attribute WHERE fk_user_attribute = $1")
        .bind(group_id)
        .execute(&pool)
        .await
        .ok();
    sqlx::query("DELETE FROM isahl_auth.ngac_user_attribute WHERE id = $1")
        .bind(group_id)
        .execute(&pool)
        .await
        .ok();
    delete_user(&pool, user_a).await;
    delete_user(&pool, user_b).await;
}

#[tokio::test]
async fn scim_groups_patch_lifecycle() {
    let pool = setup_pool().await;
    common::setup_schema(&pool).await.ok();

    std::env::set_var("SCIM_BEARER_TOKEN", "gaps-test-scim-token");

    let app = test::init_service(
        App::new()
            .app_data(web::Data::new(pool.clone()))
            .service(web::scope("/scim/v2").configure(gateway_sso::scim::configure)),
    )
    .await;

    // 数据准备：default policy class + group + 2 users
    let pc_id: i64 = {
        let existing: Option<i64> = sqlx::query_scalar(
            "SELECT id FROM isahl_auth.ngac_policy_class WHERE o_name = 'default' LIMIT 1",
        )
        .fetch_optional(&pool)
        .await
        .unwrap();
        match existing {
            Some(id) => id,
            None => sqlx::query_scalar(
                "INSERT INTO isahl_auth.ngac_policy_class (o_name) VALUES ('default') RETURNING id",
            )
            .fetch_one(&pool)
            .await
            .expect("insert default policy class"),
        }
    };

    let user_a = create_test_user(&pool, "scim_a").await;
    let user_b = create_test_user(&pool, "scim_b").await;
    let group_id: i64 = sqlx::query_scalar(
        "INSERT INTO isahl_auth.ngac_user_attribute (o_name, fk_policy_class) VALUES ($1, $2) RETURNING id",
    )
    .bind(format!("gaps-group-{}", uuid::Uuid::new_v4().simple()))
    .bind(pc_id)
    .fetch_one(&pool)
    .await
    .expect("insert group");

    let auth_header = ("Authorization", "Bearer gaps-test-scim-token");
    let patch_uri = format!("/scim/v2/Groups/{}", group_id);

    // 1. add 成员 A + B
    let req = test::TestRequest::patch()
        .uri(&patch_uri)
        .insert_header(auth_header)
        .set_json(json!({
            "Operations": [{
                "op": "add",
                "path": "members",
                "value": [{"value": user_a.to_string()}, {"value": user_b.to_string()}]
            }]
        }))
        .to_request();
    let resp = test::call_service(&app, req).await;
    assert_eq!(resp.status().as_u16(), 200, "add members should succeed");
    let members = sqlx::query_scalar::<_, i64>(
        "SELECT COUNT(*) FROM isahl_auth.ngac_user_rr_attribute \
         WHERE fk_user_attribute = $1 AND deleted_at IS NULL",
    )
    .bind(group_id)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(members, 2, "both members added");

    // 2. remove 成员 A
    let req = test::TestRequest::patch()
        .uri(&patch_uri)
        .insert_header(auth_header)
        .set_json(json!({
            "Operations": [{
                "op": "remove",
                "path": "members",
                "value": [{"value": user_a.to_string()}]
            }]
        }))
        .to_request();
    let resp = test::call_service(&app, req).await;
    assert_eq!(resp.status().as_u16(), 200, "remove member should succeed");
    let a_kept: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM isahl_auth.ngac_user_rr_attribute \
         WHERE fk_user_attribute = $1 AND fk_user = $2 AND deleted_at IS NULL)",
    )
    .bind(group_id)
    .bind(user_a)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert!(!a_kept, "member A must be removed");

    // 3. replace 全量（仅 B）→ 清 A 重加 B 语义已覆盖；再 replace 为空集验证清空
    let req = test::TestRequest::patch()
        .uri(&patch_uri)
        .insert_header(auth_header)
        .set_json(json!({
            "Operations": [{"op": "replace", "path": "members", "value": []}]
        }))
        .to_request();
    let resp = test::call_service(&app, req).await;
    assert_eq!(
        resp.status().as_u16(),
        200,
        "replace members should succeed"
    );
    let members = sqlx::query_scalar::<_, i64>(
        "SELECT COUNT(*) FROM isahl_auth.ngac_user_rr_attribute \
         WHERE fk_user_attribute = $1 AND deleted_at IS NULL",
    )
    .bind(group_id)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(members, 0, "replace with empty must clear members");

    // 4. displayName replace
    let req = test::TestRequest::patch()
        .uri(&patch_uri)
        .insert_header(auth_header)
        .set_json(json!({
            "Operations": [{"op": "replace", "path": "displayName", "value": "renamed-gaps-group"}]
        }))
        .to_request();
    let resp = test::call_service(&app, req).await;
    assert_eq!(
        resp.status().as_u16(),
        200,
        "displayName replace should succeed"
    );
    let name: Option<String> =
        sqlx::query_scalar("SELECT o_name FROM isahl_auth.ngac_user_attribute WHERE id = $1")
            .bind(group_id)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(name.as_deref(), Some("renamed-gaps-group"));

    // 5. 未知 path → 400 且组数据不变
    let req = test::TestRequest::patch()
        .uri(&patch_uri)
        .insert_header(auth_header)
        .set_json(json!({
            "Operations": [{"op": "replace", "path": "nonexistent", "value": "x"}]
        }))
        .to_request();
    let resp = test::call_service(&app, req).await;
    assert_eq!(resp.status().as_u16(), 400, "unknown path must be rejected");

    // 6. 非法 member 引用 → 400（组数据不变）
    let req = test::TestRequest::patch()
        .uri(&patch_uri)
        .insert_header(auth_header)
        .set_json(json!({
            "Operations": [{"op": "add", "path": "members", "value": [{"value": "999999999999"}]}]
        }))
        .to_request();
    let resp = test::call_service(&app, req).await;
    assert_eq!(
        resp.status().as_u16(),
        400,
        "invalid member must be rejected"
    );
    let members = sqlx::query_scalar::<_, i64>(
        "SELECT COUNT(*) FROM isahl_auth.ngac_user_rr_attribute \
         WHERE fk_user_attribute = $1 AND deleted_at IS NULL",
    )
    .bind(group_id)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(members, 0, "failed patch must not mutate group");

    // 7. 无 token → 401
    let req = test::TestRequest::patch()
        .uri(&patch_uri)
        .set_json(json!({"Operations": [{"op": "add", "path": "members", "value": []}]}))
        .to_request();
    let resp = test::call_service(&app, req).await;
    assert_eq!(
        resp.status().as_u16(),
        401,
        "missing bearer must be rejected"
    );

    // 清理
    sqlx::query("DELETE FROM isahl_auth.ngac_user_rr_attribute WHERE fk_user_attribute = $1")
        .bind(group_id)
        .execute(&pool)
        .await
        .ok();
    sqlx::query("DELETE FROM isahl_auth.ngac_user_attribute WHERE id = $1")
        .bind(group_id)
        .execute(&pool)
        .await
        .ok();
    delete_user(&pool, user_a).await;
    delete_user(&pool, user_b).await;
}
