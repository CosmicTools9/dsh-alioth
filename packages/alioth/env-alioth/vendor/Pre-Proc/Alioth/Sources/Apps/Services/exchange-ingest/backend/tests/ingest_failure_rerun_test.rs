//! 接入失败原因留痕与失败范围重跑（change `add-ingest-failure-trail-and-rerun-failed`）。
//!
//! 契约：判脏行软删时同语句留 `timeline._failure`（映射值不回写）且仍不可见；失败明细可按任务读取；
//! `rerun-failed` 只处理带失败标记的记录（恢复 + `_attempts` 留痕 + 重新转化）；无失败记录 404 零写入。

mod support;

use actix_web::http::Method;
use serde_json::{json, Value};
use sqlx::PgPool;
use support::*;

const JOBS: &str = "/service/exchange-ingest/ingest-jobs";
const RECORDS: &str = "/service/exchange-ingest/ingest-records";
/// `qty` 缺失 ⇒ `amount` 跳过且行内无 `amount` ⇒ 判脏。
const DROP_RULE: &str = r#"#{ "values": #{ "amount": ctx["qty"] }, "drop_if_empty": ["amount"] }"#;

async fn insert_job(pool: &PgPool, id: i64) {
    sqlx::query(
        r#"INSERT INTO isahl."zc_id_oper-action_prj"
               (id, code, notice, meta, created_by_id, updated_by_id,
                dk_scene, dk_factor, dk_function)
           VALUES ($1, $2, $3, $4, 1, 1,
                   (SELECT id FROM isahl.zc_id_scene WHERE code = 'JB' AND deleted_at IS NULL),
                   (SELECT id FROM isahl.zc_id_factor WHERE code = 'FHC' AND deleted_at IS NULL),
                   (SELECT id FROM isahl.zc_id_function WHERE code = '↓_GG' AND deleted_at IS NULL))"#,
    )
    .bind(id)
    .bind(format!("M38-ING-FR-JOB-{id}"))
    .bind(format!("M38 失败重跑任务 {id}"))
    .bind(json!({"sourceKind": "manual"}))
    .execute(pool)
    .await
    .expect("插入任务夹具");
}

async fn insert_bound_rule(pool: &PgPool, id: i64, job: i64) {
    sqlx::query(
        r#"INSERT INTO isahl."zc_id_form-mapping"
               (id, code, notice, expression, active, context, valid_at, created_by_id, updated_by_id)
           VALUES ($1, $2, $3, $4, TRUE, $5, NOW(), 1, 1)"#,
    )
    .bind(id)
    .bind(format!("M38-ING-FR-RULE-{id}"))
    .bind(format!("M38 判脏规则 {id}"))
    .bind(DROP_RULE)
    .bind(json!({"jobId": job.to_string()}))
    .execute(pool)
    .await
    .expect("插入绑定规则夹具");
}

async fn insert_record(pool: &PgPool, id: i64, job: i64, timeline: Value) {
    sqlx::query(
        r#"INSERT INTO ext_cta_extract.file_load
               (id, code, notice, qk_date, timeline, ak_source, created_by_id, updated_by_id)
           VALUES ($1, $2, $3, $4, $5, $6, 1, 1)"#,
    )
    .bind(id)
    .bind(format!("M38-ING-FR-REC-{id}"))
    .bind(format!("M48 归属记录 {id}"))
    .bind(id + 600_000)
    .bind(timeline)
    .bind(vec![job])
    .execute(pool)
    .await
    .expect("插入记录夹具");
}

async fn record_state(pool: &PgPool, id: i64) -> (bool, Value) {
    let (deleted_at, timeline) =
        sqlx::query_as::<_, (Option<chrono::DateTime<chrono::Utc>>, Value)>(
            r#"SELECT deleted_at, COALESCE(timeline, '{}'::jsonb)
             FROM ext_cta_extract.file_load WHERE id = $1"#,
        )
        .bind(id)
        .fetch_one(pool)
        .await
        .expect("回查记录状态");
    (deleted_at.is_some(), timeline)
}

/// 夹具：任务 + 绑定判脏规则 + 三条记录（两条带 qty、一条脏行），返回 (job, good_a, good_b, bad)。
async fn fixture(pool: &PgPool, base: i64) -> (i64, i64, i64, i64) {
    let (job, rule, good_a, good_b, bad) = (base + 1, base + 2, base + 10, base + 11, base + 12);
    insert_job(pool, job).await;
    insert_bound_rule(pool, rule, job).await;
    insert_record(pool, good_a, job, json!({"qty": 3})).await;
    insert_record(pool, good_b, job, json!({"qty": 4})).await;
    insert_record(pool, bad, job, json!({"note": "no qty"})).await;
    (job, good_a, good_b, bad)
}

#[tokio::test]
async fn dropped_record_keeps_failure_reason_and_is_listed_per_job() {
    run_isolated(|pool, base| async move {
        let (job, _, _, bad) = fixture(&pool, base).await;
        let ctx = ctx_real(&pool, true).await;
        let (status, body) = call_json(
            &pool,
            ctx.clone(),
            Method::POST,
            &format!("{JOBS}/{job}/run"),
            None,
        )
        .await;
        assert_eq!(status, 200, "{body}");
        assert_eq!(body["recordsTotal"], json!(3), "{body}");
        assert_eq!(body["recordsTransformed"], json!(2), "{body}");
        assert_eq!(body["recordsDropped"], json!(1), "{body}");
        assert!(
            body.get("recordsRestored").is_none(),
            "全量执行不发布该键：{body}"
        );

        let (deleted, timeline) = record_state(&pool, bad).await;
        assert!(deleted, "判脏行 MUST 软删");
        let failure = &timeline["_failure"];
        assert_eq!(failure["reason"], json!("drop-if-empty"), "{timeline}");
        assert_eq!(failure["fields"], json!(["amount"]), "{timeline}");
        assert_eq!(failure["ruleId"], json!(base + 2), "{timeline}");
        assert!(failure["at"].is_string(), "{timeline}");
        assert!(
            timeline.get("amount").is_none(),
            "判脏行的映射值 MUST NOT 回写：{timeline}"
        );

        let gone = get_json(&pool, &format!("{RECORDS}/{bad}")).await;
        assert_eq!(gone["code"], json!("NOT_FOUND"), "判脏行仍不可见：{gone}");

        let (status, failures) = call_json(
            &pool,
            ctx.clone(),
            Method::GET,
            &format!("{JOBS}/{job}/failures"),
            None,
        )
        .await;
        assert_eq!(status, 200, "{failures}");
        assert_eq!(failures.as_array().map(Vec::len), Some(1), "{failures}");
        let row = &failures[0];
        assert_eq!(row["id"], json!(bad.to_string()), "{row}");
        assert_eq!(row["reason"], json!("drop-if-empty"), "{row}");
        assert_eq!(row["fields"], json!(["amount"]), "{row}");
        assert_eq!(row["ruleId"], json!((base + 2).to_string()), "{row}");
        assert!(row["failedAt"].is_string(), "{row}");
        assert_eq!(row["attempts"], json!([]), "{row}");
        assert!(
            row.get("_failure").is_none() && row.get("timeline").is_none(),
            "失败明细只发布允许键：{row}"
        );
    })
    .await;
}

#[tokio::test]
async fn rerun_failed_restores_fixed_record_and_then_reports_nothing_to_rerun() {
    run_isolated(|pool, base| async move {
        let (job, good_a, good_b, bad) = fixture(&pool, base).await;
        let ctx = ctx_real(&pool, true).await;
        let (_, first) = call_json(
            &pool,
            ctx.clone(),
            Method::POST,
            &format!("{JOBS}/{job}/run"),
            None,
        )
        .await;
        assert_eq!(first["recordsDropped"], json!(1), "{first}");

        // 源头修复：给判脏行补上 qty（仍是带失败标记的软删行）。
        sqlx::query(
            r#"UPDATE ext_cta_extract.file_load SET timeline = timeline || '{"qty": 9}'::jsonb
                WHERE id = $1"#,
        )
        .bind(bad)
        .execute(&pool)
        .await
        .unwrap();

        let (status, rerun) = call_json(
            &pool,
            ctx.clone(),
            Method::POST,
            &format!("{JOBS}/{job}/rerun-failed"),
            None,
        )
        .await;
        assert_eq!(status, 200, "{rerun}");
        assert_eq!(rerun["recordsTotal"], json!(1), "只重处理失败记录：{rerun}");
        assert_eq!(rerun["recordsTransformed"], json!(1), "{rerun}");
        assert_eq!(rerun["recordsDropped"], json!(0), "{rerun}");
        assert_eq!(rerun["recordsRestored"], json!(1), "{rerun}");

        let (deleted, timeline) = record_state(&pool, bad).await;
        assert!(!deleted, "转为合格的记录 MUST 恢复进清单");
        assert_eq!(timeline["qty"], json!(9), "{timeline}");
        assert_eq!(timeline["amount"], json!(9), "重新转化的映射值：{timeline}");
        assert!(
            timeline.get("_failure").is_none(),
            "恢复后 MUST 剥离 _failure：{timeline}"
        );
        assert_eq!(
            timeline["_attempts"].as_array().map(Vec::len),
            Some(1),
            "{timeline}"
        );
        assert_eq!(
            timeline["_attempts"][0]["reason"],
            json!("drop-if-empty"),
            "上次失败 MUST 追加留痕：{timeline}"
        );
        assert!(
            timeline["_attempts"][0]["restoredAt"].is_string(),
            "{timeline}"
        );

        let back = get_json(&pool, &format!("{RECORDS}/{bad}")).await;
        assert_eq!(back["data"]["id"], json!(bad.to_string()), "{back}");
        // 未失败的记录不在重跑范围内（映射值不变）。
        assert_eq!(record_state(&pool, good_a).await.1["amount"], json!(3));
        assert_eq!(record_state(&pool, good_b).await.1["amount"], json!(4));

        // 任务 lastRun 反映本次重跑（七键形状不变）。
        let detail = get_json(&pool, &format!("{JOBS}/{job}")).await;
        assert_eq!(
            detail["data"]["lastRun"]["recordsTotal"],
            json!(1),
            "{detail}"
        );
        assert_eq!(
            detail["data"]["lastRun"].as_object().map(|o| o.len()),
            Some(7),
            "{detail}"
        );

        let (_, failures) = call_json(
            &pool,
            ctx.clone(),
            Method::GET,
            &format!("{JOBS}/{job}/failures"),
            None,
        )
        .await;
        assert_eq!(failures, json!([]), "无失败记录 ⇒ 空列表：{failures}");

        let (status, again) = call_json(
            &pool,
            ctx.clone(),
            Method::POST,
            &format!("{JOBS}/{job}/rerun-failed"),
            None,
        )
        .await;
        assert_eq!(status, 404, "没有可重跑记录 MUST 404：{again}");
        assert!(
            !record_state(&pool, bad).await.0,
            "被拒重跑 MUST NOT 改写行"
        );
    })
    .await;
}

#[tokio::test]
async fn rerun_failed_drops_again_and_appends_attempt_history() {
    run_isolated(|pool, base| async move {
        let (job, _, _, bad) = fixture(&pool, base).await;
        let ctx = ctx_real(&pool, true).await;
        let (_, first) = call_json(
            &pool,
            ctx.clone(),
            Method::POST,
            &format!("{JOBS}/{job}/run"),
            None,
        )
        .await;
        assert_eq!(first["recordsDropped"], json!(1), "{first}");

        let (status, rerun) = call_json(
            &pool,
            ctx.clone(),
            Method::POST,
            &format!("{JOBS}/{job}/rerun-failed"),
            None,
        )
        .await;
        assert_eq!(status, 200, "{rerun}");
        assert_eq!(rerun["recordsTotal"], json!(1), "{rerun}");
        assert_eq!(rerun["recordsTransformed"], json!(0), "{rerun}");
        assert_eq!(
            rerun["recordsDropped"],
            json!(1),
            "仍判脏 MUST 再次软删：{rerun}"
        );
        assert_eq!(rerun["recordsRestored"], json!(1), "{rerun}");

        let (deleted, timeline) = record_state(&pool, bad).await;
        assert!(deleted, "仍判脏的记录 MUST 再次软删");
        assert_eq!(
            timeline["_failure"]["reason"],
            json!("drop-if-empty"),
            "{timeline}"
        );
        assert_eq!(
            timeline["_attempts"].as_array().map(Vec::len),
            Some(1),
            "上次失败 MUST 追加进 _attempts：{timeline}"
        );

        let (_, failures) = call_json(
            &pool,
            ctx.clone(),
            Method::GET,
            &format!("{JOBS}/{job}/failures"),
            None,
        )
        .await;
        assert_eq!(failures.as_array().map(Vec::len), Some(1), "{failures}");
        assert_eq!(
            failures[0]["attempts"].as_array().map(Vec::len),
            Some(1),
            "{failures}"
        );

        let gone = get_json(&pool, &format!("{RECORDS}/{bad}")).await;
        assert_eq!(gone["code"], json!("NOT_FOUND"), "{gone}");
    })
    .await;
}
