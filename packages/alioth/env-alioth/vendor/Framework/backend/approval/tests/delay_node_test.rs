//! delay 节点 run/resume 协议集成测试（add-flow-node-run-resume-protocol 2C）：
//! - run 相停驻：后继审批实例 MUST NOT 创建，gate 操作行落 TimerFired job 记录
//! - 到期扫描续推：resumeAt 过期 ⇒ resume_due_delays 扇出后继；重复扫描幂等
//! - 统一入口幂等：同 TimerFired 事件重复投递 ⇒ AlreadyProcessed
//! - configSchema：缺 delaySeconds / 越界 ⇒ 发布 400

use ::common::event_bus::{DomainEventBus, InMemoryEventBus};
use ::common::testing::connect_test_db;
use actix_web::{dev::Service as _, test, web, App, HttpMessage};
use approval::handlers;
use serde_json::{json, Value};
use sqlx::PgPool;
use std::sync::Arc;
mod common;
use common::{grant_user_access, setup_test_schema};

const USER_ID: i64 = 425103;

macro_rules! build_app {
    ($pool:expr, $bus:expr) => {{
        let ctx =
            ::common::context::RequestContext::with_username(USER_ID, "dl@test.local", "dl-test");
        test::init_service(
            App::new()
                .app_data(web::Data::new($pool.clone()))
                .app_data(web::Data::new($bus))
                .service(
                    web::scope("/test")
                        .wrap_fn(move |req, srv| {
                            req.extensions_mut().insert(ctx.clone());
                            srv.call(req)
                        })
                        .configure(handlers::publish::register)
                        .configure(handlers::initiate::register),
                ),
        )
        .await
    }};
}

macro_rules! post_json {
    ($app:expr, $uri:expr, $body:expr) => {{
        let resp = test::call_service(
            $app,
            test::TestRequest::post()
                .uri($uri)
                .set_json($body)
                .to_request(),
        )
        .await;
        let status: u16 = resp.status().as_u16();
        let body: Value = test::read_body_json(resp).await;
        (status, body)
    }};
}

async fn seed_scope(pool: &PgPool) -> (i64, i64) {
    // 坐标三元组（§6.12 声明即必须）：值经 ontology_binding 解析 code→ZUID，禁硬编码 ZUID
    let (dk_scene, dk_factor, dk_function) = ontology_binding::resolve(pool, ("JE", "FMA", "↓_CH"))
        .await
        .unwrap();
    let scope_id: i64 = sqlx::query_scalar(
        r#"INSERT INTO isahl."zc_id_task-commission" (id, notice, _t_, created_by_id, dk_scene, dk_factor, dk_function)
           VALUES (isahl.gen_next_zuid(), 'delay节点-任务委派', 'scope-definition', 1, $1, $2, $3)
           RETURNING id"#,
    )
    .bind(dk_scene)
    .bind(dk_factor)
    .bind(dk_function)
    .fetch_one(pool)
    .await
    .unwrap();
    let entity_id: i64 = sqlx::query_scalar(
        r#"INSERT INTO isahl."zc_id_task-commission" (id, notice, code, created_by_id, _f_, _t_, dk_scene, dk_factor, dk_function)
           VALUES (isahl.gen_next_zuid(), 'delay节点-委派实体', 'DL-VIP', 1, '实现', '范例', $1, $2, $3)
           RETURNING id"#,
    )
    .bind(dk_scene)
    .bind(dk_factor)
    .bind(dk_function)
    .fetch_one(pool)
    .await
    .unwrap();
    (scope_id, entity_id)
}

async fn create_flow(pool: &PgPool, code: &str, ctx_id: i64, graph: &Value) -> i64 {
    // 坐标三元组（§6.12 声明即必须）：值经 ontology_binding 解析 code→ZUID，禁硬编码 ZUID
    let (dk_scene, dk_factor, dk_function) = ontology_binding::resolve(pool, ("JC", "FTA", "↑_NA"))
        .await
        .unwrap();
    let flow_id: i64 = sqlx::query_scalar(
        r#"INSERT INTO isahl."zc_id_proc-approve" (notice, meta, code, created_by_id, _f_, _t_, dk_scene, dk_factor, dk_function)
           VALUES ($1, $2::jsonb, $3, 1, '实现', '范例', $4, $5, $6) RETURNING id"#,
    )
    .bind(format!("delay流程-{code}"))
    .bind(graph.to_string())
    .bind(code)
    .bind(dk_scene)
    .bind(dk_factor)
    .bind(dk_function)
    .fetch_one(pool)
    .await
    .unwrap();
    sqlx::query(
        r#"INSERT INTO isahl."zc_id_process_rr_context"
           (ref_left, ref_right, code, notice, created_by_id)
           VALUES ($1, $2, 'bind-context', '流程上下文绑定', 1)"#,
    )
    .bind(flow_id)
    .bind(ctx_id)
    .execute(pool)
    .await
    .unwrap();
    flow_id
}

async fn instance_total(pool: &PgPool, flow_id: i64) -> i64 {
    sqlx::query_scalar(
        r#"SELECT COUNT(*) FROM isahl."zc_id_oper-approve" oa
           JOIN isahl."zc_id_operation_rr_event" oe ON oe.ref_left = oa.id AND oe.deleted_at IS NULL
           WHERE oa.deleted_at IS NULL AND oa.tpl_id IS NOT NULL
             AND oe.ref_right IN (
               SELECT oe2.ref_right FROM isahl."zc_id_operation_rr_event" oe2
               JOIN isahl."zc_id_process_rr_operation" rro
                 ON rro.ref_right = oe2.ref_left AND rro.deleted_at IS NULL
               WHERE rro.ref_left = $1 AND oe2.deleted_at IS NULL
             )"#,
    )
    .bind(flow_id)
    .fetch_one(pool)
    .await
    .unwrap()
}

/// delay 节点的 gate 操作行（meta.jobs 承载 delay job 记录）。
async fn delay_gate_row(pool: &PgPool, flow_id: i64) -> Option<(i64, Option<String>)> {
    sqlx::query_as(
        r#"SELECT o.id, o.meta->'jobs'->'jobs'->0->>'resumeAt'
           FROM isahl.zc_id_operation o
           WHERE o.tpl_id = (
                     SELECT ref_right FROM isahl.zc_id_process_rr_operation
                      WHERE ref_left = $1 AND code = 'd' AND deleted_at IS NULL
                      ORDER BY id LIMIT 1)
             AND o.deleted_at IS NULL
             AND o.meta->'jobs'->'jobs'->0->>'nodeType' = 'delay'"#,
    )
    .bind(flow_id)
    .fetch_optional(pool)
    .await
    .unwrap()
}

#[tokio::test]
async fn delay_suspends_then_timer_fires_resumes_exactly_once() {
    let pool = connect_test_db().await;
    setup_test_schema(&pool).await.unwrap();
    grant_user_access(&pool, USER_ID, "approval_instances", &["approve"])
        .await
        .unwrap();
    let bus: Arc<dyn DomainEventBus> = Arc::new(InMemoryEventBus::new());
    let app = build_app!(pool, bus.clone());
    let (scope_id, entity_id) = seed_scope(&pool).await;

    let graph = json!({
        "version": 1,
        "nodes": [
            {"id": "s", "type": "start", "label": "开始", "drive": "event", "eventLeaf": "zc_id_even-accident", "next": [{"to": 1}]},
            {"id": "d", "type": "delay", "label": "延时", "delaySeconds": 3600, "next": [{"to": 2}]},
            {"id": "a", "type": "approval", "label": "后继审批", "mode": "or_sign", "next": [{"to": 3}]},
            {"id": "e", "type": "end", "label": "结束", "statementLeaf": "zc_id_stat-inspection"}
        ]
    });
    let code = format!(
        "DL-{}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    );
    let pf = create_flow(&pool, &code, scope_id, &graph).await;
    let (s, b) = post_json!(
        &app,
        &format!("/test/approval-flows/{pf}/publish"),
        json!({})
    );
    assert_eq!(s, 200, "publish: {b}");
    let (s, b) = post_json!(
        &app,
        &format!("/test/approval-flows/{pf}/initiate"),
        json!({"entity_table": "zc_id_task-commission", "entity_id": entity_id})
    );
    assert_eq!(s, 200, "initiate: {b}");

    // run 相停驻：后继审批实例 MUST NOT 创建；job 记录已落（resumeAt 未来时刻）
    assert_eq!(
        instance_total(&pool, pf).await,
        0,
        "delay 停驻 ⇒ 后继无实例"
    );
    let (gate_id, resume_at) = delay_gate_row(&pool, pf)
        .await
        .expect("delay gate 操作行应携带 job 记录");
    assert!(resume_at.is_some(), "resumeAt 应物化");

    // 未到期 ⇒ 扫描器零推进
    let advanced = approval::flow_delay::resume_due_delays(&pool, Some(&bus))
        .await
        .unwrap();
    assert_eq!(advanced, 0, "未到期 MUST NOT 续推");

    // 到期（resumeAt 置过去）⇒ 扫描器续推后继
    sqlx::query(
        r#"UPDATE isahl.zc_id_operation
           SET meta = jsonb_set(meta, '{jobs,jobs,0,resumeAt}',
                 to_jsonb('2020-01-01T00:00:00+00:00'::text))
           WHERE id = $1"#,
    )
    .bind(gate_id)
    .execute(&pool)
    .await
    .unwrap();
    let advanced = approval::flow_delay::resume_due_delays(&pool, Some(&bus))
        .await
        .unwrap();
    assert_eq!(advanced, 1, "到期 ⇒ 续推一次");
    assert_eq!(instance_total(&pool, pf).await, 1, "后继审批实例已创建");

    // 重复扫描幂等：事件键已登记 ⇒ MUST NOT 二次推进
    let advanced2 = approval::flow_delay::resume_due_delays(&pool, Some(&bus))
        .await
        .unwrap();
    assert_eq!(advanced2, 0, "重复扫描 MUST NOT 二次推进");
    assert_eq!(instance_total(&pool, pf).await, 1);

    // 统一入口幂等：同 TimerFired 直接重复投递 ⇒ AlreadyProcessed
    let outcome = approval::resume::resume_flow_from_event(
        &pool,
        approval::resume::ResumeEvent::TimerFired {
            gate_operation_id: gate_id,
        },
        Some(&bus),
    )
    .await
    .unwrap();
    assert_eq!(
        outcome,
        approval::resume::ResumeOutcome::AlreadyProcessed,
        "同事件重复投递 MUST NOT 二次推进"
    );
    assert_eq!(instance_total(&pool, pf).await, 1);
}

#[tokio::test]
async fn delay_config_schema_rejects_missing_and_out_of_range() {
    let pool = connect_test_db().await;
    setup_test_schema(&pool).await.unwrap();
    let bus: Arc<dyn DomainEventBus> = Arc::new(InMemoryEventBus::new());
    let app = build_app!(pool, bus.clone());
    let (scope_id, _) = seed_scope(&pool).await;

    let missing = json!({
        "version": 1,
        "nodes": [
            {"id": "s", "type": "start", "label": "开始", "drive": "event", "eventLeaf": "zc_id_even-accident", "next": [{"to": 1}]},
            {"id": "d", "type": "delay", "label": "延时", "next": [{"to": 2}]},
            {"id": "e", "type": "end", "label": "结束", "statementLeaf": "zc_id_stat-inspection"}
        ]
    });
    let c1 = create_flow(
        &pool,
        &format!("DLM-{}", std::process::id()),
        scope_id,
        &missing,
    )
    .await;
    let (s, b) = post_json!(
        &app,
        &format!("/test/approval-flows/{c1}/publish"),
        json!({})
    );
    assert_eq!(s, 400, "缺 delaySeconds MUST 发布拒绝: {b}");
    assert!(
        b.to_string().contains("delaySeconds"),
        "错误应点名配置字段: {b}"
    );

    let oob = json!({
        "version": 1,
        "nodes": [
            {"id": "s", "type": "start", "label": "开始", "drive": "event", "eventLeaf": "zc_id_even-accident", "next": [{"to": 1}]},
            {"id": "d", "type": "delay", "label": "延时", "delaySeconds": 86401, "next": [{"to": 2}]},
            {"id": "e", "type": "end", "label": "结束", "statementLeaf": "zc_id_stat-inspection"}
        ]
    });
    let c2 = create_flow(
        &pool,
        &format!("DLO-{}", std::process::id()),
        scope_id,
        &oob,
    )
    .await;
    let (s, b) = post_json!(
        &app,
        &format!("/test/approval-flows/{c2}/publish"),
        json!({})
    );
    assert_eq!(s, 400, "delaySeconds=86401 越界 MUST 发布拒绝: {b}");
}
