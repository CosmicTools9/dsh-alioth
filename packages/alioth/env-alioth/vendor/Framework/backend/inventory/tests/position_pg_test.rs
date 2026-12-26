//! position module 真库集成测试：未分配桶、护栏、whs 尾余额、跨位置跳过、freshness。

use common::testing::connect_test_db;
use inventory::position::dk::{resolve as resolve_dk, resolve_conn as resolve_dk_conn, DkEntity};
use inventory::position::{
    GroupBy, GroupQuery, Lock, PgPositionStore, PlaceKind, PlaceRef, PositionError, PositionFilter,
    PositionQuery, PositionRead, PositionStore, StockDelta, VoucherLeaf, VoucherOutcome,
    VoucherRef, VoucherWriteOnce,
};
use rust_decimal::Decimal;
use sqlx::{PgConnection, PgPool};

fn tag() -> u128 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos()
}

async fn create_material(pool: &PgPool) -> i64 {
    let code = format!("MAT-POS-{}", tag());
    let (dk_scene, dk_factor, dk_function) = resolve_dk(pool, DkEntity::Production)
        .await
        .expect("resolve production dk");
    sqlx::query_scalar(
        r#"INSERT INTO isahl."zc_id_prod-material-made" (id, code, notice, created_by_id, created_at, updated_at, dk_scene, dk_factor, dk_function)
           VALUES (isahl.gen_next_zuid(), $1, $1, 1, NOW(), NOW(), $2, $3, $4) RETURNING id"#,
    )
    .bind(&code)
    .bind(dk_scene)
    .bind(dk_factor)
    .bind(dk_function)
    .fetch_one(pool)
    .await
    .expect("insert material")
}

async fn create_bin(pool: &PgPool) -> i64 {
    let code = format!("BIN-POS-{}", tag());
    let (dk_scene, dk_factor, dk_function) = resolve_dk(pool, DkEntity::StoragePlace)
        .await
        .expect("resolve storage-place dk");
    sqlx::query_scalar(
        r#"INSERT INTO isahl."zc_id_stor-plc-bin" (id, code, notice, created_by_id, created_at, updated_at, dk_scene, dk_factor, dk_function)
           VALUES (isahl.gen_next_zuid(), $1, $1, 1, NOW(), NOW(), $2, $3, $4) RETURNING id"#,
    )
    .bind(&code)
    .bind(dk_scene)
    .bind(dk_factor)
    .bind(dk_function)
    .fetch_one(pool)
    .await
    .expect("insert bin")
}

async fn cleanup(pool: &PgPool, material: i64, bin: i64, codes: &[String]) {
    for code in codes {
        let _ = ::common::testing::cleanup_exec!(
            pool,
            r#"DELETE FROM isahl."zc_id_stat-whs-voucher" WHERE code = $1"#,
            code
        );
    }
    let _ = ::common::testing::cleanup_exec!(
        pool,
        r#"DELETE FROM isahl."zc_id_production_rr_storage" WHERE ref_left = $1"#,
        material
    );
    let _ = ::common::testing::cleanup_exec!(
        pool,
        r#"DELETE FROM isahl."zc_id_production" WHERE id = $1"#,
        material
    );
    let _ = ::common::testing::cleanup_exec!(
        pool,
        r#"DELETE FROM isahl."zc_id_stor-plc-bin" WHERE id = $1"#,
        bin
    );
}

/// 写入者：落一张 whs 凭证并返回 Posted
struct VoucherWriter {
    code: String,
}

#[async_trait::async_trait]
impl VoucherWriteOnce for VoucherWriter {
    async fn write(
        self: Box<Self>,
        conn: &mut PgConnection,
    ) -> Result<VoucherOutcome, PositionError> {
        let (dk_scene, dk_factor, dk_function) =
            resolve_dk_conn(conn, DkEntity::WhsVoucher).await?;
        let id: i64 = sqlx::query_scalar(
            r#"INSERT INTO isahl."zc_id_stat-whs-voucher" (id, code, created_by_id, created_at, updated_at, dk_scene, dk_factor, dk_function)
               VALUES (isahl.gen_next_zuid(), $1, 1, NOW(), NOW(), $2, $3, $4) RETURNING id"#,
        )
        .bind(&self.code)
        .bind(dk_scene)
        .bind(dk_factor)
        .bind(dk_function)
        .fetch_one(&mut *conn)
        .await?;
        Ok(VoucherOutcome::Posted(VoucherRef {
            leaf: VoucherLeaf::Whs,
            id,
        }))
    }
}

fn d(material: i64, place: PlaceRef, qty: i64) -> StockDelta {
    StockDelta::new(material, place, Decimal::from(qty))
}

async fn tail_balance(pool: &PgPool, voucher_id: i64) -> Option<Decimal> {
    sqlx::query_scalar(
        r#"SELECT sm.mark
           FROM isahl."zc_id_stat-whs-voucher" v
           LEFT JOIN isahl.zc_id_scale sm ON sm.id = v.qk_balance
           WHERE v.id = $1"#,
    )
    .bind(voucher_id)
    .fetch_one(pool)
    .await
    .expect("tail balance query")
}

#[tokio::test]
async fn apply_reads_writes_and_guards_on_real_db() {
    let pool = connect_test_db().await;
    let material = create_material(&pool).await;
    let bin = create_bin(&pool).await;
    let store = PgPositionStore::new(pool.clone());
    let code1 = format!("POS-WHS-{}", tag());
    let code2 = format!("POS-MULTI-{}", tag());

    // 增量 + 快照刷新（freshness）
    let applied = store
        .apply(&[d(material, PlaceRef::Bin(bin), 10)], 7)
        .await
        .unwrap();
    assert_eq!(applied.balances, vec![Decimal::from(10)]);
    let fresh = store.freshness();
    assert!(fresh.at.is_some(), "成功后 MUST 记录刷新时点");
    assert!(!fresh.stale, "刷新成功 MUST 清 stale");

    // exact 读（周期过滤 + 行锁）
    let bal = store
        .balance(material, PlaceRef::Bin(bin), Lock::Update)
        .await
        .unwrap();
    assert_eq!(bal, Some(Decimal::from(10)));

    // 护栏：可用 10，请求 -4 放行；-100 拒单且结存不变
    store
        .apply(
            &[d(material, PlaceRef::Bin(bin), -4).require_sufficient(true)],
            7,
        )
        .await
        .unwrap();
    let err = store
        .apply(
            &[d(material, PlaceRef::Bin(bin), -100).require_sufficient(true)],
            7,
        )
        .await
        .unwrap_err();
    assert!(matches!(err, PositionError::InsufficientBalance { .. }));
    assert_eq!(
        store
            .balance(material, PlaceRef::Bin(bin), Lock::Shared)
            .await
            .unwrap(),
        Some(Decimal::from(6))
    );

    // 未分配桶（ref_right IS NULL）
    store
        .apply(&[d(material, PlaceRef::Unassigned, 3)], 7)
        .await
        .unwrap();
    assert_eq!(
        store
            .balance(material, PlaceRef::Unassigned, Lock::Shared)
            .await
            .unwrap(),
        Some(Decimal::from(3))
    );

    // 单位置凭证：尾余额 = 6 → +2 = 8（期初 6）
    let single = store
        .apply_for_voucher(
            &[d(material, PlaceRef::Bin(bin), 2)],
            VoucherLeaf::Whs,
            Box::new(VoucherWriter {
                code: code1.clone(),
            }),
            7,
        )
        .await
        .unwrap();
    let voucher_id = single.voucher.unwrap().id;
    assert_eq!(
        tail_balance(&pool, voucher_id).await,
        Some(Decimal::from(8))
    );
    let pre: Option<Decimal> = sqlx::query_scalar(
        r#"SELECT sm.mark FROM isahl."zc_id_stat-whs-voucher" v
           LEFT JOIN isahl.zc_id_scale sm ON sm.id = v.qk_pre_balance WHERE v.id = $1"#,
    )
    .bind(voucher_id)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(pre, Some(Decimal::from(6)));

    // 跨位置凭证（同凭证两位置，走 apply）⇒ 尾余额保持 NULL
    let multi = store
        .apply_for_voucher(
            &[
                d(material, PlaceRef::Bin(bin), 1),
                d(material, PlaceRef::Unassigned, 1),
            ],
            VoucherLeaf::Whs,
            Box::new(VoucherWriter {
                code: code2.clone(),
            }),
            7,
        )
        .await
        .unwrap();
    let multi_id = multi.voucher.unwrap().id;
    assert_eq!(
        tail_balance(&pool, multi_id).await,
        None,
        "跨位置凭证 MUST 跳过尾余额"
    );

    // 分页读面：bin 行 + 未分配行
    let page = store
        .positions(&PositionRead::Page(
            PositionQuery::new(PositionFilter::default().material(material)).page(1, 100),
        ))
        .await
        .unwrap()
        .page
        .unwrap();
    assert!(page.items.iter().any(|r| r.place_id == Some(bin)));
    assert!(page.items.iter().any(|r| r.place_id.is_none()));

    // 分组读面：bin kind 过滤
    let groups = store
        .positions(&PositionRead::Group(
            GroupQuery::new(GroupBy::Place).place_kind(PlaceKind::Bin),
        ))
        .await
        .unwrap()
        .groups
        .unwrap();
    assert!(groups.by_place.iter().any(|g| g.id == Some(bin)));

    cleanup(&pool, material, bin, &[code1, code2]).await;
}

/// 读面扩展（extend-inventory-read-surface）：`total_capacity`、货 id 集、`capacity > 0`、线路储元。
#[tokio::test]
async fn group_read_exposes_capacity_and_honors_new_filters() {
    let pool = connect_test_db().await;
    let store = PgPositionStore::new(pool.clone());
    let material = create_material(&pool).await;
    let bin = create_bin(&pool).await;
    store
        .apply(
            &[StockDelta::new(
                material,
                PlaceRef::Bin(bin),
                Decimal::from(5),
            )],
            1,
        )
        .await
        .expect("apply 位置增量");

    // 基线：by_place 分组返回 total_quantity 与 total_capacity（容量合计字段必须在场）
    let groups = store
        .positions(&PositionRead::Group(GroupQuery::new(GroupBy::Place)))
        .await
        .expect("分组读")
        .groups
        .expect("groups");
    let row = groups
        .by_place
        .iter()
        .find(|r| r.id == Some(bin))
        .expect("bin 分组行");
    assert_eq!(row.total_quantity, Decimal::from(5));
    let baseline_capacity = row.total_capacity;

    // 货 id 集：命中保留、排除消失
    let hit = store
        .positions(&PositionRead::Group(
            GroupQuery::new(GroupBy::Place)
                .filter(PositionFilter::default().materials(vec![material])),
        ))
        .await
        .expect("货 id 集命中")
        .groups
        .expect("hit groups");
    assert!(hit.by_place.iter().any(|r| r.id == Some(bin)));
    let miss = store
        .positions(&PositionRead::Group(
            GroupQuery::new(GroupBy::Place)
                .filter(PositionFilter::default().materials(vec![material + 999])),
        ))
        .await
        .expect("货 id 集排除")
        .groups
        .expect("miss groups");
    assert!(!miss.by_place.iter().any(|r| r.id == Some(bin)));

    // capacity > 0：与基线容量互证（容量为 0 时必须被过滤，非 0 时保留）
    let positive = store
        .positions(&PositionRead::Group(
            GroupQuery::new(GroupBy::Place)
                .filter(PositionFilter::default().only_positive_capacity()),
        ))
        .await
        .expect("capacity>0 过滤")
        .groups
        .expect("positive groups");
    let positive_row = positive.by_place.iter().find(|r| r.id == Some(bin));
    if baseline_capacity == Decimal::ZERO {
        assert!(
            positive_row.is_none(),
            "capacity=0 的行 MUST 被 only_positive_capacity 过滤"
        );
    } else {
        assert!(positive_row.is_some(), "capacity>0 的行 MUST 保留");
    }

    // 线路储元 kind：谓词可执行（有无该储元行都不允许报错）
    let traffic = store
        .positions(&PositionRead::Group(
            GroupQuery::new(GroupBy::Place).place_kind(PlaceKind::TrafficLine),
        ))
        .await
        .expect("traffic_line kind 读")
        .groups
        .expect("traffic groups");
    assert!(!traffic.by_place.iter().any(|r| r.id == Some(bin)));

    cleanup(&pool, material, bin, &[]).await;
}
