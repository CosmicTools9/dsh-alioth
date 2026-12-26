//! Discovery 出向治理与配置诚实证据（change `fix-cta-architecture-deepening`，M38 Task 3.5）。
//!
//! 契约（`specs/cta-exchange-foundry/spec.md` Requirement「Discovery outbound remains governed
//! and configuration-honest」）：
//! - `auth_type='none'` 真实探测（成功 / 非 2xx / 连接错误）仍按既有口径落
//!   `isahl_auth.outbound_call_log` 计量（一次尝试一行，`provider='cta-discovery'`）；
//! - 非 `none` 认证（oauth2/apiKey/hmac/mtls）在状态写与出向之前返回配置错误，MUST NOT 发送
//!   未认证请求、MUST NOT 计量；
//! - 授权拒绝不产生网络调用与计量行（见 `execution_authorization_test.rs`）。

mod support;

use serde_json::json;

use support::*;

/// 成功探测：200 ⇒ `ok=true`，一次调用一行计量。
#[tokio::test]
async fn successful_none_probe_is_metered() {
    run_isolated(|pool, base| async move {
        let url = spawn_probe_server(200);
        let endpoint = base + 1;
        let run = base + 2;
        insert_endpoint(
            &pool,
            endpoint,
            json!({"base_url": url, "auth_type": "none"}),
        )
        .await;
        insert_run(&pool, run, endpoint).await;
        let before = probe_call_rows(&pool).await;

        let (status, body) = post_execute(&pool, ctx_for(base + 900, true), run).await;
        assert_eq!(status, 200, "{body}");
        assert_eq!(body["ok"], json!(true), "{body}");
        assert_eq!(
            probe_call_rows(&pool).await,
            before + 1,
            "真实 none 探针 MUST 计量（一行）"
        );
    })
    .await;
}

/// 非 2xx：观测事实（`ok=false`，不转错误）且计量。
#[tokio::test]
async fn non_2xx_probe_is_observed_and_metered() {
    run_isolated(|pool, base| async move {
        let url = spawn_probe_server(503);
        let endpoint = base + 11;
        let run = base + 12;
        insert_endpoint(&pool, endpoint, json!({"base_url": url})).await;
        insert_run(&pool, run, endpoint).await;
        let before = probe_call_rows(&pool).await;

        let (status, body) = post_execute(&pool, ctx_for(base + 901, true), run).await;
        assert_eq!(status, 200, "非 2xx 是合法观测结果（不转错误）: {body}");
        assert_eq!(body["ok"], json!(false), "{body}");
        assert_eq!(body["statusCode"], json!(503), "{body}");
        assert_eq!(
            probe_call_rows(&pool).await,
            before + 1,
            "非 2xx 尝试 MUST 计量"
        );
    })
    .await;
}

/// 连接错误（端口拒连）：`statusCode=null`、`error` 有界文本，仍计量（超时同此计量分支）。
#[tokio::test]
async fn connection_error_probe_is_metered() {
    run_isolated(|pool, base| async move {
        let endpoint = base + 21;
        let run = base + 22;
        insert_endpoint(&pool, endpoint, json!({"base_url": "http://127.0.0.1:9/"})).await;
        insert_run(&pool, run, endpoint).await;
        let before = probe_call_rows(&pool).await;

        let (status, body) = post_execute(&pool, ctx_for(base + 902, true), run).await;
        assert_eq!(status, 200, "连接失败是合法观测结果: {body}");
        assert_eq!(body["ok"], json!(false), "{body}");
        assert_eq!(body["statusCode"], json!(null), "{body}");
        assert!(
            body["error"].as_str().is_some_and(|e| !e.is_empty()),
            "{body}"
        );
        assert_eq!(
            probe_call_rows(&pool).await,
            before + 1,
            "错误尝试 MUST 计量"
        );
    })
    .await;
}

/// 探测摘要合并写回：创建时写入的 `meta.scope` MUST 与摘要共存（键级合并，不整体替换）。
#[tokio::test]
async fn probe_summary_merges_into_existing_meta() {
    run_isolated(|pool, base| async move {
        let url = spawn_probe_server(200);
        let endpoint = base + 41;
        let run = base + 42;
        insert_endpoint(
            &pool,
            endpoint,
            json!({"base_url": url, "auth_type": "none"}),
        )
        .await;
        insert_run(&pool, run, endpoint).await;

        let (status, body) = post_execute(&pool, ctx_for(base + 904, true), run).await;
        assert_eq!(status, 200, "{body}");
        let meta = run_meta(&pool, run).await;
        assert_eq!(
            meta["scope"],
            json!("m38-preflight"),
            "创建时写入的扫描范围不得被探测摘要抹掉: {meta}"
        );
        assert_eq!(meta["ok"], json!(true), "{meta}");
        assert!(
            meta["checkedAt"].as_str().is_some_and(|s| !s.is_empty()),
            "{meta}"
        );
    })
    .await;
}

/// 非 `none` 认证在状态写与出向之前 fail-closed（配置未就绪，不发送未认证请求）。
#[tokio::test]
async fn unsupported_auth_type_fails_closed_before_status_or_outbound() {
    run_isolated(|pool, base| async move {
        for (offset, auth_type) in ["oauth2", "apiKey", "hmac", "mtls"].iter().enumerate() {
            let endpoint = base + 31 + (offset as i64) * 2;
            let run = endpoint + 1;
            insert_endpoint(
                &pool,
                endpoint,
                json!({"base_url": "http://127.0.0.1:9/", "auth_type": auth_type}),
            )
            .await;
            insert_run(&pool, run, endpoint).await;
            let before_meta = run_meta(&pool, run).await;
            let before_calls = probe_call_rows(&pool).await;

            let (status, body) = post_execute(&pool, ctx_for(base + 903, true), run).await;
            assert_eq!(
                status, 400,
                "auth_type={auth_type} MUST 返回配置错误（实际 {status}: {body}）"
            );
            assert_eq!(run_meta(&pool, run).await, before_meta, "不得写探测摘要");
            assert_eq!(bridge_rows(&pool, run).await, 0, "不得置 OP-RUNNING");
            assert_eq!(
                probe_call_rows(&pool).await,
                before_calls,
                "auth_type={auth_type} 不得发送出向请求或计量"
            );
        }
    })
    .await;
}
