//! Ingest 命令执行授权前置（change `fix-cta-architecture-deepening`，M38 Task 3 切片二）。
//!
//! 契约（`specs/cta-exchange-foundry/spec.md`）：注册路由
//! `POST /service/exchange-ingest/ingest-jobs/{id}/run` 在缺失实际
//! job read+update / active-rule read / record read+update 时拒绝，且 `OP-*` 主状态桥、
//! record `timeline`、job `meta`（摘要）与审计列均无变化——拒绝早于一切业务副作用。
//!
//! 覆盖：denial（无任何授权）、standalone（no-PDP 放行）、admin（evaluator 遍历兜底）、
//! 显式 prohibition（deny-overrides）。正向夹具 test-owned，不 skip。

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
    .bind(json!({"scope": "m38-preflight"}))
    .execute(pool)
    .await
    .expect("插入 IngestJob 夹具");
}

async fn insert_rule(pool: &PgPool, id: i64, expression: &str) {
    sqlx::query(
        r#"INSERT INTO isahl."zc_id_form-mapping"
               (id, code, notice, expression, active, created_by_id, updated_by_id)
           VALUES ($1, $2, $3, $4, TRUE, 1, 1)"#,
    )
    .bind(id)
    .bind(format!("M38-ING-RULE-{id}"))
    .bind(format!("M38 转化规则 {id}"))
    .bind(expression)
    .execute(pool)
    .await
    .expect("插入 TransformRule 夹具");
}

async fn insert_record(pool: &PgPool, id: i64, job: i64, timeline: serde_json::Value) {
    sqlx::query(
        r#"INSERT INTO ext_cta_extract.file_load
               (id, code, notice, timeline, ak_source, created_by_id, updated_by_id)
           VALUES ($1, $2, $3, $4, $5, 1, 1)"#,
    )
    .bind(id)
    .bind(format!("M38-ING-REC-{id}"))
    .bind(format!("M38 归属记录 {id}"))
    .bind(timeline)
    .bind(vec![job])
    .execute(pool)
    .await
    .expect("插入 IngestRecord 夹具");
}

async fn record_timeline(pool: &PgPool, id: i64) -> serde_json::Value {
    sqlx::query_scalar(r#"SELECT timeline FROM ext_cta_extract.file_load WHERE id = $1"#)
        .bind(id)
        .fetch_one(pool)
        .await
        .expect("回查 record timeline")
}

async fn job_meta(pool: &PgPool, id: i64) -> serde_json::Value {
    sqlx::query_scalar(r#"SELECT meta FROM isahl."zc_id_oper-action_prj" WHERE id = $1"#)
        .bind(id)
        .fetch_one(pool)
        .await
        .expect("回查 job meta")
}

fn run_uri(job: i64) -> String {
    format!("/service/exchange-ingest/ingest-jobs/{job}/run")
}

/// 缺实际 read/update 权限 ⇒ 拒绝且早于状态/业务/摘要/审计。
#[tokio::test]
async fn denial_rejects_before_status_business_or_summary() {
    run_isolated(|pool, base| async move {
        let job = base + 1;
        let rule = base + 2;
        let record = base + 3;
        let user = base + 900;
        insert_job(&pool, job).await;
        insert_rule(&pool, rule, r#"#{ "values": #{ "amount": ctx["qty"] } }"#).await;
        insert_record(&pool, record, job, json!({"qty": 3})).await;
        let before_timeline = record_timeline(&pool, record).await;
        let before_meta = job_meta(&pool, job).await;

        let (status, body) = post_json(&pool, ctx_for(user, false), &run_uri(job)).await;
        assert!(
            !(200..300).contains(&status),
            "无实际 job/rule/record 权限 MUST 拒绝（实际 {status}: {body}）"
        );
        assert_eq!(
            record_timeline(&pool, record).await,
            before_timeline,
            "拒绝不得回写 record timeline"
        );
        assert_eq!(job_meta(&pool, job).await, before_meta, "拒绝不得写摘要");
        assert_eq!(bridge_rows(&pool, job).await, 0, "拒绝不得写 OP-* 主状态桥");
    })
    .await;
}

/// standalone（无 PDP 客户端）保持放行：真实业务写与摘要按既有契约完成。
#[tokio::test]
async fn standalone_mode_runs_business_without_pdp() {
    run_isolated(|pool, base| async move {
        let job = base + 11;
        let rule = base + 12;
        let record = base + 13;
        let user = base + 901;
        insert_job(&pool, job).await;
        insert_rule(&pool, rule, r#"#{ "values": #{ "amount": ctx["qty"] } }"#).await;
        insert_record(&pool, record, job, json!({"qty": 3})).await;

        let (status, body) = post_json(&pool, ctx_for(user, true), &run_uri(job)).await;
        assert_eq!(status, 200, "standalone MUST 放行: {body}");
        assert_eq!(body["recordsTransformed"], json!(1), "{body}");
        assert_eq!(
            record_timeline(&pool, record).await["amount"],
            json!(3),
            "映射结果 MUST 回写 timeline"
        );
        assert_eq!(
            job_meta(&pool, job).await["recordsTransformed"],
            json!(1),
            "摘要 MUST 写回 job meta"
        );
    })
    .await;
}

/// admin 走既有 evaluator 遍历后兜底：remote 形态放行，契约不变。
#[tokio::test]
async fn admin_happy_path_authorizes_through_evaluator() {
    run_isolated(|pool, base| async move {
        let job = base + 21;
        let rule = base + 22;
        let record = base + 23;
        let user = attach_admin(&pool, base + 902).await;
        insert_job(&pool, job).await;
        insert_rule(&pool, rule, r#"#{ "values": #{ "amount": ctx["qty"] } }"#).await;
        insert_record(&pool, record, job, json!({"qty": 5})).await;

        let (status, body) = post_json(&pool, ctx_for(user, false), &run_uri(job)).await;
        assert_eq!(status, 200, "admin MUST 通过 evaluator 放行: {body}");
        assert_eq!(body["fieldsMapped"], json!(1), "{body}");
    })
    .await;
}

/// 显式 prohibition 优先于 admin 兜底，且在副作用之前。
#[tokio::test]
async fn explicit_prohibition_denies_admin_before_side_effects() {
    run_isolated(|pool, base| async move {
        let job = base + 31;
        let rule = base + 32;
        let record = base + 33;
        let user = attach_admin(&pool, base + 903).await;
        insert_job(&pool, job).await;
        insert_rule(&pool, rule, r#"#{ "values": #{ "amount": ctx["qty"] } }"#).await;
        insert_record(&pool, record, job, json!({"qty": 7})).await;
        prohibit(&pool, "ingest_jobs", job, &["update"]).await;
        let before_timeline = record_timeline(&pool, record).await;

        let (status, body) = post_json(&pool, ctx_for(user, false), &run_uri(job)).await;
        assert_eq!(
            status, 403,
            "显式 prohibition MUST 拒绝 admin（实际 {status}: {body}）"
        );
        assert_eq!(
            record_timeline(&pool, record).await,
            before_timeline,
            "拒绝不得回写 record"
        );
        assert_eq!(bridge_rows(&pool, job).await, 0, "拒绝不得写状态桥");
    })
    .await;
}
