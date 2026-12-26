//! 外源 URL 的**对话内一次性确认**（change `add-sandboxed-external-source-execution` D10）
//!
//! - 授权由服务端签发（本模块），绑定 `user_id` + `session_id` + `kind` + `target` + TTL；
//! - **一次性**：消费即失效；LLM 工具参数里的 `confirmed:true` 永不采信（唯一入口 = HTTP 确认）；
//! - 零 DDL：进程内注册表（Gateway 单实例语义；多实例部署需外部化，另立 change）。
//!
//! SSRF：`api_url` 默认拒绝环回/私网/链路本地/云元数据目标；`db_url` 目标由用户显式确认，
//! 允许私网（本地/内网数据库场景）。两类都拒绝带凭据的 URL（`user:pass@`）。

use std::collections::HashMap;
use std::sync::{LazyLock, Mutex};
use std::time::{Duration, Instant};

use serde::Serialize;

pub const GRANT_TTL: Duration = Duration::from_secs(5 * 60);
const MAX_TTL: Duration = Duration::from_secs(15 * 60);

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Grant {
    pub id: String,
    pub user_id: i64,
    pub session_id: i64,
    pub kind: String,
    pub target: String,
    pub expires_at: Instant,
    pub used: bool,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct GrantView {
    pub grant_id: String,
    pub kind: String,
    pub target: String,
    pub expires_in_secs: u64,
}

static STORE: LazyLock<Mutex<HashMap<String, Grant>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

fn store() -> &'static Mutex<HashMap<String, Grant>> {
    &STORE
}

fn is_private_host(host: &str) -> bool {
    let h = host.trim_matches(['[', ']']).to_ascii_lowercase();
    if h == "localhost" || h == "::1" {
        return true;
    }
    let parts: Vec<u8> = h.split('.').filter_map(|p| p.parse::<u8>().ok()).collect();
    if parts.len() == 4 {
        return parts[0] == 127
            || parts[0] == 10
            || (parts[0] == 169 && parts[1] == 254)
            || (parts[0] == 172 && (16..=31).contains(&parts[1]))
            || (parts[0] == 192 && parts[1] == 168);
    }
    false
}

fn allow_private() -> bool {
    matches!(
        std::env::var("EXTERNAL_SOURCE_ALLOW_PRIVATE").as_deref(),
        Ok("1") | Ok("true")
    )
}

/// 目标规范化与安全校验：返回规范化 target 或错误原因。
pub fn normalize_target(kind: &str, raw: &str) -> Result<String, String> {
    let target = raw.trim();
    if target.is_empty() {
        return Err("target 不能为空".into());
    }
    match kind {
        "api_url" => {
            let url = reqwest::Url::parse(target).map_err(|e| format!("URL 非法：{e}"))?;
            if url.scheme() != "http" && url.scheme() != "https" {
                return Err("仅支持 http/https".into());
            }
            if !url.username().is_empty() || url.password().is_some() {
                return Err("URL MUST NOT 内嵌凭据".into());
            }
            let host = url.host_str().ok_or("URL 缺 host")?;
            if is_private_host(host) && !allow_private() {
                return Err(format!(
                    "拒绝私网/环回目标 {host}（如确需访问，显式设置 EXTERNAL_SOURCE_ALLOW_PRIVATE=1 并经人工确认）"
                ));
            }
            let mut normalized = url.clone();
            normalized.set_path("");
            normalized.set_query(None);
            normalized.set_fragment(None);
            Ok(normalized.as_str().trim_end_matches('/').to_string())
        }
        "db_url" => {
            if target.contains('@') && target.contains("://") {
                return Err("DSN MUST NOT 内嵌凭据（只允许 host:port 目标）".into());
            }
            Ok(target.to_string())
        }
        other => Err(format!("未知外源类型：{other}")),
    }
}

/// 签发一次性授权（TTL 缺省 5 分钟，上限 15 分钟）。
pub fn issue(
    user_id: i64,
    session_id: i64,
    kind: &str,
    raw_target: &str,
) -> Result<GrantView, String> {
    let target = normalize_target(kind, raw_target)?;
    let id = uuid::Uuid::new_v4().to_string();
    let now = Instant::now();
    let mut map = store().lock().map_err(|_| "授权表锁失败".to_string())?;
    map.retain(|_, g| g.expires_at > now && !g.used);
    map.insert(
        id.clone(),
        Grant {
            id: id.clone(),
            user_id,
            session_id,
            kind: kind.to_string(),
            target: target.clone(),
            expires_at: now + GRANT_TTL.min(MAX_TTL),
            used: false,
        },
    );
    Ok(GrantView {
        grant_id: id,
        kind: kind.to_string(),
        target,
        expires_in_secs: GRANT_TTL.min(MAX_TTL).as_secs(),
    })
}

/// 消费授权（一次性）：`Ok(true)` = 命中且已标记使用；`Ok(false)` = 无有效授权。
pub fn consume_for(
    user_id: i64,
    session_id: i64,
    kind: &str,
    raw_target: &str,
) -> Result<Option<String>, String> {
    let target = normalize_target(kind, raw_target)?;
    let now = Instant::now();
    let mut map = store().lock().map_err(|_| "授权表锁失败".to_string())?;
    let found = map
        .iter_mut()
        .find(|(_, g)| {
            !g.used
                && g.user_id == user_id
                && g.session_id == session_id
                && g.kind == kind
                && g.target == target
                && g.expires_at > now
        })
        .map(|(id, g)| {
            g.used = true;
            id.clone()
        });
    Ok(found)
}

pub fn consume(
    user_id: i64,
    session_id: i64,
    kind: &str,
    raw_target: &str,
) -> Result<bool, String> {
    Ok(consume_for(user_id, session_id, kind, raw_target)?.is_some())
}

/// 清理过期/已用授权（启动与定时调用；返回清理条数）。
pub fn sweep() -> usize {
    let now = Instant::now();
    let Ok(mut map) = store().lock() else {
        return 0;
    };
    let before = map.len();
    map.retain(|_, g| g.expires_at > now && !g.used);
    before - map.len()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn api_url_private_targets_are_rejected_by_default() {
        assert!(normalize_target("api_url", "http://127.0.0.1/x").is_err());
        assert!(normalize_target("api_url", "http://10.0.0.5/x").is_err());
        assert!(normalize_target("api_url", "http://169.254.169.254/latest").is_err());
        assert!(normalize_target("api_url", "https://example.com/a?b=1").is_ok());
    }

    #[test]
    fn credentials_in_target_are_rejected() {
        assert!(normalize_target("api_url", "https://u:p@example.com/").is_err());
        assert!(normalize_target("db_url", "postgres://u:p@db.example.com:5432/x").is_err());
        assert!(normalize_target("db_url", "db.example.com:5432").is_ok());
    }

    #[test]
    fn grant_is_single_use_and_scoped() {
        let v = issue(7, 42, "api_url", "https://example.com/x").expect("issue");
        assert!(!consume(8, 42, "api_url", "https://example.com/x").unwrap());
        assert!(consume(7, 42, "api_url", "https://example.com/x").unwrap());
        assert!(!consume(7, 42, "api_url", "https://example.com/x").unwrap());
        assert!(v.grant_id.len() > 20);
    }
}
