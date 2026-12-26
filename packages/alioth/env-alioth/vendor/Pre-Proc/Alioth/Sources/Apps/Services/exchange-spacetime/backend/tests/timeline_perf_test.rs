//! EPI-NFR-01 / FDN-NFR-01 服务端时间轴性能验收（5k / 10k canonical 事件）。
//!
//! 口径：`spacetime_timeline` 在 5,000 事件下 P95 ≤ 1,500ms；在 10,000 条交换记录
//! 规模下 P95 ≤ 1,000ms。只覆盖服务端查询与装配；浏览器交互证据由 cta-epignosys
//! 真实 E2E 报告承担。阈值来自已准入需求 EPI-NFR-01 / FDN-NFR-01。

use std::time::{Duration, Instant};

use common::visibility::RlsPredicate;
use sqlx::PgPool;

use alioth_service_exchange_spacetime::services::spacetime_timeline;

const EVENTS_5K: i64 = 5_000;
const EVENTS_10K: i64 = 10_000;
const SEGMENT: i64 = EVENTS_10K + 100;

static SERIAL: std::sync::LazyLock<tokio::sync::Mutex<()>> =
    std::sync::LazyLock::new(|| tokio::sync::Mutex::new(()));

fn run_base() -> i64 {
    let micros = chrono::Utc::now()
        .timestamp_micros()
        .rem_euclid(1_000_000_000);
    8_300_000_000_000_000_000 + micros * 100_000
}

async fn purge(pool: &PgPool, base: i64) {
    let _ = ::common::testing::cleanup_exec!(
        pool,
        r#"DELETE FROM isahl."zc_id_event" WHERE id >= $1 AND id < $2"#,
        base,
        base + SEGMENT
    );
}

/// 一次性灌入 canonical 事件（TX/FHC/↓_EP + timeline 数组），满足统一读谓词。
async fn seed(pool: &PgPool, base: i64, count: i64) {
    sqlx::query(
        r#"
        INSERT INTO isahl."zc_id_even-log"
            (id, code, notice, qk_date, fk_place, timeline,
             dk_scene, dk_factor, dk_function, created_at, updated_at)
        SELECT $1 + g,
               'PERF-' || g,
               'perf event ' || g,
               NULL,
               NULL,
               '[]'::jsonb,
               (SELECT id FROM isahl.zc_id_scene WHERE code = 'TX' AND deleted_at IS NULL LIMIT 1),
               (SELECT id FROM isahl.zc_id_factor WHERE code = 'FHC' AND deleted_at IS NULL LIMIT 1),
               (SELECT id FROM isahl.zc_id_function WHERE code = '↓_EP' AND deleted_at IS NULL LIMIT 1),
               now(),
               now()
        FROM generate_series(1, $2) AS g
        "#,
    )
    .bind(base)
    .bind(count)
    .execute(pool)
    .await
    .expect("seed canonical events");
}

async fn p95(pool: &PgPool, iterations: usize) -> Duration {
    let mut samples: Vec<Duration> = Vec::with_capacity(iterations);
    for _ in 0..iterations {
        let started = Instant::now();
        let timeline = spacetime_timeline(
            pool,
            &RlsPredicate::Unrestricted,
            &RlsPredicate::Unrestricted,
            &RlsPredicate::Unrestricted,
        )
        .await
        .expect("timeline");
        samples.push(started.elapsed());
        assert!(
            !timeline.unplaced.is_empty(),
            "timeline must include seeded unplaced events"
        );
    }
    samples.sort();
    samples[(samples.len() as f64 * 0.95).ceil() as usize - 1]
}

#[tokio::test]
async fn timeline_5k_events_p95_within_budget() {
    let _guard = SERIAL.lock().await;
    let pool = common::testing::connect_test_db().await;
    let base = run_base();
    purge(&pool, base).await;
    seed(&pool, base, EVENTS_5K).await;
    let value = p95(&pool, 10).await;
    purge(&pool, base).await;
    assert!(
        value <= Duration::from_millis(1_500),
        "timeline 5k P95 {value:?} exceeds 1,500ms"
    );
}

#[tokio::test]
async fn timeline_10k_records_p95_within_budget() {
    let _guard = SERIAL.lock().await;
    let pool = common::testing::connect_test_db().await;
    let base = run_base();
    purge(&pool, base).await;
    seed(&pool, base, EVENTS_10K).await;
    let value = p95(&pool, 10).await;
    purge(&pool, base).await;
    assert!(
        value <= Duration::from_millis(1_000),
        "timeline 10k P95 {value:?} exceeds 1,000ms"
    );
}
