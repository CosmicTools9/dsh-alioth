//! AI-Chat 稳定 `WebTools` 端口契约测试（声明执行面 = 本文件）。

use std::sync::Arc;

use ai_agent::tools::executor::{WebFetchTool, WebSearchTool};
use ai_agent::tools::{ToolCall, ToolContext, WebPage, WebSearchResult, WebTools};
use async_trait::async_trait;
use serde_json::json;

struct FakeWebTools {
    fail: bool,
}

#[async_trait]
impl WebTools for FakeWebTools {
    async fn search(
        &self,
        query: &str,
        _count: Option<u32>,
        _need_content: bool,
    ) -> Result<Vec<WebSearchResult>, String> {
        if self.fail {
            return Err("search upstream failed".to_string());
        }
        Ok(vec![WebSearchResult {
            title: format!("title for {query}"),
            url: "https://example.com".to_string(),
            snippet: "snippet".to_string(),
            summary: "summary".to_string(),
            content: "content".to_string(),
            site_name: Some("example".to_string()),
            date: None,
            authority: Some(80),
            rerank_score: Some(0.9),
        }])
    }

    async fn fetch(&self, url: &str) -> Result<WebPage, String> {
        if self.fail {
            return Err("fetch upstream failed".to_string());
        }
        Ok(WebPage {
            title: "page".to_string(),
            content: format!("markdown for {url}"),
        })
    }
}

fn ctx(web: Option<Arc<dyn WebTools>>) -> ToolContext {
    ToolContext {
        session_id: 1,
        user_id: None,
        db_pool: sqlx::postgres::PgPoolOptions::new()
            .connect_lazy("postgres://localhost/none")
            .expect("lazy pool"),
        allowed_schemas: vec![],
        action_handler: None,
        form_contract: None,
        web_tools: web,
    }
}

fn call(name: &str, args: serde_json::Value) -> ToolCall {
    ToolCall {
        id: "c1".to_string(),
        name: name.to_string(),
        arguments: args,
    }
}

#[tokio::test]
async fn web_search_maps_port_results_to_existing_shape() {
    let tools = Arc::new(FakeWebTools { fail: false }) as Arc<dyn WebTools>;
    let result = WebSearchTool::execute(
        &call("web_search", json!({ "query": "alioth" })),
        &ctx(Some(tools)),
    )
    .await
    .unwrap();
    assert!(result.success);
    assert_eq!(result.output["count"], 1);
    assert_eq!(result.output["results"][0]["url"], "https://example.com");
    assert_eq!(result.output["results"][0]["authority"], 80);
}

#[tokio::test]
async fn web_fetch_maps_port_page_to_existing_shape() {
    let tools = Arc::new(FakeWebTools { fail: false }) as Arc<dyn WebTools>;
    let result = WebFetchTool::execute(
        &call("web_fetch", json!({ "url": "https://example.com/a" })),
        &ctx(Some(tools)),
    )
    .await
    .unwrap();
    assert!(result.success);
    assert_eq!(result.output["url"], "https://example.com/a");
    assert_eq!(result.output["title"], "page");
    assert_eq!(
        result.output["content"],
        "markdown for https://example.com/a"
    );
}

#[tokio::test]
async fn absent_port_stays_fail_closed() {
    let result = WebSearchTool::execute(
        &call("web_search", json!({ "query": "alioth" })),
        &ctx(None),
    )
    .await
    .unwrap();
    assert!(!result.success);
    assert!(result.error.unwrap().contains("DEEPSEEK_TOOLS_UNAVAILABLE"));
}

#[tokio::test]
async fn port_error_is_mapped_without_silent_fallback() {
    let tools = Arc::new(FakeWebTools { fail: true }) as Arc<dyn WebTools>;
    let result = WebSearchTool::execute(
        &call("web_search", json!({ "query": "alioth" })),
        &ctx(Some(tools)),
    )
    .await
    .unwrap();
    assert!(!result.success);
    assert!(result.error.unwrap().contains("search upstream failed"));
}
