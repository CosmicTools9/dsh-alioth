//! 真实写授权（Task 2 收口）：`causal_evidence` 集合名词实体的通用 PUT/DELETE。
//!
//! `CausalEvidence::NGAC_RESOURCE_TYPE = "causal_evidence"`（显式 override，平台派生式无法表达）。
//! 本文件经**真实注册路由**证明：对声明资源类型挂 prohibition ⇒ 403；撤下 ⇒ 放行。

use actix_web::dev::Service as _;
use actix_web::http::Method;
use actix_web::test as httptest;
use actix_web::{web, App, HttpMessage};
use common::context::RequestContext;
use common::ngac_grants::{ensure_resource_oa, ResourceOaSpec};
use common::testing::connect_test_db;
use serde_json::{json, Value};
use sqlx::PgPool;
use std::sync::atomic::{AtomicI64, Ordering};

const RESOURCE: &str = "causal_evidence";
const CODE_PREFIX: &str = "M38C-CE-";

static SEQ: AtomicI64 = AtomicI64::new(0);

fn run_tag() -> String {
    let micros = chrono::Utc::now().timestamp_micros().rem_euclid(1_000_000);
    format!(
        "{CODE_PREFIX}{micros}-{}",
        SEQ.fetch_add(1, Ordering::Relaxed)
    )
}

fn ctx_for(user_id: i64) -> RequestContext {
    let mut ctx = RequestContext::with_username(user_id, "m38c@test.local", "m38c");
    ctx.ngac_standalone = false;
    ctx
}

async fn call(
    pool: &PgPool,
    ctx: RequestContext,
    method: Method,
    uri: &str,
    body: Option<Value>,
) -> (u16, Value) {
    let app = httptest::init_service(
        App::new()
            .app_data(web::Data::new(pool.clone()))
            .wrap_fn(move |req, srv| {
                req.extensions_mut().insert(ctx.clone());
                srv.call(req)
            })
            .configure(alioth_service_causal_analysis::register_service_routes),
    )
    .await;
    let mut req = httptest::TestRequest::default().method(method).uri(uri);
    if let Some(body) = body {
        req = req.set_json(body);
    }
    let resp = httptest::call_service(&app, req.to_request()).await;
    let status = resp.status().as_u16();
    let bytes = httptest::read_body(resp).await;
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    )
}

/// 经真实 POST 路由建行（create 无写授权门），返回业务 id。
async fn create_row(pool: &PgPool, tag: &str) -> i64 {
    let (status, body) = call(
        pool,
        ctx_for(1),
        Method::POST,
        "/service/causal-analysis/causal-evidence",
        Some(json!({"code": tag, "name": format!("M38C 证据 {tag}")})),
    )
    .await;
    assert_eq!(status, 201, "创建夹具 MUST 成功（实得 {status}: {body}）");
    body["id"]
        .as_str()
        .and_then(|s| s.parse::<i64>().ok())
        .unwrap_or_else(|| panic!("创建响应缺字符串 id：{body}"))
}

async fn attach_admin(pool: &PgPool) -> i64 {
    let user: i64 = sqlx::query_scalar("SELECT id FROM isahl_auth.auth_users ORDER BY id LIMIT 1")
        .fetch_one(pool)
        .await
        .expect("NGAC 主体表 MUST 有既有用户");
    let ua: i64 = sqlx::query_scalar(
        "SELECT id FROM isahl_auth.ngac_user_attribute WHERE o_name = 'admin' AND deleted_at IS NULL ORDER BY id LIMIT 1",
    )
    .fetch_one(pool)
    .await
    .expect("NGAC 种子 MUST 提供 admin UA");
    // 幂等：种子可能已把首个用户挂到 admin UA（唯一键 fk_user + fk_user_attribute），
    // 已挂接则不重复插入，否则稳定撞唯一约束。
    sqlx::query(
        r#"INSERT INTO isahl_auth.ngac_user_rr_attribute
               (id, o_name, fk_user, fk_user_attribute, assigned_at, created_by_id)
           SELECT isahl.gen_next_zuid(), $1, $2, $3, NOW(), 1
           WHERE NOT EXISTS (
               SELECT 1 FROM isahl_auth.ngac_user_rr_attribute
               WHERE fk_user = $2 AND fk_user_attribute = $3)"#,
    )
    .bind(format!("m38c-admin-{user}-{ua}"))
    .bind(user)
    .bind(ua)
    .execute(pool)
    .await
    .expect("挂接 admin UA");
    user
}

async fn prohibit(pool: &PgPool, resource_id: i64, rights: &[&str]) {
    let oa = ensure_resource_oa(
        pool,
        &ResourceOaSpec {
            o_name: format!("m38c-{RESOURCE}-{resource_id}"),
            resource_type: RESOURCE,
            resource_id,
            resource_identifier: Some("m38c-evidence"),
            created_by: Some(1),
            policy_class_name: Some("default"),
        },
    )
    .await
    .expect("注册行 OA")
    .expect("行 OA MUST 返回 id");
    let ua: i64 = sqlx::query_scalar(
        "SELECT id FROM isahl_auth.ngac_user_attribute WHERE o_name = 'admin' AND deleted_at IS NULL ORDER BY id LIMIT 1",
    )
    .fetch_one(pool)
    .await
    .expect("admin UA");
    let names: Vec<String> = rights.iter().map(|r| (*r).to_string()).collect();
    let ids: Vec<i64> = sqlx::query_scalar(
        "SELECT id FROM isahl_auth.ngac_access_right WHERE o_name = ANY($1) ORDER BY id",
    )
    .bind(&names)
    .fetch_all(pool)
    .await
    .expect("解析权利 id");
    assert_eq!(ids.len(), rights.len(), "权利集 MUST 全部存在");
    sqlx::query(
        r#"INSERT INTO isahl_auth.ngac_prohibition
               (id, o_name, fk_user_attribute, fk_object_attribute, ak_access_rights, is_active,
                created_at, updated_at, created_by_id)
           VALUES (isahl.gen_next_zuid(), $1, $2, $3, $4, TRUE, NOW(), NOW(), 1)"#,
    )
    .bind(format!(
        "m38c-proh-{RESOURCE}-{resource_id}-{}",
        rights.join("-")
    ))
    .bind(ua)
    .bind(oa)
    .bind(&ids)
    .execute(pool)
    .await
    .expect("插入 prohibition");
}

async fn purge(pool: &PgPool) {
    // 表名/前缀均为本文件的编译期字面量（非用户输入），保持静态 SQL 以免绕过 sql-escape 门禁。
    ::common::testing::cleanup_exec!(
        pool,
        r#"DELETE FROM isahl.zc_id_operation_rr_event WHERE code LIKE 'M38C-CE-%'"#
    )
    .expect("清理行夹具");
    for sql in [
        "DELETE FROM isahl_auth.ngac_prohibition WHERE o_name LIKE 'm38c-proh-%'",
        "DELETE FROM isahl_auth.ngac_user_rr_attribute WHERE o_name LIKE 'm38c-admin-%'",
        "DELETE FROM isahl_auth.ngac_object_attribute WHERE o_name LIKE 'm38c-causal_evidence-%'",
    ] {
        ::common::testing::cleanup_exec!(pool, sql).expect("清理 NGAC 夹具");
    }
}

async fn row_live(pool: &PgPool, id: i64) -> bool {
    sqlx::query_scalar::<_, Option<chrono::DateTime<chrono::Utc>>>(
        "SELECT deleted_at FROM isahl.zc_id_operation_rr_event WHERE id = $1",
    )
    .bind(id)
    .fetch_one(pool)
    .await
    .expect("回查行")
    .is_none()
}

#[tokio::test]
async fn evidence_put_and_delete_follow_declared_resource_prohibition() {
    let pool = connect_test_db().await;
    purge(&pool).await;
    let user = attach_admin(&pool).await;

    // PUT：prohibition(update) ⇒ 403
    let tag = run_tag();
    let id = create_row(&pool, &tag).await;
    prohibit(&pool, id, &["update"]).await;
    let (status, body) = call(
        &pool,
        ctx_for(user),
        Method::PUT,
        &format!("/service/causal-analysis/causal-evidence/{id}"),
        Some(json!({"name": "M38C 禁止改名"})),
    )
    .await;
    assert_eq!(
        status, 403,
        "声明资源类型上的 update prohibition MUST 拒绝 PUT（{status}: {body}）"
    );

    // PUT：无 prohibition ⇒ 200
    let tag2 = run_tag();
    let id2 = create_row(&pool, &tag2).await;
    let (status, body) = call(
        &pool,
        ctx_for(user),
        Method::PUT,
        &format!("/service/causal-analysis/causal-evidence/{id2}"),
        Some(json!({"name": "M38C 放行改名"})),
    )
    .await;
    assert_eq!(
        status, 200,
        "无 prohibition MUST 放行 PUT（{status}: {body}）"
    );

    // DELETE：prohibition(delete) ⇒ 403 且行在
    let tag3 = run_tag();
    let id3 = create_row(&pool, &tag3).await;
    prohibit(&pool, id3, &["delete"]).await;
    let (status, body) = call(
        &pool,
        ctx_for(user),
        Method::DELETE,
        &format!("/service/causal-analysis/causal-evidence/{id3}"),
        None,
    )
    .await;
    assert_eq!(
        status, 403,
        "delete prohibition MUST 拒绝 DELETE（{status}: {body}）"
    );
    assert!(row_live(&pool, id3).await, "被拒删除 MUST NOT 软删行");

    // DELETE：无 prohibition ⇒ 204 且软删
    let tag4 = run_tag();
    let id4 = create_row(&pool, &tag4).await;
    let (status, body) = call(
        &pool,
        ctx_for(user),
        Method::DELETE,
        &format!("/service/causal-analysis/causal-evidence/{id4}"),
        None,
    )
    .await;
    assert_eq!(
        status, 204,
        "无 prohibition MUST 放行 DELETE（{status}: {body}）"
    );
    assert!(!row_live(&pool, id4).await, "放行删除 MUST 软删行");

    purge(&pool).await;
    pool.close().await;
}
