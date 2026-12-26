//! EmpAgent Chat Session API Routes (Gateway) — Multi-Agent Architecture
//!
//! Uses standard Alioth domain tables:
//!   isahl.zc_id_thre-ai_session      — chat sessions (inherits zc_id_threads → zc_id_lifecycle)
//!   isahl.zc_id_msgs-chat_ai         — chat messages (inherits zc_id_message → zc_id_lifecycle)
//!   isahl.zc_id_prot-llm_config      — LLM provider config (inherits zc_id_protocol → zc_id_lifecycle)
//!
//! Role is derived from sender chain: fk_sender-addr → zc_id_contact_infos → zc_id_subjects → 系统用户
//! Session status managed via lifecycle relationship tables (not stored inline).
//!
//! Routes: /api/chat-sessions/*

mod action_visibility;
pub mod adapters;
mod attachment_parse;
mod background_jobs;
pub mod context_envelope;
pub mod external_source_db;
pub mod external_source_grant;
pub mod external_source_requests;
pub mod external_source_status;
pub mod folder_approval;
mod form_surface;
mod generation;
pub mod linked_work;
pub mod memory_scope;
pub mod memory_store;
mod orchestrator;
pub mod ports;
mod surface_validation;
mod surface_validation_allowlist;
pub mod turn;
pub mod voice;
pub mod ws_handler;

use actix_web::{web, HttpMessage, HttpRequest, HttpResponse, Result};
use chrono::{DateTime, Utc};
use i18n::Locale;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sqlx::PgPool;
use std::sync::{Arc, OnceLock};

use crate::i18n::I18nManagerRef;

use self::adapters::{
    agent_dispatch::AgentRouterAdapter,
    db_llm_config::{self, DbLlmConfigAdapter},
    db_message::SqlxMessageAdapter,
    db_message_meta,
    db_session::{DbRoutingHistory, SqlxSessionAdapter},
};
use self::context_envelope::ChatContextEnvelope;
use self::orchestrator::{
    CreateSessionInput, DbTurnEnvironment, DefaultSessionOrchestrator, NewMessage,
    SessionOrchestrator, TokioBackgroundScheduler, TurnDependencies, TurnInput,
};
use self::ports::{LlmConfigPort, MessageStorePort, SessionStorePort};
// ============================================
// 后台响应生成追踪器
//
// generate_response 改为后台任务，避免 LLM 调用阻塞前端。
// 前端通过 polling 接口获取生成结果。
// ============================================

// ============================================
// 回合生成登记：单源在 `generation`（2026-10-25 收敛——原进程级 GENERATION_CACHE
// 及其 TTL/entries/insert/latest 原语迁入 `generation.rs`，WS 与 HTTP 同经它开轮结轮）
// ============================================

// ============================================
// Request / Response Types
// ============================================

#[derive(Debug, Deserialize)]
pub struct CreateSessionRequest {
    pub title: Option<String>,
    pub context: Option<Value>,
}

#[derive(Debug, Deserialize)]
pub struct CreateMessageRequest {
    pub content: String,
    pub attachments: Option<Value>,
    /// 命中的知识引用 [{key,title}]（runKnowledgeInjectors 结构化清单，D2.15）
    pub knowledge_refs: Option<Value>,
    /// Message-level page/entity context (design D1): when present, the
    /// session's page_context snapshot is replaced in the same turn.
    pub context: Option<Value>,
    /// 知识注入结果（顶层兄弟字段，wire 规范，D5）
    pub knowledge_context: Option<String>,
    /// Agent 路由提示（顶层兄弟字段，wire 规范，D5）
    pub suggested_agent: Option<String>,
    /// 本轮业务对象引用 `{table, id}`（顶层兄弟字段；归一与落库见
    /// `linked_work` 模块，规约 = `gateway-chat-context ::
    /// linked-work-reference-durable-per-message`）。MUST NOT 内嵌 `context`。
    pub linked_work: Option<Value>,
}

#[derive(Debug, Deserialize)]
pub struct GenerateResponseRequest {
    /// 模型档位（chat 模型切换）："deep" | "flash"；缺省 = deep（主模型）
    pub model: Option<String>,
}

#[derive(Debug, Serialize)]
pub struct ModelOptionResponse {
    /// 档位 id："deep"（主模型）| "flash"（快速档）
    pub id: String,
    /// 实际模型名（来自系统 LLM 配置）
    pub model: String,
}

#[derive(Debug, Deserialize)]
pub struct SwitchAgentRequest {
    pub agent_code: String,
}

#[derive(Debug, Deserialize)]
pub struct ExecuteActionRequest {
    pub action_id: String,
    pub params: Option<Value>,
    pub confirmed: bool,
}

#[derive(Debug, Serialize)]
pub struct ExecuteActionResponse {
    pub success: bool,
    pub action_id: String,
    pub result: Option<Value>,
    pub message: String,
}

#[derive(Debug, Deserialize)]
pub struct MessagesQuery {
    #[serde(default, with = "common::serde_zuid::opt")]
    pub offset: Option<i64>,
    #[serde(default, with = "common::serde_zuid::opt")]
    pub limit: Option<i64>,
}

/// GET /{id}/response 轮询参数（D2.13）：generation_id 字符串接收（ID 精度）
#[derive(Debug, Deserialize)]
pub struct GenerationQuery {
    #[serde(default, with = "common::serde_zuid::opt")]
    pub generation_id: Option<i64>,
}

#[derive(Debug, Serialize)]
pub struct ChatSessionResponse {
    #[serde(with = "common::serde_zuid")]
    pub id: i64,
    pub title: String,
    pub status: String,
    pub agent_code: Option<String>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Serialize)]
pub struct ChatMessageResponse {
    #[serde(with = "common::serde_zuid")]
    pub id: i64,
    pub role: String,
    pub content: String,
    pub created_at: DateTime<Utc>,
    pub agent_code: String,
    pub structured: Option<Value>,
    pub requires_input: bool,
    pub suggested_actions: Vec<String>,
    /// token 用量（assistant 消息；后端生成时统计，旧消息无 meta → 缺省省略）
    #[serde(skip_serializing_if = "Option::is_none")]
    pub usage: Option<Value>,
    /// 命中的知识引用 [{key,title}]（随用户消息注入并回显，见 fix-chat-ai-feature-gaps D2.15）
    #[serde(skip_serializing_if = "Option::is_none")]
    pub knowledge_refs: Option<Value>,
    /// 工具调用记录（assistant 消息；落库 4 键 {name,arguments,success,output}，
    /// output 为 4000 字符截断版。响应/UI 透出面——LLM 历史重建仍走有界注记，
    /// 见 chat-ai :: chat-ai-tool-result-persistence；旧消息无 meta → 缺省省略）
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tool_calls: Option<Value>,
}

/// 消息行 → 响应投影的附加 meta（行外活值由调用方供给；缺省 = 全空档）。
#[derive(Debug, Default, Clone)]
pub(crate) struct MessageMeta {
    pub agent_code: Option<String>,
    pub structured: Option<Value>,
    pub requires_input: bool,
    pub suggested_actions: Vec<String>,
    pub usage: Option<Value>,
    pub knowledge_refs: Option<Value>,
    pub tool_calls: Option<Value>,
}

/// 消息投影单源（2026-10-25 收敛：persist / add_message / get_messages 三处组装合一）。
/// 规则：发送方 ∈ 智能体侧联系方式集合 → assistant；用户消息恒 `agent_code=""` 且不携带
/// structured / requires_input / suggested_actions / usage；assistant 缺 agent_code 回退
/// `"general"`。knowledge_refs / tool_calls 不按角色门控（用户消息的命中引用需回显）。
pub(crate) fn render_message(
    id: i64,
    sender_addr: Option<i64>,
    content: Option<String>,
    created_at: DateTime<Utc>,
    agent_contacts: &std::collections::HashSet<i64>,
    meta: MessageMeta,
) -> ChatMessageResponse {
    let is_assistant = sender_addr
        .map(|sender| agent_contacts.contains(&sender))
        .unwrap_or(false);
    ChatMessageResponse {
        id,
        role: if is_assistant { "assistant" } else { "user" }.to_string(),
        content: content.unwrap_or_default(),
        created_at,
        agent_code: if is_assistant {
            meta.agent_code.unwrap_or_else(|| "general".to_string())
        } else {
            String::new()
        },
        structured: if is_assistant { meta.structured } else { None },
        requires_input: if is_assistant {
            meta.requires_input
        } else {
            false
        },
        suggested_actions: if is_assistant {
            meta.suggested_actions
        } else {
            vec![]
        },
        usage: if is_assistant { meta.usage } else { None },
        knowledge_refs: meta.knowledge_refs,
        tool_calls: meta.tool_calls,
    }
}

#[derive(Debug, Serialize)]
pub struct AgentInfoResponse {
    pub code: String,
    pub name: String,
    pub description: String,
    pub capabilities: Vec<String>,
    pub user_selectable: bool,
    pub sort_order: i32,
    pub icon: String,
    pub color: String,
    pub category: String,
}

#[derive(Debug, Serialize)]
pub struct MessagesListResponse {
    pub messages: Vec<ChatMessageResponse>,
    #[serde(with = "common::serde_zuid")]
    pub offset: i64,
    #[serde(with = "common::serde_zuid")]
    pub limit: i64,
}

#[derive(Debug, Serialize)]
struct GenerationStatusResponse {
    pub status: String,
    pub message: Option<ChatMessageResponse>,
    /// status="failed" 时的后端根因文本（前端轮询直接展示/抛出）
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

// ============================================
// API Response Wrappers
// ============================================

#[derive(Serialize)]
struct ApiSuccess<T: Serialize> {
    success: bool,
    data: T,
}

#[derive(Serialize)]
struct ApiError {
    success: bool,
    error: ErrorDetail,
}

#[derive(Serialize)]
struct ErrorDetail {
    code: String,
    message: String,
}

fn success<T: Serialize>(data: T) -> HttpResponse {
    HttpResponse::Ok().json(ApiSuccess {
        success: true,
        data,
    })
}

fn accepted<T: Serialize>(data: T) -> HttpResponse {
    HttpResponse::Accepted().json(ApiSuccess {
        success: true,
        data,
    })
}

fn error(code: &str, message: &str, status: actix_web::http::StatusCode) -> HttpResponse {
    HttpResponse::build(status).json(ApiError {
        success: false,
        error: ErrorDetail {
            code: code.to_string(),
            message: message.to_string(),
        },
    })
}

fn bad_request(code: &str, message: &str) -> HttpResponse {
    error(code, message, actix_web::http::StatusCode::BAD_REQUEST)
}

fn not_found(code: &str, message: &str) -> HttpResponse {
    error(code, message, actix_web::http::StatusCode::NOT_FOUND)
}

fn internal_error(code: &str, message: &str) -> HttpResponse {
    error(
        code,
        message,
        actix_web::http::StatusCode::INTERNAL_SERVER_ERROR,
    )
}

fn service_unavailable(code: &str, message: &str) -> HttpResponse {
    // API_DESIGN_SPEC §3.2（错误响应顶层平铺 `{code, message, details}`，无 `error` 包装）——
    // 本模块既有 `error()`/`internal_error()` 的 `{success:false,error:{…}}` 属历史遗留形态
    // （R2 契约测试固化，本次不动）；**新增**错误响应按 §3.2 平铺，前端 `@alioth/api`
    // 客户端优先取顶层 `code`，无需依赖嵌套兼容分支。
    HttpResponse::ServiceUnavailable().json(serde_json::json!({
        "code": code,
        "message": message,
    }))
}

/// R2（D2.5）内部错误泛化文案：DB/SQL 原文只进 telemetry，不透传响应
/// （chat_sessions 全部 internal_error 调用点统一使用；code 保留供前端分支）。
const GENERIC_INTERNAL_MSG: &str = "操作失败，请稍后重试";

/// LLM 未配置（fix-llm-unconfigured-visibility）：用户可自行修复的前提缺失，
/// 故以独立 code + 503 送达前端（MUST NOT 被 `GENERIC_INTERNAL_MSG` 泛化抹平）。
/// 前端按 code 渲染本地化文案；此处 message 为无 i18n 时的中文兜底。
const LLM_NOT_CONFIGURED_CODE: &str = "LLM_NOT_CONFIGURED";
const LLM_NOT_CONFIGURED_MSG: &str =
    "LLM 未配置：请在「系统配置 → LLM」添加可用 provider（或设置 LLM_API_KEY）后重试";

/// LLM 配置前置探测（fix-llm-unconfigured-visibility）：未配置 → `Some(503 + code)`；
/// 可用或**非未配置类失败**（DB 故障等）→ `None`（沿用既有异步失败语义）。
/// 受理前的副作用（如 regenerate 的软删旧回复）MUST 在探测之后执行。
async fn llm_preflight(pool: &PgPool) -> Option<HttpResponse> {
    match DbLlmConfigAdapter::new(pool.clone()).load_service().await {
        Err(e) => llm_unconfigured_rejection(&e),
        Ok(_) => None,
    }
}

/// LLM 配置加载失败的端点映射（fix-llm-unconfigured-visibility）：
/// `Some(503 + LLM_NOT_CONFIGURED)` = 未配置（该次触发必然失败，前置拒绝）；
/// `None` = 非未配置类失败（DB 故障等 → 维持既有异步失败语义，不前置拒绝）。
fn llm_unconfigured_rejection(err: &str) -> Option<HttpResponse> {
    db_llm_config::is_unconfigured(err)
        .then(|| service_unavailable(LLM_NOT_CONFIGURED_CODE, LLM_NOT_CONFIGURED_MSG))
}

// ============================================
// Helpers
// ============================================

fn extract_user_id(req: &HttpRequest) -> Result<i64, actix_web::Error> {
    req.extensions()
        .get::<common::context::RequestContext>()
        .map(|ctx| ctx.user_id)
        .ok_or_else(|| actix_web::error::ErrorUnauthorized("Authentication required"))
}

static SHARED_ORCHESTRATOR: OnceLock<Arc<DefaultSessionOrchestrator>> = OnceLock::new();

/// 组装一个聊天编排器（design D3 组合根）：端口 + env 由调用方注入 ⇒ 可被测试
/// 替换为假实现。生产路径 [`build_orchestrator`] 用真实适配器 + `DbTurnEnvironment`
/// 调用本函数（`OnceLock` 仅作生产缓存）。
pub fn build_orchestrator_with(
    pool: PgPool,
    i18n: I18nManagerRef,
    deps: TurnDependencies,
) -> Arc<DefaultSessionOrchestrator> {
    Arc::new(DefaultSessionOrchestrator::new(pool, i18n, deps))
}

fn build_orchestrator(pool: &PgPool, i18n: I18nManagerRef) -> Arc<DefaultSessionOrchestrator> {
    let pool = pool.clone();
    SHARED_ORCHESTRATOR
        .get_or_init(move || {
            let session_store = Arc::new(SqlxSessionAdapter::new(pool.clone()));
            let message_store = Arc::new(SqlxMessageAdapter::new(pool.clone()));
            let llm_config = Arc::new(DbLlmConfigAdapter::new(pool.clone()));
            // 后台 job 派发 seam（D2）：生产实现逐字保留原 4 个 fire-and-forget 任务体。
            let background = Arc::new(TokioBackgroundScheduler::new(
                pool.clone(),
                session_store.clone(),
                llm_config.clone(),
            ));
            let agent_dispatch = Arc::new(AgentRouterAdapter::new(
                pool.clone(),
                Arc::new(DbRoutingHistory::new(pool.clone())),
            ));
            let env = Arc::new(DbTurnEnvironment::new(pool.clone()));
            build_orchestrator_with(
                pool,
                i18n,
                TurnDependencies {
                    session_store,
                    message_store,
                    llm_config,
                    agent_dispatch,
                    background,
                    env,
                },
            )
        })
        .clone()
}

// ============================================
// Handlers
// ============================================

/// POST /api/chat-sessions
pub async fn create_session(
    pool: web::Data<PgPool>,
    i18n_manager: web::Data<I18nManagerRef>,
    req: HttpRequest,
    body: web::Json<CreateSessionRequest>,
) -> Result<HttpResponse> {
    let locale = req
        .extensions()
        .get::<Locale>()
        .cloned()
        .unwrap_or(Locale::new("zh-CN"));

    let orchestrator = build_orchestrator(pool.get_ref(), i18n_manager.get_ref().clone());

    let input = CreateSessionInput {
        title: body.title.clone(),
        context: body.context.clone(),
        user_id: extract_user_id(&req)?,
        locale: locale.to_string(),
    };

    match orchestrator.create_session(input).await {
        Ok(response) => Ok(success(response)),
        Err(e) if e.starts_with("TRIGGER_BLOCKED") => {
            Ok(HttpResponse::BadRequest().json(serde_json::json!({
                "success": false,
                "error": "TRIGGER_BLOCKED",
                "message": e
            })))
        }
        Err(e) => {
            common::telemetry::error!("Failed to create chat session: {}", e);
            Ok(internal_error("DB_ERROR", GENERIC_INTERNAL_MSG))
        }
    }
}

/// GET /api/chat-sessions — List user's sessions
pub async fn list_sessions(
    pool: web::Data<PgPool>,
    i18n_manager: web::Data<I18nManagerRef>,
    req: HttpRequest,
) -> Result<HttpResponse> {
    let user_id = extract_user_id(&req)?;
    let _orchestrator = build_orchestrator(pool.get_ref(), i18n_manager.get_ref().clone());

    let session_store = SqlxSessionAdapter::new(pool.get_ref().clone());
    match session_store.list_sessions(user_id).await {
        Ok(sessions) => {
            let responses: Vec<ChatSessionResponse> = sessions
                .into_iter()
                .map(|s| ChatSessionResponse {
                    id: s.id,
                    title: s.title,
                    status: "active".to_string(),
                    agent_code: None,
                    created_at: s.created_at,
                    updated_at: s.updated_at,
                })
                .collect();
            Ok(success(responses))
        }
        Err(e) => {
            common::telemetry::error!("Failed to list chat sessions: {}", e);
            Ok(internal_error("DB_ERROR", GENERIC_INTERNAL_MSG))
        }
    }
}

/// PATCH /api/chat-sessions/{id} — 手动重命名（D2.8：title trim 1-64 字符）
#[derive(Debug, Deserialize)]
pub struct RenameSessionRequest {
    pub title: String,
}

pub async fn rename_session(
    pool: web::Data<PgPool>,
    _i18n_manager: web::Data<I18nManagerRef>,
    req: HttpRequest,
    path: web::Path<i64>,
    body: web::Json<RenameSessionRequest>,
) -> Result<HttpResponse> {
    let session_id = path.into_inner();
    let user_id = extract_user_id(&req)?;

    let title = body.title.trim().to_string();
    let len = title.chars().count();
    if len == 0 || len > 64 {
        return Ok(bad_request(
            "INVALID_TITLE",
            "title must be 1-64 characters after trim",
        ));
    }

    let session_store = SqlxSessionAdapter::new(pool.get_ref().clone());
    match session_store
        .update_session_title(session_id, user_id, &title)
        .await
    {
        Ok(true) => match session_store.get_session(session_id, user_id).await {
            Ok(Some(s)) => Ok(success(ChatSessionResponse {
                id: s.id,
                title: s.title,
                status: "active".to_string(),
                agent_code: None,
                created_at: s.created_at,
                updated_at: s.updated_at,
            })),
            _ => Ok(internal_error(
                "DB_ERROR",
                "Session updated but reload failed",
            )),
        },
        Ok(false) => Ok(not_found(
            "SESSION_NOT_FOUND",
            &format!("Chat session {} not found", session_id),
        )),
        Err(e) => {
            common::telemetry::error!("Failed to rename session: {}", e);
            Ok(internal_error("DB_ERROR", GENERIC_INTERNAL_MSG))
        }
    }
}

/// DELETE /api/chat-sessions/{id} — Soft-delete a session
pub async fn delete_session(
    pool: web::Data<PgPool>,
    _i18n_manager: web::Data<I18nManagerRef>,
    req: HttpRequest,
    path: web::Path<i64>,
) -> Result<HttpResponse> {
    let session_id = path.into_inner();
    let user_id = extract_user_id(&req)?;

    let session_store = SqlxSessionAdapter::new(pool.get_ref().clone());
    match session_store.delete_session(session_id, user_id).await {
        Ok(()) => Ok(HttpResponse::NoContent().finish()),
        Err(e) if e == "SESSION_NOT_FOUND" => Ok(not_found(
            "SESSION_NOT_FOUND",
            &format!("Chat session {} not found", session_id),
        )),
        Err(e) => {
            common::telemetry::error!("Failed to delete session: {}", e);
            Ok(internal_error("DB_ERROR", GENERIC_INTERNAL_MSG))
        }
    }
}

/// POST /api/chat-sessions/messages/{msg_id}/feedback — 消息反馈（D2.16）
#[derive(Debug, Deserialize)]
pub struct FeedbackRequest {
    pub rating: String,
    #[serde(default)]
    pub comment: Option<String>,
}

#[derive(Debug, Serialize)]
pub struct FeedbackResponse {
    /// 当前生效 rating；None = toggle 命中已撤销（前端据此熄灭高亮）
    pub rating: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub comment: Option<String>,
}

/// 反馈审计元数据（纯函数，单测覆盖）：rating 与 toggle 撤销语义可机检。
fn feedback_audit_metadata(rating: &str, revoked: bool) -> serde_json::Value {
    serde_json::json!({ "rating": rating, "revoked": revoked })
}

pub async fn message_feedback(
    pool: web::Data<PgPool>,
    req: HttpRequest,
    path: web::Path<i64>,
    body: web::Json<FeedbackRequest>,
) -> Result<HttpResponse> {
    let msg_id = path.into_inner();
    let user_id = extract_user_id(&req)?;

    let rating = body.rating.trim().to_string();
    if rating != "up" && rating != "down" {
        return Ok(bad_request(
            "INVALID_RATING",
            "rating must be \"up\" or \"down\"",
        ));
    }
    let comment = body
        .comment
        .as_deref()
        .map(str::trim)
        .filter(|c| !c.is_empty())
        .map(String::from);

    let message_store = SqlxMessageAdapter::new(pool.get_ref().clone());

    // owner 校验：消息存在且所属 session 的 created_by_id == user（404 不区分
    // 不存在/非本人，防消息 id 枚举）
    match message_store.message_belongs_to_user(msg_id, user_id).await {
        Ok(true) => {}
        Ok(false) => {
            return Ok(not_found(
                "MESSAGE_NOT_FOUND",
                &format!("Message {} not found", msg_id),
            ))
        }
        Err(e) => {
            common::telemetry::error!("Failed to check message owner: {}", e);
            return Ok(internal_error("DB_ERROR", GENERIC_INTERNAL_MSG));
        }
    }

    match message_store
        .set_message_feedback(msg_id, user_id, &rating, comment.as_deref())
        .await
    {
        Ok(current) => {
            // 反馈变更落审计（与 knowledge_maintain 同一审计面 isahl_audit.audit_events）；
            // 审计失败只告警不阻断反馈写入（record_audit_event 契约：错误不传播）。
            let revoked = current.is_none();
            if let Err(e) = common::audit::record_audit_event_with_metadata(
                pool.get_ref(),
                user_id,
                &format!("user:{user_id}"),
                &format!("chat:message:{msg_id}"),
                "chat.feedback",
                &common::audit::Decision::Permit,
                feedback_audit_metadata(&rating, revoked),
            )
            .await
            {
                common::telemetry::warn!("message feedback audit failed: {}", e);
            }
            Ok(success(FeedbackResponse {
                rating: current,
                comment,
            }))
        }
        Err(e) => {
            common::telemetry::error!("Failed to save message feedback: {}", e);
            Ok(internal_error("DB_ERROR", GENERIC_INTERNAL_MSG))
        }
    }
}

/// POST /api/chat-sessions/{id}/messages
pub async fn add_message(
    pool: web::Data<PgPool>,
    i18n_manager: web::Data<I18nManagerRef>,
    message_req: HttpRequest,
    path: web::Path<i64>,
    req: web::Json<CreateMessageRequest>,
) -> Result<HttpResponse> {
    let session_id = path.into_inner();
    let user_id = extract_user_id(&message_req)?;

    let orchestrator = build_orchestrator(pool.get_ref(), i18n_manager.get_ref().clone());

    // D5 写侧：顶层兄弟字段与 context 折为规范单深度形态后再存入会话快照。
    let context = ChatContextEnvelope::from_parts(
        req.context.clone(),
        req.knowledge_context.clone(),
        req.suggested_agent.clone(),
    )
    .to_session_context();

    match orchestrator
        .add_message(
            session_id,
            NewMessage {
                content: req.content.clone(),
                context,
                attachments: req.attachments.clone(),
                knowledge_refs: req.knowledge_refs.clone(),
                linked_work: req.linked_work.clone(),
            },
            user_id,
        )
        .await
    {
        Ok(response) => Ok(success(response)),
        Err(e) if e == "SESSION_NOT_FOUND" => Ok(not_found(
            "SESSION_NOT_FOUND",
            &format!("Chat session {} not found", session_id),
        )),
        Err(e) => {
            common::telemetry::error!("Failed to add chat message: {}", e);
            Ok(internal_error("DB_ERROR", GENERIC_INTERNAL_MSG))
        }
    }
}

/// GET /api/chat-sessions/{id}/messages — Load paginated message history
pub async fn get_messages(
    pool: web::Data<PgPool>,
    req: HttpRequest,
    path: web::Path<i64>,
    query: web::Query<MessagesQuery>,
) -> Result<HttpResponse> {
    let session_id = path.into_inner();
    let user_id = extract_user_id(&req)?;
    let offset = query.offset.unwrap_or(0);
    let limit = query.limit.unwrap_or(50).min(100);

    // 角色推导与投影单源 = `render_message`（发送方 ∈ 智能体侧联系方式集合 → assistant，
    // 其余含 NULL sender → user）。查询失败降级为空集（全部按 user 渲染），
    // 不让历史接口因该查询失败 500。
    let agent_contacts =
        crate::api::chat_sessions::memory_scope::agent_contact_id_set(pool.get_ref())
            .await
            .unwrap_or_default();

    let message_store = SqlxMessageAdapter::new(pool.get_ref().clone());
    match message_store
        .get_messages(session_id, user_id, offset, limit)
        .await
    {
        Ok(rows) => {
            let messages: Vec<ChatMessageResponse> = rows
                .into_iter()
                .map(|r| {
                    // meta JOIN 恢复真实 agent_code/structured（旧消息无 meta → assistant
                    // 回退 general 与既有硬编码同值；user 恒空串——门控在 render_message）
                    render_message(
                        r.id,
                        r.fk_sender_addr,
                        r.content,
                        r.created_at,
                        &agent_contacts,
                        MessageMeta {
                            agent_code: r.agent_code,
                            structured: r.structured,
                            requires_input: false,
                            suggested_actions: vec![],
                            usage: r.usage,
                            knowledge_refs: r.knowledge_refs,
                            tool_calls: r.tool_calls,
                        },
                    )
                })
                .collect();
            Ok(success(MessagesListResponse {
                messages,
                offset,
                limit,
            }))
        }
        Err(e) => {
            common::telemetry::error!("Failed to get messages: {}", e);
            Ok(internal_error("DB_ERROR", GENERIC_INTERNAL_MSG))
        }
    }
}

/// 触发一轮后台生成（generate-response / regenerate 共用）：解析本轮用户消息
/// id 为 generation_id → registry 开轮（在途 409 单飞）→ spawn process_turn → 202。
/// Err("NO_USER_MESSAGE") / Err("GENERATION_IN_PROGRESS") / DB 类错误由调用方映射 HTTP。
async fn launch_generation(
    pool: PgPool,
    i18n: I18nManagerRef,
    locale: Locale,
    session_id: i64,
    user_id: i64,
    model: Option<String>,
) -> Result<HttpResponse, String> {
    let locale_str = locale.to_string();
    // LLM 未配置前置探测（fix-llm-unconfigured-visibility）：未配置时本轮**必然失败**，
    // 不进入 202 异步 → 前端在触发时即拿到 LLM_NOT_CONFIGURED（而非 30-60s 后的英文失败）。
    // 其余 load 失败（DB 故障等）维持既有异步语义（错误经 turn 落 Failed 终态）。
    if let Some(rejection) = llm_preflight(&pool).await {
        return Ok(rejection);
    }

    // D2.13：generation_id = 本轮用户消息 id（用户侧判定见 MessageStorePort）
    let message_store = SqlxMessageAdapter::new(pool.clone());
    let generation_id = match message_store.get_last_user_message_row(session_id).await {
        Ok(Some(row)) => row.id,
        Ok(None) => return Err("NO_USER_MESSAGE".to_string()),
        // DB 错误（如缺表/连接失败）不得吞为 NO_USER_MESSAGE——透传根因
        // 便于定位（实测 wz 库缺 019 表时被误导报「请先发送消息」）。
        Err(e) => return Err(format!("DB_ERROR: {}", e)),
    };

    // 单飞（跨传输统一）：该会话已有在途回合（HTTP 或 WS 开轮均算）→ 409。
    if generation::has_in_flight(session_id).await {
        return Err("GENERATION_IN_PROGRESS".to_string());
    }

    let cancel_rx = generation::start(session_id, generation_id).await;

    // Spawn background task — do NOT block the HTTP worker
    tokio::spawn(async move {
        let orchestrator = build_orchestrator(&pool, i18n);

        let input = TurnInput {
            session_id,
            user_id,
            locale: locale_str,
            model,
            cancel: Some(cancel_rx),
        };

        let result = orchestrator.process_turn(input, None).await;

        match result {
            Ok(turn_result) => {
                generation::finish(
                    session_id,
                    generation_id,
                    generation::GenerationStatus::Completed(Box::new(turn_result.message)),
                )
                .await;
            }
            Err(e) => {
                common::telemetry::error!(
                    "Background generation failed for session {}: {}",
                    session_id,
                    e
                );
                // 用户可见文本剥离内部哨兵（MUST NOT 泄漏 llm-unconfigured: 标记）
                generation::finish(
                    session_id,
                    generation_id,
                    generation::GenerationStatus::Failed(
                        db_llm_config::visible_message(&e).to_string(),
                    ),
                )
                .await;
            }
        }
    });

    // Return 202 Accepted immediately（generation_id 字符串化——ID 精度）
    Ok(accepted(serde_json::json!({
        "session_id": session_id.to_string(),
        "generation_id": generation_id.to_string(),
        "status": "processing"
    })))
}

/// POST /api/chat-sessions/{id}/generate-response — Async (background task)
pub async fn generate_response(
    pool: web::Data<PgPool>,
    i18n_manager: web::Data<I18nManagerRef>,
    req: HttpRequest,
    path: web::Path<i64>,
    // 可选 JSON 体（chat 模型切换）：无体/解析失败 → None = deep 档默认
    body: Option<web::Json<GenerateResponseRequest>>,
) -> Result<HttpResponse> {
    let locale = req
        .extensions()
        .get::<Locale>()
        .cloned()
        .unwrap_or(Locale::new("zh-CN"));
    let session_id = path.into_inner();
    let user_id = extract_user_id(&req)?;

    match launch_generation(
        pool.get_ref().clone(),
        i18n_manager.get_ref().clone(),
        locale,
        session_id,
        user_id,
        body.as_ref().and_then(|b| b.model.clone()),
    )
    .await
    {
        Ok(resp) => Ok(resp),
        Err(e) if e == "NO_USER_MESSAGE" => Ok(bad_request(
            "NO_USER_MESSAGE",
            "generate-response 前必须先在会话中发送一条用户消息",
        )),
        // 单飞（跨传输统一）：已有在途回合（含 WS 开轮）→ 409（语义同 regenerate）
        Err(e) if e == "GENERATION_IN_PROGRESS" => {
            Ok(HttpResponse::Conflict().json(serde_json::json!({
                "success": false,
                "error": {
                    "code": "GENERATION_IN_PROGRESS",
                    "message": "该会话已有生成进行中，请等待完成或先取消"
                }
            })))
        }
        Err(e) => {
            common::telemetry::error!(
                "Failed to launch generation for session {}: {}",
                session_id,
                e
            );
            Ok(internal_error("DB_ERROR", GENERIC_INTERNAL_MSG))
        }
    }
}

/// POST /api/chat-sessions/{id}/regenerate — 重生成（协调者契约，M3 已调用）：
/// 软删最后一条 assistant 消息 + 清 meta → 触发新一轮生成（202 含 generation_id）。
pub async fn regenerate_response(
    pool: web::Data<PgPool>,
    i18n_manager: web::Data<I18nManagerRef>,
    req: HttpRequest,
    path: web::Path<i64>,
    // 可选 JSON 体（chat 模型切换）：无体/解析失败 → None = deep 档默认
    body: Option<web::Json<GenerateResponseRequest>>,
) -> Result<HttpResponse> {
    let locale = req
        .extensions()
        .get::<Locale>()
        .cloned()
        .unwrap_or(Locale::new("zh-CN"));
    let session_id = path.into_inner();
    let user_id = extract_user_id(&req)?;

    // 并发防护（P3）：该 session 已有进行中生成时拒绝重复 regenerate
    // （409 明确语义；判定单源 = generation::has_in_flight——WS 开轮的在途回合同样计入；
    // launch_generation 内含同判据，此处前置拦截以免白软删旧回复）
    if generation::has_in_flight(session_id).await {
        return Ok(HttpResponse::Conflict().json(serde_json::json!({
            "success": false,
            "error": {
                "code": "GENERATION_IN_PROGRESS",
                "message": "该会话已有生成进行中，请等待完成或先取消"
            }
        })));
    }
    // LLM 未配置前置探测（fix-llm-unconfigured-visibility）：MUST 在软删旧回复**之前**——
    // 否则未配置时旧 assistant 消息已被软删而新回复永不产生（用户净损失一条回复）。
    if let Some(rejection) = llm_preflight(pool.get_ref()).await {
        return Ok(rejection);
    }

    // assistant 定位按智能体侧联系方式（`agent-<code>` 前缀 ∪ 历史 `llm-agent`），
    // 不再依赖单一共享联系人（E1：判定 MUST 以 code 前缀为唯一依据）。
    if let Err(e) = db_message_meta::soft_delete_last_assistant(pool.get_ref(), session_id).await {
        common::telemetry::error!("regenerate: 清理旧回复失败: {}", e);
        return Ok(internal_error("DB_ERROR", GENERIC_INTERNAL_MSG));
    }

    match launch_generation(
        pool.get_ref().clone(),
        i18n_manager.get_ref().clone(),
        locale,
        session_id,
        user_id,
        body.as_ref().and_then(|b| b.model.clone()),
    )
    .await
    {
        Ok(resp) => Ok(resp),
        Err(e) if e == "NO_USER_MESSAGE" => Ok(bad_request(
            "NO_USER_MESSAGE",
            "regenerate 前必须先在会话中发送一条用户消息",
        )),
        // 竞态兜底（前置检查后 WS/HTTP 又开轮）：与前置拦截同语义
        Err(e) if e == "GENERATION_IN_PROGRESS" => {
            Ok(HttpResponse::Conflict().json(serde_json::json!({
                "success": false,
                "error": {
                    "code": "GENERATION_IN_PROGRESS",
                    "message": "该会话已有生成进行中，请等待完成或先取消"
                }
            })))
        }
        Err(e) => {
            common::telemetry::error!(
                "Failed to launch regeneration for session {}: {}",
                session_id,
                e
            );
            Ok(internal_error("DB_ERROR", GENERIC_INTERNAL_MSG))
        }
    }
}

/// DELETE /api/chat-sessions/messages/{msg_id} — 软删消息（协调者契约，M3 已调用）
pub async fn delete_message(
    pool: web::Data<PgPool>,
    _i18n_manager: web::Data<I18nManagerRef>,
    req: HttpRequest,
    path: web::Path<i64>,
) -> Result<HttpResponse> {
    let msg_id = path.into_inner();
    let user_id = extract_user_id(&req)?;

    let message_store = SqlxMessageAdapter::new(pool.get_ref().clone());
    match message_store.message_belongs_to_user(msg_id, user_id).await {
        Ok(true) => {}
        Ok(false) => {
            return Ok(not_found(
                "MESSAGE_NOT_FOUND",
                &format!("Message {} not found", msg_id),
            ))
        }
        Err(e) => {
            common::telemetry::error!("Failed to check message owner: {}", e);
            return Ok(internal_error("DB_ERROR", GENERIC_INTERNAL_MSG));
        }
    }

    match message_store.soft_delete_message(msg_id).await {
        Ok(true) => Ok(HttpResponse::NoContent().finish()),
        Ok(false) => Ok(not_found(
            "MESSAGE_NOT_FOUND",
            &format!("Message {} not found", msg_id),
        )),
        Err(e) => {
            common::telemetry::error!("Failed to delete message: {}", e);
            Ok(internal_error("DB_ERROR", GENERIC_INTERNAL_MSG))
        }
    }
}

/// GET /api/chat-sessions/{id}/response — Poll for async generation result
/// 支持 ?generation_id=<string> 精确轮询；无参 = 该 session 最新条目（向后兼容）。
pub async fn get_response_status(
    pool: web::Data<PgPool>,
    _i18n_manager: web::Data<I18nManagerRef>,
    req: HttpRequest,
    path: web::Path<i64>,
    query: web::Query<GenerationQuery>,
) -> Result<HttpResponse> {
    let session_id = path.into_inner();
    let user_id = extract_user_id(&req)?;

    // 属主校验（404 不区分不存在/非本人；与 cancel/delete 端点同形）
    match session_owned_by(pool.get_ref(), session_id, user_id).await {
        Ok(true) => {}
        Ok(false) => {
            return Ok(not_found(
                "SESSION_NOT_FOUND",
                &format!("Chat session {} not found", session_id),
            ))
        }
        Err(e) => {
            common::telemetry::error!("response poll: owner check failed: {}", e);
            return Ok(internal_error("DB_ERROR", GENERIC_INTERNAL_MSG));
        }
    }

    // key 解析：显式 generation_id 精确查；缺省 → session 最新条目
    let snap = match query.generation_id {
        Some(gid) => generation::snapshot(session_id, gid).await,
        None => generation::latest(session_id).await,
    };
    let Some(snap) = snap else {
        return Ok(accepted(GenerationStatusResponse {
            status: "processing".to_string(),
            message: None,
            error: None,
        }));
    };

    match snap {
        generation::GenerationSnapshot::Completed(msg) => {
            // Clean up registry entry after successful delivery
            //（显式轮询可删；无参路径按最新 key 清理——None 态不受影响）
            let gid = match query.generation_id {
                Some(gid) => gid,
                None => {
                    // latest 命中 Completed ⇒ 必有最新条目；重新解析其 id 供清理
                    generation::latest_generation_id(session_id)
                        .await
                        .unwrap_or_default()
                }
            };
            generation::remove(session_id, gid).await;
            Ok(success(GenerationStatusResponse {
                status: "completed".to_string(),
                message: Some(*msg),
                error: None,
            }))
        }
        generation::GenerationSnapshot::Failed(err) => {
            // 失败：200 + status:"failed"（前端轮询已处理该分支立即终止）。
            // 不读后即删——保留至 TTL，防并发/重试轮询拿到 None → 202 假象
            // （2026-09-01 实证：500 被 ApiClient 重试拦截器吞掉后失败证据消失）。
            // 过期条目由 generation::start 的 GC 清理。
            Ok(success(GenerationStatusResponse {
                status: "failed".to_string(),
                message: None,
                error: Some(err),
            }))
        }
        generation::GenerationSnapshot::Processing => Ok(accepted(GenerationStatusResponse {
            status: "processing".to_string(),
            message: None,
            error: None,
        })),
    }
}

/// 会话属主校验（poll/cancel 端点用）：session 存在且 created_by_id == user。
/// Ok(true) 属主；Ok(false) 不存在或非本人（404 不区分，防枚举）。
async fn session_owned_by(pool: &PgPool, session_id: i64, user_id: i64) -> Result<bool, String> {
    let owner: Option<i64> = sqlx::query_scalar(
        r#"SELECT created_by_id FROM isahl."zc_id_thre-ai_session"
           WHERE id = $1 AND deleted_at IS NULL"#,
    )
    .bind(session_id)
    .fetch_optional(pool)
    .await
    .map_err(|e| format!("session owner check failed: {}", e))?;
    Ok(owner == Some(user_id))
}

/// POST /api/chat-sessions/{id}/cancel — 取消当前后台生成（D2.9）
pub async fn cancel_generation(
    pool: web::Data<PgPool>,
    _i18n_manager: web::Data<I18nManagerRef>,
    req: HttpRequest,
    path: web::Path<i64>,
) -> Result<HttpResponse> {
    let session_id = path.into_inner();
    let user_id = extract_user_id(&req)?;

    // 属主校验（404 不区分不存在/非本人）
    match session_owned_by(pool.get_ref(), session_id, user_id).await {
        Ok(true) => {}
        Ok(false) => {
            return Ok(not_found(
                "SESSION_NOT_FOUND",
                &format!("Chat session {} not found", session_id),
            ))
        }
        Err(e) => {
            common::telemetry::error!("cancel: owner check failed: {}", e);
            return Ok(internal_error("DB_ERROR", GENERIC_INTERNAL_MSG));
        }
    }

    // D2.13：cancel 无 generation_id 参数 → 取消该 session 最新在途回合
    //（判定/置位单源 = generation::cancel_latest；WS 开轮的在途回合同样可取消）
    let cancelled = generation::cancel_latest(session_id).await;

    Ok(success(serde_json::json!({
        "session_id": session_id.to_string(),
        "cancelled": cancelled
    })))
}

/// GET /api/chat-sessions/agents
/// List all available agents（合并数据库配置；含 code="auto" 自动路由入口）
pub async fn list_agents(
    pool: web::Data<PgPool>,
    i18n_manager: web::Data<I18nManagerRef>,
    req: HttpRequest,
) -> Result<HttpResponse> {
    let locale = req
        .extensions()
        .get::<Locale>()
        .cloned()
        .unwrap_or(Locale::new("zh-CN"))
        .to_string();
    let orchestrator = build_orchestrator(pool.get_ref(), i18n_manager.get_ref().clone());

    match orchestrator.list_agents(&locale).await {
        Ok(agents) => Ok(success(agents)),
        Err(e) => {
            common::telemetry::error!("Failed to list agents: {}", e);
            Ok(internal_error("AGENT_ERROR", GENERIC_INTERNAL_MSG))
        }
    }
}

/// GET /api/chat-sessions/model-options — 模型档位与实际模型名（chat 模型切换）
pub async fn model_options(
    pool: web::Data<PgPool>,
    i18n_manager: web::Data<I18nManagerRef>,
) -> Result<HttpResponse> {
    let orchestrator = build_orchestrator(pool.get_ref(), i18n_manager.get_ref().clone());

    match orchestrator.list_model_options().await {
        Ok(options) => Ok(success(options)),
        // 未配置：前端须能区分并给出「去配置」提示（fix-llm-unconfigured-visibility）
        Err(e) if db_llm_config::is_unconfigured(&e) => Ok(service_unavailable(
            LLM_NOT_CONFIGURED_CODE,
            LLM_NOT_CONFIGURED_MSG,
        )),
        Err(e) => {
            common::telemetry::error!("Failed to load model options: {}", e);
            Ok(internal_error("LLM_CONFIG_ERROR", GENERIC_INTERNAL_MSG))
        }
    }
}

pub async fn switch_agent(
    pool: web::Data<PgPool>,
    i18n_manager: web::Data<I18nManagerRef>,
    req: HttpRequest,
    path: web::Path<i64>,
    body: web::Json<SwitchAgentRequest>,
) -> Result<HttpResponse> {
    let session_id = path.into_inner();
    let user_id = extract_user_id(&req)?;

    let orchestrator = build_orchestrator(pool.get_ref(), i18n_manager.get_ref().clone());

    match orchestrator
        .switch_agent(session_id, &body.agent_code, user_id)
        .await
    {
        Ok(()) => Ok(success(serde_json::json!({
            "session_id": session_id.to_string(),
            "agent_code": body.agent_code,
            "message": "Agent switched successfully"
        }))),
        Err(e) if e == "SESSION_NOT_FOUND" => {
            Ok(not_found("SESSION_NOT_FOUND", "Session not found"))
        }
        Err(e) if e.starts_with("Agent") => Ok(bad_request("INVALID_AGENT", &e)),
        Err(e) => {
            common::telemetry::error!("Failed to switch agent: {}", e);
            Ok(internal_error("DB_ERROR", GENERIC_INTERNAL_MSG))
        }
    }
}

/// POST /api/chat-sessions/{id}/execute-action
/// 执行业务动作（D2.1）：action_id = "agent_action:<type>" 或上一轮 structured
/// 建议动作 id；Explicit 级（batch_approve/status_transition）必须 confirmed=true。
pub async fn execute_action(
    pool: web::Data<PgPool>,
    i18n_manager: web::Data<I18nManagerRef>,
    req: HttpRequest,
    path: web::Path<i64>,
    body: web::Json<ExecuteActionRequest>,
) -> Result<HttpResponse> {
    let session_id = path.into_inner();
    let user_id = extract_user_id(&req)?;

    let orchestrator = build_orchestrator(pool.get_ref(), i18n_manager.get_ref().clone());
    match orchestrator
        .execute_action(
            session_id,
            &body.action_id,
            body.params.clone(),
            body.confirmed,
            user_id,
        )
        .await
    {
        Ok(resp) => Ok(success(resp)),
        Err(e) if e == "SESSION_NOT_FOUND" => {
            Ok(not_found("SESSION_NOT_FOUND", "Session not found"))
        }
        Err(e) if e.starts_with("CONFIRMATION_REQUIRED") => {
            Ok(bad_request("CONFIRMATION_REQUIRED", &e))
        }
        Err(e) if e.starts_with("ACTION_NOT_FOUND") => Ok(not_found(
            "ACTION_NOT_FOUND",
            &format!("Action '{}' not found in session state", body.action_id),
        )),
        Err(e)
            if e.starts_with("MISSING_")
                || e.starts_with("INVALID_")
                || e.starts_with("ACTION_DENIED")
                || e.starts_with("UNKNOWN_ACTION_TYPE") =>
        {
            Ok(bad_request("ACTION_ERROR", &e))
        }
        Err(e) => {
            common::telemetry::error!("execute-action failed (session {}): {}", session_id, e);
            Ok(internal_error(
                "ACTION_EXECUTION_ERROR",
                GENERIC_INTERNAL_MSG,
            ))
        }
    }
}

// ============================================
// Route Configuration
// ============================================

#[derive(serde::Deserialize)]
pub struct ExternalSourceConfirmRequest {
    pub kind: String,
    pub target: String,
}

/// 外源人工确认留痕（isahl_audit.audit_events）；失败仅告警，不回滚业务动作。
async fn audit_external_source(
    pool: &PgPool,
    req: &HttpRequest,
    user_id: i64,
    kind: &str,
    target: &str,
    operation: &str,
    decision: common::audit::Decision,
) {
    let username = common::context::extract_username(req).unwrap_or_default();
    let subject = common::audit::resolve_subject(&username, user_id);
    let metadata = serde_json::json!({
        "actor": {
            "user_id": user_id.to_string(),
            "username": username,
            "email": common::context::extract_user_email(req),
        },
        "kind": kind,
        "target": target,
    });
    if let Err(e) = common::audit::record_audit_event_with_metadata(
        pool,
        user_id,
        &subject,
        &format!("external_source:{kind}"),
        operation,
        &decision,
        metadata,
    )
    .await
    {
        common::telemetry::warn!("external source audit failed: {e}");
    }
}

/// POST `/chat-sessions/{id}/external-source-confirm` —— 签发**一次性**外源授权。
///
/// 唯一确认入口 = 用户点击（HTTP）；LLM 工具参数里的 `confirmed:true` 永不采信（change D10）。
pub async fn confirm_external_source(
    pool: web::Data<PgPool>,
    req: HttpRequest,
    path: web::Path<i64>,
    body: web::Json<ExternalSourceConfirmRequest>,
) -> Result<HttpResponse> {
    let session_id = path.into_inner();
    let user_id = extract_user_id(&req)?;
    let session_store = SqlxSessionAdapter::new(pool.get_ref().clone());
    match session_store.get_session(session_id, user_id).await {
        Ok(Some(_)) => {}
        Ok(None) => return Ok(not_found("SESSION_NOT_FOUND", "会话不存在")),
        Err(e) => return Ok(internal_error("SESSION_LOOKUP_FAILED", &e.to_string())),
    }
    match external_source_grant::issue(user_id, session_id, &body.kind, &body.target) {
        Ok(view) => {
            audit_external_source(
                pool.get_ref(),
                &req,
                user_id,
                &body.kind,
                &body.target,
                "external_source.confirm",
                common::audit::Decision::Permit,
            )
            .await;
            external_source_requests::clear(user_id, session_id, &body.kind, &body.target);
            Ok(success(view))
        }
        Err(e) => Ok(bad_request("INVALID_EXTERNAL_SOURCE", &e)),
    }
}

/// GET `/chat-sessions/external-sources/capability` —— 外源能力状态（UI 置灰/API 前置共用判据）。
pub async fn external_sources_capability() -> Result<HttpResponse> {
    Ok(success(external_source_status::probe().await))
}

/// GET `/chat-sessions/{id}/external-source-requests` —— 待人工确认的外源请求。
pub async fn list_external_source_requests(
    pool: web::Data<PgPool>,
    req: HttpRequest,
    path: web::Path<i64>,
) -> Result<HttpResponse> {
    let session_id = path.into_inner();
    let user_id = extract_user_id(&req)?;
    let session_store = SqlxSessionAdapter::new(pool.get_ref().clone());
    match session_store.get_session(session_id, user_id).await {
        Ok(Some(_)) => {}
        Ok(None) => return Ok(not_found("SESSION_NOT_FOUND", "会话不存在")),
        Err(e) => return Ok(internal_error("SESSION_LOOKUP_FAILED", &e.to_string())),
    }
    Ok(success(external_source_requests::list(user_id, session_id)))
}

#[derive(serde::Deserialize)]
pub struct DismissExternalSourceRequest {
    pub kind: String,
    pub target: String,
}

/// POST `/chat-sessions/{id}/external-source-requests/dismiss` —— 用户拒绝（仅清展示条目）。
pub async fn dismiss_external_source_request(
    pool: web::Data<PgPool>,
    req: HttpRequest,
    path: web::Path<i64>,
    body: web::Json<DismissExternalSourceRequest>,
) -> Result<HttpResponse> {
    let session_id = path.into_inner();
    let user_id = extract_user_id(&req)?;
    let session_store = SqlxSessionAdapter::new(pool.get_ref().clone());
    match session_store.get_session(session_id, user_id).await {
        Ok(Some(_)) => {}
        Ok(None) => return Ok(not_found("SESSION_NOT_FOUND", "会话不存在")),
        Err(e) => return Ok(internal_error("SESSION_LOOKUP_FAILED", &e.to_string())),
    }
    audit_external_source(
        pool.get_ref(),
        &req,
        user_id,
        &body.kind,
        &body.target,
        "external_source.dismiss",
        common::audit::Decision::Deny,
    )
    .await;
    external_source_requests::clear(user_id, session_id, &body.kind, &body.target);
    Ok(success(serde_json::json!({ "dismissed": true })))
}

#[derive(serde::Deserialize)]
pub struct DbQueryRequest {
    /// outbound_client 注册行 code（DSN 唯一来源）
    pub code: String,
    pub query: String,
}

/// POST `/chat-sessions/external-sources/db-query` —— 经注册行代理只读 DB 查询。
///
/// 沙箱不可用 ⇒ 立即 `SANDBOX_UNAVAILABLE`（fail-closed，无进程内回落）。
pub async fn external_source_db_query(
    pool: web::Data<PgPool>,
    body: web::Json<DbQueryRequest>,
) -> Result<HttpResponse> {
    let capability = external_source_status::probe().await;
    if !capability.available {
        return Ok(internal_error(
            "SANDBOX_UNAVAILABLE",
            capability.reason.as_deref().unwrap_or("沙箱不可用"),
        ));
    }
    match external_source_db::run(pool.get_ref(), &body.code, &body.query).await {
        Ok(text) => Ok(success(serde_json::json!({ "text": text }))),
        Err(e) => Ok(bad_request("EXTERNAL_DB_QUERY_FAILED", &e)),
    }
}

#[derive(serde::Deserialize)]
pub struct FolderApprovalRequest {
    pub paths: Vec<String>,
}

/// POST `/chat-sessions/{id}/folder-approval` —— 人在回路审批签发（一次性，LLM 不可自批）。
pub async fn confirm_folder_access(
    pool: web::Data<PgPool>,
    req: HttpRequest,
    path: web::Path<i64>,
    body: web::Json<FolderApprovalRequest>,
) -> Result<HttpResponse> {
    let session_id = path.into_inner();
    let user_id = extract_user_id(&req)?;
    let session_store = SqlxSessionAdapter::new(pool.get_ref().clone());
    match session_store.get_session(session_id, user_id).await {
        Ok(Some(_)) => {}
        Ok(None) => return Ok(not_found("SESSION_NOT_FOUND", "会话不存在")),
        Err(e) => return Ok(internal_error("SESSION_LOOKUP_FAILED", &e.to_string())),
    }
    match folder_approval::issue(user_id, session_id, &body.paths) {
        Ok(view) => {
            for path in &body.paths {
                audit_external_source(
                    pool.get_ref(),
                    &req,
                    user_id,
                    "folder",
                    path,
                    "external_source.folder_approve",
                    common::audit::Decision::Permit,
                )
                .await;
                external_source_requests::clear(user_id, session_id, "folder", path);
            }
            Ok(success(view))
        }
        Err(e) => Ok(bad_request("INVALID_FOLDER_APPROVAL", &e)),
    }
}

pub fn configure_routes(cfg: &mut web::ServiceConfig) {
    // EmpAgent admin/agents 管理面已下沉 gateway-sso crate（move-chat-admin-agents-to-sso）：
    // embedded 形态经 host 组合根 gateway_sso::facade::routes::configure_protected_routes 挂载，remote 形态
    // 由独立 SSO 进程承载 + Gateway 反代 /api/chat-sessions/admin 前缀（同规约）。
    cfg.service(
        web::scope("/chat-sessions")
            .route("", web::post().to(create_session))
            .route("", web::get().to(list_sessions))
            .route("/agents", web::get().to(list_agents))
            .route("/model-options", web::get().to(model_options))
            .route(
                "/external-sources/capability",
                web::get().to(external_sources_capability),
            )
            .route(
                "/external-sources/db-query",
                web::post().to(external_source_db_query),
            )
            .route(
                "/{id}/external-source-requests",
                web::get().to(list_external_source_requests),
            )
            .route(
                "/{id}/external-source-requests/dismiss",
                web::post().to(dismiss_external_source_request),
            )
            .route("/{id}", web::delete().to(delete_session))
            .route("/{id}", web::patch().to(rename_session))
            .route("/{id}/messages", web::post().to(add_message))
            .route("/{id}/messages", web::get().to(get_messages))
            .route(
                "/messages/{msg_id}/feedback",
                web::post().to(message_feedback),
            )
            .route("/messages/{msg_id}", web::delete().to(delete_message))
            .route("/{id}/generate-response", web::post().to(generate_response))
            .route("/{id}/regenerate", web::post().to(regenerate_response))
            .route("/{id}/cancel", web::post().to(cancel_generation))
            .route("/{id}/response", web::get().to(get_response_status))
            .route("/{id}/switch-agent", web::post().to(switch_agent))
            .route("/{id}/execute-action", web::post().to(execute_action))
            .route(
                "/{id}/external-source-confirm",
                web::post().to(confirm_external_source),
            )
            .route(
                "/{id}/folder-approval",
                web::post().to(confirm_folder_access),
            )
            .route("/{id}/ws", web::get().to(ws_handler::ws_connect))
            // AI-Chat 语音（能力路由 DeepSeek / active provider OpenAI 兼容音频端点）
            .app_data(web::JsonConfig::default().limit(1024 * 1024))
            .route("/voice/asr", web::post().to(voice::asr))
            .route("/voice/tts", web::post().to(voice::tts)),
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 投影单源默认值（E 收敛判据）：user 恒空 agent_code/无 structured/usage；
    /// assistant 缺 agent_code 回退 general；knowledge_refs 不按角色门控。
    #[test]
    fn render_message_role_defaults_converge() {
        let contacts: std::collections::HashSet<i64> = [7i64].into();
        let now = chrono::Utc::now();
        let live_meta = MessageMeta {
            agent_code: Some("flow-design".to_string()),
            structured: Some(serde_json::json!({})),
            requires_input: true,
            suggested_actions: vec!["a".to_string()],
            usage: Some(serde_json::json!({"total": 1})),
            knowledge_refs: Some(serde_json::json!([{"key": "k"}])),
            tool_calls: Some(serde_json::json!([])),
        };
        // assistant（sender ∈ contacts）：活值透传
        let a = render_message(
            1,
            Some(7),
            Some("hi".to_string()),
            now,
            &contacts,
            live_meta.clone(),
        );
        assert_eq!(a.role, "assistant");
        assert_eq!(a.agent_code, "flow-design");
        assert!(a.requires_input && a.structured.is_some() && a.usage.is_some());
        // assistant 缺 agent_code → general 回退
        let meta_general = MessageMeta {
            knowledge_refs: Some(serde_json::json!([])),
            ..Default::default()
        };
        let g = render_message(2, Some(7), None, now, &contacts, meta_general);
        assert_eq!(g.agent_code, "general");
        assert_eq!(g.content, "");
        // user（sender 不在集合）：即便 meta 带活值也按角色门控；knowledge_refs 保留回显
        let u = render_message(3, Some(9), Some("q".to_string()), now, &contacts, live_meta);
        assert_eq!(u.role, "user");
        assert_eq!(u.agent_code, "");
        assert!(u.structured.is_none() && u.usage.is_none() && u.suggested_actions.is_empty());
        assert!(
            u.knowledge_refs.is_some(),
            "用户消息命中引用需回显（不门控）"
        );
        // NULL sender → user
        let n = render_message(4, None, None, now, &contacts, MessageMeta::default());
        assert_eq!(n.role, "user");
    }

    /// R2：internal_error 响应结构不变（success/error.code/error.message），
    /// message 为泛化中文文案（无 SQL/DB 原文；code 保留供前端分支）。
    #[actix_web::test]
    async fn internal_error_generic_message_keeps_code() {
        let resp = internal_error("DB_ERROR", GENERIC_INTERNAL_MSG);
        assert_eq!(
            resp.status(),
            actix_web::http::StatusCode::INTERNAL_SERVER_ERROR
        );
        let body = actix_web::body::to_bytes(resp.into_body())
            .await
            .expect("body bytes");
        let parsed: serde_json::Value = serde_json::from_slice(&body).expect("json body");
        assert_eq!(parsed["success"], false);
        assert_eq!(parsed["error"]["code"], "DB_ERROR");
        assert_eq!(parsed["error"]["message"], GENERIC_INTERNAL_MSG);
        // 泛化文案不得含 SQL/表结构细节痕迹
        let msg = parsed["error"]["message"].as_str().unwrap();
        assert!(!msg.contains("error") && !msg.contains("sql") && !msg.contains("constraint"));
    }

    /// 未配置前置拒绝：503 + code=LLM_NOT_CONFIGURED（MUST NOT 泛化为 500、MUST NOT 202 受理）。
    #[actix_web::test]
    async fn llm_unconfigured_preflight_returns_503_with_code() {
        let raw = format!(
            "{} LLM_API_KEY not configured. Add an LLM provider in System Config > LLM",
            llm::assist::LLM_UNCONFIGURED_MARKER
        );
        let resp = llm_unconfigured_rejection(&raw).expect("未配置 MUST 前置拒绝");
        assert_eq!(
            resp.status(),
            actix_web::http::StatusCode::SERVICE_UNAVAILABLE
        );
        let body = actix_web::body::to_bytes(resp.into_body())
            .await
            .expect("body bytes");
        let parsed: serde_json::Value = serde_json::from_slice(&body).expect("json body");
        // API_DESIGN_SPEC §3.2：新增错误响应顶层平铺（无 error 包装）
        assert_eq!(parsed["code"], LLM_NOT_CONFIGURED_CODE);
        assert_eq!(parsed["message"], LLM_NOT_CONFIGURED_MSG);
        assert!(parsed.get("error").is_none(), "MUST NOT 使用 error 包装");
        // 用户可见文案 MUST NOT 含内部哨兵
        let msg = parsed["message"].as_str().unwrap();
        assert!(!msg.contains(llm::assist::LLM_UNCONFIGURED_MARKER));
    }

    /// 非未配置类失败不前置拒绝（DB 故障维持既有异步失败语义）。
    #[test]
    fn llm_other_failure_is_not_rejected() {
        assert!(llm_unconfigured_rejection("DB error: connection refused").is_none());
        assert!(llm_unconfigured_rejection("llm-unconfiguredX: near-miss").is_none());
    }

    /// 后台失败文本落库前剥离哨兵（`/response` 的 error 为用户可见文本）。
    #[test]
    fn llm_failure_visible_text_strips_marker() {
        let raw = format!(
            "{} LLM_API_KEY not configured.",
            llm::assist::LLM_UNCONFIGURED_MARKER
        );
        assert_eq!(
            db_llm_config::visible_message(&raw),
            "LLM_API_KEY not configured."
        );
        // 无哨兵文本原样透传
        assert_eq!(
            db_llm_config::visible_message("plain failure"),
            "plain failure"
        );
    }

    #[test]
    fn feedback_audit_metadata_marks_rating_and_revocation() {
        let set = feedback_audit_metadata("up", false);
        assert_eq!(set["rating"], "up");
        assert_eq!(set["revoked"], false);
        let revoked = feedback_audit_metadata("down", true);
        assert_eq!(revoked["rating"], "down");
        assert_eq!(
            revoked["revoked"], true,
            "toggle 撤销 MUST 在审计元数据中可见"
        );
    }
}
