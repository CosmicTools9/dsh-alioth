//! 外源能力状态（UI/API 双侧禁用的后端判据）。
//!
//! change `add-sandboxed-external-source-execution` D11：SES 不可用 ⇒ 外源入口禁用；
//! 本模块把 SES `/health` 归一为稳定的能力视图（`available` + `reason`），供前端置灰与
//! API 前置拒绝共用同一判据。
use serde::Serialize;
use std::time::Duration;

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ExternalSourceCapability {
    pub available: bool,
    pub reason: Option<String>,
    pub engine: Option<String>,
}

fn base() -> String {
    std::env::var("SANDBOX_URL").unwrap_or_else(|_| "http://127.0.0.1:14748".to_string())
}

/// 查询 SES 就绪状态；不可达/非 200/`available=false` 一律 fail-closed。
pub async fn probe() -> ExternalSourceCapability {
    let client = match reqwest::Client::builder()
        .timeout(Duration::from_secs(3))
        .build()
    {
        Ok(c) => c,
        Err(e) => {
            return ExternalSourceCapability {
                available: false,
                reason: Some(format!("SES 客户端构造失败：{e}")),
                engine: None,
            }
        }
    };
    let mut req = client.get(format!("{}/health", base()));
    if let Ok(t) = std::env::var("SANDBOX_TOKEN") {
        if !t.is_empty() {
            req = req.header("x-sandbox-token", t);
        }
    }
    match req.send().await {
        Ok(resp) if resp.status().is_success() => {
            let body: serde_json::Value = resp.json().await.unwrap_or_default();
            let available = body
                .get("available")
                .and_then(|v| v.as_bool())
                .unwrap_or(false);
            ExternalSourceCapability {
                available,
                reason: body
                    .get("reason")
                    .and_then(|v| v.as_str())
                    .map(|s| s.to_string()),
                engine: body
                    .get("engine")
                    .and_then(|v| v.as_str())
                    .map(|s| s.to_string()),
            }
        }
        Ok(resp) => ExternalSourceCapability {
            available: false,
            reason: Some(format!("SES /health 返回 {}", resp.status())),
            engine: None,
        },
        Err(e) => ExternalSourceCapability {
            available: false,
            reason: Some(format!("SANDBOX_UNAVAILABLE：{e}")),
            engine: None,
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn unreachable_ses_is_fail_closed() {
        std::env::set_var("SANDBOX_URL", "http://127.0.0.1:1");
        let cap = probe().await;
        assert!(!cap.available);
        assert!(cap
            .reason
            .unwrap_or_default()
            .contains("SANDBOX_UNAVAILABLE"));
        std::env::remove_var("SANDBOX_URL");
    }
}
