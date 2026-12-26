//! 系统消息写路径（`zc_id_msgs-system` 叶表）
//!
//! 迁移自 Gateway `notification/db_messaging.rs`：消息落库与广播属模型级语义
//! （表族 + 坐标三元组 `JB`/`GHC`/`↓_KC`），在此单源；Gateway 只做投递编排与日志。

use sqlx::PgPool;

/// 落库一条系统消息（可选线程 + 受益用户数组）。
pub async fn store_system_message(
    pool: &PgPool,
    notice: &str,
    comments: &str,
    created_by_id: i64,
    benefit_users: &[i64],
    thread_id: Option<i64>,
) -> Result<(), sqlx::Error> {
    let (dk_scene, dk_factor, dk_function) =
        ontology_binding::resolve(pool, ("JB", "GHC", "↓_KC")).await?;
    sqlx::query(
        r#"
        INSERT INTO isahl."zc_id_msgs-system" (notice, comments, created_by_id, ak_benefit_user, fk_thread, deleted_at, dk_scene, dk_factor, dk_function)
        VALUES ($1, $2, $3, $4, $5, NULL, $6, $7, $8)
        "#,
    )
    .bind(notice)
    .bind(comments)
    .bind(created_by_id)
    .bind(benefit_users)
    .bind(thread_id)
    .bind(dk_scene)
    .bind(dk_factor)
    .bind(dk_function)
    .execute(pool)
    .await
    .map(|_| ())
}

/// 广播到指定用户集（`unnest` 展开，单语句）；返回实际写入行数。
pub async fn broadcast_system_message(
    pool: &PgPool,
    from: u64,
    content: &str,
    user_ids: &[i64],
) -> Result<u64, sqlx::Error> {
    let (dk_scene, dk_factor, dk_function) =
        ontology_binding::resolve(pool, ("JB", "GHC", "↓_KC")).await?;
    sqlx::query(
        r#"
        INSERT INTO isahl."zc_id_msgs-system" (notice, comments, created_by_id, ak_benefit_user, deleted_at, dk_scene, dk_factor, dk_function)
        SELECT $1, $2, $3, ARRAY[uid], NULL, $5, $6, $7
        FROM unnest($4::bigint[]) AS uid
        "#,
    )
    .bind(content)
    .bind(content)
    .bind(from as i64)
    .bind(user_ids)
    .bind(dk_scene)
    .bind(dk_factor)
    .bind(dk_function)
    .execute(pool)
    .await
    .map(|r| r.rows_affected())
}
