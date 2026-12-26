//! chat-ai capability-gaps M-D 集成测试（fix-chat-ai-capability-gaps）。
//!
//! 覆盖（#[tokio::test] + connect_test_db，禁 #[sqlx::test]）：
//! - C4 draft_context 读写：update_session_state 重写式落库 → get_session_context
//!   回读（content 整体替换非 append）；与 turn_count 等并行键 jsonb|| 合并不丢失
//!   （draft/memory 同轮双跑并发契约）
//! - C8 动作审计落库：GatewayActionHandler（工具路径真实执行点）执行动作后
//!   isahl_audit.audit_events 含 operation=chat_ai.action.execute 记录——
//!   成功 Permit（metadata action_type/target_count/confirmed:false）、
//!   失败 Deny（metadata.error）；user_email 自属主主邮箱（auth_user_emails）解析
//!
//! 使用 aliothstudio_test 库；审计 user_id 须为正（record_audit_event 校验），
//! 自建正 ID 用户 + 负 ID 会话属主，用例自清。

use ::common::testing::connect_test_db;
use ai_agent::agents::tool_orchestrator::ActionHandler;
use ai_agent::tools::ToolContext;
use alioth_gateway::api::chat_sessions::adapters::db_session::SqlxSessionAdapter;
use alioth_gateway::api::chat_sessions::adapters::tool_bridge::GatewayActionHandler;
use alioth_gateway::api::chat_sessions::linked_work;
use alioth_gateway::api::chat_sessions::ports::SessionStorePort;
use serde_json::json;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

static REGISTRY_INIT: AtomicBool = AtomicBool::new(false);

/// 测试环境自愈（一次性）：Trigger registry 全局初始化（Gateway 容器硬编码
/// 层次；重复调用幂等忽略——create_session 触发会话表 trigger 依赖此注册）。
/// 与 chat_sessions_integration_test.rs 同构；本文件用例只触会话表与审计表，
/// 无需 019 消息 meta 表 ensure。
async fn ensure_registry(pool: &sqlx::PgPool) {
    if !REGISTRY_INIT.swap(true, Ordering::SeqCst) {
        let _ = trigger_registry::init::init_smart_registry_global(
            pool,
            trigger_registry::AppContainer::Gateway,
        )
        .await;
    }
}

// ── Fixtures ─────────────────────────────────────────────────────────────────

/// 建正 ID 审计用户（主邮箱落 `auth_user_emails`，供 resolve_user_email 解析）
async fn ensure_audit_user(pool: &sqlx::PgPool, uid: i64) {
    sqlx::query(
        r#"INSERT INTO isahl_auth.auth_users (id, username, status, is_active, created_at, updated_at)
           VALUES ($1, $2, 'active', true, NOW(), NOW())
           ON CONFLICT (id) DO UPDATE SET is_active = true"#,
    )
    .bind(uid)
    .bind(format!("audit_{}", uid))
    .execute(pool)
    .await
    .expect("insert audit user");
    sqlx::query("DELETE FROM isahl_auth.auth_user_emails WHERE fk_user = $1")
        .bind(uid)
        .execute(pool)
        .await
        .expect("reset audit user email");
    sqlx::query(
        r#"INSERT INTO isahl_auth.auth_user_emails (fk_user, email, is_primary)
           VALUES ($1, $2, TRUE)"#,
    )
    .bind(uid)
    .bind(format!("audit_{}@test.local", uid))
    .execute(pool)
    .await
    .expect("insert audit user email");
}

/// 清理：审计行 → 站内信 → 会话 → 用户（FK 顺序）
async fn cleanup(pool: &sqlx::PgPool, audit_uid: i64, owner: i64, session_ids: &[i64]) {
    ::common::testing::cleanup_exec!(
        pool,
        r#"DELETE FROM isahl_audit.audit_events
           WHERE user_id = $1 AND operation = 'chat_ai.action.execute'"#,
        audit_uid
    )
    .ok();
    ::common::testing::cleanup_exec!(
        pool,
        r#"DELETE FROM isahl."zc_id_msgs-system" WHERE created_by_id = $1"#,
        audit_uid
    )
    .ok();
    ::common::testing::cleanup_exec!(
        pool,
        r#"DELETE FROM isahl."zc_id_thre-ai_session" WHERE id = ANY($1)"#,
        session_ids
    )
    .ok();
    ::common::testing::cleanup_exec!(
        pool,
        "DELETE FROM isahl_auth.auth_user_emails WHERE fk_user = $1",
        audit_uid
    )
    .ok();
    ::common::testing::cleanup_exec!(
        pool,
        "DELETE FROM isahl_auth.auth_users WHERE id = $1",
        audit_uid
    )
    .ok();
    ::common::testing::cleanup_exec!(
        pool,
        "DELETE FROM isahl_auth.auth_users WHERE id = $1",
        owner
    )
    .ok();
}

async fn new_session(pool: &sqlx::PgPool, owner: i64) -> i64 {
    let store = SqlxSessionAdapter::new(pool.clone());
    let session = store
        .create_session("New Chat", None, owner)
        .await
        .expect("create session");
    session.id
}

/// GatewayActionHandler 直接执行（工具路径真实执行点；i18n 仅 generate_document
/// 的 AI contact 命名用，本测试动作不触达——空管理器即可）
async fn handler_execute(
    pool: &sqlx::PgPool,
    session_id: i64,
    user_id: i64,
    action_type: &str,
    params: serde_json::Value,
) -> Result<serde_json::Value, String> {
    let handler: Arc<dyn ActionHandler> = Arc::new(GatewayActionHandler::new(pool.clone()));
    let ctx = ToolContext {
        session_id,
        user_id: Some(user_id),
        db_pool: pool.clone(),
        allowed_schemas: vec![],
        action_handler: None,
        form_contract: None,
        web_tools: None,
    };
    handler.execute(action_type, &[], &params, &ctx).await
}

/// 最近一条 chat_ai.action.execute 审计行
async fn last_action_audit(
    pool: &sqlx::PgPool,
    user_id: i64,
) -> (String, String, String, serde_json::Value) {
    sqlx::query_as::<_, (String, String, String, serde_json::Value)>(
        r#"SELECT user_email, decision, object_path, metadata
           FROM isahl_audit.audit_events
           WHERE user_id = $1 AND operation = 'chat_ai.action.execute'
           ORDER BY created_at DESC, id DESC LIMIT 1"#,
    )
    .bind(user_id)
    .fetch_one(pool)
    .await
    .expect("audit row exists")
}

// ── C4: draft_context 读写 ───────────────────────────────────────────────────

#[tokio::test]
async fn draft_context_rewrite_persist_and_merge() {
    let pool = connect_test_db().await;
    ensure_registry(&pool).await;
    let owner: i64 = -950101;
    let sid = new_session(&pool, owner).await;
    let store = SqlxSessionAdapter::new(pool.clone());
    let state_of =
        |agent_state: Option<serde_json::Value>| agent_state.expect("agent_state exists");

    // 首轮落库：draft_context + 任务状态（与 R5 各后台任务同 patch 语义）
    store
        .update_session_state(
            sid,
            owner,
            json!({
                "draft_context": {
                    "content": "- 进行中：运费分摊规则确认",
                    "updated_at": 1000,
                    "source_turn_count": 4
                },
                "draft_context_state": { "status": "ok", "last_attempt_at": 1000 }
            }),
        )
        .await
        .expect("write draft v1");
    let (_, agent_state) = store
        .get_session_context(sid, owner)
        .await
        .expect("read back v1");
    let st = state_of(agent_state);
    assert_eq!(st["draft_context"]["content"], "- 进行中：运费分摊规则确认");
    assert_eq!(st["draft_context"]["source_turn_count"], 4);
    assert_eq!(st["draft_context_state"]["status"], "ok");

    // 并行键写入（模拟 memory 通道同轮落库）——jsonb|| 按 key 合并互不覆盖
    store
        .update_session_state(sid, owner, json!({ "turn_count": 8 }))
        .await
        .expect("write turn_count");
    // 重写式更新：整体替换 draft_context（非 append）
    store
        .update_session_state(
            sid,
            owner,
            json!({
                "draft_context": {
                    "content": "- 已确认：运费分摊 6:4\n- 新事项：核对 8 月对账单",
                    "updated_at": 2000,
                    "source_turn_count": 8
                },
                "draft_context_state": { "status": "ok", "last_attempt_at": 2000 }
            }),
        )
        .await
        .expect("rewrite draft v2");

    let (_, agent_state) = store
        .get_session_context(sid, owner)
        .await
        .expect("read back v2");
    let st = state_of(agent_state);
    let content = st["draft_context"]["content"].as_str().expect("content");
    // 重写式：v2 全文覆盖 v1，无拼接残留
    assert_eq!(content, "- 已确认：运费分摊 6:4\n- 新事项：核对 8 月对账单");
    assert!(!content.contains("规则确认"), "旧内容不得残留（非 append）");
    assert_eq!(st["draft_context"]["source_turn_count"], 8);
    assert_eq!(st["draft_context"]["updated_at"], 2000);
    // 并行键合并不丢（draft/memory 双通道并发契约）
    assert_eq!(st["turn_count"], 8);
    assert_eq!(st["draft_context_state"]["status"], "ok");

    cleanup(&pool, 0, owner, &[sid]).await;
}

// ── C8: 动作审计落库 ─────────────────────────────────────────────────────────

#[tokio::test]
async fn action_execution_audits_permit_with_metadata() {
    let pool = connect_test_db().await;
    ensure_registry(&pool).await;
    let audit_uid: i64 = 9_500_001;
    let owner: i64 = -950201;
    ensure_audit_user(&pool, audit_uid).await;
    let sid = new_session(&pool, owner).await;

    // send_notification（Preview 级，无确认门禁）→ 真实执行成功
    handler_execute(
        &pool,
        sid,
        audit_uid,
        "send_notification",
        json!({ "title": "测试通知", "content": "审计落库验证" }),
    )
    .await
    .expect("send_notification 应执行成功");

    let (email, decision, object_path, metadata) = last_action_audit(&pool, audit_uid).await;
    assert_eq!(decision, "permit", "成功执行 → Permit");
    assert_eq!(
        object_path,
        format!(
            "chat-sessions/{}/actions/agent_action:send_notification",
            sid
        ),
        "工具路径 object_path"
    );
    assert_eq!(
        email,
        format!("audit_{}@test.local", audit_uid),
        "主邮箱（auth_user_emails）解析"
    );
    assert_eq!(metadata["action_type"], "send_notification");
    assert_eq!(metadata["target_count"], 0);
    assert_eq!(metadata["confirmed"], false, "工具路径无用户确认通道");
    // add-chat-linked-work-attribution：目标标识为数组（本例无目标 ⇒ 空数组，
    // 而非缺键或 null），超界标记与归属引用在无值时 MUST 缺席
    let ids = metadata["target_ids"].as_array();
    assert!(
        ids.is_some_and(|arr| arr.is_empty()),
        "无目标 ⇒ target_ids 为空数组"
    );
    assert!(
        metadata.get("target_ids_truncated").is_none(),
        "未超界不写截断标记"
    );
    assert!(
        metadata.get("linked_work").is_none(),
        "无 durable 引用 ⇒ 缺席而非 null"
    );

    cleanup(&pool, audit_uid, owner, &[sid]).await;
}

#[tokio::test]
async fn action_execution_audits_deny_on_failure() {
    let pool = connect_test_db().await;
    ensure_registry(&pool).await;
    let audit_uid: i64 = 9_500_002;
    let owner: i64 = -950202;
    ensure_audit_user(&pool, audit_uid).await;
    let sid = new_session(&pool, owner).await;

    // 参数缺失 → handler 失败 → Deny + error
    let outcome = handler_execute(&pool, sid, audit_uid, "send_notification", json!({})).await;
    assert!(outcome.is_err(), "缺 title/content 必须失败");

    let (email, decision, object_path, metadata) = last_action_audit(&pool, audit_uid).await;
    assert_eq!(decision, "deny", "执行失败 → Deny");
    assert_eq!(
        object_path,
        format!(
            "chat-sessions/{}/actions/agent_action:send_notification",
            sid
        )
    );
    assert_eq!(email, format!("audit_{}@test.local", audit_uid));
    assert_eq!(metadata["action_type"], "send_notification");
    let err = metadata["error"].as_str().expect("error 必须入 metadata");
    assert!(err.contains("MISSING_PARAM"), "error 内容: {}", err);

    cleanup(&pool, audit_uid, owner, &[sid]).await;
}

// ── add-chat-linked-work-attribution：审计携带真实目标（string 形态）──────────

/// 目标 id MUST 以 **string** 数组进入审计 metadata（内部执行面是 `Vec<i64>`，
/// 出向数值化即与 `ID_JSON_PRECISION` 相悖）；空会话的 durable 引用回读 MUST
/// Ok(None)（SQL 可达，缺失不报错）。
#[tokio::test]
async fn action_audit_carries_string_target_ids() {
    let pool = connect_test_db().await;
    ensure_registry(&pool).await;
    let audit_uid: i64 = 9_500_003;
    let owner: i64 = -950_203;
    ensure_audit_user(&pool, audit_uid).await;
    let sid = new_session(&pool, owner).await;

    let handler = GatewayActionHandler::new(pool.clone());
    let ctx = ToolContext {
        session_id: sid,
        user_id: Some(audit_uid),
        db_pool: pool.clone(),
        allowed_schemas: vec![],
        action_handler: None,
        form_contract: None,
        web_tools: None,
    };
    // 含超 `Number.MAX_SAFE_INTEGER` 的 id：逐字往返不得失真
    let _ = handler
        .execute(
            "send_notification",
            &[9_007_199_254_740_993, 42],
            &json!({ "title": "测试通知", "content": "目标标识入审计" }),
            &ctx,
        )
        .await;

    let (_, _, _, metadata) = last_action_audit(&pool, audit_uid).await;
    assert_eq!(
        metadata["target_ids"],
        json!(["9007199254740993", "42"]),
        "目标 id MUST 为 string 数组（超安全整数逐字保留）"
    );
    assert_eq!(metadata["target_count"], 2, "计数 MUST 是真实总数");
    assert!(
        metadata.get("target_ids_truncated").is_none(),
        "未超上界不写截断标记"
    );

    let reference = linked_work::latest_declared_reference(&pool, sid)
        .await
        .expect("durable 引用回读 SQL 可达");
    assert!(reference.is_none(), "空引用会话 MUST 读作未声明而非报错");

    cleanup(&pool, audit_uid, owner, &[sid]).await;
}
