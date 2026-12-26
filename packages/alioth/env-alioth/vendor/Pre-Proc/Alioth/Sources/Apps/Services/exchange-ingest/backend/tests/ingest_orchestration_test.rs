//! 接入任务编排完整性与规则绑定校验（change `fix-ingest-orchestration-integrity`）。
//!
//! 契约：任务写径必填 / 分区 / 唯一 / 保留键校验；编排键写后可读回；更新合并写不抹运行摘要；
//! 任务读径排除 `LB-` 定位补全运行行；规则 `context.jobId` MUST 引用活动接入任务。

mod support;

use actix_web::http::Method;
use common::context::RequestContext;
use serde_json::{json, Value};
use sqlx::PgPool;
use support::*;

const JOBS: &str = "/service/exchange-ingest/ingest-jobs";
const RULES: &str = "/service/exchange-ingest/transform-rules";
const EXPRESSION: &str = r#"#{ "values": #{ "x": ctx["y"] } }"#;

fn code(base: i64, tag: &str) -> String {
    format!("{}{tag}", write_code_prefix(base))
}

fn id_of(body: &Value) -> String {
    body["id"]
        .as_str()
        .unwrap_or_else(|| panic!("创建响应 MUST 含字符串 id：{body}"))
        .to_string()
}

async fn create(pool: &PgPool, ctx: RequestContext, uri: &str, body: Value) -> (u16, Value) {
    call_json(pool, ctx, Method::POST, uri, Some(body)).await
}

async fn live_count(pool: &PgPool, sql: &'static str, code: &str) -> i64 {
    sqlx::query_scalar(sql)
        .bind(code)
        .fetch_one(pool)
        .await
        .expect("回查活动行")
}

async fn live_jobs(pool: &PgPool, code: &str) -> i64 {
    live_count(
        pool,
        r#"SELECT COUNT(*) FROM isahl."zc_id_oper-action_prj"
            WHERE code = $1 AND deleted_at IS NULL"#,
        code,
    )
    .await
}

async fn live_rules(pool: &PgPool, code: &str) -> i64 {
    live_count(
        pool,
        r#"SELECT COUNT(*) FROM isahl."zc_id_form-mapping"
            WHERE code = $1 AND deleted_at IS NULL"#,
        code,
    )
    .await
}

async fn row_meta(pool: &PgPool, id: &str) -> Value {
    sqlx::query_scalar(
        r#"SELECT meta FROM isahl."zc_id_oper-action_prj"
            WHERE id = $1 AND deleted_at IS NULL"#,
    )
    .bind(id.parse::<i64>().expect("id 为数值"))
    .fetch_one(pool)
    .await
    .expect("回查任务 meta")
}

/// 直插夹具：带运行摘要的任务行（通用端点已拒绝保留键，只能由服务端路径产生）。
async fn insert_summary_job(pool: &PgPool, id: i64) {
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
    .bind(format!("M38-ING-SUM-JOB-{id}"))
    .bind(format!("M38 运行摘要任务 {id}"))
    .bind(json!({
        "jobId": id.to_string(),
        "rulesApplied": 4,
        "recordsTotal": 9,
        "recordsTransformed": 7,
        "fieldsMapped": 11,
        "skipped": 2,
    }))
    .execute(pool)
    .await
    .expect("插入带运行摘要的任务夹具");
}

/// 直插夹具：定位补全运行行（`LB-` 前缀，exchange-spacetime 写入同一叶表）。
async fn insert_location_backfill_run(pool: &PgPool, id: i64, base: i64) -> String {
    let code = format!("LB-M38-{base}");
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
    .bind(&code)
    .bind(format!("M38 补定位运行 {id}"))
    .bind(json!({"source": "m38", "rows": 3}))
    .execute(pool)
    .await
    .expect("插入定位补全运行行夹具");
    code
}

#[tokio::test]
async fn job_create_requires_code_and_name_and_rejects_bad_codes_and_meta() {
    run_isolated(|pool, base| async move {
        let ctx = ctx_real(&pool, true).await;
        let good = code(base, "JOB-A");
        for (label, body) in [
            ("空载荷", json!({})),
            ("缺名称", json!({"code": good})),
            ("缺编码", json!({"name": "无编码任务"})),
            (
                "LB- 分区",
                json!({"code": format!("LB-{base}"), "name": "补全分区任务"}),
            ),
            (
                "C4D- 分区",
                json!({"code": format!("C4D-{base}"), "name": "想定分区任务"}),
            ),
            (
                "保留键",
                json!({"code": good, "name": "伪造摘要", "meta": {"recordsTotal": 3}}),
            ),
            (
                "内部键",
                json!({"code": good, "name": "伪造装配", "meta": {"pipeline": {"steps": []}}}),
            ),
            (
                "调度非对象",
                json!({"code": good, "name": "调度错型", "meta": {"schedule": "daily"}}),
            ),
            (
                "meta 非对象",
                json!({"code": good, "name": "meta 错型", "meta": ["a"]}),
            ),
        ] {
            let (status, out) = create(&pool, ctx.clone(), JOBS, body).await;
            assert_eq!(status, 400, "{label} MUST 400（实际 {status}: {out}）");
        }
        assert_eq!(live_jobs(&pool, &good).await, 0, "被拒请求 MUST NOT 落行");

        let (status, body) = create(
            &pool,
            ctx.clone(),
            JOBS,
            json!({
                "code": good,
                "name": "接入任务甲",
                "meta": {
                    "sourceKind": "manual",
                    "runMode": "manual",
                    "schedule": {"type": "manual"},
                    "owner": "ops-team",
                },
            }),
        )
        .await;
        assert_eq!(status, 201, "{body}");
        assert_eq!(body["sourceKind"], json!("manual"));
        assert_eq!(body["runMode"], json!("manual"));
        assert_eq!(body["schedule"], json!({"type": "manual"}));
        assert_eq!(body["owner"], json!("ops-team"));
        assert!(body["lastRun"].is_null(), "从未运行 ⇒ lastRun null：{body}");

        let (status, body) = create(
            &pool,
            ctx.clone(),
            JOBS,
            json!({"code": good, "name": "重复编码任务"}),
        )
        .await;
        assert_eq!(status, 409, "重复编码 MUST 409：{body}");
        assert!(body["message"].to_string().contains(&good), "{body}");
        assert_eq!(live_jobs(&pool, &good).await, 1, "冲突 MUST NOT 落行");
    })
    .await;
}

#[tokio::test]
async fn job_orchestration_keys_read_back_and_update_merges_meta() {
    run_isolated(|pool, base| async move {
        let ctx = ctx_real(&pool, true).await;
        let summary_job = base + 1;
        insert_summary_job(&pool, summary_job).await;
        let orchestration_code = code(base, "JOB-B");
        let (status, body) = create(
            &pool,
            ctx.clone(),
            JOBS,
            json!({
                "code": orchestration_code,
                "name": "接入任务乙",
                "meta": {"sourceKind": "file", "runMode": "scheduled", "schedule": {"type": "cron", "expr": "0 3 * * *"}, "owner": "night-ops"},
            }),
        )
        .await;
        assert_eq!(status, 201, "{body}");
        let orchestration_id = id_of(&body);

        // 写后读回（清单 + 详情）；未提供编排键的行四个键为 null。
        let list = get_json(
            &pool,
            &format!("{JOBS}?search=M38-ING-SUM-JOB-{summary_job}"),
        )
        .await;
        let summary_row = &list["data"]["items"][0];
        assert_eq!(summary_row["sourceKind"], Value::Null, "{summary_row}");
        assert_eq!(summary_row["runMode"], Value::Null, "{summary_row}");
        assert_eq!(summary_row["schedule"], Value::Null, "{summary_row}");
        assert_eq!(summary_row["owner"], Value::Null, "{summary_row}");
        let detail = get_json(&pool, &format!("{JOBS}/{orchestration_id}")).await;
        let row = &detail["data"];
        assert_eq!(row["sourceKind"], json!("file"), "{row}");
        assert_eq!(row["runMode"], json!("scheduled"), "{row}");
        assert_eq!(row["schedule"]["type"], json!("cron"), "{row}");
        assert_eq!(row["owner"], json!("night-ops"), "{row}");

        // 更新：合并写——改编排键不抹运行摘要。
        let user = attach_admin(&pool, base + 900).await;
        let admin = ctx_for(user, false);
        let (status, body) = call_json(
            &pool,
            admin.clone(),
            Method::PUT,
            &format!("{JOBS}/{summary_job}"),
            Some(json!({"meta": {"runMode": "scheduled"}})),
        )
        .await;
        assert_eq!(status, 200, "{body}");
        assert_eq!(body["data"]["runMode"], json!("scheduled"), "{body}");
        assert_eq!(body["data"]["lastRun"]["rulesApplied"], json!(4), "{body}");
        assert_eq!(body["data"]["lastRun"]["recordsTotal"], json!(9), "{body}");
        let stored = row_meta(&pool, &summary_job.to_string()).await;
        assert_eq!(stored["recordsTransformed"], json!(7), "{stored}");

        let (status, body) = call_json(
            &pool,
            admin.clone(),
            Method::PUT,
            &format!("{JOBS}/{summary_job}"),
            Some(json!({"meta": {"recordsDropped": 99}})),
        )
        .await;
        assert_eq!(status, 400, "更新携带保留键 MUST 400：{body}");
        let (status, body) = call_json(
            &pool,
            admin.clone(),
            Method::PUT,
            &format!("{JOBS}/{summary_job}"),
            Some(json!({"code": orchestration_code})),
        )
        .await;
        assert_eq!(status, 409, "更新改成他人编码 MUST 409：{body}");
        assert_eq!(
            row_meta(&pool, &summary_job.to_string()).await["recordsDropped"],
            Value::Null,
            "被拒更新 MUST NOT 改写 meta"
        );
    })
    .await;
}

#[tokio::test]
async fn job_reads_exclude_location_backfill_run_rows() {
    run_isolated(|pool, base| async move {
        let backfill_id = base + 2;
        let backfill_code = insert_location_backfill_run(&pool, backfill_id, base).await;
        let ctx = ctx_real(&pool, true).await;
        let (status, body) = create(
            &pool,
            ctx,
            JOBS,
            json!({"code": code(base, "JOB-C"), "name": "接入任务丙"}),
        )
        .await;
        assert_eq!(status, 201, "{body}");

        let list = get_json(&pool, &format!("{JOBS}?search={backfill_code}")).await;
        assert_eq!(
            list["data"]["total"],
            json!(0),
            "定位补全运行行 MUST NOT 出现在任务清单：{list}"
        );
        let detail = get_json(&pool, &format!("{JOBS}/{backfill_id}")).await;
        assert_eq!(detail["code"], json!("NOT_FOUND"), "{detail}");
        assert!(
            !alioth_service_exchange_ingest::repositories::ingest_job_exists(&pool, backfill_id)
                .await
                .unwrap(),
            "定位补全运行行 MUST NOT 被判定为接入任务"
        );
    })
    .await;
}

#[tokio::test]
async fn rule_binding_requires_existing_job_and_generic_rules_pass() {
    run_isolated(|pool, base| async move {
        let ctx = ctx_real(&pool, true).await;
        let backfill_id = base + 3;
        insert_location_backfill_run(&pool, backfill_id, base).await;
        let (status, body) = create(
            &pool,
            ctx.clone(),
            JOBS,
            json!({"code": code(base, "JOB-R"), "name": "被绑定任务"}),
        )
        .await;
        assert_eq!(status, 201, "{body}");
        let job_id = id_of(&body);

        for (label, context) in [
            ("不存在任务", json!({"jobId": "999999999999"})),
            ("补全运行行", json!({"jobId": backfill_id.to_string()})),
            ("jobId 非数值", json!({"jobId": "abc"})),
        ] {
            let rule_code = code(base, &format!("RULE-BAD-{label}"));
            let (status, out) = create(
                &pool,
                ctx.clone(),
                RULES,
                json!({
                    "code": rule_code,
                    "name": "孤儿规则",
                    "expression": EXPRESSION,
                    "context": context,
                    "active": true,
                }),
            )
            .await;
            assert_eq!(status, 400, "{label} MUST 400（实际 {status}: {out}）");
            assert_eq!(live_rules(&pool, &rule_code).await, 0, "被拒规则 MUST NOT 落行");
        }
        let (status, out) = create(
            &pool,
            ctx.clone(),
            RULES,
            json!({
                "code": code(base, "RULE-CTX"),
                "name": "context 非对象",
                "expression": EXPRESSION,
                "context": "job-1",
                "active": true,
            }),
        )
        .await;
        assert_eq!(status, 400, "context 非对象 MUST 400：{out}");

        let (status, body) = create(
            &pool,
            ctx.clone(),
            RULES,
            json!({
                "code": code(base, "RULE-GENERIC"),
                "name": "通用规则",
                "expression": EXPRESSION,
                "active": true,
            }),
        )
        .await;
        assert_eq!(status, 201, "不带 jobId 的通用规则 MUST 放行：{body}");
        let generic_id = id_of(&body);

        let (status, body) = create(
            &pool,
            ctx.clone(),
            RULES,
            json!({
                "code": code(base, "RULE-BOUND"),
                "name": "绑定规则",
                "expression": EXPRESSION,
                "context": {"jobId": job_id},
                "active": true,
            }),
        )
        .await;
        assert_eq!(status, 201, "绑定已存在任务 MUST 放行：{body}");

        let user = attach_admin(&pool, base + 901).await;
        let (status, body) = call_json(
            &pool,
            ctx_for(user, false),
            Method::PUT,
            &format!("{RULES}/{generic_id}"),
            Some(json!({"context": {"jobId": "999999999999"}})),
        )
        .await;
        assert_eq!(status, 400, "更新绑定不存在任务 MUST 400：{body}");
        let stored: Option<Value> = sqlx::query_scalar(
            r#"SELECT context FROM isahl."zc_id_form-mapping" WHERE id = $1 AND deleted_at IS NULL"#,
        )
        .bind(generic_id.parse::<i64>().unwrap())
        .fetch_one(&pool)
        .await
        .unwrap();
        assert!(
            stored.as_ref().is_none_or(Value::is_null),
            "被拒更新 MUST NOT 改写规则 context：{stored:?}"
        );
    })
    .await;
}
