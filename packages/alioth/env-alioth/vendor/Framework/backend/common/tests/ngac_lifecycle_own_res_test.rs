//! `isahl_auth.lifecycle_own_res(p_id, p_table)` 表参安全契约测试
//! （change `fix-ngac-ownership-table-scan`）。
//!
//! 口径：`DATABASE_URL` 指向 `*_test` 测试库（`connect_test_db` 守门）+ `--ignored`。
//! 夹具自建自清（前缀 `zz-own-lor`）。
//!
//! 契约：
//! - 合法继承族表（`zc_id_subj-position`）⇒ 单表点查命中该行；
//! - `p_table = NULL` / 非法表名 / 不存在表 / 族外表（`zc_id_category`）⇒ **空集**且不报错
//!   ——MUST NOT 回退查询 `isahl.zc_id_lifecycle` 全继承族（1482 子表 Append）；
//! - `p_id = 0`（集合级哨兵）⇒ 空集（即使表合法）。

use sqlx::PgPool;

const NOTICE_PREFIX: &str = "zz-own-lor";

async fn open_test_pool() -> Option<PgPool> {
    let url = std::env::var("DATABASE_URL").ok().filter(|s| !s.is_empty());
    if url.is_none() {
        eprintln!("skipped: DATABASE_URL 未设置");
        return None;
    }
    Some(common::testing::connect_test_db().await)
}

async fn cleanup(pool: &PgPool) {
    let pattern = format!("{NOTICE_PREFIX}%");
    let _ = ::common::testing::cleanup_exec!(
        pool,
        r#"DELETE FROM isahl."zc_id_subj-position" WHERE notice LIKE $1"#,
        &pattern
    );
    let _ = ::common::testing::cleanup_exec!(
        pool,
        "DELETE FROM isahl_auth.auth_users WHERE username LIKE $1",
        &pattern
    );
}

async fn own_res_ids(pool: &PgPool, id: i64, table: Option<&str>) -> Vec<i64> {
    sqlx::query_scalar::<_, i64>("SELECT created_by_id FROM isahl_auth.lifecycle_own_res($1, $2)")
        .bind(id)
        .bind(table)
        .fetch_all(pool)
        .await
        .expect("lifecycle_own_res query must not fail")
}

#[tokio::test]
#[ignore = "需 DATABASE_URL 测试库"]
async fn lifecycle_own_res_single_table_hit_and_fail_closed_on_missing_or_non_family() {
    let Some(pool) = open_test_pool().await else {
        return;
    };
    cleanup(&pool).await;

    let user_id: i64 =
        sqlx::query_scalar("INSERT INTO isahl_auth.auth_users (username) VALUES ($1) RETURNING id")
            .bind(format!("{NOTICE_PREFIX}-user"))
            .fetch_one(&pool)
            .await
            .expect("insert user");
    let (dk_scene, dk_factor, dk_function) =
        ontology_binding::resolve(&pool, ("TX", "FJA", "↓_GG"))
            .await
            .expect("resolve position coords");
    let row_id: i64 = sqlx::query_scalar(
        "INSERT INTO isahl.\"zc_id_subj-position\" \
         (notice, created_by_id, updated_by_id, dk_scene, dk_factor, dk_function) \
         VALUES ($1, $2, $2, $3, $4, $5) RETURNING id",
    )
    .bind(format!("{NOTICE_PREFIX}-row"))
    .bind(user_id)
    .bind(dk_scene)
    .bind(dk_factor)
    .bind(dk_function)
    .fetch_one(&pool)
    .await
    .expect("insert lifecycle row");

    // ① 合法继承族表 ⇒ 单表点查命中
    assert_eq!(
        own_res_ids(&pool, row_id, Some("zc_id_subj-position")).await,
        vec![user_id],
        "合法表 MUST 命中该行 created_by_id"
    );

    // ② 表缺失/非法/不存在/族外表/集合级哨兵 ⇒ 空集（且不得抛错）
    for (label, id, table) in [
        ("p_table=NULL", row_id, None),
        ("表名非法", row_id, Some("meta_collections")),
        ("表名正则合法但族外", row_id, Some("zc_id_category")),
        ("表不存在", row_id, Some("zc_id_zz_own_lor_missing")),
        ("p_id=0 集合级哨兵", 0, Some("zc_id_subj-position")),
    ] {
        assert!(
            own_res_ids(&pool, id, table).await.is_empty(),
            "{label} MUST 返回空集（fail-closed，不回退全继承族扫描）"
        );
    }

    cleanup(&pool).await;
}
