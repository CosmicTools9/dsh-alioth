//! Ingest run-wide 事务证据（change `fix-cta-architecture-deepening`，M38 Task 4 / design D5）。
//!
//! 契约（`specs/cta-exchange-foundry/spec.md` Requirement「Foundry execution runs are
//! business-atomic」）：record 回写与 job 摘要 `meta` 在**同一事务**——摘要阶段失败（真实数据库
//! 故障：`BEFORE UPDATE` 触发器 raise）时，之前已回写的 record 必须全部回滚，且审计列
//! （`updated_at`/`updated_by_id`）不得留下部分更新。
//!
//! 说明：晚失败由 test-owned 触发器注入（`support::install_job_meta_failure`，run 级清理时
//! `DROP TRIGGER/FUNCTION`），属于真实 DB 约束/触发器故障面，不是 mock。

mod support;

use serde_json::json;
use sqlx::PgPool;

use support::*;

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
    .bind(format!("M38-ING-JOB-{id}"))
    .bind(format!("M38 摄取作业 {id}"))
    .bind(json!({"scope": "m38-atomic"}))
    .execute(pool)
    .await
    .expect("插入 IngestJob 夹具");
}

async fn insert_rule(pool: &PgPool, id: i64) {
    sqlx::query(
        r#"INSERT INTO isahl."zc_id_form-mapping"
               (id, code, notice, expression, active, created_by_id, updated_by_id)
           VALUES ($1, $2, $3, $4, TRUE, 1, 1)"#,
    )
    .bind(id)
    .bind(format!("M38-ING-RULE-{id}"))
    .bind(format!("M38 转化规则 {id}"))
    // rhai 迁移后 expression = 脚本契约（旧文法 `target<=source` 已退役）。
    .bind(r#"#{ "values": #{ "amount": ctx["qty"] } }"#)
    .execute(pool)
    .await
    .expect("插入 TransformRule 夹具");
}

async fn insert_record(pool: &PgPool, id: i64, job: i64) {
    sqlx::query(
        r#"INSERT INTO ext_cta_extract.file_load
               (id, code, notice, timeline, ak_source, created_by_id, updated_by_id)
           VALUES ($1, $2, $3, $4, $5, 1, 1)"#,
    )
    .bind(id)
    .bind(format!("M38-ING-REC-{id}"))
    .bind(format!("M38 归属记录 {id}"))
    .bind(json!({"qty": 3}))
    .bind(vec![job])
    .execute(pool)
    .await
    .expect("插入 IngestRecord 夹具");
}

async fn record_state(pool: &PgPool, id: i64) -> (serde_json::Value, String) {
    sqlx::query_as::<_, (serde_json::Value, String)>(
        r#"SELECT timeline, updated_at::text FROM ext_cta_extract.file_load WHERE id = $1"#,
    )
    .bind(id)
    .fetch_one(pool)
    .await
    .expect("回查 record 状态")
}

async fn job_state(pool: &PgPool, id: i64) -> (serde_json::Value, String) {
    sqlx::query_as::<_, (serde_json::Value, String)>(
        r#"SELECT meta, updated_at::text FROM isahl."zc_id_oper-action_prj" WHERE id = $1"#,
    )
    .bind(id)
    .fetch_one(pool)
    .await
    .expect("回查 job 状态")
}

fn run_uri(job: i64) -> String {
    format!("/service/exchange-ingest/ingest-jobs/{job}/run")
}

/// 成功路径：record 回写与摘要同事务提交，摘要计数与实际写入一致。
#[tokio::test]
async fn successful_run_commits_records_and_summary_together() {
    run_isolated(|pool, base| async move {
        let job = base + 1;
        let rule = base + 2;
        let record_a = base + 3;
        let record_b = base + 4;
        insert_job(&pool, job).await;
        insert_rule(&pool, rule).await;
        insert_record(&pool, record_a, job).await;
        insert_record(&pool, record_b, job).await;

        let (status, body) = post_json(&pool, ctx_for(base + 900, true), &run_uri(job)).await;
        assert_eq!(status, 200, "成功路径 MUST 200: {body}");
        assert_eq!(body["recordsTotal"], json!(2), "{body}");
        assert_eq!(body["recordsTransformed"], json!(2), "{body}");
        let (timeline_a, _) = record_state(&pool, record_a).await;
        let (timeline_b, _) = record_state(&pool, record_b).await;
        assert_eq!(timeline_a["amount"], json!(3), "第一条 record MUST 已回写");
        assert_eq!(timeline_b["amount"], json!(3), "第二条 record MUST 已回写");
        let (meta, _) = job_state(&pool, job).await;
        assert_eq!(meta["recordsTransformed"], json!(2), "摘要 MUST 同事务提交");
    })
    .await;
}

/// 晚失败（摘要阶段）⇒ 整个 run 回滚：record 回写与审计列均回到运行前状态。
#[tokio::test]
async fn late_summary_failure_rolls_back_every_record() {
    run_isolated(|pool, base| async move {
        let job = base + 11;
        let rule = base + 12;
        let record_a = base + 13;
        let record_b = base + 14;
        let user = base + 901;
        insert_job(&pool, job).await;
        insert_rule(&pool, rule).await;
        insert_record(&pool, record_a, job).await;
        insert_record(&pool, record_b, job).await;
        let before_a = record_state(&pool, record_a).await;
        let before_b = record_state(&pool, record_b).await;
        let before_job = job_state(&pool, job).await;
        install_job_meta_failure(&pool).await;

        let (status, body) = post_json(&pool, ctx_for(user, true), &run_uri(job)).await;
        assert!(
            !(200..300).contains(&status),
            "摘要写入故障 MUST 使 run 失败（实际 {status}: {body}）"
        );
        assert_eq!(
            record_state(&pool, record_a).await,
            before_a,
            "第一条 record 的 timeline 与审计列 MUST 回滚"
        );
        assert_eq!(
            record_state(&pool, record_b).await,
            before_b,
            "第二条 record 的 timeline 与审计列 MUST 回滚"
        );
        assert_eq!(
            job_state(&pool, job).await,
            before_job,
            "失败 run 不得留下摘要（meta/审计列零变化）"
        );
    })
    .await;
}
