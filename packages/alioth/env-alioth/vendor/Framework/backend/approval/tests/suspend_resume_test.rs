//! 实例人工暂停/恢复 — `POST /approval-instances/{id}/suspend|resume` 集成测试
//!
//! 覆盖（`openspec/specs/approval-engine` :: runtime-suspend-resume）：
//! - suspend 后 approve ⇒ 409（指引 resume）且状态保持 suspended
//! - resume 后 approve ⇒ 成功终态（恢复可操作）
//! - SLA 逾期扫描跳过最新桥 = suspended 的实例（不自动驳回）
//! - latest-wins：resume 后（桥回 pending）历史挂起行不再排除逾期扫描
//! - 非挂起态 resume ⇒ 400
//!
//! 共享库 ⇒ 串行：`cargo test --test suspend_resume_test -- --test-threads=1`

mod common;

use ::common::testing::connect_test_db;
use actix_web::{dev::Service, test, web, App, HttpMessage};
use approval::handlers;
use serde_json::json;
use sqlx::PgPool;

use common::{grant_user_access, setup_test_schema};

const ADMIN: i64 = 4401;
const M1: i64 = 4402;

/// 单节点流程（N1），返回节点 operation id
async fn make_flow(pool: &PgPool, code: &str) -> i64 {
    let (dk_scene, dk_factor, dk_function) =
        ontology_binding::resolve(&pool.clone(), ("JC", "FTA", "↑_NA"))
            .await
            .unwrap();
    let flow_id: i64 = sqlx::query_scalar(
        r#"INSERT INTO isahl."zc_id_proc-approve" (id, notice, code, comments, created_by_id, dk_scene, dk_factor, dk_function)
           VALUES (isahl.gen_next_zuid(), $1, $2, 'test', 1, $3, $4, $5)
           RETURNING id"#,
    )
    .bind(code)
    .bind(code)
    .bind(dk_scene)
    .bind(dk_factor)
    .bind(dk_function)
    .fetch_one(pool)
    .await
    .unwrap();
    let (even_dk_scene, even_dk_factor, even_dk_function) =
        ontology_binding::resolve(&pool.clone(), ("JC", "FTA", "↑_NA"))
            .await
            .unwrap();
    let template_id: i64 = sqlx::query_scalar(
        r#"INSERT INTO isahl."zc_id_appr-process"
                   (notice, created_by_id, code, comments, _t_, dk_scene, dk_factor, dk_function)
           VALUES ($1, 1, $1, $1, 'flow-context', $2, $3, $4)
           RETURNING id"#,
    )
    .bind(code)
    .bind(even_dk_scene)
    .bind(even_dk_factor)
    .bind(even_dk_function)
    .fetch_one(pool)
    .await
    .unwrap();
    let (dk_scene, dk_factor, dk_function) = ontology_binding::resolve(pool, ("JE", "FTA", "↓_EZ"))
        .await
        .unwrap();
    let op_id: i64 = sqlx::query_scalar(
        r#"INSERT INTO isahl."zc_id_oper-approve" (notice, code, created_by_id, _f_, _t_, dk_scene, dk_factor, dk_function)
           VALUES ($1, $1, 1, '实现', '范例', $2, $3, $4) RETURNING id"#,
    )
    .bind(code)
    .bind(dk_scene)
    .bind(dk_factor)
    .bind(dk_function)
    .fetch_one(pool)
    .await
    .unwrap();
    sqlx::query(
        r#"INSERT INTO isahl.zc_id_operation_rr_event (id, ref_left, ref_right, created_by_id)
           VALUES (isahl.gen_next_uid(329), $1, $2, 1)"#,
    )
    .bind(op_id)
    .bind(template_id)
    .execute(pool)
    .await
    .unwrap();
    sqlx::query(
        r#"INSERT INTO isahl.zc_id_process_rr_operation
           (id, code, ref_left, ref_right, comments, "next-ops", created_by_id)
           VALUES (isahl.gen_next_uid(494), $1, $2, $3, 'approve', '[]'::jsonb, 1)"#,
    )
    .bind(code)
    .bind(flow_id)
    .bind(op_id)
    .execute(pool)
    .await
    .unwrap();
    op_id
}

async fn insert_instance(pool: &PgPool, node_id: i64, operator: i64) -> i64 {
    let template: i64 = sqlx::query_scalar(
        r#"SELECT oe.ref_right FROM isahl.zc_id_operation_rr_event oe
           WHERE oe.ref_left = $1 AND oe.deleted_at IS NULL ORDER BY oe.created_at LIMIT 1"#,
    )
    .bind(node_id)
    .fetch_one(pool)
    .await
    .unwrap();
    let (dk_scene, dk_factor, dk_function) = ontology_binding::resolve(pool, ("JE", "FTA", "↓_EZ"))
        .await
        .unwrap();
    let instance_id: i64 = sqlx::query_scalar(
        r#"INSERT INTO isahl."zc_id_oper-approve"
           (id, notice, code, fk_subject, fk_operator, comments, created_by_id, tpl_id, _f_, _t_, dk_scene, dk_factor, dk_function)
           VALUES (isahl.gen_next_zuid(), '待审', 'N', $1, $1, NULL, $1, $2, '实现', '实例', $3, $4, $5)
           RETURNING id"#,
    )
    .bind(operator)
    .bind(node_id)
    .bind(dk_scene)
    .bind(dk_factor)
    .bind(dk_function)
    .fetch_one(pool)
    .await
    .unwrap();
    sqlx::query(
        r#"INSERT INTO isahl.zc_id_operation_rr_event (id, ref_left, ref_right, created_by_id)
           VALUES (isahl.gen_next_uid(329), $1, $2, 1)"#,
    )
    .bind(instance_id)
    .bind(template)
    .execute(pool)
    .await
    .unwrap();
    instance_id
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
                    .configure(handlers::approve_reject::register)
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

async fn cleanup_flow(pool: &PgPool, flow_code: &str) {
    let flow: Option<i64> = sqlx::query_scalar(
        r#"SELECT id FROM isahl."zc_id_proc-approve" WHERE code = $1 AND deleted_at IS NULL"#,
    )
    .bind(flow_code)
    .fetch_optional(pool)
    .await
    .ok()
    .flatten();
    if let Some(flow_id) = flow {
        let ops: Vec<i64> = sqlx::query_scalar(
            r#"SELECT ref_right FROM isahl.zc_id_process_rr_operation WHERE ref_left = $1"#,
        )
        .bind(flow_id)
        .fetch_all(pool)
        .await
        .unwrap_or_default();
        for op in &ops {
            let templates: Vec<i64> = sqlx::query_scalar(
                r#"SELECT ref_right FROM isahl.zc_id_operation_rr_event WHERE ref_left = $1"#,
            )
            .bind(op)
            .fetch_all(pool)
            .await
            .unwrap_or_default();
            for tpl in templates {
                let instances: Vec<i64> = sqlx::query_scalar(
                    r#"SELECT oa.id FROM isahl."zc_id_oper-approve" oa
                       JOIN isahl.zc_id_operation_rr_event oe
                         ON oe.ref_left = oa.id AND oe.ref_right = $1"#,
                )
                .bind(tpl)
                .fetch_all(pool)
                .await
                .unwrap_or_default();
                for inst in instances {
                    let _ = ::common::testing::cleanup_exec!(
                        pool,
                        r#"DELETE FROM isahl."zc_id_deta-opinion" WHERE fk_list = $1"#,
                        inst
                    );
                    let _ = ::common::testing::cleanup_exec!(
                        pool,
                        r#"DELETE FROM isahl."zc_id_lifecycle_r_primary-status" WHERE ref_left = $1"#,
                        inst
                    );
                    let _ = ::common::testing::cleanup_exec!(
                        pool,
                        "DELETE FROM isahl.zc_id_operation_rr_event WHERE ref_left = $1",
                        inst
                    );
                    let _ = ::common::testing::cleanup_exec!(
                        pool,
                        r#"DELETE FROM isahl."zc_id_oper-approve" WHERE id = $1"#,
                        inst
                    );
                }
            }
            let _ = ::common::testing::cleanup_exec!(
                pool,
                "DELETE FROM isahl.zc_id_operation_rr_event WHERE ref_left = $1",
                op
            );
            let _ = ::common::testing::cleanup_exec!(
                pool,
                r#"DELETE FROM isahl."zc_id_oper-approve" WHERE id = $1"#,
                op
            );
        }
        let _ = ::common::testing::cleanup_exec!(
            pool,
            r#"DELETE FROM isahl.zc_id_process_rr_operation WHERE ref_left = $1"#,
            flow_id
        );
        let _ = ::common::testing::cleanup_exec!(
            pool,
            r#"DELETE FROM isahl."zc_id_proc-approve" WHERE id = $1"#,
            flow_id
        );
    }
}

#[tokio::test]
async fn suspend_blocks_approve_and_resume_restores() {
    let pool = connect_test_db().await;
    setup_test_schema(&pool).await.unwrap();
    for u in [ADMIN, M1] {
        grant_user_access(&pool, u, "approval_instances", &["approve"])
            .await
            .unwrap();
    }

    let n1 = make_flow(&pool, "FLOW-SUSPEND-A").await;
    let inst = insert_instance(&pool, n1, M1).await;

    // 挂起
    let resp = call_action(&pool, M1, inst, "suspend").await;
    assert!(
        resp.status().is_success(),
        "suspend 失败: {}",
        resp.status()
    );
    assert_eq!(
        instance_status(&pool, inst).await.as_deref(),
        Some("suspended")
    );

    // 挂起态 approve ⇒ 409 指引 resume
    let resp = call_action(&pool, M1, inst, "approve").await;
    assert_eq!(resp.status(), 409, "挂起态 approve 应 409");
    assert_eq!(
        instance_status(&pool, inst).await.as_deref(),
        Some("suspended"),
        "409 后状态保持 suspended"
    );

    // 恢复后 approve ⇒ 成功
    let resp = call_action(&pool, M1, inst, "resume").await;
    assert!(resp.status().is_success(), "resume 失败: {}", resp.status());
    assert_eq!(
        instance_status(&pool, inst).await.as_deref(),
        Some("pending")
    );
    let resp = call_action(&pool, M1, inst, "approve").await;
    assert!(resp.status().is_success(), "恢复后 approve 应成功");
    assert_eq!(
        instance_status(&pool, inst).await.as_deref(),
        Some("approved")
    );

    // 意见留痕：暂停/恢复各一条
    for notice in ["审批暂停", "审批恢复"] {
        let n: i64 = sqlx::query_scalar(
            r#"SELECT count(*) FROM isahl."zc_id_deta-opinion"
               WHERE fk_list = $1 AND notice = $2"#,
        )
        .bind(inst)
        .bind(notice)
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(n, 1, "notice={notice} 意见行应存在");
    }

    cleanup_flow(&pool, "FLOW-SUSPEND-A").await;
}

#[tokio::test]
async fn sla_scan_skips_suspended_and_latest_wins_after_resume() {
    let pool = connect_test_db().await;
    setup_test_schema(&pool).await.unwrap();
    grant_user_access(&pool, M1, "approval_instances", &["approve"])
        .await
        .unwrap();

    let n1 = make_flow(&pool, "FLOW-SUSPEND-B").await;
    let inst = insert_instance(&pool, n1, M1).await;
    // 造逾期：SLA 1 小时 + created_at 回拨 48h
    let sla_id: i64 = sqlx::query_scalar(
        r#"INSERT INTO isahl."zc_id_scal-duration" (notice, mark, created_by_id)
           VALUES ('挂起测试时长', 1, 1) RETURNING id"#,
    )
    .bind(rust_decimal::Decimal::from(1))
    .fetch_one(&pool)
    .await
    .unwrap();
    let template: i64 = sqlx::query_scalar(
        r#"SELECT oe.ref_right FROM isahl.zc_id_operation_rr_event oe
           WHERE oe.ref_left = $1 ORDER BY oe.created_at LIMIT 1"#,
    )
    .bind(n1)
    .fetch_one(&pool)
    .await
    .unwrap();
    let (ev_dk_scene, ev_dk_factor, ev_dk_function) =
        ontology_binding::resolve(&pool.clone(), ("JC", "FTA", "↑_NA"))
            .await
            .unwrap();
    let event_id: i64 = sqlx::query_scalar(
        r#"INSERT INTO isahl."zc_id_appr-authorization" (notice, qk_sla, created_by_id, _t_, dk_scene, dk_factor, dk_function)
           VALUES ('挂起测试事件', $1, 1, 'flow-context', $2, $3, $4)
           RETURNING id"#,
    )
    .bind(sla_id)
    .bind(ev_dk_scene)
    .bind(ev_dk_factor)
    .bind(ev_dk_function)
    .fetch_one(&pool)
    .await
    .unwrap();
    sqlx::query(
        r#"INSERT INTO isahl.zc_id_operation_rr_event (id, ref_left, ref_right, created_by_id)
           VALUES (isahl.gen_next_uid(329), $1, $2, 1)"#,
    )
    .bind(inst)
    .bind(event_id)
    .execute(&pool)
    .await
    .unwrap();
    sqlx::query(
        r#"UPDATE isahl."zc_id_oper-approve" SET created_at = NOW() - INTERVAL '48 hours' WHERE id = $1"#,
    )
    .bind(inst)
    .execute(&pool)
    .await
    .unwrap();
    let _ = template;

    // 挂起后：逾期扫描跳过（不自动驳回）
    let resp = call_action(&pool, M1, inst, "suspend").await;
    assert!(resp.status().is_success());
    let bus: std::sync::Arc<dyn ::common::event_bus::DomainEventBus> =
        std::sync::Arc::new(::common::event_bus::InMemoryEventBus::new());
    approval::sla_timeout::check_and_reject(&pool, &bus)
        .await
        .unwrap();
    assert_eq!(
        instance_status(&pool, inst).await.as_deref(),
        Some("suspended"),
        "挂起实例不得被 SLA 自动驳回"
    );

    // resume（created_at 刷新）→ 手动回拨 created_at 复造逾期 → 扫描恢复处理
    // （latest-wins：桥回 pending 后历史挂起行不再排除）
    let resp = call_action(&pool, M1, inst, "resume").await;
    assert!(resp.status().is_success());
    sqlx::query(
        r#"UPDATE isahl."zc_id_oper-approve" SET created_at = NOW() - INTERVAL '48 hours' WHERE id = $1"#,
    )
    .bind(inst)
    .execute(&pool)
    .await
    .unwrap();
    approval::sla_timeout::check_and_reject(&pool, &bus)
        .await
        .unwrap();
    assert_eq!(
        instance_status(&pool, inst).await.as_deref(),
        Some("rejected"),
        "resume 后（桥=pending）逾期扫描应恢复处理"
    );

    cleanup_flow(&pool, "FLOW-SUSPEND-B").await;
}

#[tokio::test]
async fn resume_on_non_suspended_rejected() {
    let pool = connect_test_db().await;
    setup_test_schema(&pool).await.unwrap();
    grant_user_access(&pool, M1, "approval_instances", &["approve"])
        .await
        .unwrap();

    let n1 = make_flow(&pool, "FLOW-SUSPEND-C").await;
    let inst = insert_instance(&pool, n1, M1).await;

    // pending（无桥）直接 resume ⇒ 400
    let resp = call_action(&pool, M1, inst, "resume").await;
    assert_eq!(resp.status(), 400, "非挂起态 resume 应 400");

    cleanup_flow(&pool, "FLOW-SUSPEND-C").await;
}
