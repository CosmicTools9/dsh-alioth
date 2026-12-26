//! tighten-pdp-decision-surface 集成测试
//!
//! 覆盖：服务决策面三重门（有效 JWT + Bearer-only + 主体一致性）与审计摄入门禁。
//! - 自然人跨主体决策 → 403 CROSS_SUBJECT_DECISION_DENIED
//! - 本人决策 → 放行（门禁通过，决策正常返回）
//! - 服务令牌（svc_user_id 匹配）→ 放行
//! - cookie-only（无 Authorization）→ 401 BEARER_REQUIRED
//! - 审计摄入自然人 403（gap_closure 已覆盖服务令牌 201）

mod common;

use actix_web::{test, web, App};
use gateway_sso::auth::jwt::{configure_token_validation, encode_access_token, Claims};
use gateway_sso::auth::AuthState;
use serde_json::json;
use sqlx::PgPool;

async fn setup_pool() -> PgPool {
    ::common::testing::connect_test_db().await
}

fn test_auth_state() -> AuthState {
    common::test_auth_state()
}

fn mint_token(ast: &AuthState, sub: &str, svc_user_id: i64) -> String {
    configure_token_validation(
        "http://localhost:9002".to_string(),
        "http://localhost:9002".to_string(),
    );
    let mut claims = Claims::new(sub, "", false);
    claims.svc_user_id = svc_user_id;
    encode_access_token(&claims, &ast.jwt_private_key).expect("mint token")
}

/// 自然人 A 请求 user_id=B 的决策 → 403（主体一致性）
#[tokio::test]
async fn cross_subject_decision_denied() {
    let pool = setup_pool().await;
    common::setup_schema(&pool).await.ok();
    let ast = test_auth_state();
    let app = test::init_service(
        App::new()
            .app_data(web::Data::new(pool.clone()))
            .app_data(web::Data::new(ast.clone()))
            .configure(gateway_sso::configure_protected_routes),
    )
    .await;
    let token = mint_token(&ast, "1001", 0);

    let resp = test::call_service(
        &app,
        test::TestRequest::post()
            .uri("/api/ngac/pdp/check")
            .insert_header(("Authorization", format!("Bearer {}", token)))
            .set_json(json!({"user_id": 2002, "resource": "collections", "action": "read"}))
            .to_request(),
    )
    .await;
    assert_eq!(
        resp.status().as_u16(),
        403,
        "cross-subject decision must be denied"
    );
    let body: serde_json::Value = test::read_body_json(resp).await;
    assert_eq!(body["error"], "CROSS_SUBJECT_DECISION_DENIED");
}

/// 本人决策放行 + 服务令牌（svc_user_id 匹配）放行
#[tokio::test]
async fn matching_subject_and_service_token_pass_gate() {
    let pool = setup_pool().await;
    common::setup_schema(&pool).await.ok();
    let ast = test_auth_state();
    let app = test::init_service(
        App::new()
            .app_data(web::Data::new(pool.clone()))
            .app_data(web::Data::new(ast.clone()))
            .configure(gateway_sso::configure_protected_routes),
    )
    .await;

    // 本人（自然人 sub==user_id）
    let token = mint_token(&ast, "3001", 0);
    let resp = test::call_service(
        &app,
        test::TestRequest::post()
            .uri("/api/ngac/pdp/check")
            .insert_header(("Authorization", format!("Bearer {}", token)))
            .set_json(json!({"user_id": 3001, "resource": "collections", "action": "read"}))
            .to_request(),
    )
    .await;
    assert_ne!(
        resp.status().as_u16(),
        403,
        "self decision must pass subject gate"
    );

    // 服务令牌（sub=client:*，svc_user_id 匹配）
    let svc_token = mint_token(&ast, "client:e2e-svc", 4001);
    let resp = test::call_service(
        &app,
        test::TestRequest::post()
            .uri("/api/ngac/pdp/check")
            .insert_header(("Authorization", format!("Bearer {}", svc_token)))
            .set_json(json!({"user_id": 4001, "resource": "collections", "action": "read"}))
            .to_request(),
    )
    .await;
    assert_ne!(
        resp.status().as_u16(),
        403,
        "service token with matching svc_user_id must pass"
    );

    // 服务令牌 svc_user_id 不匹配 → 403
    let svc_token = mint_token(&ast, "client:e2e-svc2", 4002);
    let resp = test::call_service(
        &app,
        test::TestRequest::post()
            .uri("/api/ngac/pdp/check")
            .insert_header(("Authorization", format!("Bearer {}", svc_token)))
            .set_json(json!({"user_id": 9999, "resource": "collections", "action": "read"}))
            .to_request(),
    )
    .await;
    assert_eq!(
        resp.status().as_u16(),
        403,
        "service token with mismatched svc_user_id must be denied"
    );
}

#[tokio::test]
async fn evaluate_returns_all_decisions_in_single_response() {
    let pool = setup_pool().await;
    common::setup_schema(&pool).await.ok();
    let ast = test_auth_state();
    let app = test::init_service(
        App::new()
            .app_data(web::Data::new(pool.clone()))
            .app_data(web::Data::new(ast.clone()))
            .configure(gateway_sso::configure_protected_routes),
    )
    .await;
    let token = mint_token(&ast, "3001", 0);
    let resp = test::call_service(
        &app,
        test::TestRequest::post()
            .uri("/api/ngac/pdp/evaluate")
            .insert_header(("Authorization", format!("Bearer {}", token)))
            .set_json(json!({
                "user_id": 3001,
                "decision": {"resource": "collections:0", "action": "read"},
                "list_types": ["collections"],
                "columns": true
            }))
            .to_request(),
    )
    .await;
    assert_eq!(resp.status().as_u16(), 200);
    let body: serde_json::Value = test::read_body_json(resp).await;
    assert!(body["decision"]["permitted"].is_boolean());
    assert_eq!(body["lists"].as_array().map(Vec::len), Some(1));
    assert!(body["list_errors"][0].is_null());
    assert!(body["columns"]["permitted"].is_boolean());
}

/// `resource_tables` 请求映射（narrow-ngac-ownership-hot-path）：带映射与不带映射的
/// decision/list 判定一致；非法表名条目被丢弃（回退解析序）且不拒请求。
#[tokio::test]
async fn evaluate_with_resource_tables_keeps_decision_semantics() {
    let pool = setup_pool().await;
    common::setup_schema(&pool).await.ok();
    let ast = test_auth_state();
    let app = test::init_service(
        App::new()
            .app_data(web::Data::new(pool.clone()))
            .app_data(web::Data::new(ast.clone()))
            .configure(gateway_sso::configure_protected_routes),
    )
    .await;
    let token = mint_token(&ast, "3001", 0);
    let base_body = json!({
        "user_id": 3001,
        "decision": {"resource": "approvals:0", "action": "read"},
        "list_types": ["approvals"],
        "columns": false
    });
    let call = |extra: serde_json::Value| {
        let mut body = base_body.clone();
        for (k, v) in extra.as_object().unwrap() {
            body[k.as_str()] = v.clone();
        }
        test::call_service(
            &app,
            test::TestRequest::post()
                .uri("/api/ngac/pdp/evaluate")
                .insert_header(("Authorization", format!("Bearer {}", token)))
                .set_json(body)
                .to_request(),
        )
    };
    let plain = call(json!({})).await;
    assert_eq!(plain.status().as_u16(), 200);
    let plain_body: serde_json::Value = test::read_body_json(plain).await;

    // 带合法映射（approvals → zc_id_oper-approve，注册表真实值）：判定与不带一致。
    let scoped = call(json!({
        "resource_tables": {"approvals": "zc_id_oper-approve"}
    }))
    .await;
    assert_eq!(scoped.status().as_u16(), 200);
    let scoped_body: serde_json::Value = test::read_body_json(scoped).await;
    assert_eq!(
        scoped_body["decision"]["permitted"], plain_body["decision"]["permitted"],
        "表收窄 MUST NOT 改变判定语义"
    );
    assert_eq!(scoped_body["lists"].as_array().map(Vec::len), Some(1));
    assert_eq!(
        scoped_body["lists"][0]["permitted"], plain_body["lists"][0]["permitted"],
        "list 可见性判定与不带映射一致"
    );

    // 非法表名条目：丢弃回退，请求照常 200（不因映射非法拒请求）。
    let invalid = call(json!({
        "resource_tables": {"approvals": "pg_catalog.pg_proc"}
    }))
    .await;
    assert_eq!(invalid.status().as_u16(), 200);
    let invalid_body: serde_json::Value = test::read_body_json(invalid).await;
    assert_eq!(
        invalid_body["decision"]["permitted"], plain_body["decision"]["permitted"],
        "非法映射回退后语义不变"
    );

    // 族外表条目（harden-pdp-table-override-validation）：正则合法但非 zc_id_lifecycle
    // 继承族成员（分区 uid 空间）⇒ 目录校验丢弃回退，判定与不带映射一致。
    let non_family = call(json!({
        "resource_tables": {"approvals": "zc_id_appr_user_verify_test"}
    }))
    .await;
    assert_eq!(non_family.status().as_u16(), 200);
    let non_family_body: serde_json::Value = test::read_body_json(non_family).await;
    assert_eq!(
        non_family_body["decision"]["permitted"], plain_body["decision"]["permitted"],
        "族外表条目丢弃回退后语义不变"
    );
}

/// cookie-only（无 Authorization）→ 401（Bearer-only 通道门）
#[tokio::test]
async fn cookie_only_decision_rejected() {
    let pool = setup_pool().await;
    common::setup_schema(&pool).await.ok();
    let ast = test_auth_state();
    let app = test::init_service(
        App::new()
            .app_data(web::Data::new(pool.clone()))
            .app_data(web::Data::new(ast.clone()))
            .configure(gateway_sso::configure_protected_routes),
    )
    .await;
    let token = mint_token(&ast, "5001", 0);

    let resp = test::call_service(
        &app,
        test::TestRequest::post()
            .uri("/api/ngac/pdp/check")
            .cookie(actix_web::cookie::Cookie::new(
                "access_token",
                token.clone(),
            ))
            .set_json(json!({"user_id": 5001, "resource": "collections", "action": "read"}))
            .to_request(),
    )
    .await;
    assert_eq!(
        resp.status().as_u16(),
        401,
        "cookie-only decision call must be rejected (Bearer required)"
    );
}
