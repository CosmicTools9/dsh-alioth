//! 站内信公共类型

use serde::{Deserialize, Serialize};

/// 站内信操作响应
#[derive(Serialize)]
pub struct InboxActionResponse {
    pub success: bool,
    pub message: String,
}

impl InboxActionResponse {
    pub fn ok(msg: impl Into<String>) -> Self {
        Self {
            success: true,
            message: msg.into(),
        }
    }
    pub fn fail(msg: impl Into<String>) -> Self {
        Self {
            success: false,
            message: msg.into(),
        }
    }
}

/// 发件箱消息（「我发出的消息」读面）
///
/// 身份判据 = 消息 `fk_sender-addr`（联系方式 id）= 当前账号首选联系方式；
/// id MUST 以字符串承载（`ID_JSON_PRECISION`）。
#[derive(Debug, serde::Serialize, sqlx::FromRow)]
pub struct OutboxMessage {
    /// 消息 id（ZUID，JSON 字符串）
    #[serde(with = "common::serde_zuid")]
    pub id: i64,
    /// 标题（L1 `notice` → L2 `title`）
    pub title: Option<String>,
    /// 正文
    pub content: Option<String>,
    /// 发送时间
    pub created_at: chrono::DateTime<chrono::Utc>,
}

/// 收件箱消息（「我收到的消息」读面，`GET /global/overview` 的 `messages` 契约）
///
/// 可见性 = 收件人关系行（`zc_id_message_rr_contact-info.ref_right` = 当前账号首选联系方式）
/// ∨ 系统通知受益（`ak_benefit_user` 含登录账号）；`created_by_id` 仅审计，MUST NOT 判收件。
#[derive(Debug, Clone, serde::Serialize, sqlx::FromRow)]
pub struct InboxMessage {
    /// 消息 id（ZUID，JSON 字符串）
    #[serde(with = "common::serde_zuid")]
    pub id: i64,
    /// 发送方显示名（`created_by_id` 指向的登录账号；系统消息回落「系统」）
    pub from_user: String,
    /// 标题（L1 `notice` → L2 `title`）
    pub title: String,
    /// 正文（用户消息落 `content`、系统通知落 `comments`，取非空者）
    pub content: String,
    /// 发送时间（原样透出，前端展示）
    pub time: String,
    /// 未读（收件人关系行反馈未置 `read`）
    pub unread: bool,
    /// 消息叶类型（`zc_id_msgs-*` 派生；父表行 = `system`）
    pub msg_type: String,
}

/// 发件箱响应
#[derive(Debug, serde::Serialize)]
pub struct OutboxResponse {
    pub messages: Vec<OutboxMessage>,
    /// 当前账号首选联系方式 id（ZUID 字符串；None ⇒ 账号未绑定联系方式，列表必空）
    #[serde(with = "common::serde_zuid::opt")]
    pub sender_info_id: Option<i64>,
}

/// 发送站内信请求
#[derive(Debug, Deserialize)]
pub struct SendMessageRequest {
    /// 消息标题
    pub title: String,
    /// 消息内容
    pub content: String,
    /// 收件人**联系方式** id（`zc_id_contact_infos`，与 `fk_sender-addr` / 参与方关系叶同口径）；
    /// 非联系方式 id（如联系人 id）MUST 被服务端拒绝
    #[serde(with = "common::serde_zuid::seq")]
    pub recipient_ids: Vec<i64>,
    /// 回复的消息 ID（回复时传入，继承 thread）
    #[serde(default)]
    #[serde(with = "common::serde_zuid::opt")]
    pub previous_id: Option<i64>,
}

impl SendMessageRequest {
    pub fn validate(&self) -> Result<(), String> {
        if self.title.trim().is_empty() {
            return Err("标题不能为空".into());
        }
        if self.recipient_ids.is_empty() {
            return Err("收件人不能为空".into());
        }
        Ok(())
    }
}
