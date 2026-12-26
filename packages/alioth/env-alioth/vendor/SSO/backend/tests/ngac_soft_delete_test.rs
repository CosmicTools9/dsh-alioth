//! NGAC 策略边软删语义集成测试（fix-ngac-pdp-soft-delete-leak）
//!
//! 覆盖：`load_policy_from_db` 对 association / prohibition 的 `deleted_at IS NULL`
//! 过滤——软删的策略边 MUST 不再参与 PDP 决策（此前 SELECT 无过滤，软删边仍生效）。
//!
//! 验证路径：创建边 → decide 生效 → 软删边 → bump policy version 强制 reload →
//! decide 断言 NotApplicable（不再 permit / 不再 deny）。

mod common;

use ::common::testing::connect_test_db;
use actix_web::HttpMessage;
use actix_web::{test, web, App};
use gateway_sso::auth::jwt::{configure_token_validation, encode_access_token, Claims};
use gateway_sso::auth::AuthState;
use serde_json::json;
use sqlx::PgPool;
use std::sync::LazyLock;
use tokio::sync::{Mutex, MutexGuard};

/// 文件级串行化（**本文件刻意的共享场景夹具**）。
///
/// 2 个测试共用同一套夹具：UA `reader_ngac_sd` + 集合级 OA `sd-engineers:0`（资源名出现在
/// 断言与 decide 请求里）。而 `cleanup` 按该 UA 名/该 OA 清空 ⇒ 并行执行必然互相清空
///（实测非确定性红：`soft_deleted_association_not_in_policy_graph` 284 行随机失败）。
/// 共享场景是设计选择（同一 scenario 的 association/prohibition 两切面），故串行而非改名。
static SERIAL_LOCK: LazyLock<Mutex<()>> = LazyLock::new(|| Mutex::new(()));

async fn lock_serial() -> MutexGuard<'static, ()> {
    SERIAL_LOCK.lock().await
}

struct Seed {
    user: i64,
    reader_ua: i64,
    oa: i64,
    delete_ar: i64,
    assoc_id: i64,
}

/// 幂等 seed：普通用户（无 admin UA，避免 admin 兜底 Permit 干扰断言）+
/// reader UA + OA(engineers:0) + read/delete AR + association(reader→OA read)。
async fn seed(pool: &PgPool, email: &str) -> Seed {
    let username = email
        .split('@')
        .next()
        .unwrap_or("ngac_user")
        .replace('-', "_");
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

    sqlx::query(
        r#"INSERT INTO isahl_auth.auth_users (id, username, status, is_active, created_at, updated_at)
           VALUES (isahl.gen_next_zuid(), $1, 'active', true, NOW(), NOW())
           ON CONFLICT (username) DO NOTHING"#,
    )
    .bind(&username)
    .execute(pool)
    .await
    .ok();
    let user: i64 =
        sqlx::query_scalar("SELECT id FROM isahl_auth.auth_users WHERE username=$1 LIMIT 1")
            .bind(&username)
            .fetch_one(pool)
            .await
            .expect("user");
    sqlx::query(
        "INSERT INTO isahl_auth.auth_user_emails (fk_user, email, is_primary, created_at, updated_at) \
         VALUES ($1, $2, TRUE, NOW(), NOW()) ON CONFLICT DO NOTHING",
    )
    .bind(user)
    .bind(email)
    .execute(pool)
    .await
    .ok();

    sqlx::query(
        r#"INSERT INTO isahl_auth.ngac_user_attribute (o_name, fk_policy_class, created_at, updated_at)
           VALUES ('reader_ngac_sd', $1, NOW(), NOW())
           ON CONFLICT (o_name, fk_policy_class) WHERE (deleted_at IS NULL) DO NOTHING"#,
    )
    .bind(pc)
    .execute(pool)
    .await
    .ok();
    let reader_ua: i64 = sqlx::query_scalar(
        "SELECT id FROM isahl_auth.ngac_user_attribute WHERE o_name='reader_ngac_sd' AND deleted_at IS NULL LIMIT 1",
    )
    .fetch_one(pool)
    .await
    .expect("reader UA");
    sqlx::query(
        r#"INSERT INTO isahl_auth.ngac_user_rr_attribute (fk_user, fk_user_attribute, created_at, updated_at)
           VALUES ($1, $2, NOW(), NOW()) ON CONFLICT DO NOTHING"#,
    )
    .bind(user)
    .bind(reader_ua)
    .execute(pool)
    .await
    .ok();

    sqlx::query(
        r#"INSERT INTO isahl_auth.ngac_object_attribute (o_name, fk_policy_class, resource_type, fk_resource, created_at, updated_at)
           VALUES ('sd-engineers-oa', $1, 'sd-engineers', 0, NOW(), NOW())
           ON CONFLICT (resource_type, fk_resource) DO UPDATE SET deleted_at = NULL"#,
    )
    .bind(pc)
    .execute(pool)
    .await
    .ok();
    let oa: i64 = sqlx::query_scalar(
        "SELECT id FROM isahl_auth.ngac_object_attribute WHERE resource_type='sd-engineers' AND fk_resource=0 LIMIT 1",
    )
    .fetch_one(pool)
    .await
    .expect("OA");

    let mut ars = [0i64; 2];
    for (i, name) in ["read", "delete"].iter().enumerate() {
        sqlx::query(
            "INSERT INTO isahl_auth.ngac_access_right (o_name) VALUES ($1) ON CONFLICT (o_name) DO NOTHING",
        )
        .bind(name)
        .execute(pool)
        .await
        .ok();
        ars[i] = sqlx::query_scalar(
            "SELECT id FROM isahl_auth.ngac_access_right WHERE o_name=$1 LIMIT 1",
        )
        .bind(name)
        .fetch_one(pool)
        .await
        .expect("AR");
    }

    // 幂等夹具：唯一键 (fk_user_attribute, fk_object_attribute, fk_policy_class) 命中时
    // ON CONFLICT DO NOTHING 不 RETURNING——回落读既有行（共享测试库前轮残留）
    let inserted: Option<i64> = sqlx::query_scalar(
        r#"INSERT INTO isahl_auth.ngac_association (fk_user_attribute, fk_object_attribute, ak_access_rights, fk_policy_class, created_at, updated_at)
           VALUES ($1, $2, ARRAY[$3], $4, NOW(), NOW())
           ON CONFLICT DO NOTHING
           RETURNING id"#,
    )
    .bind(reader_ua)
    .bind(oa)
    .bind(ars[0])
    .bind(pc)
    .fetch_optional(pool)
    .await
    .expect("association insert");
    let assoc_id: i64 = match inserted {
        Some(id) => id,
        None => sqlx::query_scalar(
            r#"SELECT id FROM isahl_auth.ngac_association
               WHERE fk_user_attribute = $1 AND fk_object_attribute = $2 AND fk_policy_class = $3
               LIMIT 1"#,
        )
        .bind(reader_ua)
        .bind(oa)
        .bind(pc)
        .fetch_one(pool)
        .await
        .expect("association reload"),
    };

    Seed {
        user,
        reader_ua,
        oa,
        delete_ar: ars[1],
        assoc_id,
    }
}

fn test_auth_state() -> AuthState {
    common::test_auth_state()
}

/// 策略版本 +1，强制下一次 decide 走 `ensure_policy_loaded` 全量 reload。
async fn bump_policy_version(pool: &PgPool) {
    sqlx::query(
        "INSERT INTO isahl_auth.ngac_policy_version (version) VALUES (1) ON CONFLICT DO NOTHING",
    )
    .execute(pool)
    .await
    .expect("policy version seed");
    sqlx::query(
        "UPDATE isahl_auth.ngac_policy_version SET version = version + 1, updated_at = NOW()",
    )
    .execute(pool)
    .await
    .expect("bump policy version");
}

async fn decide(pool: &PgPool, user: i64, action: &str) -> serde_json::Value {
    let app = test::init_service(
        App::new()
            .app_data(web::Data::new(pool.clone()))
            .app_data(web::Data::new(test_auth_state()))
            .route(
                "/api/ngac/decide",
                web::post().to(gateway_sso::ngac::pdp::ngac_decide),
            ),
    )
    .await;
    // decide 端点硬化（enforce_decision_subject）：Bearer + Claims 双通道，
    // 测试无中间件链须自行注入（同 ngac_explain_test 先例）
    let state = test_auth_state();
    configure_token_validation(
        "http://localhost:9002".to_string(),
        "http://localhost:9002".to_string(),
    );
    let email = format!("sd-{user}@test.local");
    let claims = Claims::new(&user.to_string(), &email, false);
    let token = encode_access_token(&claims, &state.jwt_private_key).expect("encode token");
    let req = test::TestRequest::post()
        .uri("/api/ngac/decide")
        .insert_header(("Authorization", format!("Bearer {}", token)))
        .set_json(json!({
            "user_id": user,
            "resource": "sd-engineers:0",
            "action": action
        }))
        .to_request();
    req.extensions_mut().insert(claims);
    let resp = test::call_service(&app, req).await;
    test::read_body_json(resp).await
}

async fn cleanup(pool: &PgPool, email: &str, oa_id: i64) {
    // 子行按 username 句柄定位（由 email 派生，1:1）；邮箱行按 email（唯一存储）删；主行最后删——入边 FK 不阻断
    let username = email
        .split('@')
        .next()
        .unwrap_or("ngac_user")
        .replace('-', "_");
    ::common::testing::cleanup_exec!(
        pool,
        "DELETE FROM isahl_auth.ngac_user_rr_attribute \
         WHERE fk_user IN (SELECT id FROM isahl_auth.auth_users WHERE username=$1)",
        &username
    )
    .ok();
    ::common::testing::cleanup_exec!(
        pool,
        "DELETE FROM isahl_auth.auth_user_emails WHERE email=$1",
        email
    )
    .ok();
    ::common::testing::cleanup_exec!(
        pool,
        "DELETE FROM isahl_auth.auth_users WHERE username=$1",
        &username
    )
    .ok();
    ::common::testing::cleanup_exec!(
        pool,
        "DELETE FROM isahl_auth.ngac_prohibition WHERE fk_object_attribute = $1",
        oa_id
    )
    .ok();
    ::common::testing::cleanup_exec!(
        pool,
        "DELETE FROM isahl_auth.ngac_association WHERE fk_object_attribute = $1",
        oa_id
    )
    .ok();
    ::common::testing::cleanup_exec!(
        pool,
        "DELETE FROM isahl_auth.ngac_object_attribute WHERE id = $1",
        oa_id
    )
    .ok();
    ::common::testing::cleanup_exec!(
        pool,
        "DELETE FROM isahl_auth.ngac_user_attribute WHERE o_name = 'reader_ngac_sd'"
    )
    .ok();
}

/// 软删 association 后（bump 版本强制 reload），该边 MUST 不再参与决策：
/// read 从 permit 变为 not-applicable（permitted=false）。
#[tokio::test]
async fn soft_deleted_association_not_in_policy_graph() {
    let _guard = lock_serial().await;
    let pool = connect_test_db().await;
    common::setup_schema(&pool).await.expect("setup schema");
    let email = "ngac-sd-assoc@test.local";
    let s = seed(&pool, email).await;

    // 1) 软删前：association 生效 → permit
    let d1 = decide(&pool, s.user, "read").await;
    assert_eq!(d1["permitted"], true, "association active: {:?}", d1);

    // 2) 软删 association → bump 版本强制 reload
    sqlx::query("UPDATE isahl_auth.ngac_association SET deleted_at = NOW() WHERE id = $1")
        .bind(s.assoc_id)
        .execute(&pool)
        .await
        .expect("soft delete association");
    bump_policy_version(&pool).await;

    // 3) 软删后：决策不再放行（fail-closed，不残留幽灵授权）
    let d2 = decide(&pool, s.user, "read").await;
    assert_eq!(
        d2["permitted"], false,
        "soft-deleted association must not grant: {:?}",
        d2
    );
    assert_eq!(
        d2["reason"].as_str().unwrap_or(""),
        "No matching access right found",
        "soft-deleted association must be not-applicable: {:?}",
        d2
    );

    cleanup(&pool, email, s.oa).await;
}

/// 软删 prohibition 后（bump 版本强制 reload），该边 MUST 不再拒绝：
/// delete 从 deny 变为 not-applicable。
#[tokio::test]
async fn soft_deleted_prohibition_not_in_policy_graph() {
    let _guard = lock_serial().await;
    let pool = connect_test_db().await;
    common::setup_schema(&pool).await.expect("setup schema");
    let email = "ngac-sd-proh@test.local";
    let s = seed(&pool, email).await;

    // 1) 建 prohibition：reader UA → OA 禁止 delete
    sqlx::query(
        r#"INSERT INTO isahl_auth.ngac_prohibition (fk_user_attribute, fk_object_attribute, ak_access_rights, created_at, updated_at)
           VALUES ($1, $2, ARRAY[$3], NOW(), NOW())"#,
    )
    .bind(s.reader_ua)
    .bind(s.oa)
    .bind(s.delete_ar)
    .execute(&pool)
    .await
    .expect("create prohibition");
    bump_policy_version(&pool).await;

    // 2) 软删前：prohibition 生效 → deny（reason 标识显式拒绝）
    let d1 = decide(&pool, s.user, "delete").await;
    assert_eq!(d1["permitted"], false, "prohibition active: {:?}", d1);
    assert!(
        d1["reason"]
            .as_str()
            .unwrap_or("")
            .contains("denied by prohibition"),
        "deny must come from prohibition, got: {:?}",
        d1
    );

    // 3) 软删 prohibition → bump 版本强制 reload
    sqlx::query("UPDATE isahl_auth.ngac_prohibition SET deleted_at = NOW()")
        .execute(&pool)
        .await
        .expect("soft delete prohibition");
    bump_policy_version(&pool).await;

    // 4) 软删后：不再拒绝 → not-applicable（reason 不再含 prohibition 拒绝）
    let d2 = decide(&pool, s.user, "delete").await;
    assert_eq!(
        d2["permitted"], false,
        "soft-deleted prohibition must not grant: {:?}",
        d2
    );
    assert!(
        !d2["reason"].as_str().unwrap_or("").contains("denied"),
        "soft-deleted prohibition must not deny (not-applicable), got: {:?}",
        d2
    );

    cleanup(&pool, email, s.oa).await;
}
