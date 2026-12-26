//! 列表 DTO allowlist 与敏感 canary（change `fix-cta-architecture-deepening` M38 Task 5.3）。
//!
//! 契约（design D2/D3）：`ArchiveBatch.path`（落 `url` 列，可能含 userinfo/query 凭据）、完整 wire 行
//! （`timeline` / 快照 `rows`）与系统审计列 MUST NOT 进入列表 DTO；库房源指针只在合法
//! `table|column|value` 形状下发布 `path`，非法/凭据 URL ⇒ `path: null` 且
//! `hasValidPointer=false`；`hasRestorableSnapshot` = 合法指针且容量事实 > 0；
//! 动作反馈（成功与失败）只发布有界脱敏文本，数据库错误原文不回显。

mod support;

use serde_json::{json, Value};
use sqlx::PgPool;

use support::*;

const CANARY: &str = "CANARY-M38B-SECRET-ARCHIVE";
const FEEDBACK_MAX_CHARS: usize = 240;

fn archive_uri(vault: i64) -> String {
    format!("/service/exchange-archive/archive-vaults/{vault}/archive")
}

/// DTO JSON keyset 契约：所有对象键 MUST camelCase（出现 `_` 即 wire 泄漏）。
fn assert_camel_case_keys(value: &Value) {
    match value {
        Value::Object(map) => {
            for (key, child) in map {
                assert!(
                    !key.contains('_'),
                    "DTO key MUST camelCase（含下划线即泄漏）：`{key}` in {value}"
                );
                assert_camel_case_keys(child);
            }
        }
        Value::Array(items) => items.iter().for_each(assert_camel_case_keys),
        _ => {}
    }
}

fn item_by_id(body: &Value, id: i64) -> &Value {
    body["data"]["items"]
        .as_array()
        .unwrap_or_else(|| panic!("列表信封 items（body={body}）"))
        .iter()
        .find(|row| row["id"] == json!(id.to_string()))
        .unwrap_or_else(|| panic!("列表 MUST 含本 run 行 {id}: {body}"))
}

/// 归档批次：`path`（落 `url` 列）原文（凭据风险）不进入 DTO；`qk_capacity` 以字符串承载原义计数。
#[tokio::test]
async fn archive_batch_list_dto_hides_url_and_publishes_capacity() {
    run_isolated(|pool, base| async move {
        let batch = base + 1;
        insert_batch(
            &pool,
            batch,
            &format!("https://ops:{CANARY}@archive.example/x?token={CANARY}"),
            7,
        )
        .await;

        let body = get_json(
            &pool,
            &format!("/service/exchange-archive/archive-batches?search=M38-ARC-BATCH-{batch}"),
        )
        .await;
        let text = body.to_string();
        assert!(!text.contains(CANARY), "canary 不得进入列表 DTO：{text}");
        assert!(!text.contains("\"url\""), "url 原文不得进入 DTO：{text}");
        assert!(
            !text.contains("created_at") && !text.contains("deleted_at"),
            "审计列不得进入 DTO：{text}"
        );

        let row = item_by_id(&body, batch);
        assert_eq!(row["name"], json!(format!("M38 归档批次 {batch}")));
        assert_eq!(
            row["capacity"],
            json!("7"),
            "qk_capacity MUST 字符串承载原义计数（不换算 TB）：{row}"
        );
    })
    .await;
}

/// 库房：合法指针 ⇒ 发布 `path`；凭据 URL ⇒ `path: null`；容量 0 ⇒ 不可还原。
#[tokio::test]
async fn archive_vault_list_dto_gates_pointer_and_restorability() {
    run_isolated(|pool, base| async move {
        let subject = base + 12;
        let valid = base + 11;
        let creds = base + 13;
        let empty = base + 14;
        let pointer = format!("zc_id_even-log|fk_subject|{subject}");
        insert_vault_url(&pool, valid, &pointer, Some(3)).await;
        insert_vault_url(
            &pool,
            creds,
            &format!("https://ops:{CANARY}@vault.example/x?token={CANARY}"),
            Some(5),
        )
        .await;
        insert_vault_url(&pool, empty, &pointer, Some(0)).await;

        let fetch = |id: i64, pool: PgPool| async move {
            get_json(
                &pool,
                &format!("/service/exchange-archive/archive-vaults?search=M38-ARC-VAULT-{id}"),
            )
            .await
        };

        let valid_row = fetch(valid, pool.clone()).await;
        let row = item_by_id(&valid_row, valid);
        assert_eq!(
            row["path"],
            json!(pointer),
            "合法指针 MUST 发布 path：{row}"
        );
        assert_eq!(row["hasValidPointer"], json!(true), "{row}");
        assert_eq!(row["hasRestorableSnapshot"], json!(true), "{row}");
        assert_eq!(row["capacity"], json!("3"), "{row}");

        let creds_row = fetch(creds, pool.clone()).await;
        let text = creds_row.to_string();
        assert!(!text.contains(CANARY), "凭据 URL 不得进入 DTO：{text}");
        let row = item_by_id(&creds_row, creds);
        assert!(row["path"].is_null(), "非法指针 MUST 置空 path：{row}");
        assert_eq!(row["hasValidPointer"], json!(false), "{row}");
        assert_eq!(row["hasRestorableSnapshot"], json!(false), "{row}");

        let empty_row = fetch(empty, pool.clone()).await;
        let row = item_by_id(&empty_row, empty);
        assert_eq!(row["path"], json!(pointer), "{row}");
        assert_eq!(row["hasValidPointer"], json!(true), "{row}");
        assert_eq!(
            row["hasRestorableSnapshot"],
            json!(false),
            "容量 0 ⇒ 无可还原快照：{row}"
        );
        assert_eq!(row["capacity"], json!("0"), "{row}");
    })
    .await;
}

/// 列表 DTO keyset：全 camelCase——`configId/timezoneId` 键存在，snake_case 不出现；
/// 已退役的 `addressId`（v10.1.1 删 `fk_address`）不再发布。
#[tokio::test]
async fn list_dto_keyset_is_camel_case() {
    run_isolated(|pool, base| async move {
        let batch = base + 81;
        insert_batch(&pool, batch, "file:///tmp/m41-keyset.tar", 2).await;
        let vault = base + 82;
        insert_vault_url(
            &pool,
            vault,
            &format!("zc_id_even-log|fk_subject|{batch}"),
            Some(1),
        )
        .await;
        let run = base + 83;
        insert_restore_run(
            &pool,
            run,
            vault,
            json!({"kind": "restore-summary", "restored": 1, "skippedExisting": 0}),
        )
        .await;

        let batches = get_json(
            &pool,
            &format!("/service/exchange-archive/archive-batches?search=M38-ARC-BATCH-{batch}"),
        )
        .await;
        assert_camel_case_keys(&batches["data"]["items"]);
        let row = item_by_id(&batches, batch);
        assert!(
            row.get("configId").is_some() && row.get("config_id").is_none(),
            "configId MUST camelCase：{row}"
        );

        let vaults = get_json(
            &pool,
            &format!("/service/exchange-archive/archive-vaults?search=M38-ARC-VAULT-{vault}"),
        )
        .await;
        assert_camel_case_keys(&vaults["data"]["items"]);
        let row = item_by_id(&vaults, vault);
        assert!(
            row.get("timezoneId").is_some(),
            "timezoneId 键 MUST 存在：{row}"
        );
        assert!(
            row.get("addressId").is_none()
                && row.get("address_id").is_none()
                && row.get("timezone_id").is_none(),
            "addressId 已退役、snake_case 键 MUST 不出现：{row}"
        );

        let runs = get_json(
            &pool,
            &format!("/service/exchange-archive/restore-runs?search=M38-ARC-RUN-{run}"),
        )
        .await;
        assert_camel_case_keys(&runs["data"]["items"]);
    })
    .await;
}

/// 回放记录：`timeline` / 快照 `rows` 原义不进入 DTO；无 `kind` 旧行按 restore-summary 分类。
#[tokio::test]
async fn restore_run_list_dto_hides_timeline_and_classifies_legacy() {
    run_isolated(|pool, base| async move {
        let vault = base + 21;
        insert_vault(&pool, vault, base + 22, None).await;

        let snapshot = base + 23;
        insert_restore_run(
            &pool,
            snapshot,
            vault,
            json!({
                "kind": "archive-snapshot",
                "vaultId": vault.to_string(),
                "rows": [{ "id": (base + 26).to_string(), "timeline": { "secret": CANARY } }],
                "secret": CANARY,
            }),
        )
        .await;
        let summary = base + 24;
        insert_restore_run(
            &pool,
            summary,
            vault,
            json!({
                "kind": "restore-summary",
                "vaultId": vault.to_string(),
                "restored": 2,
                "skippedExisting": 1,
                "rows": [CANARY],
            }),
        )
        .await;
        let legacy = base + 25;
        insert_restore_run(
            &pool,
            legacy,
            vault,
            json!({ "restored": 1, "skippedExisting": 0, "secret": CANARY }),
        )
        .await;

        let fetch = |id: i64, pool: PgPool| async move {
            get_json(
                &pool,
                &format!("/service/exchange-archive/restore-runs?search=M38-ARC-RUN-{id}"),
            )
            .await
        };

        for id in [snapshot, summary, legacy] {
            let body = fetch(id, pool.clone()).await;
            let text = body.to_string();
            assert!(
                !text.contains(CANARY),
                "timeline/rows canary 不得进入 DTO：{text}"
            );
            assert!(
                !text.contains("\"timeline\""),
                "timeline 原文不得进入 DTO：{text}"
            );
            assert!(
                !text.contains("\"rows\""),
                "快照 rows 原文不得进入 DTO：{text}"
            );
            assert!(
                !text.contains("created_at") && !text.contains("deleted_at"),
                "审计列不得进入 DTO：{text}"
            );
            let row = item_by_id(&body, id);
            assert_eq!(
                row["date"],
                json!((id + 300_000).to_string()),
                "qk_date 是引用 ID：{row}"
            );
            assert_eq!(row["placeId"], json!(vault.to_string()), "{row}");
            assert_eq!(row["vaultId"], json!(vault.to_string()), "{row}");
        }

        let snapshot_row = fetch(snapshot, pool.clone()).await;
        let row = item_by_id(&snapshot_row, snapshot);
        assert_eq!(row["kind"], json!("archive-snapshot"));
        assert_eq!(row["rowsCount"], json!(1), "{row}");
        assert!(row["restored"].is_null(), "快照行不发布回放计数：{row}");

        let summary_row = fetch(summary, pool.clone()).await;
        let row = item_by_id(&summary_row, summary);
        assert_eq!(row["kind"], json!("restore-summary"));
        assert_eq!(row["restored"], json!(2), "{row}");
        assert_eq!(row["skippedExisting"], json!(1), "{row}");
        assert!(row["rowsCount"].is_null(), "非快照不发布 rowsCount：{row}");

        let legacy_row = fetch(legacy, pool.clone()).await;
        let row = item_by_id(&legacy_row, legacy);
        assert_eq!(
            row["kind"],
            json!("restore-summary"),
            "无 kind 旧回放行 MUST 按 restore-summary 分类：{row}"
        );
        assert_eq!(row["restored"], json!(1), "{row}");
        assert_eq!(row["skippedExisting"], json!(0), "{row}");
    })
    .await;
}

/// 动作反馈（preflight 失败）：非法源指针原文中的 URL 凭据 MUST 脱敏且有界。
#[tokio::test]
async fn invalid_pointer_feedback_is_sanitized_and_bounded() {
    run_isolated(|pool, base| async move {
        let vault = base + 31;
        insert_vault_url(
            &pool,
            vault,
            &format!("https://ops:{CANARY}@vault.example/x?token={CANARY}"),
            Some(1),
        )
        .await;

        let (status, body) =
            post_json(&pool, ctx_real(&pool, true).await, &archive_uri(vault)).await;
        assert_eq!(status, 400, "非法源指针 MUST 400: {body}");
        let text = body.to_string();
        assert!(!text.contains(CANARY), "错误反馈不得回显凭据：{text}");
        assert!(!text.contains("token="), "query 凭据 MUST 被丢弃：{text}");
        assert!(
            text.contains("***@vault.example/x"),
            "userinfo 脱敏后 MUST 保留 host/path：{text}"
        );
        let message = body["message"].as_str().expect("错误信封 message");
        assert!(
            message.chars().count() <= FEEDBACK_MAX_CHARS,
            "错误文本 MUST 有界：{}",
            message.chars().count()
        );
    })
    .await;
}

/// 动作反馈（数据库晚失败）：错误原文（回显快照载荷）不得进入 HTTP 错误体，且文本有界。
#[tokio::test]
async fn failed_archive_feedback_is_bounded_and_canary_free() {
    run_isolated(|pool, base| async move {
        let vault = base + 41;
        let subject = base + 42;
        insert_vault(&pool, vault, subject, None).await;
        insert_source_event_payload(
            &pool,
            base + 43,
            subject,
            // canonical 数组形状（含 canary 载荷）：归档进入快照阶段后才由注入触发器回显
            json!([{ "at": "2026-03-06T10:05:00+08:00", "step": 1, "label": CANARY, "token": CANARY }]),
        )
        .await;
        install_snapshot_failure_echoing_payload(&pool).await;

        let (status, body) =
            post_json(&pool, ctx_real(&pool, true).await, &archive_uri(vault)).await;
        assert!(
            !(200..300).contains(&status),
            "注入故障 MUST 失败: {status} {body}"
        );
        let text = body.to_string();
        assert!(!text.contains(CANARY), "错误反馈不得回显数据库行值：{text}");
        let message = body["message"].as_str().expect("错误信封 message");
        assert!(
            message.chars().count() <= FEEDBACK_MAX_CHARS,
            "错误文本 MUST 有界：{}",
            message.chars().count()
        );
    })
    .await;
}
