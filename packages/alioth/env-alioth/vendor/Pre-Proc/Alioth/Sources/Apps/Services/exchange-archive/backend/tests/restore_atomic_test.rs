//! Restore 原子性、幂等与晚失败回滚证据（change `fix-cta-architecture-deepening`，
//! M38 Task 4 / design D5）。
//!
//! 契约（`specs/cta-exchange-foundry/spec.md` Requirement「Foundry execution runs are
//! business-atomic」+ Scenario「Repeated restore remains idempotent for source rows」）：
//! - 源行回插 + `ingest_records` OA + RestoreRun + `restore_runs` OA 在**同一事务**；
//! - RestoreRun 阶段失败 ⇒ 之前插入的源行与 OA 全部回滚；
//! - 重复回放源行幂等（`ON CONFLICT DO NOTHING`，`restored/skippedExisting` 原义），
//!   允许追加新的 RestoreRun 审计行；
//! - 快照阶段失败 ⇒ vault 容量事实与 OA 零变化（审计非回归）。

mod support;

use alioth_service_exchange_ingest::canonical_fact::parse_canonical_timeline;
use serde_json::json;

use support::*;

/// 恢复行的 canonical 证据：坐标 = TX/FHC/↓_EP 且 timeline 为合法 canonical 数组
/// （只查 `restored` 计数不足以证明还原后进入 canonical 读径）。
async fn assert_canonical_restored(
    pool: &sqlx::PgPool,
    id: i64,
    expected: (Option<i64>, Option<i64>, Option<i64>),
) {
    let (dk_scene, dk_factor, dk_function, timeline): (
        Option<i64>,
        Option<i64>,
        Option<i64>,
        Option<serde_json::Value>,
    ) = sqlx::query_as(
        r#"SELECT dk_scene, dk_factor, dk_function, timeline
             FROM isahl."zc_id_even-log" WHERE id = $1"#,
    )
    .bind(id)
    .fetch_one(pool)
    .await
    .expect("回查恢复行");
    assert_eq!(
        (dk_scene, dk_factor, dk_function),
        expected,
        "恢复行坐标 MUST = TX/FHC/↓_EP 解析结果"
    );
    let timeline = timeline.expect("恢复行 timeline MUST 存在");
    parse_canonical_timeline(&timeline).expect("恢复行 timeline MUST 为合法 canonical 数组");
}

async fn canonical_coords(pool: &sqlx::PgPool) -> (Option<i64>, Option<i64>, Option<i64>) {
    let mut tx = pool.begin().await.expect("坐标解析事务");
    let coords = ontology_binding::resolve_conn(&mut tx, ("TX", "FHC", "↓_EP"))
        .await
        .expect("坐标解析");
    tx.commit().await.expect("坐标解析提交");
    assert!(
        coords.0.is_some() && coords.1.is_some() && coords.2.is_some(),
        "测试库 MUST 具备 TX/FHC/↓_EP 维度行"
    );
    coords
}

fn archive_uri(vault: i64) -> String {
    format!("/service/exchange-archive/archive-vaults/{vault}/archive")
}

fn restore_uri(vault: i64) -> String {
    format!("/service/exchange-archive/archive-vaults/{vault}/restore")
}

async fn delete_sources(pool: &sqlx::PgPool, subject: i64) {
    sqlx::query(
        r#"DELETE FROM isahl."zc_id_even-log" WHERE fk_subject = $1
             AND (timeline ->> 'kind' IS NULL OR timeline ->> 'kind' NOT IN ('archive-snapshot','restore-summary'))"#,
    )
    .bind(subject)
    .execute(pool)
    .await
    .expect("删除源行（模拟数据丢失）");
}

async fn source_count(pool: &sqlx::PgPool, id: i64) -> i64 {
    count_rows(
        pool,
        r#"SELECT COUNT(*) FROM isahl."zc_id_even-log" WHERE id = $1"#,
        id,
    )
    .await
}

/// 回插缺失行 + 每行 `ingest_records` OA + RestoreRun + `restore_runs` OA。
#[tokio::test]
async fn restore_reinserts_missing_rows_and_registers_oa() {
    run_isolated(|pool, base| async move {
        let vault = base + 1;
        let subject = base + 2;
        let event_a = base + 3;
        let event_b = base + 4;
        insert_vault(&pool, vault, subject, None).await;
        insert_source_event(&pool, event_a, subject).await;
        insert_source_event(&pool, event_b, subject).await;
        let (status, body) =
            post_json(&pool, ctx_real(&pool, true).await, &archive_uri(vault)).await;
        assert_eq!(status, 200, "归档 MUST 成功: {body}");
        delete_sources(&pool, subject).await;
        assert_eq!(source_count(&pool, event_a).await, 0, "源行已丢失");

        let (status, body) =
            post_json(&pool, ctx_real(&pool, true).await, &restore_uri(vault)).await;
        assert_eq!(status, 200, "回放 MUST 成功: {body}");
        assert_eq!(body["restored"], json!(2), "{body}");
        assert_eq!(body["skippedExisting"], json!(0), "{body}");
        assert_eq!(source_count(&pool, event_a).await, 1, "源行 MUST 回插");
        assert_eq!(source_count(&pool, event_b).await, 1, "源行 MUST 回插");
        let coords = canonical_coords(&pool).await;
        assert_canonical_restored(&pool, event_a, coords).await;
        assert_canonical_restored(&pool, event_b, coords).await;
        assert!(
            oa_exists(&pool, "ingest_records", event_a).await,
            "回插行 MUST 注册 ingest_records OA（非 ingest_recordss）"
        );
        let runs = restore_runs(&pool, vault).await;
        assert_eq!(runs.len(), 1, "回放 MUST 落一条 RestoreRun");
        assert_eq!(runs[0]["restored"], json!(2), "{:?}", runs[0]);
        let run_id: i64 = sqlx::query_scalar(
            r#"SELECT id FROM isahl."zc_id_even-log"
                WHERE fk_place = $1 AND timeline ->> 'kind' = 'restore-summary'"#,
        )
        .bind(vault)
        .fetch_one(&pool)
        .await
        .expect("回查 RestoreRun id");
        assert!(
            oa_exists(&pool, "restore_runs", run_id).await,
            "RestoreRun MUST 注册 restore_runs OA（Some(id)）"
        );
        assert_eq!(
            body["restoreRunId"],
            json!(run_id.to_string()),
            "响应 id MUST 与库内行一致（字符串承载）"
        );
    })
    .await;
}

/// 重复回放：源行幂等，`restored/skippedExisting` 原义，追加新的 RestoreRun 审计行。
#[tokio::test]
async fn repeated_restore_is_idempotent_and_appends_restore_run() {
    run_isolated(|pool, base| async move {
        let vault = base + 11;
        let subject = base + 12;
        let event = base + 13;
        insert_vault(&pool, vault, subject, None).await;
        insert_source_event(&pool, event, subject).await;
        let (status, body) =
            post_json(&pool, ctx_real(&pool, true).await, &archive_uri(vault)).await;
        assert_eq!(status, 200, "{body}");

        let (first, body) =
            post_json(&pool, ctx_real(&pool, true).await, &restore_uri(vault)).await;
        assert_eq!(first, 200, "{body}");
        assert_eq!(body["restored"], json!(0), "源行已存在 ⇒ restored=0");
        assert_eq!(
            body["skippedExisting"],
            json!(1),
            "冲突行计 skippedExisting"
        );

        let (second, body) =
            post_json(&pool, ctx_real(&pool, true).await, &restore_uri(vault)).await;
        assert_eq!(second, 200, "{body}");
        assert_eq!(body["restored"], json!(0), "{body}");
        assert_eq!(body["skippedExisting"], json!(1), "{body}");
        assert_eq!(source_count(&pool, event).await, 1, "源行 MUST NOT 重复");
        assert_eq!(
            restore_runs(&pool, vault).await.len(),
            2,
            "重复回放 MAY 追加新的 RestoreRun 审计行"
        );
    })
    .await;
}

/// RestoreRun 阶段失败 ⇒ 已插入的源行与 OA 全部回滚（不留部分 run）。
#[tokio::test]
async fn late_restore_run_failure_rolls_back_source_rows() {
    run_isolated(|pool, base| async move {
        let vault = base + 21;
        let subject = base + 22;
        let event_a = base + 23;
        insert_vault(&pool, vault, subject, None).await;
        insert_source_event(&pool, event_a, subject).await;
        let (status, body) =
            post_json(&pool, ctx_real(&pool, true).await, &archive_uri(vault)).await;
        assert_eq!(status, 200, "{body}");
        delete_sources(&pool, subject).await;
        install_restore_run_failure(&pool).await;

        let (status, body) =
            post_json(&pool, ctx_real(&pool, true).await, &restore_uri(vault)).await;
        assert!(
            !(200..300).contains(&status),
            "RestoreRun 写入故障 MUST 使回放失败（实际 {status}: {body}）"
        );
        assert_eq!(
            source_count(&pool, event_a).await,
            0,
            "源行回插 MUST 随事务回滚（无部分 run）"
        );
        assert!(
            !oa_exists(&pool, "ingest_records", event_a).await,
            "回滚不得留下孤立 ingest_records OA"
        );
        assert!(
            restore_runs(&pool, vault).await.is_empty(),
            "回滚不得留下 RestoreRun 行"
        );
    })
    .await;
}

/// 快照阶段失败 ⇒ vault 容量事实与快照/OA 零变化（审计非回归）。
#[tokio::test]
async fn late_snapshot_failure_leaves_vault_metadata_unchanged() {
    run_isolated(|pool, base| async move {
        let vault = base + 31;
        let subject = base + 32;
        insert_vault(&pool, vault, subject, None).await;
        insert_source_event(&pool, base + 33, subject).await;
        let before = vault_state(&pool, vault).await;
        install_snapshot_failure(&pool).await;

        let (status, body) =
            post_json(&pool, ctx_real(&pool, true).await, &archive_uri(vault)).await;
        assert!(
            !(200..300).contains(&status),
            "快照写入故障 MUST 使归档失败（实际 {status}: {body}）"
        );
        assert_eq!(
            vault_state(&pool, vault).await,
            before,
            "vault 容量事实与审计列 MUST 回到运行前状态"
        );
        assert!(
            snapshot_rows(&pool, vault).await.is_empty(),
            "不得留下快照行"
        );
        assert!(
            !oa_exists(&pool, "restore_runs", 1).await,
            "失败 run 不得注册快照 OA"
        );
    })
    .await;
}

/// preflight 后、事务前的并发删除 ⇒ 事务内重读拒绝创建未授权行（design D4 目标一致性）。
///
/// 两阶段：① 真实 `resolve_restore_target` + `authorize_restore_effects`（此时两行都存在 ⇒
/// **未**获 `ingest_records` create 授权）；② 删除快照行之一（模拟执行期间目标变化）；
/// ③ `restore_vault_authorized` MUST 以 `Conflict` 回滚，且不得重建被删行、不得注册 OA、
/// 不得落 RestoreRun（写集不得超出 preflight 集合）。
#[tokio::test]
async fn concurrent_deletion_after_preflight_is_not_recreated() {
    run_isolated(|pool, base| async move {
        let vault = base + 41;
        let subject = base + 42;
        let event_a = base + 43;
        let event_b = base + 44;
        insert_vault(&pool, vault, subject, None).await;
        insert_source_event(&pool, event_a, subject).await;
        insert_source_event(&pool, event_b, subject).await;
        let (status, body) =
            post_json(&pool, ctx_real(&pool, true).await, &archive_uri(vault)).await;
        assert_eq!(status, 200, "{body}");

        let user = principal(&pool).await;
        let target =
            alioth_service_exchange_archive::services::resolve_restore_target(&pool, vault)
                .await
                .expect("preflight 收敛");
        assert!(
            target.authorized_missing_ids.is_empty(),
            "两行均存在 ⇒ preflight MUST NOT 授权任何 create（实际 {:?}）",
            target.authorized_missing_ids
        );
        alioth_service_exchange_archive::services::authorize_restore_effects(
            &pool, user, vault, &target, true,
        )
        .await
        .expect("standalone 严格授权");

        // 并发删除：preflight 之后、事务之前
        sqlx::query(r#"DELETE FROM isahl."zc_id_even-log" WHERE id = $1"#)
            .bind(event_b)
            .execute(&pool)
            .await
            .expect("并发删除快照行");

        let err = alioth_service_exchange_archive::services::restore_vault_authorized(
            &pool, user, vault, target,
        )
        .await
        .expect_err("事务内重读发现未授权缺失行 MUST 拒绝（不得 ON CONFLICT 重建）");
        assert!(
            matches!(err, common::error::AliothError::Conflict(_)),
            "并发目标变化 MUST 映射为 Conflict（实际 {err:?}）"
        );
        assert_eq!(
            source_count(&pool, event_b).await,
            0,
            "被删行 MUST NOT 被重建"
        );
        assert!(
            !oa_exists(&pool, "ingest_records", event_b).await,
            "回滚不得注册未授权行的 OA"
        );
        assert!(
            restore_runs(&pool, vault).await.is_empty(),
            "失败 run 不得落 RestoreRun"
        );
        assert_eq!(
            source_count(&pool, event_a).await,
            1,
            "既有行 MUST 保持不变"
        );
    })
    .await;
}
