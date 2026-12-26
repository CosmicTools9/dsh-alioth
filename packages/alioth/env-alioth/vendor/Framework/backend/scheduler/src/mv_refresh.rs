//! 库存/物权物化视图自动刷新 handler（framework-scheduler 注册，plan_code=`mv-inventory-refresh`）
//!
//! 校准机制：mv_inventory / mv_title_ownership 是 REFRESH 时点快照——业务写路径
//! （守卫原语/签收/取消回补）已各自显式 REFRESH CONCURRENTLY，本 handler 作为
//! **周期自动兜底**（漏刷/外部直插/进程内其他路径写库存后未刷新），消除
//! "判定与展示分叉"。与 task-deadline-check 同模式（全局计划，任意 namespace 生效）。

use crate::{ScheduledHandler, SchedulerContext, SchedulerError, SchedulerResult};
use async_trait::async_trait;
use common::sql_dispatch::{DynamicSql, Ident, SqlPart};
pub use inventory::position::PositionFreshness;
use inventory::position::RefreshReport as PositionRefreshReport;
use runtime_contract::refinement::{
    LockKind, MvRefreshCertificate, ObservedRefreshCertificate, ObservedRefreshEvent,
    SnapshotIdentityCertificate, UnlockResult,
};

/// 计划 code（zc_id_plan-perform 全局种子行）
pub const MV_INVENTORY_REFRESH_PLAN_CODE: &str = "mv-inventory-refresh";

/// 周期默认刷新单视图的真实结果（每视图一项；不虚报 processed）。
pub use trigger_registry::mv_refinement::MvRefreshOutcome;

/// 默认 `refresh_once` 的真实报告：`mv_inventory` 与 `mv_title_ownership` 各自的
/// 刷新 / 跳过结果。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MvRefreshReport {
    pub mv_inventory: MvRefreshOutcome,
    pub mv_title_ownership: MvRefreshOutcome,
}

impl MvRefreshReport {
    /// 本轮实际执行刷新的视图数（0..=2）。
    pub fn refreshed_count(&self) -> u64 {
        self.mv_inventory.is_refreshed() as u64 + self.mv_title_ownership.is_refreshed() as u64
    }

    /// 被跳过的视图与原因（按固定视图顺序）。
    pub fn skipped(&self) -> Vec<(&'static str, MvRefreshOutcome)> {
        let mut skipped = Vec::new();
        if !self.mv_inventory.is_refreshed() {
            skipped.push(("mv_inventory", self.mv_inventory));
        }
        if !self.mv_title_ownership.is_refreshed() {
            skipped.push(("mv_title_ownership", self.mv_title_ownership));
        }
        skipped
    }

    /// 调度摘要：列出实际刷新数与跳过项（不再恒报 2）。
    pub fn summary(&self) -> String {
        let refreshed = self.refreshed_count();
        let skipped = self.skipped();
        if skipped.is_empty() {
            format!("mv_inventory/mv_title_ownership 周期自动刷新完成（刷新 {refreshed} 项）")
        } else {
            let items = skipped
                .iter()
                .map(|(view, outcome)| format!("{view}: {}", outcome.as_str()))
                .collect::<Vec<_>>()
                .join("、");
            format!("周期自动刷新完成（刷新 {refreshed} 项；跳过 {items}）")
        }
    }
}

/// 库存/物权物化视图刷新 handler
pub struct MvInventoryRefreshHandler {
    pool: sqlx::PgPool,
    position_freshness: PositionFreshness,
}

/// Production fixed-snapshot refresh: full row agreement and the real observed
/// lifecycle certificate (session lock, transaction, refresh, commit, unlock
/// result, close) including lane and database snapshot identity.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RefinedMvRefresh {
    pub projection: MvRefreshCertificate,
    pub observed: ObservedRefreshCertificate,
}

impl RefinedMvRefresh {
    pub fn is_valid(&self) -> bool {
        self.projection.is_valid() && self.observed.is_valid()
    }
}

impl MvInventoryRefreshHandler {
    pub fn new(pool: sqlx::PgPool) -> Self {
        Self::with_position_freshness(pool, PositionFreshness::new("default"))
    }

    /// 与 position 共享指定 namespace 的新鲜度句柄；不同句柄仍保持实例/namespace 隔离。
    pub fn with_position_freshness(
        pool: sqlx::PgPool,
        position_freshness: PositionFreshness,
    ) -> Self {
        Self {
            pool,
            position_freshness,
        }
    }

    /// 组合根可把该句柄注入 `PgPositionStore::with_freshness`，让周期刷新与读面共享状态。
    pub fn freshness_handle(&self) -> PositionFreshness {
        self.position_freshness.clone()
    }

    fn record_inventory_refresh(&self, ticket: u64, result: &Result<MvRefreshOutcome, String>) {
        let report = match result {
            Ok(MvRefreshOutcome::Refreshed) => PositionRefreshReport::Refreshed,
            Ok(MvRefreshOutcome::SkippedMissing | MvRefreshOutcome::SkippedUnpopulated) => {
                PositionRefreshReport::Missing
            }
            Err(error) => PositionRefreshReport::Failed(error.clone()),
        };
        if !self.position_freshness.record_ticket(ticket, &report) {
            log::debug!("[mv-inventory-refresh] 忽略旧 ticket={ticket} 刷新结果: {report:?}");
        }
    }

    /// 单轮默认刷新（pub：集成测试直调）——旧公开签名兼容：跳过不算错误；
    /// 每视图单轮至多刷新一次，不再重复 ensure+refresh。
    pub async fn refresh_once(&self) -> Result<(), SchedulerError> {
        self.refresh_once_report().await.map(|_| ())
    }

    /// 单轮默认刷新真实报告：`mv_inventory` 与 `mv_title_ownership` 各自在 advisory lock
    /// 下仅对已填充视图 CONCURRENTLY 刷新；视图缺失或未填充跳过并如实报告，不执行 ensure
    /// 的 DDL/重建或非并发全锁刷新（初始填充归 ensure 自愈与 refined bootstrap）。
    pub async fn refresh_once_report(&self) -> Result<MvRefreshReport, SchedulerError> {
        let ticket = self.position_freshness.begin_refresh();
        let inventory_result =
            trigger_registry::mv_refinement::refresh_mv_inventory_scheduled(&self.pool).await;
        self.record_inventory_refresh(ticket, &inventory_result);
        let mv_inventory = inventory_result.map_err(SchedulerError::Internal)?;
        let mv_title_ownership =
            trigger_registry::mv_refinement::refresh_mv_title_ownership_scheduled(&self.pool)
                .await
                .map_err(SchedulerError::Internal)?;
        Ok(MvRefreshReport {
            mv_inventory,
            mv_title_ownership,
        })
    }

    /// Compatibility wrapper returning only the full row-comparison certificate.
    pub async fn refresh_inventory_once_audited(
        &self,
    ) -> Result<Option<MvRefreshCertificate>, SchedulerError> {
        self.refresh_inventory_once_refined()
            .await
            .map(|result| result.map(|refined| refined.projection))
    }

    /// 显式精化入口：在同一 REPEATABLE READ 快照内观测前后状态、刷新并独立对账。
    /// 证书记录真实发生的会话锁、事务、刷新、提交、解锁结果与必要时关闭连接；
    /// 默认周期/守卫刷新不调用本入口，避免每次刷新承担全表对账成本。
    pub async fn refresh_inventory_once_refined(
        &self,
    ) -> Result<Option<RefinedMvRefresh>, SchedulerError> {
        let mut conn = self.pool.acquire().await?;
        // 必须在 REPEATABLE READ 首个快照查询之前等待：xact lock 若在事务内等待，
        // 等待者已固定旧快照，前一个刷新提交后其内部差异 DELETE 会报 40001。
        trigger_registry::mv_refinement::lock_mv_inventory_refresh_session(&mut conn)
            .await
            .map_err(SchedulerError::Internal)?;
        let mut events = vec![ObservedRefreshEvent::Lock(LockKind::Plan)];
        let outcome: Result<
            Option<(MvRefreshCertificate, SnapshotIdentityCertificate)>,
            SchedulerError,
        > = async {
            let mut tx = sqlx::Connection::begin(&mut *conn).await?;
            sqlx::query("SET TRANSACTION ISOLATION LEVEL REPEATABLE READ")
                .execute(&mut *tx)
                .await?;
            events.push(ObservedRefreshEvent::BeginTx(LockKind::Plan));
            let populated: Option<bool> = sqlx::query_scalar(
                "SELECT ispopulated FROM pg_matviews \
                 WHERE schemaname = 'isahl' AND matviewname = 'mv_inventory'",
            )
            .fetch_optional(&mut *tx)
            .await?;
            let Some(populated) = populated else {
                tx.commit().await?;
                events.push(ObservedRefreshEvent::Commit);
                return Ok(None);
            };
            if !populated {
                // Bootstrap is outside the refined acquire/publish trace: an unpopulated
                // MV cannot be scanned for a before observation (SQLSTATE 55000).
                if !refresh_matview_tx(&mut tx, "mv_inventory").await? {
                    tx.commit().await?;
                    events.push(ObservedRefreshEvent::Commit);
                    return Ok(None);
                }
                events.push(ObservedRefreshEvent::Refresh);
            }
            let before = trigger_registry::mv_refinement::observe_mv_inventory_snapshot_tx(&mut tx)
                .await
                .map_err(SchedulerError::Internal)?;
            if !refresh_matview_tx(&mut tx, "mv_inventory").await? {
                tx.commit().await?;
                events.push(ObservedRefreshEvent::Commit);
                return Ok(None);
            }
            events.push(ObservedRefreshEvent::Refresh);
            let after = trigger_registry::mv_refinement::observe_mv_inventory_snapshot_tx(&mut tx)
                .await
                .map_err(SchedulerError::Internal)?;
            let snapshot_identity = SnapshotIdentityCertificate::new(
                before.snapshot_id.clone(),
                after.snapshot_id.clone(),
            );
            let projection = after.projection;
            tx.commit().await?;
            events.push(ObservedRefreshEvent::Commit);
            Ok(Some((projection, snapshot_identity)))
        }
        .await;
        let (unlock_result, unlock) =
            trigger_registry::mv_refinement::unlock_mv_inventory_refresh_session_observed(
                &mut conn,
            )
            .await;
        // 会话锁状态未知/未持有：MUST 关闭物理连接，避免带锁连接回池污染后续会话。
        let close_result = if unlock.is_err() {
            conn.close().await.map_err(|error| error.to_string())
        } else {
            Ok(())
        };
        finish_refined_refresh(events, outcome, unlock_result, unlock, close_result)
    }
}

/// Pure post-observation finalization: records the real unlock result, requires a
/// successful physical close on unlock failure, and validates the observed certificate
/// before returning a refined refresh.
fn finish_refined_refresh(
    mut events: Vec<ObservedRefreshEvent>,
    outcome: Result<Option<(MvRefreshCertificate, SnapshotIdentityCertificate)>, SchedulerError>,
    unlock_result: UnlockResult,
    unlock: Result<(), String>,
    close_result: Result<(), String>,
) -> Result<Option<RefinedMvRefresh>, SchedulerError> {
    events.push(ObservedRefreshEvent::Unlock {
        lane: LockKind::Plan,
        result: unlock_result,
    });
    match unlock {
        Ok(()) => match outcome {
            Ok(Some((projection, snapshot_identity))) => {
                let observed =
                    ObservedRefreshCertificate::new(LockKind::Plan, snapshot_identity, events);
                if !observed.is_valid() {
                    return Err(SchedulerError::Internal(
                        "mv_inventory observed refresh certificate invalid".to_owned(),
                    ));
                }
                Ok(Some(RefinedMvRefresh {
                    projection,
                    observed,
                }))
            }
            Ok(None) => Ok(None),
            Err(error) => Err(error),
        },
        Err(unlock_error) => match close_result {
            Ok(()) => {
                events.push(ObservedRefreshEvent::Close);
                if let Ok(Some((_, snapshot_identity))) = outcome {
                    let observed =
                        ObservedRefreshCertificate::new(LockKind::Plan, snapshot_identity, events);
                    if !observed.is_valid() {
                        return Err(SchedulerError::Internal(format!(
                            "{unlock_error}; mv_inventory observed refresh certificate invalid after close"
                        )));
                    }
                }
                Err(SchedulerError::Internal(unlock_error))
            }
            Err(close_error) => Err(SchedulerError::Internal(format!(
                "{unlock_error}; mv_inventory refresh close failed: {close_error}"
            ))),
        },
    }
}

/// 固定快照 refined 路径内的视图刷新：CONCURRENTLY 需唯一索引（ensure_* 已建）；
/// 批注 555ca3ab 复现链：mv 未填充（ispopulated=false，schema 重放仅建不填）时
/// CONCURRENTLY 永远报错（死锁）——refined bootstrap 先非并发初始 REFRESH 填充，再 CONCURRENTLY。
/// 返回 false 表示视图缺失（模型同步降级态）；true 表示已执行刷新。
async fn refresh_matview_tx(
    conn: &mut sqlx::PgConnection,
    name: &str,
) -> Result<bool, SchedulerError> {
    let populated: Option<bool> = sqlx::query_scalar(
        "SELECT ispopulated FROM pg_matviews WHERE schemaname = 'isahl' AND matviewname = $1",
    )
    .bind(name)
    .fetch_optional(&mut *conn)
    .await
    .map_err(SchedulerError::Database)?;
    let Some(populated) = populated else {
        return Ok(false);
    };
    let template = if populated {
        "REFRESH MATERIALIZED VIEW CONCURRENTLY isahl.{}"
    } else {
        "REFRESH MATERIALIZED VIEW isahl.{}"
    };
    let refresh_sql = DynamicSql::build(
        template,
        &[SqlPart::Ident(Ident::parse(name).map_err(|e| {
            SchedulerError::Database(sqlx::Error::Protocol(e.to_string()))
        })?)],
    )
    .map_err(|e| SchedulerError::Database(sqlx::Error::Protocol(e.to_string())))?;
    sqlx::query(refresh_sql.sql_safe())
        .execute(&mut *conn)
        .await
        .map_err(SchedulerError::Database)?;
    Ok(true)
}

#[async_trait]
impl ScheduledHandler for MvInventoryRefreshHandler {
    fn plan_code(&self) -> &str {
        MV_INVENTORY_REFRESH_PLAN_CODE
    }

    async fn run(&self, _ctx: &SchedulerContext) -> Result<SchedulerResult, SchedulerError> {
        let report = self.refresh_once_report().await?;
        Ok(SchedulerResult {
            summary: report.summary(),
            processed: report.refreshed_count(),
        })
    }
}
#[cfg(test)]
mod observed_certificate_tests {
    use super::*;

    fn valid_events() -> Vec<ObservedRefreshEvent> {
        vec![
            ObservedRefreshEvent::Lock(LockKind::Plan),
            ObservedRefreshEvent::BeginTx(LockKind::Plan),
            ObservedRefreshEvent::Refresh,
            ObservedRefreshEvent::Commit,
        ]
    }

    fn successful_outcome(
    ) -> Result<Option<(MvRefreshCertificate, SnapshotIdentityCertificate)>, SchedulerError> {
        Ok(Some((
            MvRefreshCertificate::new(1, 1, 0, 0, 0),
            SnapshotIdentityCertificate::new("snapshot-a".to_owned(), "snapshot-a".to_owned()),
        )))
    }

    #[test]
    fn refined_finalizer_accepts_valid_ok_observation() {
        let refined = finish_refined_refresh(
            valid_events(),
            successful_outcome(),
            UnlockResult::Ok,
            Ok(()),
            Ok(()),
        )
        .expect("valid observed refresh")
        .expect("some refined refresh");
        assert!(refined.is_valid());
        assert_eq!(refined.observed.lane, LockKind::Plan);
    }

    #[test]
    fn refined_finalizer_requires_close_result_on_unlock_failure() {
        let closed = finish_refined_refresh(
            valid_events(),
            successful_outcome(),
            UnlockResult::Error,
            Err("unlock failed".to_owned()),
            Ok(()),
        )
        .expect_err("unlock failure must fail closed");
        let closed_text = closed.to_string();
        assert!(closed_text.contains("unlock failed"), "{closed_text}");
        assert!(
            !closed_text.contains("certificate invalid"),
            "Unlock(Error) + Close must replay as a valid lifecycle: {closed_text}"
        );

        let close_failed = finish_refined_refresh(
            valid_events(),
            successful_outcome(),
            UnlockResult::ReturnedFalse,
            Err("lock not held".to_owned()),
            Err("close broken".to_owned()),
        )
        .expect_err("close failure must fail closed");
        let close_text = close_failed.to_string();
        assert!(close_text.contains("lock not held"), "{close_text}");
        assert!(
            close_text.contains("close failed: close broken"),
            "close failure must be reported explicitly: {close_text}"
        );
    }

    #[test]
    fn refined_finalizer_rejects_incomplete_observation() {
        let incomplete = vec![
            ObservedRefreshEvent::Lock(LockKind::Plan),
            ObservedRefreshEvent::BeginTx(LockKind::Plan),
            ObservedRefreshEvent::Refresh,
        ];
        let error = finish_refined_refresh(
            incomplete,
            successful_outcome(),
            UnlockResult::Ok,
            Ok(()),
            Ok(()),
        )
        .expect_err("missing commit must fail closed");
        assert!(
            error
                .to_string()
                .contains("observed refresh certificate invalid"),
            "{error}"
        );
    }
}
