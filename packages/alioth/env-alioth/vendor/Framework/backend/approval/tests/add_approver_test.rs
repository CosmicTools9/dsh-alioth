//! 运行期追加审批人 — `POST /approval-instances/{id}/add-approver` 集成测试
//!
//! 覆盖（`openspec/specs/approval-engine` :: runtime-add-approver）：
//! - andSign 节点追加后创建必须审批的兄弟实例（fk_operator=目标、fk_previous=被追加实例、实体/发起人继承）
//! - 追加后节点等待全员终态（追加人未通过 ⇒ 不推进）
//! - 幂等：同节点同目标重复追加 ⇒ created=false + 既有实例
//! - orSign 节点 ⇒ 409（追加无法构成必须通过语义）
//! - 轨迹：`zc_id_deta-opinion` notice=`审批加签人`、`ak_addition` 载目标
//!
//! 共享库 ⇒ 串行：`cargo test --test add_approver_test -- --test-threads=1`

mod common;

use ::common::testing::connect_test_db;
use actix_web::{dev::Service, test, web, App, HttpMessage};
use approval::handlers;
use serde_json::{json, Value};
use sqlx::PgPool;

use common::{grant_scoped_access, grant_user_access, setup_test_schema, wire_approval_node};

struct NodeSpec {
    code: &'static str,
    node_type: &'static str,
    next: Vec<i64>,
}

/// 构造流程（节点=操作；`zc_id_proc-approve` + 每节点 operation/rr 桥/rro）。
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

/// 首节点实例（发起人=actor；`tpl_id` = operation 行 ⇒ 与操作定义行区分）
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

/// 节点实例（排除操作定义行：`tpl_id IS NULL`）：(id, fk_operator)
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

/// 起服务（审批上下文注入 + 可选 messaging）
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

async fn call_add_approver(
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
                common::noop_messaging::NoopMessaging::default(),
            )
                as std::sync::Arc<dyn ::common::messaging::MessagingService>))
            .service(
                web::scope("/test")
                    .wrap_fn(move |req, srv| {
                        req.extensions_mut().insert(ctx.clone());
                        srv.call(req)
                    })
                    .configure(handlers::add_approver::register),
            ),
    )
    .await;
    let req = test::TestRequest::post()
        .uri(&format!(
            "/test/approval-instances/{}/add-approver",
            instance_id
        ))
        .set_json(json!({ "target_id": target_id, "opinion": "请一并审批" }))
        .to_request();
    test::call_service(&app, req).await
}

const APP: i64 = 3101;
const M1: i64 = 3102;
const M2: i64 = 3103;
const M3: i64 = 3104;

/// 构造 andSign 流程并推进到会签节点，返回（会签节点 op id，M1 实例 id，会签实例 id 列表）
async fn setup_and_sign_flow(pool: &PgPool, code: &str) -> (i64, i64, Vec<(i64, Option<i64>)>) {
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
    let n2 = add_approve_node(pool, flow, "N2", &[M1, M2], "and_sign").await;
    let end = add_approve_node(pool, flow, "N3", &[], "sequential").await;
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
    sqlx::query(
        r#"UPDATE isahl.zc_id_process_rr_operation
           SET "next-ops" = $2::jsonb WHERE ref_left = $1 AND ref_right = $3"#,
    )
    .bind(flow)
    .bind(json!([]))
    .bind(end)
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
    assert_eq!(insts.len(), 2, "会签节点应建 2 个实例");
    (n2, start_inst, insts)
}

/// 清理本用例夹具：**不清理会让共享库的「最近 20 条」窗口被新实例挤占**，
/// 使其他用例（如 enriched todo scope）看不见自己的夹具实例。
async fn cleanup_flow(pool: &PgPool, flow_code: &str, extra_users: &[i64]) {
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
            r#"SELECT ref_right FROM isahl."zc_id_process_rr_operation" WHERE ref_left = $1"#,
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
            r#"DELETE FROM isahl."zc_id_process_rr_operation" WHERE ref_left = $1"#,
            flow_id
        );
        let _ = ::common::testing::cleanup_exec!(
            pool,
            r#"DELETE FROM isahl."zc_id_proc-approve" WHERE id = $1"#,
            flow_id
        );
    }
    for uid in extra_users {
        let _ = ::common::testing::cleanup_exec!(
            pool,
            "DELETE FROM isahl_auth.ngac_user_rr_attribute WHERE fk_user = $1",
            uid
        );
        let _ = ::common::testing::cleanup_exec!(
            pool,
            "DELETE FROM isahl_auth.auth_users WHERE id = $1",
            uid
        );
    }
}

#[tokio::test]
async fn add_approver_creates_required_sibling_and_gates_advance() {
    let pool = connect_test_db().await;
    setup_test_schema(&pool).await.unwrap();
    for u in [APP, M1, M2, M3] {
        grant_user_access(&pool, u, "approval_instances", &["approve"])
            .await
            .unwrap();
    }

    let (n2, _start, insts) = setup_and_sign_flow(&pool, "FLOW-ADD-APPROVER-A").await;
    let m1_inst = insts.iter().find(|(_, op)| *op == Some(M1)).unwrap().0;

    let resp = call_add_approver(&pool, M1, m1_inst, M3).await;
    assert!(
        resp.status().is_success(),
        "add-approver 失败: {}",
        resp.status()
    );
    let body: Value = test::read_body_json(resp).await;
    let new_id: i64 = body["data"]["instanceId"]
        .as_str()
        .expect("instanceId 字符串化")
        .parse()
        .unwrap();
    assert_eq!(body["data"]["created"], json!(true));
    assert_eq!(body["data"]["nodeMode"], json!("and_sign"));

    // 兄弟实例：同节点、fk_operator=M3、fk_previous=被追加实例、发起人继承
    let row: (Option<i64>, Option<i64>, Option<i64>) = sqlx::query_as(
        r#"SELECT fk_operator, fk_previous, fk_subject FROM isahl."zc_id_oper-approve" WHERE id = $1"#,
    )
    .bind(new_id)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(row.0, Some(M3));
    assert_eq!(row.1, Some(m1_inst), "fk_previous 应指向被追加实例");
    assert_eq!(row.2, Some(APP), "fk_subject 应继承发起人");
    assert_eq!(node_instances(&pool, n2).await.len(), 3);

    // 轨迹：notice=审批加签人，ak_addition 载目标
    let (notice, addition): (String, Option<Vec<i64>>) = sqlx::query_as(
        r#"SELECT notice, ak_addition FROM isahl."zc_id_deta-opinion"
           WHERE fk_list = $1 AND notice = '审批加签人' ORDER BY created_at DESC LIMIT 1"#,
    )
    .bind(m1_inst)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(notice, "审批加签人");
    assert_eq!(addition, Some(vec![M3]));

    // 门控：既有审批人全部通过后，仍须追加人通过才推进
    for (inst, op) in node_instances(&pool, n2).await {
        if op == Some(M3) {
            continue;
        }
        let r = call_approve(&pool, op.unwrap(), inst).await;
        assert!(r.status().is_success());
    }
    let still_pending: i64 = sqlx::query_scalar(
        r#"SELECT count(*) FROM isahl."zc_id_oper-approve" oa
           JOIN isahl.zc_id_operation_rr_event oe ON oe.ref_left = oa.id AND oe.deleted_at IS NULL
           JOIN isahl."zc_id_even-approve" t ON t.id = oe.ref_right
           WHERE oa.id = $1 AND NOT EXISTS (
               SELECT 1 FROM isahl."zc_id_lifecycle_r_primary-status" ls
               JOIN isahl."zc_id_stus-approve" s ON s.id = ls.ref_right
               WHERE ls.ref_left = oa.id AND ls.deleted_at IS NULL
                 AND s.code IN ('approved','rejected','withdrawn','cancelled','abstained'))"#,
    )
    .bind(new_id)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(still_pending, 1, "追加人在途 ⇒ 节点不得推进（兄弟仍在途）");

    let r = call_approve(&pool, M3, new_id).await;
    assert!(r.status().is_success());
    let terminal: Option<String> = sqlx::query_scalar(
        r#"SELECT s.code FROM isahl."zc_id_lifecycle_r_primary-status" ls
           JOIN isahl."zc_id_stus-approve" s ON s.id = ls.ref_right
           WHERE ls.ref_left = $1 AND ls.deleted_at IS NULL ORDER BY ls.created_at DESC LIMIT 1"#,
    )
    .bind(new_id)
    .fetch_optional(&pool)
    .await
    .unwrap();
    assert_eq!(
        terminal.as_deref(),
        Some("approved"),
        "追加人通过后节点推进"
    );
}

#[tokio::test]
async fn add_approver_is_idempotent() {
    let pool = connect_test_db().await;
    setup_test_schema(&pool).await.unwrap();
    for u in [APP, M1, M2, M3] {
        grant_user_access(&pool, u, "approval_instances", &["approve"])
            .await
            .unwrap();
    }

    let (n2, _start, insts) = setup_and_sign_flow(&pool, "FLOW-ADD-APPROVER-B").await;
    let m1_inst = insts.iter().find(|(_, op)| *op == Some(M1)).unwrap().0;

    let first: Value = test::read_body_json(call_add_approver(&pool, M1, m1_inst, M3).await).await;
    let first_id = first["data"]["instanceId"].as_str().unwrap().to_string();

    let second: Value = test::read_body_json(call_add_approver(&pool, M1, m1_inst, M3).await).await;
    assert_eq!(second["data"]["created"], json!(false));
    assert_eq!(second["data"]["instanceId"].as_str().unwrap(), first_id);
    assert_eq!(node_instances(&pool, n2).await.len(), 3, "不得重复创建");

    cleanup_flow(&pool, "FLOW-ADD-APPROVER-B", &[]).await;
}

#[tokio::test]
async fn add_approver_rejects_or_sign_node() {
    let pool = connect_test_db().await;
    setup_test_schema(&pool).await.unwrap();
    for u in [APP, M1, M2, M3] {
        grant_user_access(&pool, u, "approval_instances", &["approve"])
            .await
            .unwrap();
    }

    let (flow, ids) = make_flow(
        &pool,
        "FLOW-ADD-APPROVER-C",
        &[NodeSpec {
            code: "N1",
            node_type: "approve",
            next: vec![],
        }],
    )
    .await;
    let n2 = add_approve_node(&pool, flow, "N2", &[M1, M2], "or_sign").await;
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

    let start_inst = create_first_instance(&pool, ids[0], APP).await;
    assert!(call_approve(&pool, APP, start_inst)
        .await
        .status()
        .is_success());
    let insts = node_instances(&pool, n2).await;
    let m1_inst = insts.iter().find(|(_, op)| *op == Some(M1)).unwrap().0;

    let resp = call_add_approver(&pool, M1, m1_inst, M3).await;
    assert_eq!(resp.status(), 409, "or_sign 节点必须拒绝追加");
    let body: Value = test::read_body_json(resp).await;
    let msg = body.to_string();
    assert!(msg.contains("transfer"), "错误消息应指明替代端点: {msg}");
    assert_eq!(node_instances(&pool, n2).await.len(), 2, "拒绝时不建实例");

    cleanup_flow(&pool, "FLOW-ADD-APPROVER-C", &[]).await;
}

/// 授权面：无 approval_instances.approve 授权 ⇒ 403（MUST NOT 仅凭登录放行）；
/// 限定授权（非 admin、仅该资源类型）⇒ 200 且创建实例。
#[tokio::test]
async fn add_approver_requires_approval_grant() {
    let pool = connect_test_db().await;
    setup_test_schema(&pool).await.unwrap();
    for u in [APP, M1, M2, M3] {
        grant_user_access(&pool, u, "approval_instances", &["approve"])
            .await
            .unwrap();
    }
    let (_, _, insts) = setup_and_sign_flow(&pool, "FLOW-ADD-APPROVER-D").await;
    let m1_inst = insts.iter().find(|(_, op)| *op == Some(M1)).unwrap().0;

    // 未授权用户：共享测试库跨 run 累积授权 ⇒ 必须用本次 run 新建的唯一账号
    // （固定 id 会在上一轮被 grant_scoped_access 授权而令负例失真）
    let outsider = common::test_code("outsider")
        .bytes()
        .fold(0i64, |acc, b| acc.wrapping_mul(131).wrapping_add(b as i64))
        .abs()
        .max(10_000_000);
    let resp = call_add_approver(&pool, outsider, m1_inst, M3).await;
    assert_eq!(resp.status(), 403, "无授权必须 403");

    // 限定授权（非 admin、仅 approval_instances.approve）后放行
    grant_scoped_access(&pool, outsider, "approval_instances", &["approve"])
        .await
        .unwrap();
    let resp = call_add_approver(&pool, outsider, m1_inst, M3).await;
    assert!(
        resp.status().is_success(),
        "限定授权后应放行: {}",
        resp.status()
    );
    let body: Value = test::read_body_json(resp).await;
    assert_eq!(body["data"]["created"], json!(true));

    cleanup_flow(&pool, "FLOW-ADD-APPROVER-D", &[outsider]).await;
}
