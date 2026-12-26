//! document_adapter.rs — LLM 编制的声明式文档 adapter（add-document-adapter-ingest D4）。
//!
//! 分工：
//! - **生成面**只调用 LLM（同一 `ToolCallClient` 缝；工具名 `emit_document_adapter`），
//!   从有界片段文本产出 `document-adapter/v1`，不读写业务表；
//! - **执行面**是确定性的：label / table_column / line_regex 三种 locator 在已抽取片段上
//!   取值，ops 复用 `rule_script` 的算子词表；不在每条记录上调用 LLM。
//!
//! 安全边界：`line_regex` 只作用于**已抽取文本叶**（NO_REGEX_FOR_PARSING），长度 ≤256，
//! 必须含命名组 `value`（或第 1 组），使用 Rust `regex`（线性时间）。

use serde::{Deserialize, Serialize};

use crate::extraction::{FragmentDraft, SourceLocator};
use crate::llm_adapter::{AdapterGenError, ToolCallClient};
use crate::rule_script;

/// 文档 adapter schema 版本。
pub const DOCUMENT_ADAPTER_SCHEMA: &str = "document-adapter/v1";
/// 工具名（生成面唯一工具）。
pub const DOCUMENT_TOOL_NAME: &str = "emit_document_adapter";
/// 单次生成的字段上限。
pub const MAX_DOCUMENT_FIELDS: usize = 50;
/// `line_regex` 模式长度上限。
pub const MAX_LINE_REGEX_CHARS: usize = 256;
/// 字段置信度阈值（与 file adapter 同口径）。
pub const DOCUMENT_CONFIDENCE_THRESHOLD: f64 = 0.8;

/// 字段取值定位器。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum DocumentLocatorDto {
    /// 文本行标签：取标签右侧值；右侧为空时取下一非空行。
    Label { label: String },
    /// 表格行片段：按列名取 `{"col":"value"}` JSON 中的值。
    TableColumn { column: String },
    /// 已抽取文本叶上的正则：必须含命名组 `value`（或第 1 组）。
    LineRegex { pattern: String },
}

/// 单字段声明。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DocumentFieldDto {
    pub tgt: String,
    /// `string` | `number` | `date`（number/date 必须带对应 cast op）。
    #[serde(rename = "type", skip_serializing_if = "Option::is_none")]
    pub field_type: Option<String>,
    pub locator: DocumentLocatorDto,
    #[serde(default)]
    pub ops: Vec<String>,
}

/// 声明式文档 adapter（LLM 产物；人工确认后写入 run meta）。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DocumentAdapterDto {
    pub schema: String,
    pub doc_type: String,
    /// `pdf` | `docx` | `image` | `text`
    pub format: String,
    pub fields: Vec<DocumentFieldDto>,
    #[serde(default)]
    pub confidence: f64,
}

/// 单字段执行结果（带片段下标与定位器，供候选回指）。
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AppliedFieldDto {
    pub tgt: String,
    pub value: String,
    pub fragment_index: usize,
    pub locator: SourceLocator,
    /// 同字段在其他片段的额外命中数（0 = 唯一命中）。
    pub ambiguous: usize,
}

/// adapter 应用回执（幂等重放时 `replayed=true`，候选 id 指向既有行）。
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DocumentAdapterApplyResultDto {
    pub run_id: String,
    pub adapter_hash: String,
    pub applied: Vec<AppliedFieldDto>,
    pub warnings: Vec<String>,
    pub candidate_ids: Vec<String>,
    pub replayed: bool,
}

/// 工具 JSON schema：约束文档族、字段、locator 与 ops。
fn document_tool_definition(
    target_fields: &[String],
    allow_table_columns: bool,
) -> llm::ToolDefinition {
    let mut tgt_desc = "目标字段名（camelCase；优先使用给定目标字段）".to_string();
    if !target_fields.is_empty() {
        tgt_desc.push_str(&format!("；优先从：{}", target_fields.join("、")));
    }
    let mut kinds = vec!["label", "line_regex"];
    if allow_table_columns {
        kinds.push("table_column");
    }
    let mut locator_properties = serde_json::json!({
        "kind": { "type": "string", "enum": kinds },
        "label": { "type": "string", "description": "kind=label：文本行标签" },
        "pattern": { "type": "string", "description": "kind=line_regex：必须含命名组 (?P<value>...)，长度 <=256" }
    });
    if allow_table_columns {
        locator_properties["column"] = serde_json::json!({
            "type": "string",
            "description": "kind=table_column：表格列名"
        });
    }
    llm::ToolDefinition {
        name: DOCUMENT_TOOL_NAME.into(),
        description: "根据文档片段样例生成声明式 document-adapter（字段 + locator + ops）".into(),
        parameters: serde_json::json!({
            "type": "object",
            "required": ["schema", "docType", "format", "fields"],
            "properties": {
                "schema": { "type": "string", "const": DOCUMENT_ADAPTER_SCHEMA },
                "docType": { "type": "string", "description": "文档族（如 bank_receipt/contract/statement/invoice）" },
                "format": { "type": "string", "enum": ["pdf", "docx", "image", "text"] },
                "fields": {
                    "type": "array",
                    "maxItems": MAX_DOCUMENT_FIELDS,
                    "items": {
                        "type": "object",
                        "required": ["tgt", "locator"],
                        "properties": {
                            "tgt": { "type": "string", "description": tgt_desc },
                            "type": { "type": "string", "enum": ["string", "number", "date"] },
                            "locator": {
                                "type": "object",
                                "required": ["kind"],
                                "properties": locator_properties
                            },
                            "ops": {
                                "type": "array",
                                "items": { "type": "string" },
                                "description": "清洗算子：trim / cast:number / cast:date / cast:date:fmt / enum:k=v（按应用顺序）"
                            }
                        }
                    }
                },
                "confidence": { "type": "number", "minimum": 0, "maximum": 1 }
            }
        }),
    }
}

/// 生成声明式文档 adapter：纯 LLM 调用（无文件读、无 DB 写）。
pub async fn generate_document_adapter(
    client: &impl ToolCallClient,
    sample_text: &str,
    target_fields: &[String],
    doc_type_hint: Option<&str>,
    allow_table_columns: bool,
) -> Result<DocumentAdapterDto, AdapterGenError> {
    let tool = document_tool_definition(target_fields, allow_table_columns);
    let locator_rule = if allow_table_columns {
        "③ 表格行用 kind=table_column（column 取列名原文）；"
    } else {
        "③ 该运行无表格片段，MUST NOT 使用 table_column；字段只能用 label 或 line_regex；"
    };
    let system = format!(
        "你是文档数据接入适配器生成器。根据给定材料片段生成声明式 document-adapter。\
         规则：① 只使用片段中明确出现的信息，禁止编造；\
         ② 标签值用 kind=label（label 取标签原文，如「交易日」「小写金额」）；\
         {locator_rule}\
         ④ 结构化标识用 kind=line_regex，pattern 必须含命名组 (?P<value>...) 且 <=256 字符；\
         ⑤ type=number MUST 带 cast:number，type=date MUST 带 cast:date（或 cast:date:fmt）；\
         ⑥ 无法确定的字段不输出；全部结论写入 emit_document_adapter 工具调用，不得输出正文。"
    );
    let targets = if target_fields.is_empty() {
        "（未指定，按规范化命名）".to_string()
    } else {
        target_fields.join("、")
    };
    let hint = doc_type_hint.unwrap_or("（未指定，按内容判断）");
    let prompt = format!(
        "文档类型提示：{hint}\n目标字段：{targets}\n材料片段（有界）：\n{sample_text}\n\
         请调用 {DOCUMENT_TOOL_NAME} 输出 adapter。"
    );

    let arguments = client
        .call_tool(&system, &prompt, &tool, DOCUMENT_TOOL_NAME)
        .await?;
    let mut dto: DocumentAdapterDto = serde_json::from_value(arguments).map_err(|e| {
        AdapterGenError::SchemaInvalid(format!("document adapter schema 不符：{e}"))
    })?;
    if dto.schema.trim().is_empty() {
        dto.schema = DOCUMENT_ADAPTER_SCHEMA.to_string();
    }
    if dto.confidence == 0.0 {
        dto.confidence = 0.5;
    }
    validate_document_adapter(&dto)?;
    Ok(dto)
}

/// 校验 adapter：schema/format/字段唯一性/locator/ops/regex。
pub fn validate_document_adapter(adapter: &DocumentAdapterDto) -> Result<(), AdapterGenError> {
    if adapter.schema != DOCUMENT_ADAPTER_SCHEMA {
        return Err(AdapterGenError::SchemaInvalid(format!(
            "adapter schema MUST 为 {DOCUMENT_ADAPTER_SCHEMA}，实际 {}",
            adapter.schema
        )));
    }
    if adapter.doc_type.trim().is_empty() {
        return Err(AdapterGenError::SchemaInvalid("docType 不能为空".into()));
    }
    if !matches!(adapter.format.as_str(), "pdf" | "docx" | "image" | "text") {
        return Err(AdapterGenError::SchemaInvalid(format!(
            "不支持的 format：{}（pdf/docx/image/text）",
            adapter.format
        )));
    }
    if adapter.fields.is_empty() {
        return Err(AdapterGenError::SchemaInvalid("fields 不能为空".into()));
    }
    if adapter.fields.len() > MAX_DOCUMENT_FIELDS {
        return Err(AdapterGenError::SchemaInvalid(format!(
            "fields 超过上限 {MAX_DOCUMENT_FIELDS}"
        )));
    }
    let mut seen = std::collections::BTreeSet::new();
    for field in &adapter.fields {
        let tgt = field.tgt.trim();
        if tgt.is_empty() || tgt.chars().count() > 64 {
            return Err(AdapterGenError::SchemaInvalid(format!(
                "字段名非法（空或 >64）：{}",
                field.tgt
            )));
        }
        if !seen.insert(tgt.to_string()) {
            return Err(AdapterGenError::SchemaInvalid(format!("字段名重复：{tgt}")));
        }
        if let Some(field_type) = field.field_type.as_deref() {
            if !matches!(field_type, "string" | "number" | "date") {
                return Err(AdapterGenError::SchemaInvalid(format!(
                    "字段 {tgt} 的 type 非法：{field_type}"
                )));
            }
            let has_cast = field.ops.iter().any(|op| match field_type {
                "number" => op.trim() == "cast:number",
                "date" => {
                    let spec = op.trim();
                    spec == "cast:date" || spec.starts_with("cast:date:")
                }
                _ => true,
            });
            if !has_cast {
                return Err(AdapterGenError::SchemaInvalid(format!(
                    "字段 {tgt} type={field_type} 缺对应 cast op"
                )));
            }
        }
        match &field.locator {
            DocumentLocatorDto::Label { label } => {
                if label.trim().is_empty() {
                    return Err(AdapterGenError::SchemaInvalid(format!(
                        "字段 {tgt} 的 label 不能为空"
                    )));
                }
            }
            DocumentLocatorDto::TableColumn { column } => {
                if column.trim().is_empty() {
                    return Err(AdapterGenError::SchemaInvalid(format!(
                        "字段 {tgt} 的 column 不能为空"
                    )));
                }
            }
            DocumentLocatorDto::LineRegex { pattern } => {
                if pattern.chars().count() > MAX_LINE_REGEX_CHARS {
                    return Err(AdapterGenError::SchemaInvalid(format!(
                        "字段 {tgt} 的 pattern 超过 {MAX_LINE_REGEX_CHARS} 字符"
                    )));
                }
                if !pattern.contains("(?P<value>") && !pattern.contains("(?<value>") {
                    return Err(AdapterGenError::SchemaInvalid(format!(
                        "字段 {tgt} 的 pattern MUST 含命名组 value"
                    )));
                }
                regex::Regex::new(pattern).map_err(|e| {
                    AdapterGenError::SchemaInvalid(format!("字段 {tgt} 的 pattern 非法：{e}"))
                })?;
            }
        }
        for op in &field.ops {
            rule_script::column_op_statements(op, 0, "__v").map_err(|e| {
                AdapterGenError::SchemaInvalid(format!("字段 {tgt} 的算子非法：{e}"))
            })?;
        }
    }
    Ok(())
}

/// 在已抽取片段上确定性执行 adapter：每字段取首个命中，记录歧义数。
pub fn apply_document_adapter(
    fragments: &[FragmentDraft],
    adapter: &DocumentAdapterDto,
) -> (Vec<AppliedFieldDto>, Vec<String>) {
    let mut applied = Vec::new();
    let mut warnings = Vec::new();
    for field in &adapter.fields {
        let compiled = match &field.locator {
            DocumentLocatorDto::LineRegex { pattern } => match regex::Regex::new(pattern) {
                Ok(re) => Some(re),
                Err(e) => {
                    warnings.push(format!("字段 {} 的正则不可编译：{e}", field.tgt));
                    continue;
                }
            },
            _ => None,
        };
        let mut first: Option<(usize, String)> = None;
        let mut hits = 0usize;
        for (index, fragment) in fragments.iter().enumerate() {
            let Some(raw) = extract_locator(fragment, &field.locator, compiled.as_ref()) else {
                continue;
            };
            hits += 1;
            if first.is_none() {
                match apply_ops(&raw, &field.ops) {
                    Ok(Some(value)) => first = Some((index, value)),
                    Ok(None) => warnings.push(format!(
                        "字段 {} 在片段 {index} 的算子失败或空值（已跳过该命中）",
                        field.tgt
                    )),
                    Err(e) => warnings.push(format!("字段 {} 算子执行失败：{e}", field.tgt)),
                }
            }
        }
        if let Some((index, value)) = first {
            applied.push(AppliedFieldDto {
                tgt: field.tgt.clone(),
                value,
                fragment_index: index,
                locator: fragments[index].locator.clone(),
                ambiguous: hits.saturating_sub(1),
            });
        }
    }
    (applied, warnings)
}

fn extract_locator(
    fragment: &FragmentDraft,
    locator: &DocumentLocatorDto,
    compiled: Option<&regex::Regex>,
) -> Option<String> {
    match locator {
        DocumentLocatorDto::Label { label } => extract_label(&fragment.text, label),
        DocumentLocatorDto::TableColumn { column } => extract_table_column(fragment, column),
        DocumentLocatorDto::LineRegex { .. } => compiled
            .and_then(|re| re.captures(&fragment.text))
            .and_then(|caps| {
                caps.name("value")
                    .or_else(|| caps.get(1))
                    .map(|m| m.as_str().to_string())
            }),
    }
}

/// 标签取值：同行右侧；右侧为空 ⇒ 下一非空行。首个命中。
fn extract_label(text: &str, label: &str) -> Option<String> {
    let lines: Vec<&str> = text.lines().collect();
    for (index, line) in lines.iter().enumerate() {
        let Some(pos) = line.find(label) else {
            continue;
        };
        let rest = &line[pos + label.len()..];
        let cleaned = rest
            .trim_start_matches(|c: char| {
                c == ':' || c == '：' || c == '=' || c == '-' || c.is_whitespace()
            })
            .trim();
        if !cleaned.is_empty() {
            return Some(cleaned.to_string());
        }
        if let Some(next) = lines
            .get(index + 1)
            .map(|line| line.trim())
            .filter(|line| !line.is_empty())
        {
            return Some(next.to_string());
        }
    }
    None
}

/// 表格列取值：行片段文本是 `{"列名":"值"}` JSON。
fn extract_table_column(fragment: &FragmentDraft, column: &str) -> Option<String> {
    if !matches!(fragment.locator, SourceLocator::Table { .. }) {
        return None;
    }
    let object: serde_json::Map<String, serde_json::Value> =
        serde_json::from_str(&fragment.text).ok()?;
    match object.get(column)? {
        serde_json::Value::String(value) => {
            if value.trim().is_empty() {
                None
            } else {
                Some(value.clone())
            }
        }
        serde_json::Value::Null => None,
        other => Some(other.to_string()),
    }
}

/// 文档单值在规则引擎里的临时目标列（不进入业务 DTO）。
const DOC_VALUE_KEY: &str = "__doc_value";

/// 确定性清洗算子：**唯一求值面 = `rule_script` 的 Rhai 引擎**。
///
/// 构造单列 `FileAdapterDto`（`src="value"` → `tgt=__doc_value`）→ `adapter_to_script`
/// → `apply_rules`，语义与表格路径逐字同源；引擎返回 `()`（跳过）或缺值 ⇒ `None`。
/// MUST NOT 在此另写 cast/enum 解释器（`to_number` 的逗号/货币符号口径由平台钉死）。
pub fn apply_ops(raw: &str, ops: &[String]) -> Result<Option<String>, String> {
    use crate::llm_adapter::{AdapterColumnDto, CleaningSpecDto, FileAdapterDto};

    let adapter = FileAdapterDto {
        format: "csv".into(),
        sheet: None,
        header_row: None,
        columns: vec![AdapterColumnDto {
            src: "value".into(),
            tgt: DOC_VALUE_KEY.into(),
            column_type: None,
            ops: ops.to_vec(),
        }],
        cleaning: CleaningSpecDto::default(),
        confidence: 1.0,
    };
    let script = rule_script::adapter_to_script(&adapter).map_err(|e| e.to_string())?;
    let outcome = rule_script::apply_rules(&serde_json::json!({ "value": raw }), &script)
        .map_err(|e| e.to_string())?;
    match outcome.timeline.get(DOC_VALUE_KEY) {
        Some(serde_json::Value::String(value)) if !value.trim().is_empty() => {
            Ok(Some(value.clone()))
        }
        Some(serde_json::Value::Number(value)) => Ok(Some(value.to_string())),
        Some(serde_json::Value::Bool(value)) => Ok(Some(value.to_string())),
        Some(serde_json::Value::String(_)) | Some(serde_json::Value::Null) | None => Ok(None),
        Some(other) => Ok(Some(other.to_string())),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::extraction::{FragmentDraft, SourceLocator};
    use llm::ToolDefinition;
    use serde_json::json;

    struct MockClient {
        arguments: Option<serde_json::Value>,
    }

    #[async_trait::async_trait]
    impl ToolCallClient for MockClient {
        async fn call_tool(
            &self,
            _system: &str,
            _prompt: &str,
            _tool: &ToolDefinition,
            _tool_name: &str,
        ) -> Result<serde_json::Value, AdapterGenError> {
            self.arguments
                .clone()
                .ok_or_else(|| AdapterGenError::SchemaInvalid("模型未调用工具".into()))
        }
    }

    fn text_fragment(text: &str) -> FragmentDraft {
        FragmentDraft {
            locator: SourceLocator::Text {
                line: 1,
                line_end: 1,
                char_start: 0,
                char_end: text.chars().count(),
            },
            text: text.to_string(),
            truncated: false,
            extractor: "test",
            columns: Vec::new(),
        }
    }

    fn table_fragment(json: &str) -> FragmentDraft {
        FragmentDraft {
            locator: SourceLocator::Table {
                sheet: "Sheet1".into(),
                row: 1,
                columns: vec!["付款人".into(), "金额".into()],
                json_pointer: "/rows/1".into(),
            },
            text: json.to_string(),
            truncated: false,
            extractor: "test",
            columns: vec!["付款人".into(), "金额".into()],
        }
    }

    #[tokio::test]
    async fn generates_valid_document_adapter() {
        let client = MockClient {
            arguments: Some(serde_json::json!({
                "schema": DOCUMENT_ADAPTER_SCHEMA,
                "docType": "bank_receipt",
                "format": "pdf",
                "fields": [
                    {
                        "tgt": "paidAt",
                        "type": "date",
                        "locator": { "kind": "label", "label": "交易日" },
                        "ops": ["cast:date"]
                    },
                    {
                        "tgt": "amount",
                        "type": "number",
                        "locator": { "kind": "label", "label": "小写金额" },
                        "ops": ["trim", "cast:number"]
                    },
                    {
                        "tgt": "payer",
                        "locator": { "kind": "table_column", "column": "付款人" }
                    },
                    {
                        "tgt": "receiptNo",
                        "locator": { "kind": "line_regex", "pattern": "流水号[:：]\\s*(?P<value>[0-9]+)" }
                    }
                ],
                "confidence": 0.88
            })),
        };
        let adapter = generate_document_adapter(
            &client,
            "交易日：2025-07-23",
            &[],
            Some("bank_receipt"),
            true,
        )
        .await
        .unwrap();
        assert_eq!(adapter.schema, DOCUMENT_ADAPTER_SCHEMA);
        assert_eq!(adapter.fields.len(), 4);
        assert_eq!(adapter.confidence, 0.88);
    }

    #[test]
    fn document_tool_schema_excludes_table_columns_without_table_fragments() {
        let without = document_tool_definition(&[], false);
        let locator = &without.parameters["properties"]["fields"]["items"]["properties"]["locator"]
            ["properties"];
        assert_eq!(locator["kind"]["enum"], json!(["label", "line_regex"]));
        assert!(locator.get("column").is_none());

        let with = document_tool_definition(&[], true);
        let locator = &with.parameters["properties"]["fields"]["items"]["properties"]["locator"]
            ["properties"];
        assert_eq!(
            locator["kind"]["enum"],
            json!(["label", "line_regex", "table_column"])
        );
        assert!(locator.get("column").is_some());
    }

    #[test]
    fn rejects_regex_without_named_value_group() {
        let adapter = DocumentAdapterDto {
            schema: DOCUMENT_ADAPTER_SCHEMA.into(),
            doc_type: "x".into(),
            format: "pdf".into(),
            fields: vec![DocumentFieldDto {
                tgt: "a".into(),
                field_type: None,
                locator: DocumentLocatorDto::LineRegex {
                    pattern: "流水号[:：]\\s*([0-9]+)".into(),
                },
                ops: vec![],
            }],
            confidence: 0.8,
        };
        let err = validate_document_adapter(&adapter).unwrap_err();
        assert!(matches!(err, AdapterGenError::SchemaInvalid(_)));
    }

    #[test]
    fn label_and_table_and_regex_extract_first_hit() {
        let fragments = vec![
            text_fragment("交易日：2025-07-23\n小写金额：1979192.85\n流水号：1562025072303352"),
            table_fragment(r#"{"付款人":"易运","金额":"1.00"}"#),
        ];
        let adapter = DocumentAdapterDto {
            schema: DOCUMENT_ADAPTER_SCHEMA.into(),
            doc_type: "bank_receipt".into(),
            format: "pdf".into(),
            fields: vec![
                DocumentFieldDto {
                    tgt: "paidAt".into(),
                    field_type: Some("date".into()),
                    locator: DocumentLocatorDto::Label {
                        label: "交易日".into(),
                    },
                    ops: vec!["cast:date".into()],
                },
                DocumentFieldDto {
                    tgt: "amount".into(),
                    field_type: Some("number".into()),
                    locator: DocumentLocatorDto::Label {
                        label: "小写金额".into(),
                    },
                    ops: vec!["trim".into(), "cast:number".into()],
                },
                DocumentFieldDto {
                    tgt: "payer".into(),
                    field_type: None,
                    locator: DocumentLocatorDto::TableColumn {
                        column: "付款人".into(),
                    },
                    ops: vec![],
                },
                DocumentFieldDto {
                    tgt: "receiptNo".into(),
                    field_type: None,
                    locator: DocumentLocatorDto::LineRegex {
                        pattern: "流水号[:：]\\s*(?P<value>[0-9]+)".into(),
                    },
                    ops: vec![],
                },
            ],
            confidence: 0.9,
        };
        let (applied, warnings) = apply_document_adapter(&fragments, &adapter);
        assert!(warnings.is_empty(), "{warnings:?}");
        let by_tgt = |tgt: &str| applied.iter().find(|f| f.tgt == tgt).unwrap();
        assert_eq!(by_tgt("paidAt").value, "2025-07-23");
        assert_eq!(by_tgt("amount").value, "1979192.85");
        assert_eq!(by_tgt("payer").value, "易运");
        assert_eq!(by_tgt("receiptNo").value, "1562025072303352");
    }

    #[test]
    fn operator_failure_skips_value() {
        assert_eq!(
            apply_ops("not-a-number", &["cast:number".into()]).unwrap(),
            None
        );
        assert_eq!(apply_ops("x", &["enum:a=b".into()]).unwrap(), None);
        assert_eq!(
            apply_ops(" 42 ", &["trim".into(), "cast:number".into()]).unwrap(),
            Some("42".to_string())
        );
    }

    #[test]
    fn date_casts_excel_serial_and_common_formats() {
        assert_eq!(
            apply_ops("45861", &["cast:date".into()]).unwrap(),
            Some("2025-07-23".into())
        );
        assert_eq!(
            apply_ops("2025年7月23日", &["cast:date".into()]).unwrap(),
            Some("2025-07-23".into())
        );
        // `cast:date:<fmt>` 的平台口径 = 日期时间到秒（builtins `to_date_iso_fmt`）。
        assert_eq!(
            apply_ops("23/07/2025", &["cast:date:%d/%m/%Y".into()]).unwrap(),
            Some("2025-07-23T00:00:00".into())
        );
    }

    #[test]
    fn currency_and_thousands_separator_follow_platform_unit() {
        // 平台 `to_number` 只 trim 后 parse；货币符号/千分位 ⇒ 跳过（不手写归一）。
        assert_eq!(
            apply_ops("￥ 1,979,192.85", &["trim".into(), "cast:number".into()]).unwrap(),
            None
        );
        assert_eq!(
            apply_ops("1,979,192.85", &["cast:number".into()]).unwrap(),
            None
        );
    }

    #[test]
    fn rfc3339_with_offset_yields_date() {
        assert_eq!(
            apply_ops("2025-07-23T10:00:00+08:00", &["cast:date".into()]).unwrap(),
            Some("2025-07-23".into())
        );
    }
}
