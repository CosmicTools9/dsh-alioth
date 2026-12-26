//! 审计 Outbox 集成测试（ADR D-010 链路：enqueue → worker 转写 → replay）。
//!
//! 测试表名带 `test_audit_` 前缀与 nanos 后缀，与真实审计数据隔离；
//! 每个用例结束清理自身产生的 outbox / data_change_logs 行。

use chrono::Utc;
use common::sql_dispatch::{DynamicSql, Ident, SqlLiteral, SqlPart};
use common::testing::connect_test_db;
use crud::audit_outbox::{
    enqueue, lag_stats, replay, AuditAction, AuditScope, OutboxEvent, OutboxWorker, ReplayFilter,
};
use sqlx::PgPool;

fn test_table() -> String {
    format!(
        "test_audit_{}",
        Utc::now().timestamp_nanos_opt().unwrap_or(0)
    )
}

async fn cleanup(pool: &PgPool, table: &str) {
    ::common::testing::cleanup_exec!(
        pool,
        "DELETE FROM isahl_audit.audit_outbox WHERE table_name = $1",
        table
    )
    .expect("cleanup outbox");
    ::common::testing::cleanup_exec!(
        pool,
        "DELETE FROM isahl_audit.data_change_logs WHERE table_name = $1",
        table
    )
    .expect("cleanup change logs");
}

/// 等待 outbox→data_change_logs 转写落库（有界轮询）。
///
/// 竞态背景：`OutboxWorker::run_once` 处理**全表**待转写行，测试二进制内并行用例
/// 的 worker 实例可能先用 `FOR UPDATE SKIP LOCKED` 领走本用例的行——此时本实例的
/// run_once 领不到，需等待对方提交。故断言前用有界轮询而非一次性读取。
async fn wait_relayed_identity(pool: &PgPool, table: &str) -> Option<String> {
    for _ in 0..40 {
        let row: Option<Option<String>> = sqlx::query_scalar(
            "SELECT performed_by_email FROM isahl_audit.data_change_logs WHERE table_name = $1",
        )
        .bind(table)
        .fetch_optional(pool)
        .await
        .expect("轮询血缘落库行");
        if let Some(identity) = row {
            return identity;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    None
}

fn event(table: &str, record_id: i64, action: AuditAction) -> OutboxEvent {
    OutboxEvent::new(table, record_id, action)
        .with_user(1)
        .with_values(
            None::<&serde_json::Value>,
            Some(&serde_json::json!({"id": record_id, "notice": "test"})),
        )
}

#[tokio::test]
async fn enqueue_inserts_pending_row() {
    let pool = connect_test_db().await;
    let table = test_table();

    let id = enqueue(&pool, &event(&table, 1001, AuditAction::Insert))
        .await
        .expect("enqueue");
    assert!(id > 0);

    let (status, tx_id): (String, Option<String>) =
        sqlx::query_as("SELECT status, transaction_id FROM isahl_audit.audit_outbox WHERE id = $1")
            .bind(id)
            .fetch_one(&pool)
            .await
            .expect("fetch outbox row");
    assert_eq!(status, "pending");
    assert!(tx_id.is_some(), "transaction_id 应由 DB 惰性生成");

    cleanup(&pool, &table).await;
}

#[tokio::test]
async fn audit_scope_groups_transaction_id() {
    let pool = connect_test_db().await;
    let table = test_table();

    let tx_id = AuditScope::new_tx_id(&pool).await.expect("new tx id");
    let (id1, id2) = AuditScope::scope(tx_id.clone(), async {
        let a = enqueue(&pool, &event(&table, 2001, AuditAction::Insert))
            .await
            .expect("enqueue 1");
        let b = enqueue(&pool, &event(&table, 2002, AuditAction::Update))
            .await
            .expect("enqueue 2");
        (a, b)
    })
    .await;

    let ids: Vec<String> = sqlx::query_scalar(
        "SELECT transaction_id FROM isahl_audit.audit_outbox WHERE id = ANY($1) ORDER BY id",
    )
    .bind(vec![id1, id2])
    .fetch_all(&pool)
    .await
    .expect("fetch tx ids");
    assert_eq!(ids.len(), 2);
    assert!(
        ids.iter().all(|t| t == &tx_id),
        "scope 内两次写入应共享同一 transaction_id"
    );

    cleanup(&pool, &table).await;
}

#[tokio::test]
async fn actor_scope_populates_operator_identity() {
    let pool = connect_test_db().await;
    let table = test_table();

    // 作用域内：操作者标识由请求作用域自动注入（无需逐调用点传参），
    // 且经 worker 转写后 data_change_logs 同行保留（SECURITY_SPEC §10.1 口径）。
    let outbox_id = AuditScope::actor_scope(
        "alice".to_string(),
        enqueue(&pool, &event(&table, 3002, AuditAction::Insert)),
    )
    .await
    .expect("enqueue in actor scope");
    let scoped: Option<String> =
        sqlx::query_scalar("SELECT performed_by_email FROM isahl_audit.audit_outbox WHERE id = $1")
            .bind(outbox_id)
            .fetch_one(&pool)
            .await
            .expect("fetch outbox identity");
    assert_eq!(
        scoped.as_deref(),
        Some("alice"),
        "作用域内写入须带上操作者标识（血缘面口径 = username）"
    );

    // 队列可能积压其他写入源的存量行（claim 按 id 升序批领 100/轮）——循环领批直到本行转写
    let worker = OutboxWorker::new(pool.clone());
    let mut relayed = None;
    for _ in 0..60 {
        worker.run_once().await.expect("run_once");
        relayed = wait_relayed_identity(&pool, &table).await;
        if relayed.is_some() {
            break;
        }
    }
    assert_eq!(relayed.as_deref(), Some("alice"), "转写后标识须保留");

    // 作用域外（异步子任务等）：行仍写入，标识允许为空——不因缺失丢事件
    let unscoped_id = enqueue(&pool, &event(&table, 3003, AuditAction::Insert))
        .await
        .expect("enqueue outside scope");
    let unscoped: Option<String> =
        sqlx::query_scalar("SELECT performed_by_email FROM isahl_audit.audit_outbox WHERE id = $1")
            .bind(unscoped_id)
            .fetch_one(&pool)
            .await
            .expect("fetch unscoped identity");
    assert_eq!(unscoped, None, "无作用域时标识为空（行仍须写入）");

    cleanup(&pool, &table).await;
}

#[tokio::test]
async fn worker_relays_to_change_logs() {
    let pool = connect_test_db().await;
    let table = test_table();

    let outbox_id = enqueue(&pool, &event(&table, 3001, AuditAction::Update))
        .await
        .expect("enqueue");
    let expected_ts: chrono::DateTime<Utc> =
        sqlx::query_scalar("SELECT action_timestamp FROM isahl_audit.audit_outbox WHERE id = $1")
            .bind(outbox_id)
            .fetch_one(&pool)
            .await
            .expect("fetch outbox ts");

    let worker = OutboxWorker::new(pool.clone());

    // data_change_logs 有对应行，action_timestamp 透传业务事务时刻
    // （行可能由并行用例的 worker 实例先行转写 → 有界轮询，避免竞态抖动；
    //   队列可能积压存量行 → 每轮先领批再查，本行 id 最新需多轮才轮到）
    let (action, record_id, ts): (String, i64, chrono::DateTime<Utc>) = {
        let mut found = None;
        for _ in 0..60 {
            let _ = worker.run_once().await.expect("run_once");
            let row: Option<(String, i64, chrono::DateTime<Utc>)> = sqlx::query_as(
                "SELECT action, record_id, action_timestamp FROM isahl_audit.data_change_logs WHERE table_name = $1",
            )
            .bind(&table)
            .fetch_optional(&pool)
            .await
            .expect("轮询血缘落库行");
            if row.is_some() {
                found = row;
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
        found.expect("data_change_logs row 应在有界等待内出现")
    };
    assert_eq!(action, "UPDATE");
    assert_eq!(record_id, 3001);
    assert_eq!(
        ts, expected_ts,
        "action_timestamp 必须透传 outbox 行创建时刻（物理时间锚）"
    );

    // outbox 行已标记 done
    let status: String =
        sqlx::query_scalar("SELECT status FROM isahl_audit.audit_outbox WHERE id = $1")
            .bind(outbox_id)
            .fetch_one(&pool)
            .await
            .expect("fetch status");
    assert_eq!(status, "done");

    cleanup(&pool, &table).await;
}

#[tokio::test]
async fn replay_resets_failed_and_dead() {
    let pool = connect_test_db().await;
    let table = test_table();

    let id = enqueue(&pool, &event(&table, 4001, AuditAction::Delete))
        .await
        .expect("enqueue");
    // 模拟失败终态
    sqlx::query(
        "UPDATE isahl_audit.audit_outbox SET status = 'dead', attempts = 9, last_error = 'poison' WHERE id = $1",
    )
    .bind(id)
    .execute(&pool)
    .await
    .expect("mark dead");

    let n = replay(&pool, &ReplayFilter::default())
        .await
        .expect("replay");
    assert!(n >= 1);

    let (status, err): (String, Option<String>) =
        sqlx::query_as("SELECT status, last_error FROM isahl_audit.audit_outbox WHERE id = $1")
            .bind(id)
            .fetch_one(&pool)
            .await
            .expect("fetch after replay");
    assert_eq!(status, "pending");
    assert!(err.is_none(), "重放应清除 last_error");

    cleanup(&pool, &table).await;
}

#[tokio::test]
async fn lag_stats_reports_backlog() {
    let pool = connect_test_db().await;
    let table = test_table();

    enqueue(&pool, &event(&table, 5001, AuditAction::Insert))
        .await
        .expect("enqueue");

    let (n, age) = lag_stats(&pool).await.expect("lag stats");
    assert!(n >= 1, "应观测到至少一条积压");
    assert!(age.is_some(), "积压存在时最老年龄应可读");

    cleanup(&pool, &table).await;
}

/// slow path：poison 行（relay 时被临时 CHECK 约束拒绝）使整批原子转写失败 →
/// 降级逐条 → 正常行照常转写，poison 行退避重试，超阈值标 dead 且不阻塞同伴。
/// poison 表名与约束名带 nanos 唯一后缀，并行测试互不影响。
#[tokio::test]
async fn worker_degrades_and_marks_poison_dead() {
    let pool = connect_test_db().await;
    let table = test_table();
    let suffix = Utc::now().timestamp_nanos_opt().unwrap_or(0);
    let poison_table = format!("test_audit_poison_{}", suffix);
    let constraint = format!("tmp_reject_poison_{}", suffix);

    // 临时约束：relay 写 poison_table 必失败（NOT VALID 仅约束新写入）
    sqlx::query(
        DynamicSql::build(
            "ALTER TABLE isahl_audit.data_change_logs ADD CONSTRAINT {} CHECK (table_name != {}) NOT VALID",
            &[
                SqlPart::Ident(Ident::parse(&constraint).expect("约束名合法")),
                SqlPart::Literal(SqlLiteral::parse(&poison_table).expect("表名字面量合法")),
            ],
        )
        .expect("装配 DDL")
        .sql_safe(),
    )
    .execute(&pool)
    .await
    .expect("add reject constraint");

    let result = async {
        // 一条正常 + 一条 poison
        let good_id = enqueue(&pool, &event(&table, 6001, AuditAction::Insert))
            .await
            .expect("enqueue good");
        let poison_id = enqueue(&pool, &event(&poison_table, 6002, AuditAction::Insert))
            .await
            .expect("enqueue poison");

        let mut worker = OutboxWorker::new(pool.clone());
        worker.max_attempts = 2;

        // 第 1 轮：fast path 批原子失败 → slow path 逐条：good done，poison failed
        // （队列可能积压存量行 → 循环领批直到 good 行被领取转写）
        let mut n = 0usize;
        for _ in 0..60 {
            n = worker.run_once().await.expect("run_once 1");
            let st: String =
                sqlx::query_scalar("SELECT status FROM isahl_audit.audit_outbox WHERE id = $1")
                    .bind(good_id)
                    .fetch_one(&pool)
                    .await
                    .expect("good status probe");
            if st == "done" {
                break;
            }
        }
        assert!(n >= 1, "正常行应被逐条转写");

        let good_status: String =
            sqlx::query_scalar("SELECT status FROM isahl_audit.audit_outbox WHERE id = $1")
                .bind(good_id)
                .fetch_one(&pool)
                .await
                .expect("good status");
        assert_eq!(good_status, "done", "poison 不得阻塞同伴");

        // 第 2 轮：拨回退避窗口（指数退避 next_retry_at 默认 5s 后），poison attempts 达阈值 → dead
        sqlx::query(
            "UPDATE isahl_audit.audit_outbox SET next_retry_at = now() - interval '1 second' WHERE id = $1",
        )
        .bind(poison_id)
        .execute(&pool)
        .await
        .expect("rewind backoff");
        // 第 2 轮起：循环领批直到 poison 达阈值标 dead（积压存量行同理需多轮）
        let mut poison_dead = false;
        for _ in 0..60 {
            let _ = worker.run_once().await.expect("run_once 2");
            sqlx::query(
                "UPDATE isahl_audit.audit_outbox SET next_retry_at = now() - interval '1 second' WHERE id = $1 AND status != 'dead'",
            )
            .bind(poison_id)
            .execute(&pool)
            .await
            .expect("rewind backoff");
            let st: String =
                sqlx::query_scalar("SELECT status FROM isahl_audit.audit_outbox WHERE id = $1")
                    .bind(poison_id)
                    .fetch_one(&pool)
                    .await
                    .expect("poison status probe");
            if st == "dead" {
                poison_dead = true;
                break;
            }
        }
        assert!(poison_dead, "poison 应在有界轮次内标 dead");
        let (poison_status, attempts): (String, i32) =
            sqlx::query_as("SELECT status, attempts FROM isahl_audit.audit_outbox WHERE id = $1")
                .bind(poison_id)
                .fetch_one(&pool)
                .await
                .expect("poison status");
        assert_eq!(poison_status, "dead", "超阈值 poison 应标 dead 死信");
        assert!(attempts >= 2);

        // data_change_logs 只有正常行的记录
        let log_count: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM isahl_audit.data_change_logs WHERE table_name = $1",
        )
        .bind(&table)
        .fetch_one(&pool)
        .await
        .expect("log count");
        assert_eq!(log_count, 1, "仅正常行转写成功");

        cleanup(&pool, &table).await;
        cleanup(&pool, &poison_table).await;
    }
    .await;

    let drop_sql = DynamicSql::build(
        "ALTER TABLE isahl_audit.data_change_logs DROP CONSTRAINT IF EXISTS {}",
        &[SqlPart::Ident(
            Ident::parse(&constraint).expect("constraint name"),
        )],
    )
    .expect("assemble drop constraint sql");
    sqlx::query(drop_sql.sql_safe())
        .execute(&pool)
        .await
        .expect("drop reject constraint");

    result
}
