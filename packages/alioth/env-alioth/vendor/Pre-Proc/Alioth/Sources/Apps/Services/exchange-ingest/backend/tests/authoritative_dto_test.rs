//! 列表 DTO allowlist 与敏感 canary（change `fix-cta-architecture-deepening` M38 Task 5.3）。
//!
//! 契约（design D2）：原始 `meta` / 自由形态 `context` / 完整 wire 行（`timeline`）/ 系统审计列
//! MUST NOT 进入列表 DTO；动作反馈（成功与失败）只发布有界脱敏文本，数据库错误原文不回显。
//! `qk_date` 是引用 ID（字符串承载），MUST NOT 被当作时间。

mod support;

use serde_json::{json, Value};
use sqlx::PgPool;

use support::*;

const CANARY: &str = "CANARY-M38B-SECRET-INGEST";

async fn insert_job(pool: &PgPool, id: i64, meta: Value) {
    sqlx::query(
        r#"INSERT INTO isahl."zc_id_oper-action_prj"
               (id, code, notice, tk_batch_no, qk_period, fk_subject, meta, created_by_id, updated_by_id,
                dk_scene, dk_factor, dk_function)
           VALUES ($1, $2, $3, $4, $5, $6, $7, 1, 1,
                   (SELECT id FROM isahl.zc_id_scene WHERE code = 'JB' AND deleted_at IS NULL),
                   (SELECT id FROM isahl.zc_id_factor WHERE code = 'FHC' AND deleted_at IS NULL),
                   (SELECT id FROM isahl.zc_id_function WHERE code = '↓_GG' AND deleted_at IS NULL))"#,
    )
    .bind(id)
    .bind(format!("M38-ING-CANARY-JOB-{id}"))
    .bind(format!("M38 摄取作业 {id}"))
    .bind(id + 700_000)
    .bind(id + 800_000)
    .bind(id + 900_000)
    .bind(meta)
    .execute(pool)
    .await
    .expect("插入 IngestJob 夹具");
}

async fn insert_rule(pool: &PgPool, id: i64, context: Value) {
    sqlx::query(
        r#"INSERT INTO isahl."zc_id_form-mapping"
               (id, code, notice, expression, active, context, valid_at, created_by_id, updated_by_id)
           VALUES ($1, $2, $3, $4, TRUE, $5, NOW(), 1, 1)"#,
    )
    .bind(id)
    .bind(format!("M38-ING-CANARY-RULE-{id}"))
    .bind(format!("M38 转化规则 {id}"))
    // rhai 迁移（migrate-transform-rules-to-rhai）后 expression = 脚本契约：
    // `#{ "values": ... }`（旧文法 `target<=source` 已退役）。
    .bind(r#"#{ "values": #{ "amount": ctx["qty"] } }"#)
    .bind(context)
    .execute(pool)
    .await
    .expect("插入 TransformRule 夹具");
}

async fn insert_wire_record(pool: &PgPool, id: i64, job: i64) {
    sqlx::query(
        r#"INSERT INTO ext_cta_extract.file_load
               (id, code, notice, qk_date, timeline, ak_source, created_by_id, updated_by_id)
           VALUES ($1, $2, $3, $4, $5, $6, 1, 1)"#,
    )
    .bind(id)
    .bind(format!("M38-ING-CANARY-REC-{id}"))
    .bind(format!("M38 归属记录 {id}"))
    .bind(id + 600_000)
    .bind(json!({ "qty": 3, "secret": CANARY, "nested": { "token": CANARY } }))
    .bind(vec![job])
    .execute(pool)
    .await
    .expect("插入 IngestRecord 夹具");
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
        .expect("列表信封 items")
        .iter()
        .find(|row| row["id"] == json!(id.to_string()))
        .unwrap_or_else(|| panic!("列表 MUST 含本 run 行 {id}: {body}"))
}

/// 列表 DTO：原始 `meta` 只发布运行摘要允许键，审计列与额外敏感键不进入。
#[tokio::test]
async fn ingest_job_list_dto_publishes_only_run_summary_allowlist() {
    run_isolated(|pool, base| async move {
        let job = base + 1;
        insert_job(
            &pool,
            job,
            json!({
                "scope": CANARY,
                "extra": CANARY,
                "error": format!("https://ops:{CANARY}@sink.example/x?token={CANARY}"),
                "jobId": job.to_string(),
                "rulesApplied": 4,
                "recordsTotal": 9,
                "recordsTransformed": 7,
                "fieldsMapped": 11,
                "skipped": 2,
            }),
        )
        .await;

        let body = get_json(
            &pool,
            &format!("/service/exchange-ingest/ingest-jobs?search={job}"),
        )
        .await;
        let text = body.to_string();
        assert!(!text.contains(CANARY), "canary 不得进入列表 DTO：{text}");
        assert!(
            !text.contains("created_at") && !text.contains("deleted_at"),
            "审计列不得进入 DTO：{text}"
        );

        let row = item_by_id(&body, job);
        let last_run = &row["lastRun"];
        assert_eq!(last_run["rulesApplied"], json!(4), "{row}");
        assert_eq!(last_run["recordsTotal"], json!(9), "{row}");
        assert_eq!(last_run["recordsTransformed"], json!(7), "{row}");
        assert_eq!(last_run["fieldsMapped"], json!(11), "{row}");
        assert_eq!(last_run["skipped"], json!(2), "{row}");
        assert_eq!(last_run["jobId"], json!(job.to_string()));
        // 旧 meta 无 recordsDropped ⇒ 投影补 0（前端按 0 渲染，不出现缺键）
        assert_eq!(last_run["recordsDropped"], json!(0), "{row}");
        assert_eq!(
            last_run.as_object().expect("lastRun 对象").len(),
            7,
            "只允许运行摘要七个键：{row}"
        );
        assert!(row.get("meta").is_none(), "原始 meta 不得进入 DTO：{row}");
        // L2/L3 1:1：字符串承载的引用 ID 保持 string；无来源状态不补默认值
        assert_eq!(row["batchNo"], json!((job + 700_000).to_string()));
        assert_eq!(row["period"], json!((job + 800_000).to_string()));
        assert_eq!(row["subjectId"], json!((job + 900_000).to_string()));
        assert!(row.get("status").is_none(), "无来源状态 MUST 省略：{row}");
    })
    .await;
}

/// scope-only meta ⇒ never-run（`lastRun = null`），不派生失败态。
#[tokio::test]
async fn scope_only_meta_stays_never_run() {
    run_isolated(|pool, base| async move {
        let job = base + 11;
        insert_job(&pool, job, json!({ "scope": "m38-never-run" })).await;

        let body = get_json(
            &pool,
            &format!("/service/exchange-ingest/ingest-jobs?search={job}"),
        )
        .await;
        let row = item_by_id(&body, job);
        assert!(
            row["lastRun"].is_null(),
            "scope-only meta MUST 为 never-run：{row}"
        );
    })
    .await;
}

/// 运行摘要逐键形状/类型校验：计数缺失/字符串/嵌套对象/小数 ⇒ `lastRun` 整体 NULL；
/// 同一列表 JSON keyset 全 camelCase（无 `_` 泄漏）。
#[tokio::test]
async fn malformed_run_summary_is_not_trusted_and_keyset_is_camel_case() {
    run_isolated(|pool, base| async move {
        let malformed = [
            json!({"jobId": (base + 61).to_string(), "rulesApplied": "4", "recordsTotal": 9, "recordsTransformed": 7}),
            json!({"jobId": (base + 62).to_string(), "rulesApplied": 4, "recordsTotal": 9}),
            json!({"jobId": (base + 63).to_string(), "rulesApplied": {"n": CANARY}, "recordsTotal": 9, "recordsTransformed": 7}),
            json!({"jobId": (base + 64).to_string(), "rulesApplied": 4.5, "recordsTotal": 9, "recordsTransformed": 7}),
        ];
        for (offset, meta) in malformed.into_iter().enumerate() {
            let job = base + 61 + offset as i64;
            insert_job(&pool, job, meta).await;
            let body = get_json(
                &pool,
                &format!("/service/exchange-ingest/ingest-jobs?search={job}"),
            )
            .await;
            let row = item_by_id(&body, job);
            assert!(
                row["lastRun"].is_null(),
                "计数类型不符 MUST 使 lastRun 整体为 NULL：{row}"
            );
        }

        let job = base + 61;
        let body = get_json(
            &pool,
            &format!("/service/exchange-ingest/ingest-jobs?search={job}"),
        )
        .await;
        assert_camel_case_keys(&body["data"]["items"]);
        let text = body.to_string();
        assert!(!text.contains(CANARY), "畸形值 canary 不得进入 DTO：{text}");
        let row = item_by_id(&body, job);
        assert!(
            row.get("subjectId").is_some() && row.get("subject_id").is_none(),
            "subjectId MUST camelCase：{row}"
        );

        let rule = base + 71;
        insert_rule(&pool, rule, json!({ "mapping": CANARY })).await;
        let rules = get_json(
            &pool,
            &format!("/service/exchange-ingest/transform-rules?search={rule}"),
        )
        .await;
        assert_camel_case_keys(&rules["data"]["items"]);

        let record = base + 72;
        insert_wire_record(&pool, record, job).await;
        let records = get_json(
            &pool,
            &format!("/service/exchange-ingest/ingest-records?search={record}"),
        )
        .await;
        assert_camel_case_keys(&records["data"]["items"]);
    })
    .await;
}

/// 转化规则：发布文法原文/启用标记/生效起点，自由形态 `context` 与审计列不进入。
#[tokio::test]
async fn transform_rule_list_dto_hides_free_form_context() {
    run_isolated(|pool, base| async move {
        let rule = base + 21;
        insert_rule(&pool, rule, json!({ "mapping": CANARY, "note": CANARY })).await;

        let body = get_json(
            &pool,
            &format!("/service/exchange-ingest/transform-rules?search={rule}"),
        )
        .await;
        let text = body.to_string();
        assert!(
            !text.contains(CANARY),
            "context canary 不得进入 DTO：{text}"
        );
        assert!(
            !text.contains("\"context\""),
            "自由形态 context 不得进入 DTO：{text}"
        );
        assert!(!text.contains("created_at"), "审计列不得进入 DTO：{text}");

        let row = item_by_id(&body, rule);
        assert_eq!(
            row["expression"],
            json!(r#"#{ "values": #{ "amount": ctx["qty"] } }"#)
        );
        assert_eq!(row["active"], json!(true));
        assert!(row["validAt"].is_string(), "生效起点 MUST 发布：{row}");
    })
    .await;
}

/// 记录列表：完整 wire 行（`timeline`）不进入 DTO；`qk_date` 以引用 ID 字符串承载。
#[tokio::test]
async fn ingest_record_list_dto_hides_wire_row_and_reference_date() {
    run_isolated(|pool, base| async move {
        let job = base + 31;
        let record = base + 32;
        insert_job(&pool, job, json!({ "scope": "m38-records" })).await;
        insert_wire_record(&pool, record, job).await;

        let body = get_json(
            &pool,
            &format!("/service/exchange-ingest/ingest-records?search={record}"),
        )
        .await;
        let text = body.to_string();
        assert!(
            !text.contains(CANARY),
            "wire 行 canary 不得进入 DTO：{text}"
        );
        assert!(
            !text.contains("\"timeline\""),
            "timeline 原文不得进入 DTO：{text}"
        );
        assert!(!text.contains("created_at"), "审计列不得进入 DTO：{text}");

        let row = item_by_id(&body, record);
        let date = row["date"].as_str().expect("qk_date MUST 为字符串引用 ID");
        assert_eq!(date, (record + 600_000).to_string());
        assert_eq!(row["source"], json!([job.to_string()]));
        assert!(row.get("timeline").is_none(), "{row}");
    })
    .await;
}

/// 动作反馈：成功响应只含计数与 job id（不含 wire 行/敏感键）。
#[tokio::test]
async fn run_feedback_publishes_counts_without_canary() {
    run_isolated(|pool, base| async move {
        let job = base + 41;
        let rule = base + 42;
        let record = base + 43;
        insert_job(
            &pool,
            job,
            json!({
                "scope": CANARY,
                "jobId": job.to_string(),
                "rulesApplied": 1,
                "recordsTotal": 1,
                "recordsTransformed": 1,
                "fieldsMapped": 1,
                "skipped": 0,
            }),
        )
        .await;
        insert_rule(&pool, rule, json!({ "mapping": CANARY })).await;
        insert_wire_record(&pool, record, job).await;

        let (status, body) = post_json(
            &pool,
            ctx_for(base + 940, true),
            &format!("/service/exchange-ingest/ingest-jobs/{job}/run"),
        )
        .await;
        assert_eq!(status, 200, "成功路径 MUST 200: {body}");
        assert_eq!(body["jobId"], json!(job.to_string()));
        assert_eq!(body["recordsTransformed"], json!(1), "{body}");
        let text = body.to_string();
        assert!(!text.contains(CANARY), "反馈不得携带 canary：{text}");
        assert!(!text.contains("timeline"), "反馈不得携带 wire 行：{text}");
    })
    .await;
}

/// 动作反馈（失败）：数据库错误原文（含回显行值）不得进入 HTTP 错误体，且文本有界。
#[tokio::test]
async fn failed_run_feedback_is_bounded_and_canary_free() {
    run_isolated(|pool, base| async move {
        let job = base + 51;
        let rule = base + 52;
        insert_job(&pool, job, json!({ "scope": "m38-feedback" })).await;
        // 让数据库错误文本回显 canary（真实约束错误会回显行值）
        sqlx::query(r#"UPDATE isahl."zc_id_oper-action_prj" SET code = $1 WHERE id = $2"#)
            .bind(CANARY)
            .bind(job)
            .execute(&pool)
            .await
            .expect("写入 canary 行值");
        insert_rule(&pool, rule, json!({ "mapping": CANARY })).await;
        insert_wire_record(&pool, base + 53, job).await;
        install_job_meta_failure_echoing_code(&pool).await;

        let (status, body) = post_json(
            &pool,
            ctx_for(base + 950, true),
            &format!("/service/exchange-ingest/ingest-jobs/{job}/run"),
        )
        .await;
        assert!(
            !(200..300).contains(&status),
            "注入故障 MUST 失败: {status} {body}"
        );
        let text = body.to_string();
        assert!(!text.contains(CANARY), "错误反馈不得回显数据库行值：{text}");
        let message = body["message"].as_str().expect("错误信封 message");
        assert!(
            message.chars().count() <= 240,
            "错误文本 MUST 有界：{}",
            message.chars().count()
        );
    })
    .await;
}
