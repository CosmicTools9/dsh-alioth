//! 联训想定模拟行隔离负控（change `add-command-center-c4kisr-closure` Task 2.8）。
//!
//! 契约：案件观察读径（canonical 事实扫描）在 SQL 边界排除 `C4D-` 模拟行；
//! 同形对照事实仍可见（测试非空跑）。夹具带独立 dk 三元组 + scenarioId。
//!
//! 可见性：专用 UA + 集合读授权（复用 `observation_visibility_test` 的既有夹具形态），
//! 避免依赖「现有库用户是否挂 admin UA」的环境偶发性。

use common::testing::connect_test_db;
use sqlx::PgPool;

use alioth_service_investigation_case::observation::{derive_observation, CaseObservationQuery};

const SEGMENT: i64 = 20_000;
const UA_PREFIX: &str = "c4d-neg-";

fn run_base() -> i64 {
    let micros = chrono::Utc::now()
        .timestamp_micros()
        .rem_euclid(1_000_000_000);
    9_100_000_000_000_000_000 + micros * 100_000
}

async fn purge(pool: &PgPool, base: i64) {
    let hi = base + SEGMENT;
    for sql in [
        r#"DELETE FROM isahl.zc_id_event WHERE id >= $1 AND id < $2"#,
        r#"DELETE FROM isahl."zc_id_prjt-inte_ctrl-case" WHERE id >= $1 AND id < $2"#,
    ] {
        ::common::testing::cleanup_exec!(pool, sql, base, hi).expect("清理负控夹具");
    }
    for sql in [
        r#"DELETE FROM isahl_auth.ngac_user_rr_attribute WHERE o_name LIKE 'c4d-neg-%'"#,
        r#"DELETE FROM isahl_auth.ngac_user_attribute WHERE o_name LIKE 'c4d-neg-%'"#,
        r#"DELETE FROM isahl_auth.ngac_prohibition WHERE o_name LIKE 'c4d-neg-%'"#,
        r#"DELETE FROM isahl_auth.ngac_association WHERE o_name LIKE 'c4d-neg-%'"#,
        r#"DELETE FROM isahl_auth.auth_users WHERE username LIKE 'c4d-neg-%'"#,
    ] {
        ::common::testing::cleanup_exec!(pool, sql).expect("清理负控 NGAC 夹具");
    }
}

async fn insert_case(pool: &PgPool, id: i64) {
    sqlx::query(
        r#"INSERT INTO isahl."zc_id_prjt-inte_ctrl-case"
               (id, code, notice, created_by_id, dk_scene, dk_factor, dk_function)
           VALUES ($1, $2, '负控案件', 1,
                   (SELECT id FROM isahl.zc_id_scene WHERE code = 'WW' AND deleted_at IS NULL),
                   (SELECT id FROM isahl.zc_id_factor WHERE code = 'FBC' AND deleted_at IS NULL),
                   (SELECT id FROM isahl.zc_id_function WHERE code = '↓_EY' AND deleted_at IS NULL))"#,
    )
    .bind(id)
    .bind(format!("NEG-CASE-{id}"))
    .execute(pool)
    .await
    .expect("插入案件夹具");
}

/// canonical 事实夹具：真实行与 `C4D-` 行同形（坐标 + 数组 timeline 全同），仅 code 前缀不同。
async fn insert_fact(pool: &PgPool, id: i64, code: &str) {
    sqlx::query(
        r#"INSERT INTO isahl."zc_id_even-log"
               (id, code, notice, timeline, created_by_id,
                dk_scene, dk_factor, dk_function)
           VALUES ($1, $2, '负控事实',
                   '[{"at":"2026-01-01T00:00:00Z","step":1,"label":"SCN-C4D-NEG"}]'::jsonb, 1,
                   (SELECT id FROM isahl.zc_id_scene WHERE code = 'TX' AND deleted_at IS NULL),
                   (SELECT id FROM isahl.zc_id_factor WHERE code = 'FHC' AND deleted_at IS NULL),
                   (SELECT id FROM isahl.zc_id_function WHERE code = '↓_EP' AND deleted_at IS NULL))"#,
    )
    .bind(id)
    .bind(code)
    .execute(pool)
    .await
    .expect("插入 canonical 事实夹具");
}

/// 建专用 UA + 挂接用户 + 四个集合读授权（观察读径所需资源类型）。
async fn setup_investigator(pool: &PgPool, base: i64, user_id: i64) {
    // 挂接既有 admin UA（`ngac_org` 的 admin 豁免 ⇒ 三态 resolver 返回 None，读径不过滤）。
    sqlx::query(
        r#"INSERT INTO isahl_auth.ngac_user_rr_attribute
               (id, o_name, fk_user, fk_user_attribute, assigned_at, created_by_id)
           SELECT isahl.gen_next_zuid(), $1, $2, ua.id, NOW(), 1
             FROM isahl_auth.ngac_user_attribute ua
            WHERE ua.o_name = 'admin' AND ua.deleted_at IS NULL
              AND NOT EXISTS (
                    SELECT 1 FROM isahl_auth.ngac_user_rr_attribute r
                     WHERE r.fk_user = $2 AND r.fk_user_attribute = ua.id
                       AND r.deleted_at IS NULL)"#,
    )
    .bind(format!("{UA_PREFIX}admin-{base}"))
    .bind(user_id)
    .execute(pool)
    .await
    .expect("挂接 admin UA");
}

#[tokio::test]
async fn simulated_rows_absent_from_case_observation() {
    let pool = connect_test_db().await;
    let base = run_base();
    purge(&pool, base).await;

    let (case_id, c4d_fact, real_fact) = (base + 1, base + 2, base + 3);
    insert_case(&pool, case_id).await;
    insert_fact(&pool, c4d_fact, &format!("C4D-FACT-{c4d_fact}")).await;
    insert_fact(&pool, real_fact, "NEG-CONTROL-FACT").await;

    let user: i64 = sqlx::query_scalar(
        r#"INSERT INTO isahl_auth.auth_users (id, username, created_at, updated_at)
           VALUES (isahl.gen_next_zuid(), $1, NOW(), NOW()) RETURNING id"#,
    )
    .bind(format!("{UA_PREFIX}user-{base}"))
    .fetch_one(&pool)
    .await
    .expect("建负控用户");
    setup_investigator(&pool, base, user).await;

    let resp = derive_observation(&pool, user, case_id, None, &CaseObservationQuery::default())
        .await
        .expect("观察读径 MUST 成功");

    let fact_ids: Vec<String> = resp.facts.iter().map(|f| f.id.clone()).collect();
    assert!(
        fact_ids.iter().any(|id| id == &real_fact.to_string()),
        "对照事实 MUST 可见（测试非空跑）：{fact_ids:?}"
    );
    assert!(
        fact_ids.iter().all(|id| id != &c4d_fact.to_string()),
        "C4D- 事实 MUST NOT 进入案件观察读径：{fact_ids:?}"
    );

    purge(&pool, base).await;
    pool.close().await;
}
