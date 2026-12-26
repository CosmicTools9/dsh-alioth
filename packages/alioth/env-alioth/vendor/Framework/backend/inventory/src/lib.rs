//! # inventory — 通用库存统计服务
//!
//! 语义（用户裁定）：**库存 = 货（material）在储元（place）中的时空切片数量统计**——
//! 「货」「储元」语义同构通用，与具体 namespace 业务解耦：
//!
//! - **货**：被统计的实体（物料/产品/资产……），由 namespace 壳注入 refs 解析。
//! - **储元**：空间切片（库位/容器/仓位……），由 namespace 壳注入 refs 解析。
//! - **时空切片**：物化视图 `isahl.mv_inventory` 的 REFRESH 时点快照（时间维）
//!   × 储元（`fk_place` 空间维）——净数量 = 入库明细 SUM − 出库明细 SUM。
//!
//! ## 分层
//!
//! - 本 crate：通用查询抽象（mv_inventory 分页/过滤/排序 + 时空切片语义）与
//!   **position module**（`position` 子模块：货×位置的唯一读写接口——`apply`/`apply_for_voucher`/
//!   `balance`/`positions`；写径复用 `trigger-registry::stock_materialization`，读面携带 `freshness`）。
//!   响应/分页复用 `common::data::{ApiResponse, ListQuery, PaginatedResponse}`。
//! - namespace 壳（`Pre-Proc/{ns}/Sources/Services/inventory-*/backend`）：
//!   注册 `/service/{id}` 路由前缀 + 注入**货/储元名称解析**（`NameResolver` trait——
//!   目标表因 ns 而异，Alioth 的物料表 ≠ WZ 的物料表）。
//! - 前端 API 适配层：各 namespace 模块 `frontend/src/api/` 自持。
//!
//! ## 库存语义（平台单源，2026-11-22 用户裁定）
//!
//! - **库存事实 = 凭证 + 盘点（实现·实例 `↓_`）**：可核对的时空切片数量，只由库存写径产生。
//! - **预占 = 设计·实例（`↑_`）**：对可用库存的意图/计划，不改变库存事实；可用量 = 事实 − 活跃预占。
//! - **冻结 = 实现态锁定状态**：不是预占；冻结/释放只翻锁定状态桥，不写库存事实。
//! - namespace 壳只注入货/储元名称解析与物理载体；MUST NOT 重定义上述两类语义。

pub mod expiry;
pub mod models;
pub mod movement;
pub mod position;
pub mod reservation;
pub mod routes;
pub mod service;

pub use expiry::{ExpiryPolicyRequest, ExpiryPolicyRow, ExpiryScanResult};
pub use models::{InventoryBalanceSummary, RefKind, RefNames};
pub use movement::{
    InventoryApplied, LotBalanceRow, LotFilterQuery, LotInput, LotQuery, MoveRequest,
    MovementRequest,
};
pub use position::{
    Freshness, GroupBy, GroupQuery, GroupRow, GroupSummary, Lock, PlaceKind, PlaceRef,
    PositionApplied, PositionError, PositionFilter, PositionGroups, PositionQuery, PositionRead,
    PositionRow, PositionSort, PositionStore, PositionView, StockDelta, VoucherLeaf,
    VoucherOutcome, VoucherRef, VoucherWriteOnce,
};
pub use reservation::{
    parse_place, place_kind_str, ConsumeRequest, ReservationRequest, ReservationRow,
    INVENTORY_FACT_DK_FUNCTION, RESERVATION_DK_FUNCTION,
};
pub use routes::configure_routes;
