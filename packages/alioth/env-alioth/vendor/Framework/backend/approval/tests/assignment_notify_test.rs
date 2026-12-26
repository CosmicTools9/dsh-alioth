//! 待办生成事件 — ApprovalAssigned 发布契约测试
//!
//! 覆盖（`openspec/specs/approval-engine` :: assignment-notification）：
//! - 流转推进物化新节点实例 ⇒ 发布 ApprovalAssigned（instanceIds 与物化实例一致）
//! - 多实例节点（andSign）⇒ 单事件携带全部实例 id
//!
//! 消费方投递（assignment_notify → MessagingService）与 cc_notify 同构，
//! 通知投递契约由 action-notification-delivery 面覆盖；本文件锚定事件契约。
//!
//! 共享库 ⇒ 串行：`cargo test --test assignment_notify_test -- --test-threads=1`

mod common;

use ::common::testing::connect_test_db;
use actix_web::{dev::Service, test, web, App, HttpMessage};
use approval::handlers;
use serde_json::json;
use sqlx::PgPool;

use common::{grant_user_access, setup_test_schema, wire_approval_node};

const APP: i64 = 4701;
const M1: i64 = 4702;
const M2: i64 = 4703;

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

async fn node_instance_ids(pool: &PgPool, node_id: i64) -> Vec<i64> {
    let template: i64 = sqlx::query_scalar(
        r#"SELECT oe.ref_right FROM isahl.zc_id_operation_rr_event oe
           WHERE oe.ref_left = $1 AND oe.deleted_at IS NULL ORDER BY oe.created_at LIMIT 1"#,
    )
    .bind(node_id)
    .fetch_one(pool)
    .await
    .unwrap();
    sqlx::query_scalar(
        r#"SELECT oa.id FROM isahl."zc_id_oper-approve" oa
           JOIN isahl.zc_id_operation_rr_event oe ON oe.ref_left = oa.id AND oe.ref_right = $1
           WHERE oa.deleted_at IS NULL AND oa.tpl_id IS NOT NULL
           ORDER BY oa.id"#,
    )
    .bind(template)
    .fetch_all(pool)
    .await
    .unwrap()
}

#[tokio::test]
async fn advance_publishes_assignment_event_with_all_instances() {
    let pool = connect_test_db().await;
    setup_test_schema(&pool).await.unwrap();
    for u in [APP, M1, M2] {
        grant_user_access(&pool, u, "approval_instances", &["approve"])
            .await
            .unwrap();
    }

    // N1 → N2(and_sign M1/M2)
    let (flow, ids) = make_flow(
        &pool,
        "FLOW-ASSIGN-A",
        &[NodeSpec {
            code: "N1",
            node_type: "approve",
            next: vec![],
        }],
    )
    .await;
    let n2 = add_node(&pool, flow, "N2", "approve").await;
    wire_approval_node(&pool, n2, &[M1, M2], "and_sign")
        .await
        .unwrap();
    sqlx::query(
        r#"UPDATE isahl.zc_id_process_rr_operation
           SET "next-ops" = $2::jsonb WHERE ref_left = $1 AND ref_right = $3"#,
    )
    .bind(flow)
    .bind(json!([n2]))
    .bind(ids[0])
    .execute(&pool)
    .await
    .unwrap();

    let bus: std::sync::Arc<dyn ::common::event_bus::DomainEventBus> =
        std::sync::Arc::new(::common::event_bus::InMemoryEventBus::new());
    let mut rx = bus.subscribe("ApprovalAssigned").await.unwrap();

    // N1 approve → 推进物化 N2 双实例
    let ctx = ::common::context::RequestContext::with_username(APP, "actor@test", "actor");
    let app = test::init_service(
        App::new()
            .app_data(web::Data::new(pool.clone()))
            .app_data(web::Data::new(bus.clone()))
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
                    .configure(handlers::approve_reject::register),
            ),
    )
    .await;
    let start_inst = create_first_instance(&pool, ids[0], APP).await;
    let req = test::TestRequest::post()
        .uri(&format!("/test/approval-instances/{}/approve", start_inst))
        .set_json(json!({ "opinion": "同意" }))
        .to_request();
    let resp = test::call_service(&app, req).await;
    assert!(resp.status().is_success(), "首节点 approve 失败");

    // ApprovalAssigned 事件：instanceIds = N2 物化实例全集
    let event = tokio::time::timeout(std::time::Duration::from_secs(5), rx.recv())
        .await
        .expect("ApprovalAssigned 事件超时")
        .expect("事件通道未关闭");
    assert_eq!(event.event_type, "ApprovalAssigned");
    let got: Vec<String> = event
        .payload
        .get("instanceIds")
        .and_then(|v| v.as_array())
        .map(|a| {
            a.iter()
                .filter_map(|x| x.as_str().map(String::from))
                .collect()
        })
        .unwrap_or_default();
    let expected: Vec<String> = node_instance_ids(&pool, n2)
        .await
        .into_iter()
        .map(|i| i.to_string())
        .collect();
    assert_eq!(expected.len(), 2, "andSign 节点应物化 2 实例");
    assert_eq!(got, expected, "instanceIds 应与物化实例一致");
}
