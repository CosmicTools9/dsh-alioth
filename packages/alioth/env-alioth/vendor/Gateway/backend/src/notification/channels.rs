//! 通知渠道抽象层（change add-notification-channel-abstraction）。
//!
//! 职责切分（design D1）：渠道只管「投递一件事」，无状态可测；路由（类别→渠道集、
//! SSO 偏好收窄、免打扰降级）与投递留痕由 [`router`]（运行时）承担，渠道实现不读偏好。
//! 站内信为兜底渠道永远先行投递；邮件/IM 为异步旁路（fire-and-forget），渠道失败
//! MUST NOT 使业务事务失败——失败落投递日志（[`ensure_log_table`] 工程表）。
//!
//! 站内信 = 既有 `MessagingService` 注入点单源（包装层只加旁路，不复制投递）；
//! 邮件 = `common::email::SmtpEmailService`（`zc_id_prot-email_config` 库表配置 + 缓存 +
//! native-tls 实证栈）；IM webhook = reqwest（feishu/dingtalk 各自消息体封装，凭证经
//! 系统配置面注入）。偏好 = `auth_users.notification_preferences` JSONB（SSO 016 迁移列，
//! Gateway 只读映射，不写偏好）。

use common::email::{EmailService, SmtpEmailService};
use sqlx::PgPool;

// ── 渠道 trait 与实现 ─────────────────────────────────────────────────────────

/// 渠道投递收执（留痕字段源）。
#[derive(Debug, Clone)]
pub struct ChannelReceipt {
    pub channel: &'static str,
    pub ok: bool,
    pub detail: String,
}

/// 通知渠道（无状态投递件）。`user` = 收件人 uid（邮件渠道内部解析
/// `auth_users.email`）。仅仓内泛型消费（永不 dyn 化）——async-trait 开销不必要。
#[allow(async_fn_in_trait)]
pub trait NotificationChannel: Send + Sync {
    fn name(&self) -> &'static str;
    async fn deliver(&self, user: i64, subject: &str, body: &str) -> Result<(), String>;
}

/// 邮件渠道（SMTP 配置 = `zc_id_prot-email_config` 库表单源，带缓存）。
pub struct EmailChannel {
    pub email: SmtpEmailService,
    pub pool: PgPool,
}

impl NotificationChannel for EmailChannel {
    fn name(&self) -> &'static str {
        "email"
    }
    async fn deliver(&self, user: i64, subject: &str, body: &str) -> Result<(), String> {
        // 收敛列面：email 在 auth_user_emails（auth_users.email 已下线，legacy-columns 门禁）
        let email_addr: Option<String> = sqlx::query_scalar(
            "SELECT e.email FROM isahl_auth.auth_user_emails e \
             WHERE e.fk_user = $1 AND e.deleted_at IS NULL \
             ORDER BY e.is_primary DESC, e.id LIMIT 1",
        )
        .bind(user)
        .fetch_optional(&self.pool)
        .await
        .map_err(|e| format!("db: {e}"))?;
        let Some(addr) = email_addr else {
            return Err("no email on file".into());
        };
        self.email
            .send(&addr, subject, body)
            .await
            .map_err(|e| format!("smtp: {e}"))
    }
}

/// IM webhook 渠道（feishu/dingtalk 各自消息体封装；webhook 地址 = 系统配置注入）。
pub struct ImWebhookChannel {
    pub provider: &'static str,
    pub webhook_url: String,
    pub client: reqwest::Client,
}

impl ImWebhookChannel {
    pub fn feishu(webhook_url: String) -> Self {
        Self {
            provider: "feishu",
            webhook_url,
            client: reqwest::Client::new(),
        }
    }
    pub fn dingtalk(webhook_url: String) -> Self {
        Self {
            provider: "dingtalk",
            webhook_url,
            client: reqwest::Client::new(),
        }
    }

    /// 提供商 → 消息体封装（文本型消息；各自平台格式差异内聚在此）。
    fn payload(&self, subject: &str, body: &str) -> serde_json::Value {
        let text = format!("{subject}\n{body}");
        match self.provider {
            "feishu" => serde_json::json!({"msg_type": "text", "content": {"text": text}}),
            // dingtalk 自定义机器人安全设置（关键词/加签/IP 段）由 webhook 地址本身承载
            _ => serde_json::json!({"msgtype": "text", "text": {"content": text}}),
        }
    }
}

impl NotificationChannel for ImWebhookChannel {
    fn name(&self) -> &'static str {
        match self.provider {
            "feishu" => "im-feishu",
            _ => "im-dingtalk",
        }
    }
    async fn deliver(&self, _user: i64, subject: &str, body: &str) -> Result<(), String> {
        let resp = self
            .client
            .post(&self.webhook_url)
            .json(&self.payload(subject, body))
            .timeout(std::time::Duration::from_secs(10))
            .send()
            .await
            .map_err(|e| format!("http: {e}"))?;
        if resp.status().is_success() {
            Ok(())
        } else {
            Err(format!("http status {}", resp.status()))
        }
    }
}

// ── 偏好读取与免打扰（SSO notification_preferences JSONB 只读映射）─────────────

/// 用户通知偏好（SSO 016 迁移列形状；None 字段 = 用户未表态 → 收窄面按启用处理）。
#[derive(Debug, Clone, serde::Deserialize, Default)]
pub struct UserNotifyPrefs {
    pub im_enabled: Option<bool>,
    pub email_enabled: Option<bool>,
    pub quiet_hours_start: Option<String>,
    pub quiet_hours_end: Option<String>,
}

impl UserNotifyPrefs {
    pub async fn load(pool: &PgPool, user: i64) -> Self {
        let raw: Option<serde_json::Value> = sqlx::query_scalar(
            "SELECT NULLIF(notification_preferences, '{}'::jsonb) FROM isahl_auth.auth_users WHERE id = $1",
        )
        .bind(user)
        .fetch_optional(pool)
        .await
        .ok()
        .flatten();
        raw.and_then(|v| serde_json::from_value(v).ok())
            .unwrap_or_default()
    }

    /// 偏好收窄：用户显式关闭（`false`）的渠道不投；未表态 = 启用（D2 收窄不放宽）。
    pub fn allows(&self, channel: &str) -> bool {
        match channel {
            "email" => self.email_enabled != Some(false),
            "in-app" => self.im_enabled != Some(false) || true, // 站内信兜底：偏好不拦（D3）
            _ => true,
        }
    }

    /// 免打扰判定（`HH:MM` 24h 窗，UTC 当下时刻比对；跨午夜窗口 start>end 亦支持）。
    pub fn in_quiet_hours(&self, now: chrono::DateTime<chrono::Utc>) -> bool {
        let (Some(start), Some(end)) = (&self.quiet_hours_start, &self.quiet_hours_end) else {
            return false;
        };
        let (Some(s), Some(e)) = (parse_hhmm(start), parse_hhmm(end)) else {
            return false;
        };
        use chrono::Timelike;
        let t = now.time();
        let now_min = (t.hour() * 60 + t.minute()) as i64;
        if s <= e {
            now_min >= s && now_min < e
        } else {
            now_min >= s || now_min < e
        }
    }
}

fn parse_hhmm(s: &str) -> Option<i64> {
    let (h, m) = s.trim().split_once(':')?;
    Some(h.trim().parse::<i64>().ok()? * 60 + m.trim().parse::<i64>().ok()?)
}

// ── 投递日志（isahl_audit 工程表，ensure 幂等建表——agent 允许面）──────────────

const LOG_TABLE_SQL: &str = r#"
CREATE TABLE IF NOT EXISTS isahl_audit.gateway_notification_deliveries (
    id bigint PRIMARY KEY DEFAULT isahl.gen_next_zuid(),
    created_at timestamptz NOT NULL DEFAULT now(),
    fk_user bigint NOT NULL,
    channel text NOT NULL,
    category text NOT NULL DEFAULT '',
    subject text NOT NULL DEFAULT '',
    ok boolean NOT NULL,
    detail text NOT NULL DEFAULT ''
)"#;

const LOG_INDEX_SQL: &str = r#"
CREATE INDEX IF NOT EXISTS idx_gw_notify_deliveries_user_ts
    ON isahl_audit.gateway_notification_deliveries (fk_user, created_at DESC)"#;

/// ensure 幂等建表（装配期调用；失败 fail-loud 由调用方留 warn 不阻断启动——表缺时
/// 投递仍工作，日志缺失可观测）。
pub async fn ensure_log_table(pool: &PgPool) -> Result<(), sqlx::Error> {
    sqlx::query(LOG_TABLE_SQL).execute(pool).await?;
    sqlx::query(LOG_INDEX_SQL).execute(pool).await?;
    Ok(())
}

/// 投递留痕（fire-and-forget 调用方 await 完成后调用；失败仅 warn——日志缺失不阻断）。
/// INSERT 全静态 + 绑定值位（零拼接，用户/正文文本不经任何字面量通道）。
pub async fn log_delivery(
    pool: &PgPool,
    user: i64,
    channel: &str,
    category: &str,
    subject: &str,
    ok: bool,
    detail: &str,
) {
    const INSERT_SQL: &str = "INSERT INTO isahl_audit.gateway_notification_deliveries \
         (fk_user, channel, category, subject, ok, detail) VALUES ($1,$2,$3,$4,$5,$6)";
    if let Err(e) = sqlx::query(INSERT_SQL)
        .bind(user)
        .bind(channel)
        .bind(category)
        .bind(subject)
        .bind(ok)
        .bind(detail)
        .execute(pool)
        .await
    {
        common::telemetry::warn!("投递日志写入失败: {e}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prefs_narrow_only_explicit_off() {
        // 未表态 = 启用；显式 false 才收窄（D2 收窄不放宽）
        let p = UserNotifyPrefs {
            email_enabled: None,
            ..Default::default()
        };
        assert!(p.allows("email"));
        let p = UserNotifyPrefs {
            email_enabled: Some(false),
            ..Default::default()
        };
        assert!(!p.allows("email"));
        let p = UserNotifyPrefs {
            email_enabled: Some(true),
            ..Default::default()
        };
        assert!(p.allows("email"));
    }

    #[test]
    fn quiet_hours_window_semantics() {
        use chrono::TimeZone;
        let mk = |s: &str, e: &str| UserNotifyPrefs {
            quiet_hours_start: Some(s.into()),
            quiet_hours_end: Some(e.into()),
            ..Default::default()
        };
        let at = |h: u32, m: u32| chrono::Utc.with_ymd_and_hms(2026, 1, 1, h, m, 0).unwrap();
        // 普通窗 22:00-08:00 跨午夜
        let p = mk("22:00", "08:00");
        assert!(p.in_quiet_hours(at(23, 30)));
        assert!(p.in_quiet_hours(at(2, 0)));
        assert!(!p.in_quiet_hours(at(12, 0)));
        // 普通窗 12:00-13:00
        let p = mk("12:00", "13:00");
        assert!(p.in_quiet_hours(at(12, 30)));
        assert!(!p.in_quiet_hours(at(9, 0)));
        // 端点开区间：end 时刻不在窗内
        assert!(!p.in_quiet_hours(at(13, 0)));
        // 缺窗 = 永不在免打扰
        assert!(!UserNotifyPrefs::default().in_quiet_hours(at(12, 0)));
        // 非法窗格式 = 不生效
        assert!(!mk("ab", "cd").in_quiet_hours(at(12, 0)));
    }
}
