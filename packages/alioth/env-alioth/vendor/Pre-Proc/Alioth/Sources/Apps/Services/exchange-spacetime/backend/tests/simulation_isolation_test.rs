//! 联训想定模拟行隔离负控（change `add-command-center-c4kisr-closure` Task 2.8）。
//!
//! 契约：时空读径（`timeline_place_rows` / `timeline_event_rows`）在 **SQL 边界**排除
//! `C4D-` 模拟行；同批真实行仍可见（测试非空跑）。夹具带独立 dk 三元组 + scenarioId。

use common::testing::connect_test_db;
use common::visibility::RlsPredicate;
use sqlx::PgPool;

use alioth_service_exchange_spacetime::repositories::{timeline_event_rows, timeline_place_rows};

const SEGMENT: i64 = 20_000;

fn run_base() -> i64 {
    let micros = chrono::Utc::now()
        .timestamp_micros()
        .rem_euclid(1_000_000_000);
    9_020_000_000_000_000_000 + micros * 100_000
}

async fn purge(pool: &PgPool, base: i64) {
    let hi = base + SEGMENT;
    for sql in [
        r#"DELETE FROM isahl."zc_id_even-log" WHERE id >= $1 AND id < $2"#,
        r#"DELETE FROM isahl.zc_id_event WHERE id >= $1 AND id < $2"#,
        r#"DELETE FROM isahl."zc_id_stat-smt-voucher" WHERE id >= $1 AND id < $2"#,
        r#"DELETE FROM isahl."zc_id_place" WHERE id >= $1 AND id < $2"#,
    ] {
        ::common::testing::cleanup_exec!(pool, sql, base, hi).expect("清理负控夹具");
    }
}

async fn insert_place(pool: &PgPool, id: i64, code: &str) {
    sqlx::query(
        r#"INSERT INTO isahl."zc_id_stor-plc-area"
               (id, code, notice, created_by_id,
                dk_scene, dk_factor, dk_function)
           VALUES ($1, $2, '负控场所', 1,
                   (SELECT id FROM isahl.zc_id_scene WHERE code = 'JE' AND deleted_at IS NULL),
                   (SELECT id FROM isahl.zc_id_factor WHERE code = 'GEC' AND deleted_at IS NULL),
                   (SELECT id FROM isahl.zc_id_function WHERE code = '↑_DA' AND deleted_at IS NULL))"#,
    )
    .bind(id)
    .bind(code)
    .execute(pool)
    .await
    .expect("插入场所夹具");
}

/// 事件夹具：恒 canonical 坐标 + 数组 timeline（真实行与 `C4D-` 行同形，仅 code 前缀不同）。
async fn insert_event(pool: &PgPool, id: i64, code: &str, place: Option<i64>) {
    sqlx::query(
        r#"INSERT INTO isahl."zc_id_even-log"
               (id, code, notice, fk_place, timeline, created_by_id,
                dk_scene, dk_factor, dk_function)
           VALUES ($1, $2, '负控事件', $3,
                   '[{"at":"2026-01-01T00:00:00Z","step":1,"label":"SCN-C4D-NEG"}]'::jsonb, 1,
                   (SELECT id FROM isahl.zc_id_scene WHERE code = 'TX' AND deleted_at IS NULL),
                   (SELECT id FROM isahl.zc_id_factor WHERE code = 'FHC' AND deleted_at IS NULL),
                   (SELECT id FROM isahl.zc_id_function WHERE code = '↓_EP' AND deleted_at IS NULL))"#,
    )
    .bind(id)
    .bind(code)
    .bind(place)
    .execute(pool)
    .await
    .expect("插入事件夹具");
}

async fn insert_statement(pool: &PgPool, id: i64, code: &str) {
    sqlx::query(
        r#"INSERT INTO isahl."zc_id_stat-smt-bank"
               (id, code, notice, created_by_id,
                dk_scene, dk_factor, dk_function)
           VALUES ($1, $2, '负控凭据', 1,
                   (SELECT id FROM isahl.zc_id_scene WHERE code = 'TX' AND deleted_at IS NULL),
                   (SELECT id FROM isahl.zc_id_factor WHERE code = 'FHC' AND deleted_at IS NULL),
                   (SELECT id FROM isahl.zc_id_function WHERE code = '↓_EP' AND deleted_at IS NULL))"#,
    )
    .bind(id)
    .bind(code)
    .execute(pool)
    .await
    .expect("插入凭据夹具");
}

#[tokio::test]
async fn simulated_rows_absent_from_spacetime_reads() {
    let pool = connect_test_db().await;
    let base = run_base();
    purge(&pool, base).await;

    let (c4d_place, real_place) = (base + 1, base + 2);
    let (c4d_event, real_event) = (base + 3, base + 4);
    let real_statement = base + 5;
    insert_place(&pool, c4d_place, &format!("C4D-PLACE-{c4d_place}")).await;
    insert_place(&pool, real_place, "NEG-CONTROL-PLACE").await;
    insert_event(
        &pool,
        c4d_event,
        &format!("C4D-EVT-{c4d_event}"),
        Some(c4d_place),
    )
    .await;
    insert_event(&pool, real_event, "NEG-CONTROL-EVT", Some(real_place)).await;
    insert_statement(&pool, real_statement, "NEG-CONTROL-STMT").await;

    let places = timeline_place_rows(&pool, &RlsPredicate::Unrestricted)
        .await
        .unwrap();
    assert!(
        places.iter().any(|(id, _, _)| *id == real_place),
        "对照场所 MUST 可见（测试非空跑）"
    );
    assert!(
        places.iter().all(|(id, _, _)| *id != c4d_place),
        "C4D- 场所 MUST NOT 进入时空场所读径"
    );

    let events = timeline_event_rows(
        &pool,
        &RlsPredicate::Unrestricted,
        &RlsPredicate::Unrestricted,
    )
    .await
    .unwrap();
    assert!(
        events.iter().any(|row| row.0 == real_event),
        "对照事件 MUST 可见（测试非空跑）"
    );
    assert!(
        events.iter().any(|row| row.0 == real_statement),
        "statement 叶事实 MUST 进入时空事件读径"
    );
    assert!(
        events.iter().all(|row| row.0 != c4d_event),
        "C4D- 事件 MUST NOT 进入时空事件读径（即使坐标/载荷与 canonical 同形）"
    );

    purge(&pool, base).await;
    pool.close().await;
}
