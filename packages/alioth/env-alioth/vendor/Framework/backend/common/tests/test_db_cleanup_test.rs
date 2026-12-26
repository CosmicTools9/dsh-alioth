//! run 级测试夹具清理回归：
//! - 只删除本 run tag 命中的行，不触碰其他 run 数据；
//! - 清理后复查零残留；重复清理返回 0。

use common::testing::{
    cleanup_id, cleanup_key, cleanup_run, cleanup_steps, cleanup_targets_exact, cleanup_test_db,
    connect_test_db_with_options, run_tag, CleanupArg, CleanupStep, CleanupTarget,
};

#[tokio::test]
async fn cleanup_run_removes_only_current_run_rows_and_verifies_residue() {
    // max_connections(1)：临时表建在池的唯一连接上，清理走同一连接可见。
    let pool =
        connect_test_db_with_options(sqlx::postgres::PgPoolOptions::new().max_connections(1)).await;
    ::common::testing::cleanup_exec!(&pool, "CREATE TEMP TABLE cleanup_probe (notice text)")
        .expect("create temp cleanup probe");
    let schema: String = sqlx::query_scalar(
        "SELECT n.nspname FROM pg_class c JOIN pg_namespace n ON n.oid = c.relnamespace \
         WHERE c.relname = 'cleanup_probe' AND c.relpersistence = 't'",
    )
    .fetch_one(&pool)
    .await
    .expect("read temp schema");
    let tag = run_tag();
    let other = "other-run-row-keep";
    ::common::testing::cleanup_exec!(
        &pool,
        "INSERT INTO cleanup_probe(notice) VALUES ($1), ($2), ($3)",
        format!("row-{tag}-1"),
        format!("row-{tag}-2"),
        other
    )
    .expect("insert probe rows");

    let targets = [CleanupTarget::new(&schema, "cleanup_probe", "notice")];
    let removed = cleanup_test_db(&pool, &targets)
        .await
        .expect("cleanup current run");
    assert_eq!(removed, 2, "只应删除本 run tag 命中的 2 行");

    let kept: i64 = sqlx::query_scalar("SELECT count(*) FROM cleanup_probe WHERE notice = $1")
        .bind(other)
        .fetch_one(&pool)
        .await
        .expect("count kept row");
    assert_eq!(kept, 1, "非本 run 行 MUST 保留");

    assert_eq!(
        cleanup_run(&pool, &tag, &targets)
            .await
            .expect("second cleanup"),
        0,
        "已清理干净后再次清理应返回 0（零残留复查通过）"
    );
}

#[tokio::test]
async fn cleanup_id_key_steps_and_exact_targets_remove_only_requested_rows() {
    let pool =
        connect_test_db_with_options(sqlx::postgres::PgPoolOptions::new().max_connections(1)).await;
    ::common::testing::cleanup_exec!(
        &pool,
        "CREATE TEMP TABLE cleanup_id_probe (id bigint primary key, code text)"
    )
    .expect("create temp id cleanup probe");
    ::common::testing::cleanup_exec!(
        &pool,
        "INSERT INTO cleanup_id_probe(id, code) VALUES (1, 'a'), (2, 'b'), (3, 'c')"
    )
    .expect("insert probe rows");

    assert_eq!(
        cleanup_id(&pool, 1, &["DELETE FROM cleanup_id_probe WHERE id = $1"])
            .await
            .expect("cleanup by id"),
        1
    );
    assert_eq!(
        cleanup_key(
            &pool,
            "b",
            &["DELETE FROM cleanup_id_probe WHERE code = $1"]
        )
        .await
        .expect("cleanup by key"),
        1
    );
    assert_eq!(
        cleanup_steps(
            &pool,
            &[CleanupStep::new("DELETE FROM cleanup_id_probe WHERE id = $1").id(3)]
        )
        .await
        .expect("cleanup steps"),
        1
    );
    let remaining: i64 = sqlx::query_scalar("SELECT count(*) FROM cleanup_id_probe")
        .fetch_one(&pool)
        .await
        .expect("count remaining");
    assert_eq!(remaining, 0);

    ::common::testing::cleanup_exec!(
        &pool,
        "INSERT INTO cleanup_id_probe(id, code) VALUES (9, 'x'), (10, 'y')"
    )
    .expect("insert exact target rows");
    let schema: String = sqlx::query_scalar(
        "SELECT n.nspname FROM pg_class c JOIN pg_namespace n ON n.oid = c.relnamespace \
         WHERE c.relname = 'cleanup_id_probe' AND c.relpersistence = 't'",
    )
    .fetch_one(&pool)
    .await
    .expect("read temp schema");
    assert_eq!(
        cleanup_targets_exact(
            &pool,
            CleanupArg::Id(9),
            &[CleanupTarget::new(&schema, "cleanup_id_probe", "id")],
        )
        .await
        .expect("cleanup exact id target"),
        1
    );
    assert_eq!(
        cleanup_targets_exact(
            &pool,
            CleanupArg::Key("y"),
            &[CleanupTarget::new(&schema, "cleanup_id_probe", "code")],
        )
        .await
        .expect("cleanup exact key target"),
        1
    );
    let remaining: i64 = sqlx::query_scalar("SELECT count(*) FROM cleanup_id_probe")
        .fetch_one(&pool)
        .await
        .expect("count remaining after exact targets");
    assert_eq!(remaining, 0);
}
