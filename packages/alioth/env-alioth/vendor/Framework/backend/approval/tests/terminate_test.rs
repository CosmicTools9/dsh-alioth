//! 实例终止 — `POST /approval-instances/{id}/terminate` 集成测试
//!
//! 覆盖（`openspec/specs/approval-engine` :: runtime-terminate）：
//! - admin 级联终止：fk_previous 前向链 + 同节点在途兄弟全部转 cancelled
//! - 非 admin 且无 terminate 动作 ⇒ 403
//! - 非 admin 持 terminate 动作（角色 UA × 通配对象）⇒ 放行
//! - 已终态根实例 ⇒ 400；空 reason ⇒ 400
//!
//! 共享库 ⇒ 串行：`cargo test --test terminate_test -- --test-threads=1`

mod common;

use ::common::testing::connect_test_db;
use actix_web::{dev::Service, test, web, App, HttpMessage};
use approval::handlers;
use serde_json::{json, Value};
use sqlx::PgPool;

use common::{ensure_role_member, grant_user_access, setup_test_schema};

const ADMIN: i64 = 4301; // grant_user_access ⇒ admin UA 成员
const NOBODY: i64 = 4302; // 无任何授权
const OPERATOR: i64 = 4303; // 非 admin、持 terminate 动作（角色 UA）
const M1: i64 = 4304;
const M2: i64 = 4305;

/// 三节点流程（N1→N2→N3），返回各节点 operation id
async fn make_flow(pool: &PgPool, code: &str) -> (i64, i64, i64) {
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

    let mut ops = Vec::new();
    for code in ["N1", "N2", "N3"] {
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
        let (dk_scene, dk_factor, dk_function) =
            ontology_binding::resolve(pool, ("JE", "FTA", "↓_EZ"))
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
        ops.push(op_id);
    }
    for (left, right) in [(ops[0], ops[1]), (ops[1], ops[2])] {
        sqlx::query(
            r#"UPDATE isahl.zc_id_process_rr_operation
               SET "next-ops" = $2::jsonb WHERE ref_left = $1 AND ref_right = $3"#,
        )
        .bind(flow_id)
        .bind(json!([right]))
        .bind(left)
        .execute(pool)
        .await
        .unwrap();
    }
    (ops[0], ops[1], ops[2])
}

/// 手工挂节点实例（fk_previous 可指定；withdraw_test insert_instance 同形）
async fn insert_instance(pool: &PgPool, node_id: i64, operator: i64, prev: Option<i64>) -> i64 {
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
           (id, notice, code, fk_subject, fk_operator, fk_previous, comments, created_by_id, tpl_id, _f_, _t_, dk_scene, dk_factor, dk_function)
           VALUES (isahl.gen_next_zuid(), '待审', 'N', $1, $2, $3, $4, $1, $5, '实现', '实例', $6, $7, $8)
           RETURNING id"#,
    )
    .bind(operator)
    .bind(operator)
    .bind(prev)
    .bind(r#"{"entityType":"x","entityId":88}"#)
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

async fn call_terminate(
    pool: &PgPool,
    actor: i64,
    instance_id: i64,
    reason: &str,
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
                    .configure(handlers::terminate::register),
            ),
    )
    .await;
    let req = test::TestRequest::post()
        .uri(&format!(
            "/test/approval-instances/{}/terminate",
            instance_id
        ))
        .set_json(json!({ "reason": reason }))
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

/// 非 admin 持 terminate 动作的角色 UA × 通配对象关联（withdraw_test 同形）
async fn grant_terminate_to_operator(pool: &PgPool) {
    ensure_role_member(pool, "r_term_op", OPERATOR)
        .await
        .unwrap();
    sqlx::query(
        r#"INSERT INTO isahl_auth.ngac_access_right (o_name, description)
           VALUES ('terminate', 'test seed')
           ON CONFLICT DO NOTHING"#,
    )
    .execute(pool)
    .await
    .unwrap();
    sqlx::query(
        r#"INSERT INTO isahl_auth.ngac_association
           (id, fk_user_attribute, fk_object_attribute, fk_policy_class, ak_access_rights, created_at)
           SELECT isahl.gen_next_zuid(), ua.id, oa.id, pc.id,
                  ARRAY(SELECT id FROM isahl_auth.ngac_access_right WHERE o_name = 'terminate'),
                  NOW()
           FROM isahl_auth.ngac_user_attribute ua
           CROSS JOIN (SELECT id FROM isahl_auth.ngac_object_attribute
                       WHERE resource_type = '*' AND fk_resource = 0 AND deleted_at IS NULL LIMIT 1) oa
           CROSS JOIN (SELECT id FROM isahl_auth.ngac_policy_class WHERE o_name = 'default' LIMIT 1) pc
           WHERE ua.o_name = 'r_term_op' AND ua.deleted_at IS NULL
             AND NOT EXISTS (
                 SELECT 1 FROM isahl_auth.ngac_association a
                 WHERE a.fk_user_attribute = ua.id AND a.fk_object_attribute = oa.id
                   AND a.deleted_at IS NULL
             )"#,
    )
    .execute(pool)
    .await
    .unwrap();
}

#[tokio::test]
async fn admin_terminates_cascade() {
    let pool = connect_test_db().await;
    setup_test_schema(&pool).await.unwrap();
    grant_user_access(&pool, ADMIN, "approval_instances", &["approve"])
        .await
        .unwrap();

    let (n1, n2, n3) = make_flow(&pool, "FLOW-TERMINATE-A").await;
    // 链：I1(N1) → I2(N2, fk_previous=I1) → I3(N3, fk_previous=I2) + 同节点兄弟 I2b
    let i1 = insert_instance(&pool, n1, M1, None).await;
    let i2 = insert_instance(&pool, n2, M1, Some(i1)).await;
    let i2b = insert_instance(&pool, n2, M2, Some(i1)).await;
    let i3 = insert_instance(&pool, n3, M2, Some(i2)).await;

    let resp = call_terminate(&pool, ADMIN, i1, "数据错误重发").await;
    assert!(
        resp.status().is_success(),
        "terminate 失败: {}",
        resp.status()
    );
    let body: Value = test::read_body_json(resp).await;
    assert!(body["data"]["terminatedCount"].as_u64().unwrap() >= 4);

    for id in [i1, i2, i2b, i3] {
        assert_eq!(
            instance_status(&pool, id).await.as_deref(),
            Some("cancelled"),
            "实例 {id} 应级联 cancelled"
        );
    }

    cleanup_flow(&pool, "FLOW-TERMINATE-A").await;
}

#[tokio::test]
async fn non_admin_without_grant_forbidden() {
    let pool = connect_test_db().await;
    setup_test_schema(&pool).await.unwrap();
    // NOBODY：无任何授权、非 admin（未挂 admin UA）
    let (n1, _, _) = make_flow(&pool, "FLOW-TERMINATE-B").await;
    let i1 = insert_instance(&pool, n1, M1, None).await;

    let resp = call_terminate(&pool, NOBODY, i1, "任意").await;
    assert_eq!(resp.status(), 403, "非 admin 无 terminate 动作应 403");

    cleanup_flow(&pool, "FLOW-TERMINATE-B").await;
}

#[tokio::test]
async fn non_admin_with_terminate_grant_allowed() {
    let pool = connect_test_db().await;
    setup_test_schema(&pool).await.unwrap();
    grant_terminate_to_operator(&pool).await;

    let (n1, _, _) = make_flow(&pool, "FLOW-TERMINATE-C").await;
    let i1 = insert_instance(&pool, n1, M1, None).await;

    let resp = call_terminate(&pool, OPERATOR, i1, "越权发起").await;
    assert!(
        resp.status().is_success(),
        "持 terminate 动作的非 admin 应放行: {}",
        resp.status()
    );
    assert_eq!(
        instance_status(&pool, i1).await.as_deref(),
        Some("cancelled")
    );

    cleanup_flow(&pool, "FLOW-TERMINATE-C").await;
}

#[tokio::test]
async fn terminal_root_and_empty_reason_rejected() {
    let pool = connect_test_db().await;
    setup_test_schema(&pool).await.unwrap();
    grant_user_access(&pool, ADMIN, "approval_instances", &["approve"])
        .await
        .unwrap();

    let (n1, _, _) = make_flow(&pool, "FLOW-TERMINATE-D").await;
    let i1 = insert_instance(&pool, n1, M1, None).await;

    // 空 reason
    let resp = call_terminate(&pool, ADMIN, i1, "  ").await;
    assert_eq!(resp.status(), 400, "空 reason 应 400");

    // 先终止 → 已终态再终止 400
    let resp = call_terminate(&pool, ADMIN, i1, "终止").await;
    assert!(resp.status().is_success());
    let resp = call_terminate(&pool, ADMIN, i1, "再终止").await;
    assert_eq!(resp.status(), 400, "已终态根实例应 400");

    cleanup_flow(&pool, "FLOW-TERMINATE-D").await;
}
