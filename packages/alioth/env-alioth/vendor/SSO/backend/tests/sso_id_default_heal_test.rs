//! id 默认自愈回归（钉住 SSO 登录建会话的 schema 前置）。
//!
//! 背景（2026-10-26 盒上实证）：库被无约束重建后 `CREATE TABLE IF NOT EXISTS` **不会**补既有表的
//! 列默认值 ⇒ `INSERT … RETURNING id` 报 `null value in column "id"`(23502) ⇒
//! `POST /api/auth/login` 建会话 500（前端登不进去）。
//! 原实现把「补默认」并进 1.5 大批次 raw_sql，批次内任一语句失败（如 drop index 被约束持有）
//! 即整批中止 ⇒ 补默认被静默跳过。现独立成 1.55 段，本测试钉住不变量：
//! **ensure 之后，isahl_auth 里不存在「id 为 bigint 且无默认值」的关系**。

use sqlx::PgPool;

async fn test_pool() -> PgPool {
    common::testing::connect_test_db().await
}

#[tokio::test]
async fn id_defaults_healed_after_ensure() {
    let pool = test_pool().await;
    // 进程级 once：测试二进制内首次调用会跑 ensure（含 1.55 id 默认自愈段）
    gateway_sso::ngac::ensure::ensure_ngac_extension_tables(&pool).await;

    let missing: Vec<(String,)> = sqlx::query_as(
        r#"SELECT c.relname::text
             FROM pg_class c
             JOIN pg_namespace n ON n.oid = c.relnamespace
             JOIN pg_attribute a ON a.attrelid = c.oid
                 AND a.attname = 'id' AND NOT a.attisdropped
            WHERE n.nspname = 'isahl_auth'
              AND c.relkind IN ('r', 'p')
              AND format_type(a.atttypid, a.atttypmod) = 'bigint'
              AND NOT EXISTS (
                  SELECT 1 FROM pg_attrdef d
                   WHERE d.adrelid = c.oid AND d.adnum = a.attnum
              )
            ORDER BY 1"#,
    )
    .fetch_all(&pool)
    .await
    .unwrap();
    assert!(
        missing.is_empty(),
        "ensure 后仍存在无默认值的 bigint id 表（INSERT…RETURNING 会报 23502）: {missing:?}"
    );

    // 登录链关键表：表存在时必须已有 id 默认值
    for table in ["sso_sessions", "auth_rate_limits"] {
        let exists: Option<bool> = sqlx::query_scalar("SELECT to_regclass($1) IS NOT NULL")
            .bind(format!("isahl_auth.{table}"))
            .fetch_one(&pool)
            .await
            .unwrap();
        if exists != Some(true) {
            continue;
        }
        let default_expr: Option<String> = sqlx::query_scalar(
            r#"SELECT pg_get_expr(d.adbin, d.adrelid)
                 FROM pg_attrdef d
                 JOIN pg_class c ON c.oid = d.adrelid
                 JOIN pg_namespace n ON n.oid = c.relnamespace
                 JOIN pg_attribute a ON a.attrelid = c.oid AND a.attnum = d.adnum
                WHERE n.nspname = 'isahl_auth' AND c.relname = $1 AND a.attname = 'id'"#,
        )
        .bind(table)
        .fetch_optional(&pool)
        .await
        .unwrap();
        assert!(
            default_expr.is_some(),
            "isahl_auth.{table}.id 缺默认值 —— SSO 登录建会话会 500"
        );
    }
}
