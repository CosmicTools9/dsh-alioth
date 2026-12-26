//! # position — 库存位置（读与写同一 interface）
//!
//! 语义：**位置 = 货（material）在储元/库位（place）中的当前结存**。
//! 本 module 是位置概念的**唯一**接口：写径 `apply` / `apply_for_voucher`，
//! 读径 `positions`（快照分页/分组 + freshness）与 `balance`（exact 单点读）。
//!
//! ## 与既有设施的关系
//!
//! - 物化内核仍归 `trigger-registry::stock_materialization`（D-018）；
//!   本 module 只编排其原语并补齐**多期有效期**、**计价单位**、**凭证尾余额**、**刷新与新鲜度**。
//! - `mv_inventory` 是快照读面；`freshness{at,stale}` 说明快照新旧。
//! - 凭证 `code` 幂等、单据形状与补货公式 **不属于** 本 module（见 design §Invariants）。
//!
//! ## 不变量
//!
//! - 写事务由本 module 独占；`apply_for_voucher` 的凭证写入者为 `VoucherWriteOnce` 实现，
//!   在**同一事务**内执行，返回 `Existing` 时本 module 不物化任何结存。
//! - `PlaceRef` 的 kind 由调用方显式给出；id 不在对应子叶 ⇒ fail-closed。
//! - 单位置凭证才回填尾余额；跨位置（移库/上架）显式跳过。
//! - 刷新失败不回滚已提交写；`stale` + `zc_id_even-log` + telemetry 留痕。

pub mod dk;
pub mod memory;
pub mod pg;

pub use memory::InMemoryPosition;
pub use pg::{PgPositionStore, PositionFreshness, RefreshReport};

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};

use common::PaginatedResponse;

/// 位置 kind（读面过滤用）
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PlaceKind {
    Container,
    Bin,
    /// 线路储元（`zc_id_stor-traffic_line`；WZ 运力读面）
    TrafficLine,
}

impl PlaceKind {
    /// 对应储元子叶表（模型层字面量，非 ns 表名）
    pub fn leaf_table(self) -> &'static str {
        match self {
            PlaceKind::Container => "zc_id_stor-container",
            PlaceKind::Bin => "zc_id_stor-plc-bin",
            PlaceKind::TrafficLine => "zc_id_stor-traffic_line",
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            PlaceKind::Container => "container",
            PlaceKind::Bin => "bin",
            PlaceKind::TrafficLine => "traffic_line",
        }
    }
}

/// 位置引用：调用方显式给 kind；`Unassigned` = `ref_right IS NULL` 的未分配桶
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(tag = "kind", content = "id", rename_all = "snake_case")]
pub enum PlaceRef {
    Container(i64),
    Bin(i64),
    Unassigned,
}

impl PlaceRef {
    pub fn kind(&self) -> Option<PlaceKind> {
        match self {
            PlaceRef::Container(_) => Some(PlaceKind::Container),
            PlaceRef::Bin(_) => Some(PlaceKind::Bin),
            PlaceRef::Unassigned => None,
        }
    }

    pub fn id(&self) -> Option<i64> {
        match self {
            PlaceRef::Container(id) | PlaceRef::Bin(id) => Some(*id),
            PlaceRef::Unassigned => None,
        }
    }

    pub fn is_unassigned(&self) -> bool {
        matches!(self, PlaceRef::Unassigned)
    }
}

/// 一条位置增量（带符号）
#[derive(Debug, Clone)]
pub struct StockDelta {
    /// 货（`ref_left`）
    pub material: i64,
    /// 位置（`ref_right`）
    pub place: PlaceRef,
    /// 带符号数量（qty 维；本变更不做 Dim 开关）
    pub qty: Decimal,
    /// 计价单位引用 `sk_unit-pricing`（None ⇒ 不覆盖既有值）
    pub unit_pricing: Option<i64>,
    /// 负增量的事务内充足性校验
    pub require_sufficient: bool,
}

impl StockDelta {
    pub fn new(material: i64, place: PlaceRef, qty: Decimal) -> Self {
        Self {
            material,
            place,
            qty,
            unit_pricing: None,
            require_sufficient: false,
        }
    }

    pub fn with_unit_pricing(mut self, unit_pricing: Option<i64>) -> Self {
        self.unit_pricing = unit_pricing;
        self
    }

    pub fn require_sufficient(mut self, require: bool) -> Self {
        self.require_sufficient = require;
        self
    }
}

/// 凭证叶（写径只暴露族内已知叶）
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VoucherLeaf {
    Whs,
    Sto,
    Com,
    Tsp,
    Slf,
}

impl VoucherLeaf {
    pub fn table(self) -> &'static str {
        match self {
            VoucherLeaf::Whs => "zc_id_stat-whs-voucher",
            VoucherLeaf::Sto => "zc_id_stat-sto-voucher",
            VoucherLeaf::Com => "zc_id_stat-com-voucher",
            VoucherLeaf::Tsp => "zc_id_stat-tsp-voucher",
            VoucherLeaf::Slf => "zc_id_stat-slf-voucher",
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            VoucherLeaf::Whs => "whs",
            VoucherLeaf::Sto => "sto",
            VoucherLeaf::Com => "com",
            VoucherLeaf::Tsp => "tsp",
            VoucherLeaf::Slf => "slf",
        }
    }
}

/// 已落库凭证引用
#[derive(Debug, Clone, Copy)]
pub struct VoucherRef {
    pub leaf: VoucherLeaf,
    pub id: i64,
}

/// 凭证写入结果（`Existing` = `code` 幂等命中，本 module 零物化）
#[derive(Debug, Clone, Copy)]
pub enum VoucherOutcome {
    Posted(VoucherRef),
    Existing(VoucherRef),
}

/// 凭证写入者：调用方拥有单据形状与 `code` 幂等，本 module 提供事务内连接
#[async_trait]
pub trait VoucherWriteOnce: Send {
    async fn write(
        self: Box<Self>,
        conn: &mut sqlx::PgConnection,
    ) -> Result<VoucherOutcome, PositionError>;
}

/// 读锁语义
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Lock {
    Shared,
    Update,
}

/// 快照新鲜度（只声明最近刷新调用状态；按 store 实例/共享句柄与 namespace 隔离）
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Freshness {
    pub at: Option<DateTime<Utc>>,
    pub stale: bool,
}

/// 位置行（分页读面）
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PositionRow {
    #[serde(with = "common::serde_zuid")]
    pub id: i64,
    #[serde(with = "common::serde_zuid")]
    pub material_id: i64,
    #[serde(with = "common::serde_zuid::opt")]
    pub place_id: Option<i64>,
    pub qty: Decimal,
    pub capacity: Decimal,
    pub unit_pricing: Option<i64>,
    pub updated_at: Option<DateTime<Utc>>,
}

/// 分页过滤
#[derive(Debug, Clone, Default)]
pub struct PositionFilter {
    pub material_id: Option<i64>,
    pub place_id: Option<i64>,
    pub place_kind: Option<PlaceKind>,
    /// 货 id 集过滤（`production_id = ANY(...)`；由 ns 壳先按业务域解析货 id 集，
    /// 例如「某业务表未删除行」——平台 crate 不携带 ns 表名。None = 不过滤）
    pub material_ids: Option<Vec<i64>>,
    /// 仅容量行（`capacity > 0`；默认 false = 不过滤，行为与历史一致）
    pub positive_capacity_only: bool,
}

/// 分页排序（闭集）
#[derive(Debug, Clone, Copy, Default)]
pub enum PositionSort {
    #[default]
    QtyDesc,
    MaterialAsc,
    UpdatedDesc,
}

/// 分页读请求
#[derive(Debug, Clone)]
pub struct PositionQuery {
    pub filter: PositionFilter,
    pub page: i64,
    pub page_size: i64,
    pub sort: PositionSort,
}

impl PositionQuery {
    pub fn new(filter: PositionFilter) -> Self {
        Self {
            filter,
            page: 1,
            page_size: 20,
            sort: PositionSort::QtyDesc,
        }
    }

    pub fn page(mut self, page: i64, page_size: i64) -> Self {
        self.page = page.max(1);
        self.page_size = page_size.clamp(1, 1000);
        self
    }

    pub fn sort(mut self, sort: PositionSort) -> Self {
        self.sort = sort;
        self
    }
}

/// 分组维度
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GroupBy {
    Place,
    Material,
    All,
}

/// 分组读请求
#[derive(Debug, Clone)]
pub struct GroupQuery {
    pub by: GroupBy,
    /// 仅 `by = Place` 时生效（补货候选只要 bin 行）
    pub place_kind: Option<PlaceKind>,
    /// 货/储元/容量过滤（与分页共用 `PositionFilter`；默认全放行 = 历史行为）
    pub filter: PositionFilter,
}

impl GroupQuery {
    pub fn new(by: GroupBy) -> Self {
        Self {
            by,
            place_kind: None,
            filter: PositionFilter::default(),
        }
    }

    pub fn place_kind(mut self, kind: PlaceKind) -> Self {
        self.place_kind = Some(kind);
        self
    }

    /// 追加货/储元/容量过滤（货 id 集、单货、单储元、capacity>0）
    pub fn filter(mut self, filter: PositionFilter) -> Self {
        self.filter = filter;
        self
    }
}

/// 分组行
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GroupRow {
    #[serde(with = "common::serde_zuid::opt")]
    pub id: Option<i64>,
    pub total_quantity: Decimal,
    /// 容量合计（`SUM(capacity)`；与 `total_quantity = SUM(qty)` 并列，
    /// 运力/容量池口径需要二者相减得 used）
    pub total_capacity: Decimal,
    pub item_count: i64,
    pub low_stock_count: i64,
}

/// 全表汇总
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GroupSummary {
    pub total_quantity: Decimal,
    /// 容量合计（`SUM(capacity)`）
    pub total_capacity: Decimal,
    pub low_stock_count: i64,
}

/// 分组读结果
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PositionGroups {
    pub by_place: Vec<GroupRow>,
    pub by_material: Vec<GroupRow>,
    pub summary: GroupSummary,
}

/// 读请求：分页 or 分组
#[derive(Debug, Clone)]
pub enum PositionRead {
    Page(PositionQuery),
    Group(GroupQuery),
}

/// 读结果（分页与分组互斥；均带 freshness）
#[derive(Debug, Clone, Serialize)]
pub struct PositionView {
    pub freshness: Freshness,
    pub page: Option<PaginatedResponse<PositionRow>>,
    pub groups: Option<PositionGroups>,
}

/// 写结果（balances 与 deltas 一一对应，= 该位置写后结存）
#[derive(Debug, Clone)]
pub struct PositionApplied {
    pub voucher: Option<VoucherRef>,
    pub balances: Vec<Decimal>,
    pub created: bool,
}

/// 位置 module 错误
#[derive(Debug)]
pub enum PositionError {
    Db(sqlx::Error),
    Model(String),
    PlaceKindMismatch {
        place: PlaceRef,
    },
    InsufficientBalance {
        available: Decimal,
        requested: Decimal,
    },
    ModelSyncPending(String),
}

impl std::fmt::Display for PositionError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            PositionError::Db(e) => write!(f, "position db: {e}"),
            PositionError::Model(e) => write!(f, "position model: {e}"),
            PositionError::PlaceKindMismatch { place } => {
                write!(f, "位置 id 不属于声明 kind: {place:?}")
            }
            PositionError::InsufficientBalance {
                available,
                requested,
            } => write!(f, "结存不足：可用 {available}，请求 {requested}"),
            PositionError::ModelSyncPending(e) => write!(f, "MODEL_SYNC_PENDING: {e}"),
        }
    }
}

impl std::error::Error for PositionError {}

impl From<sqlx::Error> for PositionError {
    fn from(e: sqlx::Error) -> Self {
        PositionError::Db(e)
    }
}

impl From<String> for PositionError {
    fn from(e: String) -> Self {
        PositionError::Model(e)
    }
}

/// 凭证写入者内部可能先命中 `common::AliothError`（如刻度写入校验）；
/// 统一收敛为 model 错误，由外层 `From<PositionError> for AliothError` 再映射。
impl From<common::AliothError> for PositionError {
    fn from(e: common::AliothError) -> Self {
        PositionError::Model(e.to_string())
    }
}

impl From<PositionError> for common::AliothError {
    fn from(e: PositionError) -> Self {
        match e {
            PositionError::Db(err) => common::AliothError::from(err),
            PositionError::Model(msg) => common::AliothError::Internal(msg),
            PositionError::PlaceKindMismatch { .. }
            | PositionError::InsufficientBalance { .. }
            | PositionError::ModelSyncPending(_) => common::AliothError::BadRequest(e.to_string()),
        }
    }
}

/// 位置读写接口（2 adapter：`PgPositionStore` / `InMemoryPosition`）
#[async_trait]
pub trait PositionStore: Send + Sync {
    /// 无凭证的位置增量（可批量；跨位置过账走这里）
    async fn apply(
        &self,
        deltas: &[StockDelta],
        actor: i64,
    ) -> Result<PositionApplied, PositionError>;

    /// 凭证闭环：凭证写入者先落凭证行（同事务），本 module 再物化增量与尾余额
    async fn apply_for_voucher(
        &self,
        deltas: &[StockDelta],
        leaf: VoucherLeaf,
        write_voucher: Box<dyn VoucherWriteOnce>,
        actor: i64,
    ) -> Result<PositionApplied, PositionError>;

    /// exact 单点结存（关系叶；`Lock::Update` ⇒ `FOR UPDATE`）
    async fn balance(
        &self,
        material: i64,
        place: PlaceRef,
        lock: Lock,
    ) -> Result<Option<Decimal>, PositionError>;

    /// 快照分页/分组 + freshness
    async fn positions(&self, read: &PositionRead) -> Result<PositionView, PositionError>;
}

/// `common::AliothError::Internal` 是否存在（编译期对齐用；若上游改名此处随之失败）
#[allow(dead_code)]
fn _assert_internal_variant(e: common::AliothError) -> common::AliothError {
    match e {
        common::AliothError::Internal(_) => e,
        other => other,
    }
}
