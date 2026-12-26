//! `PositionStore` 的生产 adapter：PostgreSQL 实现。
//!
//! 写径复用 `trigger-registry::stock_materialization` 原语（D-018 物化内核），
//! 本文件只补：位置校验、事务内充足性、有效期/计价单位回写、凭证尾余额、
//! 提交后刷新与新鲜度。

use super::{
    Freshness, GroupBy, GroupQuery, GroupRow, GroupSummary, Lock, PlaceKind, PlaceRef,
    PositionApplied, PositionError, PositionFilter, PositionGroups, PositionQuery, PositionRead,
    PositionRow, PositionSort, PositionStore, PositionView, StockDelta, VoucherLeaf,
    VoucherOutcome, VoucherRef, VoucherWriteOnce,
};
use chrono::{DateTime, Utc};
use common::sql_dispatch::{DynamicSql, SqlPart, StaticSql};
use rust_decimal::Decimal;
use sqlx::{PgConnection, PgPool};
use std::sync::{Arc, RwLock};
use trigger_registry::stock_materialization::{
    apply_stock_delta_dim_decimal_tx_opt, backfill_voucher_balance_decimal_tx,
    stock_mark_decimal_dim_tx_opt, StockDim,
};

/// mv_inventory 读行（id, material, place, qty, capacity, unit_pricing, updated_at）
type PositionDbRow = (
    i64,
    i64,
    Option<i64>,
    Decimal,
    Decimal,
    Option<i64>,
    Option<DateTime<Utc>>,
);

#[derive(Default)]
struct FreshnessInner {
    stale: bool,
    last_success: Option<DateTime<Utc>>,
    /// 已应用结果的最高刷新 ticket（0 = 尚无结果）。
    last_applied_ticket: u64,
    /// 下一个待分配的刷新 ticket（从 1 开始单调递增）。
    next_ticket: u64,
}

impl FreshnessInner {
    fn apply(&mut self, report: &RefreshReport) {
        match report {
            RefreshReport::Refreshed => {
                self.stale = false;
                self.last_success = Some(Utc::now());
            }
            RefreshReport::Missing | RefreshReport::Failed(_) => {
                self.stale = true;
            }
        }
    }
}

#[derive(Default)]
struct FreshnessState {
    inner: RwLock<FreshnessInner>,
}

/// 一次快照刷新调用的结果（只描述最近刷新调用，不声称线性一致）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RefreshReport {
    /// 刷新调用成功（`Ok(true)`）：只代表最近一次刷新调用完成，不承诺线性一致。
    Refreshed,
    /// 视图缺失/未填充（`Ok(false)`）：快照不可用。
    Missing,
    /// 刷新调用失败。
    Failed(String),
}

impl RefreshReport {
    /// 把 `refresh_mv_inventory_autocommit` 的 `Result<bool, String>` 映射为报告。
    pub fn from_result(result: Result<bool, String>) -> Self {
        match result {
            Ok(true) => Self::Refreshed,
            Ok(false) => Self::Missing,
            Err(error) => Self::Failed(error),
        }
    }

    /// 非 `Refreshed`（缺失/失败）均意味着快照 stale。
    pub fn is_stale(&self) -> bool {
        !matches!(self, Self::Refreshed)
    }
}

/// 可克隆的新鲜度共享句柄（按 namespace 标记隔离）。
///
/// 状态归属于句柄（`Arc` 共享）：同一句柄的 store / scheduler 共享 stale/at；
/// 不同句柄（不同 store 实例、不同 pool、不同 namespace）互不清除对方 stale。
/// 刷新结果按开始时间分配的单调 ticket 排序：旧 ticket 结果不得覆盖新 ticket 状态。
#[derive(Clone)]
pub struct PositionFreshness {
    namespace: Arc<str>,
    state: Arc<FreshnessState>,
}

impl PositionFreshness {
    pub fn new(namespace: impl Into<String>) -> Self {
        Self {
            namespace: Arc::from(namespace.into()),
            state: Arc::new(FreshnessState::default()),
        }
    }

    pub fn namespace(&self) -> &str {
        &self.namespace
    }

    pub fn snapshot(&self) -> Freshness {
        let inner = self.state.inner.read().unwrap_or_else(|e| e.into_inner());
        Freshness {
            at: inner.last_success,
            stale: inner.stale,
        }
    }

    /// 在刷新开始前分配单调递增 ticket；结果返回后以同一 ticket 调用 [`record_ticket`].
    pub fn begin_refresh(&self) -> u64 {
        let mut inner = self.state.inner.write().unwrap_or_else(|e| e.into_inner());
        inner.next_ticket = inner.next_ticket.wrapping_add(1);
        inner.next_ticket
    }

    /// 按刷新开始时间分配的 ticket 记录结果。
    ///
    /// 仅当 ticket 大于已应用的最高 ticket 才生效；旧 ticket 结果被忽略并返回 `false`，
    /// 因此旧成功不能清除新失败置的 stale。
    pub fn record_ticket(&self, ticket: u64, report: &RefreshReport) -> bool {
        let mut inner = self.state.inner.write().unwrap_or_else(|e| e.into_inner());
        if ticket <= inner.last_applied_ticket {
            return false;
        }
        inner.last_applied_ticket = ticket;
        inner.apply(report);
        true
    }

    /// 记录一次刷新调用结果（兼容既有调用方）：以当前时刻分配的新 ticket 立即生效。
    /// - `Refreshed`：清 stale 并记录最近成功刷新调用时点；
    /// - `Missing` / `Failed`：置 stale（保留最近成功调用时点）。
    pub fn record(&self, report: &RefreshReport) {
        let mut inner = self.state.inner.write().unwrap_or_else(|e| e.into_inner());
        inner.next_ticket = inner.next_ticket.wrapping_add(1);
        inner.last_applied_ticket = inner.next_ticket;
        inner.apply(report);
    }

    /// 兼容既有 `Result<bool, String>` 刷新结果的便捷入口。
    pub fn record_result(&self, result: Result<bool, String>) {
        self.record(&RefreshReport::from_result(result));
    }
}

/// 生产实现
#[derive(Clone)]
pub struct PgPositionStore {
    pool: PgPool,
    freshness: PositionFreshness,
}

impl PgPositionStore {
    pub fn new(pool: PgPool) -> Self {
        Self::for_namespace(pool, "default")
    }

    /// 独立新鲜度状态并带 namespace 标记：不同 store / namespace 互不清除 stale。
    pub fn for_namespace(pool: PgPool, namespace: impl Into<String>) -> Self {
        Self::with_freshness(pool, PositionFreshness::new(namespace))
    }

    /// 注入显式共享句柄（多 store / scheduler 共享同一新鲜度状态时使用）。
    pub fn with_freshness(pool: PgPool, freshness: PositionFreshness) -> Self {
        Self { pool, freshness }
    }

    pub fn pool(&self) -> &PgPool {
        &self.pool
    }

    /// 可克隆共享句柄（scheduler 后续上报刷新结果用）。
    pub fn freshness_handle(&self) -> PositionFreshness {
        self.freshness.clone()
    }

    pub fn namespace(&self) -> &str {
        self.freshness.namespace()
    }

    pub fn freshness(&self) -> Freshness {
        self.freshness.snapshot()
    }

    /// 记录一次刷新调用结果（写径与 scheduler 共用）；
    /// `Missing` / `Failed` 置 stale 并留 even-log（best-effort）。
    pub async fn record_refresh(&self, report: &RefreshReport) {
        self.freshness.record(report);
        self.log_refresh_report(report).await;
    }

    async fn record_refresh_ticket(&self, ticket: u64, report: &RefreshReport) {
        if !self.freshness.record_ticket(ticket, report) {
            log::debug!("position: 忽略旧刷新结果 ticket={ticket}: {report:?}");
            return;
        }
        self.log_refresh_report(report).await;
    }

    async fn log_refresh_report(&self, report: &RefreshReport) {
        match report {
            RefreshReport::Refreshed => {}
            RefreshReport::Missing => {
                log::warn!("position: mv_inventory 不存在或未填充——快照置 stale");
                self.write_even_log("mv_inventory 不存在或未填充（刷新跳过）")
                    .await;
            }
            RefreshReport::Failed(error) => {
                log::warn!(
                    "position: mv_inventory 刷新失败: {error}（写已提交；周期任务/下次写径兜底）"
                );
                self.write_even_log(&format!("mv_inventory 刷新失败: {error}"))
                    .await;
            }
        }
    }

    async fn apply_core(
        &self,
        deltas: &[StockDelta],
        writer: Option<Box<dyn VoucherWriteOnce>>,
        _leaf: Option<VoucherLeaf>,
        actor: i64,
    ) -> Result<PositionApplied, PositionError> {
        if deltas.is_empty() && writer.is_none() {
            return Ok(PositionApplied {
                voucher: None,
                balances: Vec::new(),
                created: true,
            });
        }

        let mut tx = self.pool.begin().await?;
        let mut voucher: Option<VoucherRef> = None;
        if let Some(writer) = writer {
            match writer.write(&mut tx).await? {
                VoucherOutcome::Existing(existing) => {
                    tx.rollback().await?;
                    return Ok(PositionApplied {
                        voucher: Some(existing),
                        balances: Vec::new(),
                        created: false,
                    });
                }
                VoucherOutcome::Posted(posted) => voucher = Some(posted),
            }
        }

        // fail-closed 先于任何写入：全部位置校验通过才动结存
        for d in deltas {
            self.validate_place(&mut tx, d.place).await?;
        }

        let has_unit_pricing = self.has_unit_pricing_column(&mut tx).await?;
        if !has_unit_pricing && deltas.iter().any(|d| d.unit_pricing.is_some()) {
            return Err(PositionError::ModelSyncPending(
                "结存关系行缺列 sk_unit-pricing（模型未同步到本库），不可写入计价单位".into(),
            ));
        }

        let period_id = if deltas.is_empty() {
            None
        } else {
            Some(self.create_period(&mut tx, actor).await?)
        };

        let mut balances = Vec::with_capacity(deltas.len());
        for d in deltas {
            if d.require_sufficient && d.qty < Decimal::ZERO {
                // 无结存行 = 首挂（挂账语义，CT putaway 先例）⇒ 放行；有行才拦。
                if let Some(available) = self
                    .balance_tx(&mut tx, d.material, d.place, Lock::Update)
                    .await?
                {
                    if available + d.qty < Decimal::ZERO {
                        return Err(PositionError::InsufficientBalance {
                            available,
                            requested: d.qty,
                        });
                    }
                }
            }

            apply_stock_delta_dim_decimal_tx_opt(
                &mut tx,
                d.material,
                d.place.id(),
                StockDim::Qty,
                d.qty,
            )
            .await?;

            if let Some(rel_id) = self.relation_row_id(&mut tx, d.material, d.place).await? {
                if let Some(period_id) = period_id {
                    self.set_period(&mut tx, rel_id, period_id, actor).await?;
                }
                if let Some(unit_pricing) = d.unit_pricing {
                    self.set_unit_pricing(&mut tx, rel_id, unit_pricing).await?;
                }
            }

            let mark =
                stock_mark_decimal_dim_tx_opt(&mut tx, d.material, d.place.id(), StockDim::Qty)
                    .await?;
            balances.push(mark);
        }

        // 单位置凭证才可定义尾余额（跨位置 transfer/putaway 走 apply，跳过）
        if let (Some(voucher), Some(first)) = (voucher, deltas.first()) {
            let single_place = deltas
                .iter()
                .all(|d| d.material == first.material && d.place == first.place);
            if single_place {
                let income = deltas
                    .iter()
                    .filter(|d| d.qty > Decimal::ZERO)
                    .map(|d| d.qty)
                    .try_fold(Decimal::ZERO, |acc, value| {
                        acc.checked_add(value).ok_or_else(|| {
                            PositionError::Model("凭证尾余额 income 汇总 Decimal 溢出".into())
                        })
                    })?;
                let outgo = deltas
                    .iter()
                    .filter(|d| d.qty < Decimal::ZERO)
                    .map(|d| {
                        Decimal::ZERO.checked_sub(d.qty).ok_or_else(|| {
                            PositionError::Model("凭证尾余额 outgo 取负 Decimal 溢出".into())
                        })
                    })
                    .try_fold(
                        Decimal::ZERO,
                        |acc, value| -> Result<Decimal, PositionError> {
                            acc.checked_add(value?).ok_or_else(|| {
                                PositionError::Model("凭证尾余额 outgo 汇总 Decimal 溢出".into())
                            })
                        },
                    )?;
                let after = *balances.last().unwrap_or(&Decimal::ZERO);
                backfill_voucher_balance_decimal_tx(&mut tx, voucher.id, income, outgo, after)
                    .await?;
            }
        }

        tx.commit().await?;
        self.refresh_snapshot().await;
        Ok(PositionApplied {
            voucher,
            balances,
            created: true,
        })
    }

    async fn validate_place(
        &self,
        conn: &mut PgConnection,
        place: PlaceRef,
    ) -> Result<(), PositionError> {
        let Some(kind) = place.kind() else {
            return Ok(()); // Unassigned：ref_right IS NULL，无子叶可校验
        };
        let Some(id) = place.id() else {
            return Ok(());
        };
        let exists: bool = match kind {
            PlaceKind::Container => {
                sqlx::query_scalar(
                    r#"SELECT EXISTS (SELECT 1 FROM isahl."zc_id_stor-container"
                                  WHERE id = $1 AND deleted_at IS NULL)"#,
                )
                .bind(id)
                .fetch_one(&mut *conn)
                .await?
            }
            PlaceKind::Bin => {
                sqlx::query_scalar(
                    r#"SELECT EXISTS (SELECT 1 FROM isahl."zc_id_stor-plc-bin"
                                  WHERE id = $1 AND deleted_at IS NULL)"#,
                )
                .bind(id)
                .fetch_one(&mut *conn)
                .await?
            }
            PlaceKind::TrafficLine => {
                sqlx::query_scalar(
                    r#"SELECT EXISTS (SELECT 1 FROM isahl."zc_id_stor-traffic_line"
                                  WHERE id = $1 AND deleted_at IS NULL)"#,
                )
                .bind(id)
                .fetch_one(&mut *conn)
                .await?
            }
        };
        if !exists {
            return Err(PositionError::PlaceKindMismatch { place });
        }
        Ok(())
    }

    async fn relation_row_id(
        &self,
        conn: &mut PgConnection,
        material: i64,
        place: PlaceRef,
    ) -> Result<Option<i64>, PositionError> {
        let row: Option<i64> = sqlx::query_scalar(
            r#"SELECT r.id FROM isahl."zc_id_production_rr_storage" r
               WHERE r.ref_left = $1 AND r.ref_right IS NOT DISTINCT FROM $2
                 AND r.deleted_at IS NULL
               ORDER BY r.id DESC LIMIT 1"#,
        )
        .bind(material)
        .bind(place.id())
        .fetch_optional(&mut *conn)
        .await?;
        Ok(row)
    }

    async fn create_period(
        &self,
        conn: &mut PgConnection,
        actor: i64,
    ) -> Result<i64, PositionError> {
        let id: i64 = sqlx::query_scalar(
            r#"INSERT INTO isahl."zc_id_segm-date"
                 (id, date_st, date_ed, created_by_id, updated_by_id, created_at, updated_at)
               VALUES (isahl.gen_next_uid(578), '2024-01-01'::timestamptz, '2099-12-31'::timestamptz, $1, $1, NOW(), NOW())
               RETURNING id"#,
        )
        .bind(actor)
        .fetch_one(&mut *conn)
        .await?;
        Ok(id)
    }

    async fn set_period(
        &self,
        conn: &mut PgConnection,
        rel_id: i64,
        period_id: i64,
        actor: i64,
    ) -> Result<(), PositionError> {
        sqlx::query(
            r#"UPDATE isahl."zc_id_production_rr_storage"
               SET qk_period = $1, updated_by_id = $3, operated_by_id = $3, updated_at = NOW()
               WHERE id = $2"#,
        )
        .bind(period_id)
        .bind(rel_id)
        .bind(actor)
        .execute(&mut *conn)
        .await?;
        Ok(())
    }

    async fn set_unit_pricing(
        &self,
        conn: &mut PgConnection,
        rel_id: i64,
        unit_pricing: i64,
    ) -> Result<(), PositionError> {
        sqlx::query(
            r#"UPDATE isahl."zc_id_production_rr_storage"
               SET "sk_unit-pricing" = $1, updated_at = NOW() WHERE id = $2"#,
        )
        .bind(unit_pricing)
        .bind(rel_id)
        .execute(&mut *conn)
        .await?;
        Ok(())
    }

    async fn has_unit_pricing_column(
        &self,
        conn: &mut PgConnection,
    ) -> Result<bool, PositionError> {
        let ok: bool = sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM pg_attribute a \
             JOIN pg_class c ON c.oid = a.attrelid \
             JOIN pg_namespace n ON n.oid = c.relnamespace \
             WHERE n.nspname = 'isahl' AND c.relname = 'zc_id_production_rr_storage' \
               AND a.attname = 'sk_unit-pricing' AND a.attnum > 0 AND NOT a.attisdropped)",
        )
        .fetch_one(&mut *conn)
        .await?;
        Ok(ok)
    }

    async fn balance_tx(
        &self,
        conn: &mut PgConnection,
        material: i64,
        place: PlaceRef,
        lock: Lock,
    ) -> Result<Option<Decimal>, PositionError> {
        let row_sql = if lock == Lock::Update {
            r#"SELECT r.id FROM isahl."zc_id_production_rr_storage" r
               WHERE r.ref_left = $1 AND r.ref_right IS NOT DISTINCT FROM $2
                 AND r.deleted_at IS NULL
                 AND (r.qk_period IS NULL OR EXISTS (
                        SELECT 1 FROM isahl."zc_id_segm-date" d
                        WHERE d.id = r.qk_period
                          AND (d.date_st IS NULL OR d.date_ed IS NULL
                               OR now() BETWEEN d.date_st AND d.date_ed)))
               ORDER BY r.id DESC LIMIT 1 FOR UPDATE"#
        } else {
            r#"SELECT r.id FROM isahl."zc_id_production_rr_storage" r
               WHERE r.ref_left = $1 AND r.ref_right IS NOT DISTINCT FROM $2
                 AND r.deleted_at IS NULL
                 AND (r.qk_period IS NULL OR EXISTS (
                        SELECT 1 FROM isahl."zc_id_segm-date" d
                        WHERE d.id = r.qk_period
                          AND (d.date_st IS NULL OR d.date_ed IS NULL
                               OR now() BETWEEN d.date_st AND d.date_ed)))
               ORDER BY r.id DESC LIMIT 1"#
        };
        let row_id: Option<i64> = sqlx::query_scalar(row_sql)
            .bind(material)
            .bind(place.id())
            .fetch_optional(&mut *conn)
            .await?;
        let Some(row_id) = row_id else {
            return Ok(None);
        };
        let mark: Option<Option<Decimal>> = sqlx::query_scalar(
            r#"SELECT trim_scale(s.mark)
               FROM isahl."zc_id_production_rr_storage" r
               LEFT JOIN isahl.zc_id_scale s ON s.id = r.qk_qty
               WHERE r.id = $1"#,
        )
        .bind(row_id)
        .fetch_optional(&mut *conn)
        .await?;
        Ok(mark.flatten())
    }

    /// 提交后刷新：失败/视图缺失不回滚写，统一置 stale + even-log；
    /// `Ok(true)` 只记录最近成功刷新调用时点（不声称线性一致）。
    /// 刷新开始前分配 ticket，结果按 ticket 应用，旧刷新晚到不得覆盖新刷新状态。
    async fn refresh_snapshot(&self) {
        let ticket = self.freshness.begin_refresh();
        let result =
            trigger_registry::mv_refinement::refresh_mv_inventory_autocommit(&self.pool).await;
        self.record_refresh_ticket(ticket, &RefreshReport::from_result(result))
            .await;
    }

    /// 置 stale 并留痕（写径/调度刷新共用的失败观测面）。
    async fn write_even_log(&self, reason: &str) {
        // even-log：跨进程可观测锚点（best-effort，不阻断）。
        // 坐标静态绑定（§6.12）：事件-日志 = (JE, FRE, ↓_GG)，与 seed-flow-scope-definitions 同三元组；
        // 类列由触发器从 dk_function.code 前缀派生，MUST NOT 手写 `_t_`。
        match super::dk::resolve(&self.pool, super::dk::DkEntity::EventLog).await {
            Ok((dk_scene, dk_factor, dk_function)) => {
                if let Err(e) = sqlx::query(
                    r#"INSERT INTO isahl."zc_id_even-log" (notice, code, dk_scene, dk_factor, dk_function)
                       VALUES ($1, 'INVENTORY-REFRESH-FAIL', $2, $3, $4)"#,
                )
                .bind(reason)
                .bind(dk_scene)
                .bind(dk_factor)
                .bind(dk_function)
                .execute(&self.pool)
                .await
                {
                    log::warn!("position: even-log 写入失败: {e}");
                }
            }
            Err(e) => log::warn!("position: even-log 坐标解析失败: {e}（跳过留痕）"),
        }
    }

    async fn positions_page(&self, query: &PositionQuery) -> Result<PositionView, PositionError> {
        if !self.mv_exists().await? {
            self.freshness.record(&RefreshReport::Missing);
            return self.positions_page_base(query).await;
        }
        let page = query.page.max(1);
        let page_size = query.page_size.clamp(1, 1000);
        let kind = query.filter.place_kind.map(PlaceKind::as_str);
        let filter_material = query.filter.material_id;
        let filter_place = query.filter.place_id;
        let offset = (page - 1) * page_size;

        const WHERE: &str = r#"WHERE ($1::bigint IS NULL OR m.production_id = $1)
             AND ($2::bigint IS NULL OR m.storage_id = $2)
             AND ($3::text IS NULL
                  OR ($3 = 'bin' AND EXISTS (SELECT 1 FROM isahl."zc_id_stor-plc-bin" b
                        WHERE b.id = m.storage_id AND b.deleted_at IS NULL))
                  OR ($3 = 'container' AND EXISTS (SELECT 1 FROM isahl."zc_id_stor-container" c
                        WHERE c.id = m.storage_id AND c.deleted_at IS NULL))
                  OR ($3 = 'traffic_line' AND EXISTS (SELECT 1 FROM isahl."zc_id_stor-traffic_line" t
                        WHERE t.id = m.storage_id AND t.deleted_at IS NULL)))
             AND ($4::bigint[] IS NULL OR m.production_id = ANY($4))
             AND ($5::boolean IS FALSE OR m.capacity > 0) "#;

        let count_sql = DynamicSql::build(
            "SELECT count(*) FROM isahl.mv_inventory m {}",
            &[SqlPart::Static(StaticSql::new(WHERE))],
        )
        .map_err(|e| PositionError::Model(e.to_string()))?;
        let total: i64 = sqlx::query_scalar(count_sql.sql_safe())
            .bind(filter_material)
            .bind(filter_place)
            .bind(kind)
            .bind(query.filter.material_ids.clone())
            .bind(query.filter.positive_capacity_only)
            .fetch_one(&self.pool)
            .await?;

        let order = match query.sort {
            PositionSort::QtyDesc => {
                StaticSql::new("ORDER BY m.qty DESC, m.id DESC LIMIT $6 OFFSET $7")
            }
            PositionSort::MaterialAsc => {
                StaticSql::new("ORDER BY m.production_id ASC, m.id ASC LIMIT $6 OFFSET $7")
            }
            PositionSort::UpdatedDesc => StaticSql::new(
                "ORDER BY m.updated_at DESC NULLS LAST, m.id DESC LIMIT $6 OFFSET $7",
            ),
        };
        let items_sql = DynamicSql::build(
            "{}{}{}",
            &[
                SqlPart::Static(StaticSql::new(
                    "SELECT m.id, m.production_id, m.storage_id, m.qty, m.capacity, m.unit_pricing, m.updated_at \
                     FROM isahl.mv_inventory m ",
                )),
                SqlPart::Static(StaticSql::new(WHERE)),
                SqlPart::Static(order),
            ],
        )
        .map_err(|e| PositionError::Model(e.to_string()))?;
        let rows: Vec<PositionDbRow> = sqlx::query_as(items_sql.sql_safe())
            .bind(filter_material)
            .bind(filter_place)
            .bind(kind)
            .bind(query.filter.material_ids.clone())
            .bind(query.filter.positive_capacity_only)
            .bind(page_size)
            .bind(offset)
            .fetch_all(&self.pool)
            .await?;
        let items = rows
            .into_iter()
            .map(
                |(id, material_id, place_id, qty, capacity, unit_pricing, updated_at)| {
                    PositionRow {
                        id,
                        material_id,
                        place_id,
                        qty,
                        capacity,
                        unit_pricing,
                        updated_at,
                    }
                },
            )
            .collect();
        Ok(PositionView {
            freshness: self.freshness(),
            page: Some(common::PaginatedResponse::new(
                items, total, page, page_size,
            )),
            groups: None,
        })
    }

    async fn positions_group(&self, query: &GroupQuery) -> Result<PositionView, PositionError> {
        if !self.mv_exists().await? {
            self.freshness.record(&RefreshReport::Missing);
            return self.positions_group_base(query).await;
        }
        let kind = query.place_kind.map(PlaceKind::as_str);
        let mut by_place = Vec::new();
        let mut by_material = Vec::new();

        if matches!(query.by, GroupBy::Place | GroupBy::All) {
            let rows: Vec<(Option<i64>, Decimal, Decimal, i64, i64)> = sqlx::query_as(
                r#"SELECT m.storage_id AS gid,
                          COALESCE(SUM(m.qty), 0)::numeric AS total_quantity,
                          COALESCE(SUM(m.capacity), 0)::numeric AS total_capacity,
                          COUNT(*)::bigint AS item_count,
                          COUNT(*) FILTER (WHERE m.qty <= 0)::bigint AS low_stock_count
                   FROM isahl.mv_inventory m
                   WHERE ($1::text IS NULL
                          OR ($1 = 'bin' AND EXISTS (SELECT 1 FROM isahl."zc_id_stor-plc-bin" b
                                WHERE b.id = m.storage_id AND b.deleted_at IS NULL))
                          OR ($1 = 'container' AND EXISTS (SELECT 1 FROM isahl."zc_id_stor-container" c
                                WHERE c.id = m.storage_id AND c.deleted_at IS NULL))
                          OR ($1 = 'traffic_line' AND EXISTS (SELECT 1 FROM isahl."zc_id_stor-traffic_line" t
                                WHERE t.id = m.storage_id AND t.deleted_at IS NULL)))
                     AND ($2::bigint IS NULL OR m.production_id = $2)
                     AND ($3::bigint IS NULL OR m.storage_id = $3)
                     AND ($4::bigint[] IS NULL OR m.production_id = ANY($4))
                     AND ($5::boolean IS FALSE OR m.capacity > 0)
                   GROUP BY m.storage_id
                   ORDER BY total_quantity DESC, gid ASC NULLS LAST"#,
            )
            .bind(kind)
            .bind(query.filter.material_id)
            .bind(query.filter.place_id)
            .bind(query.filter.material_ids.clone())
            .bind(query.filter.positive_capacity_only)
            .fetch_all(&self.pool)
            .await?;
            by_place = rows
                .into_iter()
                .map(
                    |(id, total_quantity, total_capacity, item_count, low_stock_count)| GroupRow {
                        id,
                        total_quantity,
                        total_capacity,
                        item_count,
                        low_stock_count,
                    },
                )
                .collect();
        }

        if matches!(query.by, GroupBy::Material | GroupBy::All) {
            let rows: Vec<(Option<i64>, Decimal, Decimal, i64, i64)> = sqlx::query_as(
                r#"SELECT m.production_id AS gid,
                          COALESCE(SUM(m.qty), 0)::numeric AS total_quantity,
                          COALESCE(SUM(m.capacity), 0)::numeric AS total_capacity,
                          COUNT(*)::bigint AS item_count,
                          COUNT(*) FILTER (WHERE m.qty <= 0)::bigint AS low_stock_count
                   FROM isahl.mv_inventory m
                   WHERE ($1::text IS NULL
                          OR ($1 = 'bin' AND EXISTS (SELECT 1 FROM isahl."zc_id_stor-plc-bin" b
                                WHERE b.id = m.storage_id AND b.deleted_at IS NULL))
                          OR ($1 = 'container' AND EXISTS (SELECT 1 FROM isahl."zc_id_stor-container" c
                                WHERE c.id = m.storage_id AND c.deleted_at IS NULL))
                          OR ($1 = 'traffic_line' AND EXISTS (SELECT 1 FROM isahl."zc_id_stor-traffic_line" t
                                WHERE t.id = m.storage_id AND t.deleted_at IS NULL)))
                     AND ($2::bigint IS NULL OR m.production_id = $2)
                     AND ($3::bigint IS NULL OR m.storage_id = $3)
                     AND ($4::bigint[] IS NULL OR m.production_id = ANY($4))
                     AND ($5::boolean IS FALSE OR m.capacity > 0)
                   GROUP BY m.production_id
                   ORDER BY total_quantity DESC, gid ASC NULLS LAST"#,
            )
            .bind(kind)
            .bind(query.filter.material_id)
            .bind(query.filter.place_id)
            .bind(query.filter.material_ids.clone())
            .bind(query.filter.positive_capacity_only)
            .fetch_all(&self.pool)
            .await?;
            by_material = rows
                .into_iter()
                .map(
                    |(id, total_quantity, total_capacity, item_count, low_stock_count)| GroupRow {
                        id,
                        total_quantity,
                        total_capacity,
                        item_count,
                        low_stock_count,
                    },
                )
                .collect();
        }

        let (total_quantity, total_capacity, low_stock_count): (Decimal, Decimal, i64) =
            sqlx::query_as(
                r#"SELECT COALESCE(SUM(m.qty), 0)::numeric AS total_quantity,
                          COALESCE(SUM(m.capacity), 0)::numeric AS total_capacity,
                          COUNT(*) FILTER (WHERE m.qty <= 0)::bigint AS low_stock_count
                   FROM isahl.mv_inventory m
                   WHERE ($1::text IS NULL
                          OR ($1 = 'bin' AND EXISTS (SELECT 1 FROM isahl."zc_id_stor-plc-bin" b
                                WHERE b.id = m.storage_id AND b.deleted_at IS NULL))
                          OR ($1 = 'container' AND EXISTS (SELECT 1 FROM isahl."zc_id_stor-container" c
                                WHERE c.id = m.storage_id AND c.deleted_at IS NULL))
                          OR ($1 = 'traffic_line' AND EXISTS (SELECT 1 FROM isahl."zc_id_stor-traffic_line" t
                                WHERE t.id = m.storage_id AND t.deleted_at IS NULL)))
                     AND ($2::bigint IS NULL OR m.production_id = $2)
                     AND ($3::bigint IS NULL OR m.storage_id = $3)
                     AND ($4::bigint[] IS NULL OR m.production_id = ANY($4))
                     AND ($5::boolean IS FALSE OR m.capacity > 0)"#,
            )
            .bind(kind)
            .bind(query.filter.material_id)
            .bind(query.filter.place_id)
            .bind(query.filter.material_ids.clone())
            .bind(query.filter.positive_capacity_only)
            .fetch_one(&self.pool)
            .await?;

        Ok(PositionView {
            freshness: self.freshness(),
            page: None,
            groups: Some(PositionGroups {
                by_place,
                by_material,
                summary: GroupSummary {
                    total_quantity,
                    total_capacity,
                    low_stock_count,
                },
            }),
        })
    }

    /// `mv_inventory` 是否存在（模型未同步/列缺失时自愈会跳过，读面须退化到基表）
    async fn mv_exists(&self) -> Result<bool, PositionError> {
        let exists: bool = sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM pg_matviews \
             WHERE schemaname = 'isahl' AND matviewname = 'mv_inventory')",
        )
        .fetch_one(&self.pool)
        .await?;
        Ok(exists)
    }

    async fn positions_page_base(
        &self,
        query: &PositionQuery,
    ) -> Result<PositionView, PositionError> {
        let page = query.page.max(1);
        let page_size = query.page_size.clamp(1, 1000);
        let kind = query.filter.place_kind.map(PlaceKind::as_str);
        let filter_material = query.filter.material_id;
        let filter_place = query.filter.place_id;
        let offset = (page - 1) * page_size;
        let has_unit_pricing = self.has_unit_pricing_column_pool().await?;

        // 与 mv_inventory 同口径：软删排除 + 当前有效期过滤；kind 走子叶存在性
        const WHERE: &str = r#"WHERE r.deleted_at IS NULL
             AND (r.qk_period IS NULL OR EXISTS (
                    SELECT 1 FROM isahl."zc_id_segm-date" d
                    WHERE d.id = r.qk_period
                      AND (d.date_st IS NULL OR d.date_ed IS NULL
                           OR now() BETWEEN d.date_st AND d.date_ed)))
             AND ($1::bigint IS NULL OR r.ref_left = $1)
             AND ($2::bigint IS NULL OR r.ref_right = $2)
             AND ($3::text IS NULL
                  OR ($3 = 'bin' AND EXISTS (SELECT 1 FROM isahl."zc_id_stor-plc-bin" b
                        WHERE b.id = r.ref_right AND b.deleted_at IS NULL))
                  OR ($3 = 'container' AND EXISTS (SELECT 1 FROM isahl."zc_id_stor-container" c
                        WHERE c.id = r.ref_right AND c.deleted_at IS NULL))
                  OR ($3 = 'traffic_line' AND EXISTS (SELECT 1 FROM isahl."zc_id_stor-traffic_line" t
                        WHERE t.id = r.ref_right AND t.deleted_at IS NULL)))
             AND ($4::bigint[] IS NULL OR r.ref_left = ANY($4))
             AND ($5::boolean IS FALSE OR COALESCE(cap.mark, 0) > 0) "#;

        let count_sql = DynamicSql::build(
            "SELECT count(*) FROM isahl.\"zc_id_production_rr_storage\" r {}",
            &[SqlPart::Static(StaticSql::new(WHERE))],
        )
        .map_err(|e| PositionError::Model(e.to_string()))?;
        let total: i64 = sqlx::query_scalar(count_sql.sql_safe())
            .bind(filter_material)
            .bind(filter_place)
            .bind(kind)
            .bind(query.filter.material_ids.clone())
            .bind(query.filter.positive_capacity_only)
            .fetch_one(&self.pool)
            .await?;

        let select = if has_unit_pricing {
            StaticSql::new(
                "SELECT r.id, r.ref_left, r.ref_right,
                        COALESCE(sm.mark, 0)::numeric AS qty,
                        COALESCE(cap.mark, 0)::numeric AS capacity,
                        r.\"sk_unit-pricing\" AS unit_pricing, r.updated_at
                 FROM isahl.\"zc_id_production_rr_storage\" r
                 LEFT JOIN isahl.zc_id_scale sm ON sm.id = r.qk_qty
                 LEFT JOIN isahl.zc_id_scale cap ON cap.id = r.qk_p_capacity ",
            )
        } else {
            StaticSql::new(
                "SELECT r.id, r.ref_left, r.ref_right,
                        COALESCE(sm.mark, 0)::numeric AS qty,
                        COALESCE(cap.mark, 0)::numeric AS capacity,
                        NULL::bigint AS unit_pricing, r.updated_at
                 FROM isahl.\"zc_id_production_rr_storage\" r
                 LEFT JOIN isahl.zc_id_scale sm ON sm.id = r.qk_qty
                 LEFT JOIN isahl.zc_id_scale cap ON cap.id = r.qk_p_capacity ",
            )
        };
        let order = match query.sort {
            PositionSort::QtyDesc => {
                StaticSql::new("ORDER BY qty DESC, r.id DESC LIMIT $6 OFFSET $7")
            }
            PositionSort::MaterialAsc => {
                StaticSql::new("ORDER BY r.ref_left ASC, r.id ASC LIMIT $6 OFFSET $7")
            }
            PositionSort::UpdatedDesc => StaticSql::new(
                "ORDER BY r.updated_at DESC NULLS LAST, r.id DESC LIMIT $6 OFFSET $7",
            ),
        };
        let items_sql = DynamicSql::build(
            "{}{}{}",
            &[
                SqlPart::Static(select),
                SqlPart::Static(StaticSql::new(WHERE)),
                SqlPart::Static(order),
            ],
        )
        .map_err(|e| PositionError::Model(e.to_string()))?;
        let rows: Vec<PositionDbRow> = sqlx::query_as(items_sql.sql_safe())
            .bind(filter_material)
            .bind(filter_place)
            .bind(kind)
            .bind(query.filter.material_ids.clone())
            .bind(query.filter.positive_capacity_only)
            .bind(page_size)
            .bind(offset)
            .fetch_all(&self.pool)
            .await?;
        let items = rows
            .into_iter()
            .map(
                |(id, material_id, place_id, qty, capacity, unit_pricing, updated_at)| {
                    PositionRow {
                        id,
                        material_id,
                        place_id,
                        qty,
                        capacity,
                        unit_pricing,
                        updated_at,
                    }
                },
            )
            .collect();
        Ok(PositionView {
            freshness: self.freshness(),
            page: Some(common::PaginatedResponse::new(
                items, total, page, page_size,
            )),
            groups: None,
        })
    }

    async fn positions_group_base(
        &self,
        query: &GroupQuery,
    ) -> Result<PositionView, PositionError> {
        let kind = query.place_kind.map(PlaceKind::as_str);
        let mut by_place = Vec::new();
        let mut by_material = Vec::new();

        const PERIOD: &str = r#"r.deleted_at IS NULL
             AND (r.qk_period IS NULL OR EXISTS (
                    SELECT 1 FROM isahl."zc_id_segm-date" d
                    WHERE d.id = r.qk_period
                      AND (d.date_st IS NULL OR d.date_ed IS NULL
                           OR now() BETWEEN d.date_st AND d.date_ed)))"#;

        if matches!(query.by, GroupBy::Place | GroupBy::All) {
            let sql = DynamicSql::build(
                r#"SELECT r.ref_right AS gid,
                          COALESCE(SUM(COALESCE(sm.mark, 0)), 0)::numeric AS total_quantity,
                          COALESCE(SUM(COALESCE(cap.mark, 0)), 0)::numeric AS total_capacity,
                          COUNT(*)::bigint AS item_count,
                          COUNT(*) FILTER (WHERE COALESCE(sm.mark, 0) <= 0)::bigint AS low_stock_count
                   FROM isahl."zc_id_production_rr_storage" r
                   LEFT JOIN isahl.zc_id_scale sm ON sm.id = r.qk_qty
                   LEFT JOIN isahl.zc_id_scale cap ON cap.id = r.qk_p_capacity
                   WHERE {} AND ($1::text IS NULL
                          OR ($1 = 'bin' AND EXISTS (SELECT 1 FROM isahl."zc_id_stor-plc-bin" b
                                WHERE b.id = r.ref_right AND b.deleted_at IS NULL))
                          OR ($1 = 'container' AND EXISTS (SELECT 1 FROM isahl."zc_id_stor-container" c
                                WHERE c.id = r.ref_right AND c.deleted_at IS NULL))
                          OR ($1 = 'traffic_line' AND EXISTS (SELECT 1 FROM isahl."zc_id_stor-traffic_line" t
                                WHERE t.id = r.ref_right AND t.deleted_at IS NULL)))
                     AND ($2::bigint IS NULL OR r.ref_left = $2)
                     AND ($3::bigint IS NULL OR r.ref_right = $3)
                     AND ($4::bigint[] IS NULL OR r.ref_left = ANY($4))
                     AND ($5::boolean IS FALSE OR COALESCE(cap.mark, 0) > 0)
                   GROUP BY r.ref_right
                   ORDER BY total_quantity DESC, gid ASC NULLS LAST"#,
                &[SqlPart::Static(StaticSql::new(PERIOD))],
            )
            .map_err(|e| PositionError::Model(e.to_string()))?;
            let rows: Vec<(Option<i64>, Decimal, Decimal, i64, i64)> =
                sqlx::query_as(sql.sql_safe())
                    .bind(kind)
                    .bind(query.filter.material_id)
                    .bind(query.filter.place_id)
                    .bind(query.filter.material_ids.clone())
                    .bind(query.filter.positive_capacity_only)
                    .fetch_all(&self.pool)
                    .await?;
            by_place = rows
                .into_iter()
                .map(
                    |(id, total_quantity, total_capacity, item_count, low_stock_count)| GroupRow {
                        id,
                        total_quantity,
                        total_capacity,
                        item_count,
                        low_stock_count,
                    },
                )
                .collect();
        }

        if matches!(query.by, GroupBy::Material | GroupBy::All) {
            let sql = DynamicSql::build(
                r#"SELECT r.ref_left AS gid,
                          COALESCE(SUM(COALESCE(sm.mark, 0)), 0)::numeric AS total_quantity,
                          COALESCE(SUM(COALESCE(cap.mark, 0)), 0)::numeric AS total_capacity,
                          COUNT(*)::bigint AS item_count,
                          COUNT(*) FILTER (WHERE COALESCE(sm.mark, 0) <= 0)::bigint AS low_stock_count
                   FROM isahl."zc_id_production_rr_storage" r
                   LEFT JOIN isahl.zc_id_scale sm ON sm.id = r.qk_qty
                   LEFT JOIN isahl.zc_id_scale cap ON cap.id = r.qk_p_capacity
                   WHERE {}
                     AND ($1::text IS NULL
                          OR ($1 = 'bin' AND EXISTS (SELECT 1 FROM isahl."zc_id_stor-plc-bin" b
                                WHERE b.id = r.ref_right AND b.deleted_at IS NULL))
                          OR ($1 = 'container' AND EXISTS (SELECT 1 FROM isahl."zc_id_stor-container" c
                                WHERE c.id = r.ref_right AND c.deleted_at IS NULL))
                          OR ($1 = 'traffic_line' AND EXISTS (SELECT 1 FROM isahl."zc_id_stor-traffic_line" t
                                WHERE t.id = r.ref_right AND t.deleted_at IS NULL)))
                     AND ($2::bigint IS NULL OR r.ref_left = $2)
                     AND ($3::bigint IS NULL OR r.ref_right = $3)
                     AND ($4::bigint[] IS NULL OR r.ref_left = ANY($4))
                     AND ($5::boolean IS FALSE OR COALESCE(cap.mark, 0) > 0)
                   GROUP BY r.ref_left
                   ORDER BY total_quantity DESC, gid ASC NULLS LAST"#,
                &[SqlPart::Static(StaticSql::new(PERIOD))],
            )
            .map_err(|e| PositionError::Model(e.to_string()))?;
            let rows: Vec<(Option<i64>, Decimal, Decimal, i64, i64)> =
                sqlx::query_as(sql.sql_safe())
                    .bind(kind)
                    .bind(query.filter.material_id)
                    .bind(query.filter.place_id)
                    .bind(query.filter.material_ids.clone())
                    .bind(query.filter.positive_capacity_only)
                    .fetch_all(&self.pool)
                    .await?;
            by_material = rows
                .into_iter()
                .map(
                    |(id, total_quantity, total_capacity, item_count, low_stock_count)| GroupRow {
                        id,
                        total_quantity,
                        total_capacity,
                        item_count,
                        low_stock_count,
                    },
                )
                .collect();
        }

        let sql = DynamicSql::build(
            r#"SELECT COALESCE(SUM(COALESCE(sm.mark, 0)), 0)::numeric AS total_quantity,
                      COALESCE(SUM(COALESCE(cap.mark, 0)), 0)::numeric AS total_capacity,
                      COUNT(*) FILTER (WHERE COALESCE(sm.mark, 0) <= 0)::bigint AS low_stock_count
               FROM isahl."zc_id_production_rr_storage" r
               LEFT JOIN isahl.zc_id_scale sm ON sm.id = r.qk_qty
               LEFT JOIN isahl.zc_id_scale cap ON cap.id = r.qk_p_capacity
               WHERE {}
                 AND ($1::text IS NULL
                      OR ($1 = 'bin' AND EXISTS (SELECT 1 FROM isahl."zc_id_stor-plc-bin" b
                            WHERE b.id = r.ref_right AND b.deleted_at IS NULL))
                      OR ($1 = 'container' AND EXISTS (SELECT 1 FROM isahl."zc_id_stor-container" c
                            WHERE c.id = r.ref_right AND c.deleted_at IS NULL))
                      OR ($1 = 'traffic_line' AND EXISTS (SELECT 1 FROM isahl."zc_id_stor-traffic_line" t
                            WHERE t.id = r.ref_right AND t.deleted_at IS NULL)))
                 AND ($2::bigint IS NULL OR r.ref_left = $2)
                 AND ($3::bigint IS NULL OR r.ref_right = $3)
                 AND ($4::bigint[] IS NULL OR r.ref_left = ANY($4))
                 AND ($5::boolean IS FALSE OR COALESCE(cap.mark, 0) > 0)"#,
            &[SqlPart::Static(StaticSql::new(PERIOD))],
        )
        .map_err(|e| PositionError::Model(e.to_string()))?;
        let (total_quantity, total_capacity, low_stock_count): (Decimal, Decimal, i64) =
            sqlx::query_as(sql.sql_safe())
                .bind(kind)
                .bind(query.filter.material_id)
                .bind(query.filter.place_id)
                .bind(query.filter.material_ids.clone())
                .bind(query.filter.positive_capacity_only)
                .fetch_one(&self.pool)
                .await?;

        Ok(PositionView {
            freshness: self.freshness(),
            page: None,
            groups: Some(PositionGroups {
                by_place,
                by_material,
                summary: GroupSummary {
                    total_quantity,
                    total_capacity,
                    low_stock_count,
                },
            }),
        })
    }

    async fn has_unit_pricing_column_pool(&self) -> Result<bool, PositionError> {
        let mut conn = self.pool.acquire().await?;
        self.has_unit_pricing_column(&mut conn).await
    }

    /// 手动刷新（调度/启动自愈面复用；失败只记 stale，不返回 Err）
    pub async fn refresh(&self) {
        self.refresh_snapshot().await;
    }
}

#[async_trait::async_trait]
impl PositionStore for PgPositionStore {
    async fn apply(
        &self,
        deltas: &[StockDelta],
        actor: i64,
    ) -> Result<PositionApplied, PositionError> {
        self.apply_core(deltas, None, None, actor).await
    }

    async fn apply_for_voucher(
        &self,
        deltas: &[StockDelta],
        leaf: VoucherLeaf,
        write_voucher: Box<dyn VoucherWriteOnce>,
        actor: i64,
    ) -> Result<PositionApplied, PositionError> {
        self.apply_core(deltas, Some(write_voucher), Some(leaf), actor)
            .await
    }

    async fn balance(
        &self,
        material: i64,
        place: PlaceRef,
        lock: Lock,
    ) -> Result<Option<Decimal>, PositionError> {
        let mut conn = self.pool.acquire().await?;
        self.balance_tx(&mut conn, material, place, lock).await
    }

    async fn positions(&self, read: &PositionRead) -> Result<PositionView, PositionError> {
        match read {
            PositionRead::Page(query) => self.positions_page(query).await,
            PositionRead::Group(query) => self.positions_group(query).await,
        }
    }
}

impl PositionFilter {
    pub fn material(mut self, material_id: i64) -> Self {
        self.material_id = Some(material_id);
        self
    }

    pub fn place(mut self, place_id: i64) -> Self {
        self.place_id = Some(place_id);
        self
    }

    pub fn place_kind(mut self, kind: PlaceKind) -> Self {
        self.place_kind = Some(kind);
        self
    }

    /// 货 id 集过滤（ns 壳先按业务域解析货 id 集，如「某业务表未删除行」）
    pub fn materials(mut self, ids: Vec<i64>) -> Self {
        self.material_ids = Some(ids);
        self
    }

    /// 仅容量行（`capacity > 0`）
    pub fn only_positive_capacity(mut self) -> Self {
        self.positive_capacity_only = true;
        self
    }
}
