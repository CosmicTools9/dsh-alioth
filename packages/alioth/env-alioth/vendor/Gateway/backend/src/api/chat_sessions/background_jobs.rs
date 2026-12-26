//! 对话后台任务执行体（change extract-chat-background-jobs：评审候选 2）。
//!
//! 四个 fire-and-forget job 的**行为**原先住在生产 adapter
//! `TokioBackgroundScheduler` 的私有方法里——seam（`BackgroundScheduler` port）
//! 只覆盖「派发了哪个 job」，测试透不过去（替身只记录派发）。现上收为本
//! module 的自由函数：LLM / 存储经 [`BackgroundJobDeps`]（既有 port）注入，
//! 生产 adapter 退化为「spawn + 转发」，测试可用替身 port 直接驱动整条链
//! （依赖分类：`LlmConfigPort` = ports & adapters；`SessionStorePort` =
//! local-substitutable PG）。
//!
//! 行为逐字搬移（原私有方法体，仅接收者换算为 deps）——本 module 不承载调度
//! 策略（频率/节流锚点仍在调用方）。

use std::sync::Arc;

use sqlx::PgPool;

use super::orchestrator::{
    bg_task_state_patch, draft_context_success_patch, draft_refine_prompt, enforce_l1_deny_rules,
    split_memory_layers, BackgroundJob,
};
use super::ports::{LlmConfigPort, SessionStorePort};
use serde_json::Value;

/// job 执行依赖集（全部为既有 port / 池；测试侧可整体替身）。
pub(crate) struct BackgroundJobDeps {
    pub pool: PgPool,
    pub session_store: Arc<dyn SessionStorePort>,
    pub llm_config: Arc<dyn LlmConfigPort>,
}

/// 入口：按 job 种类分发到执行体（生产 adapter 与测试共用同一分发）。
pub(crate) async fn run(deps: BackgroundJobDeps, job: BackgroundJob) {
    let deps = &deps;
    match &job {
        BackgroundJob::MemoryConsolidation { .. } => run_memory_consolidation(deps, job).await,
        BackgroundJob::RollingSummary { .. } => run_rolling_summary(deps, job).await,
        BackgroundJob::DraftRefine { .. } => run_draft_refine(deps, job).await,
        BackgroundJob::AutoTitle { .. } => run_auto_title(deps, job).await,
    }
}

pub(crate) async fn run_memory_consolidation(deps: &BackgroundJobDeps, job: BackgroundJob) {
    let BackgroundJob::MemoryConsolidation {
        session_id,
        user_id,
        subject_id,
        counterpart_id,
        old_subject,
        old_counterpart,
        recent_lines,
        attempt_at,
    } = job
    else {
        return;
    };
    let session_store = deps.session_store.clone();
    let llm_config = deps.llm_config.clone();
    let memory_store = super::memory_store::ChatMemoryStore::new(deps.pool.clone());
    // R5：attempt 起点标记 pending（节流锚点 = 尝试时刻）
    let _ = session_store
        .update_session_state(
            session_id,
            user_id,
            bg_task_state_patch("memory_state", "pending", attempt_at),
        )
        .await;
    let svc = match llm_config.load_service().await {
        Ok(s) => s,
        Err(e) => {
            common::telemetry::warn!("memory: llm load failed: {}", e);
            let _ = session_store
                .update_session_state(
                    session_id,
                    user_id,
                    bg_task_state_patch("memory_state", "failed", attempt_at),
                )
                .await;
            return;
        }
    };
    let flash_model = svc.config().flash_model.clone();
    let prompt = format!(
        "你是双层记忆管理员。主体记忆（跨对话方共享）：{}\n\n\
         对话方记忆（仅本对话方）：{}\n\n最近对话：\n{}\n\n\
         任务：提取/更新稳定的偏好与事实（增量，不臆造），输出 JSON：\
         {{\"subject\": {{...合并后的完整主体记忆...}}, \
         \"counterpart\": {{...合并后的完整对话方记忆...}}}}。\
         约束：个人事实（金额/联系方式/身份标识/客户个人信息）MUST 只进 counterpart，\
         MUST NOT 写进 subject；无更新的层保持原值；不要输出其它文字。",
        serde_json::to_string(&old_subject).unwrap_or_default(),
        serde_json::to_string(&old_counterpart).unwrap_or_default(),
        recent_lines.join("\n")
    );
    let text = match svc
        .generate_detailed("", &prompt, None, None, None, None, Some(&flash_model))
        .await
    {
        Ok((t, _)) => t,
        Err(e) => {
            common::telemetry::warn!("memory: generate failed: {}", e);
            let _ = session_store
                .update_session_state(
                    session_id,
                    user_id,
                    bg_task_state_patch("memory_state", "failed", attempt_at),
                )
                .await;
            return;
        }
    };
    let Some(raw) = ai_agent::agents::extract_json_block(&text) else {
        common::telemetry::warn!("memory: 输出非 JSON，放弃本轮沉淀");
        let _ = session_store
            .update_session_state(
                session_id,
                user_id,
                bg_task_state_patch("memory_state", "failed", attempt_at),
            )
            .await;
        return;
    };
    if !raw.is_object() {
        common::telemetry::warn!("memory: 输出非对象，放弃本轮沉淀");
        let _ = session_store
            .update_session_state(
                session_id,
                user_id,
                bg_task_state_patch("memory_state", "failed", attempt_at),
            )
            .await;
        return;
    }
    // 归属解析：双层对象；缺键时容忍为「整对象即主体层」（旧形态兼容）
    let (mut subject_mem, mut counterpart_mem) =
        split_memory_layers(raw.clone(), &old_subject, &old_counterpart);
    // 规则兜底：禁入类事实强制落 L2（模型误判在此被改写）
    enforce_l1_deny_rules(&mut subject_mem, &mut counterpart_mem);
    if let Err(e) = memory_store.save_subject(subject_id, subject_mem).await {
        common::telemetry::warn!("memory: subject save failed: {}", e);
        let _ = session_store
            .update_session_state(
                session_id,
                user_id,
                bg_task_state_patch("memory_state", "failed", attempt_at),
            )
            .await;
        return;
    }
    if let Some(cid) = counterpart_id {
        if let Err(e) = memory_store
            .save_counterpart(subject_id, cid, counterpart_mem)
            .await
        {
            common::telemetry::warn!("memory: counterpart save failed: {}", e);
        }
    }
    // R5：成功标记 ok（沉淀已落库）
    let _ = session_store
        .update_session_state(
            session_id,
            user_id,
            bg_task_state_patch("memory_state", "ok", attempt_at),
        )
        .await;
}

pub(crate) async fn run_rolling_summary(deps: &BackgroundJobDeps, job: BackgroundJob) {
    let BackgroundJob::RollingSummary {
        session_id,
        user_id,
        prev_summary,
        spill_text,
        attempt_at,
    } = job
    else {
        return;
    };
    let session_store = deps.session_store.clone();
    let llm_config = deps.llm_config.clone();
    // R5：attempt 起点标记 pending（节流锚点 = 尝试时刻）
    let _ = session_store
        .update_session_state(
            session_id,
            user_id,
            bg_task_state_patch("summary_state", "pending", attempt_at),
        )
        .await;
    let svc = match llm_config.load_service().await {
        Ok(s) => s,
        Err(e) => {
            common::telemetry::warn!("summary: llm load failed: {}", e);
            let _ = session_store
                .update_session_state(
                    session_id,
                    user_id,
                    bg_task_state_patch("summary_state", "failed", attempt_at),
                )
                .await;
            return;
        }
    };
    let flash_model = svc.config().flash_model.clone();
    let prompt = format!(
        "你是对话摘要器。已有摘要：{}\n\n新增待压缩的旧对话：\n{}\n\n\
         任务：把新增内容合并进摘要（保留关键事实/决策/未竟事项，丢弃寒暄），\
         输出更新后的摘要正文（≤800 字），只输出摘要本身。",
        prev_summary, spill_text
    );
    let text = match svc
        .generate_detailed("", &prompt, None, None, None, None, Some(&flash_model))
        .await
    {
        Ok((t, _)) => t,
        Err(e) => {
            common::telemetry::warn!("summary: generate failed: {}", e);
            let _ = session_store
                .update_session_state(
                    session_id,
                    user_id,
                    bg_task_state_patch("summary_state", "failed", attempt_at),
                )
                .await;
            return;
        }
    };
    let new_summary: String = text.trim().chars().take(800).collect();
    if new_summary.is_empty() {
        // 空摘要 = 失败：留标记供下轮节流重试
        let _ = session_store
            .update_session_state(
                session_id,
                user_id,
                bg_task_state_patch("summary_state", "failed", attempt_at),
            )
            .await;
        return;
    }
    // 成功：summary_state ok 与 conversation_summary 同 patch 落库
    let mut ok_patch = bg_task_state_patch("summary_state", "ok", attempt_at);
    ok_patch["conversation_summary"] = Value::String(new_summary);
    if let Err(e) = session_store
        .update_session_state(session_id, user_id, ok_patch)
        .await
    {
        common::telemetry::warn!("summary: save failed (session {}): {}", session_id, e);
    }
}

pub(crate) async fn run_draft_refine(deps: &BackgroundJobDeps, job: BackgroundJob) {
    let BackgroundJob::DraftRefine {
        session_id,
        user_id,
        old_draft,
        recent_text,
        source_turn_count,
        attempt_at,
    } = job
    else {
        return;
    };
    let session_store = deps.session_store.clone();
    let llm_config = deps.llm_config.clone();
    let _ = session_store
        .update_session_state(
            session_id,
            user_id,
            bg_task_state_patch("draft_context_state", "pending", attempt_at),
        )
        .await;
    let svc = match llm_config.load_service().await {
        Ok(s) => s,
        Err(e) => {
            common::telemetry::warn!("draft: llm load failed: {}", e);
            let _ = session_store
                .update_session_state(
                    session_id,
                    user_id,
                    bg_task_state_patch("draft_context_state", "failed", attempt_at),
                )
                .await;
            return;
        }
    };
    let flash_model = svc.config().flash_model.clone();
    let prompt = draft_refine_prompt(&old_draft, &recent_text);
    let text = match svc
        .generate_detailed("", &prompt, None, None, None, None, Some(&flash_model))
        .await
    {
        Ok((t, _)) => t,
        Err(e) => {
            common::telemetry::warn!("draft: generate failed: {}", e);
            let _ = session_store
                .update_session_state(
                    session_id,
                    user_id,
                    bg_task_state_patch("draft_context_state", "failed", attempt_at),
                )
                .await;
            return;
        }
    };
    let new_draft: String = text.trim().chars().take(1500).collect();
    if new_draft.is_empty() {
        // 空草稿 = 失败：留标记供下轮节流重试
        let _ = session_store
            .update_session_state(
                session_id,
                user_id,
                bg_task_state_patch("draft_context_state", "failed", attempt_at),
            )
            .await;
        return;
    }
    // 成功：重写式更新（draft_context 整体替换，非 append）
    let ok_patch = draft_context_success_patch(&new_draft, source_turn_count, attempt_at);
    if let Err(e) = session_store
        .update_session_state(session_id, user_id, ok_patch)
        .await
    {
        common::telemetry::warn!("draft: save failed (session {}): {}", session_id, e);
    }
}

pub(crate) async fn run_auto_title(deps: &BackgroundJobDeps, job: BackgroundJob) {
    let BackgroundJob::AutoTitle {
        session_id,
        user_id,
        user_text,
        reply_text,
    } = job
    else {
        return;
    };
    let session_store = deps.session_store.clone();
    let llm_config = deps.llm_config.clone();
    let svc = match llm_config.load_service().await {
        Ok(s) => s,
        Err(e) => {
            common::telemetry::warn!("auto-title: llm load failed: {}", e);
            return;
        }
    };
    let flash_model = svc.config().flash_model.clone();
    let prompt = format!(
        "根据以下对话概括主题，不超过16个字，仅输出标题本身，不要引号。\n用户：{}\n助手：{}",
        user_text, reply_text
    );
    match svc
        .generate_detailed("", &prompt, None, None, None, None, Some(&flash_model))
        .await
    {
        Ok((text, _)) => {
            let title: String = text
                .trim()
                .trim_matches(['"', '\'', '「', '」', '《', '》'])
                .chars()
                .take(16)
                .collect();
            if title.is_empty() {
                return;
            }
            if let Err(e) = session_store
                .update_session_title(session_id, user_id, &title)
                .await
            {
                common::telemetry::warn!(
                    "auto-title: update session {} title failed: {}",
                    session_id,
                    e
                );
            }
        }
        Err(e) => {
            common::telemetry::warn!("auto-title: generate failed: {}", e);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::ports::ChatSession;
    use super::*;
    use async_trait::async_trait;
    use std::sync::Mutex;

    /// 记录型会话存储替身：捕获 update_session_state / update_session_title 调用序。
    struct RecordingStore {
        states: Mutex<Vec<(i64, String, String)>>,
        titles: Mutex<Vec<(i64, String)>>,
    }

    impl RecordingStore {
        fn new() -> Arc<Self> {
            Arc::new(Self {
                states: Mutex::new(Vec::new()),
                titles: Mutex::new(Vec::new()),
            })
        }
    }

    #[async_trait]
    impl SessionStorePort for RecordingStore {
        async fn get_session(
            &self,
            _session_id: i64,
            _user_id: i64,
        ) -> Result<Option<ChatSession>, String> {
            Ok(None)
        }
        async fn create_session(
            &self,
            _title: &str,
            _context: Option<Value>,
            _user_id: i64,
        ) -> Result<ChatSession, String> {
            unreachable!("本测试不触创建路径")
        }
        async fn update_session_timestamp(
            &self,
            _session_id: i64,
            _user_id: i64,
        ) -> Result<(), String> {
            Ok(())
        }
        async fn update_session_title(
            &self,
            session_id: i64,
            _user_id: i64,
            title: &str,
        ) -> Result<bool, String> {
            self.titles
                .lock()
                .unwrap()
                .push((session_id, title.to_string()));
            Ok(true)
        }
        async fn update_session_context(
            &self,
            _session_id: i64,
            _user_id: i64,
            _context: Value,
        ) -> Result<(), String> {
            Ok(())
        }
        async fn update_session_state(
            &self,
            session_id: i64,
            _user_id: i64,
            state_patch: Value,
        ) -> Result<(), String> {
            // patch 形状 = { "<key>": { status, last_attempt_at } }（bg_task_state_patch）
            let (key, inner) = state_patch
                .as_object()
                .and_then(|o| o.iter().next())
                .map(|(k, v)| (k.clone(), v.clone()))
                .unwrap_or_default();
            let status = inner
                .get("status")
                .and_then(|v| v.as_str())
                .unwrap_or_default()
                .to_string();
            self.states.lock().unwrap().push((session_id, key, status));
            Ok(())
        }
        async fn get_session_context(
            &self,
            _session_id: i64,
            _user_id: i64,
        ) -> Result<(Option<Value>, Option<Value>), String> {
            Ok((None, None))
        }
        async fn list_sessions(&self, _user_id: i64) -> Result<Vec<ChatSession>, String> {
            Ok(Vec::new())
        }
        async fn delete_session(&self, _session_id: i64, _user_id: i64) -> Result<(), String> {
            Ok(())
        }
    }

    /// LLM 配置替身：每次 load 都失败（驱动 fail-closed 路径，无网络）。
    struct FailingLlmConfig;

    #[async_trait]
    impl LlmConfigPort for FailingLlmConfig {
        async fn load_service(&self) -> Result<llm::LlmService, String> {
            Err("provider down".to_string())
        }
    }

    fn deps_with(store: Arc<dyn SessionStorePort>) -> BackgroundJobDeps {
        BackgroundJobDeps {
            pool: PgPool::connect_lazy("postgres://127.0.0.1:1/none").expect("lazy pool"),
            session_store: store,
            llm_config: Arc::new(FailingLlmConfig),
        }
    }

    /// 替身 port 驱动整条后台链（评审候选 2 的核心交付）：job 体不再住在
    /// 生产 adapter 私有方法里——滚动摘要的 pending→failed 状态机可直接断言。
    #[tokio::test]
    async fn rolling_summary_state_machine_driven_by_fake_ports() {
        let store = RecordingStore::new();
        run_rolling_summary(
            &deps_with(store.clone()),
            BackgroundJob::RollingSummary {
                session_id: 7,
                user_id: 1,
                prev_summary: "旧摘要".to_string(),
                spill_text: "新增内容".to_string(),
                attempt_at: 42,
            },
        )
        .await;
        let states = store.states.lock().unwrap().clone();
        assert_eq!(
            states,
            vec![
                (7, "summary_state".to_string(), "pending".to_string()),
                (7, "summary_state".to_string(), "failed".to_string())
            ],
            "LLM 不可用时：先 pending 锚定，再 failed（供下轮节流重试）"
        );
    }

    /// 记忆沉淀同链路：llm load 失败 ⇒ memory_state pending→failed，不触库。
    #[tokio::test]
    async fn memory_consolidation_llm_failure_marks_failed() {
        let store = RecordingStore::new();
        run_memory_consolidation(
            &deps_with(store.clone()),
            BackgroundJob::MemoryConsolidation {
                session_id: 9,
                user_id: 1,
                subject_id: 5,
                counterpart_id: None,
                old_subject: serde_json::json!({}),
                old_counterpart: serde_json::json!({}),
                recent_lines: vec!["你好".to_string()],
                attempt_at: 43,
            },
        )
        .await;
        let states = store.states.lock().unwrap().clone();
        assert_eq!(
            states,
            vec![
                (9, "memory_state".to_string(), "pending".to_string()),
                (9, "memory_state".to_string(), "failed".to_string())
            ]
        );
    }
}
