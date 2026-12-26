//! 运营状态写径（change `add-cta-ingest-primary-status`）。
//!
//! 契约（best-effort，fail-closed 语义）：
//! - 未知 code（字典无该行）⇒ `Ok(false)` + 不写桥行——**与字典是否就绪无关的稳定性质**；
//! - 字典行就绪（`zc_id_stus-operation` 由模型种子供给）⇒ `OP-RUNNING → OP-SUCCEEDED` 迁移可见，
//!   同 code 重写跳过（免 churn）。
//!
//! 字典行缺失时正向段自动跳过并打印原因（不伪造正向断言）。

use common::status::{write_operation_status, OPERATION_RUNNING, OPERATION_SUCCEEDED};
use common::testing::connect_test_db;
use sqlx::PgPool;

/// 合成实体 id（不指向真实 job / vault：只验证写径语义，不污染业务行）。
const SYNTHETIC_UNKNOWN: i64 = 7_772_001;
const SYNTHETIC_TRANSITION: i64 = 7_772_002;

async fn bridge_rows(pool: &PgPool, entity_id: i64) -> i64 {
    sqlx::query_scalar(
        r#"SELECT COUNT(*) FROM isahl."zc_id_lifecycle_r_primary-status" WHERE ref_left = $1"#,
    )
    .bind(entity_id)
    .fetch_one(pool)
    .await
    .expect("回查主状态桥")
}

#[tokio::test]
async fn unknown_code_is_skipped_without_writing_or_failing() {
    let pool = connect_test_db().await;
    let before = bridge_rows(&pool, SYNTHETIC_UNKNOWN).await;

    let written = write_operation_status(&pool, 1, SYNTHETIC_UNKNOWN, "OP-__NOT_A_DICT_CODE__")
        .await
        .expect("未知 code MUST NOT 报错（best-effort）");

    assert!(!written, "字典无该 code MUST 跳过（不得写入猜测状态）");
    assert_eq!(
        bridge_rows(&pool, SYNTHETIC_UNKNOWN).await,
        before,
        "跳过语义 = 桥行数不变"
    );
}

#[tokio::test]
async fn status_transitions_when_dictionary_rows_are_supplied() {
    let pool = connect_test_db().await;
    let rows: i64 = sqlx::query_scalar(
        r#"SELECT COUNT(*) FROM isahl."zc_id_stus-operation" WHERE code LIKE 'OP-%' AND deleted_at IS NULL"#,
    )
    .fetch_one(&pool)
    .await
    .expect("探针运营状态字典行");

    if rows < 3 {
        eprintln!(
            "跳过正向段：zc_id_stus-operation 的 OP-* 行未供给（{rows}/3）——模型种子 \
             Framework/seed/seed-standard-dicts.sql 重放后自动生效"
        );
        return;
    }

    assert!(
        write_operation_status(&pool, 1, SYNTHETIC_TRANSITION, OPERATION_RUNNING)
            .await
            .expect("写 OP-RUNNING"),
        "首次写入 MUST 落桥行"
    );
    let current =
        common::status::current_status_opt(&pool, SYNTHETIC_TRANSITION, "zc_id_stus-operation")
            .await
            .expect("读当前状态");
    assert_eq!(current.as_deref(), Some(OPERATION_RUNNING));

    assert!(
        write_operation_status(&pool, 1, SYNTHETIC_TRANSITION, OPERATION_SUCCEEDED)
            .await
            .expect("写 OP-SUCCEEDED"),
        "终态迁移 MUST 写入"
    );
    let current =
        common::status::current_status_opt(&pool, SYNTHETIC_TRANSITION, "zc_id_stus-operation")
            .await
            .expect("读当前状态");
    assert_eq!(current.as_deref(), Some(OPERATION_SUCCEEDED));

    assert!(
        !write_operation_status(&pool, 1, SYNTHETIC_TRANSITION, OPERATION_SUCCEEDED)
            .await
            .expect("同 code 重写"),
        "同状态 MUST 跳过（免 churn）"
    );
}
