//! 司机注册态端点（用户 2026-10-20：门户建档 3 天临时可用，永久使用须平台审核）。
//!
//! 覆盖：PUT 通过（ENT-ACTIVE）/ 白名单外 400 / 增强列表回投影 statusCode + tempUntil。

use actix_web::{test, web, App, HttpMessage};
use common::context::RequestContext;
use common::testing::connect_test_db;
use sqlx::PgPool;

use identity_org::handlers::driver_directory;

fn ctx() -> RequestContext {
    RequestContext {
        user_id: 1,
        email: "t@test.local".into(),
        username: "t".into(),
        org_id: None,
        tenant_id: None,
        visible_resource_ids: std::collections::HashMap::new(),
        ngac_standalone: false,
        decision_params: None,
    }
}

async fn insert_driver(pool: &PgPool) -> i64 {
    sqlx::query_scalar(
        r#"INSERT INTO isahl."zc_id_empl-natural" (id, notice, code, dk_scene, dk_factor, dk_function)
           VALUES (isahl.gen_next_zuid(), '注册态测试司机', $1,
                   (SELECT id FROM isahl.zc_id_scene    WHERE code = 'TX'    AND deleted_at IS NULL LIMIT 1),
                   (SELECT id FROM isahl.zc_id_factor   WHERE code = 'FJA'   AND deleted_at IS NULL LIMIT 1),
                   (SELECT id FROM isahl.zc_id_function WHERE code = '↓_GG'  AND deleted_at IS NULL LIMIT 1))
           RETURNING id"#,
    )
    .bind(format!(
        "DRV-STATUS-T-{}",
        chrono::Utc::now().timestamp_millis()
    ))
    .fetch_one(pool)
    .await
    .expect("insert driver")
}

#[actix_web::test]
async fn driver_status_endpoint_approves_and_enriched_exposes_temp_until() {
    let pool = connect_test_db().await;
    let driver = insert_driver(&pool).await;
    // 先置待审核（模拟门户建档），created_at = 现在
    let pending_id: i64 = sqlx::query_scalar(
        r#"SELECT id FROM isahl."zc_id_stus-entity" WHERE code = 'ENT-PENDING' LIMIT 1"#,
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    sqlx::query(
        r#"INSERT INTO isahl."zc_id_lifecycle_r_primary-status"
               (ref_left, ref_right, status_date, created_by_id, updated_by_id, code)
           VALUES ($1, $2, NOW(), 1, 1, 'ENT-PENDING')"#,
    )
    .bind(driver)
    .bind(pending_id)
    .execute(&pool)
    .await
    .expect("pending status");

    let app = test::init_service(
        App::new()
            .app_data(web::Data::new(pool.clone()))
            .wrap(actix_web::middleware::from_fn(
                |req: actix_web::dev::ServiceRequest,
                 next: actix_web::middleware::Next<actix_web::body::BoxBody>| async move {
                    req.extensions_mut().insert(ctx());
                    next.call(req).await
                },
            ))
            .configure(driver_directory::configure),
    )
    .await;

    // 增强列表：待审核 + tempUntil ≈ now+3d
    let req = test::TestRequest::get()
        .uri("/natural-persons/enriched")
        .to_request();
    let resp = test::call_service(&app, req).await;
    assert_eq!(resp.status().as_u16(), 200);
    let body: serde_json::Value = test::read_body_json(resp).await;
    let want_id = driver.to_string();
    let row = body["items"]
        .as_array()
        .and_then(|rows| {
            rows.iter()
                .find(|r| r["id"].as_str() == Some(want_id.as_str()))
        })
        .expect("enriched 应含测试司机");
    assert_eq!(row["statusCode"].as_str(), Some("ENT-PENDING"));
    assert!(row["tempUntil"].as_str().is_some(), "待审核须有 tempUntil");

    // 审核通过
    let req = test::TestRequest::put()
        .uri(&format!("/natural-persons/{driver}/status"))
        .set_json(serde_json::json!({ "statusCode": "ENT-ACTIVE" }))
        .to_request();
    let resp = test::call_service(&app, req).await;
    assert_eq!(resp.status().as_u16(), 200);
    let code: String = sqlx::query_scalar(
        r#"SELECT se.code FROM isahl."zc_id_lifecycle_r_primary-status" ps
           JOIN isahl."zc_id_stus-entity" se ON se.id = ps.ref_right
           WHERE ps.ref_left = $1 AND ps.deleted_at IS NULL"#,
    )
    .bind(driver)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(code, "ENT-ACTIVE");

    // 白名单外 → 400
    let req = test::TestRequest::put()
        .uri(&format!("/natural-persons/{driver}/status"))
        .set_json(serde_json::json!({ "statusCode": "ENT-PENDING" }))
        .to_request();
    let resp = test::call_service(&app, req).await;
    assert_eq!(resp.status().as_u16(), 400);

    let _ =
        sqlx::query(r#"DELETE FROM isahl."zc_id_lifecycle_r_primary-status" WHERE ref_left = $1"#)
            .bind(driver)
            .execute(&pool)
            .await;
    let _ = sqlx::query(r#"DELETE FROM isahl."zc_id_empl-natural" WHERE id = $1"#)
        .bind(driver)
        .execute(&pool)
        .await;
}
