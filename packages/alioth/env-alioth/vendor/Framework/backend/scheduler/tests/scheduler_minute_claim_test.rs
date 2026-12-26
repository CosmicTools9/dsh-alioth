//! 调度分钟持久认领集成测试（真实 DB）
//!
//! 验证：
//! - 两个独立 `SchedulerService` 并发与串行同分钟 handler 调用总数 = 1；
//! - 新建实例模拟重启同分钟不重跑；
//! - handler 失败留痕（failed + 错误文本）且第二副本不重复；
//! - 未注册 handler 记录 `no_handler`，不冒充成功；
//! - 认领 code 为确定性 `plan-exec-{plan_id}-{epoch_minute}` 且仅一条记录。
//!
//! 串行：本文件内共享静态互斥（同 `scheduler_integration.rs`），并配合仓库
//! DB 测试串行运行器（`scripts/cargo-test.sh -p framework-scheduler --test ...` 注入
//! `RUST_TEST_THREADS=1`）；跨进程由 `connect_test_db()` 的共享测试库锁互斥。

use async_trait::async_trait;
use chrono::Utc;
use framework_scheduler::{
    ScheduledHandler, SchedulerContext, SchedulerError, SchedulerResult, SchedulerService,
};
use sqlx::PgPool;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

async fn test_pool() -> PgPool {
    common::testing::connect_test_db().await
}

fn serial_lock() -> &'static tokio::sync::Mutex<()> {
    static L: std::sync::LazyLock<tokio::sync::Mutex<()>> =
        std::sync::LazyLock::new(|| tokio::sync::Mutex::new(()));
    &L
}

/// 避开 UTc 分钟边界：临近整分钟时等到下一分钟初段，确保同一测试内多次扫描处于同一
/// epoch 分钟（调度器按 `Utc::now().timestamp() / 60` 计算认领分钟）。
async fn wait_for_safe_minute() {
    let sec = Utc::now().timestamp().rem_euclid(60);
    if sec >= 50 {
        let wait_secs = (60 - sec) as u64 + 1;
        tokio::time::sleep(std::time::Duration::from_secs(wait_secs)).await;
    }
}

struct TestHandler {
    code: String,
    calls: Arc<AtomicU64>,
    fail: bool,
}

#[async_trait]
impl ScheduledHandler for TestHandler {
    fn plan_code(&self) -> &str {
        &self.code
    }

    async fn run(&self, _ctx: &SchedulerContext) -> Result<SchedulerResult, SchedulerError> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        if self.fail {
            Err(SchedulerError::Internal(
                "scheduler-claim-test-boom".to_string(),
            ))
        } else {
            Ok(SchedulerResult {
                summary: "claim test ok".to_string(),
                processed: 1,
            })
        }
    }
}

/// 阻塞 handler：进入后释放 entered 信号并等待 release 信号，用于模拟持锁活跃执行
struct BlockingHandler {
    code: String,
    calls: Arc<AtomicU64>,
    entered: Arc<tokio::sync::Semaphore>,
    release: Arc<tokio::sync::Semaphore>,
}

#[async_trait]
impl ScheduledHandler for BlockingHandler {
    fn plan_code(&self) -> &str {
        &self.code
    }

    async fn run(&self, _ctx: &SchedulerContext) -> Result<SchedulerResult, SchedulerError> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        self.entered.add_permits(1);
        let _permit = self
            .release
            .acquire()
            .await
            .expect("blocking handler release permit");
        Ok(SchedulerResult {
            summary: "blocked then ok".to_string(),
            processed: 1,
        })
    }
}

async fn seed_test_plan(pool: &PgPool, code: &str, cron: &str) -> i64 {
    // 坐标三元组（§6.12 声明即必须）：plan-perform 族坐标与既有调度测试同源
    let (dk_scene, dk_factor, dk_function) = ontology_binding::resolve(pool, ("JE", "FMA", "↓_CH"))
        .await
        .expect("resolve plan coords");
    sqlx::query_scalar(
        r#"
        INSERT INTO isahl."zc_id_plan-perform"
            (notice, code, cron, created_by_id, dk_scene, dk_factor, dk_function)
        VALUES ($1, $2, $3, 1, $4, $5, $6)
        RETURNING id
        "#,
    )
    .bind(format!("scheduler-claim-test-{code}"))
    .bind(code)
    .bind(cron)
    .bind(dk_scene)
    .bind(dk_factor)
    .bind(dk_function)
    .fetch_one(pool)
    .await
    .expect("insert test plan")
}

async fn cleanup_plan(pool: &PgPool, plan_id: i64) {
    sqlx::query(
        r#"DELETE FROM isahl."zc_id_oper-planing"
           WHERE fk_subject = $1 AND code LIKE ('plan-exec-' || $1::text || '%')"#,
    )
    .bind(plan_id)
    .execute(pool)
    .await
    .expect("cleanup oper-planing");
    sqlx::query(r#"DELETE FROM isahl."zc_id_plan-perform" WHERE id = $1"#)
        .bind(plan_id)
        .execute(pool)
        .await
        .expect("cleanup plan");
}

/// 查询某 plan 的分钟认领记录：(code, status, plan_code, error, comments)
type ClaimRow = (
    String,
    Option<String>,
    Option<String>,
    Option<String>,
    Option<String>,
);

async fn claim_rows(pool: &PgPool, plan_id: i64) -> Vec<ClaimRow> {
    sqlx::query_as(
        r#"
        SELECT code,
               meta->'scheduler'->>'status',
               meta->'scheduler'->>'plan_code',
               meta->'scheduler'->>'error',
               comments
        FROM isahl."zc_id_oper-planing"
        WHERE fk_subject = $1
          AND code LIKE ('plan-exec-' || $1::text || '-%')
        ORDER BY id
        "#,
    )
    .bind(plan_id)
    .fetch_all(pool)
    .await
    .expect("query claim rows")
}

#[tokio::test]
async fn concurrent_and_serial_replicas_run_handler_once_per_minute() {
    let _serial = serial_lock().lock().await;
    let pool = test_pool().await;
    wait_for_safe_minute().await;
    let minute = Utc::now().timestamp() / 60;

    let code = format!("t-claim-conc-{}", std::process::id());
    let plan_id = seed_test_plan(&pool, &code, "*/1 * * * *").await;
    let calls = Arc::new(AtomicU64::new(0));

    let svc_a = Arc::new(SchedulerService::new(pool.clone()));
    let svc_b = Arc::new(SchedulerService::new(pool.clone()));
    for svc in [&svc_a, &svc_b] {
        svc.register(Arc::new(TestHandler {
            code: code.clone(),
            calls: calls.clone(),
            fail: false,
        }))
        .await;
    }

    // 并发：两个独立实例同时扫描
    let (ra, rb) = tokio::join!(svc_a.scan_once(), svc_b.scan_once());
    ra.expect("scan a");
    rb.expect("scan b");
    assert_eq!(
        calls.load(Ordering::SeqCst),
        1,
        "并发双副本同分钟 handler 调用总数 MUST = 1"
    );

    // 串行：锁释放后另一副本/再次扫描同分钟不得重跑
    svc_a.scan_once().await.expect("serial scan a");
    svc_b.scan_once().await.expect("serial scan b");
    assert_eq!(
        calls.load(Ordering::SeqCst),
        1,
        "串行同分钟扫描 handler 调用总数 MUST 仍 = 1"
    );

    let rows = claim_rows(&pool, plan_id).await;
    assert_eq!(rows.len(), 1, "同分钟只应有一条认领执行记录");
    assert_eq!(
        rows[0].0,
        format!("plan-exec-{plan_id}-{minute}"),
        "认领 code MUST 为确定性 plan-exec-{{plan_id}}-{{epoch_minute}}"
    );
    assert_eq!(rows[0].1.as_deref(), Some("succeeded"));
    assert_eq!(rows[0].2.as_deref(), Some(code.as_str()));

    cleanup_plan(&pool, plan_id).await;
}

#[tokio::test]
async fn new_instance_same_minute_does_not_rerun_after_restart() {
    let _serial = serial_lock().lock().await;
    let pool = test_pool().await;
    wait_for_safe_minute().await;
    let minute = Utc::now().timestamp() / 60;

    let code = format!("t-claim-restart-{}", std::process::id());
    let plan_id = seed_test_plan(&pool, &code, "*/1 * * * *").await;
    let calls = Arc::new(AtomicU64::new(0));

    let svc_before = Arc::new(SchedulerService::new(pool.clone()));
    svc_before
        .register(Arc::new(TestHandler {
            code: code.clone(),
            calls: calls.clone(),
            fail: false,
        }))
        .await;
    svc_before.scan_once().await.expect("pre-restart scan");
    assert_eq!(calls.load(Ordering::SeqCst), 1);

    // 新建实例（进程内缓存为空）模拟重启：依赖 DB 持久认领冲突阻止重跑
    let svc_after = Arc::new(SchedulerService::new(pool.clone()));
    svc_after
        .register(Arc::new(TestHandler {
            code: code.clone(),
            calls: calls.clone(),
            fail: false,
        }))
        .await;
    svc_after.scan_once().await.expect("post-restart scan");

    assert_eq!(
        calls.load(Ordering::SeqCst),
        1,
        "重启后同分钟新实例 MUST 不重跑 handler"
    );
    let rows = claim_rows(&pool, plan_id).await;
    assert_eq!(rows.len(), 1, "重启后同分钟仍只应有一条认领记录");
    assert_eq!(rows[0].0, format!("plan-exec-{plan_id}-{minute}"));
    assert_eq!(rows[0].1.as_deref(), Some("succeeded"));

    cleanup_plan(&pool, plan_id).await;
}

#[tokio::test]
async fn failure_is_recorded_and_second_replica_does_not_repeat() {
    let _serial = serial_lock().lock().await;
    let pool = test_pool().await;
    wait_for_safe_minute().await;

    let code = format!("t-claim-fail-{}", std::process::id());
    let plan_id = seed_test_plan(&pool, &code, "*/1 * * * *").await;
    let calls = Arc::new(AtomicU64::new(0));

    let svc_a = Arc::new(SchedulerService::new(pool.clone()));
    svc_a
        .register(Arc::new(TestHandler {
            code: code.clone(),
            calls: calls.clone(),
            fail: true,
        }))
        .await;
    svc_a.scan_once().await.expect("first failing scan");
    assert_eq!(calls.load(Ordering::SeqCst), 1);

    let rows = claim_rows(&pool, plan_id).await;
    assert_eq!(rows.len(), 1, "失败也应回填同一条执行记录");
    assert_eq!(
        rows[0].1.as_deref(),
        Some("failed"),
        "失败 MUST 留痕为 failed"
    );
    let error_text = rows[0].3.as_deref().unwrap_or_default();
    assert!(
        error_text.contains("scheduler-claim-test-boom"),
        "失败记录 MUST 包含错误文本，实际: {error_text}"
    );
    let comments = rows[0].4.as_deref().unwrap_or_default();
    assert!(
        comments.contains("执行失败"),
        "comments 应标明失败，实际: {comments}"
    );

    // 第二副本（新实例）+ 原实例同分钟重扫：不得重复执行，失败记录保持一条
    let svc_b = Arc::new(SchedulerService::new(pool.clone()));
    svc_b
        .register(Arc::new(TestHandler {
            code: code.clone(),
            calls: calls.clone(),
            fail: true,
        }))
        .await;
    svc_b.scan_once().await.expect("second replica scan");
    svc_a.scan_once().await.expect("same replica rescan");

    assert_eq!(
        calls.load(Ordering::SeqCst),
        1,
        "失败后同分钟默认不自动重跑，第二副本也不得重复"
    );
    let rows_after = claim_rows(&pool, plan_id).await;
    assert_eq!(rows_after.len(), 1, "同分钟失败记录仍只有一条");
    assert_eq!(rows_after[0].1.as_deref(), Some("failed"));

    cleanup_plan(&pool, plan_id).await;
}

#[tokio::test]
async fn unregistered_handler_records_no_handler_not_success() {
    let _serial = serial_lock().lock().await;
    let pool = test_pool().await;
    wait_for_safe_minute().await;

    let code = format!("t-claim-nohandler-{}", std::process::id());
    let plan_id = seed_test_plan(&pool, &code, "*/1 * * * *").await;

    let svc = Arc::new(SchedulerService::new(pool.clone()));
    svc.scan_once().await.expect("scan without handler");

    let rows = claim_rows(&pool, plan_id).await;
    assert_eq!(rows.len(), 1, "无 handler 计划到点仍应记录一条");
    assert_eq!(
        rows[0].1.as_deref(),
        Some("no_handler"),
        "未注册 handler MUST 标记 no_handler"
    );
    assert_ne!(
        rows[0].1.as_deref(),
        Some("succeeded"),
        "未注册 handler MUST NOT 冒充成功"
    );
    let comments = rows[0].4.as_deref().unwrap_or_default();
    assert!(
        comments.contains("无业务 handler"),
        "comments 应明确无业务 handler，实际: {comments}"
    );

    // 新实例同分钟不重复写记录
    let svc_b = Arc::new(SchedulerService::new(pool.clone()));
    svc_b
        .scan_once()
        .await
        .expect("second scan without handler");
    let rows_after = claim_rows(&pool, plan_id).await;
    assert_eq!(rows_after.len(), 1, "同分钟不应重复写 no_handler 记录");

    cleanup_plan(&pool, plan_id).await;
}

#[tokio::test]
async fn leftover_started_without_plan_lock_is_marked_interrupted_unknown() {
    let _serial = serial_lock().lock().await;
    let pool = test_pool().await;
    wait_for_safe_minute().await;
    let minute = Utc::now().timestamp() / 60;

    let plan_code = format!("t-claim-interrupted-{}", std::process::id());
    let plan_id = seed_test_plan(&pool, &plan_code, "*/1 * * * *").await;
    common::plan_execution::ensure_plan_execution_claim_index(&pool)
        .await
        .expect("ensure claim index");
    // 手工遗留 started + 不持 plan 锁：模拟上一持锁执行在回填前失联/崩溃
    let claim = common::plan_execution::claim_plan_execution(
        &pool,
        plan_id,
        &plan_code,
        minute,
        common::SYSTEM_USER_ID,
    )
    .await
    .expect("manual claim")
    .expect("claim inserted");

    let calls = Arc::new(AtomicU64::new(0));
    let svc = Arc::new(SchedulerService::new(pool.clone()));
    svc.register(Arc::new(TestHandler {
        code: plan_code.clone(),
        calls: calls.clone(),
        fail: false,
    }))
    .await;
    svc.scan_once().await.expect("recovery scan");

    assert_eq!(
        calls.load(Ordering::SeqCst),
        0,
        "回收 started 后本分钟 MUST NOT 重跑 handler"
    );
    let rows = claim_rows(&pool, plan_id).await;
    assert_eq!(rows.len(), 1, "回收只更新原认领记录，不新增行");
    assert_eq!(rows[0].0, claim.code);
    assert_eq!(
        rows[0].1.as_deref(),
        Some("interrupted_unknown"),
        "无锁遗留 started MUST 标为 interrupted_unknown"
    );
    assert_ne!(
        rows[0].1.as_deref(),
        Some("failed"),
        "结果未知 MUST NOT 冒充 failed"
    );
    let comments = rows[0].4.as_deref().unwrap_or_default();
    assert!(
        comments.contains("结果未知") && comments.contains("interrupted_unknown"),
        "comments 应说明结果未知与 interrupted_unknown，实际: {comments}"
    );

    // 迟到旧执行回填被拒：interrupted_unknown 不可被 succeeded/failed 覆盖
    let before_late = rows.clone();
    let err = common::plan_execution::complete_plan_execution(
        &pool,
        &claim,
        common::plan_execution::PlanExecutionOutcome::Succeeded {
            summary: "late stale handler",
            processed: 1,
        },
    )
    .await
    .expect_err("late complete after interrupted_unknown MUST be rejected");
    assert!(
        matches!(
            err,
            common::plan_execution::PlanExecutionError::ExecutionRecordConflict {
                execution_id,
                ..
            } if execution_id == claim.execution_id
        ),
        "late complete MUST return ExecutionRecordConflict, got {err:?}"
    );
    let rows_after_late = claim_rows(&pool, plan_id).await;
    assert_eq!(
        rows_after_late, before_late,
        "rejected late complete MUST NOT change status/content"
    );

    cleanup_plan(&pool, plan_id).await;
}

#[tokio::test]
async fn active_lock_holder_prevents_interrupted_marking_until_release() {
    let _serial = serial_lock().lock().await;
    let pool = test_pool().await;
    wait_for_safe_minute().await;

    let plan_code = format!("t-claim-active-{}", std::process::id());
    let plan_id = seed_test_plan(&pool, &plan_code, "*/1 * * * *").await;
    let calls_a = Arc::new(AtomicU64::new(0));
    let entered = Arc::new(tokio::sync::Semaphore::new(0));
    let release = Arc::new(tokio::sync::Semaphore::new(0));

    let svc_a = Arc::new(SchedulerService::new(pool.clone()));
    svc_a
        .register(Arc::new(BlockingHandler {
            code: plan_code.clone(),
            calls: calls_a.clone(),
            entered: entered.clone(),
            release: release.clone(),
        }))
        .await;
    let scan_a = tokio::spawn({
        let svc = svc_a.clone();
        async move { svc.scan_once().await }
    });

    // 等 handler 进入（此时 svc_a 已持 plan advisory lock 并写入 started）
    let _entered = entered.acquire().await.expect("handler entered");
    let rows_mid = claim_rows(&pool, plan_id).await;
    assert_eq!(rows_mid.len(), 1);
    assert_eq!(rows_mid[0].1.as_deref(), Some("started"));

    // 另一实例持锁期间扫描：try_acquire 失败，MUST NOT 把 started 标为 interrupted
    let calls_b = Arc::new(AtomicU64::new(0));
    let svc_b = Arc::new(SchedulerService::new(pool.clone()));
    svc_b
        .register(Arc::new(TestHandler {
            code: plan_code.clone(),
            calls: calls_b.clone(),
            fail: false,
        }))
        .await;
    svc_b
        .scan_once()
        .await
        .expect("scan while active lock held");
    assert_eq!(
        calls_b.load(Ordering::SeqCst),
        0,
        "锁被持有时第二实例不得运行 handler"
    );
    let rows_mid2 = claim_rows(&pool, plan_id).await;
    assert_eq!(
        rows_mid2[0].1.as_deref(),
        Some("started"),
        "活跃持锁期间的 started MUST 不被标为 interrupted_unknown"
    );

    // 释放 handler：首实例正常回填 succeeded
    release.add_permits(1);
    scan_a.await.expect("join scan a").expect("scan a result");
    assert_eq!(calls_a.load(Ordering::SeqCst), 1);
    let rows_final = claim_rows(&pool, plan_id).await;
    assert_eq!(rows_final.len(), 1);
    assert_eq!(
        rows_final[0].1.as_deref(),
        Some("succeeded"),
        "释放后正常执行 MUST 回填 succeeded"
    );

    cleanup_plan(&pool, plan_id).await;
}
