//! 催办节流 — `POST /approval-instances/{id}/remind` 集成测试
//!
//! 覆盖（`openspec/specs/approval-engine` :: remind-throttle）：
//! - 窗内二次催办 ⇒ 409（文案含冷却提示）
//! - 不同实例互不影响（并行催办不受彼此冷却）
//! - 历史催办留痕行回拨超窗 ⇒ 放行（判据锚 created_at）
//!
//! 共享库 ⇒ 串行：`cargo test --test remind_throttle_test -- --test-threads=1`

mod common;

use ::common::testing::connect_test_db;
use actix_web::{dev::Service, test, web, App, HttpMessage};
use approval::handlers;
use sqlx::PgPool;

use common::{grant_user_access, setup_test_schema};

const ADMIN: i64 = 4601;
const M1: i64 = 4602;

async fn make_instance(pool: &PgPool, code: &str, operator: i64) -> i64 {
    let (dk_scene, dk_factor, dk_function) = ontology_binding::resolve(pool, ("JE", "FTA", "↓_EZ"))
        .await
        .unwrap();
    let instance_id: i64 = sqlx::query_scalar(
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
    .unwrap();
    instance_id
}

async fn call_remind(
    pool: &PgPool,
    actor: i64,
    instance_id: i64,
) -> actix_web::dev::ServiceResponse {
    let ctx = ::common::context::RequestContext::with_username(actor, "actor@test", "actor");
    let app = test::init_service(
        App::new()
            .app_data(web::Data::new(pool.clone()))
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
                    .configure(handlers::remind::register),
            ),
    )
    .await;
    let req = test::TestRequest::post()
        .uri(&format!("/test/approval-instances/{}/remind", instance_id))
        .to_request();
    test::call_service(&app, req).await
}

async fn cleanup_instances(pool: &PgPool, ids: &[i64]) {
    for id in ids {
        let _ = ::common::testing::cleanup_exec!(
            pool,
            r#"DELETE FROM isahl."zc_id_deta-opinion" WHERE fk_list = $1"#,
            id
        );
        let _ = ::common::testing::cleanup_exec!(
            pool,
            r#"DELETE FROM isahl."zc_id_lifecycle_r_primary-status" WHERE ref_left = $1"#,
            id
        );
        let _ = ::common::testing::cleanup_exec!(
            pool,
            r#"DELETE FROM isahl."zc_id_oper-approve" WHERE id = $1"#,
            id
        );
    }
}

#[tokio::test]
async fn remind_cooldown_rejects_and_scopes_per_instance() {
    let pool = connect_test_db().await;
    setup_test_schema(&pool).await.unwrap();
    grant_user_access(&pool, ADMIN, "approval_instances", &["approve"])
        .await
        .unwrap();
    grant_user_access(&pool, M1, "approval_instances", &["approve"])
        .await
        .unwrap();

    let i1 = make_instance(&pool, "RT-A", M1).await;
    let i2 = make_instance(&pool, "RT-B", M1).await;

    // 首次催办 ⇒ 成功
    let resp = call_remind(&pool, ADMIN, i1).await;
    assert!(resp.status().is_success(), "首次催办应成功");

    // 窗内二次催办 ⇒ 409 + 冷却文案
    let resp = call_remind(&pool, ADMIN, i1).await;
    assert_eq!(resp.status(), 409, "窗内二次催办应 409");
    let body: serde_json::Value = test::read_body_json(resp).await;
    let msg = body.to_string();
    assert!(
        msg.contains("已催办") || msg.contains("分钟"),
        "应含冷却提示：{msg}"
    );

    // 不同实例互不影响 ⇒ 成功
    let resp = call_remind(&pool, ADMIN, i2).await;
    assert!(resp.status().is_success(), "不同实例不受彼此冷却");

    // 历史催办行回拨超窗（判据锚 created_at）⇒ 放行
    sqlx::query(
        r#"UPDATE isahl."zc_id_deta-opinion"
           SET created_at = NOW() - INTERVAL '31 minutes'
           WHERE fk_list = $1 AND code = 'REMIND'"#,
    )
    .bind(i2)
    .execute(&pool)
    .await
    .unwrap();
    let resp = call_remind(&pool, ADMIN, i2).await;
    assert!(resp.status().is_success(), "超窗后应放行");

    cleanup_instances(&pool, &[i1, i2]).await;
}
