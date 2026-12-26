//! 库存统计查询服务——position module 的读面适配（分页 + 货/储元名称解析）
//!
//! 语义（用户裁定）：库存 = 货（production）在储元（storage）中的时空切片数量统计。
//! 数据源 = position module 的快照读面（`positions(Page)`），新鲜度随行透传。

use crate::models::{InventoryBalanceSummary, NameResolver, RefKind};
use crate::position::{
    PgPositionStore, PositionFilter, PositionFreshness, PositionQuery, PositionRead, PositionSort,
    PositionStore,
};
use common::AliothError as ApiError;
use crud::{ListQuery, PaginatedResponse};
use sqlx::PgPool;
use std::sync::Arc;

/// 库存统计服务（通用；refs 解析由 namespace 壳注入）
#[derive(Clone)]
pub struct InventoryService {
    pool: PgPool,
    resolver: Arc<dyn NameResolver>,
    position: Arc<dyn PositionStore>,
}

impl InventoryService {
    pub fn new(pool: PgPool, resolver: Arc<dyn NameResolver>) -> Self {
        Self::with_freshness(pool, resolver, PositionFreshness::new("default"))
    }

    /// 注入显式共享新鲜度句柄（路由配置/组合根长生命周期共用）。
    pub fn with_freshness(
        pool: PgPool,
        resolver: Arc<dyn NameResolver>,
        freshness: PositionFreshness,
    ) -> Self {
        Self::with_position(
            pool.clone(),
            resolver,
            Arc::new(PgPositionStore::with_freshness(pool, freshness)),
        )
    }

    /// 注入 position store（测试/多 adapter）
    pub fn with_position(
        pool: PgPool,
        resolver: Arc<dyn NameResolver>,
        position: Arc<dyn PositionStore>,
    ) -> Self {
        Self {
            pool,
            resolver,
            position,
        }
    }

    /// 分页查询库存余额（时空切片数量统计）
    ///
    /// - 过滤：`production_id` / `storage_id`（可选）
    /// - 排序：`qty` 降序（默认）/ `production_id` 升序
    pub async fn list(
        &self,
        query: &ListQuery,
        production_id: Option<i64>,
        storage_id: Option<i64>,
    ) -> Result<PaginatedResponse<InventoryBalanceSummary>, ApiError> {
        let sort = match query.sort_field.as_deref() {
            Some("production") => PositionSort::MaterialAsc,
            _ => PositionSort::QtyDesc,
        };
        let filter = PositionFilter {
            material_id: production_id,
            place_id: storage_id,
            place_kind: None,
            ..Default::default()
        };
        let read = PositionRead::Page(
            PositionQuery::new(filter)
                .page(query.page, query.page_size)
                .sort(sort),
        );
        let view = self.position.positions(&read).await?;
        let page = view
            .page
            .ok_or_else(|| ApiError::Internal("position positions(Page) 未返回分页体".into()))?;
        let freshness = view.freshness;

        let production_ids: Vec<i64> = page.items.iter().map(|r| r.material_id).collect();
        // 储元可为空（未分配桶）⇒ 名称解析只取非空 id
        let storage_ids: Vec<i64> = page.items.iter().filter_map(|r| r.place_id).collect();
        let names = self
            .resolver
            .resolve(&self.pool, RefKind::Material, &production_ids)
            .await;
        let place_names = self
            .resolver
            .resolve(&self.pool, RefKind::Place, &storage_ids)
            .await;

        let items = page
            .items
            .into_iter()
            .map(|row| InventoryBalanceSummary {
                id: row.id,
                production_id: row.material_id,
                production_name: names
                    .get(&RefKind::Material)
                    .and_then(|m| m.get(&row.material_id))
                    .cloned(),
                storage_id: row.place_id,
                storage_name: row.place_id.and_then(|sid| {
                    place_names
                        .get(&RefKind::Place)
                        .and_then(|m| m.get(&sid))
                        .cloned()
                }),
                qty: row.qty,
                capacity: row.capacity,
                unit_pricing: row.unit_pricing,
                refreshed_at: freshness.at,
                freshness: freshness.clone(),
            })
            .collect();

        Ok(PaginatedResponse {
            items,
            total: page.total,
            page: page.page,
            page_size: page.page_size,
        })
    }
}
