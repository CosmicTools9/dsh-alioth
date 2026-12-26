//! 回归：库存标量物化对「悬空 qk_*」与父表直插标量的兼容。
//!
//! 2026-12-20 `.250` 实测：关系行 qk_qty 指向不存在的标量 id 时，
//! `apply_stock_delta_dim_tx_opt` 对叶表 UPDATE 0 行且不报错，结存静默不变；
//! 本测试验证：
//! 1. 悬空标量在首次过账时被重建并回填关系行；
//! 2. `add_delta` / `mark` 经父表 `zc_id_scale` 生效（PG 继承覆盖子叶行）；
//! 3. 反向冲销回到 0。

use common::testing::connect_test_db;
use trigger_registry::stock_materialization::{
    apply_stock_delta_dim_tx_opt, stock_mark_dim_tx_opt, StockDim,
};

#[tokio::test]
#[ignore = "需 DATABASE_URL / TEST_DATABASE_URL 指向 *_test 库"]
async fn dangling_scalar_is_rebound_and_reversable() {
    let pool = connect_test_db().await;

    // 表存在性前置：平台测试库可能未同步库存载体（保留降级跳过，与 mv 自愈测试一致）。
    let table_exists: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM information_schema.tables \
         WHERE table_schema = 'isahl' AND table_name = 'zc_id_prod-payload_rr_stor-container')",
    )
    .fetch_one(&pool)
    .await
    .expect("载体表探测");
    if !table_exists {
        eprintln!("skipped: 测试库缺库存关系载体表");
        return;
    }

    let tag = format!("SCAL-FB-{}", std::process::id());
    let prod = 991_001_i64;
    let storage = 991_002_i64;

    // 前置清场：避免上一轮失败残留。
    sqlx::query(r#"DELETE FROM isahl."zc_id_prod-payload_rr_stor-container" WHERE ref_left = $1"#)
        .bind(prod)
        .execute(&pool)
        .await
        .expect("前置清场关系行");

    // 构造悬空 qk_qty：id 由表码生成但故意不插入 zc_id_scale。
    let dangling_scalar: i64 = sqlx::query_scalar("SELECT isahl.gen_next_uid(554)")
        .fetch_one(&pool)
        .await
        .expect("生成悬空标量 id");

    let rel_id: i64 = sqlx::query_scalar(
        r#"INSERT INTO isahl."zc_id_prod-payload_rr_stor-container"
           (id, code, notice, ref_left, ref_right, qk_qty, created_by_id)
           VALUES (isahl.gen_next_uid(498), $1, 'SCAL-FB', $2, $3, $4, 1)
           RETURNING id"#,
    )
    .bind(&tag)
    .bind(prod)
    .bind(storage)
    .bind(dangling_scalar)
    .fetch_one(&pool)
    .await
    .expect("插入悬空标量关系行");

    let mut tx = pool.begin().await.expect("begin tx");

    apply_stock_delta_dim_tx_opt(&mut tx, prod, Some(storage), StockDim::Qty, 2.0)
        .await
        .expect("悬空标量首次过账应重建标量而不是静默 no-op");

    let mark = stock_mark_dim_tx_opt(&mut tx, prod, Some(storage), StockDim::Qty)
        .await
        .expect("mark read");
    assert_eq!(mark, 2.0, "过账后物化 mark = 2");

    let rebound: i64 = sqlx::query_scalar(
        r#"SELECT qk_qty FROM isahl."zc_id_prod-payload_rr_stor-container" WHERE id = $1"#,
    )
    .bind(rel_id)
    .fetch_one(&mut *tx)
    .await
    .expect("读回绑定的标量 id");
    assert_ne!(
        rebound, dangling_scalar,
        "悬空标量应被新标量替换并回填关系行"
    );

    let rebound_mark: Option<rust_decimal::Decimal> =
        sqlx::query_scalar(r#"SELECT mark FROM isahl."zc_id_scale" WHERE id = $1"#)
            .bind(rebound)
            .fetch_optional(&mut *tx)
            .await
            .expect("新标量应存在于父表 zc_id_scale");
    assert_eq!(
        rebound_mark,
        Some(rust_decimal::Decimal::from(2)),
        "父表可读到新标量 mark=2"
    );

    // 冲销：反向增量回到 0。
    apply_stock_delta_dim_tx_opt(&mut tx, prod, Some(storage), StockDim::Qty, -2.0)
        .await
        .expect("冲销应成功");
    let back = stock_mark_dim_tx_opt(&mut tx, prod, Some(storage), StockDim::Qty)
        .await
        .expect("mark read back");
    assert_eq!(back, 0.0, "冲销后物化 mark = 0");

    tx.commit().await.expect("commit");

    // 清理夹具（关系行 + 新标量）。
    sqlx::query(r#"DELETE FROM isahl."zc_id_prod-payload_rr_stor-container" WHERE id = $1"#)
        .bind(rel_id)
        .execute(&pool)
        .await
        .expect("清理关系行");
    sqlx::query(r#"DELETE FROM isahl."zc_id_scale" WHERE id = $1"#)
        .bind(rebound)
        .execute(&pool)
        .await
        .expect("清理标量行");
}
