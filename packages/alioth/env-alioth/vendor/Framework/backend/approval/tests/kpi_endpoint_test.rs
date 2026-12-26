//! KPI 聚合端点 — `GET /analytics/kpi` 集成测试
//!
//! 覆盖（`openspec/specs/approval-analytics-api` :: server-side-kpi）：
//! - 双口径：SLA 配置口径 slaConfiguredRate 与全实例口径 overallRate（无 SLA
//!   实例计入 overall 分母且不计达标）
//! - 趋势日桶与吞吐计数
//!
//! 共享库 ⇒ 串行：`cargo test --test kpi_endpoint_test -- --test-threads=1`

mod common;

use ::common::testing::connect_test_db;
use actix_web::{test, web, App};
use approval::handlers;
use serde_json::Value;
use sqlx::PgPool;

use common::setup_test_schema;

/// 造一个终态实例（approved）挂 SLA（小时）或无 SLA（None），created_at 回拨
async fn make_terminal_instance(
    pool: &PgPool,
    code: &str,
    created_hours_ago: f64,
    sla_hours: Option<i64>,
) -> i64 {
    let (dk_scene, dk_factor, dk_function) = ontology_binding::resolve(pool, ("JE", "FTA", "↓_EZ"))
        .await
        .unwrap();
    let instance_id: i64 = sqlx::query_scalar(
        r#"INSERT INTO isahl."zc_id_oper-approve"
           (id, notice, code, fk_subject, fk_operator, created_at, created_by_id, tpl_id, _f_, _t_, dk_scene, dk_factor, dk_function)
           VALUES (isahl.gen_next_zuid(), $1, $1, 1, 1, NOW() - ($2 * INTERVAL '1 hour'), 1, 0, '实现', '实例', $3, $4, $5)
           RETURNING id"#,
    )
    .bind(code)
    .bind(created_hours_ago)
    .bind(dk_scene)
    .bind(dk_factor)
    .bind(dk_function)
    .fetch_one(pool)
    .await
    .unwrap();

    // SLA 载体：zc_id_appr-authorization(qk_sla) + rr 绑定
    if let Some(hours) = sla_hours {
        let sla_id: i64 = sqlx::query_scalar(
            r#"INSERT INTO isahl."zc_id_scal-duration" (notice, mark, created_by_id)
               VALUES ($1, $2, 1) RETURNING id"#,
        )
        .bind(format!("{code}-sla"))
        .bind(rust_decimal::Decimal::from(hours))
        .fetch_one(pool)
        .await
        .unwrap();
        let (ev_dk_scene, ev_dk_factor, ev_dk_function) =
            ontology_binding::resolve(&pool.clone(), ("JC", "FTA", "↑_NA"))
                .await
                .unwrap();
        let event_id: i64 = sqlx::query_scalar(
            r#"INSERT INTO isahl."zc_id_appr-authorization" (notice, qk_sla, created_by_id, _t_, dk_scene, dk_factor, dk_function)
               VALUES ($1, $2, 1, 'flow-context', $3, $4, $5) RETURNING id"#,
        )
        .bind(format!("{code}-event"))
        .bind(sla_id)
        .bind(ev_dk_scene)
        .bind(ev_dk_factor)
        .bind(ev_dk_function)
        .fetch_one(pool)
        .await
        .unwrap();
        sqlx::query(
            r#"INSERT INTO isahl.zc_id_operation_rr_event (id, ref_left, ref_right, created_by_id)
               VALUES (isahl.gen_next_uid(329), $1, $2, 1)"#,
        )
        .bind(instance_id)
        .bind(event_id)
        .execute(pool)
        .await
        .unwrap();
    }

    // 终态桥（approved）+ 终态意见行（终态时间锚）
    let status_id: i64 = sqlx::query_scalar(
        r#"SELECT id FROM isahl."zc_id_stus-approve" WHERE code = 'approved' AND deleted_at IS NULL LIMIT 1"#,
    )
    .fetch_one(pool)
    .await
    .unwrap();
    sqlx::query(
        r#"INSERT INTO isahl."zc_id_lifecycle_r_primary-status" (id, ref_left, ref_right, created_by_id, created_at)
           VALUES (isahl.gen_next_uid(317), $1, $2, 1, NOW())"#,
    )
    .bind(instance_id)
    .bind(status_id)
    .execute(pool)
    .await
    .unwrap();
    let (op_dk_scene, op_dk_factor, op_dk_function) =
        ontology_binding::resolve(&pool.clone(), ("JC", "FTA", "↑_NA"))
            .await
            .unwrap();
    sqlx::query(
        r#"INSERT INTO isahl."zc_id_deta-opinion"
           (id, notice, opinion, fk_list, fk_biller, created_at, dk_scene, dk_factor, dk_function)
           VALUES (isahl.gen_next_zuid(), '审批通过', 'kpi', $1, 1, NOW(), $2, $3, $4)"#,
    )
    .bind(instance_id)
    .bind(op_dk_scene)
    .bind(op_dk_factor)
    .bind(op_dk_function)
    .execute(pool)
    .await
    .unwrap();
    instance_id
}

async fn cleanup(pool: &PgPool, codes: &[&str]) {
    for code in codes {
        let ids: Vec<i64> =
            sqlx::query_scalar(r#"SELECT id FROM isahl."zc_id_oper-approve" WHERE code = $1"#)
                .bind(code)
                .fetch_all(pool)
                .await
                .unwrap_or_default();
        for id in ids {
            let _ = ::common::testing::cleanup_exec!(
                pool,
                r#"DELETE FROM isahl."zc_id_deta-opinion" WHERE fk_list = $1"#,
                id
            );
            let _ = ::common::testing::cleanup_exec!(
                pool,
                r#"DELETE FROM isahl."zc_id_lifecycle_r_primary-status" WHERE ref_left = $1"#,
                id
            );
            let _ = ::common::testing::cleanup_exec!(
                pool,
                "DELETE FROM isahl.zc_id_operation_rr_event WHERE ref_left = $1",
                id
            );
            let _ = ::common::testing::cleanup_exec!(
                pool,
                r#"DELETE FROM isahl."zc_id_oper-approve" WHERE id = $1"#,
                id
            );
        }
    }
}

#[tokio::test]
async fn kpi_dual_rate_counts_unconfigured_in_overall_denominator() {
    let pool = connect_test_db().await;
    setup_test_schema(&pool).await.unwrap();
    const CODES: [&str; 3] = ["KPI-MET", "KPI-MISS", "KPI-NOSLA"];

    let app = test::init_service(
        App::new()
            .app_data(web::Data::new(pool.clone()))
            .service(web::scope("/test").configure(handlers::analytics::register)),
    )
    .await;
    let fetch_kpi = || async {
        let req = test::TestRequest::get()
            .uri("/test/analytics/kpi?window=30")
            .to_request();
        let resp = test::call_service(&app, req).await;
        assert!(resp.status().is_success());
        let body: Value = test::read_body_json(resp).await;
        body["data"].clone()
    };

    // 基线（共享库 ⇒ 增量断言，不依赖绝对值）
    let base = fetch_kpi().await;
    let (t0, s0, m0) = (
        base["throughput"].as_i64().unwrap(),
        base["slaConfiguredTotal"].as_i64().unwrap(),
        base["slaMetTotal"].as_i64().unwrap(),
    );

    // 三实例：达标（SLA 10h，1h 前创建）/ 逾期（SLA 1h，48h 前创建）/ 无 SLA（24h 前）
    make_terminal_instance(&pool, "KPI-MET", 1.0, Some(10)).await;
    make_terminal_instance(&pool, "KPI-MISS", 48.0, Some(1)).await;
    make_terminal_instance(&pool, "KPI-NOSLA", 24.0, None).await;

    let after = fetch_kpi().await;
    let (t1, s1, m1) = (
        after["throughput"].as_i64().unwrap(),
        after["slaConfiguredTotal"].as_i64().unwrap(),
        after["slaMetTotal"].as_i64().unwrap(),
    );
    assert!(t1 - t0 >= 3, "吞吐增量应 ≥3");
    assert_eq!(s1 - s0, 2, "SLA 配置实例增量应为 2");
    assert_eq!(m1 - m0, 1, "SLA 达标实例增量应为 1");

    // 双口径锚定：配置口径分母不含无 SLA 实例；全实例口径分母含
    let sla_rate = after["slaConfiguredRate"].as_f64().unwrap();
    let overall = after["overallRate"].as_f64().unwrap();
    let expect_sla = m1 as f64 / s1 as f64;
    let expect_overall = m1 as f64 / t1 as f64;
    assert!(
        (sla_rate - expect_sla).abs() < 1e-3,
        "slaConfiguredRate={sla_rate} 应等于 met/slaConfigured={expect_sla}"
    );
    assert!(
        (overall - expect_overall).abs() < 1e-3,
        "overallRate={overall} 应等于 met/throughput={expect_overall}（无 SLA 计入分母不计达标）"
    );
    assert!(
        !after["trend"].as_array().unwrap().is_empty(),
        "趋势日桶非空"
    );

    cleanup(&pool, &CODES).await;
}
