//! NGAC 策略变更审计 + 删除影响预览集成测试
//! （change `add-ngac-audit-trail-view` tasks 2.5）
//!
//! 覆盖：
//!   1. 审计行写入：association create → `ngac_policy_audit_log` 同事务落行
//!      （action/entity_type/entity_id/new_values/fk_user 断言）
//!   2. 无变更不留痕：重复 bind（ON CONFLICT DO NOTHING 命中）无新审计行
//!   3. audit-log 端点：entity_type 过滤 + 分页形状
//!   4. impact-preview：association 删除 → lost_allow；prohibition 删除 →
//!      lost_deny；无关联实体删除 → 空 affected
//!
//! 数据约定：`audx-` 前缀，测试前后双清理（含审计行），不残留。

mod common;

use ::common::testing::connect_test_db;
use actix_web::{test, web, App};
use gateway_sso::auth::jwt::{configure_token_validation, encode_access_token, Claims};
use gateway_sso::auth::AuthState;
use gateway_sso::ngac::pip::{Pip, PostgresPip};
use gateway_sso::ngac::policy_write::{self, Actor};
use serde_json::{json, Value};
use sqlx::PgPool;

type AuditRow = (String, String, Option<i64>, Option<Value>, Option<Value>);

struct Seed {
    admin_user: i64,
    audx_user: i64,
    operator_ua: i64,
    oa: i64,
    pc: i64,
    read_ar: i64,
    delete_ar: i64,
    email: String,
}

/// IdResponse.id 为 i64 原始序列化（无 serde_zuid），兼容 number/string 两种形态
fn id_of(body: &Value) -> i64 {
    body["id"]
        .as_i64()
        .or_else(|| body["id"].as_str()?.parse::<i64>().ok())
        .expect("id as i64 or string")
}

/// 文件内串行化：4 个测试共享 `audx-` 前缀数据与同一测试库，
/// cleanup 会互删——持锁保证 seed→断言→cleanup 原子完成。
static SERIAL: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

fn test_auth_state() -> AuthState {
    common::test_auth_state()
}

async fn ensure_user(pool: &PgPool, email: &str) -> i64 {
    let username = email.split('@').next().unwrap_or("audx").replace('-', "_");
    sqlx::query(
        r#"INSERT INTO isahl_auth.auth_users (id, username, status, is_active, created_at, updated_at)
           VALUES (isahl.gen_next_zuid(), $1, 'active', true, NOW(), NOW())
           ON CONFLICT (username) DO NOTHING"#,
    )
    .bind(&username)
    .execute(pool)
    .await
    .ok();
    let user_id: i64 =
        sqlx::query_scalar("SELECT id FROM isahl_auth.auth_users WHERE username=$1 LIMIT 1")
            .bind(&username)
            .fetch_one(pool)
            .await
            .expect("test user");
    sqlx::query(
        "INSERT INTO isahl_auth.auth_user_emails (fk_user, email, is_primary, created_at, updated_at) \
         VALUES ($1, $2, TRUE, NOW(), NOW()) ON CONFLICT DO NOTHING",
    )
    .bind(user_id)
    .bind(email)
    .execute(pool)
    .await
    .ok();
    user_id
}

/// 清理 audx-* 测试数据（含审计行——entity_id 引用测试实体或 actor 为测试用户）。
async fn cleanup(pool: &PgPool) {
    ::common::testing::cleanup_exec!(pool, "DELETE FROM isahl_auth.ngac_policy_audit_log \
     WHERE fk_user IN (SELECT fk_user FROM isahl_auth.auth_user_emails WHERE email LIKE 'audx-%@test.local') \
        OR new_values::text LIKE '%audx-%' OR old_values::text LIKE '%audx-%'")
    .ok();
    ::common::testing::cleanup_exec!(pool, "DELETE FROM isahl_auth.ngac_user_rr_attribute \
     WHERE fk_user IN (SELECT fk_user FROM isahl_auth.auth_user_emails WHERE email LIKE 'audx-%@test.local')")
    .ok();
    // 邮箱行（唯一存储）先行；主行按 username（由同一 email 派生，1:1 句柄）删——入边 FK 不阻断
    ::common::testing::cleanup_exec!(
        pool,
        "DELETE FROM isahl_auth.auth_user_emails WHERE email LIKE 'audx-%@test.local'"
    )
    .ok();
    ::common::testing::cleanup_exec!(
        pool,
        "DELETE FROM isahl_auth.auth_users WHERE username LIKE 'audx\\_%'"
    )
    .ok();
    ::common::testing::cleanup_exec!(pool, "DELETE FROM isahl_auth.ngac_prohibition \
     WHERE fk_user_attribute IN (SELECT id FROM isahl_auth.ngac_user_attribute WHERE o_name LIKE 'audx-%')")
    .ok();
    ::common::testing::cleanup_exec!(pool, "DELETE FROM isahl_auth.ngac_association \
     WHERE fk_user_attribute IN (SELECT id FROM isahl_auth.ngac_user_attribute WHERE o_name LIKE 'audx-%')")
    .ok();
    ::common::testing::cleanup_exec!(
        pool,
        "DELETE FROM isahl_auth.ngac_object_attribute WHERE resource_type = 'audxmod'"
    )
    .ok();
    ::common::testing::cleanup_exec!(
        pool,
        "DELETE FROM isahl_auth.ngac_user_attribute WHERE o_name LIKE 'audx-%'"
    )
    .ok();
}

/// seed：admin 用户（真实 admin UA）+ audx-operator UA + audx-user 绑定 +
/// 集合级 OA（audxmod:0）。association/prohibition 由各测试按需经 API 创建
/// （顺带覆盖审计写入路径）。
async fn seed(pool: &PgPool) -> Seed {
    sqlx::query(
        r#"INSERT INTO isahl_auth.ngac_policy_class (o_name) VALUES ('default')
           ON CONFLICT DO NOTHING"#,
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

    let email = "audx-admin@test.local".to_string();
    let admin_user = ensure_user(pool, &email).await;
    let audx_user = ensure_user(pool, "audx-user@test.local").await;

    sqlx::query(
        r#"INSERT INTO isahl_auth.ngac_user_attribute (o_name, fk_policy_class, created_at, updated_at)
           VALUES ('admin', $1, NOW(), NOW())
           ON CONFLICT (o_name, fk_policy_class) WHERE (deleted_at IS NULL) DO NOTHING"#,
    )
    .bind(pc)
    .execute(pool)
    .await
    .ok();
    let admin_ua: i64 = sqlx::query_scalar(
        // 必须按策略类过滤：`o_name='admin'` 在每个策略类下各有一行；无过滤器时 LIMIT 1 可能取到
        // 他测试残留的、他类 admin UA ⇒ 绑定到错类 UA 使 require_admin 的 NGAC 判定 Deny（非确定性 403）。
        "SELECT id FROM isahl_auth.ngac_user_attribute \
         WHERE o_name='admin' AND fk_policy_class = $1 AND deleted_at IS NULL LIMIT 1",
    )
    .bind(pc)
    .fetch_one(pool)
    .await
    .expect("admin UA");
    sqlx::query(
        r#"INSERT INTO isahl_auth.ngac_user_rr_attribute (fk_user, fk_user_attribute, created_at, updated_at)
           VALUES ($1, $2, NOW(), NOW()) ON CONFLICT DO NOTHING"#,
    )
    .bind(admin_user)
    .bind(admin_ua)
    .execute(pool)
    .await
    .ok();

    sqlx::query(
        r#"INSERT INTO isahl_auth.ngac_user_attribute (o_name, fk_policy_class, created_at, updated_at)
           VALUES ('audx-operator', $1, NOW(), NOW()) ON CONFLICT DO NOTHING"#,
    )
    .bind(pc)
    .execute(pool)
    .await
    .ok();
    let operator_ua: i64 = sqlx::query_scalar(
        "SELECT id FROM isahl_auth.ngac_user_attribute WHERE o_name='audx-operator' AND deleted_at IS NULL LIMIT 1",
    )
    .fetch_one(pool)
    .await
    .expect("audx-operator UA");
    sqlx::query(
        r#"INSERT INTO isahl_auth.ngac_user_rr_attribute (fk_user, fk_user_attribute, created_at, updated_at)
           VALUES ($1, $2, NOW(), NOW()) ON CONFLICT DO NOTHING"#,
    )
    .bind(audx_user)
    .bind(operator_ua)
    .execute(pool)
    .await
    .ok();

    sqlx::query(
        r#"INSERT INTO isahl_auth.ngac_object_attribute (o_name, fk_policy_class, resource_type, fk_resource, created_at, updated_at)
           VALUES ('audx-modules', $1, 'audxmod', 0, NOW(), NOW())
           ON CONFLICT (resource_type, fk_resource) DO UPDATE SET deleted_at = NULL"#,
    )
    .bind(pc)
    .execute(pool)
    .await
    .ok();
    let oa: i64 = sqlx::query_scalar(
        "SELECT id FROM isahl_auth.ngac_object_attribute WHERE resource_type='audxmod' AND fk_resource=0 LIMIT 1",
    )
    .fetch_one(pool)
    .await
    .expect("audx OA");

    let read_ar: i64 = sqlx::query_scalar(
        "SELECT id FROM isahl_auth.ngac_access_right WHERE o_name='read' LIMIT 1",
    )
    .fetch_one(pool)
    .await
    .expect("read AR");
    let delete_ar: i64 = sqlx::query_scalar(
        "SELECT id FROM isahl_auth.ngac_access_right WHERE o_name='delete' LIMIT 1",
    )
    .fetch_one(pool)
    .await
    .expect("delete AR");

    Seed {
        admin_user,
        audx_user,
        operator_ua,
        oa,
        pc,
        read_ar,
        delete_ar,
        email,
    }
}

async fn admin_token(_pool: &PgPool, admin: i64, email: &str) -> String {
    let state = test_auth_state();
    configure_token_validation(
        "http://localhost:9002".to_string(),
        "http://localhost:9002".to_string(),
    );
    encode_access_token(
        &Claims::new(&admin.to_string(), email, false),
        &state.jwt_private_key,
    )
    .expect("encode token")
}

/// 构造 association 创建请求体（各测试内联 call_service，规避 actix_http
/// 未作为测试 crate 直接依赖导致的 Service 泛型签名问题）。
fn create_assoc_body(s: &Seed) -> Value {
    json!({
        "o_name": "audx-assoc",
        "fk_user_attribute": s.operator_ua.to_string(),
        "fk_object_attribute": s.oa.to_string(),
        "ak_access_rights": [s.read_ar.to_string()],
        "fk_policy_class": s.pc.to_string(),
    })
}

#[tokio::test]
async fn audit_row_written_on_association_create() {
    let pool = connect_test_db().await;
    common::setup_schema(&pool).await.expect("setup schema");
    let _serial = SERIAL.lock().await;
    cleanup(&pool).await;
    let s = seed(&pool).await;
    let app = test::init_service(
        App::new()
            .app_data(web::Data::new(pool.clone()))
            .app_data(web::Data::new(test_auth_state()))
            .configure(gateway_sso::admin::configure),
    )
    .await;
    let token = admin_token(&pool, s.admin_user, &s.email).await;

    let assoc_id = {
        let resp = test::call_service(
            &app,
            test::TestRequest::post()
                .uri("/api/admin/ngac/associations")
                .insert_header(("Authorization", format!("Bearer {}", token)))
                .set_json(create_assoc_body(&s))
                .to_request(),
        )
        .await;
        assert!(
            resp.status().is_success(),
            "create association: {}",
            resp.status()
        );
        let body: Value = test::read_body_json(resp).await;
        id_of(&body)
    };

    // 审计行同事务落库
    let row: Option<(String, String, i64, Option<i64>, serde_json::Value)> = sqlx::query_as(
        "SELECT action, entity_type, entity_id, fk_user, new_values \
         FROM isahl_auth.ngac_policy_audit_log WHERE entity_type='association' AND entity_id=$1",
    )
    .bind(assoc_id)
    .fetch_optional(&pool)
    .await
    .expect("audit query");
    let (action, entity_type, entity_id, fk_user, new_values) =
        row.expect("audit row for created association");
    assert_eq!(action, "insert");
    assert_eq!(entity_type, "association");
    assert_eq!(entity_id, assoc_id);
    assert_eq!(fk_user, Some(s.admin_user), "actor = operating admin");
    assert_eq!(
        new_values["fk_user_attribute"]
            .as_i64()
            .map(|v| v.to_string()),
        Some(s.operator_ua.to_string()),
        "new_values mirrors row"
    );

    cleanup(&pool).await;
}

#[tokio::test]
async fn audit_noop_bind_leaves_no_row() {
    let pool = connect_test_db().await;
    common::setup_schema(&pool).await.expect("setup schema");
    let _serial = SERIAL.lock().await;
    cleanup(&pool).await;
    let s = seed(&pool).await;
    let app = test::init_service(
        App::new()
            .app_data(web::Data::new(pool.clone()))
            .app_data(web::Data::new(test_auth_state()))
            .configure(gateway_sso::admin::configure),
    )
    .await;
    let token = admin_token(&pool, s.admin_user, &s.email).await;

    // 先解绑（seed 直插未留痕），再经 API 绑两次
    sqlx::query(
        "DELETE FROM isahl_auth.ngac_user_rr_attribute WHERE fk_user=$1 AND fk_user_attribute=$2",
    )
    .bind(s.audx_user)
    .bind(s.operator_ua)
    .execute(&pool)
    .await
    .ok();

    let do_bind = |token: &str| {
        test::TestRequest::post()
            .uri(&format!("/api/admin/users/{}/attributes/bind", s.audx_user))
            .insert_header(("Authorization", format!("Bearer {}", token)))
            .set_json(json!({"fk_user_attribute": s.operator_ua.to_string()}))
            .to_request()
    };

    let resp = test::call_service(&app, do_bind(&token)).await;
    assert!(resp.status().is_success(), "first bind: {}", resp.status());
    let count: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM isahl_auth.ngac_policy_audit_log \
         WHERE entity_type='user_assignment' AND fk_user=$1",
    )
    .bind(s.admin_user)
    .fetch_one(&pool)
    .await
    .expect("count");
    assert_eq!(count, 1, "first bind writes audit row");

    let resp = test::call_service(&app, do_bind(&token)).await;
    assert!(resp.status().is_success(), "second bind: {}", resp.status());
    let count: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM isahl_auth.ngac_policy_audit_log \
         WHERE entity_type='user_assignment' AND fk_user=$1",
    )
    .bind(s.admin_user)
    .fetch_one(&pool)
    .await
    .expect("count");
    assert_eq!(count, 1, "ON CONFLICT no-op must not write audit row");

    cleanup(&pool).await;
}

#[tokio::test]
async fn audit_rebind_after_unbind_restores_active_row_and_writes_update_audit() {
    let pool = connect_test_db().await;
    common::setup_schema(&pool).await.expect("setup schema");
    let _serial = SERIAL.lock().await;
    cleanup(&pool).await;
    let s = seed(&pool).await;
    let app = test::init_service(
        App::new()
            .app_data(web::Data::new(pool.clone()))
            .app_data(web::Data::new(test_auth_state()))
            .configure(gateway_sso::admin::configure),
    )
    .await;
    let token = admin_token(&pool, s.admin_user, &s.email).await;

    // seed 直插绑定行，先物理清掉以从干净态走 bind
    sqlx::query(
        "DELETE FROM isahl_auth.ngac_user_rr_attribute WHERE fk_user=$1 AND fk_user_attribute=$2",
    )
    .bind(s.audx_user)
    .bind(s.operator_ua)
    .execute(&pool)
    .await
    .ok();

    let bind_request = || {
        test::TestRequest::post()
            .uri(&format!("/api/admin/users/{}/attributes/bind", s.audx_user))
            .insert_header(("Authorization", format!("Bearer {}", token)))
            .set_json(json!({"fk_user_attribute": s.operator_ua.to_string()}))
            .to_request()
    };

    // 1. 首次 bind：insert + insert 审计
    let resp = test::call_service(&app, bind_request()).await;
    assert!(resp.status().is_success(), "first bind: {}", resp.status());
    let body: Value = test::read_body_json(resp).await;
    assert_eq!(body["status"], "bound");

    let binding_id: i64 = sqlx::query_scalar(
        "SELECT id FROM isahl_auth.ngac_user_rr_attribute \
         WHERE fk_user=$1 AND fk_user_attribute=$2",
    )
    .bind(s.audx_user)
    .bind(s.operator_ua)
    .fetch_one(&pool)
    .await
    .expect("binding id");

    // 2. 经 DELETE 端点解绑：软删同一行
    let resp = test::call_service(
        &app,
        test::TestRequest::delete()
            .uri(&format!(
                "/api/admin/users/{}/attributes/{}",
                s.audx_user, s.operator_ua
            ))
            .insert_header(("Authorization", format!("Bearer {}", token)))
            .to_request(),
    )
    .await;
    assert!(resp.status().is_success(), "unbind: {}", resp.status());
    let body: Value = test::read_body_json(resp).await;
    assert_eq!(body["status"], "unbound");
    let (id_after_unbind, active_after_unbind): (i64, bool) = sqlx::query_as(
        "SELECT id, deleted_at IS NULL FROM isahl_auth.ngac_user_rr_attribute \
         WHERE fk_user=$1 AND fk_user_attribute=$2",
    )
    .bind(s.audx_user)
    .bind(s.operator_ua)
    .fetch_one(&pool)
    .await
    .expect("binding after unbind");
    assert_eq!(id_after_unbind, binding_id, "unbind soft-deletes same row");
    assert!(!active_after_unbind, "binding is soft-deleted after unbind");

    // 3. 软删后重新 bind：恢复同一 active 行，返回 bound（非 already_bound）
    let resp = test::call_service(&app, bind_request()).await;
    assert!(resp.status().is_success(), "rebind: {}", resp.status());
    let body: Value = test::read_body_json(resp).await;
    assert_eq!(
        body["status"], "bound",
        "soft-deleted rebind must restore active binding, not already_bound"
    );
    let (id_after_rebind, active_after_rebind, updated_by): (i64, bool, Option<i64>) =
        sqlx::query_as(
            "SELECT id, deleted_at IS NULL, updated_by_id \
             FROM isahl_auth.ngac_user_rr_attribute \
             WHERE fk_user=$1 AND fk_user_attribute=$2",
        )
        .bind(s.audx_user)
        .bind(s.operator_ua)
        .fetch_one(&pool)
        .await
        .expect("binding after rebind");
    assert_eq!(id_after_rebind, binding_id, "rebind restores same row");
    assert!(active_after_rebind, "rebind restores deleted_at = NULL");
    assert_eq!(
        updated_by,
        Some(s.admin_user),
        "rebind records operator in updated_by_id"
    );

    // 同事务 update 审计：old/new 双镜像
    let audit: Option<AuditRow> = sqlx::query_as(
        "SELECT action, entity_type, fk_user, old_values, new_values \
         FROM isahl_auth.ngac_policy_audit_log \
         WHERE entity_type='user_assignment' AND entity_id=$1 \
         ORDER BY id DESC LIMIT 1",
    )
    .bind(binding_id)
    .fetch_optional(&pool)
    .await
    .expect("rebind audit query");
    let (action, entity_type, fk_user, old_values, new_values) =
        audit.expect("rebind must write update audit row");
    assert_eq!(action, "update");
    assert_eq!(entity_type, "user_assignment");
    assert_eq!(fk_user, Some(s.admin_user));
    let old_values = old_values.expect("update audit old_values mirror");
    let new_values = new_values.expect("update audit new_values mirror");
    assert!(
        old_values
            .get("deleted_at")
            .map(|v| !v.is_null())
            .unwrap_or(false),
        "old_values keeps pre-restore soft-delete marker: {old_values}"
    );
    assert!(
        new_values
            .get("deleted_at")
            .map(|v| v.is_null())
            .unwrap_or(false),
        "new_values mirrors restored row with deleted_at NULL: {new_values}"
    );

    // 4. 已有有效绑定再 bind：already_bound + 零新审计
    let count_before: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM isahl_auth.ngac_policy_audit_log \
         WHERE entity_type='user_assignment' AND entity_id=$1",
    )
    .bind(binding_id)
    .fetch_one(&pool)
    .await
    .expect("count before noop");
    assert_eq!(count_before, 3, "insert + delete + update audit rows");

    let resp = test::call_service(&app, bind_request()).await;
    assert!(
        resp.status().is_success(),
        "duplicate bind: {}",
        resp.status()
    );
    let body: Value = test::read_body_json(resp).await;
    assert_eq!(body["status"], "already_bound");
    let count_after: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM isahl_auth.ngac_policy_audit_log \
         WHERE entity_type='user_assignment' AND entity_id=$1",
    )
    .bind(binding_id)
    .fetch_one(&pool)
    .await
    .expect("count after noop");
    assert_eq!(
        count_after, count_before,
        "active duplicate bind writes no audit row"
    );

    cleanup(&pool).await;
}

#[tokio::test]
async fn policy_write_assign_rebind_after_soft_delete_restores_and_audits() {
    let pool = connect_test_db().await;
    common::setup_schema(&pool).await.expect("setup schema");
    let _serial = SERIAL.lock().await;
    cleanup(&pool).await;
    let s = seed(&pool).await;
    let actor = Actor::internal(s.admin_user);

    sqlx::query(
        "DELETE FROM isahl_auth.ngac_user_rr_attribute WHERE fk_user=$1 AND fk_user_attribute=$2",
    )
    .bind(s.audx_user)
    .bind(s.operator_ua)
    .execute(&pool)
    .await
    .ok();

    assert!(
        policy_write::assign_user_attribute(&pool, &actor, s.audx_user, s.operator_ua)
            .await
            .expect("first assign"),
        "first assign inserts binding"
    );
    let binding_id: i64 = sqlx::query_scalar(
        "SELECT id FROM isahl_auth.ngac_user_rr_attribute \
         WHERE fk_user=$1 AND fk_user_attribute=$2",
    )
    .bind(s.audx_user)
    .bind(s.operator_ua)
    .fetch_one(&pool)
    .await
    .expect("binding id");

    assert!(
        policy_write::remove_user_attribute(&pool, &actor, s.audx_user, s.operator_ua)
            .await
            .expect("remove"),
        "remove soft-deletes binding"
    );
    let active_after_remove: bool = sqlx::query_scalar(
        "SELECT deleted_at IS NULL FROM isahl_auth.ngac_user_rr_attribute \
         WHERE fk_user=$1 AND fk_user_attribute=$2",
    )
    .bind(s.audx_user)
    .bind(s.operator_ua)
    .fetch_one(&pool)
    .await
    .expect("binding after remove");
    assert!(!active_after_remove);

    assert!(
        policy_write::assign_user_attribute(&pool, &actor, s.audx_user, s.operator_ua)
            .await
            .expect("rebind"),
        "soft-deleted rebind must report change (true)"
    );
    let (id, active, updated_by): (i64, bool, Option<i64>) = sqlx::query_as(
        "SELECT id, deleted_at IS NULL, updated_by_id \
         FROM isahl_auth.ngac_user_rr_attribute \
         WHERE fk_user=$1 AND fk_user_attribute=$2",
    )
    .bind(s.audx_user)
    .bind(s.operator_ua)
    .fetch_one(&pool)
    .await
    .expect("binding after rebind");
    assert_eq!(id, binding_id, "rebind restores same row");
    assert!(active, "rebind clears deleted_at");
    assert_eq!(updated_by, Some(s.admin_user));

    let audit: Option<(String, Option<Value>, Option<Value>)> = sqlx::query_as(
        "SELECT action, old_values, new_values FROM isahl_auth.ngac_policy_audit_log \
         WHERE entity_type='user_assignment' AND entity_id=$1 ORDER BY id DESC LIMIT 1",
    )
    .bind(binding_id)
    .fetch_optional(&pool)
    .await
    .expect("audit query");
    let (action, old_values, new_values) = audit.expect("update audit row");
    assert_eq!(action, "update");
    let old_values = old_values.expect("old_values");
    let new_values = new_values.expect("new_values");
    assert!(
        old_values
            .get("deleted_at")
            .map(|v| !v.is_null())
            .unwrap_or(false),
        "old_values keeps soft-delete marker"
    );
    assert!(
        new_values
            .get("deleted_at")
            .map(|v| v.is_null())
            .unwrap_or(false),
        "new_values mirrors restored row"
    );

    let count_before: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM isahl_auth.ngac_policy_audit_log \
         WHERE entity_type='user_assignment' AND entity_id=$1",
    )
    .bind(binding_id)
    .fetch_one(&pool)
    .await
    .expect("count before noop");
    assert_eq!(count_before, 3, "insert + delete + update audit rows");
    assert!(
        !policy_write::assign_user_attribute(&pool, &actor, s.audx_user, s.operator_ua)
            .await
            .expect("duplicate assign"),
        "active duplicate assign returns false"
    );
    let count_after: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM isahl_auth.ngac_policy_audit_log \
         WHERE entity_type='user_assignment' AND entity_id=$1",
    )
    .bind(binding_id)
    .fetch_one(&pool)
    .await
    .expect("count after noop");
    assert_eq!(
        count_after, count_before,
        "active duplicate assign writes no audit"
    );

    cleanup(&pool).await;
}

#[tokio::test]
async fn pip_set_user_attribute_rebind_restores_conditions_expires_at_and_audits() {
    let pool = connect_test_db().await;
    common::setup_schema(&pool).await.expect("setup schema");
    let _serial = SERIAL.lock().await;
    cleanup(&pool).await;
    let s = seed(&pool).await;

    // 复用 admin 路由做 DELETE unbind；pip 路由单独挂载（handler 自验 JWT，无需 PEP 中间件）
    let app = test::init_service(
        App::new()
            .app_data(web::Data::new(pool.clone()))
            .app_data(web::Data::new(test_auth_state()))
            .service(
                web::scope("/api/admin/ngac/pip")
                    .configure(gateway_sso::ngac::pip::configure_routes),
            )
            .configure(gateway_sso::admin::configure),
    )
    .await;
    let token = admin_token(&pool, s.admin_user, &s.email).await;

    sqlx::query(
        "DELETE FROM isahl_auth.ngac_user_rr_attribute WHERE fk_user=$1 AND fk_user_attribute=$2",
    )
    .bind(s.audx_user)
    .bind(s.operator_ua)
    .execute(&pool)
    .await
    .ok();

    let pip_uri = format!("/api/admin/ngac/pip/users/{}/attributes", s.audx_user);
    let bind = |conditions: Value, expires_at: &str| {
        test::TestRequest::post()
            .uri(&pip_uri)
            .insert_header(("Authorization", format!("Bearer {}", token)))
            .set_json(json!({
                "fk_user_attribute": s.operator_ua.to_string(),
                "conditions": conditions,
                "expires_at": expires_at,
            }))
            .to_request()
    };

    // 1. 首次 assign：201 + insert 审计
    let resp = test::call_service(
        &app,
        bind(
            json!({"not_before": "2026-01-01T00:00:00Z"}),
            "2030-01-01T00:00:00Z",
        ),
    )
    .await;
    assert_eq!(resp.status().as_u16(), 201, "first assign must be 201");
    let body: Value = test::read_body_json(resp).await;
    let binding_id = id_of(&body);

    let count_after_insert: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM isahl_auth.ngac_policy_audit_log \
         WHERE entity_type='user_assignment' AND entity_id=$1",
    )
    .bind(binding_id)
    .fetch_one(&pool)
    .await
    .expect("audit count");

    // 2. 经 DELETE 端点 unbind：软删同一行
    let resp = test::call_service(
        &app,
        test::TestRequest::delete()
            .uri(&format!(
                "/api/admin/users/{}/attributes/{}",
                s.audx_user, s.operator_ua
            ))
            .insert_header(("Authorization", format!("Bearer {}", token)))
            .to_request(),
    )
    .await;
    assert!(resp.status().is_success(), "unbind: {}", resp.status());

    // 3. 软删后再次 assign：恢复同一 active 行，conditions/expires_at 取新值 + update 双镜像审计
    let new_conditions = json!({"not_after": "2030-06-01T00:00:00Z"});
    let resp = test::call_service(&app, bind(new_conditions.clone(), "2031-01-01T00:00:00Z")).await;
    assert_eq!(resp.status().as_u16(), 201, "rebind must be 201");
    let body: Value = test::read_body_json(resp).await;
    assert_eq!(
        id_of(&body),
        binding_id,
        "rebind must restore the same active row id"
    );

    let row: (Option<String>, bool, Option<i64>, Value, bool) = sqlx::query_as(
        "SELECT deleted_at::text, deleted_at IS NULL, updated_by_id, conditions, \
                (expires_at = '2031-01-01T00:00:00Z'::timestamptz) \
         FROM isahl_auth.ngac_user_rr_attribute WHERE id = $1",
    )
    .bind(binding_id)
    .fetch_one(&pool)
    .await
    .expect("binding row after rebind");
    let (_deleted_at, active, updated_by, conditions, expires_matches) = row;
    assert!(active, "rebind restores deleted_at = NULL");
    assert_eq!(updated_by, Some(s.admin_user));
    assert_eq!(conditions, new_conditions, "rebind writes new conditions");
    assert!(
        expires_matches,
        "rebind writes new expires_at (2031-01-01T00:00:00Z)"
    );

    // 审计：最后一行是 update，old/new 双镜像
    let audit: Option<AuditRow> = sqlx::query_as(
        "SELECT action, entity_type, fk_user, old_values, new_values \
             FROM isahl_auth.ngac_policy_audit_log \
             WHERE entity_type='user_assignment' AND entity_id=$1 \
             ORDER BY id DESC LIMIT 1",
    )
    .bind(binding_id)
    .fetch_optional(&pool)
    .await
    .expect("rebind audit query");
    let (action, entity_type, fk_user, old_values, new_values) =
        audit.expect("rebind must write update audit row");
    assert_eq!(action, "update");
    assert_eq!(entity_type, "user_assignment");
    assert_eq!(fk_user, Some(s.admin_user));
    let old_values = old_values.expect("old_values mirror");
    let new_values = new_values.expect("new_values mirror");
    assert!(
        old_values
            .get("deleted_at")
            .map(|v| !v.is_null())
            .unwrap_or(false),
        "old_values keeps pre-restore soft-delete marker: {old_values}"
    );
    assert!(
        new_values
            .get("deleted_at")
            .map(|v| v.is_null())
            .unwrap_or(false),
        "new_values mirrors restored row: {new_values}"
    );
    assert_eq!(
        new_values["conditions"], new_conditions,
        "new_values mirrors new conditions"
    );

    let count_after_rebind: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM isahl_auth.ngac_policy_audit_log \
         WHERE entity_type='user_assignment' AND entity_id=$1",
    )
    .bind(binding_id)
    .fetch_one(&pool)
    .await
    .expect("audit count");
    assert_eq!(
        count_after_rebind,
        count_after_insert + 2,
        "insert + delete(unbind) + update(rebind) audit rows"
    );

    // 4. active 重复 assign：幂等返回同一 id、业务行不变、无新审计
    let resp = test::call_service(
        &app,
        bind(
            json!({"not_before": "2027-01-01T00:00:00Z"}),
            "2032-01-01T00:00:00Z",
        ),
    )
    .await;
    assert_eq!(resp.status().as_u16(), 201, "duplicate assign must be 201");
    let body: Value = test::read_body_json(resp).await;
    assert_eq!(id_of(&body), binding_id, "duplicate assign returns same id");
    let (conditions, expires): (Value, bool) = sqlx::query_as(
        "SELECT conditions, (expires_at = '2031-01-01T00:00:00Z'::timestamptz) \
         FROM isahl_auth.ngac_user_rr_attribute WHERE id = $1",
    )
    .bind(binding_id)
    .fetch_one(&pool)
    .await
    .expect("row after duplicate assign");
    assert_eq!(
        conditions, new_conditions,
        "active duplicate assign must not rewrite conditions"
    );
    assert!(
        expires,
        "active duplicate assign must not rewrite expires_at"
    );
    let count_after_noop: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM isahl_auth.ngac_policy_audit_log \
         WHERE entity_type='user_assignment' AND entity_id=$1",
    )
    .bind(binding_id)
    .fetch_one(&pool)
    .await
    .expect("audit count after noop");
    assert_eq!(
        count_after_noop, count_after_rebind,
        "active duplicate assign writes no audit row"
    );

    cleanup(&pool).await;
}

#[tokio::test]
async fn postgres_pip_assign_and_remove_soft_delete_roundtrip() {
    let pool = connect_test_db().await;
    common::setup_schema(&pool).await.expect("setup schema");
    let _serial = SERIAL.lock().await;
    cleanup(&pool).await;
    let s = seed(&pool).await;
    let pip = PostgresPip::new(pool.clone());

    sqlx::query(
        "DELETE FROM isahl_auth.ngac_user_rr_attribute WHERE fk_user=$1 AND fk_user_attribute=$2",
    )
    .bind(s.audx_user)
    .bind(s.operator_ua)
    .execute(&pool)
    .await
    .ok();

    let cond_first = json!({"not_before": "2026-01-01T00:00:00Z"});
    let id_first = pip
        .assign_user_attribute(s.audx_user, s.operator_ua, Some(cond_first.clone()))
        .await
        .expect("first assign");

    // active 重复 assign：返回同一 id，不改写 conditions
    let id_dup = pip
        .assign_user_attribute(
            s.audx_user,
            s.operator_ua,
            Some(json!({"not_after": "2030-01-01T00:00:00Z"})),
        )
        .await
        .expect("duplicate assign");
    assert_eq!(id_dup, id_first, "active duplicate returns existing id");
    let conditions: Value = sqlx::query_scalar(
        "SELECT conditions FROM isahl_auth.ngac_user_rr_attribute WHERE id = $1",
    )
    .bind(id_first)
    .fetch_one(&pool)
    .await
    .expect("conditions");
    assert_eq!(
        conditions, cond_first,
        "active duplicate assign must not rewrite conditions"
    );

    // remove 为软删（行保留、deleted_at 置位）
    pip.remove_user_attribute(s.audx_user, s.operator_ua)
        .await
        .expect("remove");
    let (id_after_remove, active): (Option<i64>, bool) = sqlx::query_as(
        "SELECT (SELECT id FROM isahl_auth.ngac_user_rr_attribute \
                  WHERE fk_user=$1 AND fk_user_attribute=$2), \
                EXISTS(SELECT 1 FROM isahl_auth.ngac_user_rr_attribute \
                       WHERE fk_user=$1 AND fk_user_attribute=$2 AND deleted_at IS NOT NULL)",
    )
    .bind(s.audx_user)
    .bind(s.operator_ua)
    .fetch_one(&pool)
    .await
    .expect("row after remove");
    assert_eq!(
        id_after_remove,
        Some(id_first),
        "remove must soft-delete, not physically delete"
    );
    assert!(active, "removed row must stay with deleted_at set");

    // 软删后再次 assign：恢复同一行并写入新 conditions
    let cond_second = json!({"not_after": "2030-06-01T00:00:00Z"});
    let id_second = pip
        .assign_user_attribute(s.audx_user, s.operator_ua, Some(cond_second.clone()))
        .await
        .expect("rebind");
    assert_eq!(id_second, id_first, "rebind restores same row id");
    let (active, conditions): (bool, Value) = sqlx::query_as(
        "SELECT deleted_at IS NULL, conditions \
         FROM isahl_auth.ngac_user_rr_attribute WHERE id = $1",
    )
    .bind(id_first)
    .fetch_one(&pool)
    .await
    .expect("row after rebind");
    assert!(active, "rebind clears deleted_at");
    assert_eq!(conditions, cond_second, "rebind writes new conditions");

    cleanup(&pool).await;
}

#[tokio::test]
async fn audit_log_endpoint_filters_and_paginates() {
    let pool = connect_test_db().await;
    common::setup_schema(&pool).await.expect("setup schema");
    let _serial = SERIAL.lock().await;
    cleanup(&pool).await;
    let s = seed(&pool).await;
    let app = test::init_service(
        App::new()
            .app_data(web::Data::new(pool.clone()))
            .app_data(web::Data::new(test_auth_state()))
            .configure(gateway_sso::admin::configure),
    )
    .await;
    let token = admin_token(&pool, s.admin_user, &s.email).await;

    let assoc_id = {
        let resp = test::call_service(
            &app,
            test::TestRequest::post()
                .uri("/api/admin/ngac/associations")
                .insert_header(("Authorization", format!("Bearer {}", token)))
                .set_json(create_assoc_body(&s))
                .to_request(),
        )
        .await;
        assert!(
            resp.status().is_success(),
            "create association: {}",
            resp.status()
        );
        let body: Value = test::read_body_json(resp).await;
        id_of(&body)
    };

    // entity_type 过滤：association 行可见
    let resp = test::call_service(
        &app,
        test::TestRequest::get()
            .uri("/api/admin/ngac/audit-log?entity_type=association&limit=10&offset=0")
            .insert_header(("Authorization", format!("Bearer {}", token)))
            .to_request(),
    )
    .await;
    assert!(resp.status().is_success(), "audit-log: {}", resp.status());
    let body: Value = test::read_body_json(resp).await;
    let rows = body["rows"].as_array().expect("rows");
    assert!(body["total"].as_i64().expect("total") >= 1);
    let row = rows
        .iter()
        .find(|r| r["entity_id"] == json!(assoc_id.to_string()))
        .expect("created association in audit rows");
    assert_eq!(row["action"], "insert");
    assert_eq!(row["entity_type"], "association");
    assert_eq!(row["fk_user"], json!(s.admin_user.to_string()));
    assert!(row["actor_username"].is_string(), "actor resolved via JOIN");

    // 过滤排除：entity_type=prohibition 不含该行
    let resp = test::call_service(
        &app,
        test::TestRequest::get()
            .uri("/api/admin/ngac/audit-log?entity_type=prohibition")
            .insert_header(("Authorization", format!("Bearer {}", token)))
            .to_request(),
    )
    .await;
    let body: Value = test::read_body_json(resp).await;
    let rows = body["rows"].as_array().expect("rows");
    assert!(
        !rows
            .iter()
            .any(|r| r["entity_id"] == json!(assoc_id.to_string())),
        "filter excludes other entity types"
    );

    cleanup(&pool).await;
}

#[tokio::test]
async fn impact_preview_association_and_prohibition() {
    let pool = connect_test_db().await;
    common::setup_schema(&pool).await.expect("setup schema");
    let _serial = SERIAL.lock().await;
    cleanup(&pool).await;
    let s = seed(&pool).await;
    let app = test::init_service(
        App::new()
            .app_data(web::Data::new(pool.clone()))
            .app_data(web::Data::new(test_auth_state()))
            .configure(gateway_sso::admin::configure),
    )
    .await;
    let token = admin_token(&pool, s.admin_user, &s.email).await;

    // association [read] + prohibition [delete]
    let assoc_id = {
        let resp = test::call_service(
            &app,
            test::TestRequest::post()
                .uri("/api/admin/ngac/associations")
                .insert_header(("Authorization", format!("Bearer {}", token)))
                .set_json(create_assoc_body(&s))
                .to_request(),
        )
        .await;
        assert!(
            resp.status().is_success(),
            "create association: {}",
            resp.status()
        );
        let body: Value = test::read_body_json(resp).await;
        id_of(&body)
    };
    let resp = test::call_service(
        &app,
        test::TestRequest::post()
            .uri("/api/admin/ngac/prohibitions")
            .insert_header(("Authorization", format!("Bearer {}", token)))
            .set_json(json!({
                "o_name": "audx-no-delete",
                "fk_user_attribute": s.operator_ua.to_string(),
                "fk_object_attribute": s.oa.to_string(),
                "ak_access_rights": [s.delete_ar.to_string()],
            }))
            .to_request(),
    )
    .await;
    assert!(
        resp.status().is_success(),
        "create prohibition: {}",
        resp.status()
    );
    let proh: Value = test::read_body_json(resp).await;
    let proh_id: i64 = id_of(&proh);

    // 删除 association → lost_allow=[read]，users 含 audx-user
    let resp = test::call_service(
        &app,
        test::TestRequest::get()
            .uri(&format!(
                "/api/admin/ngac/impact-preview?entity_type=association&id={}",
                assoc_id
            ))
            .insert_header(("Authorization", format!("Bearer {}", token)))
            .to_request(),
    )
    .await;
    assert!(
        resp.status().is_success(),
        "preview assoc: {}",
        resp.status()
    );
    let body: Value = test::read_body_json(resp).await;
    assert_eq!(body["entity"]["entity_type"], "association");
    assert_eq!(body["truncated"], false);
    let affected = body["affected"].as_array().expect("affected");
    let entry = affected
        .iter()
        .find(|a| a["ua_id"] == json!(s.operator_ua.to_string()))
        .expect("operator affected");
    assert_eq!(entry["resource_type"], "audxmod");
    assert!(entry["lost_allow"]
        .as_array()
        .expect("lost_allow")
        .contains(&json!("read")));
    assert_eq!(entry["lost_deny"], json!(Vec::<String>::new()));
    assert!(entry["users"]
        .as_array()
        .expect("users")
        .iter()
        .any(|u| u["id"] == json!(s.audx_user.to_string())));

    // 删除 prohibition → lost_deny=[delete]
    let resp = test::call_service(
        &app,
        test::TestRequest::get()
            .uri(&format!(
                "/api/admin/ngac/impact-preview?entity_type=prohibition&id={}",
                proh_id
            ))
            .insert_header(("Authorization", format!("Bearer {}", token)))
            .to_request(),
    )
    .await;
    assert!(
        resp.status().is_success(),
        "preview proh: {}",
        resp.status()
    );
    let body: Value = test::read_body_json(resp).await;
    let affected = body["affected"].as_array().expect("affected");
    let entry = affected
        .iter()
        .find(|a| a["ua_id"] == json!(s.operator_ua.to_string()))
        .expect("operator affected");
    assert!(entry["lost_deny"]
        .as_array()
        .expect("lost_deny")
        .contains(&json!("delete")));

    // 无影响：删除一个无关联 UA（audx-lonely）→ affected 空
    sqlx::query(
        "INSERT INTO isahl_auth.ngac_user_attribute (o_name, fk_policy_class, created_at, updated_at) \
         VALUES ('audx-lonely', $1, NOW(), NOW()) ON CONFLICT DO NOTHING",
    )
    .bind(s.pc)
    .execute(&pool)
    .await
    .ok();
    let lonely: i64 = sqlx::query_scalar(
        "SELECT id FROM isahl_auth.ngac_user_attribute WHERE o_name='audx-lonely' AND deleted_at IS NULL LIMIT 1",
    )
    .fetch_one(&pool)
    .await
    .expect("lonely UA");
    let resp = test::call_service(
        &app,
        test::TestRequest::get()
            .uri(&format!(
                "/api/admin/ngac/impact-preview?entity_type=user_attribute&id={}",
                lonely
            ))
            .insert_header(("Authorization", format!("Bearer {}", token)))
            .to_request(),
    )
    .await;
    assert!(resp.status().is_success());
    let body: Value = test::read_body_json(resp).await;
    assert_eq!(
        body["affected"].as_array().expect("affected").len(),
        0,
        "no edges → no affected entries"
    );

    // 非法 entity_type → 400；不存在实体 → 404
    let resp = test::call_service(
        &app,
        test::TestRequest::get()
            .uri("/api/admin/ngac/impact-preview?entity_type=bogus&id=1")
            .insert_header(("Authorization", format!("Bearer {}", token)))
            .to_request(),
    )
    .await;
    assert_eq!(resp.status(), 400);
    let resp = test::call_service(
        &app,
        test::TestRequest::get()
            .uri("/api/admin/ngac/impact-preview?entity_type=association&id=999999999999999999")
            .insert_header(("Authorization", format!("Bearer {}", token)))
            .to_request(),
    )
    .await;
    assert_eq!(resp.status(), 404);

    cleanup(&pool).await;
}
