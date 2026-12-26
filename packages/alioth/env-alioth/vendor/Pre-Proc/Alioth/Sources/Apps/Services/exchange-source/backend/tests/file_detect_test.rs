//! file-sources/detect 无状态检测端点集成测试（add-foundry-auto-file-import D2）：
//! 白名单内清单 + 样例列、白名单外 403、**零写库**。
use actix_web::dev::Service as _;
use actix_web::{test, web, App, HttpMessage as _};
use common::context::RequestContext;
use serde_json::{json, Value};
use support::{insert_endpoint, run_isolated};

#[path = "support/mod.rs"]
mod support;

async fn post_as(pool: &sqlx::PgPool, ctx: RequestContext, uri: &str, body: Value) -> (u16, Value) {
    let app = test::init_service(
        App::new()
            .app_data(web::Data::new(pool.clone()))
            .wrap_fn(move |req, srv| {
                req.extensions_mut().insert(ctx.clone());
                srv.call(req)
            })
            .configure(alioth_service_exchange_source::register_service_routes),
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

async fn post_detect(pool: &sqlx::PgPool, uri: &str, body: Value) -> (u16, Value) {
    post_as(pool, support::ctx_for(9001, true), uri, body).await
}

fn csv_with_columns(columns: &[&str], rows: usize) -> String {
    let mut s = columns.join(",");
    s.push('\n');
    for i in 0..rows {
        s.push_str(&format!("{},row{}\n", i, i));
    }
    s
}

#[tokio::test]
async fn detect_lists_whitelisted_files_with_sample_columns_and_zero_writes() {
    run_isolated(|pool, base| async move {
        let tmp = tempfile::tempdir().unwrap();
        std::fs::write(
            tmp.path().join("orders.csv"),
            csv_with_columns(&["id", "name"], 3),
        )
        .unwrap();
        std::fs::write(tmp.path().join("notes.txt"), b"not supported").unwrap();

        insert_endpoint(
            &pool,
            base + 41,
            json!({
                "protocol": "file",
                "path": "/imports",
                "auth_type": "none",
                "kind": "file",
                "roots": [tmp.path().to_string_lossy()],
            }),
        )
        .await;

        // 起点计数（零写库断言基准）
        let before: i64 =
            sqlx::query_scalar(r#"SELECT count(*) FROM isahl."zc_id_oper-observe_prj""#)
                .fetch_one(&pool)
                .await
                .unwrap();

        let (status, body) = post_detect(
            &pool,
            "/service/exchange-source/file-sources/detect",
            json!({ "endpointId": base + 41, "path": tmp.path().to_string_lossy() }),
        )
        .await;

        assert_eq!(status, 200, "detect 应成功：{body}");
        let items = body.as_array().expect("响应应为清单数组");
        assert_eq!(items.len(), 2, "仅列 csv/txt 两个实体文件：{items:?}");
        let csv = items
            .iter()
            .find(|f| f["fileName"] == json!("orders.csv"))
            .expect("csv 条目在列");
        assert_eq!(csv["sampleColumns"], json!(["id", "name"]));
        assert_eq!(csv["magicOk"], json!(true));
        assert_eq!(csv["ext"], json!("csv"));
        // txt 扩展名不可识别 ⇒ magicOk=false
        let txt = items
            .iter()
            .find(|f| f["fileName"] == json!("notes.txt"))
            .expect("txt 条目在列");
        assert_eq!(txt["magicOk"], json!(false));

        // 零写库：探测后行数不变
        let after: i64 =
            sqlx::query_scalar(r#"SELECT count(*) FROM isahl."zc_id_oper-observe_prj""#)
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(before, after, "detect MUST 零写库");
    })
    .await;
}

#[tokio::test]
async fn detect_rejects_path_outside_whitelist() {
    run_isolated(|pool, base| async move {
        let tmp = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        insert_endpoint(
            &pool,
            base + 42,
            json!({
                "protocol": "file",
                "path": "/imports",
                "auth_type": "none",
                "kind": "file",
                "roots": [tmp.path().to_string_lossy()],
            }),
        )
        .await;

        let (status, _body) = post_detect(
            &pool,
            "/service/exchange-source/file-sources/detect",
            json!({ "endpointId": base + 42, "path": outside.path().to_string_lossy() }),
        )
        .await;

        assert_eq!(status, 403, "白名单外路径 MUST 拒绝");
    })
    .await;
}

#[tokio::test]
async fn detect_surfaces_endpoint_not_found() {
    run_isolated(|pool, base| async move {
        let tmp = tempfile::tempdir().unwrap();
        let (status, _body) = post_detect(
            &pool,
            "/service/exchange-source/file-sources/detect",
            json!({ "endpointId": base + 43, "path": tmp.path().to_string_lossy() }),
        )
        .await;
        assert_eq!(status, 404, "endpoint 缺失 MUST 404");
    })
    .await;
}

#[tokio::test]
async fn anchor_persists_fingerprint_only_run_and_returns_samples() {
    run_isolated(|pool, base| async move {
        let tmp = tempfile::tempdir().unwrap();
        std::fs::write(tmp.path().join("orders.csv"), csv_with_columns(&["id", "name"], 3))
            .unwrap();
        insert_endpoint(
            &pool,
            base + 51,
            json!({
                "protocol": "file",
                "path": "/imports",
                "auth_type": "none",
                "kind": "file",
                "roots": [tmp.path().to_string_lossy()],
            }),
        )
        .await;

        let (status, body) = post_detect(
            &pool,
            "/service/exchange-source/file-sources/anchor",
            json!({ "endpointId": (base + 51).to_string(), "path": tmp.path().join("orders.csv").to_string_lossy() }),
        )
        .await;

        assert_eq!(status, 200, "锚点应成功：{body}");
        let run_id = body["runId"]
            .as_str()
            .expect("runId MUST be a JSON string (serde_zuid)")
            .parse::<i64>()
            .expect("runId parses");
        let fp = &body["fingerprint"];
        assert_eq!(fp["adapterSchema"], json!("file-adapter/v1"));
        assert_eq!(fp["columns"], json!(["id", "name"]));
        assert_eq!(fp["rowCount"], json!(3));
        assert!(fp["sha256"].as_str().unwrap().len() == 64, "sha256 hex");
        // 样例行仅入响应体
        assert_eq!(body["sampleColumns"], json!(["id", "name"]));
        assert_eq!(body["sampleRows"].as_array().unwrap().len(), 3);
        // run 落库且 meta 仅指纹集（无样例行原文）
        let meta: Value = sqlx::query_scalar(
            r#"SELECT meta FROM isahl."zc_id_oper-observe_prj" WHERE id = $1"#,
        )
        .bind(run_id)
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(meta["scope"], json!("file"));
        assert_eq!(meta["sha256"], fp["sha256"]);
        assert!(meta.get("sampleRows").is_none(), "样例行原文不得入 meta：{meta}");
        let meta_text = meta.to_string();
        assert!(
            !meta_text.contains("row0"),
            "样例行数据不得入 meta：{meta_text}"
        );
    })
    .await;
}

#[tokio::test]
async fn anchor_rejects_path_outside_whitelist() {
    run_isolated(|pool, base| async move {
        let tmp = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        insert_endpoint(
            &pool,
            base + 52,
            json!({
                "protocol": "file",
                "path": "/imports",
                "auth_type": "none",
                "kind": "file",
                "roots": [tmp.path().to_string_lossy()],
            }),
        )
        .await;
        let (status, _body) = post_detect(
            &pool,
            "/service/exchange-source/file-sources/anchor",
            json!({ "endpointId": base + 52, "path": outside.path().to_string_lossy() }),
        )
        .await;
        assert_eq!(status, 403, "白名单外锚点 MUST 拒绝");
    })
    .await;
}

/// T4.3 授权拒绝路径：非 standalone + 无授权用户 ⇒ 403 且零写库（不落锚点 run）。
#[tokio::test]
async fn anchor_rejects_unauthorized_user_without_pdp() {
    run_isolated(|pool, base| async move {
        let tmp = tempfile::tempdir().unwrap();
        std::fs::write(
            tmp.path().join("orders.csv"),
            csv_with_columns(&["id", "name"], 2),
        )
        .unwrap();
        let endpoint_id = base + 61;
        insert_endpoint(
            &pool,
            endpoint_id,
            json!({
                "protocol": "file",
                "path": "/imports",
                "auth_type": "none",
                "kind": "file",
                "roots": [tmp.path().to_string_lossy()],
            }),
        )
        .await;

        let (status, body) = post_as(
            &pool,
            support::ctx_for(base + 951, false),
            "/service/exchange-source/file-sources/anchor",
            json!({
                "endpointId": endpoint_id,
                "path": tmp.path().join("orders.csv").to_string_lossy(),
            }),
        )
        .await;
        assert_eq!(status, 403, "无授权用户 MUST 403（非 standalone）：{body}");
        let run_count: i64 = sqlx::query_scalar(
            r#"SELECT count(*) FROM isahl."zc_id_oper-observe_prj" WHERE fk_subject = $1"#,
        )
        .bind(endpoint_id)
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(run_count, 0, "拒绝不得落锚点 run");
    })
    .await;
}

/// 真实导出文件常有标题行：`headerRow` 必须与装载期同源（抽样列名 = 表头行列名），
/// 且锚点 run MUST 关联探测端点（`fk_subject`），否则源发现模块判「关联端点缺失」。
#[tokio::test]
async fn anchor_honors_header_row_and_links_endpoint() {
    run_isolated(|pool, base| async move {
        let tmp = tempfile::tempdir().unwrap();
        // 第 1 行 = 标题行（单列），第 2 行 = 真实表头
        std::fs::write(
            tmp.path().join("summary.csv"),
            "2025年7月供应商付款统计表\n供应商,金额,备注\n新疆八方鸿源物流有限公司,1979192.85,7月-项目\n新疆八方鸿源物流有限公司,65964.38,7月-项目\n",
        )
        .unwrap();
        let endpoint = base + 61;
        insert_endpoint(
            &pool,
            endpoint,
            json!({
                "protocol": "file",
                "path": "/imports",
                "auth_type": "none",
                "kind": "file",
                "roots": [tmp.path().to_string_lossy()],
            }),
        )
        .await;

        let (status, body) = post_detect(
            &pool,
            "/service/exchange-source/file-sources/anchor",
            json!({
                "endpointId": endpoint.to_string(),
                "path": tmp.path().join("summary.csv").to_string_lossy(),
                "headerRow": 2,
            }),
        )
        .await;

        assert_eq!(status, 200, "锚点应成功：{body}");
        assert_eq!(
            body["sampleColumns"],
            json!(["供应商", "金额", "备注"]),
            "headerRow=2 ⇒ 列名取自第 2 行（标题行不成列）"
        );
        assert_eq!(body["fingerprint"]["rowCount"], json!(2), "数据行不含标题/表头行");

        let run_id: i64 = body["runId"]
            .as_str()
            .expect("runId string")
            .parse()
            .expect("runId parses");
        let subject: Option<i64> = sqlx::query_scalar(
            r#"SELECT fk_subject FROM isahl."zc_id_oper-observe_prj" WHERE id = $1"#,
        )
        .bind(run_id)
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(subject, Some(endpoint), "锚点 run MUST 关联探测端点（fk_subject）");
    })
    .await;
}

/// 目录不能建立锚点：返回可执行指引，不透传 OS 原始错误。
#[tokio::test]
async fn anchor_rejects_directory_with_actionable_message() {
    run_isolated(|pool, base| async move {
        let tmp = tempfile::tempdir().unwrap();
        let endpoint = base + 62;
        insert_endpoint(
            &pool,
            endpoint,
            json!({
                "protocol": "file",
                "path": "/imports",
                "auth_type": "none",
                "kind": "file",
                "roots": [tmp.path().to_string_lossy()],
            }),
        )
        .await;

        let (status, body) = post_detect(
            &pool,
            "/service/exchange-source/file-sources/anchor",
            json!({ "endpointId": endpoint.to_string(), "path": tmp.path().to_string_lossy() }),
        )
        .await;

        assert_eq!(status, 400, "目录锚点应被拒：{body}");
        let msg = body.to_string();
        assert!(msg.contains("选此文件"), "错误须给出可执行指引：{msg}");
        assert!(!msg.contains("os error 21"), "不暴露 OS 原始错误：{msg}");
    })
    .await;
}
