//! LLM 配置单 default + 生效行 key 优先 集成测试
//! （change fix-system-config-default-and-llm-key-precedence）
//!
//! 背景：2026-12-08 实测 `zc_id_prot-llm_config` 4 行全部 `is_default=true`，决胜序
//! `is_default DESC, updated_at DESC` 让最新「无 api_key」行胜出、压住有 key 的行 ⇒
//! chat 每次 503 `LLM_NOT_CONFIGURED`。
//!
//! 单个用例串行覆盖（同文件多用例会并行执行、共享 fixture 前缀互相清理，故合为一例）：
//! - `insert` 保存 default 行 → 同族同 domain_ 其他活行 `is_default` 被清；
//! - `update` 置 default → 同上；
//! - `resolve_active(Llm)` 中，新鲜插入的无 key default 行 MUST NOT 胜出。

use ::common::testing::connect_test_db;
use alioth_gateway::system_config_repo::SystemConfigRepo;
use common::config_resolution::{resolve_active, ConfigFamily};
use serde_json::json;
use sqlx::PgPool;
use system_config::{CreateSystemConfigRequest, SystemConfigRepository, UpdateSystemConfigRequest};

fn create_req(code: &str, api_key: Option<&str>, is_default: bool) -> CreateSystemConfigRequest {
    CreateSystemConfigRequest {
        notice: None,
        code: Some(code.to_string()),
        _f_: Some("llm".into()),
        _t_: Some("deepseek".into()),
        comments: None,
        credentials: api_key.map(|k| json!({ "api_key": k })),
        settings: Some(json!({ "provider": "deepseek", "model": "deepseek-flash" })),
        enabled: true,
        is_default,
        domain_: None,
    }
}

async fn cleanup(pool: &PgPool) {
    ::common::testing::cleanup_exec!(
        pool,
        r#"DELETE FROM isahl."zc_id_prot-llm_config" WHERE code LIKE 'test:llm-default-%'"#
    )
    .ok();
}

async fn is_default_of(pool: &PgPool, id: i64) -> bool {
    sqlx::query_scalar::<_, Option<bool>>(
        r#"SELECT (settings->>'is_default')::boolean
             FROM isahl."zc_id_prot-llm_config" WHERE id = $1"#,
    )
    .bind(id)
    .fetch_one(pool)
    .await
    .expect("read is_default")
    .unwrap_or(false)
}

#[tokio::test]
async fn llm_default_single_and_key_precedence() {
    let pool = connect_test_db().await;
    cleanup(&pool).await;
    let repo = SystemConfigRepo::new(pool.clone());

    // ── 1. insert：保存 default 行清除同族其他 default ──
    let a = repo
        .insert(
            &create_req("test:llm-default-a", Some("enc:aaa"), true),
            None,
        )
        .await
        .expect("insert a");
    let b = repo
        .insert(
            &create_req("test:llm-default-b", Some("enc:bbb"), true),
            None,
        )
        .await
        .expect("insert b");
    assert!(
        !is_default_of(&pool, a.id).await,
        "A 的 is_default MUST 被 B 的保存清除"
    );
    assert!(is_default_of(&pool, b.id).await, "B 应为唯一 default");

    // ── 2. update：置 default 同样清除其他行 ──
    let c = repo
        .insert(
            &create_req("test:llm-default-c", Some("enc:ccc"), false),
            None,
        )
        .await
        .expect("insert c");
    let req = UpdateSystemConfigRequest {
        notice: None,
        code: None,
        _f_: Some("llm".into()),
        _t_: None,
        comments: None,
        credentials: None,
        settings: None,
        enabled: None,
        is_default: Some(true),
        domain_: None,
    };
    repo.update(c.id, &req, None).await.expect("update c");
    assert!(
        !is_default_of(&pool, b.id).await,
        "B 的 is_default MUST 被 C 的 update 清除"
    );
    assert!(is_default_of(&pool, c.id).await, "C 应为唯一 default");

    // ── 3. 决胜序：无 key 的新行不得遮蔽有 key 的行 ──
    // 先删掉本用例前面插入的行，保证聚合面只剩下面两条 fixture。
    cleanup(&pool).await;
    let keyed = repo
        .insert(
            &create_req("test:llm-default-keyed", Some("enc:keyed"), true),
            None,
        )
        .await
        .expect("insert keyed");
    tokio::time::sleep(std::time::Duration::from_millis(30)).await;
    let keyless = repo
        .insert(&create_req("test:llm-default-keyless", None, true), None)
        .await
        .expect("insert keyless");

    let active = resolve_active(&pool, ConfigFamily::Llm, &|s: &str| s.to_string())
        .await
        .expect("resolve_active")
        .expect("至少一行生效");
    // 无 key 的 fixture 行是表内最新一行：旧决胜序（is_default→updated_at）会选中它。
    assert_ne!(
        active.id, keyless.id,
        "无 api_key 的新行 MUST NOT 遮蔽有 key 的行"
    );
    // 生效行必须带可用凭证（同族存在 key 行时不得落到无 key 行）。
    let active_key = active
        .credentials
        .get("api_key")
        .and_then(|v| v.as_str())
        .unwrap_or("");
    assert!(
        !active_key.is_empty(),
        "生效行 MUST 带 api_key：got id={} creds={:?}",
        active.id,
        active.credentials
    );
    let _ = keyed;

    cleanup(&pool).await;
}
