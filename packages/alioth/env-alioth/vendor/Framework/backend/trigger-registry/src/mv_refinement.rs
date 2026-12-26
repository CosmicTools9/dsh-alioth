//! Fixed-snapshot `mv_inventory` projection audit.
//!
//! The caller runs refresh and this audit in one REPEATABLE READ transaction.
//! This certifies observed source/view agreement, not PostgreSQL's implementation.

use runtime_contract::refinement::{MvRefreshCertificate, UnlockResult};

const INVENTORY_REFRESH_LOCK: &str = "isahl.mv_inventory:refresh";
const TITLE_REFRESH_LOCK: &str = "isahl.mv_title_ownership:refresh";

/// 周期默认刷新单视图的真实结果（不虚报 processed / 不把跳过当刷新）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MvRefreshOutcome {
    /// 已执行刷新（已填充视图 CONCURRENTLY；或既有视图初始填充）。
    Refreshed,
    /// 视图不存在（模型同步降级态）——跳过，不自动创建。
    SkippedMissing,
    /// 视图存在但 `ispopulated=false`——默认周期刷新跳过，不发起非并发全锁刷新。
    SkippedUnpopulated,
}

impl MvRefreshOutcome {
    pub fn is_refreshed(self) -> bool {
        matches!(self, Self::Refreshed)
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Refreshed => "refreshed",
            Self::SkippedMissing => "skipped_missing",
            Self::SkippedUnpopulated => "skipped_unpopulated",
        }
    }
}

impl std::fmt::Display for MvRefreshOutcome {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

async fn lock_refresh_session(
    conn: &mut sqlx::PgConnection,
    key: &str,
    view: &str,
) -> Result<(), String> {
    sqlx::query("SELECT pg_advisory_lock(hashtext($1))")
        .bind(key)
        .execute(&mut *conn)
        .await
        .map_err(|e| format!("{view} refresh session lock: {e}"))?;
    Ok(())
}

async fn unlock_refresh_session_observed(
    conn: &mut sqlx::PgConnection,
    key: &str,
    view: &str,
) -> (UnlockResult, Result<(), String>) {
    match sqlx::query_scalar("SELECT pg_advisory_unlock(hashtext($1))")
        .bind(key)
        .fetch_one(&mut *conn)
        .await
    {
        Ok(true) => (UnlockResult::Ok, Ok(())),
        Ok(false) => (
            UnlockResult::ReturnedFalse,
            Err(format!("{view} refresh session lock was not held")),
        ),
        Err(error) => (
            UnlockResult::Error,
            Err(format!("{view} refresh session unlock: {error}")),
        ),
    }
}

async fn unlock_refresh_session(
    conn: &mut sqlx::PgConnection,
    key: &str,
    view: &str,
) -> Result<(), String> {
    unlock_refresh_session_observed(conn, key, view).await.1
}

/// Serialize an autocommit/audited refresh on a dedicated connection before any snapshot query.
pub async fn lock_mv_inventory_refresh_session(
    conn: &mut sqlx::PgConnection,
) -> Result<(), String> {
    lock_refresh_session(conn, INVENTORY_REFRESH_LOCK, "mv_inventory").await
}

/// Release the session lock on the same connection that acquired it.
pub async fn unlock_mv_inventory_refresh_session(
    conn: &mut sqlx::PgConnection,
) -> Result<(), String> {
    unlock_refresh_session(conn, INVENTORY_REFRESH_LOCK, "mv_inventory").await
}

/// Release the inventory session lock and return the actual unlock observation
/// (`ok` / `returnedFalse` / SQL `error`) for the lifecycle certificate.
pub async fn unlock_mv_inventory_refresh_session_observed(
    conn: &mut sqlx::PgConnection,
) -> (UnlockResult, Result<(), String>) {
    unlock_refresh_session_observed(conn, INVENTORY_REFRESH_LOCK, "mv_inventory").await
}

/// Independent title advisory lock: serialize title ensure/initial-fill/periodic-concurrent
/// refresh without blocking the inventory refresh lane.
pub async fn lock_mv_title_ownership_refresh_session(
    conn: &mut sqlx::PgConnection,
) -> Result<(), String> {
    lock_refresh_session(conn, TITLE_REFRESH_LOCK, "mv_title_ownership").await
}

/// Release the title session lock on the same connection that acquired it.
pub async fn unlock_mv_title_ownership_refresh_session(
    conn: &mut sqlx::PgConnection,
) -> Result<(), String> {
    unlock_refresh_session(conn, TITLE_REFRESH_LOCK, "mv_title_ownership").await
}

/// Release the title session lock and return the actual unlock observation.
pub async fn unlock_mv_title_ownership_refresh_session_observed(
    conn: &mut sqlx::PgConnection,
) -> (UnlockResult, Result<(), String>) {
    unlock_refresh_session_observed(conn, TITLE_REFRESH_LOCK, "mv_title_ownership").await
}

/// Finish a session-locked refresh: when unlock reports false/error the physical connection
/// MUST be closed instead of returned to the pool (it may still hold the session advisory lock).
pub async fn finish_refresh_session<T>(
    conn: sqlx::pool::PoolConnection<sqlx::Postgres>,
    unlock: Result<(), String>,
    outcome: Result<T, String>,
) -> Result<T, String> {
    match unlock {
        Ok(()) => outcome,
        Err(unlock_error) => {
            let _ = conn.close().await;
            Err(unlock_error)
        }
    }
}

async fn matview_populated(
    conn: &mut sqlx::PgConnection,
    view: &str,
) -> Result<Option<bool>, String> {
    sqlx::query_scalar(
        "SELECT ispopulated FROM pg_matviews \
         WHERE schemaname = 'isahl' AND matviewname = $1",
    )
    .bind(view)
    .fetch_optional(&mut *conn)
    .await
    .map_err(|e| format!("{view} populated 探测失败: {e}"))
}

fn matview_refresh_sql(view: &str, concurrently: bool) -> Result<&'static str, String> {
    match (view, concurrently) {
        ("mv_inventory", true) => Ok("REFRESH MATERIALIZED VIEW CONCURRENTLY isahl.mv_inventory"),
        ("mv_inventory", false) => Ok("REFRESH MATERIALIZED VIEW isahl.mv_inventory"),
        ("mv_title_ownership", true) => {
            Ok("REFRESH MATERIALIZED VIEW CONCURRENTLY isahl.mv_title_ownership")
        }
        ("mv_title_ownership", false) => Ok("REFRESH MATERIALIZED VIEW isahl.mv_title_ownership"),
        _ => Err(format!("未知物化视图: {view}")),
    }
}

async fn refresh_matview_sql(
    conn: &mut sqlx::PgConnection,
    view: &str,
    concurrently: bool,
) -> Result<(), String> {
    let sql = matview_refresh_sql(view, concurrently)?;
    sqlx::query(sql).execute(&mut *conn).await.map_err(|e| {
        let action = if concurrently {
            "CONCURRENTLY 刷新"
        } else {
            "初始 REFRESH"
        };
        format!("{view} {action}失败: {e}")
    })?;
    Ok(())
}

/// Coordinate an existing READ COMMITTED business transaction through commit/rollback.
pub async fn lock_mv_inventory_refresh_tx(conn: &mut sqlx::PgConnection) -> Result<(), String> {
    sqlx::query("SELECT pg_advisory_xact_lock(hashtext($1))")
        .bind(INVENTORY_REFRESH_LOCK)
        .execute(&mut *conn)
        .await
        .map_err(|e| format!("mv_inventory refresh transaction lock: {e}"))?;
    Ok(())
}

/// Shared autocommit refresh path for ensure/scheduler/position; rechecks populated under lock.
pub async fn refresh_mv_inventory_autocommit(pool: &sqlx::PgPool) -> Result<bool, String> {
    let mut conn = pool
        .acquire()
        .await
        .map_err(|e| format!("mv_inventory refresh acquire: {e}"))?;
    lock_mv_inventory_refresh_session(&mut conn).await?;
    let outcome = async {
        let Some(populated) = matview_populated(&mut conn, "mv_inventory").await? else {
            return Ok(false);
        };
        refresh_matview_sql(&mut conn, "mv_inventory", populated).await?;
        Ok(true)
    }
    .await;
    let unlock = unlock_mv_inventory_refresh_session(&mut conn).await;
    finish_refresh_session(conn, unlock, outcome).await
}

async fn refresh_matview_scheduled(
    pool: &sqlx::PgPool,
    view: &'static str,
    lock_key: &'static str,
) -> Result<MvRefreshOutcome, String> {
    let mut conn = pool
        .acquire()
        .await
        .map_err(|e| format!("{view} scheduled refresh acquire: {e}"))?;
    lock_refresh_session(&mut conn, lock_key, view).await?;
    let outcome = async {
        match matview_populated(&mut conn, view).await? {
            None => Ok(MvRefreshOutcome::SkippedMissing),
            Some(false) => Ok(MvRefreshOutcome::SkippedUnpopulated),
            Some(true) => {
                refresh_matview_sql(&mut conn, view, true).await?;
                Ok(MvRefreshOutcome::Refreshed)
            }
        }
    }
    .await;
    let unlock = unlock_refresh_session(&mut conn, lock_key, view).await;
    finish_refresh_session(conn, unlock, outcome).await
}

/// Default scheduled refresh for `mv_inventory`: CONCURRENTLY when populated; missing or
/// unpopulated views are skipped honestly (initial fill belongs to ensure / refined bootstrap).
pub async fn refresh_mv_inventory_scheduled(
    pool: &sqlx::PgPool,
) -> Result<MvRefreshOutcome, String> {
    refresh_matview_scheduled(pool, "mv_inventory", INVENTORY_REFRESH_LOCK).await
}

/// Default scheduled refresh for `mv_title_ownership` under its independent title advisory lock.
pub async fn refresh_mv_title_ownership_scheduled(
    pool: &sqlx::PgPool,
) -> Result<MvRefreshOutcome, String> {
    refresh_matview_scheduled(pool, "mv_title_ownership", TITLE_REFRESH_LOCK).await
}

/// Refresh an existing `mv_title_ownership` (ensure self-heal / initial fill path).
/// Unpopulated ⇒ non-concurrent initial fill; populated ⇒ CONCURRENTLY. The caller MUST hold
/// the independent title session advisory lock. Probe and refresh errors MUST be returned —
/// never downgraded to a non-concurrent fallback or swallowed into `Ok`.
pub async fn refresh_mv_title_ownership_existing_conn(
    conn: &mut sqlx::PgConnection,
) -> Result<MvRefreshOutcome, String> {
    match matview_populated(&mut *conn, "mv_title_ownership").await? {
        None => Ok(MvRefreshOutcome::SkippedMissing),
        Some(populated) => {
            refresh_matview_sql(&mut *conn, "mv_title_ownership", populated).await?;
            Ok(MvRefreshOutcome::Refreshed)
        }
    }
}

/// Refresh `mv_inventory` inside a caller business transaction using a SAVEPOINT:
/// a refresh failure MUST roll back to the savepoint and return Err so the outer business
/// transaction stays committable (caller only warns); missing/unpopulated views are skipped.
pub async fn refresh_mv_inventory_guarded_tx(
    conn: &mut sqlx::PgConnection,
) -> Result<MvRefreshOutcome, String> {
    sqlx::query("SAVEPOINT mv_inventory_guarded_refresh")
        .execute(&mut *conn)
        .await
        .map_err(|e| format!("mv_inventory guarded refresh SAVEPOINT: {e}"))?;
    let outcome = async {
        match matview_populated(&mut *conn, "mv_inventory").await? {
            None => Ok(MvRefreshOutcome::SkippedMissing),
            Some(false) => Ok(MvRefreshOutcome::SkippedUnpopulated),
            Some(true) => {
                lock_mv_inventory_refresh_tx(&mut *conn).await?;
                refresh_matview_sql(&mut *conn, "mv_inventory", true).await?;
                Ok(MvRefreshOutcome::Refreshed)
            }
        }
    }
    .await;
    match outcome {
        Ok(outcome) => {
            sqlx::query("RELEASE SAVEPOINT mv_inventory_guarded_refresh")
                .execute(&mut *conn)
                .await
                .map_err(|e| format!("mv_inventory guarded refresh RELEASE SAVEPOINT: {e}"))?;
            Ok(outcome)
        }
        Err(error) => {
            sqlx::query("ROLLBACK TO SAVEPOINT mv_inventory_guarded_refresh")
                .execute(&mut *conn)
                .await
                .map_err(|e| {
                    format!("{error}; mv_inventory guarded refresh ROLLBACK TO SAVEPOINT: {e}")
                })?;
            sqlx::query("RELEASE SAVEPOINT mv_inventory_guarded_refresh")
                .execute(&mut *conn)
                .await
                .map_err(|e| {
                    format!("{error}; mv_inventory guarded refresh RELEASE SAVEPOINT: {e}")
                })?;
            Err(error)
        }
    }
}

/// Full row comparison plus opaque MD5 snapshot tokens for production trace refinement.
/// Cross-projection token equality is a protocol fingerprint, not collision resistance
/// or row equality; `projection` independently carries the row-level evidence.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MvSnapshotObservation {
    pub projection: MvRefreshCertificate,
    pub source_token: String,
    pub view_token: String,
    /// Actual `pg_current_snapshot()` value in this transaction, not a content digest.
    pub snapshot_id: String,
}

/// Compare every declared MV column with an independent source projection.
pub async fn audit_mv_inventory_projection_tx(
    conn: &mut sqlx::PgConnection,
) -> Result<MvRefreshCertificate, String> {
    observe_mv_inventory_snapshot_tx(conn)
        .await
        .map(|observation| observation.projection)
}

/// Observe source/view rows and opaque protocol tokens from the same database snapshot.
pub async fn observe_mv_inventory_snapshot_tx(
    conn: &mut sqlx::PgConnection,
) -> Result<MvSnapshotObservation, String> {
    let counts: (i64, i64, i64, i64, i64, String, String, String) = sqlx::query_as(
        r#"WITH expected AS (
            SELECT r.id, r.ref_left AS production_id, r.ref_right AS storage_id,
                   COALESCE(sm.mark, 0) AS qty, COALESCE(wm.mark, 0) AS w_qty,
                   COALESCE(vm.mark, 0) AS v_qty, COALESCE(am.mark, 0) AS amount,
                   COALESCE(cap.mark, 0) AS capacity,
                   r."sk_unit-pricing" AS unit_pricing,
                   cnt.counted_mark AS last_counted_qty,
                   (cnt.counted_mark - COALESCE(sm.mark, 0)) AS variance,
                   r.created_at, r.updated_at
            FROM isahl."zc_id_production_rr_storage" r
            LEFT JOIN isahl."zc_id_scale" sm ON sm.id = r.qk_qty
            LEFT JOIN isahl."zc_id_scale" wm ON wm.id = r.qk_w_qty
            LEFT JOIN isahl."zc_id_scale" vm ON vm.id = r.qk_v_qty
            LEFT JOIN isahl."zc_id_scale" am ON am.id = r.qk_amount
            LEFT JOIN isahl."zc_id_scale" cap ON cap.id = r.qk_p_capacity
            LEFT JOIN isahl."zc_id_segm-date" pd ON pd.id = r.qk_period
            LEFT JOIN LATERAL (
                SELECT sc.mark AS counted_mark
                FROM isahl."zc_id_deta-counting" d
                LEFT JOIN isahl."zc_id_scale" sc ON sc.id = d.qk_qty
                LEFT JOIN isahl."zc_id_scal-date" sd ON sd.id = d.qk_date
                WHERE d.fk_production = r.ref_left AND d.fk_storage = r.ref_right
                  AND d.deleted_at IS NULL
                ORDER BY sd.date DESC NULLS LAST, d.id DESC LIMIT 1
            ) cnt ON TRUE
            WHERE r.deleted_at IS NULL
              AND (r.qk_period IS NULL OR pd.date_st IS NULL OR pd.date_ed IS NULL
                   OR now() BETWEEN pd.date_st AND pd.date_ed)
        ), actual AS (
            SELECT id, production_id, storage_id, qty, w_qty, v_qty, amount,
                   capacity, unit_pricing, last_counted_qty, variance, created_at, updated_at
            FROM isahl.mv_inventory
        ), missing AS (
            SELECT e.id FROM expected e LEFT JOIN actual a ON a.id = e.id WHERE a.id IS NULL
        ), extra AS (
            SELECT a.id FROM actual a LEFT JOIN expected e ON e.id = a.id WHERE e.id IS NULL
        ), drifted AS (
            SELECT e.id FROM expected e JOIN actual a ON a.id = e.id
            WHERE ROW(e.production_id, e.storage_id, e.qty, e.w_qty, e.v_qty, e.amount,
                      e.capacity, e.unit_pricing, e.last_counted_qty, e.variance,
                      e.created_at, e.updated_at)
                  IS DISTINCT FROM
                  ROW(a.production_id, a.storage_id, a.qty, a.w_qty, a.v_qty, a.amount,
                      a.capacity, a.unit_pricing, a.last_counted_qty, a.variance,
                      a.created_at, a.updated_at)
        )
        SELECT (SELECT count(*) FROM expected), (SELECT count(*) FROM actual),
               (SELECT count(*) FROM missing), (SELECT count(*) FROM extra),
               (SELECT count(*) FROM drifted),
               (SELECT md5(COALESCE(string_agg(to_jsonb(e)::text, E'\\n' ORDER BY e.id), ''))
                  FROM expected e),
               (SELECT md5(COALESCE(string_agg(to_jsonb(a)::text, E'\\n' ORDER BY a.id), ''))
                  FROM actual a),
               pg_current_snapshot()::text"#,
    )
    .fetch_one(&mut *conn)
    .await
    .map_err(|e| format!("mv inventory projection audit: {e}"))?;
    fn count(value: i64) -> Result<u64, String> {
        u64::try_from(value).map_err(|_| format!("mv inventory projection audit: 负计数 {value}"))
    }
    Ok(MvSnapshotObservation {
        projection: MvRefreshCertificate::new(
            count(counts.0)?,
            count(counts.1)?,
            count(counts.2)?,
            count(counts.3)?,
            count(counts.4)?,
        ),
        source_token: counts.5,
        view_token: counts.6,
        snapshot_id: counts.7,
    })
}
