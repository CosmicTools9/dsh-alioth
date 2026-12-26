//! `folder` 外源的人在回路审批（change D9 / 用户裁决 2026-11-15）。
//!
//! - 审批由**人**经 HTTP 端点显式发起（LLM 不可自批）；
//! - 绑定 `user_id` + `session_id` + `scope_paths`（绝对路径前缀集）+ TTL；**一次性**消费；
//! - 零 DDL：进程内注册表（Gateway 单实例语义）。
use std::collections::HashMap;
use std::path::Path;
use std::sync::{LazyLock, Mutex};
use std::time::{Duration, Instant};

use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine as _};
use hmac::{Hmac, KeyInit, Mac};
use serde::Serialize;
use sha2::Sha256;

const APPROVAL_TTL: Duration = Duration::from_secs(10 * 60);

#[derive(Debug, Clone)]
struct FolderApproval {
    user_id: i64,
    session_id: i64,
    scope_paths: Vec<String>,
    expires_at: Instant,
    used: bool,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ApprovalView {
    pub approval_id: String,
    pub scope_paths: Vec<String>,
    pub expires_in_secs: u64,
}

static APPROVALS: LazyLock<Mutex<HashMap<String, FolderApproval>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

fn store() -> &'static Mutex<HashMap<String, FolderApproval>> {
    &APPROVALS
}

/// 路径规范与安全校验：绝对路径、无 `..`、非根、非敏感目录。
pub fn normalize_scope(path: &str) -> Result<String, String> {
    let trimmed = path.trim();
    if !trimmed.starts_with('/') {
        return Err(format!("folder 路径必须是绝对路径：{trimmed}"));
    }
    if trimmed.contains("..") {
        return Err("folder 路径 MUST NOT 含 ..".to_string());
    }
    let p = Path::new(trimmed);
    if p == Path::new("/") {
        return Err("拒绝根目录".to_string());
    }
    for forbidden in ["/.git", "/.alioth", "/.ssh", "/var/run/docker.sock"] {
        if trimmed == forbidden || trimmed.starts_with(&format!("{forbidden}/")) {
            return Err(format!("拒绝敏感目录：{forbidden}"));
        }
    }
    Ok(trimmed.trim_end_matches('/').to_string())
}

/// 审批签名密钥（MUST 与 SES 同源）；皆空 ⇒ fail-closed。
fn approval_secret() -> Result<String, String> {
    for key in ["SANDBOX_APPROVAL_SECRET", "SANDBOX_TOKEN"] {
        if let Ok(v) = std::env::var(key) {
            if !v.trim().is_empty() {
                return Ok(v);
            }
        }
    }
    Err("审批密钥未配置（SANDBOX_APPROVAL_SECRET/SANDBOX_TOKEN），拒绝签发".to_string())
}

fn sign_payload(payload: &serde_json::Value, secret: &str) -> Result<String, String> {
    let body = URL_SAFE_NO_PAD
        .encode(serde_json::to_vec(payload).map_err(|e| format!("审批载荷序列化失败：{e}"))?);
    let mut mac = Hmac::<Sha256>::new_from_slice(secret.as_bytes())
        .map_err(|e| format!("审批签名密钥非法：{e}"))?;
    mac.update(body.as_bytes());
    let sig = URL_SAFE_NO_PAD.encode(mac.finalize().into_bytes());
    Ok(format!("{body}.{sig}"))
}

/// 人在回路审批签发（唯一入口 = HTTP；调用方 MUST 已校验会话归属）。
pub fn issue(user_id: i64, session_id: i64, paths: &[String]) -> Result<ApprovalView, String> {
    if paths.is_empty() {
        return Err("paths 不能为空".to_string());
    }
    let mut scope = Vec::new();
    for p in paths {
        scope.push(normalize_scope(p)?);
    }
    scope.sort();
    scope.dedup();
    let secret = approval_secret()?;
    let nonce = uuid::Uuid::new_v4().to_string();
    let exp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_err(|e| format!("系统时钟异常：{e}"))?
        .as_secs()
        + APPROVAL_TTL.as_secs();
    let payload = serde_json::json!({
        "uid": user_id,
        "sid": session_id,
        "paths": scope,
        "exp": exp,
        "nonce": nonce,
    });
    let id = sign_payload(&payload, &secret)?;
    let now = Instant::now();
    let mut map = store().lock().map_err(|_| "审批表锁失败".to_string())?;
    map.retain(|_, a| a.expires_at > now && !a.used);
    map.insert(
        id.clone(),
        FolderApproval {
            user_id,
            session_id,
            scope_paths: scope.clone(),
            expires_at: now + APPROVAL_TTL,
            used: false,
        },
    );
    Ok(ApprovalView {
        approval_id: id,
        scope_paths: scope,
        expires_in_secs: APPROVAL_TTL.as_secs(),
    })
}

/// 一次性消费：目标路径 MUST 落在审批范围内（前缀段匹配）。
pub fn consume(
    approval_id: &str,
    user_id: i64,
    session_id: i64,
    target: &str,
) -> Result<bool, String> {
    let target = normalize_scope(target)?;
    let now = Instant::now();
    let mut map = store().lock().map_err(|_| "审批表锁失败".to_string())?;
    let Some(a) = map.get_mut(approval_id) else {
        return Ok(false);
    };
    if a.used || a.user_id != user_id || a.session_id != session_id || a.expires_at <= now {
        return Ok(false);
    }
    let covered = a
        .scope_paths
        .iter()
        .any(|s| target == *s || target.starts_with(&format!("{s}/")));
    if !covered {
        return Ok(false);
    }
    a.used = true;
    Ok(true)
}

/// 按 (user, session, target) 消费首个覆盖该路径的未用审批；返回 approval_id。
pub fn consume_for_path(
    user_id: i64,
    session_id: i64,
    target: &str,
) -> Result<Option<String>, String> {
    let target = normalize_scope(target)?;
    let now = Instant::now();
    let mut map = store().lock().map_err(|_| "审批表锁失败".to_string())?;
    let mut found: Option<String> = None;
    for (id, a) in map.iter_mut() {
        if a.used || a.user_id != user_id || a.session_id != session_id || a.expires_at <= now {
            continue;
        }
        let covered = a
            .scope_paths
            .iter()
            .any(|s| target == *s || target.starts_with(&format!("{s}/")));
        if covered {
            a.used = true;
            found = Some(id.clone());
            break;
        }
    }
    Ok(found)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn with_secret() {
        std::env::set_var("SANDBOX_APPROVAL_SECRET", "test-secret");
    }

    #[test]
    fn token_fixture_matches_ts_implementation() {
        let payload = serde_json::json!({
            "uid": 1, "sid": 2, "paths": ["/x"], "exp": 1000, "nonce": "n"
        });
        assert_eq!(
            sign_payload(&payload, "s").unwrap(),
            "eyJleHAiOjEwMDAsIm5vbmNlIjoibiIsInBhdGhzIjpbIi94Il0sInNpZCI6MiwidWlkIjoxfQ.YtoRKd4rGw9RAq85hdGnZbRPOsSUea8eri8Z2mbJUlE"
        );
    }

    #[test]
    fn scope_validation_rejects_unsafe_paths() {
        assert!(normalize_scope("relative/x").is_err());
        assert!(normalize_scope("/a/../b").is_err());
        assert!(normalize_scope("/").is_err());
        assert!(normalize_scope("/.git/config").is_err());
        assert_eq!(normalize_scope("/exports/a/").unwrap(), "/exports/a");
    }

    #[test]
    fn approval_is_scoped_and_single_use() {
        with_secret();
        let v = issue(7, 42, &["/exports/a".to_string()]).unwrap();
        assert!(!consume(&v.approval_id, 8, 42, "/exports/a/b").unwrap());
        assert!(!consume(&v.approval_id, 7, 42, "/exports/other").unwrap());
        assert!(consume(&v.approval_id, 7, 42, "/exports/a/b").unwrap());
        assert!(!consume(&v.approval_id, 7, 42, "/exports/a/b").unwrap());
    }

    #[test]
    fn path_consumption_finds_covering_approval_once() {
        with_secret();
        let v = issue(7, 43, &["/exports/a".to_string()]).unwrap();
        assert!(consume_for_path(7, 43, "/exports/other").unwrap().is_none());
        let id = consume_for_path(7, 43, "/exports/a/x").unwrap().unwrap();
        assert_eq!(id, v.approval_id);
        assert!(consume_for_path(7, 43, "/exports/a/x").unwrap().is_none());
    }
}
