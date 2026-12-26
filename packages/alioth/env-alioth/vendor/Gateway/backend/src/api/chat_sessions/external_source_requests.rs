//! 待人工确认的外源访问请求（D7 人在回路）。
//!
//! 工具在**未持有 grant/审批**时拒绝执行，并把请求登记到这里；前端据此渲染
//! 「允许一次 / 拒绝」条。批准动作仍走既有 grant/审批端点（一次性、绑定目标），
//! 本模块只承载展示与去重，不授予任何权限。
use serde::Serialize;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

const TTL: Duration = Duration::from_secs(10 * 60);

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PendingRequest {
    pub kind: String,
    pub target: String,
    pub age_seconds: u64,
}

struct Entry {
    user_id: i64,
    session_id: i64,
    kind: String,
    target: String,
    at: Instant,
}

fn store() -> &'static Mutex<Vec<Entry>> {
    static S: OnceLock<Mutex<Vec<Entry>>> = OnceLock::new();
    S.get_or_init(|| Mutex::new(Vec::new()))
}

/// 登记一条待确认请求（同 user/session/kind/target 去重，刷新时间）。
pub fn record(user_id: i64, session_id: i64, kind: &str, target: &str) {
    let Ok(mut all) = store().lock() else {
        return;
    };
    all.retain(|e| e.at.elapsed() < TTL);
    if let Some(e) = all.iter_mut().find(|e| {
        e.user_id == user_id && e.session_id == session_id && e.kind == kind && e.target == target
    }) {
        e.at = Instant::now();
        return;
    }
    all.push(Entry {
        user_id,
        session_id,
        kind: kind.to_string(),
        target: target.to_string(),
        at: Instant::now(),
    });
}

/// 列出某会话的待确认请求（已过 TTL 的剔除）。
pub fn list(user_id: i64, session_id: i64) -> Vec<PendingRequest> {
    let Ok(mut all) = store().lock() else {
        return Vec::new();
    };
    all.retain(|e| e.at.elapsed() < TTL);
    all.iter()
        .filter(|e| e.user_id == user_id && e.session_id == session_id)
        .map(|e| PendingRequest {
            kind: e.kind.clone(),
            target: e.target.clone(),
            age_seconds: e.at.elapsed().as_secs(),
        })
        .collect()
}

/// 批准/拒绝后清除对应请求（成功与否都清，避免陈旧条滞留）。
pub fn clear(user_id: i64, session_id: i64, kind: &str, target: &str) {
    let Ok(mut all) = store().lock() else {
        return;
    };
    all.retain(|e| {
        !(e.user_id == user_id
            && e.session_id == session_id
            && e.kind == kind
            && e.target == target)
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn record_list_and_clear_are_scoped() {
        record(7, 70, "api_url", "http://example.com/a");
        record(7, 70, "api_url", "http://example.com/a");
        record(8, 70, "api_url", "http://example.com/b");
        let mine = list(7, 70);
        assert_eq!(mine.len(), 1);
        assert_eq!(mine[0].kind, "api_url");
        assert!(list(7, 71).is_empty());
        clear(7, 70, "api_url", "http://example.com/a");
        assert!(list(7, 70).is_empty());
        assert_eq!(list(8, 70).len(), 1);
        clear(8, 70, "api_url", "http://example.com/b");
    }
}
