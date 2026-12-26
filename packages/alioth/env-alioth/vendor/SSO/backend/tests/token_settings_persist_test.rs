//! `auth::token_ttl::persist` 的 INSERT / UPDATE / 软删归因回归。
//!
//! 覆盖点：
//! - 无行时 INSERT（id 用表默认值，不硬编码）成功；
//! - 同一 code 再次写入走 UPDATE（复用行 id）；
//! - `clear_persisted` 回填 `updated_by_id = 操作者`。
//!
//! 用硬删清理测试行，避免在测试库留软删残留（生产路径只软删）。

use gateway_sso::auth::token_ttl;
use sqlx::PgPool;

async fn actor_id(pool: &PgPool) -> i64 {
    sqlx::query_scalar("SELECT id FROM isahl_auth.auth_users ORDER BY id LIMIT 1")
        .fetch_optional(pool)
        .await
        .expect("read actor")
        .unwrap_or(1)
}

async fn hard_delete(pool: &PgPool, code: &str) {
    sqlx::query(r#"DELETE FROM isahl."zc_id_prot-env_config" WHERE code = $1"#)
        .bind(code)
        .execute(pool)
        .await
        .expect("hard delete token settings row");
}

#[tokio::test]
async fn persist_insert_update_and_clear_attribution() {
    let pool = common::testing::connect_test_db().await;
    let code = token_ttl::CONFIG_CODE;
    let actor = actor_id(&pool).await;
    hard_delete(&pool, code).await;

    let inserted = token_ttl::persist(&pool, actor, 1800, 604_800)
        .await
        .expect("insert token settings");
    assert!(inserted.created, "无行时 MUST 走 INSERT");
    assert!(inserted.id > 0, "INSERT MUST 使用表默认 id");

    let (id, access, refresh, created_by, updated_by): (
        i64,
        Option<i64>,
        Option<i64>,
        Option<i64>,
        Option<i64>,
    ) = sqlx::query_as(
        r#"SELECT id,
                  (settings->>'access_ttl_secs')::bigint,
                  (settings->>'refresh_ttl_secs')::bigint,
                  created_by_id,
                  updated_by_id
             FROM isahl."zc_id_prot-env_config"
            WHERE code = $1 AND deleted_at IS NULL"#,
    )
    .bind(code)
    .fetch_one(&pool)
    .await
    .expect("read inserted row");
    assert_eq!(id, inserted.id);
    assert_eq!(access, Some(1800));
    assert_eq!(refresh, Some(604_800));
    assert_eq!(created_by, Some(actor));
    assert_eq!(updated_by, Some(actor));

    let updated = token_ttl::persist(&pool, actor, 2400, 604_800)
        .await
        .expect("update token settings");
    assert!(!updated.created, "已有行 MUST 走 UPDATE");
    assert_eq!(updated.id, inserted.id, "UPDATE MUST 复用原行 id");

    let rows = token_ttl::clear_persisted(&pool, actor)
        .await
        .expect("clear token settings");
    assert_eq!(rows, 1);

    let (deleted, updated_by): (bool, Option<i64>) = sqlx::query_as(
        r#"SELECT deleted_at IS NOT NULL, updated_by_id
             FROM isahl."zc_id_prot-env_config"
            WHERE id = $1"#,
    )
    .bind(inserted.id)
    .fetch_one(&pool)
    .await
    .expect("read cleared row");
    assert!(deleted, "clear MUST 软删行");
    assert_eq!(updated_by, Some(actor), "clear MUST 回填操作者");

    hard_delete(&pool, code).await;
}
