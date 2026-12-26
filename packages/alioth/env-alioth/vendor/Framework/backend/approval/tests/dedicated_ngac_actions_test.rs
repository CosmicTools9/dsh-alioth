//! 专用 NGAC 动作 — dedicated-ngac-actions 集成测试
//!
//! 覆盖（`openspec/specs/approval-action-chain` :: dedicated-ngac-actions）：
//! - 持 approve 集合权（无专用位）的角色用户 ⇒ 自助动作（remove-approver/suspend）
//!   经回落放行——存量库种子未重放不产生能力回退
//! - 无任何授权用户 ⇒ 403（专用位与回落皆拒）
//! - 模型级种子词表重放幂等：remove_approver/terminate/suspend/resume 存在且重放无错
//!
//! 共享库 ⇒ 串行：`cargo test --test dedicated_ngac_actions_test -- --test-threads=1`

mod common;

use ::common::testing::connect_test_db;
use actix_web::{dev::Service, test, web, App, HttpMessage};
use approval::handlers;
use serde_json::json;
use sqlx::PgPool;

use common::{ensure_role_member, setup_test_schema};

const APPROVER: i64 = 4501; // 角色 UA r_dna_approver × 通配对象 × approve
const NOBODY: i64 = 4502; // 无任何授权
const M1: i64 = 4503;

/// 角色 UA 持指定 actions × 通配对象关联（withdraw_test OTHER 同形）
async fn grant_role_actions(pool: &PgPool, role: &str, user: i64, actions: &[&str]) {
    ensure_role_member(pool, role, user).await.unwrap();
    sqlx::query(
        r#"INSERT INTO isahl_auth.ngac_access_right (o_name, description)
           SELECT a.action, 'test seed' FROM unnest($1::text[]) AS a(action)
           WHERE NOT EXISTS (
               SELECT 1 FROM isahl_auth.ngac_access_right r WHERE r.o_name = a.action
           )"#,
    )
    .bind(actions)
    .execute(pool)
    .await
    .unwrap();
    sqlx::query(
        r#"INSERT INTO isahl_auth.ngac_object_attribute
           (id, o_name, fk_policy_class, resource_type, fk_resource, created_at)
           SELECT isahl.gen_next_zuid(), 'grant-wild-dna', pc.id, '*', 0, NOW()
           FROM isahl_auth.ngac_policy_class pc
           WHERE pc.o_name = 'default'
             AND NOT EXISTS (SELECT 1 FROM isahl_auth.ngac_object_attribute
                             WHERE resource_type = '*' AND fk_resource = 0 AND deleted_at IS NULL)"#,
    )
    .execute(pool)
    .await
    .unwrap();
    sqlx::query(
        r#"INSERT INTO isahl_auth.ngac_association
           (id, fk_user_attribute, fk_object_attribute, fk_policy_class, ak_access_rights, created_at)
           SELECT isahl.gen_next_zuid(), ua.id, oa.id, pc.id,
                  ARRAY(SELECT id FROM isahl_auth.ngac_access_right WHERE o_name = ANY($1)),
                  NOW()
           FROM isahl_auth.ngac_user_attribute ua
           CROSS JOIN (SELECT id FROM isahl_auth.ngac_object_attribute
                       WHERE resource_type = '*' AND fk_resource = 0 AND deleted_at IS NULL LIMIT 1) oa
           CROSS JOIN (SELECT id FROM isahl_auth.ngac_policy_class WHERE o_name = 'default' LIMIT 1) pc
           WHERE ua.o_name = $2 AND ua.deleted_at IS NULL
             AND NOT EXISTS (
                 SELECT 1 FROM isahl_auth.ngac_association a
                 WHERE a.fk_user_attribute = ua.id AND a.fk_object_attribute = oa.id
                   AND a.deleted_at IS NULL
             )"#,
    )
    .bind(actions)
    .bind(role)
    .execute(pool)
    .await
    .unwrap();
}

async fn make_instance(pool: &PgPool, code: &str, operator: i64) -> i64 {
    let (dk_scene, dk_factor, dk_function) = ontology_binding::resolve(pool, ("JE", "FTA", "↓_EZ"))
        .await
        .unwrap();
    sqlx::query_scalar(
        r#"INSERT INTO isahl."zc_id_oper-approve"
           (id, notice, code, fk_subject, fk_operator, created_by_id, tpl_id, _f_, _t_, dk_scene, dk_factor, dk_function)
           VALUES (isahl.gen_next_zuid(), $1, $1, $2, $2, $2, 0, '实现', '实例', $3, $4, $5)
           RETURNING id"#,
    )
    .bind(code)
    .bind(operator)
    .bind(dk_scene)
    .bind(dk_factor)
    .bind(dk_function)
    .fetch_one(pool)
    .await
    .unwrap()
}

async fn call_action(
    pool: &PgPool,
    actor: i64,
    instance_id: i64,
    action: &str,
) -> actix_web::dev::ServiceResponse {
    let ctx = ::common::context::RequestContext::with_username(actor, "actor@test", "actor");
    let app = test::init_service(
        App::new()
            .app_data(web::Data::new(pool.clone()))
            .app_data(web::Data::new(std::sync::Arc::new(
                ::common::event_bus::InMemoryEventBus::new(),
            )
                as std::sync::Arc<dyn ::common::event_bus::DomainEventBus>))
            .app_data(web::Data::new(std::sync::Arc::new(
                common::noop_messaging::NoopMessaging::default(),
            )
                as std::sync::Arc<dyn ::common::messaging::MessagingService>))
            .service(
                web::scope("/test")
                    .wrap_fn(move |req, srv| {
                        req.extensions_mut().insert(ctx.clone());
                        srv.call(req)
                    })
                    .configure(handlers::suspend_resume::register),
            ),
    )
    .await;
    let req = test::TestRequest::post()
        .uri(&format!(
            "/test/approval-instances/{}/{}",
            instance_id, action
        ))
        .set_json(json!({ "opinion": "ok" }))
        .to_request();
    test::call_service(&app, req).await
}

async fn instance_status(pool: &PgPool, instance_id: i64) -> Option<String> {
    sqlx::query_scalar(
        r#"SELECT s.code FROM isahl."zc_id_lifecycle_r_primary-status" ls
           JOIN isahl."zc_id_stus-approve" s ON s.id = ls.ref_right
           WHERE ls.ref_left = $1 AND ls.deleted_at IS NULL
           ORDER BY ls.created_at DESC LIMIT 1"#,
    )
    .bind(instance_id)
    .fetch_optional(pool)
    .await
    .unwrap()
}

#[tokio::test]
async fn approve_holder_passes_via_fallback_and_nobody_denied() {
    let pool = connect_test_db().await;
    setup_test_schema(&pool).await.unwrap();
    // APPROVER：角色 UA 仅持 approve（无专用位）——回落路径
    grant_role_actions(&pool, "r_dna_approver", APPROVER, &["approve"]).await;

    let i1 = make_instance(&pool, "DNA-A", M1).await;

    // APPROVER（仅 approve）suspend ⇒ 回落放行
    let resp = call_action(&pool, APPROVER, i1, "suspend").await;
    assert!(
        resp.status().is_success(),
        "持 approve 集合权应经回落放行 suspend: {}",
        resp.status()
    );
    assert_eq!(
        instance_status(&pool, i1).await.as_deref(),
        Some("suspended")
    );

    // resume 同样回落放行（恢复现场）
    let resp = call_action(&pool, APPROVER, i1, "resume").await;
    assert!(resp.status().is_success(), "resume 回落应放行");

    // NOBODY：两路皆拒 ⇒ 403
    let i2 = make_instance(&pool, "DNA-B", M1).await;
    let resp = call_action(&pool, NOBODY, i2, "suspend").await;
    assert_eq!(resp.status(), 403, "无授权应 403");

    for id in [i1, i2] {
        let _ = sqlx::query(r#"DELETE FROM isahl."zc_id_deta-opinion" WHERE fk_list = $1"#)
            .bind(id)
            .execute(&pool)
            .await;
        let _ = sqlx::query(
            r#"DELETE FROM isahl."zc_id_lifecycle_r_primary-status" WHERE ref_left = $1"#,
        )
        .bind(id)
        .execute(&pool)
        .await;
        let _ = sqlx::query(r#"DELETE FROM isahl."zc_id_oper-approve" WHERE id = $1"#)
            .bind(id)
            .execute(&pool)
            .await;
    }
}

#[tokio::test]
async fn seed_vocabulary_replay_idempotent() {
    let pool = connect_test_db().await;
    setup_test_schema(&pool).await.unwrap();

    // 模型级种子词表文件重放两次（幂等 = 无错 + 词存在 + 无重复行）
    let seed_path = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../seed/seed-ngac-01-policy-class.sql"
    );
    let sql = std::fs::read_to_string(seed_path).expect("seed 文件可读");
    for round in 0..2 {
        let result = sqlx::raw_sql(sqlx::AssertSqlSafe(sql.clone()))
            .execute(&pool)
            .await;
        assert!(
            result.is_ok(),
            "种子第 {} 轮重放应无错: {:?}",
            round + 1,
            result.err()
        );
    }
    for word in ["remove_approver", "terminate", "suspend", "resume"] {
        let n: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM isahl_auth.ngac_access_right WHERE o_name = $1",
        )
        .bind(word)
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(n, 1, "词 {word} 应恰好一行（重放幂等）");
    }
}

/// PDP 决策审计（pdp-decision-audit）：allow/deny 各触发一次 → isahl_audit.audit_logs
/// 决策行存在且字段完整（异步落库 ⇒ 轮询小窗）。
#[tokio::test]
async fn pdp_decision_audit_logs_allow_and_deny() {
    let pool = connect_test_db().await;
    setup_test_schema(&pool).await.unwrap();
    grant_role_actions(&pool, "r_dna_audit", 4511, &["approve"]).await;
    sqlx::query("SELECT 1 FROM isahl_audit.audit_logs LIMIT 1")
        .execute(&pool)
        .await
        .expect("isahl_audit.audit_logs 面应存在");

    let marker = 987654321i64;
    // deny 用户须存在于 auth_users（NGAC 装配面按用户解析 UA 集；无行 ⇒ 装配
    // 错误而非 Deny 决策——与本测试要锚定的「决策审计」不同层）
    sqlx::query(
        r#"INSERT INTO isahl_auth.auth_users
           (id, username, user_type, is_active, created_at, updated_at,
            failed_login_attempts, notification_preferences)
           VALUES ($1, $2, 'standard', TRUE, NOW(), NOW(), 0, '{}'::jsonb)
           ON CONFLICT DO NOTHING"#,
    )
    .bind(4512i64)
    .bind("test-user-4512")
    .execute(&pool)
    .await
    .unwrap();
    // allow：持 approve 集合权的用户
    let _ = ::common::permissions::require_row_or_collection_access(
        &pool,
        4511,
        "approval_instances",
        marker,
        "approve",
    )
    .await;
    // deny：无任何授权的用户
    let _ = ::common::permissions::require_row_or_collection_access(
        &pool,
        4512,
        "approval_instances",
        marker,
        "approve",
    )
    .await;

    // 异步落库轮询（≤2s）
    let mut allow_row: Option<String> = None;
    let mut deny_row: Option<String> = None;
    for _ in 0..20 {
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        let rows: Vec<(i64, String, String)> = sqlx::query_as(
            r#"SELECT user_id, decision, action FROM isahl_audit.audit_logs
               WHERE resource_id = $1 AND resource_type = 'approval_instances'
                 AND created_at > NOW() - INTERVAL '1 minute'"#,
        )
        .bind(marker)
        .fetch_all(&pool)
        .await
        .unwrap_or_default();
        allow_row = rows
            .iter()
            .find(|r| r.0 == 4511 && r.2 == "approve")
            .map(|r| r.1.clone());
        deny_row = rows
            .iter()
            .find(|r| r.0 == 4512 && r.2 == "approve")
            .map(|r| r.1.clone());
        if allow_row.is_some() && deny_row.is_some() {
            break;
        }
    }
    assert_eq!(
        allow_row.as_deref(),
        Some("permit"),
        "allow 判定应落 permit 决策行"
    );
    // 被拒用户（无任何 UA）决策 = not_applicable（非 permit 即拒，map 层 fail-closed）
    assert_ne!(
        deny_row.as_deref(),
        Some("permit"),
        "deny 判定应落非 permit 决策行（deny/not_applicable），得 {:?}",
        deny_row
    );
    assert!(deny_row.is_some(), "deny 判定决策行应存在");
}
