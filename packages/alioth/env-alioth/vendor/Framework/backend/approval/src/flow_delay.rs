//! delay 节点到期扫描器（add-flow-node-run-resume-protocol 2C）。
//!
//! `ScheduledHandler`（plan_code = `approval-flow-delay`）：周期扫描 gate 操作行
//! meta.jobs 中 `kind=event` 且 `resumeAt` 已到期的 delay job 记录，逐条投递
//! `ResumeEvent::TimerFired` 到**统一 resume 入口**（幂等登记在入口内——重复扫描
//! MUST NOT 二次推进）。扫描器自身无状态、可重入（多副本由调度计划 advisory lock
//! 保证，同 scheduler-infra）。

use crate::resume::{resume_flow_from_event, ResumeEvent};
use async_trait::async_trait;
use common::event_bus::DomainEventBus;
use framework_scheduler::{ScheduledHandler, SchedulerContext, SchedulerError, SchedulerResult};
use sqlx::PgPool;
use std::sync::Arc;

/// 调度计划 code（zc_id_plan 种子行 scripts/seed/scheduler-global-plans.sql）
pub const FLOW_DELAY_PLAN_CODE: &str = "approval-flow-delay";

/// 到期 delay job 行（gate 操作行 + job 记录关键字段）。
struct DueDelayJob {
    gate_operation_id: i64,
}

/// 扫描到期 job：`kind=event` + `nodeType=delay` + `resumeAt <= now` 且事件键
/// 未登记（processedEvents 不含 `delay-resume:<gate_id>`）。
async fn scan_due_delays(pool: &PgPool) -> Result<Vec<DueDelayJob>, sqlx::Error> {
    let rows = sqlx::query_as::<_, (i64,)>(
        r#"SELECT o.id
           FROM isahl.zc_id_operation o,
                jsonb_array_elements(COALESCE(o.meta->'jobs'->'jobs', '[]'::jsonb)) j
           WHERE o.deleted_at IS NULL
             AND j->>'nodeType' = 'delay'
             AND j->>'kind' = 'event'
             AND j->>'resumeAt' IS NOT NULL
             AND (j->>'resumeAt')::timestamptz <= NOW()
             AND NOT COALESCE(o.meta->'jobs'->'processedEvents', '[]'::jsonb)
                   ? ('delay-resume:' || o.id::text)
           ORDER BY o.id
           LIMIT 500"#,
    )
    .fetch_all(pool)
    .await?;
    Ok(rows
        .into_iter()
        .map(|(id,)| DueDelayJob {
            gate_operation_id: id,
        })
        .collect())
}

/// 扫描并续推全部到期 delay（`pub`：集成测试直接调用验证扫描链路）。
pub async fn resume_due_delays(
    pool: &PgPool,
    bus: Option<&Arc<dyn DomainEventBus>>,
) -> Result<u64, ApiErrorShape> {
    let due = scan_due_delays(pool).await?;
    let mut advanced = 0u64;
    for job in due {
        let outcome = resume_flow_from_event(
            pool,
            ResumeEvent::TimerFired {
                gate_operation_id: job.gate_operation_id,
            },
            bus,
        )
        .await?;
        if matches!(outcome, crate::resume::ResumeOutcome::Advanced) {
            advanced += 1;
        }
    }
    Ok(advanced)
}

type ApiErrorShape = common::error::AliothError;

/// 调度计划 handler：delay 到期扫描（幂等——幂等登记在统一 resume 入口内）。
pub struct FlowDelayHandler {
    pool: PgPool,
    bus: Option<Arc<dyn DomainEventBus>>,
}

impl FlowDelayHandler {
    pub fn new(pool: PgPool, bus: Option<Arc<dyn DomainEventBus>>) -> Self {
        Self { pool, bus }
    }
}

#[async_trait]
impl ScheduledHandler for FlowDelayHandler {
    fn plan_code(&self) -> &str {
        FLOW_DELAY_PLAN_CODE
    }

    async fn run(&self, _ctx: &SchedulerContext) -> Result<SchedulerResult, SchedulerError> {
        let advanced = resume_due_delays(&self.pool, self.bus.as_ref())
            .await
            .map_err(|e| SchedulerError::Internal(format!("delay resume failed: {e}")))?;
        Ok(SchedulerResult {
            summary: format!("delay 到期扫描完成（续推 {advanced} 个到期节点）"),
            processed: advanced,
        })
    }
}
