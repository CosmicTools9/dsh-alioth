//! 列表 DTO allowlist 与敏感 canary（change `fix-cta-architecture-deepening` M38 Task 5.3）。
//!
//! 契约（design D2）：`settings` / `enc_fields` / 原始 `meta` / URL userinfo 与 query 凭据 /
//! 原始出向错误 / 系统审计列 MUST NOT 进入列表 DTO；可公开事实（配置原义、最近 probe、
//! scope）仍然可得。scope-only meta 保持 never-run（`lastProbe = null`），不派生业务状态。

mod support;

use actix_web::{test, web, App};
use serde_json::{json, Value};
use sqlx::PgPool;

use support::*;

const CANARY: &str = "CANARY-M38B-SECRET";

async fn get_json(pool: &PgPool, uri: &str) -> Value {
    let app = test::init_service(
        App::new()
            .app_data(web::Data::new(pool.clone()))
            .configure(alioth_service_exchange_source::register_service_routes),
    )
    .await;
    let body = test::call_and_read_body(&app, test::TestRequest::get().uri(uri).to_request()).await;
    serde_json::from_slice(&body).expect("列表路由 MUST 返回 JSON")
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

#[tokio::test]
async fn endpoint_list_dto_is_allowlisted_and_canary_free() {
    run_isolated(|pool, base| async move {
        let endpoint = base + 41;
        insert_endpoint(
            &pool,
            endpoint,
            json!({
                "protocol": "openapi",
                "path": "/orders",
                "auth_type": "apiKey",
                "base_url": format!("https://ops:{CANARY}@erp.example/api?token={CANARY}"),
                "nested": { "secret": CANARY },
            }),
        )
        .await;
        sqlx::query(
            r#"UPDATE isahl."zc_id_prot-openapi_config" SET enc_fields = $1 WHERE id = $2"#,
        )
        .bind(json!({ "password": CANARY }))
        .bind(endpoint)
        .execute(&pool)
        .await
        .expect("写入 enc_fields canary");

        let body = get_json(&pool, "/service/exchange-source/connection-endpoints").await;
        assert_camel_case_keys(&body["data"]["items"]);
        let text = body.to_string();
        assert!(!text.contains(CANARY), "canary 不得进入列表 DTO：{text}");
        assert!(
            !text.contains("enc_fields"),
            "enc_fields 不得进入 DTO：{text}"
        );
        assert!(
            !text.contains("\"settings\""),
            "原始 settings 不得进入 DTO：{text}"
        );
        assert!(!text.contains("created_at"), "审计列不得进入 DTO：{text}");

        let row = &body["data"]["items"][0];
        assert_eq!(row["protocol"], json!("openapi"));
        assert_eq!(row["authType"], json!("apiKey"));
        assert_eq!(row["path"], json!("/orders"));
        // base_url 只发布布尔能力（不发布 URL 本体，避免 userinfo/query 泄漏）
        assert_eq!(row["hasBaseUrl"], json!(true));
    })
    .await;
}

#[tokio::test]
async fn run_list_dto_exposes_scope_and_probe_but_not_raw_meta_or_error() {
    run_isolated(|pool, base| async move {
        let endpoint = base + 51;
        insert_endpoint(
            &pool,
            endpoint,
            json!({ "base_url": "http://127.0.0.1:9/" }),
        )
        .await;

        // scope-only meta ⇒ never-run（lastProbe=null，不猜失败态）
        let never_run = base + 52;
        insert_run(&pool, never_run, endpoint).await;
        sqlx::query(r#"UPDATE isahl."zc_id_oper-observe_prj" SET meta = $1 WHERE id = $2"#)
            .bind(json!({ "scope": "s-never" }))
            .bind(never_run)
            .execute(&pool)
            .await
            .expect("写入 scope-only meta");

        // 真实 probe meta（原始 error 含 URL 凭据 canary）
        let probed = base + 53;
        insert_run(&pool, probed, endpoint).await;
        sqlx::query(r#"UPDATE isahl."zc_id_oper-observe_prj" SET meta = $1 WHERE id = $2"#)
            .bind(json!({
                "scope": "s-probed",
                "ok": false,
                "statusCode": 503,
                "latencyMs": 7,
                "checkedAt": "2026-10-30T00:00:00Z",
                "endpointCode": "ep-1",
                "error": format!("https://ops:{CANARY}@x.example/y?t={CANARY}"),
                "extra": CANARY,
            }))
            .bind(probed)
            .execute(&pool)
            .await
            .expect("写入 probe meta");

        let body = get_json(&pool, "/service/exchange-source/discovery-runs").await;
        let text = body.to_string();
        assert!(
            !text.contains(CANARY),
            "原始 meta/错误 canary 不得进入 DTO：{text}"
        );
        assert!(!text.contains("\"meta\""), "原始 meta 不得进入 DTO：{text}");
        assert!(!text.contains("created_at"), "审计列不得进入 DTO：{text}");

        let items = body["data"]["items"].as_array().expect("items");
        let never = items
            .iter()
            .find(|row| row["id"] == json!(never_run.to_string()))
            .expect("never-run 行");
        assert_eq!(never["scope"], json!("s-never"));
        assert!(
            never["lastProbe"].is_null(),
            "scope-only meta MUST 为 never-run"
        );

        let hit = items
            .iter()
            .find(|row| row["id"] == json!(probed.to_string()))
            .expect("probed 行");
        assert_eq!(hit["scope"], json!("s-probed"));
        assert_eq!(hit["lastProbe"]["ok"], json!(false));
        assert_eq!(hit["lastProbe"]["statusCode"], json!(503));
        assert!(
            hit["lastProbe"].get("error").is_none(),
            "outbound 错误不得进入 lastProbe"
        );
    })
    .await;
}

/// probe meta 逐键形状/类型校验：`ok` 非 boolean / 数字为字符串 / 嵌套对象或 canary
/// ⇒ `lastProbe` 整体 NULL（不得部分采信），且 JSON keyset 全 camelCase。
#[tokio::test]
async fn malformed_probe_meta_is_not_trusted_and_keyset_is_camel_case() {
    run_isolated(|pool, base| async move {
        let endpoint = base + 81;
        insert_endpoint(&pool, endpoint, json!({ "base_url": "http://127.0.0.1:9/" })).await;

        let malformed = [
            json!({"scope": "m41-bad-ok", "ok": "false", "statusCode": 200, "latencyMs": 5, "checkedAt": "2026-10-30T00:00:00Z", "endpointCode": "ep-1"}),
            json!({"scope": "m41-bad-status", "ok": false, "statusCode": "503", "latencyMs": 7, "checkedAt": "2026-10-30T00:00:00Z", "endpointCode": "ep-1"}),
            json!({"scope": "m41-bad-latency", "ok": true, "statusCode": 200, "latencyMs": {"n": CANARY}, "checkedAt": "2026-10-30T00:00:00Z", "endpointCode": "ep-1"}),
            json!({"scope": "m41-bad-checked", "ok": true, "statusCode": 200, "latencyMs": 7, "checkedAt": 123, "endpointCode": "ep-1"}),
            json!({"scope": "m41-bad-endpoint", "ok": true, "statusCode": 200, "latencyMs": 7, "checkedAt": "2026-10-30T00:00:00Z", "endpointCode": {"code": CANARY}}),
        ];
        for (offset, meta) in malformed.into_iter().enumerate() {
            let run = base + 82 + offset as i64;
            insert_run(&pool, run, endpoint).await;
            sqlx::query(r#"UPDATE isahl."zc_id_oper-observe_prj" SET meta = $1 WHERE id = $2"#)
                .bind(meta)
                .bind(run)
                .execute(&pool)
                .await
                .expect("写入畸形 probe meta");
        }

        let body = get_json(&pool, "/service/exchange-source/discovery-runs").await;
        assert_camel_case_keys(&body["data"]["items"]);
        let text = body.to_string();
        assert!(!text.contains(CANARY), "畸形值 canary 不得进入 DTO：{text}");

        let items = body["data"]["items"].as_array().expect("items");
        for offset in 0..5 {
            let run = base + 82 + offset;
            let row = items
                .iter()
                .find(|row| row["id"] == json!(run.to_string()))
                .expect("本 run 行");
            assert!(
                row["lastProbe"].is_null(),
                "任一键类型不符 MUST 使 lastProbe 整体为 NULL：{row}"
            );
        }

        let row = items
            .iter()
            .find(|row| row["id"] == json!((base + 82).to_string()))
            .expect("首行");
        assert_eq!(
            row["subjectId"],
            json!(endpoint.to_string()),
            "subject_id MUST serde rename 为 camelCase：{row}"
        );
        assert!(
            row.get("operatorId").is_some(),
            "operatorId 键 MUST 存在（null 亦发布）：{row}"
        );
        assert!(
            row.get("subject_id").is_none() && row.get("operator_id").is_none(),
            "snake_case 键 MUST 不出现：{row}"
        );
    })
    .await;
}

/// 传输失败探测（无响应）：`statusCode/latencyMs/endpointCode` 为 null ⇒ `lastProbe` **非 null**
/// （与 never-run 可区分）；缺 `checkedAt` 的畸形 meta 仍整体 NULL。
#[tokio::test]
async fn transport_failure_probe_is_distinguishable_from_never_run() {
    run_isolated(|pool, base| async move {
        let endpoint = base + 91;
        insert_endpoint(
            &pool,
            endpoint,
            json!({ "base_url": "http://127.0.0.1:9/" }),
        )
        .await;

        let failed = base + 92;
        insert_run(&pool, failed, endpoint).await;
        sqlx::query(r#"UPDATE isahl."zc_id_oper-observe_prj" SET meta = $1 WHERE id = $2"#)
            .bind(json!({
                "scope": "m41-transport-failure",
                "ok": false,
                "statusCode": null,
                "latencyMs": null,
                "checkedAt": "2026-10-30T00:00:00Z",
                "endpointCode": null,
            }))
            .bind(failed)
            .execute(&pool)
            .await
            .expect("写入传输失败 probe meta");

        let missing_checked = base + 93;
        insert_run(&pool, missing_checked, endpoint).await;
        sqlx::query(r#"UPDATE isahl."zc_id_oper-observe_prj" SET meta = $1 WHERE id = $2"#)
            .bind(json!({
                "scope": "m41-missing-checked",
                "ok": true,
                "statusCode": 200,
                "latencyMs": 5,
                "endpointCode": "ep-1",
            }))
            .bind(missing_checked)
            .execute(&pool)
            .await
            .expect("写入缺 checkedAt meta");

        let body = get_json(&pool, "/service/exchange-source/discovery-runs").await;
        assert_camel_case_keys(&body["data"]["items"]);
        let items = body["data"]["items"].as_array().expect("items");

        let row = items
            .iter()
            .find(|row| row["id"] == json!(failed.to_string()))
            .expect("传输失败行");
        assert!(
            row["lastProbe"].is_object(),
            "传输失败 MUST 与 never-run 可区分（lastProbe 非 null）：{row}"
        );
        assert_eq!(row["lastProbe"]["ok"], json!(false), "{row}");
        assert!(row["lastProbe"]["statusCode"].is_null(), "{row}");
        assert!(row["lastProbe"]["latencyMs"].is_null(), "{row}");
        assert_eq!(
            row["lastProbe"]["checkedAt"],
            json!("2026-10-30T00:00:00Z"),
            "{row}"
        );
        assert!(row["lastProbe"]["endpointCode"].is_null(), "{row}");

        let row = items
            .iter()
            .find(|row| row["id"] == json!(missing_checked.to_string()))
            .expect("缺 checkedAt 行");
        assert!(
            row["lastProbe"].is_null(),
            "缺 checkedAt 仍 MUST 整体 NULL：{row}"
        );
    })
    .await;
}

/// 动作反馈（探测失败观测）：出向错误文本中的 URL userinfo/query 凭据 MUST 脱敏且有界。
#[tokio::test]
async fn probe_failure_feedback_hides_url_credentials() {
    run_isolated(|pool, base| async move {
        let endpoint = base + 61;
        insert_endpoint(
            &pool,
            endpoint,
            json!({ "base_url": format!("http://ops:{CANARY}@127.0.0.1:9/x?token={CANARY}") }),
        )
        .await;
        let run = base + 62;
        insert_run(&pool, run, endpoint).await;

        let (status, body) = post_execute(&pool, ctx_for(base + 960, true), run).await;
        assert_eq!(status, 200, "探测失败是合法观测结果: {body}");
        assert_eq!(body["ok"], json!(false), "{body}");
        let error = body["error"]
            .as_str()
            .expect("失败观测 MUST 携带有界错误文本");
        assert!(
            !error.contains(CANARY),
            "出向错误 MUST NOT 回显凭据: {error}"
        );
        assert!(
            error.contains("http://***@127.0.0.1:9/x"),
            "userinfo 脱敏后 MUST 保留 scheme/host/path: {error}"
        );
        assert!(
            error.chars().count() <= 240,
            "错误文本 MUST 有界：{}",
            error.chars().count()
        );
    })
    .await;
}

/// 动作反馈（命令失败）：数据库错误回显的 `base_url` 凭据不得进入 HTTP 错误体，且文本有界。
#[tokio::test]
async fn command_failure_feedback_is_bounded_and_canary_free() {
    run_isolated(|pool, base| async move {
        let endpoint = base + 71;
        insert_endpoint(
            &pool,
            endpoint,
            json!({ "base_url": format!("https://ops:{CANARY}@127.0.0.1:9/api?token={CANARY}") }),
        )
        .await;
        let run = base + 72;
        insert_run(&pool, run, endpoint).await;
        install_meta_failure_echoing_base_url(&pool).await;

        let (status, body) = post_execute(&pool, ctx_for(base + 970, true), run).await;
        assert!(
            !(200..300).contains(&status),
            "注入故障 MUST 失败: {status} {body}"
        );
        let text = body.to_string();
        assert!(
            !text.contains(CANARY),
            "错误反馈不得回显数据库行值/URL 凭据: {text}"
        );
        let message = body["message"].as_str().expect("错误信封 message");
        assert!(
            message.chars().count() <= 240,
            "错误文本 MUST 有界：{}",
            message.chars().count()
        );
    })
    .await;
}
