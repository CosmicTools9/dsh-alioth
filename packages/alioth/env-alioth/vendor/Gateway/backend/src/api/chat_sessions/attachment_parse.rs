//! 附件文本抽取（**沙箱执行**；change `add-sandboxed-external-source-execution`）
//!
//! 不变量：Gateway 进程 MUST NOT 解压/解码/解析外部字节。本模块只做：
//!   ① 体积上限预检（超过 `ATTACHMENT_MAX_BYTES` 直接拒绝，不投递）；
//!   ② 以 `kind:attachment` 作业投递 SES（`SANDBOX_URL`，缺省 `http://127.0.0.1:14748`）；
//!   ③ 取回有界 artifacts 文本（字符上限由 SES 执行器保证）。
//!
//! 失败语义：SES 不可达/拒绝/超时 ⇒ `Failed`（调用方标注「附件未解析」并继续该轮；
//! MUST NOT 回落到进程内解析）。

use base64::Engine as _;
use serde_json::{json, Value};
use std::time::Duration;

/// 单附件字节上限（与既有口径一致；超限不投递）。
pub const ATTACHMENT_MAX_BYTES: usize = 4 * 1024 * 1024;
/// 单附件抽取字符上限（SES 执行器同口径）。
pub const ATTACHMENT_MAX_CHARS: usize = 4000;
/// 单作业墙钟（SES 侧 timeout_ms 与此对齐）。
pub const ATTACHMENT_PARSE_TIMEOUT: Duration = Duration::from_secs(15);
/// 轮询上限（作业墙钟 + 投递/启动抖动）。
const POLL_SLACK: Duration = Duration::from_secs(10);
const POLL_INTERVAL: Duration = Duration::from_millis(100);

/// 抽取失败原因（`Display` 直接落附件记录的 `reason`）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ParseError {
    /// 超出字节上限（未解析）。
    TooLarge,
    /// 解析失败（含损坏文件、沙箱不可用、超时、类型不受支持）。
    Failed(String),
}

impl std::fmt::Display for ParseError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::TooLarge => write!(f, "超出 {} 字节上限", ATTACHMENT_MAX_BYTES),
            Self::Failed(msg) => write!(f, "解析失败: {msg}"),
        }
    }
}

fn sandbox_base() -> String {
    std::env::var("SANDBOX_URL").unwrap_or_else(|_| "http://127.0.0.1:14748".to_string())
}

fn client() -> reqwest::Client {
    reqwest::Client::builder()
        .timeout(ATTACHMENT_PARSE_TIMEOUT + POLL_SLACK)
        .build()
        .unwrap_or_else(|_| reqwest::Client::new())
}

fn unavailable(detail: impl std::fmt::Display) -> ParseError {
    ParseError::Failed(format!("外源未处理（SANDBOX_UNAVAILABLE）：{detail}"))
}

fn token_header(req: reqwest::RequestBuilder) -> reqwest::RequestBuilder {
    match std::env::var("SANDBOX_TOKEN") {
        Ok(t) if !t.is_empty() => req.header("x-sandbox-token", t),
        _ => req,
    }
}

/// 异步解析入口：投递 SES attachment 作业并等待有界结果。
pub async fn extract_text_async(filename: String, bytes: Vec<u8>) -> Result<String, ParseError> {
    if bytes.len() > ATTACHMENT_MAX_BYTES {
        return Err(ParseError::TooLarge);
    }
    let body = json!({
        "spec": {
            "kind": "attachment",
            "source": { "file_id": filename },
            "limits": {
                "max_bytes": ATTACHMENT_MAX_BYTES,
                "max_chars": ATTACHMENT_MAX_CHARS,
                "timeout_ms": ATTACHMENT_PARSE_TIMEOUT.as_millis() as u64,
            }
        },
        "inputs": [{
            "name": filename,
            "data_base64": base64::engine::general_purpose::STANDARD.encode(&bytes),
        }],
    });

    let c = client();
    let resp = token_header(c.post(format!("{}/jobs", sandbox_base())).json(&body))
        .send()
        .await
        .map_err(|e| unavailable(format!("投递失败：{e}")))?;
    if !resp.status().is_success() {
        let code = resp.status().as_u16();
        let text = resp.text().await.unwrap_or_default();
        return Err(ParseError::Failed(format!(
            "沙箱拒绝作业（HTTP {code}）：{}",
            text.chars().take(300).collect::<String>()
        )));
    }
    let created: Value = resp.json().await.map_err(unavailable)?;
    let job_id = created
        .get("job_id")
        .and_then(|v| v.as_str())
        .ok_or_else(|| unavailable("作业响应缺 job_id"))?
        .to_string();

    let deadline = tokio::time::Instant::now() + ATTACHMENT_PARSE_TIMEOUT + POLL_SLACK;
    loop {
        if tokio::time::Instant::now() > deadline {
            return Err(ParseError::Failed(
                "解析超时（沙箱作业未在预算内完成）".into(),
            ));
        }
        let got = token_header(c.get(format!("{}/jobs/{job_id}", sandbox_base())))
            .send()
            .await
            .map_err(|e| unavailable(format!("查询失败：{e}")))?;
        let body: Value = got.json().await.map_err(unavailable)?;
        let status = body.get("status").and_then(|v| v.as_str()).unwrap_or("");
        match status {
            "queued" | "running" => {
                tokio::time::sleep(POLL_INTERVAL).await;
            }
            "succeeded" => {
                let text = body
                    .get("result")
                    .and_then(|r| r.get("artifacts"))
                    .and_then(|a| a.as_array())
                    .and_then(|a| a.first())
                    .and_then(|x| x.get("text"))
                    .and_then(|t| t.as_str())
                    .unwrap_or("");
                return Ok(text.to_string());
            }
            "failed" | "cancelled" => {
                let code = body
                    .get("result")
                    .and_then(|r| r.get("error"))
                    .and_then(|e| e.get("code"))
                    .and_then(|v| v.as_str())
                    .unwrap_or("SANDBOX_FAILED");
                let msg = body
                    .get("result")
                    .and_then(|r| r.get("error"))
                    .and_then(|e| e.get("message"))
                    .and_then(|v| v.as_str())
                    .unwrap_or("沙箱作业失败");
                if code == "SANDBOX_UNAVAILABLE" {
                    return Err(unavailable(msg));
                }
                return Err(ParseError::Failed(format!("{code}：{msg}")));
            }
            other => {
                return Err(ParseError::Failed(format!("未知作业状态：{other}")));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn oversize_is_rejected_without_submission() {
        let bytes = vec![0u8; ATTACHMENT_MAX_BYTES + 1];
        let err = extract_text_async("a.pdf".into(), bytes).await.unwrap_err();
        assert_eq!(err, ParseError::TooLarge);
    }

    #[tokio::test]
    async fn unreachable_sandbox_is_fail_closed() {
        std::env::set_var("SANDBOX_URL", "http://127.0.0.1:1");
        std::env::remove_var("SANDBOX_TOKEN");
        let err = extract_text_async("a.txt".into(), b"hi".to_vec())
            .await
            .unwrap_err();
        match err {
            ParseError::Failed(m) => assert!(m.contains("SANDBOX_UNAVAILABLE"), "{m}"),
            other => panic!("unexpected: {other:?}"),
        }
        std::env::remove_var("SANDBOX_URL");
    }
}
