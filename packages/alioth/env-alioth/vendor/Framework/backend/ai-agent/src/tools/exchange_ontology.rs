//! exchange_ontology — EmpAgent 的 Framework 交换本体只读查询工具。
//!
//! ns 运行库按设计没有 `isahl_meta`（运行时围栏）；本工具只读 Framework 静态产物，
//! 与 OMP / AppAgent / 模型中心共享同一读取层与关系判定实现。优先读仓库产物，
//! 部署面缺源码树时回退到编译期内嵌产物（`embedded` feature）。

use serde_json::json;

use super::{ToolCall, ToolContext, ToolResult};
use crate::agents::{ExecutionTarget, ToolDefinition};
use exchange_ontology::{query_parameters_schema, CachedOntology};

static CACHE: CachedOntology = CachedOntology::new();

/// 交换本体只读查询工具（EmpAgent 面）。
pub struct ExchangeOntologyTool;

impl ExchangeOntologyTool {
    pub fn definition() -> ToolDefinition {
        ToolDefinition {
                name: "exchange_ontology".to_string(),
                description:
                    "只读查询 Framework 交换本体（不查 isahl_meta）：concepts/concept 查概念、\
                    父链、字段、出入关系；relations 查关系结构约束（card/junction/两端键/data_type）；\
                    semantics 查术语/枚举/字段级隐性业务规则（含术语同义词）；decide 对 source+relation 生成结构谓词与参数化 SQL。\
                    用于回答结构/语义问题或给出可复跑判定前自证，不要猜表猜列。"
                        .to_string(),
                parameters: query_parameters_schema(),
                execution_target: ExecutionTarget::Backend,
            }
    }

    pub async fn execute(call: &ToolCall, _ctx: &ToolContext) -> Result<ToolResult, String> {
        let cache = match CACHE.get_or_embedded() {
            Ok(cache) => cache,
            Err(error) => {
                return Ok(ToolResult {
                    tool_call_id: call.id.clone(),
                    name: call.name.clone(),
                    success: false,
                    output: json!({ "error": error }),
                    error: Some(error),
                })
            }
        };
        match cache.query(&call.arguments) {
            Ok(output) => Ok(ToolResult {
                tool_call_id: call.id.clone(),
                name: call.name.clone(),
                success: true,
                output,
                error: None,
            }),
            Err(error) => Ok(ToolResult {
                tool_call_id: call.id.clone(),
                name: call.name.clone(),
                success: false,
                output: json!({ "error": error }),
                error: Some(error),
            }),
        }
    }
}

#[cfg(test)]
mod tests {
    #[tokio::test]
    async fn implicit_semantics_query_uses_shared_projection() {
        let pool = sqlx::PgPool::connect_lazy("postgres://localhost/none").expect("lazy pool");
        let ctx = ToolContext {
            session_id: 0,
            user_id: None,
            db_pool: pool,
            allowed_schemas: vec![],
            action_handler: None,
            form_contract: None,
            web_tools: None,
        };
        let call = ToolCall {
            id: "t-implicit".to_string(),
            name: "exchange_ontology".to_string(),
            arguments: json!({"action": "semantics", "q": "五要素互化", "limit": 10}),
        };
        let result = ExchangeOntologyTool::execute(&call, &ctx)
            .await
            .expect("execute");
        assert!(result.success, "{:?}", result.error);
        assert_eq!(result.output["total"].as_u64(), Some(2));
        assert!(result.output["provenance"]["model_version"]
            .as_str()
            .is_some_and(|version| !version.is_empty()));
    }

    use super::*;
    use serde_json::json;

    #[test]
    fn definition_uses_shared_schema() {
        let definition = ExchangeOntologyTool::definition();
        assert_eq!(definition.name, "exchange_ontology");
        assert!(definition.parameters["properties"]["action"].is_object());
        assert!(matches!(
            definition.execution_target,
            ExecutionTarget::Backend
        ));
    }

    #[test]
    fn granted_to_ontology_relevant_agents() {
        use crate::agents::data_analysis::DataAnalysisAgent;
        use crate::agents::document_automation::DocumentAutomationAgent;
        use crate::agents::flow_design::FlowDesignAgent;
        use crate::agents::general::GeneralAssistantAgent;
        use crate::agents::simulation::SimulationAgent;
        use crate::agents::Agent;

        fn assert_granted(agent: &dyn Agent) {
            let config = agent.config();
            assert!(
                config
                    .available_tools
                    .iter()
                    .any(|tool| tool.name == "exchange_ontology"),
                "{} 缺少 exchange_ontology 工具",
                config.name
            );
        }

        assert_granted(&GeneralAssistantAgent::new());
        assert_granted(&DataAnalysisAgent::new());
        assert_granted(&DocumentAutomationAgent::new());
        assert_granted(&SimulationAgent::new());
        assert_granted(&FlowDesignAgent::new());
    }

    #[tokio::test]
    async fn execute_returns_provenance() {
        let pool = sqlx::PgPool::connect_lazy("postgres://localhost/none").expect("lazy pool");
        let ctx = ToolContext {
            session_id: 0,
            user_id: None,
            db_pool: pool,
            allowed_schemas: vec![],
            action_handler: None,
            form_contract: None,
            web_tools: None,
        };
        let call = ToolCall {
            id: "t1".to_string(),
            name: "exchange_ontology".to_string(),
            arguments: json!({ "action": "relations", "source": "zc_id_agreement", "limit": 2 }),
        };
        let result = ExchangeOntologyTool::execute(&call, &ctx)
            .await
            .expect("execute");
        assert!(result.success, "{:?}", result.error);
        assert!(result.output["provenance"]["model_version"]
            .as_str()
            .is_some_and(|value| !value.is_empty()));
        assert!(result.output["items"]
            .as_array()
            .is_some_and(|items| items.len() <= 2));
    }
}
