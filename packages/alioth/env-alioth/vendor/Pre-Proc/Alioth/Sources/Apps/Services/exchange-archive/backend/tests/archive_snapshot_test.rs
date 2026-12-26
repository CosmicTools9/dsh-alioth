//! Archive 快照载体证据（change `fix-cta-architecture-deepening`，M38 Task 4 / design D3）。
//!
//! 契约（`specs/cta-exchange-foundry/spec.md` Requirement「Archive snapshots use the existing
//! JSONB event-log carrier」）：
//! - 新快照写 `zc_id_even-log.timeline`（`kind = "archive-snapshot"`、`fk_place = vault_id`），
//!   并注册 `restore_runs` 行级 OA；**新写不再向 `comments` 写 JSON**；
//! - 旧 `comments` 快照只读兼容（可回放，不再产生新写）；
//! - 缺 `kind` 的旧回放行按 `restore-summary` 处理（纯函数）；
//! - 快照/回放行不被当成源行再次捕获。

mod support;

use serde_json::json;

use alioth_service_exchange_archive::models::SNAPSHOT_KIND;
use alioth_service_exchange_archive::services::{restore_run_kind, RESTORE_SUMMARY_KIND};
use support::*;

fn archive_uri(vault: i64) -> String {
    format!("/service/exchange-archive/archive-vaults/{vault}/archive")
}

async fn snapshot_id(pool: &sqlx::PgPool, vault: i64) -> i64 {
    sqlx::query_scalar(
        r#"SELECT id FROM isahl."zc_id_even-log"
            WHERE fk_place = $1 AND timeline ->> 'kind' = 'archive-snapshot'
            ORDER BY id DESC LIMIT 1"#,
    )
    .bind(vault)
    .fetch_one(pool)
    .await
    .expect("回查快照行 id")
}

/// 新快照：JSONB 事件日志载体 + `restore_runs` OA，且 `comments` 未被写入。
#[tokio::test]
async fn new_snapshot_uses_event_log_carrier_and_registers_oa() {
    run_isolated(|pool, base| async move {
        let vault = base + 1;
        let subject = base + 2;
        insert_vault(&pool, vault, subject, None).await;
        insert_source_event(&pool, base + 3, subject).await;
        insert_source_event(&pool, base + 4, subject).await;

        let (status, body) =
            post_json(&pool, ctx_real(&pool, true).await, &archive_uri(vault)).await;
        assert_eq!(status, 200, "归档 MUST 成功: {body}");
        assert_eq!(body["rowsSnapshotted"], json!(2), "{body}");

        let snapshots = snapshot_rows(&pool, vault).await;
        assert_eq!(snapshots.len(), 1, "MUST 恰好一条快照行");
        let timeline = &snapshots[0];
        assert_eq!(
            timeline["kind"],
            json!(SNAPSHOT_KIND),
            "kind MUST 为 archive-snapshot"
        );
        assert_eq!(
            timeline["vaultId"],
            json!(vault.to_string()),
            "vaultId MUST 为字符串承载的 zod id"
        );
        assert_eq!(
            timeline["rows"].as_array().map(Vec::len),
            Some(2),
            "{timeline}"
        );

        let (comments, capacity, _) = vault_state(&pool, vault).await;
        assert_eq!(comments, None, "新写 MUST NOT 向 comments 写 JSON");
        assert_eq!(capacity, Some(2), "qk_capacity 记录快照行数");

        let sid = snapshot_id(&pool, vault).await;
        assert!(
            oa_exists(&pool, "restore_runs", sid).await,
            "快照行 MUST 注册 restore_runs 行级 OA（Some(id)）"
        );
    })
    .await;
}

/// 旧 `comments` 快照只读兼容：可回放，且不产生新快照行。
#[tokio::test]
async fn legacy_comments_snapshot_stays_readable() {
    run_isolated(|pool, base| async move {
        let vault = base + 11;
        let subject = base + 12;
        let legacy = json!([
            {"id": (base + 13).to_string(), "code": "legacy", "name": "旧行", "date": null,
             "timeline": {"legacy": true}}
        ]);
        insert_vault(&pool, vault, subject, Some(&legacy.to_string())).await;
        // 源行不存在（模拟已丢失），回放应从旧 comments 装载
        let uri = format!("/service/exchange-archive/archive-vaults/{vault}/restore");
        let (status, body) = post_json(&pool, ctx_real(&pool, true).await, &uri).await;
        assert_eq!(status, 200, "旧 comments 快照 MUST 仍可回放: {body}");
        assert_eq!(body["restored"], json!(1), "{body}");
        let count = count_rows(
            &pool,
            r#"SELECT COUNT(*) FROM isahl."zc_id_even-log" WHERE id = $1"#,
            base + 13,
        )
        .await;
        assert_eq!(count, 1, "旧快照行 MUST 回插源表");
        assert!(
            snapshot_rows(&pool, vault).await.is_empty(),
            "兼容读取 MUST NOT 产生新快照行"
        );
    })
    .await;
}

/// 缺 `kind` 的旧回放行按 `restore-summary` 处理（纯函数）。
#[test]
fn restore_run_kind_defaults_to_summary() {
    assert_eq!(restore_run_kind(&json!({})), RESTORE_SUMMARY_KIND);
    assert_eq!(
        restore_run_kind(&json!({"restored": 1})),
        RESTORE_SUMMARY_KIND
    );
    assert_eq!(
        restore_run_kind(&json!({"kind": "restore-summary"})),
        RESTORE_SUMMARY_KIND
    );
    assert_eq!(
        restore_run_kind(&json!({"kind": SNAPSHOT_KIND})),
        SNAPSHOT_KIND
    );
}

/// 快照/回放行不被源行查询再次捕获（重复归档仍只快照 2 条源行）。
#[tokio::test]
async fn snapshot_and_replay_rows_are_not_recaptured_as_source() {
    run_isolated(|pool, base| async move {
        let vault = base + 21;
        let subject = base + 22;
        insert_vault(&pool, vault, subject, None).await;
        insert_source_event(&pool, base + 23, subject).await;
        insert_source_event(&pool, base + 24, subject).await;

        let (first, body) =
            post_json(&pool, ctx_real(&pool, true).await, &archive_uri(vault)).await;
        assert_eq!(first, 200, "{body}");
        // 回放会再落一条 restore-summary 行（同 fk_place），也不得被捕获
        let restore_uri = format!("/service/exchange-archive/archive-vaults/{vault}/restore");
        let (status, restore_body) =
            post_json(&pool, ctx_real(&pool, true).await, &restore_uri).await;
        assert_eq!(status, 200, "{restore_body}");

        let (second, body) =
            post_json(&pool, ctx_real(&pool, true).await, &archive_uri(vault)).await;
        assert_eq!(second, 200, "{body}");
        assert_eq!(
            body["rowsSnapshotted"],
            json!(2),
            "快照/回放行 MUST NOT 被当作源行（仍为 2 条）"
        );
    })
    .await;
}
