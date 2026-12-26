//! 持久化任务层（change add-gateway-persistent-jobs）。
//!
//! 职责：`isahl_auth.gateway_jobs` 工程表（ensure 幂等）+ 入队 API（kind/payload/run_at/
//! idempotency_key——同键活动任务去重）+ worker 认领循环（`FOR UPDATE SKIP LOCKED` 行锁互斥、
//! 租约超时 requeue 崩溃恢复、指数退避重试、超预算置 dead）+ `kind → handler` 注册表。
//!
//! 与既有 `scheduler` crate 的分工（设计裁决，proposal §Why 延伸）：scheduler 承载
//! **cron 计划**（`zc_id_plan` 持久化定义，已满足调度态持久）；本层承载**单发任务**
//! （精确 run_at、逐任务重试预算/幂等键/留痕）。SLA 扫描桥接 = `approval.sla-scan`
//! cron 型自续任务（[`CRON_KIND_SLA_SCAN`]，完成时入队下一次，D4），原 scheduler
//! 注册点移除（计划行未注册 handler = scheduler 设计内静默 no-op）。
//!
//! 表结构（isahl_auth 工程表，agent 允许面）：id（gen_next_zuid）/ kind / payload jsonb /
//! run_at / status(pending|running|done|failed|dead) / attempts / max_attempts /
//! lease_until / last_error / idempotency_key / created_at / finished_at。

use sqlx::PgPool;
use std::collections::HashMap;
use std::sync::Arc;

/// SLA 扫描 cron 型自续任务 kind（handler = ApprovalSlaHandler::run 桥）。
pub const CRON_KIND_SLA_SCAN: &str = "approval.sla-scan";
/// 任务到期 cron 型自续任务 kind（TaskDeadlineHandler 桥）。
pub const CRON_KIND_TASK_DEADLINE: &str = "task.deadline";
/// 库存物化视图刷新 cron 型自续任务 kind（MvInventoryRefreshHandler 桥）。
pub const CRON_KIND_MV_INVENTORY_REFRESH: &str = "mv.inventory-refresh";
/// 日程提醒 cron 型自续任务 kind（handler = ScheduleReminderHandler::run 桥；
/// migrate-schedule-reminder-to-jobs：scheduler 注册点移除，计划行静默 no-op 同 SLA 桥）。
pub const CRON_KIND_SCHEDULE_REMINDER: &str = "schedule.reminder";
/// 自续任务幂等键前缀：`cron:<kind>`（同键活动任务唯一 ⇒ 队列恒至多一条）。
fn cron_key(kind: &str) -> String {
    format!("cron:{kind}")
}

const TABLE_SQL: &str = r#"
CREATE TABLE IF NOT EXISTS isahl_auth.gateway_jobs (
    id bigint PRIMARY KEY DEFAULT isahl.gen_next_zuid(),
    kind text NOT NULL,
    payload jsonb NOT NULL DEFAULT '{}'::jsonb,
    run_at timestamptz NOT NULL DEFAULT now(),
    status text NOT NULL DEFAULT 'pending',
    attempts int NOT NULL DEFAULT 0,
    max_attempts int NOT NULL DEFAULT 3,
    lease_until timestamptz,
    last_error text NOT NULL DEFAULT '',
    idempotency_key text,
    created_at timestamptz NOT NULL DEFAULT now(),
    finished_at timestamptz
)"#;

// PostgreSQL 预备语句（sqlx::query）一次只能执行一条 SQL 命令，多语句必须拆分执行。
const CLAIM_INDEX_SQL: &str = r#"
CREATE INDEX IF NOT EXISTS idx_gateway_jobs_claim
    ON isahl_auth.gateway_jobs (status, run_at) WHERE status IN ('pending', 'running')"#;
const IDEM_INDEX_SQL: &str = r#"
CREATE UNIQUE INDEX IF NOT EXISTS uq_gateway_jobs_idem_active
    ON isahl_auth.gateway_jobs (idempotency_key)
    WHERE idempotency_key IS NOT NULL AND status IN ('pending', 'running')"#;

/// ensure 幂等建表（装配期；失败 fail-loud——任务层缺失 = SLA 桥不工作，启动即显式暴露）。
pub async fn ensure_jobs_table(pool: &PgPool) -> Result<(), sqlx::Error> {
    sqlx::query(TABLE_SQL).execute(pool).await?;
    sqlx::query(CLAIM_INDEX_SQL).execute(pool).await?;
    sqlx::query(IDEM_INDEX_SQL).execute(pool).await?;
    Ok(())
}

/// 入队错误：幂等键冲突时返回既有活动任务 id（调用方可据此去重日志）。
#[derive(Debug)]
pub enum EnqueueError {
    Db(sqlx::Error),
}

/// 入队；`idempotency_key` 命中同键活动任务（pending/running）时返回 Ok(None)（不重复入队）。
/// 返回 Ok(Some(id)) = 新任务 id。
pub async fn enqueue(
    pool: &PgPool,
    kind: &str,
    payload: serde_json::Value,
    run_at: chrono::DateTime<chrono::Utc>,
    idempotency_key: Option<&str>,
) -> Result<Option<i64>, EnqueueError> {
    let existing: Option<i64> = match idempotency_key {
        Some(key) => sqlx::query_scalar(
            "SELECT id FROM isahl_auth.gateway_jobs \
             WHERE idempotency_key = $1 AND status IN ('pending', 'running') LIMIT 1",
        )
        .bind(key)
        .fetch_optional(pool)
        .await
        .map_err(EnqueueError::Db)?,
        None => None,
    };
    if existing.is_some() {
        return Ok(existing);
    }
    let id: i64 = sqlx::query_scalar(
        "INSERT INTO isahl_auth.gateway_jobs (kind, payload, run_at, idempotency_key) \
         VALUES ($1, $2, $3, $4) RETURNING id",
    )
    .bind(kind)
    .bind(&payload)
    .bind(run_at)
    .bind(idempotency_key)
    .fetch_one(pool)
    .await
    .map_err(EnqueueError::Db)?;
    Ok(Some(id))
}

/// cron 型自续任务保活：无活动任务则补一条（run_at=now）；幂等（同键唯一）。
pub async fn ensure_cron_job(
    pool: &PgPool,
    kind: &str,
    payload: serde_json::Value,
) -> Result<(), EnqueueError> {
    enqueue(
        pool,
        kind,
        payload,
        chrono::Utc::now(),
        Some(&cron_key(kind)),
    )
    .await
    .map(|_| ())
}

/// 认领行（SKIP LOCKED 互斥 + 计数 + 租约；租约预算 = 每次执行 5 分钟）。
#[derive(Debug, sqlx::FromRow)]
pub struct ClaimedJob {
    pub id: i64,
    pub kind: String,
    pub payload: serde_json::Value,
    pub attempts: i32,
    pub max_attempts: i32,
    pub idempotency_key: Option<String>,
}

pub async fn claim_one(pool: &PgPool) -> Result<Option<ClaimedJob>, sqlx::Error> {
    sqlx::query_as(
        "UPDATE isahl_auth.gateway_jobs SET status = 'running', attempts = attempts + 1, \
         lease_until = now() + interval '5 minutes' \
         WHERE id = (SELECT id FROM isahl_auth.gateway_jobs \
                     WHERE status = 'pending' AND run_at <= now() \
                     ORDER BY run_at LIMIT 1 FOR UPDATE SKIP LOCKED) \
         RETURNING id, kind, payload, attempts, max_attempts, idempotency_key",
    )
    .fetch_optional(pool)
    .await
}

/// 崩溃恢复：超租约 running 行回 pending（装配期 + worker 巡检）。
pub async fn requeue_leased(pool: &PgPool) -> Result<u64, sqlx::Error> {
    let r = sqlx::query(
        "UPDATE isahl_auth.gateway_jobs SET status = 'pending', lease_until = NULL \
         WHERE status = 'running' AND lease_until < now()",
    )
    .execute(pool)
    .await?;
    Ok(r.rows_affected())
}

/// 重试退避：`30s * 2^(attempts-1)`（第 1 次失败 30s 后，第 2 次 60s…）。
pub fn backoff_secs(attempts: i32) -> i64 {
    30 * 2i64.pow((attempts - 1).clamp(0, 10) as u32)
}

/// 任务收口：成功 → done；失败 → attempts < max ⇒ pending（退避 run_at），否则 dead。
async fn finish(pool: &PgPool, job: &ClaimedJob, ok: bool, error: &str) -> Result<(), sqlx::Error> {
    if ok {
        sqlx::query(
            "UPDATE isahl_auth.gateway_jobs SET status = 'done', finished_at = now(), \
             lease_until = NULL, last_error = '' WHERE id = $1",
        )
        .bind(job.id)
        .execute(pool)
        .await?;
    } else {
        let exhausted = job.attempts >= job.max_attempts;
        if exhausted {
            sqlx::query(
                "UPDATE isahl_auth.gateway_jobs SET status = 'dead', finished_at = now(), \
                 lease_until = NULL, last_error = $2 WHERE id = $1",
            )
            .bind(job.id)
            .bind(error)
            .execute(pool)
            .await?;
        } else {
            sqlx::query(
                "UPDATE isahl_auth.gateway_jobs SET status = 'pending', run_at = now() + \
                 make_interval(secs => $2), lease_until = NULL, last_error = $3 WHERE id = $1",
            )
            .bind(job.id)
            .bind(backoff_secs(job.attempts))
            .bind(error)
            .execute(pool)
            .await?;
        }
    }
    Ok(())
}

/// cron 自续收口特例：done/dead 后立刻入队下一轮（同键；链连续性优先——dead 不许
/// cron 链断）；retryable 失败保持原任务退避重试（幂等键仍活跃，续队被去重挡住）。
async fn finish_cron(
    pool: &PgPool,
    job: &ClaimedJob,
    ok: bool,
    error: &str,
    every_secs: i64,
) -> Result<(), sqlx::Error> {
    let exhausted = job.attempts >= job.max_attempts;
    finish(pool, job, ok, error).await?;
    if ok || exhausted {
        let _ = enqueue(
            pool,
            &job.kind,
            job.payload.clone(),
            chrono::Utc::now() + chrono::Duration::seconds(every_secs),
            Some(&cron_key(&job.kind)),
        )
        .await;
    }
    Ok(())
}

/// 任务 handler（kind 注册；payload 由 handler 自解释）。注册表经 `Arc<dyn JobHandler>`
/// 分发 ⇒ async_trait 装箱（与 `common::messaging` 同款机制）。
#[async_trait::async_trait]
pub trait JobHandler: Send + Sync + 'static {
    async fn run(&self, payload: &serde_json::Value) -> Result<String, String>;
}

/// worker：巡检 requeue → 认领 → 派发（spawn 并发，上限由巡检节流自然约束）→ 收口。
/// 每轮 sleep [`POLL_INTERVAL`]；cron 型任务（kind 以 `approval.sla-scan` 形态注册于
/// [`CRON_KINDS`]）走自续收口。
pub const POLL_INTERVAL: std::time::Duration = std::time::Duration::from_secs(2);

pub struct Worker {
    pub pool: PgPool,
    pub handlers: HashMap<String, Arc<dyn JobHandler>>,
}

impl Worker {
    pub async fn run_forever(&self, shutdown: tokio::sync::watch::Receiver<bool>) {
        let mut shutdown = shutdown;
        loop {
            if *shutdown.borrow() {
                return;
            }
            if let Err(e) = requeue_leased(&self.pool).await {
                common::telemetry::warn!("jobs 租约巡检失败: {e}");
            }
            match claim_one(&self.pool).await {
                Ok(Some(job)) => {
                    let handler = self.handlers.get(&job.kind).cloned();
                    let pool = self.pool.clone();
                    let is_cron =
                        job.idempotency_key.as_deref() == Some(cron_key(&job.kind).as_str());
                    tokio::spawn(async move {
                        let result = match handler {
                            Some(h) => h.run(&job.payload).await,
                            None => Err(format!("no handler for kind {}", job.kind)),
                        };
                        let (ok, err) = match &result {
                            Ok(_summary) => (true, String::new()),
                            Err(e) => (false, e.clone()),
                        };
                        let r = if is_cron {
                            finish_cron(&pool, &job, ok, &err, 60).await
                        } else {
                            finish(&pool, &job, ok, &err).await
                        };
                        if let Err(e) = r {
                            common::telemetry::warn!("jobs 收口失败 id={} : {e}", job.id);
                        }
                    });
                }
                Ok(None) => {}
                Err(e) => common::telemetry::warn!("jobs 认领失败: {e}"),
            }
            tokio::select! {
                _ = tokio::time::sleep(POLL_INTERVAL) => {}
                _ = shutdown.changed() => {}
            }
        }
    }
}

/// `ScheduledHandler` → `JobHandler` 桥：cron 型自续任务复用既有计划 handler **单源**
/// （SLA 扫描等——同一实现同时可注册 scheduler 或桥入任务层，无第二份逻辑）。
pub struct ScheduledJobBridge {
    pub handler: Arc<dyn framework_scheduler::ScheduledHandler>,
    pub pool: PgPool,
    pub plan_code: String,
}

#[async_trait::async_trait]
impl JobHandler for ScheduledJobBridge {
    async fn run(&self, _payload: &serde_json::Value) -> Result<String, String> {
        let ctx = framework_scheduler::SchedulerContext {
            pool: self.pool.clone(),
            plan_id: 0,
            plan_code: self.plan_code.clone(),
        };
        self.handler
            .run(&ctx)
            .await
            .map(|r| r.summary)
            .map_err(|e| e.to_string())
    }
}

/// admin：任务列表（状态/kind 筛选，全静态 SQL + 可空绑定）。
pub async fn admin_list(
    pool: &PgPool,
    status: Option<&str>,
    kind: Option<&str>,
    page: i64,
    page_size: i64,
) -> Result<(Vec<serde_json::Value>, i64), sqlx::Error> {
    let offset = (page - 1).max(0) * page_size;
    const PAGE_SQL: &str = "SELECT id, kind, status, attempts, max_attempts, run_at, last_error, \
         idempotency_key, created_at, finished_at FROM isahl_auth.gateway_jobs \
         WHERE ($1::text IS NULL OR status = $1) AND ($2::text IS NULL OR kind = $2) \
         ORDER BY created_at DESC LIMIT $3 OFFSET $4";
    const COUNT_SQL: &str = "SELECT count(*) FROM isahl_auth.gateway_jobs \
         WHERE ($1::text IS NULL OR status = $1) AND ($2::text IS NULL OR kind = $2)";
    let total: i64 = sqlx::query_scalar(COUNT_SQL)
        .bind(status)
        .bind(kind)
        .fetch_one(pool)
        .await?;
    let rows = sqlx::query(PAGE_SQL)
        .bind(status)
        .bind(kind)
        .bind(page_size)
        .bind(offset)
        .fetch_all(pool)
        .await?;
    use sqlx::Row;
    let items = rows
        .iter()
        .map(|r| {
            serde_json::json!({
                "id": r.try_get::<i64, _>("id").map(|v| v.to_string()).unwrap_or_default(),
                "kind": r.try_get::<String, _>("kind").unwrap_or_default(),
                "status": r.try_get::<String, _>("status").unwrap_or_default(),
                "attempts": r.try_get::<i32, _>("attempts").unwrap_or_default(),
                "maxAttempts": r.try_get::<i32, _>("max_attempts").unwrap_or_default(),
                "runAt": r.try_get::<Option<chrono::DateTime<chrono::Utc>>, _>("run_at").ok().flatten(),
                "lastError": r.try_get::<String, _>("last_error").unwrap_or_default(),
                "createdAt": r.try_get::<Option<chrono::DateTime<chrono::Utc>>, _>("created_at").ok().flatten(),
            })
        })
        .collect::<Vec<_>>();
    Ok((items, total))
}

/// admin：dead → pending 重排。
pub async fn admin_requeue(pool: &PgPool, id: i64) -> Result<bool, sqlx::Error> {
    let r = sqlx::query(
        "UPDATE isahl_auth.gateway_jobs SET status = 'pending', run_at = now(), \
         attempts = 0, lease_until = NULL WHERE id = $1 AND status = 'dead'",
    )
    .bind(id)
    .execute(pool)
    .await?;
    Ok(r.rows_affected() > 0)
}

/// admin 路由（`/api/jobs/admin/*`；`is_admin_user` 守卫，同 notification-channels）。
pub fn configure_routes(cfg: &mut actix_web::web::ServiceConfig) {
    use actix_web::{web, HttpMessage};
    async fn list_jobs(
        pool: web::Data<PgPool>,
        req: actix_web::HttpRequest,
        query: web::Query<std::collections::HashMap<String, String>>,
    ) -> Result<actix_web::HttpResponse, actix_web::Error> {
        use common::context::RequestContext;
        let uid = req
            .extensions()
            .get::<RequestContext>()
            .map(|c| c.user_id)
            .ok_or_else(|| actix_web::error::ErrorUnauthorized("Unauthorized"))?;
        match common::permissions::is_admin_user(pool.get_ref(), uid).await {
            Ok(true) => {}
            _ => return Ok(actix_web::HttpResponse::Forbidden().finish()),
        }
        let page = query
            .get("page")
            .and_then(|v| v.parse::<i64>().ok())
            .unwrap_or(1)
            .clamp(1, 10_000_000);
        let page_size = query
            .get("page_size")
            .and_then(|v| v.parse::<i64>().ok())
            .unwrap_or(50)
            .clamp(1, 100);
        let (items, total) = admin_list(
            pool.get_ref(),
            query
                .get("status")
                .filter(|v| !v.is_empty())
                .map(|v| v.as_str()),
            query
                .get("kind")
                .filter(|v| !v.is_empty())
                .map(|v| v.as_str()),
            page,
            page_size,
        )
        .await
        .map_err(|_| actix_web::error::ErrorInternalServerError("DB_ERROR"))?;
        Ok(actix_web::HttpResponse::Ok().json(serde_json::json!({
            "data": items, "total": total, "page": page,
            "page_size": page_size,
            "total_pages": std::cmp::max(1, (total + page_size - 1) / page_size),
        })))
    }

    async fn requeue_job(
        pool: web::Data<PgPool>,
        req: actix_web::HttpRequest,
        path: web::Path<String>,
    ) -> Result<actix_web::HttpResponse, actix_web::Error> {
        use common::context::RequestContext;
        let uid = req
            .extensions()
            .get::<RequestContext>()
            .map(|c| c.user_id)
            .ok_or_else(|| actix_web::error::ErrorUnauthorized("Unauthorized"))?;
        match common::permissions::is_admin_user(pool.get_ref(), uid).await {
            Ok(true) => {}
            _ => return Ok(actix_web::HttpResponse::Forbidden().finish()),
        }
        let id: i64 = path
            .into_inner()
            .parse()
            .map_err(|_| actix_web::error::ErrorBadRequest("BAD_ID"))?;
        let requeued = admin_requeue(pool.get_ref(), id)
            .await
            .map_err(|_| actix_web::error::ErrorInternalServerError("DB_ERROR"))?;
        Ok(actix_web::HttpResponse::Ok().json(serde_json::json!({ "requeued": requeued })))
    }

    cfg.service(
        web::scope("/jobs/admin")
            .route("", web::get().to(list_jobs))
            .route("/{id}/requeue", web::post().to(requeue_job)),
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn backoff_is_exponential_with_cap() {
        assert_eq!(backoff_secs(1), 30);
        assert_eq!(backoff_secs(2), 60);
        assert_eq!(backoff_secs(3), 120);
        assert_eq!(backoff_secs(11), 30 * 1024, "封顶 2^10 档防溢出");
    }

    #[test]
    fn cron_key_is_prefixed() {
        assert_eq!(cron_key(CRON_KIND_SLA_SCAN), "cron:approval.sla-scan");
    }
}
