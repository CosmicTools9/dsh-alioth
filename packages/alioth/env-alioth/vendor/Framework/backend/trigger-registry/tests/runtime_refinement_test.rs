//! 真实 DB 运行时精化：余额/转账守恒 + Qty 直接储元物化与独立重算。
//! 全部夹具在单事务内创建并显式 rollback，无共享固定 ID、无清场。

use std::collections::HashMap;

use common::sql_dispatch::{DynamicSql, Ident, SqlPart};
use common::testing::{connect_test_db, run_tag};
use runtime_contract::refinement::{
    BalanceTransition, MeasureTransition, MultiMeasureCertificate, TransferCertificate,
};
use rust_decimal::Decimal;
use serde_json::{json, Value};
use sqlx::{PgConnection, PgPool};
use trigger_registry::stock_materialization::{
    apply_stock_delta_dim_decimal_tx_opt, apply_voucher_tx, audit_rollup_materialization_tx,
    audit_voucher_materialization_tx, ensure_stock_row_dim_tx, ensure_stock_row_tx,
    stock_mark_decimal_dim_tx_opt, stock_mark_tx, voucher_title_column, StockDim,
};

struct Fixture {
    product: i64,
    source: i64,
    dest: i64,
    scalar: i64,
}

async fn insert_fixture(tx: &mut PgConnection, tag: &str, amount: Decimal) -> Fixture {
    let product_coords = ontology_binding::resolve_conn(tx, ("TX", "FJA", "↑_GG"))
        .await
        .expect("resolve product coordinates");
    let product: i64 = sqlx::query_scalar(
        r#"INSERT INTO isahl."zc_id_prod-freight_road-sales"
           (id, code, notice, _t_, created_by_id, dk_scene, dk_factor, dk_function)
           VALUES (isahl.gen_next_zuid(), $1, '运行时精化产品', '实例', 1, $2, $3, $4)
           RETURNING id"#,
    )
    .bind(format!("RR-PRODUCT-{tag}"))
    .bind(product_coords.0)
    .bind(product_coords.1)
    .bind(product_coords.2)
    .fetch_one(&mut *tx)
    .await
    .expect("insert product");

    let mut storage_ids = Vec::new();
    for side in ["SOURCE", "DEST"] {
        let id: i64 = sqlx::query_scalar(
            r#"INSERT INTO isahl."zc_id_stor-traffic_line"
               (id, code, notice, created_by_id, dk_scene, dk_factor, dk_function)
               VALUES (isahl.gen_next_zuid(), $1, $2, 1, $3, $4, $5) RETURNING id"#,
        )
        .bind(format!("RR-{side}-{tag}"))
        .bind(format!("运行时精化{side}"))
        .bind(product_coords.0)
        .bind(product_coords.1)
        .bind(product_coords.2)
        .fetch_one(&mut *tx)
        .await
        .expect("insert storage");
        storage_ids.push(id);
    }
    let scalar: i64 = sqlx::query_scalar(
        r#"INSERT INTO isahl."zc_id_scal-common"
           (id, code, notice, mark, created_by_id)
           VALUES (isahl.gen_next_uid(554), $1, '等量双边数量', $2, 1)
           RETURNING id"#,
    )
    .bind(format!("RR-SCALAR-{tag}"))
    .bind(amount)
    .fetch_one(&mut *tx)
    .await
    .expect("insert scalar");
    Fixture {
        product,
        source: storage_ids[0],
        dest: storage_ids[1],
        scalar,
    }
}

async fn insert_voucher(
    tx: &mut PgConnection,
    fixture: &Fixture,
    source: i64,
    dest: i64,
    code: &str,
) -> (i64, HashMap<String, Value>) {
    let title_col = voucher_title_column(&mut *tx)
        .await
        .expect("voucher title column");
    let coords = ontology_binding::resolve_conn(&mut *tx, ("GC", "FJA", "↓_BE"))
        .await
        .expect("resolve voucher coordinates");
    let insert = DynamicSql::build(
        r#"INSERT INTO isahl."zc_id_stat-tsp-voucher"
           (id, code, notice, {}, "fk_obj-storage", "fk_subj-storage",
            qk_income, qk_outgo, _t_, created_by_id, dk_scene, dk_factor, dk_function)
           VALUES (isahl.gen_next_zuid(), $1, '运行时精化双边凭证', $2, $3, $4,
                   $5, $5, '实例', 1, $6, $7, $8)
           RETURNING id"#,
        &[SqlPart::Ident(
            Ident::parse(title_col).expect("valid title column"),
        )],
    )
    .expect("assemble voucher insert");
    let id: i64 = sqlx::query_scalar(insert.sql_safe())
        .bind(code)
        .bind(fixture.product)
        .bind(dest)
        .bind(source)
        .bind(fixture.scalar)
        .bind(coords.0)
        .bind(coords.1)
        .bind(coords.2)
        .fetch_one(&mut *tx)
        .await
        .expect("insert voucher");
    let mut record = HashMap::new();
    record.insert("id".into(), json!(id));
    record.insert(title_col.into(), json!(fixture.product));
    record.insert("fk_obj-storage".into(), json!(dest));
    record.insert("fk_subj-storage".into(), json!(source));
    record.insert("qk_income".into(), json!(fixture.scalar));
    record.insert("qk_outgo".into(), json!(fixture.scalar));
    (id, record)
}

async fn insert_income_voucher(
    tx: &mut PgConnection,
    fixture: &Fixture,
    storage: i64,
    scalar: i64,
    code: &str,
) -> (i64, HashMap<String, Value>) {
    let title_col = voucher_title_column(&mut *tx)
        .await
        .expect("voucher title column");
    let coords = ontology_binding::resolve_conn(&mut *tx, ("GC", "FJA", "↓_BE"))
        .await
        .expect("resolve voucher coordinates");
    let insert = DynamicSql::build(
        r#"INSERT INTO isahl."zc_id_stat-tsp-voucher"
           (id, code, notice, {}, "fk_obj-storage", qk_income,
            _t_, created_by_id, dk_scene, dk_factor, dk_function)
           VALUES (isahl.gen_next_zuid(), $1, '运行时精化单边凭证', $2, $3,
                   $4, '实例', 1, $5, $6, $7) RETURNING id"#,
        &[SqlPart::Ident(
            Ident::parse(title_col).expect("valid title column"),
        )],
    )
    .expect("assemble income voucher insert");
    let id: i64 = sqlx::query_scalar(insert.sql_safe())
        .bind(code)
        .bind(fixture.product)
        .bind(storage)
        .bind(scalar)
        .bind(coords.0)
        .bind(coords.1)
        .bind(coords.2)
        .fetch_one(&mut *tx)
        .await
        .expect("insert income voucher");
    let mut record = HashMap::new();
    record.insert("id".into(), json!(id));
    record.insert(title_col.into(), json!(fixture.product));
    record.insert("fk_obj-storage".into(), json!(storage));
    record.insert("qk_income".into(), json!(scalar));
    (id, record)
}

async fn reverse_voucher(tx: &mut PgConnection, voucher_id: i64, record: &HashMap<String, Value>) {
    sqlx::query(r#"UPDATE isahl."zc_id_stat-tsp-voucher" SET deleted_at = NOW() WHERE id = $1"#)
        .bind(voucher_id)
        .execute(&mut *tx)
        .await
        .expect("soft-delete voucher");
    apply_voucher_tx(tx, Some(record), None)
        .await
        .expect("reverse voucher");
}

#[tokio::test]
async fn certificate_balance_conservation_and_recompute_survive_reversal() {
    let pool: PgPool = connect_test_db().await;
    let tag = run_tag();
    let mut tx = pool.begin().await.expect("begin refinement transaction");
    let fixture = insert_fixture(&mut tx, &tag, Decimal::from(5)).await;
    let (voucher_id, record) = insert_voucher(
        &mut tx,
        &fixture,
        fixture.source,
        fixture.dest,
        &format!("RR-VOUCHER-{tag}"),
    )
    .await;
    apply_voucher_tx(&mut tx, None, Some(&record))
        .await
        .expect("materialize voucher");

    assert_eq!(
        stock_mark_tx(&mut tx, fixture.product, fixture.source).await,
        Ok(-5.0)
    );
    assert_eq!(
        stock_mark_tx(&mut tx, fixture.product, fixture.dest).await,
        Ok(5.0)
    );
    let (before, after, income, outgo): (Decimal, Decimal, Decimal, Decimal) = sqlx::query_as(
        r#"SELECT pre.mark, bal.mark, inc.mark, out.mark
           FROM isahl."zc_id_stat-sto-voucher" v
           JOIN isahl."zc_id_scale" pre ON pre.id = v.qk_pre_balance
           JOIN isahl."zc_id_scale" bal ON bal.id = v.qk_balance
           JOIN isahl."zc_id_scale" inc ON inc.id = v.qk_income
           JOIN isahl."zc_id_scale" out ON out.id = v.qk_outgo
           WHERE v.id = $1"#,
    )
    .bind(voucher_id)
    .fetch_one(&mut *tx)
    .await
    .expect("read persisted balance certificate");
    let balance = BalanceTransition {
        before,
        income,
        outgo: Decimal::ZERO, // 主储元=obj；outgo 由另一个储元承接。
        after,
    };
    assert!(
        balance.is_valid(),
        "persisted balance must satisfy main-leg transition"
    );
    assert!(
        !BalanceTransition {
            before,
            income,
            outgo,
            after,
        }
        .is_valid(),
        "目标储元不得重复扣减来源储元 outgo"
    );
    assert_eq!(balance.before, Decimal::ZERO);
    assert_eq!(balance.after, Decimal::from(5));

    let source_audit = audit_voucher_materialization_tx(&mut tx, fixture.product, fixture.source)
        .await
        .expect("source audit");
    let dest_audit = audit_voucher_materialization_tx(&mut tx, fixture.product, fixture.dest)
        .await
        .expect("dest audit");
    assert!(source_audit.is_valid(), "source drift: {source_audit:?}");
    assert!(dest_audit.is_valid(), "dest drift: {dest_audit:?}");
    let transfer = TransferCertificate {
        source_before: Decimal::ZERO,
        source_after: source_audit.incremental,
        dest_before: Decimal::ZERO,
        dest_after: dest_audit.incremental,
        income,
        outgo,
    };
    assert!(transfer.is_valid(), "equal two-leg transfer must conserve");
    assert_eq!(transfer.source_after + transfer.dest_after, Decimal::ZERO);

    reverse_voucher(&mut tx, voucher_id, &record).await;
    for storage in [fixture.source, fixture.dest] {
        let audit = audit_voucher_materialization_tx(&mut tx, fixture.product, storage)
            .await
            .expect("post-reversal audit");
        assert!(audit.is_valid(), "post-reversal drift: {audit:?}");
        assert_eq!(audit.incremental, Decimal::ZERO);
    }

    // 同一储元同时位于两侧：income−outgo 净变为零，不构造双账户守恒证书。
    let (same_id, same_record) = insert_voucher(
        &mut tx,
        &fixture,
        fixture.dest,
        fixture.dest,
        &format!("RR-SAME-{tag}"),
    )
    .await;
    apply_voucher_tx(&mut tx, None, Some(&same_record))
        .await
        .expect("materialize same-account voucher");
    let same_audit = audit_voucher_materialization_tx(&mut tx, fixture.product, fixture.dest)
        .await
        .expect("same-account audit");
    assert!(same_audit.is_valid());
    assert_eq!(same_audit.incremental, Decimal::ZERO);
    reverse_voucher(&mut tx, same_id, &same_record).await;

    tx.rollback()
        .await
        .expect("rollback all refinement fixtures");
}

#[tokio::test]
async fn audit_rejects_missing_rows_scalars_and_source_values() {
    let pool = connect_test_db().await;
    let tag = run_tag();
    let mut tx = pool.begin().await.expect("begin missing-state transaction");
    let fixture = insert_fixture(&mut tx, &tag, Decimal::from(5)).await;

    audit_voucher_materialization_tx(&mut tx, fixture.product, fixture.dest)
        .await
        .expect_err("missing rr row is not a numeric zero");

    sqlx::query(
        r#"INSERT INTO isahl."zc_id_prod-payload_rr_stor-container" (ref_left, ref_right)
           VALUES ($1, $2)"#,
    )
    .bind(fixture.product)
    .bind(fixture.dest)
    .execute(&mut *tx)
    .await
    .expect("insert rr with NULL qk_qty");
    audit_voucher_materialization_tx(&mut tx, fixture.product, fixture.dest)
        .await
        .expect_err("NULL qk_qty is not a numeric zero");

    let dangling: i64 = sqlx::query_scalar("SELECT isahl.gen_next_zuid()")
        .fetch_one(&mut *tx)
        .await
        .expect("dangling scalar id");
    sqlx::query(
        r#"UPDATE isahl."zc_id_production_rr_storage" SET qk_qty = $1
           WHERE ref_left = $2 AND ref_right = $3 AND deleted_at IS NULL"#,
    )
    .bind(dangling)
    .bind(fixture.product)
    .bind(fixture.dest)
    .execute(&mut *tx)
    .await
    .expect("set dangling scalar");
    audit_voucher_materialization_tx(&mut tx, fixture.product, fixture.dest)
        .await
        .expect_err("dangling scalar is not a numeric zero");

    sqlx::query(
        r#"DELETE FROM isahl."zc_id_production_rr_storage"
           WHERE ref_left = $1 AND ref_right = $2"#,
    )
    .bind(fixture.product)
    .bind(fixture.dest)
    .execute(&mut *tx)
    .await
    .expect("reset invalid rr");
    ensure_stock_row_tx(&mut tx, fixture.product, fixture.dest)
        .await
        .expect("valid zero rr");
    let (voucher_id, _) = insert_voucher(
        &mut tx,
        &fixture,
        fixture.source,
        fixture.dest,
        &format!("RR-MISSING-SOURCE-{tag}"),
    )
    .await;
    sqlx::query(
        r#"UPDATE isahl."zc_id_stat-tsp-voucher"
           SET qk_income = $2, qk_qty = NULL WHERE id = $1"#,
    )
    .bind(voucher_id)
    .bind(dangling)
    .execute(&mut *tx)
    .await
    .expect("set dangling source income scalar");
    audit_voucher_materialization_tx(&mut tx, fixture.product, fixture.dest)
        .await
        .expect_err("missing voucher scalar must invalidate recomputation");

    tx.rollback()
        .await
        .expect("rollback missing-state fixtures");
}

#[tokio::test]
async fn persisted_balance_preserves_numeric_precision_beyond_f64() {
    let pool = connect_test_db().await;
    let tag = run_tag();
    let amount: Decimal = "9007199254740993.1234567891"
        .parse()
        .expect("high-precision Decimal");
    let mut tx = pool.begin().await.expect("begin precision transaction");
    let fixture = insert_fixture(&mut tx, &tag, amount).await;
    let (voucher_id, record) = insert_voucher(
        &mut tx,
        &fixture,
        fixture.source,
        fixture.dest,
        &format!("RR-PRECISION-{tag}"),
    )
    .await;
    apply_voucher_tx(&mut tx, None, Some(&record))
        .await
        .expect("materialize high-precision voucher");

    let source = audit_voucher_materialization_tx(&mut tx, fixture.product, fixture.source)
        .await
        .expect("high-precision source audit");
    let dest = audit_voucher_materialization_tx(&mut tx, fixture.product, fixture.dest)
        .await
        .expect("high-precision dest audit");
    assert!(source.is_valid());
    assert!(dest.is_valid());
    assert_eq!(source.incremental, -amount);
    assert_eq!(dest.incremental, amount);
    let (before, after): (Decimal, Decimal) = sqlx::query_as(
        r#"SELECT pre.mark, bal.mark
           FROM isahl."zc_id_stat-sto-voucher" v
           JOIN isahl."zc_id_scale" pre ON pre.id = v.qk_pre_balance
           JOIN isahl."zc_id_scale" bal ON bal.id = v.qk_balance
           WHERE v.id = $1"#,
    )
    .bind(voucher_id)
    .fetch_one(&mut *tx)
    .await
    .expect("read high-precision persisted balance");
    assert_eq!(before, Decimal::ZERO);
    assert_eq!(
        after, amount,
        "numeric balance must not round through float8"
    );

    tx.rollback().await.expect("rollback precision fixtures");
}

#[tokio::test]
async fn multi_measure_decimal_transitions_are_precise_and_independent() {
    let pool = connect_test_db().await;
    let tag = run_tag();
    let mut tx = pool.begin().await.expect("begin multi-measure transaction");
    let fixture = insert_fixture(&mut tx, &tag, Decimal::ZERO).await;
    let dims = [
        StockDim::Qty,
        StockDim::Weight,
        StockDim::Volume,
        StockDim::Amount,
    ];
    for dim in dims {
        ensure_stock_row_dim_tx(&mut tx, fixture.product, fixture.dest, dim)
            .await
            .expect("ensure dimensional row");
    }
    let deltas = [
        "9007199254740993.1234567891".parse::<Decimal>().unwrap(),
        "-1.5".parse::<Decimal>().unwrap(),
        "3.75".parse::<Decimal>().unwrap(),
        "12.30".parse::<Decimal>().unwrap(),
    ];
    for (dim, delta) in dims.into_iter().zip(deltas) {
        apply_stock_delta_dim_decimal_tx_opt(
            &mut tx,
            fixture.product,
            Some(fixture.dest),
            dim,
            delta,
        )
        .await
        .expect("apply Decimal dimensional delta");
    }
    let transition = |index: usize, before: Decimal, after: Decimal| {
        MeasureTransition::new(before, deltas[index], after)
    };
    let certificate = MultiMeasureCertificate {
        qty: transition(
            0,
            Decimal::ZERO,
            stock_mark_decimal_dim_tx_opt(
                &mut tx,
                fixture.product,
                Some(fixture.dest),
                StockDim::Qty,
            )
            .await
            .unwrap(),
        ),
        weight: transition(
            1,
            Decimal::ZERO,
            stock_mark_decimal_dim_tx_opt(
                &mut tx,
                fixture.product,
                Some(fixture.dest),
                StockDim::Weight,
            )
            .await
            .unwrap(),
        ),
        volume: transition(
            2,
            Decimal::ZERO,
            stock_mark_decimal_dim_tx_opt(
                &mut tx,
                fixture.product,
                Some(fixture.dest),
                StockDim::Volume,
            )
            .await
            .unwrap(),
        ),
        amount: transition(
            3,
            Decimal::ZERO,
            stock_mark_decimal_dim_tx_opt(
                &mut tx,
                fixture.product,
                Some(fixture.dest),
                StockDim::Amount,
            )
            .await
            .unwrap(),
        ),
    };
    assert!(
        certificate.is_valid(),
        "multi-measure drift: {certificate:?}"
    );
    assert_eq!(certificate.qty.after, deltas[0]);
    assert_eq!(certificate.weight.after, deltas[1]);
    let unchanged = [
        certificate.weight.after,
        certificate.volume.after,
        certificate.amount.after,
    ];
    apply_stock_delta_dim_decimal_tx_opt(
        &mut tx,
        fixture.product,
        Some(fixture.dest),
        StockDim::Qty,
        Decimal::new(2, 1),
    )
    .await
    .expect("apply Qty only");
    for (dim, expected) in [StockDim::Weight, StockDim::Volume, StockDim::Amount]
        .into_iter()
        .zip(unchanged)
    {
        assert_eq!(
            stock_mark_decimal_dim_tx_opt(&mut tx, fixture.product, Some(fixture.dest), dim)
                .await
                .unwrap(),
            expected,
            "Qty update must not alter another measure",
        );
    }
    tx.rollback()
        .await
        .expect("rollback multi-measure fixtures");
}

#[tokio::test]
async fn nested_rollup_recomputes_three_levels_and_detects_drift() {
    let pool = connect_test_db().await;
    let tag = run_tag();
    let mut tx = pool.begin().await.expect("begin rollup transaction");
    let fixture = insert_fixture(&mut tx, &tag, "7.25".parse().unwrap()).await;
    let coords = ontology_binding::resolve_conn(&mut tx, ("TX", "FJA", "↑_GG"))
        .await
        .expect("resolve root storage coordinates");
    let root: i64 = sqlx::query_scalar(
        r#"INSERT INTO isahl."zc_id_stor-traffic_line"
           (id, code, notice, created_by_id, dk_scene, dk_factor, dk_function)
           VALUES (isahl.gen_next_zuid(), $1, '运行时精化根储元', 1, $2, $3, $4) RETURNING id"#,
    )
    .bind(format!("RR-ROOT-{tag}"))
    .bind(coords.0)
    .bind(coords.1)
    .bind(coords.2)
    .fetch_one(&mut *tx)
    .await
    .expect("insert root storage");
    for (parent, child, code) in [
        (
            fixture.dest,
            fixture.source,
            format!("RR-NEST-PARENT-{tag}"),
        ),
        (root, fixture.dest, format!("RR-NEST-ROOT-{tag}")),
    ] {
        sqlx::query(
            r#"INSERT INTO isahl."zc_id_storage_rr_stock-in" (id, code, ref_left, ref_right)
               VALUES (isahl.gen_next_uid(0), $1, $2, $3)"#,
        )
        .bind(code)
        .bind(parent)
        .bind(child)
        .execute(&mut *tx)
        .await
        .expect("insert nesting");
    }
    let (leaf_id, leaf) = insert_income_voucher(
        &mut tx,
        &fixture,
        fixture.source,
        fixture.scalar,
        &format!("RR-LEAF-{tag}"),
    )
    .await;
    apply_voucher_tx(&mut tx, None, Some(&leaf))
        .await
        .expect("apply leaf voucher");
    let direct_scalar: i64 = sqlx::query_scalar(
        r#"INSERT INTO isahl."zc_id_scal-common" (code, notice, mark) VALUES ($1, '父层直接量', 2) RETURNING id"#,
    )
    .bind(format!("RR-PARENT-SCALAR-{tag}"))
    .fetch_one(&mut *tx).await.expect("insert parent scalar");
    let (parent_id, parent) = insert_income_voucher(
        &mut tx,
        &fixture,
        fixture.dest,
        direct_scalar,
        &format!("RR-PARENT-{tag}"),
    )
    .await;
    apply_voucher_tx(&mut tx, None, Some(&parent))
        .await
        .expect("apply parent voucher");

    let root_audit = audit_rollup_materialization_tx(&mut tx, fixture.product, root)
        .await
        .expect("root rollup audit");
    assert!(root_audit.is_valid(), "root rollup drift: {root_audit:?}");
    assert_eq!(root_audit.direct, Decimal::ZERO);
    assert_eq!(root_audit.children, vec!["9.25".parse().unwrap()]);
    assert_eq!(root_audit.incremental, "9.25".parse().unwrap());

    sqlx::query(
        r#"UPDATE isahl."zc_id_scale" SET mark = mark + 1
           WHERE id = (SELECT qk_qty FROM isahl."zc_id_production_rr_storage"
                       WHERE ref_left = $1 AND ref_right = $2 AND deleted_at IS NULL)"#,
    )
    .bind(fixture.product)
    .bind(root)
    .execute(&mut *tx)
    .await
    .expect("inject root drift");
    assert!(
        !audit_rollup_materialization_tx(&mut tx, fixture.product, root)
            .await
            .unwrap()
            .is_valid()
    );
    sqlx::query(
        r#"UPDATE isahl."zc_id_scale" SET mark = mark - 1
           WHERE id = (SELECT qk_qty FROM isahl."zc_id_production_rr_storage"
                       WHERE ref_left = $1 AND ref_right = $2 AND deleted_at IS NULL)"#,
    )
    .bind(fixture.product)
    .bind(root)
    .execute(&mut *tx)
    .await
    .expect("restore root value");

    reverse_voucher(&mut tx, parent_id, &parent).await;
    let after_parent_reversal = audit_rollup_materialization_tx(&mut tx, fixture.product, root)
        .await
        .unwrap();
    assert!(after_parent_reversal.is_valid());
    assert_eq!(after_parent_reversal.incremental, "7.25".parse().unwrap());
    reverse_voucher(&mut tx, leaf_id, &leaf).await;
    let after_all_reversed = audit_rollup_materialization_tx(&mut tx, fixture.product, root)
        .await
        .unwrap();
    assert!(after_all_reversed.is_valid());
    assert_eq!(after_all_reversed.incremental, Decimal::ZERO);
    tx.rollback().await.expect("rollback rollup fixtures");
}
