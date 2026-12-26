//! file-adapters/assemble 组装端点集成测试（add-foundry-auto-file-import D5）：
//! 锚点 run 校验 → 规则落 form-mapping → job 落 oper-action（meta.pipeline）。
use actix_web::dev::Service as _;
use actix_web::{test, web, App, HttpMessage as _};
use common::context::RequestContext;
use serde_json::{json, Value};
use support::run_isolated;

#[path = "support/mod.rs"]
mod support;

/// job 夹具（与 authoritative_dto_test 同口径直插）。
async fn insert_job(pool: &sqlx::PgPool, id: i64, meta: Value) {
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
    .bind(meta)
    .execute(pool)
    .await
    .unwrap();
}

async fn post_assemble(pool: &sqlx::PgPool, uri: &str, body: Value) -> (u16, Value) {
    post_assemble_as(pool, support::ctx_for(9101, true), uri, body).await
}

async fn post_assemble_as(
    pool: &sqlx::PgPool,
    ctx: RequestContext,
    uri: &str,
    body: Value,
) -> (u16, Value) {
    let app = test::init_service(
        App::new()
            .app_data(web::Data::new(pool.clone()))
            .wrap_fn(move |req, srv| {
                req.extensions_mut().insert(ctx.clone());
                srv.call(req)
            })
            .configure(alioth_service_exchange_ingest::register_service_routes),
    )
    .await;
    let resp = test::TestRequest::post()
        .uri(uri)
        .set_json(body)
        .send_request(&app)
        .await;
    let status = resp.status().as_u16();
    let body: Value = serde_json::from_slice(
        &actix_web::body::to_bytes(resp.into_body())
            .await
            .unwrap_or_default(),
    )
    .unwrap_or(Value::Null);
    (status, body)
}

fn adapter_payload() -> Value {
    json!({
        "format": "csv",
        "columns": [
            { "src": "id", "tgt": "externalId", "type": "number", "ops": ["trim", "cast:number"] },
            { "src": "名称", "tgt": "name", "type": "string", "ops": ["trim"] },
        ],
        "cleaning": { "dropIfEmpty": ["name"] },
        "confidence": 0.9,
    })
}

/// 锚点 run 夹具（meta 指纹集，scope=file）。
async fn insert_anchor_run(pool: &sqlx::PgPool, run_id: i64, rel_path: &str) {
    sqlx::query(
        r#"INSERT INTO isahl."zc_id_oper-observe_prj"
               (id, code, notice, meta, created_by_id, updated_by_id,
                dk_scene, dk_factor, dk_function)
           VALUES ($1, $2, $3, $4, 1, 1,
                   (SELECT id FROM isahl.zc_id_scene WHERE code = 'JB' AND deleted_at IS NULL),
                   (SELECT id FROM isahl.zc_id_factor WHERE code = 'FRA' AND deleted_at IS NULL),
                   (SELECT id FROM isahl.zc_id_function WHERE code = '↑_HF' AND deleted_at IS NULL))"#,
    )
    .bind(run_id)
    .bind(format!("FILEADP-ANCHOR-{run_id}"))
    .bind(format!("文件发现锚点 {rel_path}"))
    .bind(json!({
        "scope": "file",
        "filePath": rel_path,
        "sha256": "a".repeat(64),
        "mtimeUnix": 0,
        "columns": ["id", "名称"],
        "rowCount": 3,
        "adapterSchema": "file-adapter/v1",
    }))
    .execute(pool)
    .await
    .unwrap();
}

#[tokio::test]
async fn assemble_creates_rule_and_job_with_pipeline_meta() {
    run_isolated(|pool, base| async move {
        // 起始清一次本前缀历史泄漏（序列 id 不落 purge 段，MUST 按 code 清）
        for sql in [
            r#"DELETE FROM isahl."zc_id_form-mapping" WHERE code LIKE 'FILEADP-%'"#,
            r#"DELETE FROM isahl."zc_id_oper-action_prj" WHERE code LIKE 'FILEADP-%'"#,
        ] {
            sqlx::query(sql).execute(&pool).await.unwrap();
        }
        let run_id = base + 71;
        let endpoint_id = base + 72;
        let job = base + 73;
        insert_job(&pool, job, json!({ "scope": "m38-assemble" })).await;
        insert_anchor_run(&pool, run_id, "imports/orders.csv").await;

        let (status, body) = post_assemble(
            &pool,
            "/service/exchange-ingest/file-adapters/assemble",
            json!({
                "runId": run_id,
                "endpointId": endpoint_id,
                "adapter": adapter_payload(),
            }),
        )
        .await;

        assert_eq!(status, 200, "组装应成功：{body}");
        let new_job_id = body["jobId"].as_str().expect("jobId 字符串（zuid）");

        // 规则行：表达式 = rhai 脚本契约（adapter_to_script 产物），列映射 + 清洗指令一一对应
        let (expr, ctx): (String, Value) = sqlx::query_as(
            r#"SELECT expression, context FROM isahl."zc_id_form-mapping" WHERE code = $1"#,
        )
        .bind(format!("FILEADP-R{run_id}"))
        .fetch_one(&pool)
        .await
        .unwrap();
        assert!(
            expr.contains(r#"out["externalId"]"#)
                && expr.contains("to_number(")
                && expr.contains(r#"out["name"]"#)
                && expr.contains(".trim();")
                && expr.contains(r#""drop_if_empty": ["name"]"#)
                && expr.contains(r#"#{ "values":"#),
            "脚本与 adapter 一一对应（rhai 契约，见 migrate-transform-rules-to-rhai）：{expr}"
        );
        assert_eq!(ctx["runId"], json!(run_id));
        // 规则↔作业绑定：运行期按 context.jobId 取规则（防跨作业串味）
        assert_eq!(
            ctx["jobId"],
            json!(new_job_id.to_string()),
            "assemble MUST 把 jobId 写入规则 context：{ctx}"
        );

        // job 行：meta.pipeline 记录编排
        let meta: Value =
            sqlx::query_scalar(r#"SELECT meta FROM isahl."zc_id_oper-action_prj" WHERE id = $1"#)
                .bind(new_job_id.parse::<i64>().unwrap())
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(meta["sourceKind"], json!("file"));
        assert_eq!(meta["pipeline"]["runRef"], json!(run_id));
        assert_eq!(meta["pipeline"]["endpointId"], json!(endpoint_id));
        assert_eq!(
            meta["pipeline"]["steps"],
            json!(["detect", "anchor", "generate", "review", "assemble", "run"])
        );

        // 结束清理：序列 id 行不落 purge 段，MUST 按 code 清（不毒化全局规则读取方）
        for sql in [
            r#"DELETE FROM isahl."zc_id_form-mapping" WHERE code LIKE 'FILEADP-%'"#,
            r#"DELETE FROM isahl."zc_id_oper-action_prj" WHERE code LIKE 'FILEADP-%'"#,
        ] {
            sqlx::query(sql).execute(&pool).await.unwrap();
        }
    })
    .await;
}

#[tokio::test]
async fn assemble_rejects_missing_anchor_run() {
    run_isolated(|pool, base| async move {
        insert_job(&pool, base + 74, json!({ "scope": "m38-assemble" })).await;
        let (status, _body) = post_assemble(
            &pool,
            "/service/exchange-ingest/file-adapters/assemble",
            json!({
                "runId": base + 999,
                "endpointId": base + 75,
                "adapter": adapter_payload(),
            }),
        )
        .await;
        assert!(
            (400..=404).contains(&status),
            "锚点缺失 MUST 4xx fail-closed：{status}"
        );
    })
    .await;
}

/// T4.3 授权拒绝路径：非 standalone + 无授权用户 ⇒ 403，且规则/job 零写入。
#[tokio::test]
async fn assemble_rejects_unauthorized_user_without_pdp() {
    run_isolated(|pool, base| async move {
        let run_id = base + 76;
        let endpoint_id = base + 77;
        insert_job(&pool, base + 78, json!({ "scope": "m38-assemble" })).await;
        insert_anchor_run(&pool, run_id, "imports/orders.csv").await;

        let (status, body) = post_assemble_as(
            &pool,
            support::ctx_for(base + 911, false),
            "/service/exchange-ingest/file-adapters/assemble",
            json!({
                "runId": run_id,
                "endpointId": endpoint_id,
                "adapter": adapter_payload(),
            }),
        )
        .await;
        assert_eq!(status, 403, "无授权用户 MUST 403（非 standalone）：{body}");

        let rule_count: i64 = sqlx::query_scalar(
            r#"SELECT count(*) FROM isahl."zc_id_form-mapping" WHERE code = $1"#,
        )
        .bind(format!("FILEADP-R{run_id}"))
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(rule_count, 0, "拒绝不得写规则行");
        let job_count: i64 = sqlx::query_scalar(
            r#"SELECT count(*) FROM isahl."zc_id_oper-action_prj" WHERE code = $1"#,
        )
        .bind(format!("FILEADP-J{run_id}"))
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(job_count, 0, "拒绝不得写 job 行");
    })
    .await;
}
