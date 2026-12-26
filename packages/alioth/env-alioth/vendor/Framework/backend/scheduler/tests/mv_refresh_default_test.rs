//! 默认 MV 刷新加固集成测试（framework-scheduler）：
//!
//! 1. 源静止时默认 `refresh_once` 后完整 projection audit 一致；
//! 2. 未填充时报告与 `ScheduledHandler::run` 的 `processed` / `summary` 诚实；缺失 DDL 场景归 ignore 自愈测试；
//! 3. 默认周期刷新不执行 ensure（不自动创建缺失视图、不做非并发全锁填充）；
//! 4. 既有 refined / 并发 / 自愈语义由同目录其余测试文件覆盖。

use common::testing::{cleanup_run, connect_test_db, run_tag, CleanupTarget};
use framework_scheduler::mv_refresh::{
    MvInventoryRefreshHandler, MvRefreshOutcome, MV_INVENTORY_REFRESH_PLAN_CODE,
};
use framework_scheduler::{ScheduledHandler, SchedulerContext};
use inventory::position::{PgPositionStore, RefreshReport as PositionRefreshReport};
use sqlx::PgPool;

/// 同一测试 binary 内测试并行跑：所有触及共享 MV 状态的用例串行。
static DB_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

fn cleanup_targets() -> [CleanupTarget<'static>; 4] {
    [
        CleanupTarget::new("isahl", "zc_id_prod-payload_rr_stor-container", "code"),
        CleanupTarget::new("isahl", "zc_id_prod-freight_road-sales", "code"),
        CleanupTarget::new("isahl", "zc_id_stor-traffic_line", "code"),
        CleanupTarget::new("isahl", "zc_id_scal-common", "code"),
    ]
}

async fn seed_inventory_row(pool: &PgPool, tag: &str) -> (i64, i64) {
    let coords = ontology_binding::resolve(pool, ("TX", "FJA", "↑_GG"))
        .await
        .expect("resolve coords");
    let product: i64 = sqlx::query_scalar(
        r#"INSERT INTO isahl."zc_id_prod-freight_road-sales"
           (id, code, notice, _t_, created_by_id, dk_scene, dk_factor, dk_function)
           VALUES (isahl.gen_next_zuid(), $1, '默认刷新测试产品', '实例', 1, $2, $3, $4) RETURNING id"#,
    )
    .bind(format!("MVR-DEFAULT-PRODUCT-{tag}"))
    .bind(coords.0)
    .bind(coords.1)
    .bind(coords.2)
    .fetch_one(pool)
    .await
    .expect("insert product");
    let storage: i64 = sqlx::query_scalar(
        r#"INSERT INTO isahl."zc_id_stor-traffic_line"
           (id, code, notice, created_by_id, dk_scene, dk_factor, dk_function)
           VALUES (isahl.gen_next_zuid(), $1, '默认刷新测试储元', 1, $2, $3, $4) RETURNING id"#,
    )
    .bind(format!("MVR-DEFAULT-STORAGE-{tag}"))
    .bind(coords.0)
    .bind(coords.1)
    .bind(coords.2)
    .fetch_one(pool)
    .await
    .expect("insert storage");
    let mut tx = pool.begin().await.expect("begin stock fixture");
    trigger_registry::stock_materialization::ensure_stock_row_dim_tx(
        &mut tx,
        product,
        storage,
        trigger_registry::stock_materialization::StockDim::Qty,
    )
    .await
    .expect("ensure stock row");
    trigger_registry::stock_materialization::apply_stock_delta_dim_tx(
        &mut tx,
        product,
        storage,
        trigger_registry::stock_materialization::StockDim::Qty,
        5.0,
    )
    .await
    .expect("seed stock delta");
    sqlx::query(
        r#"UPDATE isahl."zc_id_production_rr_storage" SET code = $1
           WHERE ref_left = $2 AND ref_right = $3 AND deleted_at IS NULL"#,
    )
    .bind(format!("MVR-DEFAULT-ROW-{tag}"))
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
    .bind(format!("MVR-DEFAULT-BOOK-{tag}"))
    .bind(product)
    .bind(storage)
    .execute(&mut *tx)
    .await
    .expect("tag book scalar");
    tx.commit().await.expect("commit stock fixture");
    (product, storage)
}

async fn view_state(pool: &PgPool, view: &str) -> Option<bool> {
    sqlx::query_scalar(
        "SELECT ispopulated FROM pg_matviews \
         WHERE schemaname = 'isahl' AND matviewname = $1",
    )
    .bind(view)
    .fetch_optional(pool)
    .await
    .expect("matview state probe")
}

async fn run_handler(pool: &PgPool) -> (u64, String) {
    let handler = MvInventoryRefreshHandler::new(pool.clone());
    let ctx = SchedulerContext {
        pool: pool.clone(),
        plan_id: 0,
        plan_code: MV_INVENTORY_REFRESH_PLAN_CODE.to_string(),
    };
    let result = handler.run(&ctx).await.expect("handler run");
    (result.processed, result.summary)
}

#[tokio::test]
async fn default_refresh_projection_audit_stays_consistent() {
    let _guard = DB_LOCK.lock().await;
    let pool = connect_test_db().await;
    trigger_registry::stock_materialization::ensure_mv_inventory(&pool)
        .await
        .expect("ensure mv_inventory");
    let missing = trigger_registry::stock_materialization::mv_inventory_missing_base_columns(&pool)
        .await
        .expect("base column probe");
    if !missing.is_empty() || view_state(&pool, "mv_inventory").await.is_none() {
        eprintln!("skipped: mv_inventory 降级未建（missing={missing:?}）");
        return;
    }
    let tag = run_tag();
    let targets = cleanup_targets();
    let (product, storage) = seed_inventory_row(&pool, &tag).await;
    let handler = MvInventoryRefreshHandler::new(pool.clone());
    let freshness = handler.freshness_handle();
    let store = PgPositionStore::with_freshness(pool.clone(), freshness.clone());
    freshness.record(&PositionRefreshReport::Missing);
    assert!(
        store.freshness().stale,
        "shared handle must propagate stale"
    );

    // 源静止：写入完成后仅执行默认刷新，随后完整 projection audit MUST 一致。
    let report = handler
        .refresh_once_report()
        .await
        .expect("default refresh report");
    assert_eq!(
        report.mv_inventory,
        MvRefreshOutcome::Refreshed,
        "populated mv_inventory must refresh on default path"
    );
    assert!(
        !store.freshness().stale,
        "scheduler refresh must clear stale through the shared position handle"
    );

    let mut tx = pool.begin().await.expect("begin projection audit");
    let certificate = trigger_registry::mv_refinement::audit_mv_inventory_projection_tx(&mut tx)
        .await
        .expect("projection audit");
    tx.rollback().await.expect("rollback projection audit");
    assert!(
        certificate.is_valid(),
        "full projection audit after default refresh must agree: {certificate:?}"
    );
    let seeded: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM isahl.mv_inventory WHERE production_id = $1 AND storage_id = $2",
    )
    .bind(product)
    .bind(storage)
    .fetch_one(&pool)
    .await
    .expect("seeded mv row");
    assert_eq!(
        seeded, 1,
        "seeded source row must be visible in mv_inventory"
    );

    cleanup_run(&pool, &tag, &targets)
        .await
        .expect("cleanup default refresh fixture");
    handler
        .refresh_once()
        .await
        .expect("default refresh after cleanup");
}

#[tokio::test]
async fn default_refresh_reports_unpopulated_honestly() {
    let _guard = DB_LOCK.lock().await;
    let pool = connect_test_db().await;
    trigger_registry::stock_materialization::ensure_mv_inventory(&pool)
        .await
        .expect("ensure mv_inventory");
    trigger_registry::stock_materialization::ensure_mv_title_ownership(&pool)
        .await
        .expect("ensure mv_title_ownership");
    let inventory = view_state(&pool, "mv_inventory").await;
    let title = view_state(&pool, "mv_title_ownership").await;
    if inventory != Some(true) || title != Some(true) {
        eprintln!("skipped: 物化视图未就绪（inventory={inventory:?}, title={title:?}）");
        return;
    }
    let handler = MvInventoryRefreshHandler::new(pool.clone());
    let ctx = SchedulerContext {
        pool: pool.clone(),
        plan_id: 0,
        plan_code: MV_INVENTORY_REFRESH_PLAN_CODE.to_string(),
    };

    // 1) 两视图均已填充：processed=2，summary 无跳过项。
    let result = handler.run(&ctx).await.expect("run all populated");
    assert_eq!(result.processed, 2, "summary={}", result.summary);
    assert!(
        !result.summary.contains("skipped"),
        "no skipped item expected: {}",
        result.summary
    );
    assert!(
        !result.summary.contains("跳过"),
        "summary must not mention skipped items: {}",
        result.summary
    );

    // 2) title 未填充：默认刷新如实报告 SkippedUnpopulated，不发起非并发全锁填充。
    sqlx::query("REFRESH MATERIALIZED VIEW isahl.mv_title_ownership WITH NO DATA")
        .execute(&pool)
        .await
        .expect("unpopulate title mv");
    let report = handler
        .refresh_once_report()
        .await
        .expect("report unpopulated title");
    let result = handler.run(&ctx).await.expect("run unpopulated title");
    assert_eq!(
        report.mv_title_ownership,
        MvRefreshOutcome::SkippedUnpopulated,
        "unpopulated title view must report SkippedUnpopulated"
    );
    assert_eq!(result.processed, 1, "summary={}", result.summary);
    assert!(
        result.summary.contains("mv_title_ownership")
            && result.summary.contains("skipped_unpopulated"),
        "summary must list skipped unpopulated title view: {}",
        result.summary
    );
    let still_unpopulated = view_state(&pool, "mv_title_ownership").await == Some(false);
    trigger_registry::stock_materialization::ensure_mv_title_ownership(&pool)
        .await
        .expect("initial fill title view");
    assert!(
        still_unpopulated,
        "default refresh must not run non-concurrent fill for unpopulated view"
    );
    assert_eq!(
        view_state(&pool, "mv_title_ownership").await,
        Some(true),
        "ensure performs initial fill under title lock"
    );

    // 3) 两视图均未填充：processed=0，summary 同时列出两个跳过项；不执行 DROP DDL。
    sqlx::query("REFRESH MATERIALIZED VIEW isahl.mv_inventory WITH NO DATA")
        .execute(&pool)
        .await
        .expect("unpopulate inventory mv");
    sqlx::query("REFRESH MATERIALIZED VIEW isahl.mv_title_ownership WITH NO DATA")
        .execute(&pool)
        .await
        .expect("unpopulate title mv again");
    let (processed, summary) = run_handler(&pool).await;
    // 恢复共享视图后再断言
    trigger_registry::stock_materialization::ensure_mv_inventory(&pool)
        .await
        .expect("restore inventory view");
    trigger_registry::stock_materialization::ensure_mv_title_ownership(&pool)
        .await
        .expect("restore title view");
    assert_eq!(
        processed, 0,
        "all-skipped run must report processed=0: {summary}"
    );
    assert!(
        summary.contains("mv_inventory: skipped_unpopulated")
            && summary.contains("mv_title_ownership: skipped_unpopulated"),
        "summary must list both skipped items honestly: {summary}"
    );
}
