//! 外源确认链 HTTP 级集成测试（change add-sandboxed-external-source-execution D7/D10）。
//!
//! 覆盖：待确认请求列表 → 用户确认（一次性 grant 签发、请求条清除）→ 拒绝（dismiss）
//! 的**路由 + 鉴权上下文 + 会话属权**闭环。工具拒绝路径登记请求由
//! `external_source_requests` 单元测试覆盖。
use actix_web::dev::{Service, ServiceRequest};
use actix_web::{test, web, App, HttpMessage};
use alioth_gateway::api::chat_sessions::adapters::db_session::SqlxSessionAdapter;
use alioth_gateway::api::chat_sessions::external_source_requests;
use alioth_gateway::api::chat_sessions::ports::SessionStorePort;
use alioth_gateway::api::chat_sessions::{self};
use common::context::RequestContext;
use common::testing::connect_test_db;

const USER: i64 = -940001;
const OTHER: i64 = -940002;

#[actix_web::test]
async fn confirm_and_dismiss_roundtrip() {
    let pool = connect_test_db().await;
    let _ = trigger_registry::init::init_smart_registry_global(
        &pool,
        trigger_registry::AppContainer::Gateway,
    )
    .await;
    let store = SqlxSessionAdapter::new(pool.clone());
    let session = store
        .create_session("外源确认测试", None, USER)
        .await
        .expect("create session");
    let sid = session.id;

    let app = test::init_service(
        App::new()
            .app_data(web::Data::new(pool.clone()))
            .wrap_fn(|req: ServiceRequest, srv| {
                req.extensions_mut()
                    .insert(RequestContext::new(USER, "ext@test.local"));
                srv.call(req)
            })
            .configure(chat_sessions::configure_routes),
    )
    .await;

    // 工具拒绝时登记的待确认请求 → 列表可见
    external_source_requests::record(USER, sid, "api_url", "http://example.com/a");
    let resp = test::call_service(
        &app,
        test::TestRequest::get()
            .uri(&format!("/chat-sessions/{sid}/external-source-requests"))
            .to_request(),
    )
    .await;
    assert!(resp.status().is_success());
    let body: serde_json::Value = test::read_body_json(resp).await;
    let list = body["data"].as_array().cloned().unwrap_or_default();
    assert_eq!(list.len(), 1);
    assert_eq!(list[0]["kind"], "api_url");

    // 用户确认 → 一次性 grant 签发 + 请求条清除
    let resp = test::call_service(
        &app,
        test::TestRequest::post()
            .uri(&format!("/chat-sessions/{sid}/external-source-confirm"))
            .set_json(serde_json::json!({
                "kind": "api_url",
                "target": "http://example.com/a"
            }))
            .to_request(),
    )
    .await;
    assert!(resp.status().is_success(), "confirm: {}", resp.status());
    let body: serde_json::Value = test::read_body_json(resp).await;
    assert!(body["data"]["grantId"].is_string());

    let resp = test::call_service(
        &app,
        test::TestRequest::get()
            .uri(&format!("/chat-sessions/{sid}/external-source-requests"))
            .to_request(),
    )
    .await;
    let body: serde_json::Value = test::read_body_json(resp).await;
    assert_eq!(body["data"].as_array().map(|a| a.len()).unwrap_or(0), 0);

    // 拒绝路径：dismiss 后列表清空（不签发授权）
    external_source_requests::record(USER, sid, "folder", "/tmp/ext");
    let resp = test::call_service(
        &app,
        test::TestRequest::post()
            .uri(&format!(
                "/chat-sessions/{sid}/external-source-requests/dismiss"
            ))
            .set_json(serde_json::json!({ "kind": "folder", "target": "/tmp/ext" }))
            .to_request(),
    )
    .await;
    assert!(resp.status().is_success());

    // 他人会话不可见
    let other = store
        .create_session("他人会话", None, OTHER)
        .await
        .expect("other session");
    let resp = test::call_service(
        &app,
        test::TestRequest::get()
            .uri(&format!(
                "/chat-sessions/{}/external-source-requests",
                other.id
            ))
            .to_request(),
    )
    .await;
    assert_eq!(resp.status().as_u16(), 404);
}
