//! 刻度（`zc_id_scale`）合成单源——无单位数量的**新建**。
//!
//! 模型：`qk_*` 是值空间指针（`DTO_DESIGN_SPEC §2.1`），`qk_qty` MUST 恒指向 `zc_id_scale` 行。
//!
//! **共享语义 = 声明驱动**（`isahl_meta.meta_fields.data_type`，经 `crud::relation_index` 编译期固化）：
//! - **o2o**：目标行**独占** —— 每个引用行 MUST 有自己的刻度行，**MUST NOT** 复用同值既有行；
//! - **m2o**：目标行可共享（值对象复用）—— 该路径由调用方另行实现 find-or-create；
//! - `bigint`（未声明基数）：按保守口径处理 —— **独占**（不接受隐式共享）。
//!
//! 现状（2026-10-28 订正）：`zc_id_bom-{output,input}_rr_item.qty`、`zc_id_deta-counting.quantity`
//! 均声明 **o2o**；`zc_id_stat-whs-voucher.qk_*` 声明 `bigint`（未声明）⇒ 本函数供这些独占场景
//! 新建刻度行。曾按「同值 ⇒ 同 id」建表级唯一索引/合并重复行，与 o2o 相抵，已撤除
//! （`scripts/db/migrations/2026-10-28-drop-scale-unique-indexes.sql`）。

use common::error::AliothError;
use rust_decimal::Decimal;
use sqlx::PgPool;

const DIMENSIONLESS_SCALE_SQL_INSERT: &str = r#"INSERT INTO isahl."zc_id_scal-common"
     (code, notice, mark, sk_unit, created_by_id, updated_by_id)
     VALUES ($1, $2, $3::numeric, NULL, $4, $4) RETURNING id"#;

/// 新建一条无量纲刻度行（`zc_id_scal-common`，`sk_unit` NULL）并返回其 id。
///
/// - **不查重**：o2o/未声明基数的调用方要求每个引用行独占一行（同值也必须新建）；
/// - `user_id` 写审计列（`created_by_id`/`updated_by_id`）。
pub async fn create_dimensionless_scale_id(
    pool: &PgPool,
    mark: Decimal,
    user_id: Option<i64>,
) -> Result<i64, AliothError> {
    let code = format!("sca-{mark}-dimensionless");
    let notice = mark.to_string();
    let id: i64 = sqlx::query_scalar(DIMENSIONLESS_SCALE_SQL_INSERT)
        .bind(&code)
        .bind(&notice)
        .bind(mark)
        .bind(user_id)
        .fetch_one(pool)
        .await
        .map_err(AliothError::from)?;
    Ok(id)
}
