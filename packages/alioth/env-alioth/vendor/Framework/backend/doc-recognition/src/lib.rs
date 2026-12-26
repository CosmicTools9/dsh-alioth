//! doc-recognition — 文档识别/转换/类型提取的 **Framework 基础能力**（用户裁决 2026-09-16）。
//!
//! 定位（应用无关，三处同源消费）：
//! - **Gateway** 挂 `/api/service/doc-recognition/*` 端点（`DbLlmConfigAdapter` 解析
//!   `LlmService` 后注入本 crate）——OA 等外部门户经 `X-Service-Key` 服务间转调，
//!   **门户自身不接大模型**；
//! - **Meta**（多模态场景）可直接进程内消费——本 crate 收 `&LlmService`，
//!   配置源由调用方解析（env / DB / 其它），crate 不读环境不查库（LLM 调用面之外零依赖）；
//! - 各 ns Service（如 contract 的 PDF 导入）后续可迁移至本 crate 收口（复用优先）。
//!
//! 能力面：
//! - 转换：[`extract_pdf_text`]（PDF → 文本层；扫描件无文本层显式报错，不静默降级）；
//! - 识别/类型提取：[`structure_certificate`]（证照制式分析——LLM 结构化 + 类别白名单校验）；
//! - 多模态扩展位：`llm` crate 已有 `ImageContent`；图片扫描件识别沿用同一
//!   `LlmService` 注入形态扩展（本 crate 不预先实现，Meta 场景落地时增补）。

use llm::LlmService;
use serde::{Deserialize, Serialize};

/// 文本上限（超长截断并标记——识别质量与 token 成本平衡，同 contract 导入先例）。
pub const MAX_TEXT_CHARS: usize = 12_000;

/// 识别失败（fail-visible：调用方按变体映射 4xx/5xx，不静默降级）。
#[derive(Debug, thiserror::Error)]
pub enum RecognitionError {
    /// PDF 解析失败 / 扫描件无文本层（调用方映射 400）
    #[error("{0}")]
    NoTextLayer(String),
    /// LLM 调用/输出失败（调用方映射 502/503，携带可操作信息）
    #[error("{0}")]
    Llm(String),
}

/// 证照制式分析草稿（识别结果；字段缺失 = null，禁止编造）。
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct CertDraft {
    /// 类别 code（调用方白名单内；未命中为 null——用户手选兜底）
    #[serde(default)]
    pub cert_type: Option<String>,
    /// LLM 原始识别类别（白名单外时保留供前端提示）
    #[serde(default)]
    pub raw_type: Option<String>,
    #[serde(default)]
    pub cert_no: Option<String>,
    /// YYYY-MM-DD
    #[serde(default)]
    pub valid_until: Option<String>,
    /// YYYY-MM-DD
    #[serde(default)]
    pub issued_at: Option<String>,
    #[serde(default)]
    pub issuer: Option<String>,
    /// 0.0–1.0（低置信度 → 前端要求人工核对）
    #[serde(default)]
    pub confidence: Option<f64>,
}

/// 单页解压后上限（解压炸弹防护；PDF 属不可信输入面）。
pub const MAX_PAGE_DECOMPRESSED_BYTES: usize = 32 * 1024 * 1024;

/// PDF 字节 → 文本层（**单一实现**：`lopdf 0.46`，含 ToUnicode CMap 与解压上限）。
///
/// 同源消费：本院 [`extract_pdf_text`]/[`extract_pdf_text_full`] 与 Gateway 附件解析
/// （`api/chat_sessions/attachment_parse.rs`）同经此函数。2026-11-13 前两处各自直连
/// `pdf-extract 0.12`，后者钉 `lopdf 0.42` ⇒ 编译图出现两代 lopdf（连带 aes/cipher/digest 旧代）。
pub fn extract_pdf_text_layer(bytes: &[u8]) -> Result<String, RecognitionError> {
    let doc = lopdf::Document::load_mem(bytes)
        .map_err(|e| RecognitionError::NoTextLayer(format!("PDF 解析失败（{e}）")))?;
    let pages: Vec<u32> = doc.get_pages().keys().copied().collect();
    if pages.is_empty() {
        return Err(RecognitionError::NoTextLayer(
            "PDF 无可读页（页树为空）".into(),
        ));
    }
    doc.extract_text_with_limit(&pages, MAX_PAGE_DECOMPRESSED_BYTES)
        .map_err(|e| RecognitionError::NoTextLayer(format!("PDF 文本层提取失败（{e}）")))
}

/// PDF 字节 → **逐页**文本层（页序 = 文档页序，含无文本层的扫描页）。
///
/// 与 [`extract_pdf_text_layer`] 同源（同一 `lopdf` 文档、同一解压上限）；逐页文本按页序拼接
/// 即等于整篇结果。单页内容流解析/解压失败 ⇒ 该页 `Err(原因)`，**不影响其他页**
/// （调用方按页做失败隔离）。无页树 ⇒ 整体 `NoTextLayer`。
///
/// 实现注：`extract_text_chunks*` 以**内容流**为粒度（单页可能多段），故逐页各取一次再拼接，
/// 保证返回 1 条 = 1 页。
pub fn extract_pdf_text_pages(
    bytes: &[u8],
) -> Result<Vec<Result<String, String>>, RecognitionError> {
    let doc = lopdf::Document::load_mem(bytes)
        .map_err(|e| RecognitionError::NoTextLayer(format!("PDF 解析失败（{e}）")))?;
    let pages: Vec<u32> = doc.get_pages().keys().copied().collect();
    if pages.is_empty() {
        return Err(RecognitionError::NoTextLayer(
            "PDF 无可读页（页树为空）".into(),
        ));
    }
    let mut out = Vec::with_capacity(pages.len());
    for page in pages {
        let mut buf = String::new();
        let mut failure: Option<String> = None;
        for chunk in doc.extract_text_chunks_with_limit(&[page], MAX_PAGE_DECOMPRESSED_BYTES) {
            match chunk {
                Ok(text) => buf.push_str(&text),
                Err(e) => {
                    failure = Some(e.to_string());
                    break;
                }
            }
        }
        out.push(match failure {
            Some(e) => Err(e),
            None => Ok(buf),
        });
    }
    Ok(out)
}

/// 转换：提取 PDF 文本层；扫描件/无文本层 → [`RecognitionError::NoTextLayer`]；
/// 超长截断（返回 `(文本, 是否截断)`）。
pub fn extract_pdf_text(bytes: &[u8]) -> Result<(String, bool), RecognitionError> {
    let raw = extract_pdf_text_layer(bytes)?;
    let text = raw.trim();
    if text.is_empty() {
        return Err(RecognitionError::NoTextLayer(
            "扫描版 PDF 无文本层，无法自动识别；请使用文本版 PDF 或手工录入".into(),
        ));
    }
    let truncated = text.chars().count() > MAX_TEXT_CHARS;
    let clipped: String = text.chars().take(MAX_TEXT_CHARS).collect();
    Ok((clipped, truncated))
}

/// 转换：提取 PDF 文本层**全文**（MUST NOT 截断；PRD 入库用）。
/// 扫描件/无文本层 → [`RecognitionError::NoTextLayer`]。
pub fn extract_pdf_text_full(bytes: &[u8]) -> Result<String, RecognitionError> {
    let raw = extract_pdf_text_layer(bytes)?;
    let text = raw.trim();
    if text.is_empty() {
        return Err(RecognitionError::NoTextLayer(
            "扫描版 PDF 无文本层，无法自动识别；请使用文本版 PDF 或手工录入".into(),
        ));
    }
    Ok(text.to_string())
}

/// 提取 DOCX 正文（`word/document.xml` 的 `w:t` 文本；`w:p` 段落换行）。
///
/// 标准库 zip + quick-xml（NO_REGEX_FOR_PARSING）；MUST NOT 截断。
pub fn extract_docx_text(bytes: &[u8]) -> Result<String, RecognitionError> {
    use std::io::Read;

    let cursor = std::io::Cursor::new(bytes);
    let mut archive = zip::ZipArchive::new(cursor)
        .map_err(|e| RecognitionError::NoTextLayer(format!("DOCX 解析失败（{e}）")))?;
    let mut xml = String::new();
    archive
        .by_name("word/document.xml")
        .map_err(|_| RecognitionError::NoTextLayer("DOCX 缺少 word/document.xml".into()))?
        .read_to_string(&mut xml)
        .map_err(|e| RecognitionError::NoTextLayer(format!("DOCX 读取失败（{e}）")))?;

    let mut reader = quick_xml::Reader::from_str(&xml);
    let mut out = String::new();
    let mut in_text = false;
    loop {
        match reader.read_event() {
            Ok(quick_xml::events::Event::Start(e)) if e.name().as_ref() == "w:t" => {
                in_text = true;
            }
            Ok(quick_xml::events::Event::End(e)) if e.name().as_ref() == "w:t" => {
                in_text = false;
            }
            Ok(quick_xml::events::Event::End(e)) if e.name().as_ref() == "w:p" => {
                out.push('\n');
            }
            Ok(quick_xml::events::Event::Empty(e)) if e.name().as_ref() == "w:p" => {
                out.push('\n');
            }
            Ok(quick_xml::events::Event::Text(e)) if in_text => {
                out.push_str(e.xml10_content().as_ref());
            }
            Ok(quick_xml::events::Event::Eof) => break,
            Err(e) => {
                return Err(RecognitionError::NoTextLayer(format!(
                    "DOCX XML 解析失败（{e}）"
                )))
            }
            _ => {}
        }
    }
    let text = out.trim();
    if text.is_empty() {
        return Err(RecognitionError::NoTextLayer("DOCX 无可用文本".into()));
    }
    Ok(text.to_string())
}

const CERT_SYSTEM_PROMPT: &str = "你是企业资质证照制式识别引擎。将用户提供的证书文本整理为 JSON 输出，\
仅输出 JSON，不要任何额外文字或解释。\
输出结构：{\"cert_type\": 证书类别代码（必须从用户给出的可选类别代码中选择；无法判断则为 null）, \
\"cert_no\": 证书编号, \"valid_until\": 有效期至（YYYY-MM-DD）, \"issued_at\": 发证日期（YYYY-MM-DD）, \
\"issuer\": 发证机关全称, \"confidence\": 识别置信度（0 到 1 的数字）}。\
文本中未出现的字段输出 null。禁止编造文本中不存在的信息。";

/// LLM 输出解析：直接 JSON；失败则剥离 ```json 围栏重试（字符串处理，非正则解析）。
pub fn parse_llm_json(raw: &str) -> Result<CertDraft, String> {
    let trimmed = raw.trim();
    if let Ok(out) = serde_json::from_str::<CertDraft>(trimmed) {
        return Ok(out);
    }
    let candidate = trimmed
        .strip_prefix("```json")
        .or_else(|| trimmed.strip_prefix("```"))
        .and_then(|s| s.strip_suffix("```"))
        .map(str::trim)
        .unwrap_or(trimmed);
    serde_json::from_str::<CertDraft>(candidate).map_err(|e| format!("LLM 输出非 JSON: {e}"))
}

/// 白名单校验：命中 → `cert_type` 归一为白名单 code（大小写不敏感）；
/// 未命中 → `cert_type` 置 null、原值保留 `raw_type`（调用方提示用户手选，不拒绝整单）。
pub fn validate_against_whitelist(
    mut draft: CertDraft,
    whitelist: &[(String, String)],
) -> CertDraft {
    let matched = draft
        .cert_type
        .as_deref()
        .and_then(|t| {
            whitelist
                .iter()
                .find(|(code, _)| code.eq_ignore_ascii_case(t))
        })
        .map(|(code, _)| code.clone());
    match matched {
        Some(code) => {
            draft.raw_type = None;
            draft.cert_type = Some(code);
        }
        None => {
            draft.raw_type = draft.cert_type.take();
        }
    }
    draft
}

/// 识别 + 类型提取：证照制式分析（LLM 结构化 + 重试 1 次；`json_object` 模式）。
/// `whitelist` = 类别 code/名称活动行（调用方从字典表加载——企业类目落库后自动纳入）。
/// `LlmService` 由调用方注入（Gateway = DbLlmConfigAdapter；Meta = 自有配置源）。
pub async fn structure_certificate(
    service: &LlmService,
    text: &str,
    whitelist: &[(String, String)],
) -> Result<CertDraft, RecognitionError> {
    let options = whitelist
        .iter()
        .map(|(code, name)| format!("{code}={name}"))
        .collect::<Vec<_>>()
        .join("; ");
    let prompt = format!("可选类别代码：{options}\n\n请识别以下证书文本：\n\n{text}");
    let mut last_err: Option<String> = None;
    for _ in 0..2 {
        match service
            .generate_with_system_preamble_for_role(
                llm::ModelRole::Task,
                Some(CERT_SYSTEM_PROMPT),
                &prompt,
                None,
                None,
                None,
                Some("json_object"),
            )
            .await
        {
            Ok(raw) => match parse_llm_json(&raw) {
                Ok(out) => return Ok(validate_against_whitelist(out, whitelist)),
                Err(e) => last_err = Some(e),
            },
            Err(e) => last_err = Some(e.to_string()),
        }
    }
    Err(RecognitionError::Llm(format!(
        "证书识别失败: {}",
        last_err.unwrap_or_default()
    )))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn whitelist() -> Vec<(String, String)> {
        vec![
            ("BUSINESS_LICENSE".into(), "营业执照".into()),
            ("ROAD_TRANSPORT_LICENSE".into(), "道路运输经营许可证".into()),
        ]
    }

    #[test]
    fn parse_direct_and_fenced_json() {
        let direct = r#"{"cert_type":"BUSINESS_LICENSE","cert_no":"9133","issuer":"市监局"}"#;
        let draft = parse_llm_json(direct).expect("直接 JSON");
        assert_eq!(draft.cert_type.as_deref(), Some("BUSINESS_LICENSE"));
        assert_eq!(draft.cert_no.as_deref(), Some("9133"));

        let fenced = "```json\n{\"cert_no\":\"X\"}\n```";
        let draft = parse_llm_json(fenced).expect("围栏剥离");
        assert_eq!(draft.cert_no.as_deref(), Some("X"));
        assert_eq!(draft.cert_type, None);

        assert!(parse_llm_json("不是 JSON").is_err());
    }

    #[test]
    fn whitelist_validation_hit_miss_and_case() {
        let wl = whitelist();
        let hit = validate_against_whitelist(
            CertDraft {
                cert_type: Some("business_license".into()),
                ..Default::default()
            },
            &wl,
        );
        assert_eq!(hit.cert_type.as_deref(), Some("BUSINESS_LICENSE"));
        assert_eq!(hit.raw_type, None, "命中后原值清空");

        let miss = validate_against_whitelist(
            CertDraft {
                cert_type: Some("SOMETHING_ELSE".into()),
                ..Default::default()
            },
            &wl,
        );
        assert_eq!(miss.cert_type, None, "未命中置 null");
        assert_eq!(
            miss.raw_type.as_deref(),
            Some("SOMETHING_ELSE"),
            "原识别值保留供提示"
        );

        let none = validate_against_whitelist(CertDraft::default(), &wl);
        assert_eq!(none.cert_type, None);
        assert_eq!(none.raw_type, None);
    }

    #[test]
    fn extract_rejects_garbage_bytes() {
        let err = extract_pdf_text(b"not a pdf").unwrap_err();
        assert!(matches!(err, RecognitionError::NoTextLayer(_)));
    }

    #[test]
    fn extract_docx_reads_paragraph_text() {
        use std::io::Write;
        let mut cursor = std::io::Cursor::new(Vec::new());
        {
            let mut zip = zip::ZipWriter::new(&mut cursor);
            zip.start_file(
                "word/document.xml",
                zip::write::SimpleFileOptions::default(),
            )
            .expect("start");
            let xml = r#"<?xml version="1.0"?><w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body><w:p><w:r><w:t>门户支持下单</w:t></w:r></w:p><w:p><w:r><w:t>支持退货</w:t></w:r></w:p></w:body></w:document>"#;
            zip.write_all(xml.as_bytes()).expect("write");
            zip.finish().expect("finish");
        }
        let bytes = cursor.into_inner();
        let text = extract_docx_text(&bytes).expect("docx");
        assert!(text.contains("门户支持下单"));
        assert!(text.contains("支持退货"));
        assert!(text.contains('\n'), "段落应换行");
    }

    #[test]
    fn extract_docx_rejects_non_zip() {
        let err = extract_docx_text(b"not a docx").unwrap_err();
        assert!(matches!(err, RecognitionError::NoTextLayer(_)));
    }
}
