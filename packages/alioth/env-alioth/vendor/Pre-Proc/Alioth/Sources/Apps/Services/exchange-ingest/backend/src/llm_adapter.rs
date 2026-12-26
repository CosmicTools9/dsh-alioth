//! llm_adapter.rs — LLM file-adapter 生成（add-foundry-auto-file-import D3）。
//!
//! LLM 装配唯一入口 = `llm::assist::load_llm_service`（DB 优先/env 兜底/
//! 未配置哨兵）；结构化输出走 tool-call + JSON schema（Kimi 无 json_object 支持）。
//! 本模块无状态、不落库：锚点持久化归 exchange-source（设计 D2）。
//!
//! 可测性缝：[`ToolCallClient`] 抽象「单工具调用」——生产实现 = [`LlmService`]（消费
//! 流式 tool-call 槽位），测试实现 = 直返 arguments 的替身（不耦合 provider SSE 格式）。

use llm::{LlmService, ToolDefinition};
use thiserror::Error;

/// 生成错误分类（handler 据此映射 HTTP 契约）。
#[derive(Debug, Error)]
pub enum AdapterGenError {
    /// LLM 未配置（哨兵已剥壳，message 可直接展示）。
    #[error("LLM 未配置：{0}")]
    Unconfigured(String),
    /// 上游 LLM 调用失败。
    #[error("上游 LLM 调用失败：{0}")]
    Llm(String),
    /// 模型输出不符合 adapter schema / 未调用工具。
    #[error("模型输出不符合 adapter schema：{0}")]
    SchemaInvalid(String),
}

pub const ADAPTER_SCHEMA: &str = "file-adapter/v1";
const TOOL_NAME: &str = "emit_file_adapter";

/// 声明式 adapter 的列映射条目。`ops` 与引擎表达式片段一一对应
/// （`trim` / `cast:number` / `cast:date:fmt` / `enum:k=v`），人可读、可手改。
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AdapterColumnDto {
    pub src: String,
    pub tgt: String,
    #[serde(rename = "type", skip_serializing_if = "Option::is_none")]
    pub column_type: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub ops: Vec<String>,
}

/// 清洗指令（`drop_if_empty` 等行级语义的 LLM 投影；执行面 = `rule_script` 脚本的 `drop_if_empty` 契约）。
#[derive(Debug, Clone, Default, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CleaningSpecDto {
    #[serde(default)]
    pub drop_if_empty: Vec<String>,
}

/// 声明式 file-adapter（LLM 产物；经用户确认后才组装为规则集）。
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FileAdapterDto {
    pub format: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sheet: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub header_row: Option<u32>,
    pub columns: Vec<AdapterColumnDto>,
    #[serde(default)]
    pub cleaning: CleaningSpecDto,
    /// 0.0-1.0；模型缺省时按 0.5 处理（评审页低置信高亮阈值 0.8）。
    #[serde(default)]
    pub confidence: f64,
}

/// 工具 JSON schema：把样例列/目标字段约束进生成面（Kimi 走 tools + schema）。
fn adapter_tool_definition(target_fields: &[String]) -> ToolDefinition {
    let mut tgt_desc = "目标字段名（规范化：camelCase 或既有目标字段之一）".to_string();
    if !target_fields.is_empty() {
        tgt_desc.push_str(&format!("；优先从：{}", target_fields.join("、")));
    }
    ToolDefinition {
        name: TOOL_NAME.into(),
        description: "根据源文件样例生成声明式 file-adapter（列映射 + 清洗算子）".into(),
        parameters: serde_json::json!({
            "type": "object",
            "required": ["format", "columns"],
            "properties": {
                "format": {
                    "type": "string",
                    "enum": ["csv", "xlsx", "xls", "ods", "jsonl"],
                },
                "sheet": { "type": "string" },
                "headerRow": { "type": "integer", "minimum": 1 },
                "columns": {
                    "type": "array",
                    "items": {
                        "type": "object",
                        "required": ["src", "tgt"],
                        "properties": {
                            "src": { "type": "string", "description": "源列名（样例表头之一）" },
                            "tgt": { "type": "string", "description": tgt_desc },
                            "type": { "type": "string", "enum": ["string", "number", "date"] },
                            "ops": {
                                "type": "array",
                                "items": { "type": "string" },
                                "description": "清洗算子：trim / cast:number / cast:date:fmt / enum:k=v（按应用顺序）",
                            },
                        },
                    },
                },
                "cleaning": {
                    "type": "object",
                    "properties": {
                        "dropIfEmpty": { "type": "array", "items": { "type": "string" } },
                    },
                },
                "confidence": { "type": "number", "minimum": 0, "maximum": 1 },
            },
        }),
    }
}

/// 「调用指定工具并返回 arguments」的客户端缝。
///
/// 默认 `call_emit_adapter_tool` 走 [`Self::call_tool`]（工具名 = `emit_file_adapter`）；
/// 文档 adapter 生成复用同一缝，工具名 = `emit_document_adapter`。
#[async_trait::async_trait]
pub trait ToolCallClient: Send + Sync {
    async fn call_tool(
        &self,
        system: &str,
        prompt: &str,
        tool: &ToolDefinition,
        tool_name: &str,
    ) -> Result<serde_json::Value, AdapterGenError> {
        let _ = (system, prompt, tool, tool_name);
        Err(AdapterGenError::Llm("该客户端未实现工具调用缝".to_string()))
    }

    async fn call_emit_adapter_tool(
        &self,
        system: &str,
        prompt: &str,
        tool: &ToolDefinition,
    ) -> Result<serde_json::Value, AdapterGenError> {
        self.call_tool(system, prompt, tool, TOOL_NAME).await
    }
}

#[async_trait::async_trait]
impl ToolCallClient for LlmService {
    async fn call_tool(
        &self,
        system: &str,
        prompt: &str,
        tool: &ToolDefinition,
        tool_name: &str,
    ) -> Result<serde_json::Value, AdapterGenError> {
        let (stream, slot) = self.generate_stream_with_tools(
            Some(system),
            prompt,
            std::slice::from_ref(tool),
            Some(0.2),
            Some(4096),
            None,
            None,
            None,
        );
        use futures_util::StreamExt;
        let mut stream = stream;
        while let Some(chunk) = stream.next().await {
            chunk.map_err(|e| AdapterGenError::Llm(e.to_string()))?;
        }
        let outcome = slot
            .lock()
            .map_err(|_| AdapterGenError::Llm("工具槽位 poisoned".into()))?
            .clone()
            .ok_or_else(|| AdapterGenError::Llm("后端未实现工具流式（slot 缺失）".into()))?;
        outcome
            .tool_calls
            .iter()
            .find(|c| c.name == tool_name)
            .map(|c| c.arguments.clone())
            .ok_or_else(|| AdapterGenError::SchemaInvalid(format!("模型未调用 {tool_name}")))
    }
}

/// 生成声明式 adapter：纯 LLM 调用（无文件读、无 DB 写）。
///
/// `sample_rows` 来自 exchange-source 的服务端抽样（锚点/检测响应），LLM 只见样例。
pub async fn generate_file_adapter(
    client: &impl ToolCallClient,
    sample_columns: &[String],
    sample_rows: &[serde_json::Map<String, serde_json::Value>],
    target_fields: &[String],
) -> Result<FileAdapterDto, AdapterGenError> {
    let tool = adapter_tool_definition(target_fields);
    let system = concat!(
        "你是数据导入适配器生成器。根据源文件样例输出列映射与清洗算子。",
        "规则：① src MUST 取自样例列名原文；② 数值/日期列 MUST 标 type 并给 cast 算子；",
        "③ 文本列默认加 trim；④ 枚举值能枚举尽时给 enum 算子；⑤ 无法确定的列不映射（宁缺毋滥）；",
        "⑥ 全部结论写入 emit_file_adapter 工具调用，不得输出正文。",
    )
    .to_string();
    let sample_json = serde_json::Value::Array(
        sample_rows
            .iter()
            .map(|r| serde_json::Value::Object(r.clone()))
            .collect(),
    );
    let targets = if target_fields.is_empty() {
        "（未指定，按规范化命名）".to_string()
    } else {
        target_fields.join("、")
    };
    let prompt = format!(
        "源列：{}\n样例行（JSON）：{}\n目标字段：{}\n请调用 {TOOL_NAME} 输出 adapter。",
        sample_columns.join("、"),
        sample_json,
        targets,
    );

    let arguments = client
        .call_emit_adapter_tool(&system, &prompt, &tool)
        .await?;
    let mut dto: FileAdapterDto = serde_json::from_value(arguments)
        .map_err(|e| AdapterGenError::SchemaInvalid(format!("adapter schema 不符：{e}")))?;
    if dto.columns.is_empty()
        || dto
            .columns
            .iter()
            .any(|c| c.src.trim().is_empty() || c.tgt.trim().is_empty())
    {
        return Err(AdapterGenError::SchemaInvalid(
            "adapter columns 为空或 src/tgt 空白".into(),
        ));
    }
    if dto.confidence == 0.0 {
        dto.confidence = 0.5; // 模型未给置信度 ⇒ 按中性值进评审高亮
    }
    Ok(dto)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// 直返 arguments 的客户端替身（不耦合 provider SSE 格式）。
    struct MockClient {
        arguments: Option<serde_json::Value>,
        fail: bool,
    }

    #[async_trait::async_trait]
    impl ToolCallClient for MockClient {
        async fn call_emit_adapter_tool(
            &self,
            _system: &str,
            _prompt: &str,
            _tool: &ToolDefinition,
        ) -> Result<serde_json::Value, AdapterGenError> {
            if self.fail {
                return Err(AdapterGenError::Llm("mock down".into()));
            }
            self.arguments
                .clone()
                .ok_or_else(|| AdapterGenError::SchemaInvalid("模型未调用工具".into()))
        }
    }

    fn canonical_arguments() -> serde_json::Value {
        json!({
            "format": "csv",
            "columns": [
                { "src": "id", "tgt": "externalId", "type": "number", "ops": ["trim", "cast:number"] },
                { "src": "名称", "tgt": "name", "type": "string", "ops": ["trim"] },
            ],
            "cleaning": { "dropIfEmpty": ["name"] },
            "confidence": 0.9,
        })
    }

    #[tokio::test]
    async fn generates_adapter_from_tool_call_arguments() {
        let client = MockClient {
            arguments: Some(canonical_arguments()),
            fail: false,
        };
        let adapter = generate_file_adapter(
            &client,
            &["id".into(), "名称".into()],
            &[serde_json::Map::new()],
            &["externalId".into()],
        )
        .await
        .unwrap();
        assert_eq!(adapter.format, "csv");
        assert_eq!(adapter.columns.len(), 2);
        assert_eq!(adapter.columns[0].ops, vec!["trim", "cast:number"]);
        assert!((adapter.confidence - 0.9).abs() < f64::EPSILON);
    }

    #[tokio::test]
    async fn missing_tool_call_is_schema_invalid() {
        let client = MockClient {
            arguments: None,
            fail: false,
        };
        let err = generate_file_adapter(&client, &[], &[], &[])
            .await
            .unwrap_err();
        assert!(matches!(err, AdapterGenError::SchemaInvalid(_)));
    }

    #[tokio::test]
    async fn malformed_arguments_are_schema_invalid() {
        let client = MockClient {
            arguments: Some(json!({ "columns": [] })),
            fail: false,
        };
        let err = generate_file_adapter(&client, &["id".into()], &[], &[])
            .await
            .unwrap_err();
        assert!(matches!(err, AdapterGenError::SchemaInvalid(_)));
    }

    #[tokio::test]
    async fn llm_failure_is_llm_error() {
        let client = MockClient {
            arguments: None,
            fail: true,
        };
        let err = generate_file_adapter(&client, &["id".into()], &[], &[])
            .await
            .unwrap_err();
        assert!(matches!(err, AdapterGenError::Llm(_)));
    }

    #[tokio::test]
    async fn zero_confidence_defaults_to_neutral_half() {
        let mut args = canonical_arguments();
        args["confidence"] = json!(0.0);
        let client = MockClient {
            arguments: Some(args),
            fail: false,
        };
        let adapter = generate_file_adapter(&client, &["id".into()], &[], &[])
            .await
            .unwrap();
        assert!((adapter.confidence - 0.5).abs() < f64::EPSILON);
    }

    #[test]
    fn tool_schema_requires_format_and_columns() {
        let def = adapter_tool_definition(&[]);
        assert_eq!(def.name, TOOL_NAME);
        assert_eq!(def.parameters["required"], json!(["format", "columns"]));
    }
}
