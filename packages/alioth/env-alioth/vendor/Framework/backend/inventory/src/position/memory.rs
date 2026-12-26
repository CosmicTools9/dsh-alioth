//! 内存 adapter：接口序/幂等/护栏/聚合的单测 seam。
//!
//! **不建模**祖先 rollup、有效期过滤、物化快照刷新与凭证写入——这些行为
//! MUST 由真库集成测试覆盖（见 design §Adapter / seam）。

use super::{
    Freshness, GroupQuery, Lock, PlaceRef, PositionApplied, PositionError, PositionQuery,
    PositionRead, PositionRow, PositionStore, PositionView, StockDelta, VoucherLeaf, VoucherRef,
    VoucherWriteOnce,
};
use chrono::Utc;
use rust_decimal::Decimal;
use std::collections::HashMap;
use std::sync::{Mutex, RwLock};

/// 内存位置表
#[derive(Default)]
pub struct InMemoryPosition {
    balances: Mutex<HashMap<(i64, PlaceRef), Decimal>>,
    stale: RwLock<bool>,
}

impl InMemoryPosition {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn set_stale(&self, stale: bool) {
        *self.stale.write().unwrap_or_else(|e| e.into_inner()) = stale;
    }

    pub fn seed(&self, material: i64, place: PlaceRef, qty: Decimal) {
        self.balances
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert((material, place), qty);
    }

    pub fn current(&self, material: i64, place: PlaceRef) -> Decimal {
        self.balances
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(&(material, place))
            .copied()
            .unwrap_or_default()
    }

    fn apply_deltas(&self, deltas: &[StockDelta]) -> Result<PositionApplied, PositionError> {
        let mut map = self.balances.lock().unwrap_or_else(|e| e.into_inner());
        // 先校验全部充足性，再一次性写入（与真库事务语义对齐）
        for d in deltas {
            if d.require_sufficient && d.qty < Decimal::ZERO {
                // 无行 = 首挂放行；有行才拦（与真库 adapter 同语义）
                if let Some(available) = map.get(&(d.material, d.place)).copied() {
                    if available + d.qty < Decimal::ZERO {
                        return Err(PositionError::InsufficientBalance {
                            available,
                            requested: d.qty,
                        });
                    }
                }
            }
        }
        let mut balances = Vec::with_capacity(deltas.len());
        for d in deltas {
            let entry = map.entry((d.material, d.place)).or_default();
            *entry += d.qty;
            balances.push(*entry);
        }
        Ok(PositionApplied {
            voucher: None,
            balances,
            created: true,
        })
    }
}

#[async_trait::async_trait]
impl PositionStore for InMemoryPosition {
    async fn apply(
        &self,
        deltas: &[StockDelta],
        _actor: i64,
    ) -> Result<PositionApplied, PositionError> {
        self.apply_deltas(deltas)
    }

    async fn apply_for_voucher(
        &self,
        deltas: &[StockDelta],
        leaf: VoucherLeaf,
        _write_voucher: Box<dyn VoucherWriteOnce>,
        _actor: i64,
    ) -> Result<PositionApplied, PositionError> {
        // 内存 adapter 不执行凭证写入者（无 DB 连接）；凭证 id 为哨兵 0。
        let mut applied = self.apply_deltas(deltas)?;
        applied.voucher = Some(VoucherRef { leaf, id: 0 });
        Ok(applied)
    }

    async fn balance(
        &self,
        material: i64,
        place: PlaceRef,
        _lock: Lock,
    ) -> Result<Option<Decimal>, PositionError> {
        Ok(self
            .balances
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(&(material, place))
            .copied())
    }

    async fn positions(&self, read: &PositionRead) -> Result<PositionView, PositionError> {
        let freshness = Freshness {
            at: Some(Utc::now()),
            stale: *self.stale.read().unwrap_or_else(|e| e.into_inner()),
        };
        let rows: Vec<PositionRow> = self
            .balances
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .map(|((material_id, place), qty)| PositionRow {
                id: *material_id,
                material_id: *material_id,
                place_id: place.id(),
                qty: *qty,
                capacity: Decimal::ZERO,
                unit_pricing: None,
                updated_at: None,
            })
            .collect();
        match read {
            PositionRead::Page(query) => {
                let items = rows
                    .into_iter()
                    .filter(|r| query.filter.material_id.is_none_or(|m| r.material_id == m))
                    .filter(|r| query.filter.place_id.is_none_or(|p| r.place_id == Some(p)))
                    .filter(|r| {
                        query
                            .filter
                            .material_ids
                            .as_ref()
                            .is_none_or(|ids| ids.contains(&r.material_id))
                    })
                    .filter(|r| !query.filter.positive_capacity_only || r.capacity > Decimal::ZERO)
                    .take(query.page_size.max(0) as usize)
                    .collect::<Vec<_>>();
                Ok(PositionView {
                    freshness,
                    page: Some(common::PaginatedResponse::new(
                        items,
                        0,
                        query.page.max(1),
                        query.page_size,
                    )),
                    groups: None,
                })
            }
            PositionRead::Group(query) => {
                let rows: Vec<PositionRow> = rows
                    .into_iter()
                    .filter(|r| query.filter.material_id.is_none_or(|m| r.material_id == m))
                    .filter(|r| query.filter.place_id.is_none_or(|p| r.place_id == Some(p)))
                    .filter(|r| {
                        query
                            .filter
                            .material_ids
                            .as_ref()
                            .is_none_or(|ids| ids.contains(&r.material_id))
                    })
                    .filter(|r| !query.filter.positive_capacity_only || r.capacity > Decimal::ZERO)
                    .collect();
                let summary = super::GroupSummary {
                    total_quantity: rows.iter().map(|r| r.qty).sum(),
                    total_capacity: rows.iter().map(|r| r.capacity).sum(),
                    low_stock_count: rows.iter().filter(|r| r.qty <= Decimal::ZERO).count() as i64,
                };
                let by_place = matches!(query.by, super::GroupBy::Place | super::GroupBy::All)
                    .then(|| summarize(&rows, |r| r.place_id))
                    .unwrap_or_default();
                let by_material =
                    matches!(query.by, super::GroupBy::Material | super::GroupBy::All)
                        .then(|| summarize(&rows, |r| Some(r.material_id)))
                        .unwrap_or_default();
                Ok(PositionView {
                    freshness,
                    page: None,
                    groups: Some(super::PositionGroups {
                        by_place,
                        by_material,
                        summary,
                    }),
                })
            }
        }
    }
}

fn summarize(
    rows: &[PositionRow],
    key: impl Fn(&PositionRow) -> Option<i64>,
) -> Vec<super::GroupRow> {
    let mut map: HashMap<Option<i64>, (Decimal, Decimal, i64, i64)> = HashMap::new();
    for row in rows {
        let entry = map.entry(key(row)).or_default();
        entry.0 += row.qty;
        entry.1 += row.capacity;
        entry.2 += 1;
        if row.qty <= Decimal::ZERO {
            entry.3 += 1;
        }
    }
    let mut out: Vec<super::GroupRow> = map
        .into_iter()
        .map(
            |(id, (total_quantity, total_capacity, item_count, low_stock_count))| super::GroupRow {
                id,
                total_quantity,
                total_capacity,
                item_count,
                low_stock_count,
            },
        )
        .collect();
    out.sort_by(|a, b| {
        b.total_quantity
            .cmp(&a.total_quantity)
            .then(a.id.cmp(&b.id))
    });
    out
}

/// 便捷：分页查询构造（测试用）
pub fn page_all() -> PositionQuery {
    PositionQuery {
        filter: Default::default(),
        page: 1,
        page_size: 1000,
        sort: Default::default(),
    }
}

/// 便捷：分组查询构造（测试用）
pub fn group_all() -> GroupQuery {
    GroupQuery {
        by: super::GroupBy::All,
        place_kind: None,
        filter: super::PositionFilter::default(),
    }
}
