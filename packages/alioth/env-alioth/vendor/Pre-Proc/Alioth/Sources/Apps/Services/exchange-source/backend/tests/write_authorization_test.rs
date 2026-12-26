//! 通用 PUT/DELETE 授权名一致性（Task 2 Wave B）。
//!
//! 契约：`crud::handler` 的通用写 handler 以
//! `ngac_resource_name<E>() = ENTITY_NAME.replace('-', "_") + "s"` 作 NGAC 资源类型。
//! 因此每个 CTA 实体的单数 `ENTITY_NAME` MUST 派生出**既有复数注册名**
//! （`ResourceTypeDef` / seed 集合 OA / `RESOURCE_*` 常量，全部保持复数）。
//!
//! 本文件用**真实注册路由**证明这一点：对声明资源类型（`connection_endpoints`）挂
//! prohibition（UA × 行 OA × 权利）⇒ PUT/DELETE 必须 403；撤下 prohibition ⇒ 正常放行。
//! 若通用写径仍用双 s 形（`connection_endpointss`），prohibition 的 OA 不进入判定闭包
//! ⇒ 拒绝不发生（403 缺失）⇒ 用例失败。

mod support;

use actix_web::dev::Service as _;
use actix_web::http::Method;
use actix_web::test as httptest;
use actix_web::{web, App, HttpMessage};
use common::context::RequestContext;
use serde_json::{json, Value};
use sqlx::PgPool;

use support::{attach_admin, ctx_for, insert_endpoint, prohibit, run_isolated};

/// 声明的注册资源类型（= 单数 `ENTITY_NAME` + `s`，保持既有复数名）。
const RESOURCE_CONNECTION_ENDPOINTS: &str = "connection_endpoints";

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
            .configure(alioth_service_exchange_source::register_service_routes),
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

async fn endpoint_name(pool: &PgPool, id: i64) -> Option<String> {
    sqlx::query_scalar(r#"SELECT notice FROM isahl."zc_id_prot-openapi_config" WHERE id = $1"#)
        .bind(id)
        .fetch_optional(pool)
        .await
        .expect("回查端点 notice")
}

async fn soft_deleted(pool: &PgPool, id: i64) -> bool {
    sqlx::query_scalar::<_, Option<chrono::DateTime<chrono::Utc>>>(
        r#"SELECT deleted_at FROM isahl."zc_id_prot-openapi_config" WHERE id = $1"#,
    )
    .bind(id)
    .fetch_one(pool)
    .await
    .expect("回查端点 deleted_at")
    .is_some()
}

#[tokio::test]
async fn put_denied_by_prohibition_on_declared_resource_type() {
    run_isolated(|pool, base| async move {
        let user = attach_admin(&pool, base + 951).await;
        let id = base + 51;
        insert_endpoint(&pool, id, json!({"protocol": "openapi"})).await;
        prohibit(&pool, RESOURCE_CONNECTION_ENDPOINTS, id, &["update"]).await;

        let (status, body) = call(
            &pool,
            ctx_for(user, false),
            Method::PUT,
            &format!("/service/exchange-source/connection-endpoints/{id}"),
            Some(json!({"name": "M38B 禁止改名"})),
        )
        .await;

        assert_eq!(
            status, 403,
            "声明资源类型上的 prohibition MUST 拒绝通用 PUT（实得 {status}: {body}）；\
             403 缺失 = 通用写径资源名与注册名不一致"
        );
    })
    .await;
}

#[tokio::test]
async fn put_allowed_without_prohibition() {
    run_isolated(|pool, base| async move {
        let user = attach_admin(&pool, base + 952).await;
        let id = base + 52;
        insert_endpoint(&pool, id, json!({"protocol": "openapi"})).await;

        let (status, body) = call(
            &pool,
            ctx_for(user, false),
            Method::PUT,
            &format!("/service/exchange-source/connection-endpoints/{id}"),
            Some(json!({"name": "M38B 放行改名"})),
        )
        .await;

        assert_eq!(
            status, 200,
            "无 prohibition 时 admin MUST 放行（实得 {status}: {body}）"
        );
        assert_eq!(
            endpoint_name(&pool, id).await.as_deref(),
            Some("M38B 放行改名"),
            "放行请求 MUST 真实落库"
        );
    })
    .await;
}

#[tokio::test]
async fn delete_denied_by_prohibition_on_declared_resource_type() {
    run_isolated(|pool, base| async move {
        let user = attach_admin(&pool, base + 953).await;
        let id = base + 53;
        insert_endpoint(&pool, id, json!({"protocol": "openapi"})).await;
        prohibit(&pool, RESOURCE_CONNECTION_ENDPOINTS, id, &["delete"]).await;

        let (status, body) = call(
            &pool,
            ctx_for(user, false),
            Method::DELETE,
            &format!("/service/exchange-source/connection-endpoints/{id}"),
            None,
        )
        .await;

        assert_eq!(
            status, 403,
            "声明资源类型上的 delete prohibition MUST 拒绝通用 DELETE（实得 {status}: {body}）"
        );
        assert!(!soft_deleted(&pool, id).await, "被拒删除 MUST NOT 软删行");
    })
    .await;
}

#[tokio::test]
async fn delete_allowed_without_prohibition() {
    run_isolated(|pool, base| async move {
        let user = attach_admin(&pool, base + 954).await;
        let id = base + 54;
        insert_endpoint(&pool, id, json!({"protocol": "openapi"})).await;

        let (status, body) = call(
            &pool,
            ctx_for(user, false),
            Method::DELETE,
            &format!("/service/exchange-source/connection-endpoints/{id}"),
            None,
        )
        .await;

        assert_eq!(
            status, 204,
            "无 prohibition 时 admin MUST 放行删除（实得 {status}: {body}）"
        );
        assert!(soft_deleted(&pool, id).await, "放行删除 MUST 软删行");
    })
    .await;
}
