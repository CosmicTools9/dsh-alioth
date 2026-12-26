//! 主状态写唯一实现（restore-aware upsert）集成测试。
//!
//! 背景（2026-11-11 WZ 实测）：`zc_id_lifecycle_r_primary-status` 的 `ref_left`
//! 全表唯一——软删行仍占键位。裸 INSERT 在「曾撤销过状态」的实体上必撞
//! `..._ref_left_key`（unique violation），表现为重试/重设状态 500。
//! `upsert_primary_status*` 契约：无行插入、有行（含软删）复用并复活。

use common::testing::connect_test_db;
use crud::audit_outbox::{upsert_primary_status, upsert_primary_status_tx};
use sqlx::PgPool;

fn notice(tag: &str) -> String {
    format!(
        "ps-upsert-{}-{}",
        tag,
        chrono::Utc::now().timestamp_nanos_opt().unwrap_or(0)
    )
}

/// status 真叶 `zc_id_stus-approve`（flag 非空且无默认，取枚举中位态）。
async fn insert_status(pool: &PgPool, notice: &str) -> i64 {
    sqlx::query_scalar::<_, i64>(
        r#"INSERT INTO isahl."zc_id_stus-approve" (notice, flag) VALUES ($1, 'doing') RETURNING id"#,
    )
    .bind(notice)
    .fetch_one(pool)
    .await
    .expect("insert status")
}

/// lifecycle 真叶 `zc_id_appr-authorization`（坐标三元组声明即必须）。
async fn insert_lifecycle(pool: &PgPool, notice: &str) -> i64 {
    let (dk_scene, dk_factor, dk_function) = ontology_binding::resolve(pool, ("JC", "FTA", "↑_NA"))
        .await
        .expect("resolve lifecycle coords");
    sqlx::query_scalar::<_, i64>(
        r#"INSERT INTO isahl."zc_id_appr-authorization" (notice, dk_scene, dk_factor, dk_function)
           VALUES ($1, $2, $3, $4) RETURNING id"#,
    )
    .bind(notice)
    .bind(dk_scene)
    .bind(dk_factor)
    .bind(dk_function)
    .fetch_one(pool)
    .await
    .expect("insert lifecycle")
}

async fn cleanup(pool: &PgPool, rel_id: i64, lc_id: i64, status_ids: &[i64]) {
    for sid in status_ids {
        ::common::testing::cleanup_exec!(
            pool,
            r#"DELETE FROM isahl."zc_id_status" WHERE id = $1"#,
            sid
        )
        .ok();
    }
    ::common::testing::cleanup_exec!(
        pool,
        r#"DELETE FROM isahl."zc_id_lifecycle" WHERE id = $1"#,
        lc_id
    )
    .ok();
    ::common::testing::cleanup_exec!(
        pool,
        r#"DELETE FROM isahl."zc_id_lifecycle_r_primary-status" WHERE id = $1"#,
        rel_id
    )
    .ok();
}

/// 软删行占位时：upsert 复用同一行复活，且 ref_right 迁移到新状态（无第二条行）。
#[tokio::test]
async fn upsert_revives_soft_deleted_row() {
    let pool = connect_test_db().await;
    let n = notice("revive");
    let status_a = insert_status(&pool, &n).await;
    let status_b = insert_status(&pool, &n).await;
    let lc_id = insert_lifecycle(&pool, &n).await;

    let rel_id: i64 = sqlx::query_scalar(
        r#"INSERT INTO isahl."zc_id_lifecycle_r_primary-status" (notice, ref_left, ref_right)
           VALUES ($1, $2, $3) RETURNING id"#,
    )
    .bind(&n)
    .bind(lc_id)
    .bind(status_a)
    .fetch_one(&pool)
    .await
    .expect("insert bridge row");

    // 软删（= 用户撤销状态的现场）
    sqlx::query(
        r#"UPDATE isahl."zc_id_lifecycle_r_primary-status"
           SET deleted_at = NOW(), deleted_by_id = 1 WHERE id = $1"#,
    )
    .bind(rel_id)
    .execute(&pool)
    .await
    .expect("soft delete bridge row");

    // 重设状态：必须复活原行，而非撞 ref_left 唯一键
    let returned = upsert_primary_status(&pool, lc_id, status_b, None)
        .await
        .expect("upsert must revive, not violate unique");
    assert_eq!(returned, rel_id, "必须复用软删行 id，不新建行");

    let (rows, ref_right, revived): (i64, i64, bool) = sqlx::query_as(
        r#"SELECT COUNT(*) OVER ()::BIGINT,
                  ref_right,
                  (deleted_at IS NULL)
             FROM isahl."zc_id_lifecycle_r_primary-status" WHERE ref_left = $1"#,
    )
    .bind(lc_id)
    .fetch_one(&pool)
    .await
    .expect("read back row");
    assert_eq!(rows, 1, "ref_left 只允许一行（软删行被复用）");
    assert_eq!(ref_right, status_b, "ref_right 必须迁移到新状态");
    assert!(revived, "deleted_at 必须被清空");

    cleanup(&pool, rel_id, lc_id, &[status_a, status_b]).await;
}

/// 活跃行：upsert 原地迁移 ref_right，不产生额外行。
#[tokio::test]
async fn upsert_migrates_active_row() {
    let pool = connect_test_db().await;
    let n = notice("migrate");
    let status_a = insert_status(&pool, &n).await;
    let status_b = insert_status(&pool, &n).await;
    let lc_id = insert_lifecycle(&pool, &n).await;

    let rel_id: i64 = sqlx::query_scalar(
        r#"INSERT INTO isahl."zc_id_lifecycle_r_primary-status" (notice, ref_left, ref_right)
           VALUES ($1, $2, $3) RETURNING id"#,
    )
    .bind(&n)
    .bind(lc_id)
    .bind(status_a)
    .fetch_one(&pool)
    .await
    .expect("insert bridge row");

    let returned = upsert_primary_status(&pool, lc_id, status_b, Some(7))
        .await
        .expect("upsert active row");
    assert_eq!(returned, rel_id);

    let (ref_right, updated_by): (i64, Option<i64>) = sqlx::query_as(
        r#"SELECT ref_right, updated_by_id
             FROM isahl."zc_id_lifecycle_r_primary-status" WHERE id = $1"#,
    )
    .bind(rel_id)
    .fetch_one(&pool)
    .await
    .expect("read back row");
    assert_eq!(ref_right, status_b);
    assert_eq!(updated_by, Some(7), "created_by 透传为 updated_by");

    cleanup(&pool, rel_id, lc_id, &[status_a, status_b]).await;
}

/// tx 版本同样必须复活软删行（事务回滚不得留下半态）。
#[tokio::test]
async fn tx_upsert_revives_soft_deleted_row() {
    let pool = connect_test_db().await;
    let n = notice("tx");
    let status_a = insert_status(&pool, &n).await;
    let lc_id = insert_lifecycle(&pool, &n).await;

    let rel_id: i64 = sqlx::query_scalar(
        r#"INSERT INTO isahl."zc_id_lifecycle_r_primary-status" (notice, ref_left, ref_right)
           VALUES ($1, $2, $3) RETURNING id"#,
    )
    .bind(&n)
    .bind(lc_id)
    .bind(status_a)
    .fetch_one(&pool)
    .await
    .expect("insert bridge row");

    sqlx::query(
        r#"UPDATE isahl."zc_id_lifecycle_r_primary-status"
           SET deleted_at = NOW() WHERE id = $1"#,
    )
    .bind(rel_id)
    .execute(&pool)
    .await
    .expect("soft delete");

    let mut tx = pool.begin().await.expect("begin");
    let returned = upsert_primary_status_tx(&mut tx, lc_id, status_a, None)
        .await
        .expect("tx upsert must revive");
    tx.commit().await.expect("commit");
    assert_eq!(returned, rel_id);

    let revived: bool = sqlx::query_scalar(
        r#"SELECT (deleted_at IS NULL) FROM isahl."zc_id_lifecycle_r_primary-status" WHERE id = $1"#,
    )
    .bind(rel_id)
    .fetch_one(&pool)
    .await
    .expect("read back");
    assert!(revived);

    cleanup(&pool, rel_id, lc_id, &[status_a]).await;
}
