//! 统一 resume 入口协议测试（add-flow-node-run-resume-protocol）：
//! - SubflowEnded 幂等登记：事件键已登记 ⇒ AlreadyProcessed，MUST NOT 二次推进
//! - 正常续推：Advanced → 父流程续推创建后继实例；重复投递经 ended 旗标跳过
//! - 未知 job 记录版本 fail-loud（MUST NOT 猜测降级）

use ::common::event_bus::{DomainEventBus, InMemoryEventBus};
use ::common::testing::connect_test_db;
use actix_web::{dev::Service as _, test, web, App, HttpMessage};
use approval::handlers;
use approval::resume::{ResumeEvent, ResumeOutcome};
use serde_json::{json, Value};
use sqlx::PgPool;
use std::sync::Arc;
mod common;
use common::setup_test_schema;

const USER_ID: i64 = 425102;

macro_rules! build_app {
    ($pool:expr, $bus:expr) => {{
        let ctx =
            ::common::context::RequestContext::with_username(USER_ID, "re@test.local", "re-test");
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
           VALUES (isahl.gen_next_zuid(), 'resume入口-任务委派', 'scope-definition', 1, $1, $2, $3)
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
           VALUES (isahl.gen_next_zuid(), 'resume入口-委派实体', 'RE-VIP', 1, '实现', '范例', $1, $2, $3)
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

async fn create_flow(pool: &PgPool, name: &str, code: &str, ctx_id: i64, graph: &Value) -> i64 {
    // 坐标三元组（§6.12 声明即必须）：值经 ontology_binding 解析 code→ZUID，禁硬编码 ZUID
    let (dk_scene, dk_factor, dk_function) = ontology_binding::resolve(pool, ("JC", "FTA", "↑_NA"))
        .await
        .unwrap();
    let flow_id: i64 = sqlx::query_scalar(
        r#"INSERT INTO isahl."zc_id_proc-approve" (notice, meta, code, created_by_id, _f_, _t_, dk_scene, dk_factor, dk_function)
           VALUES ($1, $2::jsonb, $3, 1, '实现', '范例', $4, $5, $6) RETURNING id"#,
    )
    .bind(name)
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

/// wait 停驻的子流程执行行 id（未 ended、携带 parent 上下文）。
async fn wait_exec_row(pool: &PgPool, child_flow_id: i64) -> i64 {
    sqlx::query_scalar(
        r#"SELECT id FROM isahl."zc_id_proc-approve"
           WHERE tpl_id = $1 AND deleted_at IS NULL
             AND meta->>'ended' IS NULL AND meta->'parent' IS NOT NULL
           ORDER BY id DESC LIMIT 1"#,
    )
    .bind(child_flow_id)
    .fetch_optional(pool)
    .await
    .unwrap()
    .expect("wait 子流程执行行应存在")
}

/// 搭建「父流程（start → subflow wait → approval → end）+ 子流程（start → approval → end）」
/// 并 initiate 父流程，返回 (子流程 id, 父流程 id, 实体 id)。
async fn setup_wait_scenario(pool: &PgPool, bus: Arc<dyn DomainEventBus>) -> (i64, i64, i64) {
    let app = build_app!(pool, bus);
    let (scope_id, entity_id) = seed_scope(pool).await;

    let child = json!({
        "version": 1,
        "nodes": [
            {"id": "s", "type": "start", "label": "开始", "drive": "event", "eventLeaf": "zc_id_even-accident", "next": [{"to": 1}]},
            {"id": "a", "type": "approval", "label": "子审批", "mode": "or_sign", "next": [{"to": 2}]},
            {"id": "e", "type": "end", "label": "结束", "statementLeaf": "zc_id_stat-inspection"}
        ]
    });
    let code_c = format!(
        "RE-C-{}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    );
    let cf = create_flow(pool, "子流程", &code_c, scope_id, &child).await;
    let (s, _) = post_json!(
        &app,
        &format!("/test/approval-flows/{cf}/publish"),
        json!({})
    );
    assert_eq!(s, 200, "子流程 publish");

    let parent = json!({
        "version": 1,
        "nodes": [
            {"id": "s", "type": "start", "label": "开始", "drive": "event", "eventLeaf": "zc_id_even-accident", "next": [{"to": 1}]},
            {"id": "sub", "type": "subflow", "label": "子流程", "wait": true, "target": code_c, "next": [{"to": 2}]},
            {"id": "b", "type": "approval", "label": "父后续", "mode": "or_sign", "next": [{"to": 3}]},
            {"id": "n-end", "type": "end", "label": "完成", "statementLeaf": "zc_id_stat-inspection"},
        ]
    });
    let code_p = format!("RE-P-{}", code_c.rsplit('-').next().unwrap());
    let pf = create_flow(pool, "父流程", &code_p, scope_id, &parent).await;
    let (s, b) = post_json!(
        &app,
        &format!("/test/approval-flows/{pf}/publish"),
        json!({})
    );
    assert_eq!(s, 200, "父流程 publish: {b}");

    let (s, b) = post_json!(
        &app,
        &format!("/test/approval-flows/{pf}/initiate"),
        json!({"entity_table": "zc_id_task-commission", "entity_id": entity_id})
    );
    assert_eq!(s, 200, "父 initiate: {b}");
    assert_eq!(instance_total(pool, pf).await, 0, "父流程停于 subflow");
    assert_eq!(instance_total(pool, cf).await, 1, "子流程首链已创建");
    (cf, pf, entity_id)
}

#[tokio::test]
async fn duplicate_subflow_end_event_does_not_readvance() {
    let pool = connect_test_db().await;
    setup_test_schema(&pool).await.unwrap();
    let bus: Arc<dyn DomainEventBus> = Arc::new(InMemoryEventBus::new());
    let (cf, pf, entity_id) = setup_wait_scenario(&pool, bus.clone()).await;
    let exec_row = wait_exec_row(&pool, cf).await;

    // 预登记事件键（模拟同一事件已处理）：行未 ended、键已登记
    let event_key = format!("subflow-ended:{cf}:{exec_row}");
    sqlx::query(
        r#"UPDATE isahl."zc_id_proc-approve"
           SET meta = jsonb_set(COALESCE(meta, '{}'::jsonb), '{jobs}',
                 jsonb_build_object('v', 1, 'jobs', '[]'::jsonb,
                   'processedEvents', jsonb_build_array($2::text)), true)
           WHERE id = $1"#,
    )
    .bind(exec_row)
    .bind(&event_key)
    .execute(&pool)
    .await
    .unwrap();

    let outcome = approval::resume::resume_flow_from_event(
        &pool,
        ResumeEvent::SubflowEnded {
            child_flow_id: cf,
            entity: Some(("zc_id_task-commission".into(), entity_id)),
        },
        None,
    )
    .await
    .unwrap();
    assert_eq!(
        outcome,
        ResumeOutcome::AlreadyProcessed,
        "重复事件 MUST NOT 二次推进"
    );
    assert_eq!(instance_total(&pool, pf).await, 0, "父后续 MUST NOT 被创建");
    // ended 旗标未被触碰（claim 短路发生在续推前）
    let ended: Option<String> = sqlx::query_scalar(
        r#"SELECT meta->>'ended' FROM isahl."zc_id_proc-approve" WHERE id = $1"#,
    )
    .bind(exec_row)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(ended, None, "幂等短路 MUST NOT 触发续推（ended 未置位）");
}

#[tokio::test]
async fn subflow_end_event_advances_parent_exactly_once() {
    let pool = connect_test_db().await;
    setup_test_schema(&pool).await.unwrap();
    let bus: Arc<dyn DomainEventBus> = Arc::new(InMemoryEventBus::new());
    let (cf, pf, entity_id) = setup_wait_scenario(&pool, bus.clone()).await;

    let event = ResumeEvent::SubflowEnded {
        child_flow_id: cf,
        entity: Some(("zc_id_task-commission".into(), entity_id)),
    };
    let outcome = approval::resume::resume_flow_from_event(&pool, event.clone(), None)
        .await
        .unwrap();
    assert_eq!(outcome, ResumeOutcome::Advanced);
    assert_eq!(instance_total(&pool, pf).await, 1, "续推创建父后续实例");

    // 重复投递：行已 ended ⇒ 定位落空（Delegated），实例数不变
    let outcome2 = approval::resume::resume_flow_from_event(&pool, event, None)
        .await
        .unwrap();
    assert_eq!(outcome2, ResumeOutcome::Delegated);
    assert_eq!(instance_total(&pool, pf).await, 1, "MUST NOT 二次推进");
}

#[tokio::test]
async fn unknown_job_record_version_fails_loud() {
    let pool = connect_test_db().await;
    setup_test_schema(&pool).await.unwrap();
    let bus: Arc<dyn DomainEventBus> = Arc::new(InMemoryEventBus::new());
    let (cf, pf, entity_id) = setup_wait_scenario(&pool, bus.clone()).await;
    let exec_row = wait_exec_row(&pool, cf).await;

    sqlx::query(
        r#"UPDATE isahl."zc_id_proc-approve"
           SET meta = jsonb_set(COALESCE(meta, '{}'::jsonb), '{jobs}',
                 jsonb_build_object('v', 99, 'jobs', '[]'::jsonb, 'processedEvents', '[]'::jsonb), true)
           WHERE id = $1"#,
    )
    .bind(exec_row)
    .execute(&pool)
    .await
    .unwrap();

    let result = approval::resume::resume_flow_from_event(
        &pool,
        ResumeEvent::SubflowEnded {
            child_flow_id: cf,
            entity: Some(("zc_id_task-commission".into(), entity_id)),
        },
        None,
    )
    .await;
    assert!(
        result.is_err(),
        "未知版本 MUST fail-loud（MUST NOT 猜测降级）"
    );
    let msg = format!("{}", result.unwrap_err());
    assert!(msg.contains("版本未知"), "错误消息应点名版本问题: {msg}");
    assert_eq!(
        instance_total(&pool, pf).await,
        0,
        "fail-loud MUST NOT 推进"
    );
    // ended 旗标未被触碰（fail-loud 发生在续推前）
    let ended: Option<String> = sqlx::query_scalar(
        r#"SELECT meta->>'ended' FROM isahl."zc_id_proc-approve" WHERE id = $1"#,
    )
    .bind(exec_row)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(ended, None);
}
