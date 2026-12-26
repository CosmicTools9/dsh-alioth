//! trigger-registry 集成测试：库存判定守卫原语（fix-wz-capacity-inventory-guard）
//!
//! 验证 `apply_guarded_voucher_tx` 与 `ensure_voucher_idempotency`：
//! 1. 链尾余额判定：OUT 防负库存（after < __min 拒绝）、IN 防重复回补（after > __max 拒绝）
//! 2. code 幂等退化：同 code 重放 → SkippedDuplicate（不物化、重复凭证软删）
//! 3. 外源 NULL 凭证：链尾跳过 NULL 凭证，退化物化 mark 兜底判定
//! 4. 并发同 code：FOR UPDATE 串行化 → 单凭证单物化
//! 5. 唯一索引自愈：ensure_voucher_idempotency 创建 + 幂等
//!
//! 需要 DATABASE_URL 指向 aliothstudio_test（`#[ignore]`，仿 mv_inventory_self_heal_test 先例）。

use common::sql_dispatch::{DynamicSql, Ident, SqlPart};
use common::testing::connect_test_db;
use std::collections::HashMap;
use trigger_registry::stock_materialization::{
    apply_guarded_voucher_tx, ensure_voucher_idempotency, stock_mark_tx, GuardError, VoucherApply,
};

/// 测试 fixture：容量池产品 + 线路储元 + 容量行（qk_p_capacity=cap, qk_qty=initial）
/// 返回 (pool_product, line_storage)
async fn seed_capacity_row(
    pool: &sqlx::PgPool,
    code_suffix: &str,
    cap: f64,
    initial: f64,
) -> (i64, i64) {
    // 坐标三元组（§6.12 声明即必须）：值经 ontology_binding 解析 code→ZUID，禁硬编码 ZUID
    let (dk_scene, dk_factor, dk_function) = ontology_binding::resolve(pool, ("TX", "FJA", "↑_GG"))
        .await
        .expect("resolve dk coords");
    let pool_product: i64 = sqlx::query_scalar(
        r#"INSERT INTO "isahl"."zc_id_prod-freight_road-sales"
           (id, code, notice, _t_, created_by_id, dk_scene, dk_factor, dk_function)
           VALUES (isahl.gen_next_zuid(), $1, $2, '范例', 1, $3, $4, $5) RETURNING id"#,
    )
    .bind(format!("TEST-GUARD-POOL-{code_suffix}"))
    .bind(format!("测试容量池 {code_suffix}"))
    .bind(dk_scene)
    .bind(dk_factor)
    .bind(dk_function)
    .fetch_one(pool)
    .await
    .expect("insert pool product");

    let line: i64 = sqlx::query_scalar(
        r#"INSERT INTO "isahl"."zc_id_stor-traffic_line"
           (id, code, notice, created_by_id, dk_scene, dk_factor, dk_function)
           VALUES (isahl.gen_next_zuid(), $1, $2, 1, $3, $4, $5) RETURNING id"#,
    )
    .bind(format!("TEST-GUARD-LINE-{code_suffix}"))
    .bind(format!("测试线路 {code_suffix}"))
    .bind(dk_scene)
    .bind(dk_factor)
    .bind(dk_function)
    .fetch_one(pool)
    .await
    .expect("insert line");

    // 容量标量（qk_p_capacity）与库存标量（qk_qty）
    let cap_scalar: i64 = sqlx::query_scalar(
        r#"INSERT INTO "isahl"."zc_id_scal-common" (id, code, notice, mark, created_by_id)
           VALUES (isahl.gen_next_uid(554), $1, '总容量', $2::numeric, 1) RETURNING id"#,
    )
    .bind(format!("TEST-GUARD-CAP-{code_suffix}"))
    .bind(cap)
    .fetch_one(pool)
    .await
    .expect("insert cap scalar");
    let qty_scalar: i64 = sqlx::query_scalar(
        r#"INSERT INTO "isahl"."zc_id_scal-common" (id, code, notice, mark, created_by_id)
           VALUES (isahl.gen_next_uid(554), $1, '可售', $2::numeric, 1) RETURNING id"#,
    )
    .bind(format!("TEST-GUARD-QTY-{code_suffix}"))
    .bind(initial)
    .fetch_one(pool)
    .await
    .expect("insert qty scalar");

    // 容量池关系行——载体迁移（用户裁决 2026-09-21，报缺产物 R6）：原载体声明语义
    // = 关联-文件↔URL（挪用）；合法载体 = `zc_id_prod-payload_rr_stor-container`
    // （关联-载荷↔容器，⊂ `zc_id_production_rr_storage`；标量读径走父表 zc_id_scale 不变）。
    sqlx::query(
        r#"INSERT INTO "isahl"."zc_id_prod-payload_rr_stor-container"
           (id, code, notice, ref_left, ref_right, qk_p_capacity, qk_qty, created_by_id)
           VALUES (isahl.gen_next_uid(498), $1, '容量行', $2, $3, $4, $5, 1)"#,
    )
    .bind(format!("TEST-GUARD-ROW-{code_suffix}"))
    .bind(pool_product)
    .bind(line)
    .bind(cap_scalar)
    .bind(qty_scalar)
    .execute(pool)
    .await
    .expect("insert capacity row");

    (pool_product, line)
}

/// 构造守卫原语 rec（单边凭证：obj=线路储元；IN 用 qk_income，OUT 用 qk_outgo）
#[allow(clippy::too_many_arguments)]
fn guard_rec(
    voucher_id: i64,
    code: &str,
    pool_product: i64,
    line: i64,
    weight_scalar: i64,
    side: &str,
    min: Option<f64>,
    max: Option<f64>,
) -> HashMap<String, serde_json::Value> {
    let mut rec = HashMap::new();
    rec.insert("id".to_string(), serde_json::json!(voucher_id));
    // 刻意用旧物理列名做记录键：守卫 `get_title_id` MUST 同时识别
    // `fk_payload`（当前模型列）与 `fk_production`（旧键）——未同步升级的调用方不受影响。
    rec.insert("fk_production".to_string(), serde_json::json!(pool_product));
    match side {
        // 出库位 = fk_subj-storage（与 WZ 下单 OUT 同语义）；入库位 = fk_obj-storage
        "OUT" => {
            rec.insert("fk_subj-storage".to_string(), serde_json::json!(line));
            rec.insert("qk_outgo".to_string(), serde_json::json!(weight_scalar));
        }
        _ => {
            rec.insert("fk_obj-storage".to_string(), serde_json::json!(line));
            rec.insert("qk_income".to_string(), serde_json::json!(weight_scalar));
        }
    }
    rec.insert("__code".to_string(), serde_json::json!(code));
    if let Some(mn) = min {
        rec.insert("__min".to_string(), serde_json::json!(mn));
    }
    if let Some(mx) = max {
        rec.insert("__max".to_string(), serde_json::json!(mx));
    }
    rec
}

/// 在事务内：INSERT 凭证（ON CONFLICT 幂等）→ 命中则调守卫原语
/// 返回 (voucher_id 或 None=唯一索引拦截, 原语结果或 None=未走原语)
#[allow(clippy::type_complexity, clippy::too_many_arguments)]
async fn insert_and_guard(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    code: &str,
    pool_product: i64,
    line: i64,
    weight: f64,
    side: &str,
    min: Option<f64>,
    max: Option<f64>,
    comment_action: &str,
) -> (Option<i64>, Option<Result<VoucherApply, GuardError>>) {
    // 凭证族「物/交易对象」列（模型演进：fk_payload 优先，旧模型 fk_production）——
    // fixture 与守卫读列同源，两态可执行
    let title_col = trigger_registry::stock_materialization::voucher_title_column(&mut **tx)
        .await
        .expect("「物」列探测");
    let weight_scalar: i64 = sqlx::query_scalar(
        r#"INSERT INTO "isahl"."zc_id_scal-common" (id, code, notice, mark, created_by_id)
           VALUES (isahl.gen_next_uid(554), $1, $2, $3::numeric, 1) RETURNING id"#,
    )
    .bind(format!(
        "WT-GUARD-{}-{}",
        code,
        chrono::Utc::now().timestamp_nanos_opt().unwrap_or(0)
    ))
    .bind(format!("守卫测试 {}吨", weight))
    .bind(weight)
    .fetch_one(&mut **tx)
    .await
    .expect("insert weight scalar");

    let comments = serde_json::json!({
        "type": "inbound",
        "action": comment_action,
        "direction": side,
    })
    .to_string();
    // 坐标三元组（§6.12 声明即必须）：值经 ontology_binding 解析 code→ZUID，禁硬编码 ZUID
    let (dk_scene, dk_factor, dk_function) =
        ontology_binding::resolve_conn(tx, ("GC", "FJA", "↓_BE"))
            .await
            .expect("resolve dk coords");
    let voucher_sql = DynamicSql::build(
        r#"INSERT INTO "isahl"."zc_id_stat-tsp-voucher"
           (id, code, notice, comments, {}, "fk_subj-storage", "fk_obj-storage",
            qk_outgo, qk_income, "ck_sto-title", _t_, created_by_id,
            dk_scene, dk_factor, dk_function)
           VALUES (isahl.gen_next_zuid(), $1, $2, $3, $4,
                   CASE WHEN $5 = 'OUT' THEN $6 ELSE NULL END,
                   CASE WHEN $5 = 'IN' THEN $6 ELSE NULL END,
                   CASE WHEN $5 = 'OUT' THEN $7 ELSE NULL END,
                   CASE WHEN $5 = 'IN' THEN $7 ELSE NULL END,
                   (SELECT id FROM "isahl"."zc_id_cate-sto-title" WHERE code = 'STO-IDLE' LIMIT 1),
                   '实例', 1, $8, $9, $10)
           ON CONFLICT (code) WHERE deleted_at IS NULL DO NOTHING
           RETURNING id"#,
        &[SqlPart::Ident(
            Ident::parse(title_col).expect("title column"),
        )],
    )
    .expect("assemble guarded voucher insert sql");
    let voucher_id: Option<i64> = sqlx::query_scalar(voucher_sql.sql_safe())
        .bind(code)
        .bind(format!("守卫测试 {code}"))
        .bind(&comments)
        .bind(pool_product)
        .bind(side)
        .bind(line)
        .bind(weight_scalar)
        .bind(dk_scene)
        .bind(dk_factor)
        .bind(dk_function)
        .fetch_optional(&mut **tx)
        .await
        .expect("insert voucher");

    let Some(voucher_id) = voucher_id else {
        return (None, None); // 唯一索引拦截（同 code 已存在）——幂等跳过，未走原语
    };
    let rec = guard_rec(
        voucher_id,
        code,
        pool_product,
        line,
        weight_scalar,
        side,
        min,
        max,
    );
    let result = apply_guarded_voucher_tx(&mut *tx, &rec).await;
    (Some(voucher_id), Some(result))
}

#[tokio::test]
#[ignore = "需 DATABASE_URL 测试库"]
async fn guarded_voucher_chain_tail_and_bounds() {
    let pool = connect_test_db().await;

    let suffix = format!("ct{}", std::process::id());
    let (pool_product, line) = seed_capacity_row(&pool, &suffix, 100.0, 100.0).await;

    let mut tx = pool.begin().await.expect("begin");

    // 1. 首笔 OUT 40：无链（退化）→ cur=mark=100 → after=60（min=0/max=100 内）→ Applied
    let (_, r1) = insert_and_guard(
        &mut tx,
        &format!("TSP-T{}-OUT1", suffix),
        pool_product,
        line,
        40.0,
        "OUT",
        Some(0.0),
        Some(100.0),
        "test",
    )
    .await;
    assert_eq!(r1, Some(Ok(VoucherApply::Applied)), "首笔 OUT 应通过");
    let mark = stock_mark_tx(&mut tx, pool_product, line)
        .await
        .expect("mark");
    assert!(
        (mark - 60.0).abs() < 1e-9,
        "OUT 40 后可售应=60，实际={mark}"
    );

    // 2. 再 OUT 70：链尾 balance=60 → after=-10 < min=0 → Err（防负库存）
    let (_, r2) = insert_and_guard(
        &mut tx,
        &format!("TSP-T{}-OUT2", suffix),
        pool_product,
        line,
        70.0,
        "OUT",
        Some(0.0),
        Some(100.0),
        "test",
    )
    .await;
    assert!(matches!(r2, Some(Err(_))), "链尾判定：after<0 应拒绝");

    // 3. IN 30：链尾 balance=60 → after=90 ≤ 100 → Applied
    let (_, r3) = insert_and_guard(
        &mut tx,
        &format!("TSP-T{}-IN1", suffix),
        pool_product,
        line,
        30.0,
        "IN",
        None,
        Some(100.0),
        "test",
    )
    .await;
    assert_eq!(r3, Some(Ok(VoucherApply::Applied)), "IN 30 应通过");
    let mark3 = stock_mark_tx(&mut tx, pool_product, line)
        .await
        .expect("mark");
    assert!(
        (mark3 - 90.0).abs() < 1e-9,
        "IN 30 后可售应=90，实际={mark3}"
    );

    // 4. 再 IN 40：链尾 balance=90 → after=130 > max=100 → Err（跨 action 双回补拦截）
    let (_, r4) = insert_and_guard(
        &mut tx,
        &format!("TSP-T{}-IN2", suffix),
        pool_product,
        line,
        40.0,
        "IN",
        None,
        Some(100.0),
        "test",
    )
    .await;
    assert!(
        matches!(r4, Some(Err(_))),
        "链尾判定：after>max 应拒绝（重复回补）"
    );

    tx.rollback().await.expect("rollback");
}

#[tokio::test]
#[ignore = "需 DATABASE_URL 测试库"]
async fn guarded_voucher_code_idempotent_replay() {
    let pool = connect_test_db().await;

    let suffix = format!("rp{}", std::process::id());
    let (pool_product, line) = seed_capacity_row(&pool, &suffix, 100.0, 50.0).await;
    let code = format!("TSP-T{}-REPLAY", suffix);

    // 第一次：Applied
    let mut tx1 = pool.begin().await.expect("begin");
    let (_, r1) = insert_and_guard(
        &mut tx1,
        &code,
        pool_product,
        line,
        20.0,
        "IN",
        None,
        Some(100.0),
        "test",
    )
    .await;
    assert_eq!(r1, Some(Ok(VoucherApply::Applied)), "首次应 Applied");
    tx1.commit().await.expect("commit");

    // 第二次（同 code 重放）：唯一索引硬拦截（ON CONFLICT DO NOTHING → 无返回行），不物化
    let mut tx2 = pool.begin().await.expect("begin");
    let (v2, r2) = insert_and_guard(
        &mut tx2,
        &code,
        pool_product,
        line,
        20.0,
        "IN",
        None,
        Some(100.0),
        "test",
    )
    .await;
    assert!(v2.is_none(), "重放应被唯一索引拦截（无凭证行）");
    assert!(r2.is_none(), "重放不应走守卫原语");
    tx2.commit().await.expect("commit");

    // 断言：同 code 未删除凭证仅 1 张；mark 仅 +20（=70）
    let live: i64 = sqlx::query_scalar(
        r#"SELECT COUNT(*) FROM isahl."zc_id_stat-tsp-voucher"
           WHERE code = $1 AND deleted_at IS NULL"#,
    )
    .bind(&code)
    .fetch_one(&pool)
    .await
    .expect("live count");
    assert_eq!(live, 1, "同 code 未删除凭证应仅 1 张");
    let mut conn = pool.acquire().await.unwrap();
    let mark = stock_mark_tx(&mut conn, pool_product, line)
        .await
        .expect("mark");
    assert!(
        (mark - 70.0).abs() < 1e-9,
        "重放不物化：可售应=70，实际={mark}"
    );
}

#[tokio::test]
#[ignore = "需 DATABASE_URL 测试库"]
async fn guarded_voucher_external_null_balance_fallback() {
    let pool = connect_test_db().await;

    let suffix = format!("ext{}", std::process::id());
    let (pool_product, line) = seed_capacity_row(&pool, &suffix, 100.0, 100.0).await;

    // 外源凭证：直插 tsp 叶表，无 balance 回填（qk_pre_balance/qk_balance 恒 NULL）
    let weight_scalar: i64 = sqlx::query_scalar(
        r#"INSERT INTO "isahl"."zc_id_scal-common" (id, code, notice, mark, created_by_id)
           VALUES (isahl.gen_next_uid(554), $1, '外源 15', 15::numeric, 1) RETURNING id"#,
    )
    .bind(format!("WT-T{}-EXT", suffix))
    .fetch_one(&pool)
    .await
    .expect("ext scalar");
    // 坐标三元组（§6.12 声明即必须）：值经 ontology_binding 解析 code→ZUID，禁硬编码 ZUID
    let (dk_scene, dk_factor, dk_function) =
        ontology_binding::resolve(&pool, ("GC", "FJA", "↓_BE"))
            .await
            .expect("resolve dk coords");
    let title_col = trigger_registry::stock_materialization::voucher_title_column(&pool)
        .await
        .expect("「物」列探测");
    let ext_sql = DynamicSql::build(
        r#"INSERT INTO "isahl"."zc_id_stat-tsp-voucher"
           (id, code, notice, {}, "fk_obj-storage", qk_income, created_by_id,
            dk_scene, dk_factor, dk_function)
           VALUES (isahl.gen_next_zuid(), $1, '外源导入', $2, $3, $4, 1, $5, $6, $7)"#,
        &[SqlPart::Ident(
            Ident::parse(title_col).expect("title column"),
        )],
    )
    .expect("assemble external voucher insert sql");
    sqlx::query(ext_sql.sql_safe())
        .bind(format!("EXT-T{}-1", suffix))
        .bind(pool_product)
        .bind(line)
        .bind(weight_scalar)
        .bind(dk_scene)
        .bind(dk_factor)
        .bind(dk_function)
        .execute(&pool)
        .await
        .expect("external voucher");

    // 守卫原语：链尾应为 NULL（外源凭证无 balance）→ 退化 mark 兜底（mark=100）
    // IN 10 → after=110 > max=100 → Err（退化分支同样过边界）
    let mut tx = pool.begin().await.expect("begin");
    let (_, r1) = insert_and_guard(
        &mut tx,
        &format!("TSP-T{}-EXT-IN1", suffix),
        pool_product,
        line,
        10.0,
        "IN",
        None,
        Some(100.0),
        "test",
    )
    .await;
    assert!(
        matches!(r1, Some(Err(_))),
        "退化分支仍应过 __max 边界（外源凭证不计入链）"
    );

    // 再试 IN 5 → after=105 > 100 → 仍 Err
    let (_, r2) = insert_and_guard(
        &mut tx,
        &format!("TSP-T{}-EXT-IN2", suffix),
        pool_product,
        line,
        5.0,
        "IN",
        None,
        Some(100.0),
        "test",
    )
    .await;
    assert!(
        matches!(r2, Some(Err(_))),
        "退化分支 mark 兜底判定：100+5=105 > 100 拒绝"
    );

    tx.rollback().await.expect("rollback");
}

#[tokio::test]
#[ignore = "需 DATABASE_URL 测试库"]
async fn guarded_voucher_concurrent_same_code_single_materialization() {
    let pool = connect_test_db().await;
    ensure_voucher_idempotency(&pool).await.expect("ensure idx");

    let suffix = format!("cc{}", std::process::id());
    let (pool_product, line) = seed_capacity_row(&pool, &suffix, 100.0, 50.0).await;
    let code = format!("TSP-T{}-CONC", suffix);

    // 两个并发事务：同 code IN 20，各自 INSERT（ON CONFLICT）后命中者走守卫原语
    let pool2 = pool.clone();
    let (ra, rb) = tokio::join!(
        async {
            let mut tx = pool.begin().await.expect("begin a");
            let (_, r) = insert_and_guard(
                &mut tx,
                &code,
                pool_product,
                line,
                20.0,
                "IN",
                None,
                Some(100.0),
                "test",
            )
            .await;
            tx.commit().await.expect("commit a");
            (r,)
        },
        async {
            let mut tx = pool2.begin().await.expect("begin b");
            let (_, r) = insert_and_guard(
                &mut tx,
                &code,
                pool_product,
                line,
                20.0,
                "IN",
                None,
                Some(100.0),
                "test",
            )
            .await;
            tx.commit().await.expect("commit b");
            (r,)
        }
    );

    let applied = [ra.0.as_ref(), rb.0.as_ref()]
        .iter()
        .filter(|r| matches!(r, Some(Ok(VoucherApply::Applied))))
        .count();
    let skipped = [ra.0.as_ref(), rb.0.as_ref()]
        .iter()
        .filter(|r| r.is_none())
        .count();
    assert_eq!(applied, 1, "并发同 code 应恰好 1 次物化");
    assert_eq!(
        skipped, 1,
        "并发同 code 应恰好 1 次幂等跳过（唯一索引拦截）"
    );

    let live: i64 = sqlx::query_scalar(
        r#"SELECT COUNT(*) FROM isahl."zc_id_stat-tsp-voucher"
           WHERE code = $1 AND deleted_at IS NULL"#,
    )
    .bind(&code)
    .fetch_one(&pool)
    .await
    .expect("live count");
    assert_eq!(live, 1, "并发后同 code 未删除凭证应仅 1 张");
    let mut conn = pool.acquire().await.unwrap();
    let mark = stock_mark_tx(&mut conn, pool_product, line)
        .await
        .expect("mark");
    assert!(
        (mark - 70.0).abs() < 1e-9,
        "并发单物化：可售应=70，实际={mark}"
    );
}

#[tokio::test]
#[ignore = "需 DATABASE_URL 测试库"]
async fn voucher_idempotency_index_self_heals() {
    let pool = connect_test_db().await;

    // 清理（模拟缺失状态）
    for idx in [
        "uq_zc_id_stat-tsp-voucher_code_active",
        "uq_zc_id_stat-com-voucher_code_active",
    ] {
        let drop_sql = DynamicSql::build(
            "DROP INDEX IF EXISTS isahl.{}",
            &[SqlPart::Ident(Ident::parse(idx).expect("index name"))],
        )
        .expect("assemble drop index sql");
        sqlx::query(drop_sql.sql_safe())
            .execute(&pool)
            .await
            .expect("drop index");
    }

    // 首次：创建
    ensure_voucher_idempotency(&pool).await.expect("ensure 1");
    let exists: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM pg_indexes WHERE schemaname = 'isahl' AND indexname = $1)",
    )
    .bind("uq_zc_id_stat-tsp-voucher_code_active")
    .fetch_one(&pool)
    .await
    .expect("index exists");
    assert!(exists, "自愈后 tsp 唯一索引应就绪");

    // 幂等：再次调用零副作用
    ensure_voucher_idempotency(&pool).await.expect("ensure 2");
    let count: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM pg_indexes WHERE schemaname = 'isahl' AND indexname LIKE 'uq_zc_id_stat-%_code_active'",
    )
    .fetch_one(&pool)
    .await
    .expect("index count");
    assert_eq!(count, 2, "幂等调用不应重复创建");
}

/// 链起点期初余额=0：首笔 IN 凭证（无前置凭证）→ qk_pre_balance 标量 mark 为 0
/// （账本语义：期初余额默认 0，非反推 before = after − income + outgo 产生负值）
#[tokio::test]
async fn chain_start_opening_balance_zero() {
    let pool = common::testing::connect_test_db().await;
    ensure_voucher_idempotency(&pool)
        .await
        .expect("ensure idempotency indexes");
    let (pool_product, line) = seed_capacity_row(&pool, "chain-start", 100.0, 0.0).await;

    let mut tx = pool.begin().await.expect("tx");
    let (voucher_id, guard_result) = insert_and_guard(
        &mut tx,
        "t-chain-start-1",
        pool_product,
        line,
        100.0,
        "IN",
        None,
        None,
        "chain-start",
    )
    .await;
    tx.commit().await.expect("commit");

    let vid = voucher_id.expect("voucher created");
    guard_result.expect("guard applied").expect("applied ok");

    // 期初余额（qk_pre_balance）标量 mark 应为 0（链起点默认），期末（qk_balance）= 100
    let (pre, bal): (Option<f64>, Option<f64>) = sqlx::query_as(
        r#"SELECT (SELECT sm.mark::float8 FROM isahl."zc_id_scale" sm WHERE sm.id = v.qk_pre_balance),
                  (SELECT sm.mark::float8 FROM isahl."zc_id_scale" sm WHERE sm.id = v.qk_balance)
           FROM isahl."zc_id_stat-sto-voucher" v WHERE v.id = $1"#,
    )
    .bind(vid)
    .fetch_one(&pool)
    .await
    .expect("balances");
    assert_eq!(
        pre,
        Some(0.0),
        "链起点期初余额应为 0（账本默认），而非反推负值"
    );
    assert_eq!(bal, Some(100.0), "首笔入账期末余额 = income");

    // cleanup
    sqlx::query(r#"DELETE FROM isahl."zc_id_stat-sto-voucher" WHERE id = $1"#)
        .bind(vid)
        .execute(&pool)
        .await
        .ok();
    sqlx::query(r#"DELETE FROM isahl."zc_id_prod-payload_rr_stor-container" WHERE ref_left = $1"#)
        .bind(pool_product)
        .execute(&pool)
        .await
        .ok();
}

/// 事务内 MV 刷新失败 MUST 回滚到 savepoint 并仅 warn，外层业务事务仍可提交
/// （真实负例：另一会话持有共享 mv_inventory 刷新 advisory lock + statement_timeout 迫使
/// 守卫刷新块等待超时（57014）；无 savepoint 会毒化事务导致 commit 失败）。
/// 无需 DROP/DDL 场景（ensure 幂等），常规运行而非 `#[ignore]`。
#[tokio::test]
async fn guarded_voucher_refresh_failure_does_not_poison_transaction() {
    let pool = connect_test_db().await;
    ensure_voucher_idempotency(&pool).await.expect("ensure idx");
    trigger_registry::stock_materialization::ensure_mv_inventory(&pool)
        .await
        .expect("ensure mv_inventory");
    let missing = trigger_registry::stock_materialization::mv_inventory_missing_base_columns(&pool)
        .await
        .expect("base columns");
    let exists: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM pg_matviews WHERE schemaname = 'isahl' AND matviewname = 'mv_inventory')",
    )
    .fetch_one(&pool)
    .await
    .expect("mv exists");
    if !missing.is_empty() || !exists {
        eprintln!("skipped: mv_inventory 降级未建（missing={missing:?}, exists={exists}）");
        return;
    }
    let populated: bool = sqlx::query_scalar(
        "SELECT ispopulated FROM pg_matviews WHERE schemaname = 'isahl' AND matviewname = 'mv_inventory'",
    )
    .fetch_one(&pool)
    .await
    .expect("mv populated");
    assert!(populated, "mv_inventory must be populated after ensure");

    let suffix = format!("sp{}", std::process::id());
    let (pool_product, line) = seed_capacity_row(&pool, &suffix, 100.0, 100.0).await;
    trigger_registry::mv_refinement::refresh_mv_inventory_scheduled(&pool)
        .await
        .expect("initial scheduled refresh");
    let before: f64 = sqlx::query_scalar(
        "SELECT qty::float8 FROM isahl.mv_inventory WHERE production_id = $1 AND storage_id = $2",
    )
    .bind(pool_product)
    .bind(line)
    .fetch_one(&pool)
    .await
    .expect("seeded mv row");
    assert!((before - 100.0).abs() < 1e-9, "initial mv qty {before}");

    // 另一物理连接持共享 mv_inventory 刷新会话锁 ⇒ 守卫事务内刷新块阻塞直至 statement_timeout；
    // 独立连接在函数结束时关闭，会话锁随连接释放（不污染池）。
    let mut blocker = pool
        .acquire()
        .await
        .expect("acquire blocker connection")
        .detach();
    sqlx::query("SELECT pg_advisory_lock(hashtext($1))")
        .bind("isahl.mv_inventory:refresh")
        .execute(&mut blocker)
        .await
        .expect("hold mv_inventory refresh lock");
    let code = format!("TSP-T{}-SAVEPOINT", suffix);
    let mut tx = pool.begin().await.expect("begin business tx");
    sqlx::query("SET LOCAL statement_timeout = '500ms'")
        .execute(&mut *tx)
        .await
        .expect("set statement_timeout");
    let (voucher_id, guard_result) = insert_and_guard(
        &mut tx,
        &code,
        pool_product,
        line,
        20.0,
        "OUT",
        Some(0.0),
        Some(100.0),
        "savepoint-negative",
    )
    .await;
    tx.commit()
        .await
        .expect("outer business tx must commit after refresh failure");
    drop(blocker);

    let voucher_id = voucher_id.expect("voucher inserted");
    assert_eq!(
        guard_result,
        Some(Ok(VoucherApply::Applied)),
        "guard must still apply materialization after refresh failure"
    );
    let persisted: i64 = sqlx::query_scalar(
        r#"SELECT COUNT(*) FROM isahl."zc_id_stat-tsp-voucher" WHERE id = $1 AND deleted_at IS NULL"#,
    )
    .bind(voucher_id)
    .fetch_one(&pool)
    .await
    .expect("voucher persisted");
    assert_eq!(persisted, 1, "voucher row must be committed");
    let mut conn = pool.acquire().await.expect("acquire mark conn");
    let mark = stock_mark_tx(&mut conn, pool_product, line)
        .await
        .expect("mark");
    assert!(
        (mark - 80.0).abs() < 1e-9,
        "mark after OUT 20 must be 80, got {mark}"
    );
    let stale: f64 = sqlx::query_scalar(
        "SELECT qty::float8 FROM isahl.mv_inventory WHERE production_id = $1 AND storage_id = $2",
    )
    .bind(pool_product)
    .bind(line)
    .fetch_one(&pool)
    .await
    .expect("stale mv qty");
    assert!(
        (stale - 100.0).abs() < 1e-9,
        "failed refresh must leave previous MV snapshot, got {stale}"
    );
    trigger_registry::mv_refinement::refresh_mv_inventory_scheduled(&pool)
        .await
        .expect("scheduled recovery refresh");
    let recovered: f64 = sqlx::query_scalar(
        "SELECT qty::float8 FROM isahl.mv_inventory WHERE production_id = $1 AND storage_id = $2",
    )
    .bind(pool_product)
    .bind(line)
    .fetch_one(&pool)
    .await
    .expect("recovered mv qty");
    assert!(
        (recovered - 80.0).abs() < 1e-9,
        "scheduled refresh must heal MV to 80, got {recovered}"
    );

    sqlx::query(r#"DELETE FROM isahl."zc_id_stat-tsp-voucher" WHERE id = $1"#)
        .bind(voucher_id)
        .execute(&pool)
        .await
        .ok();
}
