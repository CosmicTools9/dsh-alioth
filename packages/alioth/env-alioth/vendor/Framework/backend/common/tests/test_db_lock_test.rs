//! 共享测试库进程级锁回归：
//! - 子进程先持有 advisory lock 时，当前进程 `connect_test_db()` 必须等待其释放；
//! - 当前进程取得锁后，池内第二会话的 `pg_try_advisory_lock` 必须失败。

use common::testing::{connect_test_db, test_database_url};
use sqlx::{Connection, PgConnection};
use std::io::{BufRead, BufReader};
use std::process::{Command, Stdio};
use std::str::FromStr;
use std::time::{Duration, Instant};

#[tokio::test]
async fn shared_test_db_lock_serializes_processes_and_sessions() {
    let exe = std::env::current_exe().expect("定位当前测试二进制");
    let mut child = Command::new(&exe)
        .args([
            "--ignored",
            "--exact",
            "child_holds_shared_test_db_lock",
            "--nocapture",
        ])
        .env("ALIOTH_TEST_LOCK_CHILD_HOLD_MS", "2000")
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .spawn()
        .expect("启动持锁子进程");

    let stdout = child.stdout.take().expect("子进程 stdout");
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        for line in BufReader::new(stdout).lines().map_while(Result::ok) {
            let _ = tx.send(line);
        }
    });

    let deadline = Instant::now() + Duration::from_secs(30);
    let mut acquired = false;
    while Instant::now() < deadline {
        let remaining = deadline.saturating_duration_since(Instant::now());
        match rx.recv_timeout(remaining) {
            Ok(line) if line.contains("CHILD_LOCK_ACQUIRED") => {
                acquired = true;
                break;
            }
            Ok(_) => {}
            Err(_) => break,
        }
    }
    if !acquired {
        let _ = child.kill();
        let _ = child.wait();
        panic!("子进程未在 30s 内取得共享测试库锁");
    }

    let start = Instant::now();
    let pool = connect_test_db().await;
    let waited = start.elapsed();
    assert!(
        waited >= Duration::from_secs(1),
        "子进程持有共享测试库锁期间当前进程 MUST 等待（实际 {:.2}s）",
        waited.as_secs_f64()
    );

    let status = child.wait().expect("等待持锁子进程退出");
    assert!(status.success(), "持锁子进程失败：{status}");

    let db_name: String = sqlx::query_scalar("SELECT current_database()")
        .fetch_one(&pool)
        .await
        .expect("读取测试库名");
    let second_session: bool =
        sqlx::query_scalar("SELECT pg_try_advisory_lock(hashtext('alioth-test-db'), hashtext($1))")
            .bind(&db_name)
            .fetch_one(&pool)
            .await
            .expect("探测共享测试库锁");
    assert!(
        !second_session,
        "当前测试进程持有共享测试库锁期间，第二会话 MUST 无法取得 {db_name} 的锁"
    );
}

#[tokio::test]
async fn url_options_connector_reuses_lock_with_pool_options() {
    let url = common::testing::test_database_url();
    let pool = common::testing::connect_test_db_url_with_options(
        &url,
        sqlx::postgres::PgPoolOptions::new().max_connections(1),
    )
    .await;
    let one: i32 = sqlx::query_scalar("SELECT 1")
        .fetch_one(&pool)
        .await
        .expect("query via URL+options pool");
    assert_eq!(one, 1);
}

/// 阻塞 advisory lock 的环路等待由 PostgreSQL 死锁检测器打破（<= deadlock_timeout），
/// 不必等到 `ALIOTH_TEST_DB_LOCK_TIMEOUT_SECS` 超时。
#[tokio::test]
async fn blocking_advisory_lock_deadlock_is_detected_by_postgres() {
    let url = test_database_url();
    let opts = sqlx::postgres::PgConnectOptions::from_str(&url)
        .expect("parse test url")
        .application_name("alioth-test-deadlock-probe");
    let mut c1 = PgConnection::connect_with(&opts).await.expect("connect c1");
    let mut c2 = PgConnection::connect_with(&opts).await.expect("connect c2");
    let key_a = format!("deadlock-a-{}", std::process::id());
    let key_b = format!("deadlock-b-{}", std::process::id());
    let got1: bool = sqlx::query_scalar(
        "SELECT pg_try_advisory_lock(hashtext('alioth-test-db-deadlock'), hashtext($1))",
    )
    .bind(&key_a)
    .fetch_one(&mut c1)
    .await
    .expect("lock key_a on c1");
    let got2: bool = sqlx::query_scalar(
        "SELECT pg_try_advisory_lock(hashtext('alioth-test-db-deadlock'), hashtext($1))",
    )
    .bind(&key_b)
    .fetch_one(&mut c2)
    .await
    .expect("lock key_b on c2");
    assert!(got1 && got2, "probe keys MUST be free");
    let deadlock_timeout: String = sqlx::query_scalar("SHOW deadlock_timeout")
        .fetch_one(&mut c1)
        .await
        .expect("read deadlock_timeout");
    assert_ne!(
        deadlock_timeout.trim(),
        "0",
        "PG 死锁检测必须启用（deadlock_timeout != 0）"
    );

    let key_a_for_wait = key_a.clone();
    let key_b_for_wait = key_b.clone();
    let t1 = tokio::spawn(async move {
        sqlx::query("SELECT pg_advisory_lock(hashtext('alioth-test-db-deadlock'), hashtext($1))")
            .bind(&key_b_for_wait)
            .execute(&mut c1)
            .await
            .map_err(|e| e.to_string())
    });
    let t2 = tokio::spawn(async move {
        sqlx::query("SELECT pg_advisory_lock(hashtext('alioth-test-db-deadlock'), hashtext($1))")
            .bind(&key_a_for_wait)
            .execute(&mut c2)
            .await
            .map_err(|e| e.to_string())
    });
    let (r1, r2) = match tokio::time::timeout(Duration::from_secs(8), async {
        tokio::join!(t1, t2)
    })
    .await
    {
        Ok((a, b)) => (a.expect("join t1"), b.expect("join t2")),
        Err(_) => {
            let mut diag = PgConnection::connect_with(&opts)
                .await
                .expect("connect deadlock diagnostic");
            let activity: Vec<(i32, String, String, String)> = sqlx::query_as(
                "SELECT pid, application_name, state, COALESCE(wait_event_type, '') \
                 FROM pg_stat_activity WHERE datname = current_database() AND pid <> pg_backend_pid()",
            )
            .fetch_all(&mut diag)
            .await
            .unwrap_or_default();
            panic!("PG 未在 8s 内检测到 advisory lock 死锁；pg_stat_activity={activity:?}");
        }
    };
    let err = match (r1, r2) {
        (Err(e), _) => e,
        (_, Err(e)) => e,
        _ => panic!("PG MUST detect the advisory-lock deadlock and abort one waiter"),
    };
    let lower = err.to_lowercase();
    assert!(
        lower.contains("deadlock") || err.contains("死锁"),
        "应返回 PostgreSQL 死锁错误，实际：{err}"
    );
}

/// 仅由 `shared_test_db_lock_serializes_processes_and_sessions` 以子进程方式驱动。
#[tokio::test]
#[ignore = "由父进程测试通过子进程驱动"]
async fn child_holds_shared_test_db_lock() {
    let _pool = connect_test_db().await;
    println!("CHILD_LOCK_ACQUIRED");
    let hold_ms = std::env::var("ALIOTH_TEST_LOCK_CHILD_HOLD_MS")
        .ok()
        .and_then(|v| v.parse::<u64>().ok())
        .unwrap_or(1500);
    tokio::time::sleep(Duration::from_millis(hold_ms)).await;
}
