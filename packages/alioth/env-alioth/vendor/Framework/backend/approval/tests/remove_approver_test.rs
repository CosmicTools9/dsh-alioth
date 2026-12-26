//! 运行期减签 — `POST /approval-instances/{id}/remove-approver` 集成测试
//!
//! 覆盖（`openspec/specs/approval-engine` :: runtime-remove-approver）：
//! - andSign 节点减签：目标实例转 cancelled + 轨迹意见行（notice=`审批减签人`）
//! - 减签后剩余兄弟 approve ⇒ 节点门控放行（全节点无在途实例）
//! - 对照：未减签时会签门控保持（兄弟在途 ⇒ 不清空在途集合）
//! - orSign 节点减发布快照实例 ⇒ 409（指引 transfer）
//! - orSign 节点减运行期加签产物（fk_previous 同节点）⇒ 放行
//! - 减自身 ⇒ 400（指引 withdraw）；目标无在途实例 ⇒ 400
//!
//! 共享库 ⇒ 串行：`cargo test --test remove_approver_test -- --test-threads=1`

mod common;

use ::common::testing::connect_test_db;
use actix_web::{dev::Service, test, web, App, HttpMessage};
use approval::handlers;
use serde_json::{json, Value};
use sqlx::PgPool;

use common::{grant_user_access, setup_test_schema, wire_approval_node};

struct NodeSpec {
    code: &'static str,
    node_type: &'static str,
    next: Vec<i64>,
}

async fn make_flow(pool: &PgPool, flow_code: &str, nodes: &[NodeSpec]) -> (i64, Vec<i64>) {
    let (dk_scene, dk_factor, dk_function) =
        ontology_binding::resolve(&pool.clone(), ("JC", "FTA", "↑_NA"))
            .await
            .unwrap();
    let flow_id: i64 = sqlx::query_scalar(
        r#"INSERT INTO isahl."zc_id_proc-approve" (id, notice, code, comments, created_by_id, dk_scene, dk_factor, dk_function)
           VALUES (isahl.gen_next_zuid(), $1, $2, 'test', 1, $3, $4, $5)
           RETURNING id"#,
    )
    .bind(flow_code)
    .bind(flow_code)
    .bind(dk_scene)
    .bind(dk_factor)
    .bind(dk_function)
    .fetch_one(pool)
    .await
    .unwrap();

    let mut ids = Vec::new();
    for spec in nodes {
        let op_id = add_node(pool, flow_id, spec.code, spec.node_type).await;
        sqlx::query(
            r#"UPDATE isahl.zc_id_process_rr_operation
               SET "next-ops" = $2::jsonb WHERE ref_left = $1 AND ref_right = $3"#,
        )
        .bind(flow_id)
        .bind(json!(spec.next))
        .bind(op_id)
        .execute(pool)
        .await
        .unwrap();
        ids.push(op_id);
    }
    (flow_id, ids)
}

async fn add_node(pool: &PgPool, flow_id: i64, code: &str, node_type: &str) -> i64 {
    let (even_dk_scene, even_dk_factor, even_dk_function) =
        ontology_binding::resolve(&pool.clone(), ("JC", "FTA", "↑_NA"))
            .await
            .unwrap();
    let template_id: i64 = sqlx::query_scalar(
        r#"INSERT INTO isahl."zc_id_appr-process"
                   (notice, created_by_id, code, comments, _t_, dk_scene, dk_factor, dk_function)
           VALUES ($1, 1, $2, $3, 'flow-context', $4, $5, $6)
           RETURNING id"#,
    )
    .bind(code)
    .bind(code)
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
           VALUES ($1, $2, 1, '实现', '范例', $3, $4, $5) RETURNING id"#,
    )
    .bind(code)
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
           VALUES (isahl.gen_next_uid(494), $1, $2, $3, $4, '[]'::jsonb, 1)"#,
    )
    .bind(code)
    .bind(flow_id)
    .bind(op_id)
    .bind(node_type)
    .execute(pool)
    .await
    .unwrap();
    op_id
}

async fn add_approve_node(
    pool: &PgPool,
    flow_id: i64,
    code: &str,
    assignees: &[i64],
    sign_mode: &str,
) -> i64 {
    let op = add_node(pool, flow_id, code, "approve").await;
    wire_approval_node(pool, op, assignees, sign_mode)
        .await
        .unwrap();
    op
}

/// 首节点实例（发起人=actor）
async fn create_first_instance(pool: &PgPool, node_id: i64, actor: i64) -> i64 {
    let (dk_scene, dk_factor, dk_function) = ontology_binding::resolve(pool, ("JE", "FTA", "↓_EZ"))
        .await
        .unwrap();
    let instance_id: i64 = sqlx::query_scalar(
        r#"INSERT INTO isahl."zc_id_oper-approve"
           (id, notice, code, fk_subject, fk_operator, comments, created_by_id, tpl_id, _f_, _t_,
            dk_scene, dk_factor, dk_function)
           VALUES (isahl.gen_next_zuid(), '发起', 'START', $1, $1, NULL, $1, $2, '实现', '实例', $3, $4, $5)
           RETURNING id"#,
    )
    .bind(actor)
    .bind(node_id)
    .bind(dk_scene)
    .bind(dk_factor)
    .bind(dk_function)
    .fetch_one(pool)
    .await
    .unwrap();
    let template: i64 = sqlx::query_scalar(
        r#"SELECT oe.ref_right FROM isahl.zc_id_operation_rr_event oe
           WHERE oe.ref_left = $1 AND oe.deleted_at IS NULL ORDER BY oe.created_at LIMIT 1"#,
    )
    .bind(node_id)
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

/// 运行期加签产物形态的节点实例（fk_previous 指向同节点实例；legacy/加签面同形）
async fn create_runtime_added_instance(
    pool: &PgPool,
    node_id: i64,
    operator: i64,
    prev_instance: i64,
    subject: i64,
) -> i64 {
    let (dk_scene, dk_factor, dk_function) = ontology_binding::resolve(pool, ("JE", "FTA", "↓_EZ"))
        .await
        .unwrap();
    let instance_id: i64 = sqlx::query_scalar(
        r#"INSERT INTO isahl."zc_id_oper-approve"
           (id, notice, code, fk_subject, fk_operator, fk_previous, comments, created_by_id, tpl_id, _f_, _t_,
            dk_scene, dk_factor, dk_function)
           VALUES (isahl.gen_next_zuid(), '追加', 'ADD', $1, $2, $3, NULL, $2, $4, '实现', '实例', $5, $6, $7)
           RETURNING id"#,
    )
    .bind(subject)
    .bind(operator)
    .bind(prev_instance)
    .bind(node_id)
    .bind(dk_scene)
    .bind(dk_factor)
    .bind(dk_function)
    .fetch_one(pool)
    .await
    .unwrap();
    let template: i64 = sqlx::query_scalar(
        r#"SELECT oe.ref_right FROM isahl.zc_id_operation_rr_event oe
           WHERE oe.ref_left = $1 AND oe.deleted_at IS NULL ORDER BY oe.created_at LIMIT 1"#,
    )
    .bind(node_id)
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

/// 节点实例（排除操作定义行）：(id, fk_operator)
async fn node_instances(pool: &PgPool, node_id: i64) -> Vec<(i64, Option<i64>)> {
    let template: i64 = sqlx::query_scalar(
        r#"SELECT oe.ref_right FROM isahl.zc_id_operation_rr_event oe
           WHERE oe.ref_left = $1 AND oe.deleted_at IS NULL ORDER BY oe.created_at LIMIT 1"#,
    )
    .bind(node_id)
    .fetch_one(pool)
    .await
    .unwrap();
    sqlx::query_as(
        r#"SELECT oa.id, oa.fk_operator FROM isahl."zc_id_oper-approve" oa
           JOIN isahl.zc_id_operation_rr_event oe ON oe.ref_left = oa.id AND oe.ref_right = $1
           WHERE oa.deleted_at IS NULL AND oa.tpl_id IS NOT NULL
           ORDER BY oa.id"#,
    )
    .bind(template)
    .fetch_all(pool)
    .await
    .unwrap()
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

/// 节点在途实例数（无桥或非终态）
async fn pending_count_on_node(pool: &PgPool, node_id: i64) -> i64 {
    let template: i64 = sqlx::query_scalar(
        r#"SELECT oe.ref_right FROM isahl.zc_id_operation_rr_event oe
           WHERE oe.ref_left = $1 AND oe.deleted_at IS NULL ORDER BY oe.created_at LIMIT 1"#,
    )
    .bind(node_id)
    .fetch_one(pool)
    .await
    .unwrap();
    sqlx::query_scalar(
        r#"SELECT count(*) FROM isahl."zc_id_oper-approve" oa
           JOIN isahl.zc_id_operation_rr_event oe
             ON oe.ref_left = oa.id AND oe.ref_right = $1 AND oe.deleted_at IS NULL
           WHERE oa.deleted_at IS NULL AND oa.tpl_id IS NOT NULL
             AND NOT EXISTS (
                 SELECT 1 FROM isahl."zc_id_lifecycle_r_primary-status" ls
                 JOIN isahl."zc_id_stus-approve" s ON s.id = ls.ref_right
                 WHERE ls.ref_left = oa.id AND ls.deleted_at IS NULL
                   AND s.code IN ('approved','rejected','withdrawn','cancelled','abstained'))"#,
    )
    .bind(template)
    .fetch_one(pool)
    .await
    .unwrap()
}

async fn call_approve(
    pool: &PgPool,
    actor: i64,
    instance_id: i64,
) -> actix_web::dev::ServiceResponse {
    let ctx = ::common::context::RequestContext::with_username(actor, "actor@test", "actor");
    let app = test::init_service(
        App::new()
            .app_data(web::Data::new(pool.clone()))
            .app_data(web::Data::new(std::sync::Arc::new(
                ::common::event_bus::InMemoryEventBus::new(),
            )
                as std::sync::Arc<dyn ::common::event_bus::DomainEventBus>))
            .service(
                web::scope("/test")
                    .wrap_fn(move |req, srv| {
                        req.extensions_mut().insert(ctx.clone());
                        srv.call(req)
                    })
                    .configure(handlers::approve_reject::register),
            ),
    )
    .await;
    let req = test::TestRequest::post()
        .uri(&format!("/test/approval-instances/{}/approve", instance_id))
        .set_json(json!({ "opinion": "同意" }))
        .to_request();
    test::call_service(&app, req).await
}

async fn call_remove_approver(
    pool: &PgPool,
    actor: i64,
    instance_id: i64,
    target_id: i64,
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
                    .configure(handlers::remove_approver::register),
            ),
    )
    .await;
    let req = test::TestRequest::post()
        .uri(&format!(
            "/test/approval-instances/{}/remove-approver",
            instance_id
        ))
        .set_json(json!({ "target_id": target_id, "opinion": "误加，移除" }))
        .to_request();
    test::call_service(&app, req).await
}

const APP: i64 = 4201;
const M1: i64 = 4202;
const M2: i64 = 4203;
const M3: i64 = 4204;

/// 构造「首节点 → 会签/或签节点 N2」流程并推进，返回 (N2 op id, N2 实例列表)
async fn setup_flow_with_node(
    pool: &PgPool,
    code: &str,
    sign_mode: &str,
) -> (i64, Vec<(i64, Option<i64>)>) {
    let (flow, ids) = make_flow(
        pool,
        code,
        &[NodeSpec {
            code: "N1",
            node_type: "approve",
            next: vec![],
        }],
    )
    .await;
    let n2 = add_approve_node(pool, flow, "N2", &[M1, M2], sign_mode).await;
    sqlx::query(
        r#"UPDATE isahl.zc_id_process_rr_operation
           SET "next-ops" = $2::jsonb WHERE ref_left = $1 AND ref_right = $3"#,
    )
    .bind(flow)
    .bind(json!([n2]))
    .bind(ids[0])
    .execute(pool)
    .await
    .unwrap();

    let start_inst = create_first_instance(pool, ids[0], APP).await;
    let resp = call_approve(pool, APP, start_inst).await;
    assert!(
        resp.status().is_success(),
        "首节点 approve 失败: {}",
        resp.status()
    );
    let insts = node_instances(pool, n2).await;
    assert_eq!(insts.len(), 2, "节点应建 2 个实例");
    (n2, insts)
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
async fn remove_approver_cancels_target_and_lets_gate_pass() {
    let pool = connect_test_db().await;
    setup_test_schema(&pool).await.unwrap();
    for u in [APP, M1, M2, M3] {
        grant_user_access(&pool, u, "approval_instances", &["approve"])
            .await
            .unwrap();
    }

    let (n2, insts) = setup_flow_with_node(&pool, "FLOW-REMOVE-APPROVER-A", "and_sign").await;
    let m1_inst = insts.iter().find(|(_, op)| *op == Some(M1)).unwrap().0;
    let m2_inst = insts.iter().find(|(_, op)| *op == Some(M2)).unwrap().0;

    let resp = call_remove_approver(&pool, M1, m1_inst, M2).await;
    assert!(
        resp.status().is_success(),
        "remove-approver 失败: {}",
        resp.status()
    );
    let body: Value = test::read_body_json(resp).await;
    assert_eq!(
        body["data"]["removedInstanceId"].as_str().unwrap(),
        m2_inst.to_string()
    );
    assert_eq!(body["data"]["nodeMode"], json!("and_sign"));

    // 目标实例转 cancelled；操作实例不受影响
    assert_eq!(
        instance_status(&pool, m2_inst).await.as_deref(),
        Some("cancelled")
    );
    assert_eq!(instance_status(&pool, m1_inst).await, None);

    // 轨迹：notice=审批减签人，ak_addition 载被移除目标
    let (notice, addition): (String, Option<Vec<i64>>) = sqlx::query_as(
        r#"SELECT notice, ak_addition FROM isahl."zc_id_deta-opinion"
           WHERE fk_list = $1 AND notice = '审批减签人' ORDER BY created_at DESC LIMIT 1"#,
    )
    .bind(m1_inst)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(notice, "审批减签人");
    assert_eq!(addition, Some(vec![M2]));

    // 剩余兄弟 approve ⇒ 门控放行（节点无在途实例）
    let r = call_approve(&pool, M1, m1_inst).await;
    assert!(r.status().is_success(), "减签后 M1 审批应成功");
    assert_eq!(
        pending_count_on_node(&pool, n2).await,
        0,
        "减签 + M1 通过后节点应无在途实例（门控放行）"
    );

    cleanup_flow(&pool, "FLOW-REMOVE-APPROVER-A").await;
}

#[tokio::test]
async fn without_removal_and_sign_gate_holds() {
    let pool = connect_test_db().await;
    setup_test_schema(&pool).await.unwrap();
    for u in [APP, M1, M2, M3] {
        grant_user_access(&pool, u, "approval_instances", &["approve"])
            .await
            .unwrap();
    }

    let (_, insts) = setup_flow_with_node(&pool, "FLOW-REMOVE-APPROVER-B", "and_sign").await;
    let m1_inst = insts.iter().find(|(_, op)| *op == Some(M1)).unwrap().0;
    let m2_inst = insts.iter().find(|(_, op)| *op == Some(M2)).unwrap().0;

    let r = call_approve(&pool, M1, m1_inst).await;
    assert!(r.status().is_success());
    assert_eq!(
        instance_status(&pool, m2_inst).await,
        None,
        "未减签时兄弟不得被取消（会签门控保持）"
    );

    cleanup_flow(&pool, "FLOW-REMOVE-APPROVER-B").await;
}

#[tokio::test]
async fn remove_approver_rejects_published_assignee_on_or_sign() {
    let pool = connect_test_db().await;
    setup_test_schema(&pool).await.unwrap();
    for u in [APP, M1, M2, M3] {
        grant_user_access(&pool, u, "approval_instances", &["approve"])
            .await
            .unwrap();
    }

    let (_, insts) = setup_flow_with_node(&pool, "FLOW-REMOVE-APPROVER-C", "or_sign").await;
    let m1_inst = insts.iter().find(|(_, op)| *op == Some(M1)).unwrap().0;

    let resp = call_remove_approver(&pool, M1, m1_inst, M2).await;
    assert_eq!(resp.status(), 409, "orSign 减发布快照实例应 409");
    let body: Value = test::read_body_json(resp).await;
    let msg = body.to_string();
    assert!(msg.contains("transfer"), "应指引 transfer：{msg}");

    cleanup_flow(&pool, "FLOW-REMOVE-APPROVER-C").await;
}

#[tokio::test]
async fn remove_approver_allows_runtime_addition_on_or_sign() {
    let pool = connect_test_db().await;
    setup_test_schema(&pool).await.unwrap();
    for u in [APP, M1, M2, M3] {
        grant_user_access(&pool, u, "approval_instances", &["approve"])
            .await
            .unwrap();
    }

    let (n2, insts) = setup_flow_with_node(&pool, "FLOW-REMOVE-APPROVER-D", "or_sign").await;
    let m1_inst = insts.iter().find(|(_, op)| *op == Some(M1)).unwrap().0;
    // 运行期加签产物形态（fk_previous 指向同节点实例）
    let added = create_runtime_added_instance(&pool, n2, M3, m1_inst, APP).await;

    let resp = call_remove_approver(&pool, M1, m1_inst, M3).await;
    assert!(
        resp.status().is_success(),
        "orSign 减运行期加签产物应放行: {}",
        resp.status()
    );
    assert_eq!(
        instance_status(&pool, added).await.as_deref(),
        Some("cancelled")
    );

    cleanup_flow(&pool, "FLOW-REMOVE-APPROVER-D").await;
}

#[tokio::test]
async fn remove_approver_rejects_self_and_missing_target() {
    let pool = connect_test_db().await;
    setup_test_schema(&pool).await.unwrap();
    for u in [APP, M1, M2, M3] {
        grant_user_access(&pool, u, "approval_instances", &["approve"])
            .await
            .unwrap();
    }

    let (_, insts) = setup_flow_with_node(&pool, "FLOW-REMOVE-APPROVER-E", "and_sign").await;
    let m1_inst = insts.iter().find(|(_, op)| *op == Some(M1)).unwrap().0;

    // 减自身
    let resp = call_remove_approver(&pool, M1, m1_inst, M1).await;
    assert_eq!(resp.status(), 400, "减自身应 400（指引 withdraw）");

    // 目标无在途实例
    let resp = call_remove_approver(&pool, M1, m1_inst, M3).await;
    assert_eq!(resp.status(), 400, "目标无在途实例应 400");

    cleanup_flow(&pool, "FLOW-REMOVE-APPROVER-E").await;
}
