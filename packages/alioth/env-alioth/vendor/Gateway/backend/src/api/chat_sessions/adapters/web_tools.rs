//! AI-Chat `WebTools` 端口的组合根实现。
//!
//! 端口定义在 `ai-agent`（稳定、provider-neutral）；本模块是 Gateway 组合根对
//! `llm::DeepSeekTools` 的薄包装。provider 线格式/凭据/传输仍留在 `llm`（共享 Framework
//! 传输），`ai-agent` 不持有 provider 客户端类型。

use std::sync::{Arc, OnceLock};

pub use ai_agent::tools::{WebPage, WebSearchResult, WebTools};
use async_trait::async_trait;

/// 组合根注入的 `WebTools` 工厂；参数 = 按 `web-tools` 能力解析出的 LLM 服务。
pub type WebToolsFactory =
    Arc<dyn Fn(Option<&llm::LlmService>) -> Option<Arc<dyn WebTools>> + Send + Sync>;

static WEB_TOOLS_FACTORY: OnceLock<WebToolsFactory> = OnceLock::new();

/// 安装进程级工厂（组合根启动期调用一次）。重复安装返回错误（fail-loud）。
pub fn install_factory(factory: WebToolsFactory) -> Result<(), String> {
    WEB_TOOLS_FACTORY
        .set(factory)
        .map_err(|_| "WebTools factory already installed".to_string())
}

/// `llm::DeepSeekTools` → AI-Chat `WebTools` 的薄包装。
pub struct LlmWebTools {
    tools: llm::DeepSeekTools,
}

impl LlmWebTools {
    pub fn new(tools: llm::DeepSeekTools) -> Self {
        Self { tools }
    }
}

#[async_trait]
impl WebTools for LlmWebTools {
    async fn search(
        &self,
        query: &str,
        count: Option<u32>,
        need_content: bool,
    ) -> Result<Vec<WebSearchResult>, String> {
        let rows = self
            .tools
            .search(query, count, need_content)
            .await
            .map_err(|error| error.to_string())?;
        Ok(rows
            .into_iter()
            .map(|row| WebSearchResult {
                title: row.title,
                url: row.url,
                snippet: row.snippet,
                summary: row.summary,
                content: row.content,
                site_name: row.site_name,
                date: row.date,
                authority: row.authority,
                rerank_score: row.rerank_score,
            })
            .collect())
    }

    async fn fetch(&self, url: &str) -> Result<WebPage, String> {
        let page = self
            .tools
            .fetch(url)
            .await
            .map_err(|error| error.to_string())?;
        Ok(WebPage {
            title: page.title,
            content: page.content,
        })
    }
}

/// 从按 `web-tools` 能力解析出的服务构造端口；优先组合根注入的工厂，缺省回落
/// `llm::DeepSeekTools` 薄包装。无 provider/未配置 ⇒ `None`（fail-closed）。
pub fn from_service(service: Option<&llm::LlmService>) -> Option<Arc<dyn WebTools>> {
    resolve_with(WEB_TOOLS_FACTORY.get(), service)
}

pub(crate) fn resolve_with(
    factory: Option<&WebToolsFactory>,
    service: Option<&llm::LlmService>,
) -> Option<Arc<dyn WebTools>> {
    if let Some(factory) = factory {
        return factory(service);
    }
    let tools = service?.deepseek_tools().ok()?;
    Some(Arc::new(LlmWebTools::new(tools)) as Arc<dyn WebTools>)
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Fake;
    #[async_trait]
    impl WebTools for Fake {
        async fn search(
            &self,
            _query: &str,
            _count: Option<u32>,
            _need_content: bool,
        ) -> Result<Vec<WebSearchResult>, String> {
            Ok(vec![])
        }

        async fn fetch(&self, _url: &str) -> Result<WebPage, String> {
            Ok(WebPage {
                title: String::new(),
                content: String::new(),
            })
        }
    }

    #[test]
    fn injected_factory_takes_precedence_over_llm_fallback() {
        let factory: WebToolsFactory =
            Arc::new(|_service| Some(Arc::new(Fake) as Arc<dyn WebTools>));
        assert!(resolve_with(Some(&factory), None).is_some());
    }

    #[test]
    fn absent_factory_and_service_stays_fail_closed() {
        assert!(resolve_with(None, None).is_none());
    }
}
