//! ontology-graph 只读端点集成测试：视图 + seed → GET /snapshot 200。
//!
//! 写 `isahl_static` 的 SQL 不在 Rust 字面量内（`include_str!` 的部署期统计链资产），
//! 与 `data-plane-ownership` 的「业务代码不得写派生面」判据不冲突；测试库为一次性目标。

use actix_web::{test, web, App};
use serde_json::Value;

use alioth_service_ontology_graph::register_service_routes;

const VIEWS: &str = include_str!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../../../../../../Deploy/Alioth/stats/cta-ontology.views.sql"
));
const SEED: &str = include_str!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../../../../../../Deploy/Alioth/stats/cta-ontology.seed.sql"
));

#[actix_web::test]
async fn snapshot_returns_live_static_plane() {
    let pool = common::testing::connect_test_db().await;
    sqlx::raw_sql(VIEWS)
        .execute(&pool)
        .await
        .expect("ensure isahl_static views");
    sqlx::raw_sql(SEED)
        .execute(&pool)
        .await
        .expect("import declaration seed");

    let app = test::init_service(
        App::new()
            .app_data(web::Data::new(pool))
            .configure(register_service_routes),
    )
    .await;
    let response = test::call_service(
        &app,
        test::TestRequest::get()
            .uri("/service/ontology-graph/snapshot")
            .to_request(),
    )
    .await;
    assert_eq!(response.status(), 200, "live snapshot MUST be 200");
    let body: Value = test::read_body_json(response).await;
    assert_eq!(body["snapshot"]["version"], 1);
    assert!(body["stats"]["node_count"].as_i64().unwrap_or(0) > 0);
}
