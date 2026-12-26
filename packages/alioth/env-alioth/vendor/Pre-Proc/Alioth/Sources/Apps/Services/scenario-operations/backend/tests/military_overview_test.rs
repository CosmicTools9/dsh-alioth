//! 军事概览读模型：在 alioth_test 上执行真实 SQL 投影。
//! 空库必须可读；夹具覆盖作战单元评估、编制/团队、`ck_command` 与隶属关系。

use actix_web::{body::to_bytes, web};
use alioth_service_scenario_operations::models::C4D_COORD;
use common::testing::connect_test_db;
use sqlx::PgPool;

const PREFIX: &str = "C4D-MIL-TEST";

const CLEANUP_SQL: &[&str] = &[
    r#"DELETE FROM isahl."zc_id_subj-team_rr_member" WHERE code LIKE $1"#,
    r#"DELETE FROM isahl."zc_id_subj-military_rr_subordinate" WHERE code LIKE $1"#,
    r#"DELETE FROM isahl."zc_id_mili-unit" WHERE code LIKE $1"#,
    r#"DELETE FROM isahl."zc_id_team-military" WHERE code LIKE $1"#,
    r#"DELETE FROM isahl."zc_id_subj-military" WHERE code LIKE $1"#,
    r#"DELETE FROM isahl."zc_id_subj-employee" WHERE code LIKE $1"#,
    r#"DELETE FROM isahl."zc_id_stan-performance" WHERE code LIKE $1"#,
    r#"DELETE FROM isahl."zc_id_leve-criticality" WHERE code LIKE $1"#,
    r#"DELETE FROM isahl."zc_id_scal-cpe" WHERE code LIKE $1"#,
    r#"DELETE FROM isahl."zc_id_cate-team-orga-rlsp" WHERE code LIKE $1"#,
];

async fn cleanup(pool: &PgPool) {
    common::testing::cleanup_run_plan(pool, PREFIX, CLEANUP_SQL, &[], &[])
        .await
        .expect("清理军事概览夹具");
}

#[tokio::test]
async fn military_overview_reads_model_tables() {
    let pool = connect_test_db().await;
    cleanup(&pool).await;
    // 叶表写入 MUST 带本体坐标（§6.12）；值经 ontology_binding 按 code 解析，禁硬编码 ZUID。
    let (scene, factor, function) = ontology_binding::resolve(&pool, C4D_COORD)
        .await
        .expect("坐标解析");
    let (scene, factor, function) = (
        scene.expect("dk_scene 未种子"),
        factor.expect("dk_factor 未种子"),
        function.expect("dk_function 未种子"),
    );
    let response =
        alioth_service_scenario_operations::military::overview(web::Data::new(pool.clone()))
            .await
            .expect("军事概览空库查询");
    assert!(response.status().is_success());

    let standard_id: i64 = sqlx::query_scalar(
        r#"INSERT INTO isahl."zc_id_stan-performance" (code, notice, dk_scene, dk_factor, dk_function) VALUES ($1, 'TO&E standard', $2, $3, $4) RETURNING id"#,
    )
    .bind(format!("{PREFIX}-STD"))
    .bind(scene)
    .bind(factor)
    .bind(function)
    .fetch_one(&pool)
    .await
    .unwrap();
    let criticality_id: i64 = sqlx::query_scalar(
        r#"INSERT INTO isahl."zc_id_leve-criticality" (code, notice, lv_value) VALUES ($1, 'High', 4) RETURNING id"#,
    )
    .bind(format!("{PREFIX}-CRIT"))
    .fetch_one(&pool)
    .await
    .unwrap();
    let cpe_id: i64 = sqlx::query_scalar(
        r#"INSERT INTO isahl."zc_id_scal-cpe" (code, notice, mark) VALUES ($1, 'Cost effect', 1.5) RETURNING id"#,
    )
    .bind(format!("{PREFIX}-CPE"))
    .fetch_one(&pool)
    .await
    .unwrap();
    let _unit_id: i64 = sqlx::query_scalar(
        r#"INSERT INTO isahl."zc_id_mili-unit-friendly" (code, notice, "fk_eval-std", lk_criticality, qk_cpe, dk_scene, dk_factor, dk_function)
           VALUES ($1, 'Combat unit', $2, $3, $4, $5, $6, $7) RETURNING id"#,
    )
    .bind(format!("{PREFIX}-UNIT"))
    .bind(standard_id)
    .bind(criticality_id)
    .bind(cpe_id)
    .bind(scene)
    .bind(factor)
    .bind(function)
    .fetch_one(&pool)
    .await
    .unwrap();
    let command_id: i64 = sqlx::query_scalar(
        r#"INSERT INTO isahl."zc_id_cate-team-orga-rlsp" (code, notice) VALUES ($1, 'Operational control') RETURNING id"#,
    )
    .bind(format!("{PREFIX}-OPCON"))
    .fetch_one(&pool)
    .await
    .unwrap();
    let team_id: i64 = sqlx::query_scalar(
        r#"INSERT INTO isahl."zc_id_team-military" (code, notice, dk_scene, dk_factor, dk_function) VALUES ($1, 'Command team', $2, $3, $4) RETURNING id"#,
    )
    .bind(format!("{PREFIX}-TEAM"))
    .bind(scene)
    .bind(factor)
    .bind(function)
    .fetch_one(&pool)
    .await
    .unwrap();
    let employee_id: i64 = sqlx::query_scalar(
        r#"INSERT INTO isahl."zc_id_empl-natural" (code, notice, dk_scene, dk_factor, dk_function) VALUES ($1, 'Commander', $2, $3, $4) RETURNING id"#,
    )
    .bind(format!("{PREFIX}-PERSON"))
    .bind(scene)
    .bind(factor)
    .bind(function)
    .fetch_one(&pool)
    .await
    .unwrap();
    sqlx::query(
        r#"INSERT INTO isahl."zc_id_subj-team_rr_member" (code, ref_left, ref_right, ck_command)
           VALUES ($1, $2, $3, $4)"#,
    )
    .bind(format!("{PREFIX}-MEMBER"))
    .bind(team_id)
    .bind(employee_id)
    .bind(command_id)
    .execute(&pool)
    .await
    .unwrap();

    let response =
        alioth_service_scenario_operations::military::overview(web::Data::new(pool.clone()))
            .await
            .expect("军事概览夹具查询");
    let body = to_bytes(response.into_body()).await.unwrap();
    let text = String::from_utf8(body.to_vec()).unwrap();
    assert!(text.contains(&format!("{PREFIX}-UNIT")));
    assert!(text.contains("High"));
    assert!(text.contains("TO&E standard"));
    assert!(text.contains(&format!("{PREFIX}-CPE")));
    assert_eq!(
        text.matches(&format!("{PREFIX}-TEAM")).count(),
        1,
        "团队必须只出现一次（父表 ONLY + 独立 team 分支）"
    );
    assert!(text.contains(&format!("{PREFIX}-PERSON")));
    assert!(text.contains("Operational control"));

    cleanup(&pool).await;
}

#[actix_web::test]
async fn military_overview_route_is_registered() {
    let pool = connect_test_db().await;
    let app = actix_web::test::init_service(
        actix_web::App::new()
            .app_data(web::Data::new(pool))
            .configure(alioth_service_scenario_operations::military::register),
    )
    .await;
    let request = actix_web::test::TestRequest::get()
        .uri("/military/overview")
        .to_request();
    let response = actix_web::test::call_service(&app, request).await;
    assert!(response.status().is_success());
}
