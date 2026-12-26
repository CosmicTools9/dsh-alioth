//! 联训想定模拟行隔离负控（change `add-command-center-c4kisr-closure` Task 2.8）。
//!
//! 契约：共享叶表（`zc_id_even-log` / `zc_id_prot-env_config`）中的 `C4D-` code 行
//! MUST NOT 影响 environment 的统计、列表与单条读径。夹具带独立 dk 三元组 + scenarioId，
//! run 级唯一 id 段且无论成败清理。

use common::data::ListQuery;
use common::testing::{connect_test_db, setup_test_schema_light};
use crud::AliothRepository;
use sqlx::PgPool;

const SEGMENT: i64 = 20_000;

fn run_base() -> i64 {
    let micros = chrono::Utc::now()
        .timestamp_micros()
        .rem_euclid(1_000_000_000);
    9_050_000_000_000_000_000 + micros * 100_000
}

async fn purge(pool: &PgPool, base: i64) {
    let hi = base + SEGMENT;
    for sql in [
        r#"DELETE FROM isahl."zc_id_even-log" WHERE id >= $1 AND id < $2"#,
        r#"DELETE FROM isahl."zc_id_prot-env_config" WHERE id >= $1 AND id < $2"#,
    ] {
        ::common::testing::cleanup_exec!(pool, sql, base, hi).expect("清理负控夹具");
    }
}

/// `C4D-` 环境行：独立坐标（JE/GEC/↑_DA）+ `settings.type` 命中列表谓词。
async fn insert_c4d_environment(pool: &PgPool, id: i64) {
    sqlx::query(
        r#"INSERT INTO isahl."zc_id_prot-env_config"
               (id, code, notice, settings, created_by_id,
                dk_scene, dk_factor, dk_function)
           VALUES ($1, $2, '模拟环境', '{"type":"sim","os":"sim","scenarioId":"SCN-C4D-NEG"}'::jsonb, 1,
                   (SELECT id FROM isahl.zc_id_scene WHERE code = 'JE' AND deleted_at IS NULL),
                   (SELECT id FROM isahl.zc_id_factor WHERE code = 'GEC' AND deleted_at IS NULL),
                   (SELECT id FROM isahl.zc_id_function WHERE code = '↑_DA' AND deleted_at IS NULL))"#,
    )
    .bind(id)
    .bind(format!("C4D-ENV-{id}"))
    .execute(pool)
    .await
    .expect("插入 C4D 环境夹具");
}

/// `C4D-` 事件行：独立坐标 + `scenarioId`（计入 even-log 全表统计的候选）。
async fn insert_c4d_event(pool: &PgPool, id: i64) {
    sqlx::query(
        r#"INSERT INTO isahl."zc_id_even-log"
               (id, code, notice, timeline, created_by_id,
                dk_scene, dk_factor, dk_function)
           VALUES ($1, $2, '模拟事件', '{"scenarioId":"SCN-C4D-NEG"}'::jsonb, 1,
                   (SELECT id FROM isahl.zc_id_scene WHERE code = 'JE' AND deleted_at IS NULL),
                   (SELECT id FROM isahl.zc_id_factor WHERE code = 'GEC' AND deleted_at IS NULL),
                   (SELECT id FROM isahl.zc_id_function WHERE code = '↑_DA' AND deleted_at IS NULL))"#,
    )
    .bind(id)
    .bind(format!("C4D-EVT-{id}"))
    .execute(pool)
    .await
    .expect("插入 C4D 事件夹具");
}

#[tokio::test]
async fn simulated_rows_do_not_change_environment_stats_or_lists() {
    let pool = connect_test_db().await;
    setup_test_schema_light(&pool).await.unwrap();
    let base = run_base();
    purge(&pool, base).await;

    let repo = alioth_service_environment::repositories::EnvironmentRepository::from(pool.clone());
    let list_query = || ListQuery {
        page: 1,
        page_size: 200,
        ..Default::default()
    };

    let stats_before = repo.stats().await.unwrap();
    let total_before = repo.list(&list_query()).await.unwrap().total;

    let (env_id, event_id) = (base + 1, base + 2);
    insert_c4d_environment(&pool, env_id).await;
    insert_c4d_event(&pool, event_id).await;

    let stats_after = repo.stats().await.unwrap();
    assert_eq!(
        stats_before, stats_after,
        "C4D- 事件行 MUST NOT 改变 even-log 全表统计"
    );

    let page = repo.list(&list_query()).await.unwrap();
    assert_eq!(
        total_before, page.total,
        "C4D- 环境行 MUST NOT 改变列表 total"
    );
    assert!(
        page.items.iter().all(|row| row.id != env_id),
        "C4D- 环境行 MUST NOT 出现在列表"
    );
    assert!(
        repo.get(env_id).await.unwrap().is_none(),
        "C4D- 环境行 MUST NOT 可单条读取"
    );

    purge(&pool, base).await;
    pool.close().await;
}
