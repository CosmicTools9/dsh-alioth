//! `db_url` 外源查询（Gateway 侧代理）。
//!
//! change `add-sandboxed-external-source-execution` D5/D9：
//! - DSN 唯一来源 = `isahl_auth.outbound_client` 注册行（`base_url` 存 postgres DSN），
//!   经 `outbound_client` 解密链加载（`app_secret_enc` 解密在库内完成，不进沙箱）；
//! - 只读单语句校验由 SES 复核；查询结果由 SES 有界返回；
//! - 作业用一次性 capability token 拉取状态，token 仅在本进程内存中传递。
use serde_json::{json, Value};
use std::time::Duration;

fn base() -> String {
    std::env::var("SANDBOX_URL").unwrap_or_else(|_| "http://127.0.0.1:14748".to_string())
}

fn sandbox_token(req: reqwest::RequestBuilder) -> reqwest::RequestBuilder {
    match std::env::var("SANDBOX_TOKEN") {
        Ok(t) if !t.is_empty() => req.header("x-sandbox-token", t),
        _ => req,
    }
}

/// 校验注册行 `base_url` 是否为受支持的 DSN（不打印 DSN 本身）。
fn dsn_of(cfg: &outbound_client::OutboundClientConfig) -> Result<&str, String> {
    if cfg.mock {
        return Err("出向注册行不可用（mock 无凭据）；拒绝外源查询".into());
    }
    let dsn = cfg.base_url.trim();
    if !(dsn.starts_with("postgresql://") || dsn.starts_with("postgres://")) {
        return Err(format!(
            "出向注册行 base_url 不是 postgres DSN（provider='{}'）",
            cfg.provider_id
        ));
    }
    Ok(dsn)
}

/// 经 outbound_client 注册行执行一条只读查询，返回首个 artifact 文本。
pub async fn run(pool: &sqlx::PgPool, code: &str, query: &str) -> Result<String, String> {
    let code = code.trim();
    if code.is_empty() {
        return Err("code 必填".into());
    }
    if query.trim().is_empty() {
        return Err("query 必填".into());
    }
    let cfg = outbound_client::OutboundClientConfig::load_from_registry(pool, code)
        .await
        .map_err(|e| format!("出向注册行加载失败：{e}"))?;
    let dsn = dsn_of(&cfg)?;

    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(10))
        .build()
        .map_err(|e| format!("SES 客户端构造失败：{e}"))?;
    let submit = json!({
        "spec": {
            "kind": "db_url",
            "source": { "dsn_ref": code, "query": query },
            "grant_id": format!("outbound:{code}"),
            "limits": { "max_chars": 20_000, "max_bytes": 4 * 1024 * 1024 }
        },
        "db_dsn": dsn,
    });
    let resp = sandbox_token(client.post(format!("{}/jobs", base())).json(&submit))
        .send()
        .await
        .map_err(|e| format!("SANDBOX_UNAVAILABLE：{e}"))?;
    if !resp.status().is_success() {
        return Err(format!("SES 受理失败：HTTP {}", resp.status()));
    }
    let created: Value = resp
        .json()
        .await
        .map_err(|e| format!("SES 响应非法：{e}"))?;
    let job_id = created
        .get("job_id")
        .and_then(|v| v.as_str())
        .ok_or_else(|| "SES 响应缺 job_id".to_string())?
        .to_string();
    let capability = created
        .get("capability_token")
        .and_then(|v| v.as_str())
        .unwrap_or_default()
        .to_string();

    let deadline = std::time::Instant::now() + Duration::from_secs(60);
    loop {
        if std::time::Instant::now() > deadline {
            return Err("DB_QUERY_TIMEOUT：60s 内未完成".into());
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
        let mut req = client.get(format!("{}/jobs/{job_id}", base()));
        if !capability.is_empty() {
            req = req.header("x-sandbox-capability", &capability);
        }
        let got = sandbox_token(req)
            .send()
            .await
            .map_err(|e| format!("SANDBOX_UNAVAILABLE：{e}"))?;
        if !got.status().is_success() {
            return Err(format!("SES 状态查询失败：HTTP {}", got.status()));
        }
        let body: Value = got.json().await.map_err(|e| format!("SES 状态非法：{e}"))?;
        match body.get("status").and_then(|v| v.as_str()).unwrap_or("") {
            "queued" | "running" => continue,
            "succeeded" => {
                return body
                    .pointer("/result/artifacts/0/text")
                    .and_then(|v| v.as_str())
                    .map(|s| s.to_string())
                    .ok_or_else(|| "SES 成功但无 artifact 文本".to_string());
            }
            _ => {
                let code = body
                    .pointer("/result/error/code")
                    .and_then(|v| v.as_str())
                    .unwrap_or("DB_QUERY_FAILED");
                let message = body
                    .pointer("/result/error/message")
                    .and_then(|v| v.as_str())
                    .unwrap_or("查询失败");
                return Err(format!("{code}：{message}"));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cfg(provider: &str, base_url: &str, mock: bool) -> outbound_client::OutboundClientConfig {
        outbound_client::OutboundClientConfig {
            provider_id: provider.into(),
            base_url: base_url.into(),
            mock,
            ..Default::default()
        }
    }

    #[test]
    fn non_postgres_dsn_is_rejected_without_echo() {
        let c = cfg("p", "https://example.com", false);
        let err = dsn_of(&c).unwrap_err();
        assert!(err.contains("不是 postgres DSN"));
        assert!(!err.contains("https://example.com"));
    }

    #[test]
    fn mock_registry_is_rejected() {
        let c = cfg("p", "postgresql://u:p@h/db", true);
        assert!(dsn_of(&c).is_err());
    }

    #[test]
    fn postgres_dsn_is_accepted() {
        let c = cfg("p", "postgresql://u:p@h/db", false);
        assert!(dsn_of(&c).is_ok());
    }
}
