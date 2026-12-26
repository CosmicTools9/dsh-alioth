//! 本体坐标静态绑定（BACKEND_FRAMEWORK §7.3.3 / ALIOTH_ONTOLOGY_SPEC §6.12）
//!
//! 写径实体 → 固定三元组 code；运行时经公共 crate `ontology_binding` 解析 code→ZUID。
//! 禁止前端传值 / 运行时推导 / 硬编码 ZUID。同表不同 dk ⇒ 拆 API。
//!
//! 三元组来源（语义校准只改本文件 coords 分支）：
//! - 事件-日志 `zc_id_even-log`：JE/FRE/↓_GG —— 与 `seed-flow-scope-definitions.sql` 声明一致
//! - 产品/物料 `zc_id_production`：GC/FJA/↓_GG —— 交易对象·实现实例（同 FreightProduct 族绑定）
//! - 储位-桶 `zc_id_stor-plc-bin`：JC/GID/↓_GG —— 交易媒介·实现实例（同 whs 凭证所在系统管理面）
//! - 库存凭证 `zc_id_stat-whs-voucher`：JC/GID/↓_LA —— 与 approval `context_meta` 表级声明一致

use ontology_binding::{Coords, DkBinding};

/// 坐标解析结果（维度行缺失时对应列为 NULL；列可空的写法面合法）
pub type CoordIds = (Option<i64>, Option<i64>, Option<i64>);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DkEntity {
    EventLog,
    Production,
    StoragePlace,
    WhsVoucher,
}

impl DkBinding for DkEntity {
    fn coords(&self) -> Coords {
        match self {
            DkEntity::EventLog => ("JE", "FRE", "↓_GG"),
            DkEntity::Production => ("GC", "FJA", "↓_GG"),
            DkEntity::StoragePlace => ("JC", "GID", "↓_GG"),
            DkEntity::WhsVoucher => ("JC", "GID", "↓_LA"),
        }
    }
}

/// pool 版解析（写入路径：先解析后执行，避免与执行借用相撞）
pub async fn resolve(pool: &sqlx::PgPool, entity: DkEntity) -> Result<CoordIds, sqlx::Error> {
    ontology_binding::resolve(pool, entity.coords()).await
}

/// 事务连接版解析（同一事务内写入者）
pub async fn resolve_conn(
    conn: &mut sqlx::PgConnection,
    entity: DkEntity,
) -> Result<CoordIds, sqlx::Error> {
    ontology_binding::resolve_conn(conn, entity.coords()).await
}
