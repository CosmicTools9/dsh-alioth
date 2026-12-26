//! A2UI `structured.surface` 生成规范（catalog 派生）注入测试。
//!
//! 判据：允许 A2UI 的结构化输出 Agent（form_filling / data_analysis）的 system
//! prompt MUST 携带 catalog 派生的生成规范（catalogId / 组件 / 动作 / 上限 /
//! 禁止导航与业务页面）；非 A2UI Agent（general）MUST NOT 被注入。
//! 服务端 `validate_structured` 仍是最终强制点——本测试只验证 prompt 面。

use ai_agent::agents::data_analysis::DataAnalysisAgent;
use ai_agent::agents::form_filling::FormFillingAgent;
use ai_agent::agents::general::GeneralAssistantAgent;
use ai_agent::Agent;
use serde_json::Value;

const CATALOG_ID: &str = "https://alioth.studio/a2ui/catalogs/v1/catalog.json";

fn catalog_json() -> Value {
    let path = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../../Framework/frontend/components/src/components/ai/a2ui/alioth-catalog.v1.json"
    );
    let raw = std::fs::read_to_string(path).unwrap_or_else(|error| panic!("read {path}: {error}"));
    serde_json::from_str(&raw).expect("catalog JSON")
}

fn structured_agent_prompts() -> Vec<(&'static str, String)> {
    vec![
        (
            "form_filling",
            FormFillingAgent::new().config().system_prompt.clone(),
        ),
        (
            "data_analysis",
            DataAnalysisAgent::new().config().system_prompt.clone(),
        ),
    ]
}

#[test]
fn structured_agents_embed_catalog_surface_instruction() {
    let catalog = catalog_json();
    let components = catalog["components"]
        .as_object()
        .expect("components object");
    let actions = catalog["actions"].as_object().expect("actions object");
    let limits = catalog["limits"].as_object().expect("limits object");

    for (code, prompt) in structured_agent_prompts() {
        assert!(
            prompt.contains(CATALOG_ID),
            "{code} prompt MUST contain catalogId"
        );
        assert!(
            prompt.contains("structured.surface"),
            "{code} prompt MUST describe structured.surface"
        );
        // 组件/属性清单来自 catalog（不允许 prompt 侧维护第二份）。
        for name in components.keys() {
            assert!(
                prompt.contains(name.as_str()),
                "{code} prompt missing component {name}"
            );
        }
        for prop in components["TextField"]["props"].as_array().expect("props") {
            assert!(
                prompt.contains(prop.as_str().expect("prop string")),
                "{code} prompt missing TextField prop {prop}"
            );
        }
        for action in actions.keys() {
            assert!(
                prompt.contains(action.as_str()),
                "{code} prompt missing action {action}"
            );
        }
        // 上限与 catalog 一致。
        for key in ["components", "fields"] {
            let value = limits[key].as_u64().expect("limit number").to_string();
            assert!(
                prompt.contains(&format!("{key} ≤ {value}")),
                "{code} prompt missing limit {key}={value}"
            );
        }
        // 动作上下文上限（中文标签，值来自 catalog）。
        let action_string = limits["actionString"].as_u64().expect("limit number");
        let action_params = limits["actionParamsBytes"].as_u64().expect("limit number");
        let data_bytes = limits["dataBytes"].as_u64().expect("limit number");
        let data_depth = limits["dataDepth"].as_u64().expect("limit number");
        assert!(
            prompt.contains(&format!("≤ {action_string} 字符")),
            "{code} prompt missing actionString={action_string}"
        );
        assert!(
            prompt.contains(&format!("≤ {action_params} 字节")),
            "{code} prompt missing actionParamsBytes={action_params}"
        );
        assert!(
            prompt.contains(&format!("数据模型 ≤ {data_bytes} 字节")),
            "{code} prompt missing dataBytes={data_bytes}"
        );
        assert!(
            prompt.contains(&format!("深度 ≤ {data_depth}")),
            "{code} prompt missing dataDepth={data_depth}"
        );
        // 明确禁止业务页面 / 导航 / 白名单外消息。
        assert!(
            prompt.contains("MUST NOT 生成业务页面"),
            "{code} prompt MUST forbid business pages"
        );
        assert!(
            prompt.contains("MUST NOT 输出 sendDataModel"),
            "{code} prompt MUST forbid non-allowlisted messages"
        );
        // 不得给出导航/业务页面的**可执行**指令（general 的 actions 示例形态）。
        assert!(
            !prompt.contains("\"op\": \"navigate\""),
            "{code} must not instruct navigate"
        );
        assert!(
            !prompt.contains("\"kind\": \"page_action\""),
            "{code} must not instruct page_action"
        );
    }
}

#[test]
fn non_a2ui_agent_does_not_embed_surface_instruction() {
    let prompt = GeneralAssistantAgent::new().config().system_prompt.clone();
    assert!(!prompt.contains(CATALOG_ID));
    assert!(!prompt.contains("structured.surface"));
}
