//! position Decimal 精确性与新鲜度隔离真库测试：
//! 超过 2^53 且带小数、scale/负数、whs 尾余额 Decimal 精确、store/namespace 隔离、
//! missing/error stale、scheduler 刷新结果上报接口编译冒烟。

use actix_web::{test as http_test, web, App};
use common::testing::connect_test_db;
use inventory::models::{NameResolver, RefKind, RefNames};
use inventory::position::dk::{resolve as resolve_dk, resolve_conn as resolve_dk_conn, DkEntity};
use inventory::position::{
    Lock, PgPositionStore, PlaceRef, PositionError, PositionFilter, PositionFreshness,
    PositionQuery, PositionRead, PositionStore, RefreshReport, StockDelta, VoucherLeaf,
    VoucherOutcome, VoucherRef, VoucherWriteOnce,
};
use inventory::routes::{configure_routes, configure_routes_with_freshness};
use rust_decimal::Decimal;
use sqlx::{PgConnection, PgPool};
use std::collections::HashMap;
use std::str::FromStr;
use std::sync::Arc;

#[derive(Clone, Default)]
struct EmptyNameResolver;

#[async_trait::async_trait]
impl NameResolver for EmptyNameResolver {
    async fn resolve(&self, _pool: &PgPool, kind: RefKind, _ids: &[i64]) -> RefNames {
        let mut names = RefNames::new();
        names.insert(kind, HashMap::new());
        names
    }
}

fn tag() -> u128 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos()
}

fn dec(s: &str) -> Decimal {
    Decimal::from_str(s).expect("decimal literal")
}

async fn create_material(pool: &PgPool) -> i64 {
    let code = format!("MAT-POS-DF-{}", tag());
    let (dk_scene, dk_factor, dk_function) = resolve_dk(pool, DkEntity::Production)
        .await
        .expect("resolve production dk");
    sqlx::query_scalar(
        r#"INSERT INTO isahl."zc_id_prod-material-made" (id, code, notice, created_by_id, created_at, updated_at, dk_scene, dk_factor, dk_function)
           VALUES (isahl.gen_next_zuid(), $1, $1, 1, NOW(), NOW(), $2, $3, $4) RETURNING id"#,
    )
    .bind(&code)
    .bind(dk_scene)
    .bind(dk_factor)
    .bind(dk_function)
    .fetch_one(pool)
    .await
    .expect("insert material")
}

async fn create_bin(pool: &PgPool) -> i64 {
    let code = format!("BIN-POS-DF-{}", tag());
    let (dk_scene, dk_factor, dk_function) = resolve_dk(pool, DkEntity::StoragePlace)
        .await
        .expect("resolve storage-place dk");
    sqlx::query_scalar(
        r#"INSERT INTO isahl."zc_id_stor-plc-bin" (id, code, notice, created_by_id, created_at, updated_at, dk_scene, dk_factor, dk_function)
           VALUES (isahl.gen_next_zuid(), $1, $1, 1, NOW(), NOW(), $2, $3, $4) RETURNING id"#,
    )
    .bind(&code)
    .bind(dk_scene)
    .bind(dk_factor)
    .bind(dk_function)
    .fetch_one(pool)
    .await
    .expect("insert bin")
}

async fn cleanup(pool: &PgPool, material: i64, bin: i64, codes: &[String]) {
    for code in codes {
        let _ = ::common::testing::cleanup_exec!(
            pool,
            r#"DELETE FROM isahl."zc_id_stat-whs-voucher" WHERE code = $1"#,
            code
        );
    }
    let _ = ::common::testing::cleanup_exec!(
        pool,
        r#"DELETE FROM isahl."zc_id_production_rr_storage" WHERE ref_left = $1"#,
        material
    );
    let _ = ::common::testing::cleanup_exec!(
        pool,
        r#"DELETE FROM isahl."zc_id_production" WHERE id = $1"#,
        material
    );
    let _ = ::common::testing::cleanup_exec!(
        pool,
        r#"DELETE FROM isahl."zc_id_stor-plc-bin" WHERE id = $1"#,
        bin
    );
}

struct VoucherWriter {
    code: String,
}

#[async_trait::async_trait]
impl VoucherWriteOnce for VoucherWriter {
    async fn write(
        self: Box<Self>,
        conn: &mut PgConnection,
    ) -> Result<VoucherOutcome, PositionError> {
        let (dk_scene, dk_factor, dk_function) =
            resolve_dk_conn(conn, DkEntity::WhsVoucher).await?;
        let id: i64 = sqlx::query_scalar(
            r#"INSERT INTO isahl."zc_id_stat-whs-voucher" (id, code, created_by_id, created_at, updated_at, dk_scene, dk_factor, dk_function)
               VALUES (isahl.gen_next_zuid(), $1, 1, NOW(), NOW(), $2, $3, $4) RETURNING id"#,
        )
        .bind(&self.code)
        .bind(dk_scene)
        .bind(dk_factor)
        .bind(dk_function)
        .fetch_one(&mut *conn)
        .await?;
        Ok(VoucherOutcome::Posted(VoucherRef {
            leaf: VoucherLeaf::Whs,
            id,
        }))
    }
}

async fn voucher_balance(pool: &PgPool, voucher_id: i64) -> (Option<Decimal>, Option<Decimal>) {
    sqlx::query_as(
        r#"SELECT pre.mark, bal.mark
           FROM isahl."zc_id_stat-whs-voucher" v
           LEFT JOIN isahl.zc_id_scale pre ON pre.id = v.qk_pre_balance
           LEFT JOIN isahl.zc_id_scale bal ON bal.id = v.qk_balance
           WHERE v.id = $1"#,
    )
    .bind(voucher_id)
    .fetch_one(pool)
    .await
    .expect("voucher balance query")
}

async fn mv_qty(pool: &PgPool, material: i64, place: PlaceRef) -> Option<Decimal> {
    sqlx::query_scalar(
        r#"SELECT m.qty FROM isahl.mv_inventory m
           WHERE m.production_id = $1 AND m.storage_id IS NOT DISTINCT FROM $2"#,
    )
    .bind(material)
    .bind(place.id())
    .fetch_optional(pool)
    .await
    .expect("mv_inventory qty query")
}

async fn page_qty(store: &PgPositionStore, material: i64, place: PlaceRef) -> Option<Decimal> {
    let page = store
        .positions(&PositionRead::Page(
            PositionQuery::new(PositionFilter::default().material(material)).page(1, 100),
        ))
        .await
        .expect("positions page")
        .page
        .expect("page body");
    page.items
        .iter()
        .find(|row| row.material_id == material && row.place_id == place.id())
        .map(|row| row.qty)
}

/// >2^53 带小数 + scale/负数：写后余额、exact 读、mv_inventory qty 精确相等；
/// 单位置 whs 凭证尾余额 Decimal 精确（不经 float8）。
#[tokio::test]
async fn decimal_precision_write_readback_and_tail_balance_on_real_db() {
    let pool = connect_test_db().await;
    let material = create_material(&pool).await;
    let bin = create_bin(&pool).await;
    let place = PlaceRef::Bin(bin);
    let store = PgPositionStore::new(pool.clone());
    let code1 = format!("POS-DF-WHS-{}", tag());
    let code2 = format!("POS-DF-WHS2-{}", tag());

    let huge = dec("9007199254740993.1234567891");
    assert!(huge > Decimal::from(1u64 << 53));

    // 1) 大数 + 长小数写入：balances / balance / mv_inventory 精确一致
    let applied = store
        .apply(&[StockDelta::new(material, place, huge)], 7)
        .await
        .expect("apply huge decimal");
    assert_eq!(applied.balances, vec![huge]);
    assert_eq!(
        store.balance(material, place, Lock::Shared).await.unwrap(),
        Some(huge)
    );
    assert_eq!(mv_qty(&pool, material, place).await, Some(huge));
    assert_eq!(page_qty(&store, material, place).await, Some(huge));

    // 2) 小数负增量（scale 10）精确
    let small = dec("1.2345678901");
    let expected = dec("9007199254740991.8888888990");
    let applied = store
        .apply(
            &[StockDelta::new(material, place, dec("-1.2345678901")).require_sufficient(true)],
            7,
        )
        .await
        .expect("apply negative decimal");
    assert_eq!(applied.balances, vec![expected]);
    assert_eq!(huge.checked_sub(small), Some(expected));
    assert_eq!(
        store.balance(material, place, Lock::Shared).await.unwrap(),
        Some(expected)
    );
    assert_eq!(mv_qty(&pool, material, place).await, Some(expected));

    // 3) 跨零到负数：精确负结存
    let to_negative = dec("-9007199254740994.3888888990");
    let negative = dec("-2.5");
    assert_eq!(expected.checked_add(to_negative), Some(negative));
    store
        .apply(&[StockDelta::new(material, place, to_negative)], 7)
        .await
        .expect("apply crossing zero");
    assert_eq!(
        store.balance(material, place, Lock::Shared).await.unwrap(),
        Some(negative)
    );
    assert_eq!(mv_qty(&pool, material, place).await, Some(negative));

    // 4) 单位置 whs 凭证：qk_pre_balance = after - income + outgo，全程 Decimal
    let material2 = create_material(&pool).await;
    let bin2 = create_bin(&pool).await;
    let place2 = PlaceRef::Bin(bin2);
    let first = store
        .apply_for_voucher(
            &[StockDelta::new(material2, place2, huge)],
            VoucherLeaf::Whs,
            Box::new(VoucherWriter {
                code: code1.clone(),
            }),
            7,
        )
        .await
        .expect("voucher apply huge");
    let (pre, bal) = voucher_balance(&pool, first.voucher.unwrap().id).await;
    assert_eq!(pre, Some(Decimal::ZERO));
    assert_eq!(bal, Some(huge));

    let second = store
        .apply_for_voucher(
            &[StockDelta::new(material2, place2, dec("-1.2345678901"))],
            VoucherLeaf::Whs,
            Box::new(VoucherWriter {
                code: code2.clone(),
            }),
            7,
        )
        .await
        .expect("voucher apply negative decimal");
    let (pre, bal) = voucher_balance(&pool, second.voucher.unwrap().id).await;
    assert_eq!(pre, Some(huge));
    assert_eq!(bal, Some(expected));
    assert_eq!(mv_qty(&pool, material2, place2).await, Some(expected));

    cleanup(&pool, material, bin, &[]).await;
    cleanup(&pool, material2, bin2, &[code1, code2]).await;
}

/// 两个 store / 不同 pool / 不同 namespace freshness 隔离，互不清除 stale；
/// clone 与显式句柄共享同一状态。
#[tokio::test]
async fn freshness_isolated_per_store_pool_and_namespace() {
    let pool = connect_test_db().await;
    let other_pool = connect_test_db().await;
    let store_a = PgPositionStore::new(pool.clone());
    let store_b = PgPositionStore::new(pool.clone());
    let store_ns_a = PgPositionStore::for_namespace(pool.clone(), "ns-a");
    let store_ns_b = PgPositionStore::for_namespace(pool.clone(), "ns-b");
    let store_other_pool = PgPositionStore::new(other_pool);
    assert_eq!(store_ns_a.namespace(), "ns-a");
    assert_eq!(store_ns_b.namespace(), "ns-b");
    assert!(!store_a.freshness().stale);
    assert!(!store_b.freshness().stale);

    // 同 pool 不同 store 隔离
    store_a
        .record_refresh(&RefreshReport::Failed("store-a boom".into()))
        .await;
    assert!(store_a.freshness().stale);
    assert!(!store_b.freshness().stale, "另一 store 不得被置 stale");
    assert!(!store_other_pool.freshness().stale);

    // store_b 成功不得清除 store_a 的 stale
    store_b.record_refresh(&RefreshReport::Refreshed).await;
    assert!(store_b.freshness().at.is_some());
    assert!(!store_b.freshness().stale);
    assert!(store_a.freshness().stale, "不同 store 成功不得清除 stale");

    // namespace 隔离
    store_ns_a.record_refresh(&RefreshReport::Missing).await;
    assert!(store_ns_a.freshness().stale);
    assert!(!store_ns_b.freshness().stale, "不同 namespace 不得互相污染");
    store_ns_b.record_refresh(&RefreshReport::Refreshed).await;
    assert!(!store_ns_b.freshness().stale);
    assert!(store_ns_a.freshness().stale);

    // clone 共享同一状态
    let clone_a = store_a.clone();
    clone_a.record_refresh(&RefreshReport::Refreshed).await;
    assert!(!store_a.freshness().stale);
    assert!(store_a.freshness().at.is_some());

    // 显式共享句柄：scheduler 侧持有句柄上报，store 立即观察
    let handle = store_ns_b.freshness_handle();
    assert_eq!(handle.namespace(), "ns-b");
    handle.record(&RefreshReport::Failed("scheduler failure".into()));
    assert!(store_ns_b.freshness().stale);
    store_ns_b.record_refresh(&RefreshReport::Refreshed).await;
    assert!(!handle.snapshot().stale);
}

/// missing/error 置 stale + even-log；成功清 stale 并记录最近成功调用时点。
#[tokio::test]
async fn missing_and_error_mark_stale_and_success_clears() {
    let pool = connect_test_db().await;
    let store = PgPositionStore::new(pool.clone());
    assert!(!store.freshness().stale);
    let failure_notice = format!("mv_inventory 刷新失败: simulated-{}", tag());
    let failure_report = RefreshReport::Failed(format!("simulated-{}", tag()));
    let failure_reason = match &failure_report {
        RefreshReport::Failed(error) => format!("mv_inventory 刷新失败: {error}"),
        _ => unreachable!(),
    };

    // error → stale
    store.record_refresh(&failure_report).await;
    assert!(store.freshness().stale);
    assert!(failure_report.is_stale());
    let logged: i64 =
        sqlx::query_scalar(r#"SELECT count(*) FROM isahl."zc_id_even-log" WHERE notice = $1"#)
            .bind(&failure_reason)
            .fetch_one(&pool)
            .await
            .expect("even-log count");
    assert!(logged >= 1, "刷新失败 MUST 留 even-log");
    let _ = ::common::testing::cleanup_exec!(
        &pool,
        r#"DELETE FROM isahl."zc_id_even-log" WHERE notice = $1"#,
        &failure_reason
    );
    let _ = failure_notice;

    // success → clears stale + records last successful call
    store.record_refresh(&RefreshReport::Refreshed).await;
    let fresh = store.freshness();
    assert!(!fresh.stale);
    assert!(fresh.at.is_some(), "成功 MUST 记录最近成功调用时点");
    let at_before_missing = fresh.at;

    // missing (Ok(false)) → stale，保留最近成功时点
    store.record_refresh(&RefreshReport::Missing).await;
    let missing = store.freshness();
    assert!(missing.stale);
    assert_eq!(missing.at, at_before_missing);
    let _ = ::common::testing::cleanup_exec!(
        &pool,
        r#"DELETE FROM isahl."zc_id_even-log" WHERE notice = $1"#,
        "mv_inventory 不存在或未填充（刷新跳过）"
    );

    // 真库成功刷新路径（写径同款 refresh）清 stale
    store.refresh().await;
    assert!(!store.freshness().stale);
    assert!(store.freshness().at.is_some());
}

/// scheduler 后续接线接口编译冒烟：RefreshReport + PositionFreshness 句柄，
/// 并把真实 `refresh_mv_inventory_autocommit` 结果经同一路径上报。
#[tokio::test]
async fn scheduler_refresh_report_interface_smoke() {
    let pool = connect_test_db().await;
    let handle = PositionFreshness::new("scheduler-smoke");
    assert_eq!(handle.namespace(), "scheduler-smoke");

    handle.record(&RefreshReport::from_result(Ok(true)));
    assert!(!handle.snapshot().stale);
    assert!(handle.snapshot().at.is_some());

    handle.record_result(Ok(false));
    assert!(handle.snapshot().stale);

    handle.record(&RefreshReport::Failed("scheduler err".into()));
    assert!(handle.snapshot().stale);

    handle.record(&RefreshReport::Refreshed);
    assert!(!handle.snapshot().stale);

    // 与 scheduler 周期刷新同源的真实刷新结果上报
    let result = trigger_registry::mv_refinement::refresh_mv_inventory_autocommit(&pool)
        .await
        .expect("refresh mv_inventory");
    assert!(result, "测试库 mv_inventory 已存在且已填充");
    let store = PgPositionStore::with_freshness(pool, handle.clone());
    store
        .record_refresh(&RefreshReport::from_result(Ok(result)))
        .await;
    assert!(!store.freshness().stale);
    assert!(!handle.snapshot().stale);
    assert_eq!(store.namespace(), "scheduler-smoke");
}

/// 刷新 ticket 顺序：开始刷新前分配单调递增 ticket，结果按 ticket 应用；
/// ticket1 成功晚于 ticket2 失败到达时 MUST 被忽略，最终仍 stale。
#[test]
fn older_ticket_success_cannot_clear_newer_ticket_failure() {
    let handle = PositionFreshness::new("ticket-order");
    let ticket_success = handle.begin_refresh();
    let ticket_failure = handle.begin_refresh();
    assert!(ticket_success < ticket_failure, "ticket MUST 单调递增");

    assert!(
        handle.record_ticket(
            ticket_failure,
            &RefreshReport::Failed("newer failure".into())
        ),
        "newer failure MUST apply"
    );
    assert!(handle.snapshot().stale);

    assert!(
        !handle.record_ticket(ticket_success, &RefreshReport::Refreshed),
        "older ticket result MUST be ignored"
    );
    assert!(
        handle.snapshot().stale,
        "晚到的旧成功不得清除新失败置的 stale"
    );

    let ticket_latest = handle.begin_refresh();
    assert!(
        handle.record_ticket(ticket_latest, &RefreshReport::Refreshed),
        "newest ticket MUST apply"
    );
    assert!(!handle.snapshot().stale);
    assert!(handle.snapshot().at.is_some());

    assert!(
        !handle.record_ticket(
            ticket_failure,
            &RefreshReport::Failed("stale older failure".into())
        ),
        "older failure MUST NOT overwrite newer success"
    );
    assert!(!handle.snapshot().stale);
}

async fn seed_route_balance(pool: &PgPool) -> (i64, i64, PgPositionStore) {
    let material = create_material(pool).await;
    let bin = create_bin(pool).await;
    let store = PgPositionStore::new(pool.clone());
    store
        .apply(
            &[StockDelta::new(material, PlaceRef::Bin(bin), dec("1"))],
            7,
        )
        .await
        .expect("seed route balance row");
    (material, bin, store)
}

/// 路由默认/显式配置的 freshness 跨请求共享：注入句柄置 stale，两个请求依次观察
/// stale=true → stale=false；旧实现每请求新建 store/freshness 无法观察同一状态。
#[actix_web::test]
async fn configure_routes_with_freshness_shares_handle_across_requests() {
    let pool = connect_test_db().await;
    let (material, bin, seed_store) = seed_route_balance(&pool).await;
    let freshness = PositionFreshness::new("routes-configured");
    freshness.record(&RefreshReport::Missing);
    assert!(freshness.snapshot().stale);

    let app = http_test::init_service(
        App::new()
            .app_data(web::Data::new(pool.clone()))
            .app_data(web::Data::new(
                Arc::new(EmptyNameResolver) as Arc<dyn NameResolver>
            ))
            .configure(|cfg| configure_routes_with_freshness(cfg, freshness.clone())),
    )
    .await;
    let uri = format!("/balances?page=1&page_size=10&production_id={material}");

    let resp =
        http_test::call_service(&app, http_test::TestRequest::get().uri(&uri).to_request()).await;
    assert!(resp.status().is_success(), "status={}", resp.status());
    let body = String::from_utf8(http_test::read_body(resp).await.to_vec()).expect("utf8 body");
    assert!(
        body.contains("\"stale\":true"),
        "configured shared handle stale MUST surface in response: {body}"
    );

    freshness.record(&RefreshReport::Refreshed);
    let resp =
        http_test::call_service(&app, http_test::TestRequest::get().uri(&uri).to_request()).await;
    assert!(resp.status().is_success(), "status={}", resp.status());
    let body = String::from_utf8(http_test::read_body(resp).await.to_vec()).expect("utf8 body");
    assert!(
        body.contains("\"stale\":false"),
        "same handle fresh MUST surface in later request: {body}"
    );
    assert!(!body.contains("\"stale\":true"));

    cleanup(&pool, material, bin, &[]).await;
    seed_store.refresh().await;
}

/// 生产组合根路径：App 级注入 `web::Data<PositionFreshness>` 时，默认 `configure_routes`
///（旧签名）MUST 优先使用该长生命周期句柄，而不是配置期默认句柄。
#[actix_web::test]
async fn configure_routes_prefers_host_injected_freshness() {
    let pool = connect_test_db().await;
    let (material, bin, seed_store) = seed_route_balance(&pool).await;
    let host_freshness = PositionFreshness::new("host-ns");
    host_freshness.record(&RefreshReport::Missing);

    let app = http_test::init_service(
        App::new()
            .app_data(web::Data::new(pool.clone()))
            .app_data(web::Data::new(
                Arc::new(EmptyNameResolver) as Arc<dyn NameResolver>
            ))
            // 模拟 Gateway/host App 级注入的 per-namespace 长生命周期句柄
            .app_data(web::Data::new(host_freshness.clone()))
            .configure(configure_routes),
    )
    .await;
    let uri = format!("/balances?page=1&page_size=10&production_id={material}");

    let resp =
        http_test::call_service(&app, http_test::TestRequest::get().uri(&uri).to_request()).await;
    assert!(resp.status().is_success(), "status={}", resp.status());
    let body = String::from_utf8(http_test::read_body(resp).await.to_vec()).expect("utf8 body");
    assert!(
        body.contains("\"stale\":true"),
        "host-injected handle stale MUST override default route freshness: {body}"
    );

    host_freshness.record(&RefreshReport::Refreshed);
    let resp =
        http_test::call_service(&app, http_test::TestRequest::get().uri(&uri).to_request()).await;
    assert!(resp.status().is_success(), "status={}", resp.status());
    let body = String::from_utf8(http_test::read_body(resp).await.to_vec()).expect("utf8 body");
    assert!(
        body.contains("\"stale\":false"),
        "host-injected handle fresh MUST surface in later request: {body}"
    );
    assert!(!body.contains("\"stale\":true"));

    cleanup(&pool, material, bin, &[]).await;
    seed_store.refresh().await;
}
