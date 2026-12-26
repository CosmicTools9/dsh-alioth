//! 通知路由运行时（change add-notification-channel-abstraction）。
//!
//! 职责（design D2/D3）：事件类别 → 渠道集常量表；SSO 偏好**收窄**（显式关闭不投、
//! 未表态 = 启用）；免打扰时段降级站内信；站内信兜底先行（await），邮件/IM fire-and-forget
//! （tokio::spawn），逐渠道落投递日志。
//!
//! 首批接入方式（零改发送方）：[`RoutedMessaging`] 包装既有 `MessagingService` 注入点
//! ——SLA 升级 / CC 抄送 / 日程提醒 / 任务到期等站内信发送方全部经此获得邮件旁路。
//! 路由粒度首批按 trait 方法二分：`send_direct` / `send_system_notification` → 类别
//! `approval`（站内信 + 邮件，D2 首表）；其余（群聊/广播/告警/设备指令）→ `im`
//! （仅站内信）。偏好仍按用户粒度收窄。

use std::sync::Arc;

use sqlx::PgPool;

use common::messaging::MessagingService;

use crate::notification::channels::{
    log_delivery, ChannelReceipt, EmailChannel, ImWebhookChannel, NotificationChannel,
    UserNotifyPrefs,
};

/// 事件类别 → 渠道集常量表（D2；站内信恒为兜底首个）。
/// expand-notification-routing：schedule/task/announcement 补邮件旁路（用户偏好可收窄）。
fn channels_for(category: &str) -> &'static [&'static str] {
    match category {
        "approval" | "schedule" | "task" | "announcement" => &["in-app", "email"],
        // im 首批 = 站内信（IM webhook 渠道注册后按需扩表）
        _ => &["in-app"],
    }
}

/// 通知路由器（装配期构建；Clone 供多注入点共享）。
///
/// **只路由旁路渠道**（email/IM）——站内信投递保持既有 `MessagingService` 注入点
/// 单源（包装层不复制站内信，防双重投递）；站内信投递结果由包装层补 [`log_delivery`]。
/// 免打扰时段/偏好关闭 → 旁路渠道零调用（站内信不受偏好拦截，D3）。
#[derive(Clone)]
pub struct NotificationRouter {
    pub pool: PgPool,
    pub email: Option<Arc<EmailChannel>>,
    pub im_channels: Arc<Vec<ImWebhookChannel>>,
}

impl NotificationRouter {
    /// 旁路路由：类别渠道表 − 站内信，偏好收窄 + 免打扰降级，fire-and-forget + 留痕。
    pub async fn route_bypass(&self, category: &str, user: i64, subject: &str, body: &str) {
        let prefs = UserNotifyPrefs::load(&self.pool, user).await;
        if prefs.in_quiet_hours(chrono::Utc::now()) {
            return; // 免打扰：仅站内信（内层已投），旁路零调用
        }
        let category = category.to_string();
        let body = body.to_string();
        let plan: Vec<&'static str> = channels_for(&category)
            .iter()
            .copied()
            .filter(|ch| *ch != "in-app")
            .filter(|ch| prefs.allows(ch))
            .collect();

        for ch in plan {
            let pool = self.pool.clone();
            let subject = subject.to_string();
            let category = category.clone();
            let body = body.to_string();
            let email = self.email.clone();
            let im = self.im_channels.clone();
            tokio::spawn(async move {
                let receipt = match ch {
                    "email" => match email.as_ref() {
                        Some(e) => deliver(e.as_ref(), user, &subject, &body).await,
                        None => ChannelReceipt {
                            channel: "email",
                            ok: false,
                            detail: "email channel not configured".into(),
                        },
                    },
                    other => match im.iter().find(|c| c.name() == other) {
                        Some(c) => deliver(c, user, &subject, &body).await,
                        None => ChannelReceipt {
                            channel: "im",
                            ok: false,
                            detail: "im channel not registered".into(),
                        },
                    },
                };
                log_delivery(
                    &pool,
                    user,
                    receipt.channel,
                    &category,
                    &subject,
                    receipt.ok,
                    &receipt.detail,
                )
                .await;
            });
        }
    }

    /// 站内信投递结果补留痕（投递本体 = 内层 MessagingService 单源）。
    pub async fn log_in_app(
        &self,
        user: i64,
        category: &str,
        subject: &str,
        ok: bool,
        detail: &str,
    ) {
        log_delivery(&self.pool, user, "in-app", category, subject, ok, detail).await;
    }
}

async fn deliver<C: NotificationChannel + ?Sized>(
    ch: &C,
    user: i64,
    subject: &str,
    body: &str,
) -> ChannelReceipt {
    let name = ch.name();
    match ch.deliver(user, subject, body).await {
        Ok(()) => ChannelReceipt {
            channel: name,
            ok: true,
            detail: String::new(),
        },
        Err(e) => ChannelReceipt {
            channel: name,
            ok: false,
            detail: e,
        },
    }
}

/// `MessagingService` 路由包装（零改发送方的首批接入）：站内信方法直通内层，
/// 同时按类别触发邮件/IM 旁路（fire-and-forget，不改变内层错误语义）。
pub struct RoutedMessaging {
    pub inner: Arc<dyn MessagingService>,
    pub router: NotificationRouter,
}

#[async_trait::async_trait]
impl MessagingService for RoutedMessaging {
    async fn send_direct(
        &self,
        from: u64,
        to: u64,
        content: &str,
    ) -> Result<(), common::error::AliothError> {
        let r = self.inner.send_direct(from, to, content).await;
        self.router
            .log_in_app(
                to as i64,
                "approval",
                "通知",
                r.is_ok(),
                &r.as_ref().err().map(|e| e.to_string()).unwrap_or_default(),
            )
            .await;
        self.router
            .route_bypass("approval", to as i64, "通知", content)
            .await;
        r
    }

    async fn send_group(
        &self,
        from: u64,
        conversation_id: u64,
        content: &str,
    ) -> Result<(), common::error::AliothError> {
        self.inner.send_group(from, conversation_id, content).await
    }

    async fn broadcast(&self, from: u64, content: &str) -> Result<(), common::error::AliothError> {
        self.inner.broadcast(from, content).await
    }

    async fn send_system_notification(
        &self,
        to: u64,
        title: &str,
        content: &str,
    ) -> Result<(), common::error::AliothError> {
        let r = self
            .inner
            .send_system_notification(to, title, content)
            .await;
        self.router
            .log_in_app(
                to as i64,
                "approval",
                title,
                r.is_ok(),
                &r.as_ref().err().map(|e| e.to_string()).unwrap_or_default(),
            )
            .await;
        self.router
            .route_bypass("approval", to as i64, title, content)
            .await;
        r
    }

    async fn send_alert(
        &self,
        level: common::messaging::AlertLevel,
        title: &str,
        content: &str,
    ) -> Result<(), common::error::AliothError> {
        self.inner.send_alert(level, title, content).await
    }

    async fn send_device_command(
        &self,
        device_id: &str,
        command: common::messaging::DeviceCommand,
    ) -> Result<(), common::error::AliothError> {
        self.inner.send_device_command(device_id, command).await
    }

    async fn broadcast_device_command(
        &self,
        command: common::messaging::DeviceCommand,
    ) -> Result<(), common::error::AliothError> {
        self.inner.broadcast_device_command(command).await
    }

    async fn send_raw(
        &self,
        topic: &str,
        payload: Vec<u8>,
        qos: u8,
    ) -> Result<common::messaging::MessageDeliveryInfo, common::error::AliothError> {
        self.inner.send_raw(topic, payload, qos).await
    }
}
