//! position module 单测（内存 adapter）：接口序、护栏、分组。
//!
//! 真库行为（祖先 rollup、有效期、尾余额、刷新）由 `position_pg_test` 覆盖。

use inventory::position::{
    GroupBy, GroupQuery, InMemoryPosition, Lock, PlaceRef, PositionRead, PositionStore, StockDelta,
    VoucherLeaf,
};
use rust_decimal::Decimal;

fn delta(material: i64, place: PlaceRef, qty: i64) -> StockDelta {
    StockDelta::new(material, place, Decimal::from(qty))
}

#[tokio::test]
async fn apply_accumulates_and_returns_balance_per_line() {
    let store = InMemoryPosition::new();
    let bin = PlaceRef::Bin(9);
    let applied = store
        .apply(&[delta(1, bin, 5), delta(1, bin, 3)], 7)
        .await
        .unwrap();
    assert_eq!(applied.balances, vec![Decimal::from(5), Decimal::from(8)]);
    assert_eq!(store.current(1, bin), Decimal::from(8));
    assert_eq!(
        store.balance(1, bin, Lock::Shared).await.unwrap(),
        Some(Decimal::from(8))
    );
}

#[tokio::test]
async fn sufficiency_guard_rejects_overdraw_but_allows_first_hang() {
    let store = InMemoryPosition::new();
    let bin = PlaceRef::Bin(9);

    // 无行 ⇒ 首挂放行（真库同语义）
    store
        .apply(&[delta(1, bin, -2).require_sufficient(true)], 7)
        .await
        .unwrap();
    assert_eq!(store.current(1, bin), Decimal::from(-2));

    // 有行 ⇒ 可用 3，请求 -4 拒绝，且不发生部分写入
    store.apply(&[delta(2, bin, 3)], 7).await.unwrap();
    let err = store
        .apply(&[delta(2, bin, -4).require_sufficient(true)], 7)
        .await
        .unwrap_err();
    assert!(matches!(
        err,
        inventory::position::PositionError::InsufficientBalance { .. }
    ));
    assert_eq!(store.current(2, bin), Decimal::from(3));
}

#[tokio::test]
async fn voucher_path_returns_voucher_ref_and_group_summary() {
    let store = InMemoryPosition::new();
    store.seed(1, PlaceRef::Bin(2), Decimal::from(4));
    store.seed(2, PlaceRef::Bin(3), Decimal::from(0));

    let applied = store
        .apply_for_voucher(
            &[delta(1, PlaceRef::Bin(2), 1)],
            VoucherLeaf::Whs,
            Box::new(NoopWriter),
            7,
        )
        .await
        .unwrap();
    assert_eq!(applied.voucher.map(|v| v.leaf), Some(VoucherLeaf::Whs));
    assert_eq!(applied.balances, vec![Decimal::from(5)]);

    let view = store
        .positions(&PositionRead::Group(GroupQuery::new(GroupBy::All)))
        .await
        .unwrap();
    let groups = view.groups.unwrap();
    assert_eq!(groups.summary.total_quantity, Decimal::from(5));
    assert_eq!(groups.summary.low_stock_count, 1);
    assert_eq!(groups.by_place.len(), 2);
    assert_eq!(groups.by_material.len(), 2);
    assert!(!view.freshness.stale);
}

struct NoopWriter;

#[async_trait::async_trait]
impl inventory::position::VoucherWriteOnce for NoopWriter {
    async fn write(
        self: Box<Self>,
        _conn: &mut sqlx::PgConnection,
    ) -> Result<inventory::position::VoucherOutcome, inventory::position::PositionError> {
        unreachable!("内存 adapter 不执行凭证写入者")
    }
}
