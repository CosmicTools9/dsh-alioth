//! trigger-registry 集成测试：默认 MV 刷新加固（title 探测错误 / 会话锁解锁故障）。
//!
//! 需要 DATABASE_URL 测试库；无需 DROP 视图 DDL 的用例常规运行，缺视图 DDL 用例保留
//! `#[ignore]`（不放宽 DDL guard）。

use common::testing::{connect_test_db, connect_test_db_with_options};
use runtime_contract::refinement::UnlockResult;
use sqlx::postgres::PgPoolOptions;
use sqlx::{PgConnection, PgPool};
use std::time::Duration;

static DB_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// populated 探测查询错误 MUST 返回 Err（不得 `unwrap_or(false)` 降级为非并发全锁
/// REFRESH，也不得把错误吞成 Ok）；事务已中止时探测查询失败是最直接的确定性负例。
#[tokio::test]
async fn title_populated_probe_error_is_not_swallowed_into_ok() {
    let pool = connect_test_db().await;
    let mut tx = pool.begin().await.expect("begin aborted probe tx");
    assert!(
        sqlx::query("SELECT 1 / 0").execute(&mut *tx).await.is_err(),
        "fixture must abort the transaction"
    );
    let result =
        trigger_registry::mv_refinement::refresh_mv_title_ownership_existing_conn(&mut tx).await;
    tx.rollback().await.expect("rollback aborted probe tx");
    let error = result.expect_err(
        "populated probe error MUST return Err (not fall back to non-concurrent refresh or Ok)",
    );
    assert!(
        error.contains("populated"),
        "error must identify the populated probe failure: {error}"
    );
}

/// 视图缺失时 populated 探测为空 MUST 返回 SkippedMissing，不得落入非并发全锁
/// REFRESH 分支（旧 unwrap_or(false) 会把探测错误/缺失当作未填充）。
///
/// 本用例 DROP MATERIALIZED VIEW 属 DDL（由测试库 DDL guard 授权），保留 `#[ignore]`；
/// 不放宽 guard，也不把 DDL 场景混入常规运行。
#[tokio::test]
#[ignore = "需 DATABASE_URL 测试库；含 DROP MATERIALIZED VIEW DDL"]
async fn title_existing_missing_view_skips_without_nonconcurrent_refresh() {
    let _guard = DB_LOCK.lock().await;
    let pool = connect_test_db().await;
    sqlx::query("DROP MATERIALIZED VIEW IF EXISTS isahl.mv_title_ownership CASCADE")
        .execute(&pool)
        .await
        .expect("drop title mv");
    let mut tx = pool.begin().await.expect("begin missing probe tx");
    let result =
        trigger_registry::mv_refinement::refresh_mv_title_ownership_existing_conn(&mut tx).await;
    tx.rollback().await.expect("rollback missing probe tx");
    let restore = trigger_registry::stock_materialization::ensure_mv_title_ownership(&pool).await;
    assert_eq!(
        result.expect("missing view probe must not error"),
        trigger_registry::mv_refinement::MvRefreshOutcome::SkippedMissing,
        "missing view must report SkippedMissing without non-concurrent refresh"
    );
    restore.expect("ensure restores existing title view");
}

async fn backend_pid(conn: &mut PgConnection) -> i32 {
    sqlx::query_scalar("SELECT pg_backend_pid()")
        .fetch_one(&mut *conn)
        .await
        .expect("backend pid")
}

/// 断言 finish_refresh_session 之后物理连接确实关闭（池重连得到新 backend pid），
/// 且旧 pid 从 pg_stat_activity / pg_locks 消失（无残留 advisory lock）。
async fn assert_closed_and_unlocked(pool: &PgPool, old_pid: i32) {
    let mut conn = pool.acquire().await.expect("acquire post-close connection");
    let new_pid: i32 = sqlx::query_scalar("SELECT pg_backend_pid()")
        .fetch_one(&mut *conn)
        .await
        .expect("new backend pid");
    assert_ne!(
        new_pid, old_pid,
        "finish_refresh_session MUST close physical connection, not return it to pool"
    );

    for _ in 0..100 {
        let alive: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM pg_stat_activity WHERE pid = $1")
            .bind(old_pid)
            .fetch_one(&mut *conn)
            .await
            .expect("pg_stat_activity");
        if alive == 0 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let alive: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM pg_stat_activity WHERE pid = $1")
        .bind(old_pid)
        .fetch_one(&mut *conn)
        .await
        .expect("pg_stat_activity final");
    assert_eq!(
        alive, 0,
        "closed physical connection MUST disappear from pg_stat_activity"
    );
    let residual: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM pg_locks WHERE locktype = 'advisory' AND pid = $1",
    )
    .bind(old_pid)
    .fetch_one(&mut *conn)
    .await
    .expect("pg_locks");
    assert_eq!(
        residual, 0,
        "closed session MUST leave no residual advisory lock"
    );
}

/// 真实故障注入（unlock 返回 false：本会话不再持有 session advisory lock）：
/// finish_refresh_session MUST 关闭物理连接而不把可能带锁的连接归还池。
#[tokio::test]
async fn finish_refresh_session_unlock_false_closes_physical_connection() {
    let pool = connect_test_db_with_options(PgPoolOptions::new().max_connections(1)).await;
    let mut conn = pool.acquire().await.expect("acquire connection");
    let pid = backend_pid(&mut conn).await;
    trigger_registry::mv_refinement::lock_mv_inventory_refresh_session(&mut conn)
        .await
        .expect("hold session advisory lock");
    // 手动先释放锁，使随后的公开 unlock 返回 false（本会话并未持有该锁）。
    let released: bool = sqlx::query_scalar("SELECT pg_advisory_unlock(hashtext($1))")
        .bind("isahl.mv_inventory:refresh")
        .fetch_one(&mut *conn)
        .await
        .expect("manual unlock fixture");
    assert!(released, "fixture must release session advisory lock");
    let (unlock_result, unlock) =
        trigger_registry::mv_refinement::unlock_mv_inventory_refresh_session_observed(&mut conn)
            .await;
    assert_eq!(
        unlock_result,
        UnlockResult::ReturnedFalse,
        "double unlock MUST classify as returnedFalse"
    );
    assert!(unlock.is_err(), "double unlock MUST report error");
    let result =
        trigger_registry::mv_refinement::finish_refresh_session(conn, unlock, Ok::<(), String>(()))
            .await;
    assert!(
        result.is_err(),
        "finish_refresh_session MUST propagate unlock error"
    );
    assert_closed_and_unlocked(&pool, pid).await;
}

/// 真实正常路径：持锁连接 unlock 观测 MUST 分类为 Ok 并成功释放会话锁。
#[tokio::test]
async fn unlock_observed_reports_ok_for_held_session_lock() {
    let pool = connect_test_db_with_options(PgPoolOptions::new().max_connections(1)).await;
    let mut conn = pool.acquire().await.expect("acquire connection");
    trigger_registry::mv_refinement::lock_mv_inventory_refresh_session(&mut conn)
        .await
        .expect("hold session advisory lock");
    let (unlock_result, unlock) =
        trigger_registry::mv_refinement::unlock_mv_inventory_refresh_session_observed(&mut conn)
            .await;
    assert_eq!(unlock_result, UnlockResult::Ok);
    assert!(unlock.is_ok(), "held session lock unlock MUST succeed");
}

/// 真实故障注入（unlock SQL 错误：aborted transaction 使 unlock 查询返回 25P02，
/// 后端进程仍存活且仍持 session advisory lock）：
/// finish_refresh_session MUST 关闭物理连接，使会话锁随连接终结释放，不污染连接池。
#[tokio::test]
async fn finish_refresh_session_unlock_sql_error_closes_physical_connection() {
    let pool = connect_test_db_with_options(PgPoolOptions::new().max_connections(1)).await;
    let mut conn = pool.acquire().await.expect("acquire connection");
    let pid = backend_pid(&mut conn).await;
    trigger_registry::mv_refinement::lock_mv_inventory_refresh_session(&mut conn)
        .await
        .expect("hold session advisory lock");
    sqlx::query("BEGIN")
        .execute(&mut *conn)
        .await
        .expect("begin fixture tx");
    assert!(
        sqlx::query("SELECT 1 / 0")
            .execute(&mut *conn)
            .await
            .is_err(),
        "fixture must abort transaction"
    );
    let (unlock_result, unlock) =
        trigger_registry::mv_refinement::unlock_mv_inventory_refresh_session_observed(&mut conn)
            .await;
    assert_eq!(
        unlock_result,
        UnlockResult::Error,
        "aborted transaction MUST classify as unlock SQL error"
    );
    match &unlock {
        Err(error) => assert!(
            error.contains("refresh session unlock"),
            "aborted transaction must yield unlock SQL error: {error}"
        ),
        Ok(()) => panic!("aborted transaction unlock MUST return SQL error"),
    }
    let result =
        trigger_registry::mv_refinement::finish_refresh_session(conn, unlock, Ok::<(), String>(()))
            .await;
    assert!(
        result.is_err(),
        "finish_refresh_session MUST propagate unlock SQL error"
    );
    assert_closed_and_unlocked(&pool, pid).await;
}
