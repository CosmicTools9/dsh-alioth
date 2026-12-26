//! AI-Chat 的稳定外部网页工具端口。
//!
//! 端口只定义 AI-Chat 需要的语义（search/fetch + provider-neutral 结果）；实现由组合根注入。
//! provider 线格式、凭据、传输、超时/计量 MUST NOT 进入本端口或 `ToolContext` 的类型面。

use async_trait::async_trait;
use serde::{Deserialize, Serialize};

/// 单条检索结果（与既有 `web_search` JSON 输出字段同构）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WebSearchResult {
    pub title: String,
    pub url: String,
    pub snippet: String,
    pub summary: String,
    pub content: String,
    pub site_name: Option<String>,
    pub date: Option<String>,
    pub authority: Option<i64>,
    pub rerank_score: Option<f64>,
}

/// 抓取结果（Markdown）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WebPage {
    pub title: String,
    pub content: String,
}

/// 网页检索/抓取稳定端口。
///
/// 未注入 ⇒ 调用方 MUST fail-closed（既有 `DEEPSEEK_TOOLS_UNAVAILABLE`）；
/// 实现 MUST NOT 把 provider 客户端类型泄漏到本 trait 的签名。
#[async_trait]
pub trait WebTools: Send + Sync {
    async fn search(
        &self,
        query: &str,
        count: Option<u32>,
        need_content: bool,
    ) -> Result<Vec<WebSearchResult>, String>;

    async fn fetch(&self, url: &str) -> Result<WebPage, String>;
}
