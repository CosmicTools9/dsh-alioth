//! REQ-61 闭环证据：自注册账号的激活生命周期。
//!
//! 判据（逐条可执行）：
//! 1. 新自注册账号激活前不能登录、不能访问业务——`POST /auth/register` 落库
//!    `status='pending_approval'`；`POST /auth/login`（凭据正确）403 `APPROVAL_PENDING`；
//!    PDP 对业务资源（`warehouse:<id>`）决策 permitted=false。
//! 2. 管理员激活并指派角色与仓库——admin 面 `POST /api/admin/users/{id}/enable` 置
//!    `status='active'`；角色 = NGAC 用户属性指派（`policy_write::assign_user_attribute`，
//!    admin HTTP 端点同源写服务层，落 `user_assignment` 审计行）；
//!    仓库 = 业务资源 OA 授权（`policy_write::grant_resource_rights` 对
//!    `resource_type='warehouse'` 的资源授 read，落 `association` 审计行）。
//! 3. 激活后登录与业务访问成功——`POST /auth/login` 200 签发令牌；
//!    PDP 对 `warehouse:<id>` read 决策 permitted=true。

mod common;

use ::common::ngac_grants::{ensure_resource_oa, ResourceOaSpec};
use actix_web::HttpMessage;
use actix_web::{test, web, App};
use async_trait::async_trait;
use gateway_sso::auth::jwt::{configure_token_validation, encode_access_token, Claims};
use gateway_sso::auth::AuthState;
use gateway_sso::ngac::policy_write::{self, Actor};
use serde_json::json;
use sqlx::PgPool;

const WAREHOUSE_ID: i64 = 4_261_001;

struct MockEmailService;
#[async_trait]
impl ::common::EmailService for MockEmailService {
    async fn send(&self, _to: &str, _subject: &str, _body: &str) -> ::common::Result<()> {
        Ok(())
    }
    async fn send_html(&self, _to: &str, _subject: &str, _html: &str) -> ::common::Result<()> {
        Ok(())
    }
}

struct MockSmsService;
#[async_trait]
impl ::common::SmsService for MockSmsService {
    async fn send(
        &self,
        _phone: &str,
        _template_code: &str,
        _params: &str,
    ) -> ::common::Result<()> {
        Ok(())
    }
}

async fn connect() -> PgPool {
    ::common::testing::connect_test_db().await
}

async fn auth_face_app<'a>(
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
            .app_data(web::Data::new(
                Box::new(MockEmailService) as Box<dyn ::common::EmailService>
            ))
            .app_data(web::Data::new(
                Box::new(MockSmsService) as Box<dyn ::common::SmsService>
            ))
            .service(web::scope("/auth").configure(gateway_sso::auth::login::configure)),
    )
    .await
}

/// 自注册（内部通道），返回 user_id。
async fn self_register(
    app: &impl actix_web::dev::Service<
        actix_http::Request,
        Response = actix_web::dev::ServiceResponse,
        Error = actix_web::Error,
    >,
    username: &str,
    password: &str,
) -> i64 {
    let resp = test::call_service(
        app,
        test::TestRequest::post()
            .uri("/auth/register")
            .set_json(json!({"username": username, "password": password}))
            .to_request(),
    )
    .await;
    assert!(
        resp.status().is_success(),
        "自注册应成功，got {:?}",
        resp.status()
    );
    let body: serde_json::Value = test::read_body_json(resp).await;
    body["user_id"]
        .as_str()
        .expect("user_id")
        .parse()
        .expect("user_id parse")
}

async fn try_login(
    app: &impl actix_web::dev::Service<
        actix_http::Request,
        Response = actix_web::dev::ServiceResponse,
        Error = actix_web::Error,
    >,
    identifier: &str,
    password: &str,
) -> (u16, serde_json::Value) {
    let resp = test::call_service(
        app,
        test::TestRequest::post()
            .uri("/auth/login")
            .set_json(json!({"identifier": identifier, "password": password}))
            .to_request(),
    )
    .await;
    let status = resp.status().as_u16();
    (status, test::read_body_json(resp).await)
}

/// PDP 决策（`/pdp/check`，Bearer 主体 + Claims 注入，enforce_decision_subject 同形）。
async fn business_permitted(pool: &PgPool, ast: &AuthState, user_id: i64) -> bool {
    configure_token_validation(
        "http://localhost:9002".to_string(),
        "http://localhost:9002".to_string(),
    );
    let app = test::init_service(
        App::new()
            .app_data(web::Data::new(pool.clone()))
            .configure(gateway_sso::ngac::pdp::configure_routes),
    )
    .await;
    let claims = Claims::new(&user_id.to_string(), "", false);
    let token = encode_access_token(&claims, &ast.jwt_private_key).expect("mint token");
    let req = test::TestRequest::post()
        .uri("/pdp/check")
        .insert_header(("Authorization", format!("Bearer {}", token)))
        .set_json(json!({
            "user_id": user_id,
            "resource": format!("warehouse:{WAREHOUSE_ID}"),
            "action": "read"
        }))
        .to_request();
    req.extensions_mut().insert(claims);
    let resp = test::call_service(&app, req).await;
    assert_eq!(resp.status().as_u16(), 200);
    let body: serde_json::Value = test::read_body_json(resp).await;
    body["permitted"].as_bool().expect("permitted bool")
}

/// admin 夹具：admin 用户 + default 策略类下 admin UA 指派（ngac_graph_snapshot_test 同款；
/// 必须按策略类过滤，跨类同名 UA 会让 require_admin 判定非确定性失败）。
async fn seed_admin(pool: &PgPool, username: &str) -> i64 {
    sqlx::query_scalar(
        "INSERT INTO isahl_auth.auth_users (id, username, status, is_active, created_at, updated_at) \
         VALUES (isahl.gen_next_zuid(), $1, 'active', true, NOW(), NOW()) \
         ON CONFLICT (username) DO UPDATE SET updated_at = NOW() RETURNING id",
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

/// 业务角色 UA（唯一名，隔离测试残留）。
async fn seed_role_ua(pool: &PgPool, ua_name: &str) -> i64 {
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
    sqlx::query_scalar(
        "INSERT INTO isahl_auth.ngac_user_attribute (o_name, fk_policy_class, created_at, updated_at) \
         VALUES ($1, $2, NOW(), NOW()) \
         ON CONFLICT (o_name, fk_policy_class) WHERE (deleted_at IS NULL) DO UPDATE SET updated_at = NOW() \
         RETURNING id",
    )
    .bind(ua_name)
    .bind(pc)
    .fetch_one(pool)
    .await
    .expect("seed role UA")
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

/// 判据 1：新自注册账号激活前不能登录、不能访问业务。
#[tokio::test]
async fn req61_pending_registration_cannot_login_or_access_business() {
    let pool = connect().await;
    common::ensure_auth_users(&pool)
        .await
        .expect("ensure auth_users");
    gateway_sso::ngac::ensure::ensure_ngac_extension_tables(&pool).await;
    let ast = common::test_auth_state();

    let username = format!("req61_pending_{}", uuid::Uuid::new_v4().simple());
    let password = "Req61-Pending!Pass";
    let app = auth_face_app(&pool, &ast).await;

    // 自注册成功 → 落库 pending_approval（未激活）
    let user_id = self_register(&app, &username, password).await;
    let status: String =
        sqlx::query_scalar("SELECT status::text FROM isahl_auth.auth_users WHERE id = $1")
            .bind(user_id)
            .fetch_one(&pool)
            .await
            .expect("user row");
    assert_eq!(status, "pending_approval", "新注册账号必须处于待激活态");

    // 凭据正确仍不能登录：403 APPROVAL_PENDING（激活前登录阻断）
    let (code, body) = try_login(&app, &username, password).await;
    assert_eq!(code, 403, "激活前登录必须被拒绝（got {code}）");
    assert_eq!(
        body["error"],
        json!("APPROVAL_PENDING"),
        "阻断语义应为 APPROVAL_PENDING（got {body}）"
    );

    // 业务访问：PDP 对仓库资源决策拒绝（无业务授权）
    assert!(
        !business_permitted(&pool, &ast, user_id).await,
        "激活前不得拥有业务资源访问权"
    );

    cleanup_user(&pool, user_id).await;
}

/// 判据 2 + 3：管理员激活（状态置 active）+ 指派角色与仓库 → 登录与业务访问成功。
#[tokio::test]
async fn req61_admin_activation_assigns_role_and_warehouse_then_login_and_access_succeed() {
    let pool = connect().await;
    common::ensure_auth_users(&pool)
        .await
        .expect("ensure auth_users");
    gateway_sso::ngac::ensure::ensure_ngac_extension_tables(&pool).await;
    let ast = common::test_auth_state();

    // 自注册待激活账号
    let username = format!("req61_activate_{}", uuid::Uuid::new_v4().simple());
    let password = "Req61-Activate!Pass";
    let auth_app = auth_face_app(&pool, &ast).await;
    let user_id = self_register(&auth_app, &username, password).await;

    // admin 夹具 + admin 应用面
    let admin_name = format!("req61_admin_{}", uuid::Uuid::new_v4().simple());
    let admin_id = seed_admin(&pool, &admin_name).await;
    ensure_admin_binding(&pool, admin_id).await;
    configure_token_validation(
        "http://localhost:9002".to_string(),
        "http://localhost:9002".to_string(),
    );
    let admin_token = encode_access_token(
        &Claims::new(&admin_id.to_string(), "", false),
        &ast.jwt_private_key,
    )
    .expect("mint admin token");
    let admin_app = test::init_service(
        App::new()
            .app_data(web::Data::new(pool.clone()))
            .app_data(web::Data::new(ast.clone()))
            .configure(gateway_sso::admin::configure),
    )
    .await;

    // 激活：POST /api/admin/users/{id}/enable（admin 面，Bearer admin）
    let resp = test::call_service(
        &admin_app,
        test::TestRequest::post()
            .uri(&format!("/api/admin/users/{user_id}/enable"))
            .insert_header(("Authorization", format!("Bearer {}", admin_token)))
            .to_request(),
    )
    .await;
    assert_eq!(resp.status().as_u16(), 200, "管理员激活应成功");
    let status: String =
        sqlx::query_scalar("SELECT status::text FROM isahl_auth.auth_users WHERE id = $1")
            .bind(user_id)
            .fetch_one(&pool)
            .await
            .expect("user row");
    assert_eq!(status, "active", "激活后账号状态必须为 active");

    // 指派角色：NGAC 用户属性指派（admin HTTP 写端点同源写服务层）
    let actor = Actor::internal(admin_id);
    let role_ua_name = format!("zz-req61-role-{}", uuid::Uuid::new_v4().simple());
    let role_ua_id = seed_role_ua(&pool, &role_ua_name).await;
    let assigned = policy_write::assign_user_attribute(&pool, &actor, user_id, role_ua_id)
        .await
        .expect("assign_user_attribute");
    assert!(assigned, "角色（UA）指派应报告成功");
    let binding: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM isahl_auth.ngac_user_rr_attribute \
         WHERE fk_user = $1 AND fk_user_attribute = $2 AND deleted_at IS NULL",
    )
    .bind(user_id)
    .bind(role_ua_id)
    .fetch_one(&pool)
    .await
    .expect("binding count");
    assert_eq!(binding, 1, "角色指派必须落 ngac_user_rr_attribute");
    let role_audit: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM isahl_auth.ngac_policy_audit_log \
         WHERE entity_type = 'user_assignment' \
           AND new_values->>'fk_user' = $1 \
           AND new_values->>'fk_user_attribute' = $2",
    )
    .bind(user_id.to_string())
    .bind(role_ua_id.to_string())
    .fetch_one(&pool)
    .await
    .expect("role audit count");
    assert_eq!(role_audit, 1, "角色指派必须留 user_assignment 审计行");

    // 指派仓库：对 warehouse 资源授 read（图级授权，OA 按资源解析）
    ensure_resource_oa(
        &pool,
        &ResourceOaSpec {
            o_name: format!("req61-warehouse-{WAREHOUSE_ID}"),
            resource_type: "warehouse",
            resource_id: WAREHOUSE_ID,
            resource_identifier: Some("REQ61-WAREHOUSE"),
            created_by: Some(admin_id),
            policy_class_name: Some("default"),
        },
    )
    .await
    .expect("ensure warehouse OA");
    let granted = policy_write::grant_resource_rights(
        &pool,
        &actor,
        "warehouse",
        WAREHOUSE_ID,
        &role_ua_name,
        &["read".to_string()],
    )
    .await
    .expect("grant_resource_rights");
    assert!(granted > 0, "仓库授权应产生实际变更（rows={granted}）");
    let assoc_count: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM isahl_auth.ngac_association a \
         JOIN isahl_auth.ngac_object_attribute o ON o.id = a.fk_object_attribute \
         WHERE o.resource_type = 'warehouse' AND o.fk_resource = $1 \
           AND a.fk_user_attribute = $2 AND a.deleted_at IS NULL",
    )
    .bind(WAREHOUSE_ID)
    .bind(role_ua_id)
    .fetch_one(&pool)
    .await
    .expect("warehouse assoc count");
    assert_eq!(assoc_count, 1, "仓库授权必须落 UA→OA 关联");
    let wh_audit: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM isahl_auth.ngac_policy_audit_log \
         WHERE entity_type = 'association' \
           AND new_values->>'fk_object_attribute' IN \
             (SELECT id::text FROM isahl_auth.ngac_object_attribute \
              WHERE resource_type = 'warehouse' AND fk_resource = $1) \
           AND new_values->>'fk_user_attribute' = $2",
    )
    .bind(WAREHOUSE_ID)
    .bind(role_ua_id.to_string())
    .fetch_one(&pool)
    .await
    .expect("warehouse audit count");
    assert_eq!(wh_audit, 1, "仓库授权必须留 association 审计行");

    // 激活 + 授权后：登录成功
    let (code, body) = try_login(&auth_app, &username, password).await;
    assert_eq!(code, 200, "激活后登录必须成功（got {code}）");
    assert!(
        body["access_token"].is_string(),
        "登录必须签发 access_token"
    );

    // 业务访问成功：PDP 对仓库资源 read 决策 Permit
    assert!(
        business_permitted(&pool, &ast, user_id).await,
        "激活并授权后必须可访问仓库业务资源"
    );

    // 清理：授权关联/OA/角色 UA/用户（审计行 append-only 保留）
    let _ = sqlx::query("DELETE FROM isahl_auth.ngac_association WHERE fk_user_attribute = $1")
        .bind(role_ua_id)
        .execute(&pool)
        .await;
    let _ = sqlx::query(
        "DELETE FROM isahl_auth.ngac_object_attribute WHERE resource_type = 'warehouse' AND fk_resource = $1",
    )
    .bind(WAREHOUSE_ID)
    .execute(&pool)
    .await;
    let _ =
        sqlx::query("DELETE FROM isahl_auth.ngac_user_rr_attribute WHERE fk_user_attribute = $1")
            .bind(role_ua_id)
            .execute(&pool)
            .await;
    let _ = sqlx::query("DELETE FROM isahl_auth.ngac_user_attribute WHERE id = $1")
        .bind(role_ua_id)
        .execute(&pool)
        .await;
    cleanup_user(&pool, user_id).await;
    cleanup_user(&pool, admin_id).await;
}
