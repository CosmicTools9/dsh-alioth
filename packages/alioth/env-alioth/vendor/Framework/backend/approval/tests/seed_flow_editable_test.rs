//! 预置（种子）流程可编辑回归（make-seed-flows-editable）
//!
//! 契约（openspec/specs/approval-flow-editing）：`meta.managed`（`model-seed` / `ns-seed`）
//! 只是**来源标记**，不构成写面限制。守护可观察行为：
//! 1. managed 流程 update / delete 成功，`meta.managed` 原值保留（不被覆盖）；
//! 2. publish / unpublish 不再因 managed 被拒（若失败，原因 MUST 是图内容/状态，而非守卫）；
//! 3. 归属 managed 流程的 even-approve 节点行 update / delete 成功；
//! 4. 普通流程（meta 无 managed 键）行为不变（回归锚）。

use ::common::context::RequestContext;
use ::common::testing::connect_test_db;
use actix_web::{dev::Service as _, test, web, App, HttpMessage};
use approval::handlers;
use approval::models::{UpdateApprovalFlowRequest, UpdateFlowNodeRequest};
use approval::repositories::{ApprovalFlowRepository, FlowNodeRepository};
use crud::repository::AliothRepository;
use serde_json::{json, Value};
use sqlx::PgPool;

mod common;
use common::{setup_test_schema, test_code};

const USER_ID: i64 = 454545;

async fn seed_user(pool: &PgPool) {
    sqlx::query(
        r#"INSERT INTO isahl_auth.auth_users
           (id, username, user_type, is_active, created_at, updated_at,
            failed_login_attempts, notification_preferences)
           VALUES ($1, 'seed-guard-test', 'standard', TRUE, NOW(), NOW(), 0, '{}'::jsonb)
           ON CONFLICT DO NOTHING"#,
    )
    .bind(USER_ID)
    .execute(pool)
    .await
    .unwrap();
}

/// 直插流程行（不经 repository——模拟种子/存量行）；`marker` 为 Some 时携带来源标记值
///（model-seed / ns-seed）。
async fn insert_flow(pool: &PgPool, code: &str, marker: Option<&str>) -> i64 {
    let meta = match marker {
        Some(m) => json!({ "managed": m, "version": 1, "nodes": [] }),
        None => json!({ "version": 1, "nodes": [] }),
    };
    sqlx::query_scalar(
        r#"INSERT INTO isahl."zc_id_proc-approve"
           (notice, code, meta, created_by_id, _f_, _t_, dk_scene, dk_factor, dk_function)
           VALUES ($1, $2, $3::jsonb, $4, '设计', '实例', NULL, NULL, NULL)
           RETURNING id"#,
    )
    .bind(format!("guard-{code}"))
    .bind(code)
    .bind(meta.to_string())
    .bind(USER_ID)
    .fetch_one(pool)
    .await
    .unwrap()
}

/// 建 even-approve 节点行；`bridge` 为真时接三跳桥归属 `flow_id`。
async fn insert_node(pool: &PgPool, code: &str, bridge: Option<i64>) -> i64 {
    let node_id: i64 = sqlx::query_scalar(
        r#"INSERT INTO isahl."zc_id_appr-process" (notice, code, created_by_id, dk_scene, dk_factor, dk_function)
           VALUES ($1, $2, $3, NULL, NULL, NULL) RETURNING id"#,
    )
    .bind(format!("节点-{code}"))
    .bind(code)
    .bind(USER_ID)
    .fetch_one(pool)
    .await
    .unwrap();
    if let Some(flow_id) = bridge {
        let op_id: i64 = sqlx::query_scalar(
            r#"INSERT INTO isahl."zc_id_oper-gate" (notice, code, created_by_id, dk_scene, dk_factor, dk_function)
               VALUES ($1, $2, $3, NULL, NULL, NULL) RETURNING id"#,
        )
        .bind(format!("操作-{code}"))
        .bind(code)
        .bind(USER_ID)
        .fetch_one(pool)
        .await
        .unwrap();
        sqlx::query(
            r#"INSERT INTO isahl.zc_id_operation_rr_event (ref_left, ref_right, created_by_id)
               VALUES ($1, $2, $3)"#,
        )
        .bind(op_id)
        .bind(node_id)
        .bind(USER_ID)
        .execute(pool)
        .await
        .unwrap();
        sqlx::query(
            r#"INSERT INTO isahl.zc_id_process_rr_operation
               (code, ref_left, ref_right, created_by_id)
               VALUES ($1, $2, $3, $4)"#,
        )
        .bind(code)
        .bind(flow_id)
        .bind(op_id)
        .bind(USER_ID)
        .execute(pool)
        .await
        .unwrap();
    }
    node_id
}

fn test_ctx() -> RequestContext {
    RequestContext::with_username(USER_ID, "seed-guard@test.local", "seed-guard-test")
}

/// POST 端点调用，返回 (status, body)（避免命名 TestService 具体类型）。
macro_rules! post_endpoint {
    ($app:expr, $uri:expr) => {{
        let resp = actix_web::test::call_service(
            &$app,
            actix_web::test::TestRequest::post()
                .uri(&$uri)
                .set_json(serde_json::json!({}))
                .to_request(),
        )
        .await;
        let status = resp.status().as_u16();
        let bytes = actix_web::body::to_bytes(resp.into_body()).await.unwrap();
        let val: serde_json::Value =
            serde_json::from_slice(&bytes).unwrap_or(serde_json::Value::Null);
        (status, val)
    }};
}

/// 断言失败原因**不是**预置来源守卫（该守卫已移除——make-seed-flows-editable）。
fn assert_not_managed_guard(status: u16, body: &Value, action: &str) {
    let message = body["message"].as_str().unwrap_or_default();
    assert!(
        !message.contains("种子流程") && !message.contains("由种子通道持有"),
        "{action} 不得再因预置来源被拒（实得 {status}: {body}）"
    );
}

/// 预置流程写面：update / delete 成功，来源标记保留。
#[tokio::test]
async fn managed_flow_write_allowed() {
    let pool = connect_test_db().await;
    setup_test_schema(&pool).await.unwrap();
    seed_user(&pool).await;
    let code = test_code("SEEDGUARD");
    let flow_id = insert_flow(&pool, &code, Some("model-seed")).await;

    let repo = ApprovalFlowRepository::new(pool.clone());
    let read = repo.get(flow_id).await.unwrap().expect("flow readable");
    assert_eq!(
        read.managed_by.as_deref(),
        Some("model-seed"),
        "来源标记仍随读路径回传（仅供追溯）"
    );

    // ① update 放行，标记不得被覆盖
    let updated = repo
        .update(
            flow_id,
            UpdateApprovalFlowRequest {
                name: Some("改名成功".into()),
                comments: None,
                meta: Some(json!({ "version": 1, "nodes": [], "tampered": true })),
                context_id: None,
                context_table: None,
                expected_updated_at: None,
            },
            USER_ID,
        )
        .await
        .expect("预置流程 update 必须放行")
        .expect("行存在");
    assert_eq!(updated.name, "改名成功");
    let meta: Value = sqlx::query_scalar("SELECT meta FROM isahl.zc_id_process WHERE id = $1")
        .bind(flow_id)
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(meta["managed"], "model-seed", "来源标记不得被覆盖");
    assert_eq!(meta["tampered"], true, "图按提交内容落库");

    // ② publish / unpublish 不再因来源被拒（内容/状态问题不算回归）
    let ctx = test_ctx();
    let app = test::init_service(
        App::new().app_data(web::Data::new(pool.clone())).service(
            web::scope("/test")
                .wrap_fn(move |req, srv| {
                    req.extensions_mut().insert(ctx.clone());
                    srv.call(req)
                })
                .configure(handlers::publish::register),
        ),
    )
    .await;
    let (s_pub, b_pub) = post_endpoint!(app, format!("/test/approval-flows/{flow_id}/publish"));
    assert_not_managed_guard(s_pub, &b_pub, "publish");
    let (s_unpub, b_unpub) =
        post_endpoint!(app, format!("/test/approval-flows/{flow_id}/unpublish"));
    assert_not_managed_guard(s_unpub, &b_unpub, "unpublish");

    // ③ delete 放行
    repo.delete(flow_id, USER_ID)
        .await
        .expect("预置流程 delete 必须放行");
    let alive: bool =
        sqlx::query_scalar("SELECT deleted_at IS NULL FROM isahl.zc_id_process WHERE id = $1")
            .bind(flow_id)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert!(!alive, "预置流程应已软删");

    // 清理
    sqlx::query("DELETE FROM isahl.zc_id_process WHERE id = $1")
        .bind(flow_id)
        .execute(&pool)
        .await
        .unwrap();
}

/// 回归锚：普通流程 update/delete 行为不变、managed_by 为 None。
#[tokio::test]
async fn normal_flow_write_unaffected() {
    let pool = connect_test_db().await;
    setup_test_schema(&pool).await.unwrap();
    seed_user(&pool).await;
    let code = test_code("NORMALFLOW");
    let flow_id = insert_flow(&pool, &code, None).await;

    let repo = ApprovalFlowRepository::new(pool.clone());
    let before = repo.get(flow_id).await.unwrap().expect("flow readable");
    assert_eq!(before.managed_by, None, "普通流程无来源标记");

    let updated = repo
        .update(
            flow_id,
            UpdateApprovalFlowRequest {
                name: Some("普通流程改名".into()),
                comments: None,
                meta: None,
                context_id: None,
                context_table: None,
                expected_updated_at: None,
            },
            USER_ID,
        )
        .await
        .expect("普通流程 update 必须放行")
        .expect("行存在");
    assert_eq!(updated.name, "普通流程改名");

    repo.delete(flow_id, USER_ID)
        .await
        .expect("普通流程 delete 必须放行");

    // 清理
    sqlx::query("DELETE FROM isahl.zc_id_process WHERE id = $1")
        .bind(flow_id)
        .execute(&pool)
        .await
        .unwrap();
}

/// 预置流程的节点行写面：update / delete 均放行。
#[tokio::test]
async fn managed_flow_node_write_allowed() {
    let pool = connect_test_db().await;
    setup_test_schema(&pool).await.unwrap();
    seed_user(&pool).await;
    let code = test_code("SEEDNODE");
    let flow_id = insert_flow(&pool, &code, Some("ns-seed")).await;
    let owned = insert_node(&pool, &format!("{code}-OWN"), Some(flow_id)).await;
    let free = insert_node(&pool, &format!("{code}-FREE"), None).await;

    let repo = FlowNodeRepository::new(pool.clone());

    let updated = repo
        .update(
            owned,
            UpdateFlowNodeRequest {
                label: Some("节点改名成功".into()),
                code: None,
            },
            USER_ID,
        )
        .await
        .expect("预置流程节点 update 必须放行")
        .expect("行存在");
    assert_eq!(updated.label, "节点改名成功");

    repo.delete(owned, USER_ID)
        .await
        .expect("预置流程节点 delete 必须放行");
    repo.delete(free, USER_ID)
        .await
        .expect("不归属节点 delete 不受影响");

    // 清理
    sqlx::query("DELETE FROM isahl.zc_id_process WHERE id = $1")
        .bind(flow_id)
        .execute(&pool)
        .await
        .unwrap();
}
