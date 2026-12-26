//! 标准→公式绑定：`ref_right` 类型判定 + 每种公式类型唯一生效（`is_active`）。
//!
//! 覆盖 change `fix-formula-binding-single-active` 的三条不变量：
//! ① 同 `ref_left` 同公式叶类型第二条绑定 ⇒ 第一条失效（`is_active = FALSE`）；
//! ② 不同类型（计费 vs 映射）并存互不排斥；
//! ③ `ref_right` 非存活公式行 ⇒ 写件 fail-closed（不落桥行）。
//!
//! Run with:
//!   TEST_DATABASE_URL=postgres://isahl@localhost:5432/aliothstudio_test \
//!   cargo test -p common --test formula_binding_test

use common::error::AliothError;
use common::formula_binding::{bind_formula_active_tx, formula_leaf_type};
use common::testing::{connect_test_db, setup_test_schema_light};
use sqlx::PgPool;

fn unique_code(tag: &str) -> String {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    format!(
        "ZZ-FB-{tag}-{}-{}",
        std::process::id(),
        nanos % 1_000_000_000
    )
}

const CLEANUP_SQL: &[&str] = &[
    r#"DELETE FROM isahl."zc_id_standard_r_formula"
        WHERE ref_left IN (SELECT id FROM isahl."zc_id_stan-operation" WHERE code LIKE $1)"#,
    r#"DELETE FROM isahl."zc_id_form-billing" WHERE code LIKE $1"#,
    r#"DELETE FROM isahl."zc_id_form-mapping" WHERE code LIKE $1"#,
    r#"DELETE FROM isahl."zc_id_stan-operation" WHERE code LIKE $1"#,
];

async fn cleanup(pool: &PgPool, code: &str) {
    let _ = common::testing::cleanup_run_plan(pool, code, CLEANUP_SQL, &[], &[]).await;
}

async fn active_bindings(pool: &PgPool, standard_id: i64) -> Vec<i64> {
    sqlx::query_scalar(
        r#"SELECT ref_right FROM isahl."zc_id_standard_r_formula"
            WHERE ref_left = $1 AND deleted_at IS NULL AND is_active = TRUE
            ORDER BY ref_right"#,
    )
    .bind(standard_id)
    .fetch_all(pool)
    .await
    .expect("读生效绑定")
}

#[tokio::test]
async fn type_scoped_single_active() {
    let pool = connect_test_db().await;
    setup_test_schema_light(&pool).await.unwrap();
    let code = unique_code("std");

    let (dk_scene, dk_factor, dk_function) =
        ontology_binding::resolve(&pool, ("JE", "FBA", "↓_AB"))
            .await
            .expect("resolve standard coords");
    assert!(
        dk_scene.is_some() && dk_factor.is_some() && dk_function.is_some(),
        "标准族坐标（JE/FBA/↓_AB）未解析"
    );
    let standard_id: i64 = sqlx::query_scalar(
        r#"INSERT INTO isahl."zc_id_stan-operation"
               (notice, code, dk_scene, dk_factor, dk_function)
           VALUES ($1, $1, $2, $3, $4) RETURNING id"#,
    )
    .bind(&code)
    .bind(dk_scene)
    .bind(dk_factor)
    .bind(dk_function)
    .fetch_one(&pool)
    .await
    .expect("fixture standard");

    let billing_a: i64 = sqlx::query_scalar(
        r#"INSERT INTO isahl."zc_id_form-billing" (notice, code, expression, active, context)
           VALUES ($1, $2, 'min(out_qty, in_qty)', true, '{"engine":"rhai"}'::jsonb) RETURNING id"#,
    )
    .bind(format!("{code}-billing-a"))
    .bind(format!("{code}-billing-a"))
    .fetch_one(&pool)
    .await
    .expect("fixture billing A");
    let billing_b: i64 = sqlx::query_scalar(
        r#"INSERT INTO isahl."zc_id_form-billing" (notice, code, expression, active, context)
           VALUES ($1, $2, 'max(out_qty, in_qty)', true, '{"engine":"rhai"}'::jsonb) RETURNING id"#,
    )
    .bind(format!("{code}-billing-b"))
    .bind(format!("{code}-billing-b"))
    .fetch_one(&pool)
    .await
    .expect("fixture billing B");
    let mapping: i64 = sqlx::query_scalar(
        r#"INSERT INTO isahl."zc_id_form-mapping" (notice, code, expression, active, context)
           VALUES ($1, $2, 'cursor < maxIter', true, '{"engine":"rhai"}'::jsonb) RETURNING id"#,
    )
    .bind(format!("{code}-mapping"))
    .bind(format!("{code}-mapping"))
    .fetch_one(&pool)
    .await
    .expect("fixture mapping");

    // ① 类型判定 = 物理叶表
    let mut conn = pool.acquire().await.unwrap();
    assert_eq!(
        formula_leaf_type(&mut conn, billing_a)
            .await
            .unwrap()
            .as_deref(),
        Some("zc_id_form-billing")
    );
    drop(conn);

    // ② 绑定计费 A → 生效
    let mut conn = pool.acquire().await.unwrap();
    let kind = bind_formula_active_tx(&mut conn, standard_id, billing_a, 1)
        .await
        .expect("bind billing A");
    assert_eq!(kind, "zc_id_form-billing");
    drop(conn);
    assert_eq!(active_bindings(&pool, standard_id).await, vec![billing_a]);

    // ③ 绑定映射 → 异类型并存
    let mut conn = pool.acquire().await.unwrap();
    bind_formula_active_tx(&mut conn, standard_id, mapping, 1)
        .await
        .expect("bind mapping");
    drop(conn);
    let mut expected = vec![billing_a, mapping];
    expected.sort_unstable();
    assert_eq!(active_bindings(&pool, standard_id).await, expected);

    // ④ 绑定计费 B → 计费 A 失效，映射仍生效（同类型唯一、异类型并存）
    let mut conn = pool.acquire().await.unwrap();
    bind_formula_active_tx(&mut conn, standard_id, billing_b, 1)
        .await
        .expect("bind billing B");
    drop(conn);
    let mut expected = vec![billing_b, mapping];
    expected.sort_unstable();
    assert_eq!(active_bindings(&pool, standard_id).await, expected);
    let billing_a_active: bool = sqlx::query_scalar(
        r#"SELECT is_active FROM isahl."zc_id_standard_r_formula"
            WHERE ref_left = $1 AND ref_right = $2 AND deleted_at IS NULL"#,
    )
    .bind(standard_id)
    .bind(billing_a)
    .fetch_one(&pool)
    .await
    .expect("读计费 A 绑定");
    assert!(!billing_a_active, "同类型旧绑定 MUST 失效");

    // ⑤ 幂等重绑：不新增桥行
    let before: i64 = sqlx::query_scalar(
        r#"SELECT count(*) FROM isahl."zc_id_standard_r_formula"
            WHERE ref_left = $1 AND deleted_at IS NULL"#,
    )
    .bind(standard_id)
    .fetch_one(&pool)
    .await
    .unwrap();
    let mut conn = pool.acquire().await.unwrap();
    bind_formula_active_tx(&mut conn, standard_id, billing_b, 1)
        .await
        .expect("rebind billing B");
    drop(conn);
    let after: i64 = sqlx::query_scalar(
        r#"SELECT count(*) FROM isahl."zc_id_standard_r_formula"
            WHERE ref_left = $1 AND deleted_at IS NULL"#,
    )
    .bind(standard_id)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(before, after, "重复绑定 MUST 复用既有桥行");

    // ⑥ 非公式 ref_right ⇒ fail-closed（不落桥行）
    let mut conn = pool.acquire().await.unwrap();
    let err = bind_formula_active_tx(&mut conn, standard_id, standard_id, 1)
        .await
        .expect_err("非公式引用 MUST 拒绝");
    drop(conn);
    assert!(
        matches!(err, AliothError::Validation { ref field, .. } if field == "ref_right"),
        "应为 ref_right 验证错误：{err:?}"
    );

    cleanup(&pool, &code).await;
}
