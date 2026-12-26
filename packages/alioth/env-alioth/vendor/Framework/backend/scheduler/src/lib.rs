//! # framework-scheduler — 通用 cron 调度器
//!
//! 消费 `isahl.zc_id_plan.cron` 计划定义，到点触发注册的业务 handler，
//! 执行实例写 `isahl.zc_id_oper-planing`（operation 族，业务可查询的质量活动记录）。
//!
//! ## 设计要点
//! - 计划定义持久化在 `zc_id_plan`（ALIOTH_ONTOLOGY_SPEC §8.4 cron 用户可写）；
//!   执行实例写 `zc_id_oper-planing`（同 oper-approve 写入范式）。
//! - 调度状态内存态（重启丢失可接受——计划定义持久，丢失触发由下次到点补偿或幂等兜底）。
//! - 执行以 SYSTEM_USER_ID 系统身份，写实例前经 NGAC 授权（对齐 sla_timeout 先例）。
//! - 幂等：抢到 plan advisory lock 后以确定性 code `plan-exec-{plan_id}-{epoch_minute}`
//!   在 `zc_id_oper-planing` 持久认领（部分唯一索引强制），同分钟不重复认领/触发；
//!   业务副作用仍由各 handler 自行幂等。失败/未注册 handler 都回填同一条执行记录。
//! - 多副本安全：触发前以 `pg_try_advisory_lock`（key 由 plan_code 派生）抢占执行权，
//!   未抢到即跳过本轮（scheduler-infra :: 调度执行多副本安全）。
//! - 边界：仅承诺认领/记录层 exactly-once 记录语义，不承诺任意 handler 副作用或崩溃活性。

mod cron;
pub mod mv_refresh;
pub mod task_deadline;

pub use cron::{CronError, CronSchedule};
pub use mv_refresh::{MvInventoryRefreshHandler, MV_INVENTORY_REFRESH_PLAN_CODE};
pub use task_deadline::{TaskDeadlineHandler, TASK_DEADLINE_PLAN_CODE};

use async_trait::async_trait;
use chrono::Utc;
use sqlx::PgPool;
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use tokio::sync::RwLock;

/// 调度器错误
#[derive(Debug, thiserror::Error)]
pub enum SchedulerError {
    #[error("database error: {0}")]
    Database(#[from] sqlx::Error),
    #[error("cron parse error: {0}")]
    Cron(#[from] CronError),
    #[error("plan execution record failed: {0}")]
    PlanExecution(#[from] common::plan_execution::PlanExecutionError),
    #[error("handler not registered: {0}")]
    HandlerNotRegistered(String),
    #[error("internal error: {0}")]
    Internal(String),
}

/// 调度上下文（pool + 计划信息）
#[derive(Clone)]
pub struct SchedulerContext {
    pub pool: PgPool,
    pub plan_id: i64,
    pub plan_code: String,
}

/// 调度执行结果
#[derive(Debug, Clone)]
pub struct SchedulerResult {
    /// 业务执行摘要（写入 oper-planing comments）
    pub summary: String,
    /// 本次处理数量（如检查 N 驳回 M）
    pub processed: u64,
}

/// 定时业务 handler trait
///
/// 业务模块实现并注册到 `SchedulerService`；`plan_code` 绑定 `zc_id_plan.code`。
#[async_trait]
pub trait ScheduledHandler: Send + Sync {
    /// 绑定的计划 code（zc_id_plan.code）
    fn plan_code(&self) -> &str;
    /// 执行一次计划（幂等；失败返回 Err 记日志，不 panic）
    async fn run(&self, ctx: &SchedulerContext) -> Result<SchedulerResult, SchedulerError>;
}

/// 计划行（zc_id_plan 扫描结果）
#[derive(Debug, Clone, sqlx::FromRow)]
struct PlanRow {
    id: i64,
    code: String,
    cron: String,
}

/// 多副本执行安全：以 PG advisory lock 抢占计划执行权
///
/// 规约：scheduler-infra :: 调度执行多副本安全（change add-backend-service-discipline-gates）。
/// 锁用双 int4 形态 `pg_try_advisory_lock(ADVISORY_NS, hashtext(plan_code))`：命名空间段
/// 与仓内既有 bigint 单参形态（sla_timeout 的 instance_id、dialog_runtime 的
/// hashtextextended 等）天然隔离，MUST NOT 改回单参形态（撞 key 风险）。
/// 锁为会话级，持有期间独占一条池连接，`unlock` 显式释放后连接才归还池
///（未 unlock 的会话锁会随连接入池残留，MUST NOT 省略）。
struct PlanExecutionLock {
    conn: sqlx::pool::PoolConnection<sqlx::Postgres>,
    key: i32,
}

/// advisory lock 命名空间段（双 int4 形态的高位）
const ADVISORY_NS: i32 = 9187;

impl PlanExecutionLock {
    /// 抢占执行权：Ok(None) = 其他副本执行中（调用方跳过本轮）；Err = DB 故障（调用方记日志跳过）
    async fn try_acquire(pool: &PgPool, plan_code: &str) -> Result<Option<Self>, SchedulerError> {
        let mut conn = pool.acquire().await?;
        let locked: Option<(bool, i32)> =
            sqlx::query_as("SELECT pg_try_advisory_lock($1, hashtext($2)), hashtext($2)")
                .bind(ADVISORY_NS)
                .bind(format!("scheduler-plan:{plan_code}"))
                .fetch_optional(&mut *conn)
                .await?;
        match locked {
            Some((true, key)) => Ok(Some(Self { conn, key })),
            _ => Ok(None),
        }
    }

    /// 显式释放锁并归还连接
    ///
    /// `pg_advisory_unlock` 返回 `false`（本会话并未持有该锁）或 SQL 错误（连接状态未知）时，
    /// 连接可能仍带会话级 advisory lock——MUST 关闭物理连接后再丢弃，由 PG 随会话终结回收锁，
    /// MUST NOT 把可能带锁的连接归还连接池。
    async fn unlock(mut self) {
        match sqlx::query_scalar::<_, bool>("SELECT pg_advisory_unlock($1, $2)")
            .bind(ADVISORY_NS)
            .bind(self.key)
            .fetch_one(&mut *self.conn)
            .await
        {
            Ok(true) => { /* 锁已释放，连接随 self drop 归还池 */ }
            Ok(false) => {
                log::error!(
                    "[scheduler] advisory unlock 返回 false（连接可能未持有锁或锁已丢失），关闭物理连接以防带锁回池: key={}",
                    self.key
                );
                if let Err(e) = self.conn.close().await {
                    log::warn!(
                        "[scheduler] 关闭解锁异常连接失败（连接仍被丢弃，PG 随会话终结回收锁）: {e}"
                    );
                }
            }
            Err(e) => {
                log::error!(
                    "[scheduler] advisory unlock SQL 失败（关闭物理连接以防带锁回池）: key={}, err={e}",
                    self.key
                );
                if let Err(close_err) = self.conn.close().await {
                    log::warn!(
                        "[scheduler] 关闭解锁异常连接失败（连接仍被丢弃，PG 随会话终结回收锁）: {close_err}"
                    );
                }
            }
        }
    }
}

/// 进程内认领索引 ensure 串行化锁（避免同进程多实例并发跑 ensure）
static CLAIM_INDEX_ENSURE_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// 通用调度服务
pub struct SchedulerService {
    pool: PgPool,
    handlers: RwLock<HashMap<String, Arc<dyn ScheduledHandler>>>,
    /// 已持久认领分钟的进程内缓存（key=plan id，value=epoch 分钟）。
    /// 仅在持久认领成功或确认冲突后写入；MUST NOT 先于持久认领写入/吞分钟，
    /// 权威防重源 = `zc_id_oper-planing` 上的调度认领部分唯一索引。
    last_trigger_minute: RwLock<HashMap<i64, i64>>,
    /// 分钟认领唯一索引已确认有效（进程内 once；失败不置位，下轮重试）
    claim_index_ready: AtomicBool,
}

impl SchedulerService {
    pub fn new(pool: PgPool) -> Self {
        Self {
            pool,
            handlers: RwLock::new(HashMap::new()),
            last_trigger_minute: RwLock::new(HashMap::new()),
            claim_index_ready: AtomicBool::new(false),
        }
    }

    /// 测试专用：无真实 DB 连接（仅注册/解析测试；不触碰 pool 的路径可安全使用）
    #[cfg(test)]
    fn new_with_unconnected() -> Self {
        // sqlx PgPoolOptions 可零连接构造（懒连接）；注册/解析测试不执行 SQL
        use sqlx::postgres::PgPoolOptions;
        let pool = PgPoolOptions::new()
            .max_connections(1)
            .connect_lazy("postgres://unused:unused@127.0.0.1:1/unused")
            .expect("lazy pool construction");
        Self::new(pool)
    }

    /// 注册业务 handler（plan_code 唯一，重复注册覆盖）
    pub async fn register(&self, handler: Arc<dyn ScheduledHandler>) {
        let code = handler.plan_code().to_string();
        self.handlers.write().await.insert(code, handler);
    }

    /// 调度器持有的连接池（ns 组合根在 `register_ns_schedules` 内构造业务 handler 用）。
    /// 只读借用——不改变调度器语义。
    pub fn pool(&self) -> &PgPool {
        &self.pool
    }

    /// 启动调度循环（后台 tokio task，不阻塞）
    ///
    /// 每 `scan_interval_secs` 扫描 `zc_id_plan` 中 cron 到点的计划 → 写 oper-planing 实例 → 调 handler。
    /// 调用方持 Arc<SchedulerService>，`start` 消费一份引用。
    pub fn start(self: &Arc<Self>, scan_interval_secs: u64) {
        let service = self.clone();
        tokio::spawn(async move {
            loop {
                tokio::time::sleep(std::time::Duration::from_secs(scan_interval_secs)).await;
                if let Err(e) = service.scan_once().await {
                    log::error!("[scheduler] scan failed: {e}");
                }
            }
        });
    }

    /// 单轮扫描：查 cron 到点计划并触发
    pub async fn scan_once(&self) -> Result<(), SchedulerError> {
        // 认领唯一索引是持久防重的硬前提：ensure 失败即 fail-closed（不运行任何 handler）
        self.ensure_claim_index().await?;

        let plans: Vec<PlanRow> = sqlx::query_as(
            r#"
            SELECT id, code, cron::text AS cron
            FROM isahl."zc_id_plan"
            WHERE deleted_at IS NULL
              AND cron IS NOT NULL
              AND cron != ''
            ORDER BY id
            "#,
        )
        .fetch_all(&self.pool)
        .await?;

        let now = Utc::now();
        let now_minute = now.timestamp() / 60;

        for plan in plans {
            let schedule = match CronSchedule::parse(&plan.cron) {
                Ok(s) => s,
                Err(e) => {
                    log::warn!("[scheduler] plan {} cron 解析失败: {}", plan.code, e);
                    continue;
                }
            };
            if !schedule.matches(now.timestamp()) {
                continue;
            }

            // 多副本安全：先抢 plan advisory lock，再持久认领分钟
            let lock = match PlanExecutionLock::try_acquire(&self.pool, &plan.code).await {
                Ok(Some(l)) => l,
                Ok(None) => continue, // 其他副本执行中，跳过本轮
                Err(e) => {
                    log::error!(
                        "[scheduler] plan {} advisory lock 获取失败: {}",
                        plan.code,
                        e
                    );
                    continue;
                }
            };

            let outcome = self.process_locked_plan(&plan, now_minute).await;
            // 无论成功/失败/跳过，都显式释放会话级 advisory lock
            lock.unlock().await;
            if let Err(e) = outcome {
                log::error!("[scheduler] plan {} 本轮处理失败: {}", plan.code, e);
            }
        }
        Ok(())
    }

    /// 进程内 once：确认调度分钟认领部分唯一索引有效（失败不置位，下轮重试）
    async fn ensure_claim_index(&self) -> Result<(), SchedulerError> {
        if self.claim_index_ready.load(Ordering::Acquire) {
            return Ok(());
        }
        let _guard = CLAIM_INDEX_ENSURE_LOCK.lock().await;
        if self.claim_index_ready.load(Ordering::Acquire) {
            return Ok(());
        }
        common::plan_execution::ensure_plan_execution_claim_index(&self.pool).await?;
        self.claim_index_ready.store(true, Ordering::Release);
        Ok(())
    }

    /// 持锁后的单计划处理：缓存检查 → 持久认领 → 执行 handler / 标记无 handler → 回填同记录
    async fn process_locked_plan(
        &self,
        plan: &PlanRow,
        epoch_minute: i64,
    ) -> Result<(), SchedulerError> {
        // 缓存只记录已持久认领的分钟（写入点在持久认领结果确定之后）；命中跳过不先于持久认领
        {
            let last = self.last_trigger_minute.read().await;
            if last.get(&plan.id) == Some(&epoch_minute) {
                return Ok(());
            }
        }

        let claim = match common::plan_execution::claim_plan_execution(
            &self.pool,
            plan.id,
            &plan.code,
            epoch_minute,
            common::SYSTEM_USER_ID,
        )
        .await?
        {
            Some(claim) => claim,
            None => {
                // 冲突时本副本已持有 plan advisory lock：上一持锁执行已不在锁内。
                // 仅当遗留认领仍为 started 时保守标为 interrupted_unknown（结果未知，
                // 不冒充 failed）；成功/失败/no_handler 终态不改；本分钟仍不重跑 handler。
                let marked = common::plan_execution::mark_interrupted_plan_execution(
                    &self.pool,
                    plan.id,
                    &plan.code,
                    epoch_minute,
                )
                .await?;
                self.last_trigger_minute
                    .write()
                    .await
                    .insert(plan.id, epoch_minute);
                if marked {
                    log::warn!(
                        "[scheduler] plan {} 分钟 {} 遗留 started 认领已标记 interrupted_unknown（结果未知，本分钟不重跑）",
                        plan.code,
                        epoch_minute
                    );
                } else {
                    log::info!(
                        "[scheduler] plan {} 分钟 {} 已认领且非 started 终态，跳过本轮",
                        plan.code,
                        epoch_minute
                    );
                }
                return Ok(());
            }
        };
        // 认领已持久化后才更新进程内缓存
        self.last_trigger_minute
            .write()
            .await
            .insert(plan.id, epoch_minute);

        let handler = {
            let handlers = self.handlers.read().await;
            handlers.get(&plan.code).cloned()
        };
        let ctx = SchedulerContext {
            pool: self.pool.clone(),
            plan_id: plan.id,
            plan_code: plan.code.clone(),
        };
        let Some(handler) = handler else {
            // 无注册 handler 的计划（如日程重复 cron）：保留到点记录但明确标记 no_handler，
            // 不冒充成功执行。
            log::info!(
                "[scheduler] plan {} cron 到点（无业务 handler，记录 no_handler）",
                plan.code
            );
            common::plan_execution::complete_plan_execution(
                &self.pool,
                &claim,
                common::plan_execution::PlanExecutionOutcome::NoHandler,
            )
            .await?;
            return Ok(());
        };

        match handler.run(&ctx).await {
            Ok(result) => {
                common::plan_execution::complete_plan_execution(
                    &self.pool,
                    &claim,
                    common::plan_execution::PlanExecutionOutcome::Succeeded {
                        summary: &result.summary,
                        processed: result.processed,
                    },
                )
                .await?;
            }
            Err(e) => {
                let error_text = e.to_string();
                log::error!(
                    "[scheduler] plan {} handler 执行失败: {error_text}",
                    plan.code
                );
                common::plan_execution::complete_plan_execution(
                    &self.pool,
                    &claim,
                    common::plan_execution::PlanExecutionOutcome::Failed { error: &error_text },
                )
                .await?;
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    struct FakeHandler {
        code: String,
        calls: Arc<AtomicU64>,
    }

    #[async_trait]
    impl ScheduledHandler for FakeHandler {
        fn plan_code(&self) -> &str {
            &self.code
        }
        async fn run(&self, _ctx: &SchedulerContext) -> Result<SchedulerResult, SchedulerError> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            Ok(SchedulerResult {
                summary: "fake run".to_string(),
                processed: 1,
            })
        }
    }

    #[tokio::test]
    async fn cron_matches_now() {
        let s = CronSchedule::parse("* * * * *").expect("parse every-minute cron");
        assert!(s.matches(Utc::now().timestamp()));
    }

    #[tokio::test]
    async fn register_keeps_handler() {
        let svc = Arc::new(SchedulerService::new_with_unconnected());
        let h = Arc::new(FakeHandler {
            code: "t".to_string(),
            calls: Arc::new(AtomicU64::new(0)),
        });
        svc.register(h).await;
        let handlers = svc.handlers.read().await;
        assert_eq!(handlers.len(), 1);
        assert!(handlers.contains_key("t"));
    }

    /// 多副本安全集成测试：同 plan_code 第二副本 MUST 抢不到锁；unlock 后 MUST 可再抢
    #[tokio::test]
    async fn advisory_lock_excludes_second_replica() {
        let Some(pool) = common::testing::try_connect_test_db().await else {
            return; // 测试库不可用则跳过（try_connect_test_db 语义）
        };
        let first = PlanExecutionLock::try_acquire(&pool, "test-multi-replica")
            .await
            .expect("first acquire ok")
            .expect("first replica acquires lock");
        let second = PlanExecutionLock::try_acquire(&pool, "test-multi-replica")
            .await
            .expect("second acquire ok");
        assert!(second.is_none(), "第二副本 MUST 抢不到锁（多副本防重）");
        first.unlock().await;
        let third = PlanExecutionLock::try_acquire(&pool, "test-multi-replica")
            .await
            .expect("third acquire ok");
        assert!(third.is_some(), "unlock 后 MUST 可再次抢占");
        third.unwrap().unlock().await;
    }

    /// 轮询等待物理后端从 pg_stat_activity 消失（连接关闭有时间窗口）
    async fn wait_backend_gone(pool: &PgPool, pid: i32) {
        for _ in 0..100 {
            let alive: i64 =
                sqlx::query_scalar("SELECT COUNT(*) FROM pg_stat_activity WHERE pid = $1")
                    .bind(pid)
                    .fetch_one(pool)
                    .await
                    .expect("pg_stat_activity");
            if alive == 0 {
                return;
            }
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
        panic!("backend {pid} 仍在 pg_stat_activity（物理连接未关闭）");
    }

    /// double-unlock（pg_advisory_unlock 返回 false）MUST 关闭物理连接，不得带锁回池
    #[tokio::test]
    async fn unlock_false_closes_physical_connection() {
        let Some(pool) = common::testing::try_connect_test_db().await else {
            return; // 测试库不可用则跳过
        };
        let code = format!("test-double-unlock-{}", std::process::id());
        let mut lock = PlanExecutionLock::try_acquire(&pool, &code)
            .await
            .expect("acquire ok")
            .expect("lock acquired");
        let pid: i32 = sqlx::query_scalar("SELECT pg_backend_pid()")
            .fetch_one(&mut *lock.conn)
            .await
            .expect("backend pid");
        // 先手工释放锁，使 unlock 的 pg_advisory_unlock 返回 false（double-unlock 形态）
        let manually_unlocked: bool = sqlx::query_scalar("SELECT pg_advisory_unlock($1, $2)")
            .bind(ADVISORY_NS)
            .bind(lock.key)
            .fetch_one(&mut *lock.conn)
            .await
            .expect("manual unlock");
        assert!(manually_unlocked, "manual unlock should release lock");

        lock.unlock().await;
        wait_backend_gone(&pool, pid).await;
        let residual: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM pg_locks WHERE locktype = 'advisory' AND pid = $1",
        )
        .bind(pid)
        .fetch_one(&pool)
        .await
        .expect("pg_locks");
        assert_eq!(residual, 0, "关闭连接后 MUST 无残留 advisory lock");
    }

    /// unlock SQL 错误路径 MUST 关闭/丢弃物理连接，不 panic、无残留锁
    #[tokio::test]
    async fn unlock_sql_error_closes_physical_connection() {
        let Some(pool) = common::testing::try_connect_test_db().await else {
            return; // 测试库不可用则跳过
        };
        let code = format!("test-unlock-error-{}", std::process::id());
        let mut lock = PlanExecutionLock::try_acquire(&pool, &code)
            .await
            .expect("acquire ok")
            .expect("lock acquired");
        let pid: i32 = sqlx::query_scalar("SELECT pg_backend_pid()")
            .fetch_one(&mut *lock.conn)
            .await
            .expect("backend pid");
        // 终止持有锁的物理后端：unlock 查询将返回 SQL 错误
        let terminated: bool = sqlx::query_scalar("SELECT pg_terminate_backend($1)")
            .bind(pid)
            .fetch_one(&pool)
            .await
            .expect("terminate backend");
        assert!(terminated, "terminate backend should succeed");

        lock.unlock().await;
        wait_backend_gone(&pool, pid).await;
        let residual: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM pg_locks WHERE locktype = 'advisory' AND pid = $1",
        )
        .bind(pid)
        .fetch_one(&pool)
        .await
        .expect("pg_locks");
        assert_eq!(residual, 0, "异常断开后 MUST 无残留 advisory lock");
    }
}
