use std::future::Future;

use chrono::NaiveDate;
use common::testing::{cleanup_run, connect_test_db, CleanupTarget, RunGuard};
use framework_scheduler::mv_refresh::{MvInventoryRefreshHandler, RefinedMvRefresh};
use runtime_contract::refinement::{ObservedRefreshCertificate, SnapshotIdentityCertificate};
use rust_decimal::Decimal;
use sqlx::PgPool;
use trigger_registry::stock_materialization::{
    apply_stock_delta_dim_decimal_tx_opt, apply_stocktake_calibration_tx,
    audit_stocktake_projection_tx, ensure_stock_row_dim_tx, StockDim,
};

fn cleanup_targets() -> [CleanupTarget<'static>; 7] {
    [
        CleanupTarget::new("isahl", "zc_id_deta-counting", "code"),
        CleanupTarget::new("isahl", "zc_id_stat-sto-voucher", "code"),
        CleanupTarget::new("isahl", "zc_id_prod-payload_rr_stor-container", "code"),
        CleanupTarget::new("isahl", "zc_id_scal-common", "code"),
        CleanupTarget::new("isahl", "zc_id_scal-date", "code"),
        CleanupTarget::new("isahl", "zc_id_stor-traffic_line", "code"),
        CleanupTarget::new("isahl", "zc_id_prod-freight_road-sales", "code"),
    ]
}

async fn seed_stock(pool: &PgPool, tag: &str, book: Decimal) -> (i64, i64) {
    let coords = ontology_binding::resolve(pool, ("TX", "FJA", "↑_GG"))
        .await
        .expect("resolve product coordinates");
    let product: i64 = sqlx::query_scalar(
        r#"INSERT INTO isahl."zc_id_prod-freight_road-sales"
           (id, code, notice, _t_, created_by_id, dk_scene, dk_factor, dk_function)
           VALUES (isahl.gen_next_zuid(), $1, '高级精化产品', '实例', 1, $2, $3, $4) RETURNING id"#,
    )
    .bind(format!("AR-PRODUCT-{tag}"))
    .bind(coords.0)
    .bind(coords.1)
    .bind(coords.2)
    .fetch_one(pool)
    .await
    .expect("insert product");
    let storage: i64 = sqlx::query_scalar(
        r#"INSERT INTO isahl."zc_id_stor-traffic_line"
           (id, code, notice, created_by_id, dk_scene, dk_factor, dk_function)
           VALUES (isahl.gen_next_zuid(), $1, '高级精化储元', 1, $2, $3, $4) RETURNING id"#,
    )
    .bind(format!("AR-STORAGE-{tag}"))
    .bind(coords.0)
    .bind(coords.1)
    .bind(coords.2)
    .fetch_one(pool)
    .await
    .expect("insert storage");
    let mut tx = pool.begin().await.expect("begin stock fixture");
    ensure_stock_row_dim_tx(&mut tx, product, storage, StockDim::Qty)
        .await
        .expect("ensure stock row");
    apply_stock_delta_dim_decimal_tx_opt(&mut tx, product, Some(storage), StockDim::Qty, book)
        .await
        .expect("seed Decimal book quantity");
    sqlx::query(
        r#"UPDATE isahl."zc_id_production_rr_storage" SET code = $1
           WHERE ref_left = $2 AND ref_right = $3 AND deleted_at IS NULL"#,
    )
    .bind(format!("AR-ROW-{tag}"))
    .bind(product)
    .bind(storage)
    .execute(&mut *tx)
    .await
    .expect("tag stock row");
    sqlx::query(
        r#"UPDATE isahl."zc_id_scale" SET code = $1
           WHERE id = (SELECT qk_qty FROM isahl."zc_id_production_rr_storage"
                       WHERE ref_left = $2 AND ref_right = $3 AND deleted_at IS NULL)"#,
    )
    .bind(format!("AR-BOOK-{tag}"))
    .bind(product)
    .bind(storage)
    .execute(&mut *tx)
    .await
    .expect("tag book scalar");
    tx.commit().await.expect("commit stock fixture");
    (product, storage)
}

async fn insert_counting(
    pool: &PgPool,
    tag: &str,
    suffix: &str,
    product: i64,
    storage: i64,
    date: &str,
    counted: Decimal,
) -> i64 {
    let scalar: i64 = sqlx::query_scalar(
        r#"INSERT INTO isahl."zc_id_scal-common" (code, notice, mark) VALUES ($1, '实盘数量', $2) RETURNING id"#,
    )
    .bind(format!("AR-COUNT-SCALAR-{suffix}-{tag}")).bind(counted)
    .fetch_one(pool).await.expect("insert counted scalar");
    let date_id: i64 = sqlx::query_scalar(
        r#"INSERT INTO isahl."zc_id_scal-date" (code, notice, date) VALUES ($1, '盘点日期', $2) RETURNING id"#,
    )
    .bind(format!("AR-COUNT-DATE-{suffix}-{tag}"))
    .bind(NaiveDate::parse_from_str(date, "%Y-%m-%d").expect("valid date"))
    .fetch_one(pool).await.expect("insert count date");
    let coords = ontology_binding::resolve(pool, ("TX", "FJA", "↑_GG"))
        .await
        .expect("resolve counting coordinates");
    sqlx::query_scalar(
        r#"INSERT INTO isahl."zc_id_deta-counting"
           (id, code, notice, fk_production, fk_storage, qk_qty, qk_date, created_by_id,
            dk_scene, dk_factor, dk_function)
           VALUES (isahl.gen_next_zuid(), $1, '高级精化盘点', $2, $3, $4, $5, 1,
                   $6, $7, $8) RETURNING id"#,
    )
    .bind(format!("AR-COUNT-{suffix}-{tag}"))
    .bind(product)
    .bind(storage)
    .bind(scalar)
    .bind(date_id)
    .bind(coords.0)
    .bind(coords.1)
    .bind(coords.2)
    .fetch_one(pool)
    .await
    .expect("insert counting detail")
}

async fn calibrate(
    pool: &PgPool,
    tag: &str,
    suffix: &str,
    product: i64,
    storage: i64,
) -> Option<runtime_contract::refinement::StocktakeCalibrationCertificate> {
    let code = format!("AR-CAL-{suffix}-{tag}");
    let dk = ontology_binding::resolve(pool, ("GC", "FJA", "↓_BE"))
        .await
        .expect("resolve calibration coordinates");
    let mut tx = pool.begin().await.expect("begin calibration");
    let certificate = apply_stocktake_calibration_tx(&mut tx, product, storage, &code, dk, 1)
        .await
        .expect("apply calibration");
    tx.commit().await.expect("commit calibration");
    if certificate.is_some() {
        sqlx::query(
            r#"UPDATE isahl."zc_id_scale" SET code = $2 WHERE id IN (
               SELECT qk_income FROM isahl."zc_id_stat-sto-voucher" WHERE code = $1
               UNION SELECT qk_outgo FROM isahl."zc_id_stat-sto-voucher" WHERE code = $1
               UNION SELECT qk_pre_balance FROM isahl."zc_id_stat-sto-voucher" WHERE code = $1
               UNION SELECT qk_balance FROM isahl."zc_id_stat-sto-voucher" WHERE code = $1)"#,
        )
        .bind(&code)
        .bind(format!("AR-CAL-SCALAR-{suffix}-{tag}"))
        .execute(pool)
        .await
        .expect("tag calibration scalars");
    }
    certificate
}

async fn refresh_valid(pool: &PgPool) {
    let certificate = MvInventoryRefreshHandler::new(pool.clone())
        .refresh_inventory_once_audited()
        .await
        .expect("audited refresh")
        .expect("mv_inventory exists");
    assert!(certificate.is_valid(), "MV refresh drift: {certificate:?}");
}

async fn audited_certificate(pool: &PgPool) -> Result<RefinedMvRefresh, String> {
    MvInventoryRefreshHandler::new(pool.clone())
        .refresh_inventory_once_refined()
        .await
        .map_err(|error| error.to_string())?
        .ok_or_else(|| "mv_inventory missing".to_owned())
}

/// DB-heavy formal runners serialize this file; this helper additionally restores
/// the shared MV after normal completion, an injected error, or a JoinError.
async fn with_mv_recovery<F>(pool: PgPool, exercise: F) -> Result<(), String>
where
    F: Future<Output = Result<(), String>> + Send + 'static,
{
    let outcome = match tokio::spawn(exercise).await {
        Ok(result) => result,
        Err(error) => Err(format!("MV exercise failed: {error}")),
    };
    let recovery = sqlx::query("REFRESH MATERIALIZED VIEW isahl.mv_inventory")
        .execute(&pool)
        .await;
    match (outcome, recovery) {
        (Ok(()), Ok(_)) => Ok(()),
        (Ok(()), Err(error)) => Err(format!("MV recovery failed: {error}")),
        (Err(error), Ok(_)) => Err(error),
        (Err(error), Err(recovery)) => Err(format!("{error}; recovery also failed: {recovery}")),
    }
}

#[tokio::test]
async fn refined_and_legacy_audited_bootstrap_unpopulated_mv() {
    let pool = connect_test_db().await;
    trigger_registry::stock_materialization::ensure_mv_inventory(&pool)
        .await
        .expect("ensure MV before unpopulated regression");
    let exercise_pool = pool.clone();
    with_mv_recovery(pool.clone(), async move {
        for refined in [true, false] {
            sqlx::query("REFRESH MATERIALIZED VIEW isahl.mv_inventory WITH NO DATA")
                .execute(&exercise_pool)
                .await
                .expect("make MV unpopulated");
            let populated: bool = sqlx::query_scalar(
                "SELECT ispopulated FROM pg_matviews \
                 WHERE schemaname = 'isahl' AND matviewname = 'mv_inventory'",
            )
            .fetch_one(&exercise_pool)
            .await
            .expect("read unpopulated state");
            assert!(!populated);
            let handler = MvInventoryRefreshHandler::new(exercise_pool.clone());
            if refined {
                let result = handler
                    .refresh_inventory_once_refined()
                    .await
                    .expect("refined bootstrap")
                    .expect("MV exists");
                assert!(result.is_valid(), "refined bootstrap: {result:?}");
                assert!(!result.observed.snapshot.before.is_empty());
                assert!(result.observed.snapshot.is_valid());
            } else {
                let result = handler
                    .refresh_inventory_once_audited()
                    .await
                    .expect("legacy audited bootstrap")
                    .expect("MV exists");
                assert!(result.is_valid(), "legacy bootstrap: {result:?}");
            }
            let populated: bool = sqlx::query_scalar(
                "SELECT ispopulated FROM pg_matviews \
                 WHERE schemaname = 'isahl' AND matviewname = 'mv_inventory'",
            )
            .fetch_one(&exercise_pool)
            .await
            .expect("read populated state");
            assert!(populated);
        }
        Ok(())
    })
    .await
    .expect("unpopulated bootstrap and recovery");

    let probe_pool = pool.clone();
    let probe = with_mv_recovery(pool.clone(), async move {
        sqlx::query("REFRESH MATERIALIZED VIEW isahl.mv_inventory WITH NO DATA")
            .execute(&probe_pool)
            .await
            .expect("make MV unpopulated for recovery probe");
        Err("forced exercise error to verify MV recovery".to_owned())
    })
    .await;
    assert_eq!(
        probe,
        Err("forced exercise error to verify MV recovery".to_owned())
    );
    let populated: bool = sqlx::query_scalar(
        "SELECT ispopulated FROM pg_matviews \
         WHERE schemaname = 'isahl' AND matviewname = 'mv_inventory'",
    )
    .fetch_one(&pool)
    .await
    .expect("read recovered state");
    assert!(populated, "error path must restore the shared MV");
}

fn valid_observed_refresh(snapshot: SnapshotIdentityCertificate) -> ObservedRefreshCertificate {
    use runtime_contract::refinement::{LockKind, ObservedRefreshEvent, UnlockResult};
    ObservedRefreshCertificate::new(
        LockKind::Plan,
        snapshot,
        vec![
            ObservedRefreshEvent::Lock(LockKind::Plan),
            ObservedRefreshEvent::BeginTx(LockKind::Plan),
            ObservedRefreshEvent::Refresh,
            ObservedRefreshEvent::Commit,
            ObservedRefreshEvent::Unlock {
                lane: LockKind::Plan,
                result: UnlockResult::Ok,
            },
        ],
    )
}

#[test]
fn refined_refresh_rejects_row_drift_even_when_observed_certificate_is_valid() {
    use runtime_contract::refinement::MvRefreshCertificate;
    let observed = valid_observed_refresh(SnapshotIdentityCertificate::new(
        "snapshot-a".to_owned(),
        "snapshot-a".to_owned(),
    ));
    assert!(observed.is_valid());
    let refined = RefinedMvRefresh {
        projection: MvRefreshCertificate::new(1, 1, 0, 0, 1),
        observed,
    };
    assert!(!refined.is_valid());
}

#[test]
fn refined_refresh_rejects_changed_database_snapshot_identity() {
    use runtime_contract::refinement::MvRefreshCertificate;
    let mut refined = RefinedMvRefresh {
        projection: MvRefreshCertificate::new(1, 1, 0, 0, 0),
        observed: valid_observed_refresh(SnapshotIdentityCertificate::new(
            "snapshot-a".to_owned(),
            "snapshot-a".to_owned(),
        )),
    };
    assert!(refined.is_valid());
    refined.observed.snapshot.after = "snapshot-b".to_owned();
    assert!(!refined.is_valid());
    refined.observed.snapshot.before.clear();
    refined.observed.snapshot.after.clear();
    assert!(
        !refined.is_valid(),
        "empty database snapshot IDs must fail closed"
    );
}

#[tokio::test]
async fn stocktake_projection_tracks_gain_loss_and_soft_delete_fallback() {
    let pool = connect_test_db().await;
    let targets = cleanup_targets();
    let guard = RunGuard::new(&targets);
    let tag = guard.tag().to_string();
    let (product, storage) = seed_stock(&pool, &tag, "10.0000000001".parse().unwrap()).await;
    trigger_registry::stock_materialization::ensure_mv_inventory(&pool)
        .await
        .expect("ensure MV before stocktake audit");
    insert_counting(
        &pool,
        &tag,
        "OLD",
        product,
        storage,
        "2026-12-01",
        "13.5000000001".parse().unwrap(),
    )
    .await;
    refresh_valid(&pool).await;
    let mut tx = pool.begin().await.expect("begin gain audit");
    let gain = audit_stocktake_projection_tx(&mut tx, product, storage)
        .await
        .expect("gain audit");
    assert!(gain.is_valid(), "gain projection: {gain:?}");
    assert_eq!(gain.try_calibration_delta(), Some("3.5".parse().unwrap()));
    tx.rollback().await.expect("rollback gain read");
    let (gain_result, parallel_result) = tokio::join!(
        calibrate(&pool, &tag, "GAIN", product, storage),
        calibrate(&pool, &tag, "GAIN-PARALLEL", product, storage),
    );
    let calibrated_gain = gain_result.expect("gain calibration applies");
    let parallel = parallel_result.expect("parallel different-code calibration");
    assert!(calibrated_gain.is_valid());
    assert!(parallel.is_valid());
    assert_eq!(parallel.book_after, calibrated_gain.book_after);
    assert_eq!(calibrated_gain.book_after, "13.5000000001".parse().unwrap());
    let applied_code: String = sqlx::query_scalar(
        r#"SELECT code FROM isahl."zc_id_stat-sto-voucher"
           WHERE code IN ($1, $2) AND deleted_at IS NULL"#,
    )
    .bind(format!("AR-CAL-GAIN-{tag}"))
    .bind(format!("AR-CAL-GAIN-PARALLEL-{tag}"))
    .fetch_one(&pool)
    .await
    .expect("exactly one competing code must persist its voucher");
    let replay_suffix = if applied_code == format!("AR-CAL-GAIN-{tag}") {
        "GAIN"
    } else {
        "GAIN-PARALLEL"
    };
    assert!(
        calibrate(&pool, &tag, replay_suffix, product, storage)
            .await
            .is_none(),
        "the code that actually persisted a voucher must be idempotent"
    );
    let zero = calibrate(&pool, &tag, "ZERO", product, storage)
        .await
        .expect("zero-delta certificate");
    assert!(zero.is_valid());
    assert_eq!(zero.voucher_delta, Decimal::ZERO);
    let zero_replay = calibrate(&pool, &tag, "ZERO", product, storage)
        .await
        .expect("zero delta has no persistent applied marker");
    assert!(zero_replay.is_valid());
    assert_eq!(zero_replay.voucher_delta, Decimal::ZERO);
    let voucher_count: i64 = sqlx::query_scalar(
        r#"SELECT count(*) FROM isahl."zc_id_stat-sto-voucher" WHERE code LIKE $1 AND deleted_at IS NULL"#,
    )
    .bind(format!("AR-CAL%-{tag}"))
    .fetch_one(&pool).await.expect("count calibration vouchers");
    assert_eq!(
        voucher_count, 1,
        "persisted-code replay and zero-delta retries must not add vouchers"
    );
    let mut non_read_committed = pool.begin().await.expect("begin isolation guard test");
    sqlx::query("SET TRANSACTION ISOLATION LEVEL REPEATABLE READ")
        .execute(&mut *non_read_committed)
        .await
        .expect("set repeatable read");
    let dk = ontology_binding::resolve(&pool, ("GC", "FJA", "↓_BE"))
        .await
        .expect("resolve isolation guard coordinates");
    let rejected = apply_stocktake_calibration_tx(
        &mut non_read_committed,
        product,
        storage,
        &format!("AR-CAL-RR-{tag}"),
        dk,
        1,
    )
    .await;
    non_read_committed
        .rollback()
        .await
        .expect("rollback isolation guard test");
    assert!(
        rejected.is_err(),
        "stale repeatable-read snapshots must fail closed"
    );
    refresh_valid(&pool).await;
    let mut tx = pool.begin().await.expect("begin converged gain audit");
    let converged = audit_stocktake_projection_tx(&mut tx, product, storage)
        .await
        .unwrap();
    assert!(converged.is_valid());
    assert_eq!(converged.projected_variance, Some(Decimal::ZERO));
    tx.rollback().await.expect("rollback converged gain read");

    let newer = insert_counting(
        &pool,
        &tag,
        "NEW",
        product,
        storage,
        "2026-12-02",
        "8.0000000001".parse().unwrap(),
    )
    .await;
    refresh_valid(&pool).await;
    let mut tx = pool.begin().await.expect("begin loss audit");
    let loss = audit_stocktake_projection_tx(&mut tx, product, storage)
        .await
        .expect("loss audit");
    assert!(loss.is_valid(), "loss projection: {loss:?}");
    assert_eq!(loss.try_calibration_delta(), Some("-5.5".parse().unwrap()));
    tx.rollback().await.expect("rollback loss read");
    let calibrated_loss = calibrate(&pool, &tag, "LOSS", product, storage)
        .await
        .expect("loss calibration applies");
    assert!(calibrated_loss.is_valid());
    assert_eq!(calibrated_loss.book_after, "8.0000000001".parse().unwrap());
    refresh_valid(&pool).await;

    sqlx::query(r#"UPDATE isahl."zc_id_deta-counting" SET deleted_at = NOW() WHERE id = $1"#)
        .bind(newer)
        .execute(&pool)
        .await
        .expect("soft-delete latest count");
    refresh_valid(&pool).await;
    let mut tx = pool.begin().await.expect("begin fallback audit");
    let fallback = audit_stocktake_projection_tx(&mut tx, product, storage)
        .await
        .expect("fallback audit");
    assert!(fallback.is_valid());
    assert_eq!(fallback.counted, "13.5000000001".parse().unwrap());
    tx.rollback().await.expect("rollback fallback read");

    insert_counting(
        &pool,
        &tag,
        "UNREFRESHED",
        product,
        storage,
        "2026-12-03",
        Decimal::from(9),
    )
    .await;
    let mut tx = pool.begin().await.expect("begin stale audit");
    assert!(!audit_stocktake_projection_tx(&mut tx, product, storage)
        .await
        .unwrap()
        .is_valid());
    tx.rollback().await.expect("rollback stale read");
    cleanup_run(&pool, &tag, &targets)
        .await
        .expect("cleanup stocktake fixtures");
    refresh_valid(&pool).await;
}

#[tokio::test]
async fn concurrent_audited_refreshes_match_fixed_snapshots_with_writers_and_readers() {
    let pool = connect_test_db().await;
    let targets = cleanup_targets();
    let guard = RunGuard::new(&targets);
    let tag = guard.tag().to_string();
    let (product, storage) = seed_stock(&pool, &tag, Decimal::from(1)).await;
    trigger_registry::stock_materialization::ensure_mv_inventory(&pool)
        .await
        .expect("ensure MV before concurrent audit");
    refresh_valid(&pool).await;

    let writer = async {
        for _ in 0..8 {
            let mut tx = pool.begin().await.map_err(|error| error.to_string())?;
            apply_stock_delta_dim_decimal_tx_opt(
                &mut tx,
                product,
                Some(storage),
                StockDim::Qty,
                Decimal::new(125, 3),
            )
            .await?;
            tx.commit().await.map_err(|error| error.to_string())?;
            tokio::task::yield_now().await;
        }
        Ok::<(), String>(())
    };
    let reader = async {
        for _ in 0..12 {
            let count: i64 = sqlx::query_scalar(
                "SELECT count(*) FROM isahl.mv_inventory WHERE production_id = $1 AND storage_id = $2",
            )
            .bind(product)
            .bind(storage)
            .fetch_one(&pool)
            .await
            .map_err(|error| error.to_string())?;
            if count != 1 {
                return Err(format!("MV read returned {count} rows"));
            }
            tokio::task::yield_now().await;
        }
        Ok::<(), String>(())
    };
    let default_refresh_one = async {
        MvInventoryRefreshHandler::new(pool.clone())
            .refresh_once()
            .await
            .map_err(|error| error.to_string())
    };
    let default_refresh_two = async {
        MvInventoryRefreshHandler::new(pool.clone())
            .refresh_once()
            .await
            .map_err(|error| error.to_string())
    };
    let (writer, reader, first, second, third, default_one, default_two) = tokio::join!(
        writer,
        reader,
        audited_certificate(&pool),
        audited_certificate(&pool),
        audited_certificate(&pool),
        default_refresh_one,
        default_refresh_two,
    );
    writer.expect("concurrent writer");
    reader.expect("concurrent reader");
    default_one.expect("default refresh competing with audited lane");
    default_two.expect("second default refresh competing with audited lane");
    for certificate in [first, second, third] {
        let certificate = certificate.expect("concurrent audited refresh");
        assert!(
            certificate.is_valid(),
            "concurrent snapshot drift: {certificate:?}"
        );
        assert!(certificate.projection.is_valid());
        assert!(certificate.observed.is_valid());
        assert_eq!(
            certificate.observed.events.first(),
            Some(&runtime_contract::refinement::ObservedRefreshEvent::Lock(
                runtime_contract::refinement::LockKind::Plan
            ))
        );
        assert!(certificate
            .observed
            .events
            .contains(&runtime_contract::refinement::ObservedRefreshEvent::Refresh));
        assert!(matches!(
            certificate.observed.events.last(),
            Some(runtime_contract::refinement::ObservedRefreshEvent::Unlock {
                lane: runtime_contract::refinement::LockKind::Plan,
                result: runtime_contract::refinement::UnlockResult::Ok,
            })
        ));
    }
    refresh_valid(&pool).await;
    let qty: Decimal = sqlx::query_scalar(
        "SELECT qty FROM isahl.mv_inventory WHERE production_id = $1 AND storage_id = $2",
    )
    .bind(product)
    .bind(storage)
    .fetch_one(&pool)
    .await
    .expect("read final MV quantity");
    assert_eq!(qty, Decimal::from(2));

    let mut tx = pool.begin().await.expect("begin unrefreshed write");
    apply_stock_delta_dim_decimal_tx_opt(
        &mut tx,
        product,
        Some(storage),
        StockDim::Qty,
        Decimal::from(1),
    )
    .await
    .expect("write without refresh");
    tx.commit().await.expect("commit unrefreshed write");
    let mut tx = pool.begin().await.expect("begin drift audit");
    let drift = trigger_registry::mv_refinement::audit_mv_inventory_projection_tx(&mut tx)
        .await
        .expect("drift audit");
    assert!(!drift.is_valid());
    assert!(drift.drifted_rows > 0);
    tx.rollback().await.expect("rollback drift read");
    refresh_valid(&pool).await;
    cleanup_run(&pool, &tag, &targets)
        .await
        .expect("cleanup concurrency fixtures");
    refresh_valid(&pool).await;
}
