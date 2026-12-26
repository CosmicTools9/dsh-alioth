//! Discovery 命令执行授权前置（change `fix-cta-architecture-deepening`，M38 Task 3 切片一）。
//!
//! 契约（`specs/cta-exchange-foundry/spec.md` Requirement「Foundry commands authorize effects
//! before any side effect」）：注册路由
//! `POST /service/exchange-source/discovery-runs/{id}/execute` 在缺失实际
//! run read / endpoint read / run update 时拒绝，且 `OP-*` 主状态桥、run `meta`（摘要）
//! 与 `outbound_call_log` 计量均无变化——拒绝早于一切副作用。
//!
//! 覆盖：denial（无任何授权，零出向）、standalone（no-PDP 放行）、admin（evaluator 遍历兜底）、
//! 显式 prohibition（deny-overrides）、探针故障 fail-close。出向计量口径见
//! `discovery_outbound_test.rs`。

mod support;

use serde_json::json;

use support::*;

#[tokio::test]
async fn denial_rejects_before_status_business_or_outbound() {
    run_isolated(|pool, base| async move {
        let endpoint = base + 1;
        let run = base + 2;
        let user = base + 900;
        insert_endpoint(&pool, endpoint, json!({"base_url": "http://127.0.0.1:9/"})).await;
        insert_run(&pool, run, endpoint).await;
        let before_meta = run_meta(&pool, run).await;
        let before_bridge = bridge_rows(&pool, run).await;
        let before_calls = probe_call_rows(&pool).await;

        let (status, body) = post_execute(&pool, ctx_for(user, false), run).await;
        assert!(
            !(200..300).contains(&status),
            "无实际 read/update 权限 MUST 拒绝（实际 {status}: {body}）"
        );
        assert_eq!(
            run_meta(&pool, run).await,
            before_meta,
            "拒绝不得改写 run meta（无摘要/结果写入）"
        );
        assert_eq!(
            bridge_rows(&pool, run).await,
            before_bridge,
            "拒绝不得写 OP-RUNNING/终态（状态桥零变化）"
        );
        assert_eq!(
            probe_call_rows(&pool).await,
            before_calls,
            "拒绝不得产生出向调用或计量行"
        );
    })
    .await;
}

#[tokio::test]
async fn standalone_mode_skips_pdp() {
    run_isolated(|pool, base| async move {
        let url = spawn_probe_server(200);
        let endpoint = base + 11;
        let run = base + 12;
        insert_endpoint(
            &pool,
            endpoint,
            json!({"base_url": url, "auth_type": "none"}),
        )
        .await;
        insert_run(&pool, run, endpoint).await;

        let (status, body) = post_execute(&pool, ctx_for(base + 901, true), run).await;
        assert_eq!(status, 200, "standalone MUST 放行（no-PDP）: {body}");
        assert_eq!(body["statusCode"], json!(200), "{body}");
        assert_eq!(
            run_meta(&pool, run).await["statusCode"],
            json!(200),
            "探测结果 MUST 写回 run meta"
        );
    })
    .await;
}

#[tokio::test]
async fn admin_happy_path_authorizes_through_evaluator() {
    run_isolated(|pool, base| async move {
        let url = spawn_probe_server(204);
        let endpoint = base + 21;
        let run = base + 22;
        let user = attach_admin(&pool, base + 902).await;
        insert_endpoint(&pool, endpoint, json!({"base_url": url})).await;
        insert_run(&pool, run, endpoint).await;

        let (status, body) = post_execute(&pool, ctx_for(user, false), run).await;
        assert_eq!(status, 200, "admin MUST 通过 evaluator 放行: {body}");
        assert_eq!(body["statusCode"], json!(204), "{body}");
    })
    .await;
}

#[tokio::test]
async fn explicit_prohibition_denies_admin_before_side_effects() {
    run_isolated(|pool, base| async move {
        let endpoint = base + 31;
        let run = base + 32;
        let user = attach_admin(&pool, base + 903).await;
        insert_endpoint(&pool, endpoint, json!({"base_url": "http://127.0.0.1:9/"})).await;
        insert_run(&pool, run, endpoint).await;
        prohibit(&pool, "discovery_runs", run, &["read"]).await;
        let before_meta = run_meta(&pool, run).await;
        let before_calls = probe_call_rows(&pool).await;

        let (status, body) = post_execute(&pool, ctx_for(user, false), run).await;
        assert_eq!(
            status, 403,
            "显式 prohibition MUST 拒绝 admin（实际 {status}: {body}）"
        );
        assert_eq!(run_meta(&pool, run).await, before_meta, "拒绝不得写摘要");
        assert_eq!(bridge_rows(&pool, run).await, 0, "拒绝不得写状态桥");
        assert_eq!(probe_call_rows(&pool).await, before_calls, "拒绝不得出向");
    })
    .await;
}

/// 探针/求值故障 fail-close：不可达池上的严格 helper MUST `Err`，MUST NOT 回落放行。
#[tokio::test]
async fn unreachable_pool_fails_closed_on_probe_error() {
    let pool =
        sqlx::PgPool::connect_lazy("postgres://isahl@127.0.0.1:1/alioth_test").expect("构造惰性池");
    let err = common::permissions::require_resource_access_with_mode(
        &pool,
        1,
        "discovery_runs",
        1,
        "read",
        false,
    )
    .await
    .expect_err("探针查询失败 MUST fail-close（不得以 schema 缺失兜底放行）");
    assert!(
        matches!(err, common::error::AliothError::Internal(_)),
        "探针失败 MUST 映射为 Internal（实际 {err:?}）"
    );
    drop(pool);
}
