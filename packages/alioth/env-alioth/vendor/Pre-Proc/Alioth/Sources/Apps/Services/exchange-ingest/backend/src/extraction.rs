//! extraction.rs — 片段抽取与候选提议（change `add-cta-investigation-evidence-loop` Task 4）。
//!
//! 语义（design D3 抽取节 + delta「Structured and unstructured fragment extraction」）：
//! - 表格保留工作表/行/列/JSON Pointer；PDF 走**全文解析器**（`doc-recognition`
//!   `extract_pdf_text_full`，MUST NOT 用截断版 helper），保留页码与可取得的字符区间；
//!   页级无文本层 = 显式页级错误（失败隔离，不静默截断）；扫描图片进入平台 OCR
//!   （`ocr` crate sidecar 客户端；未配置/不可达 ⇒ 显式 ServiceUnavailable 类错误项）；
//!   纯文本保留行号与字符区间；
//! - 候选提议：共享 LLM（`llm::assist::load_llm_service`，唯一装配入口）；
//!   LLM 未配置 ⇒ 回退确定性规则提议（`rule/v1`，正则只作用于**已抽取**的文本叶节点，
//!   符合 NO_REGEX_FOR_PARSING 边界）并在运行 meta 显式记录 `llmUnconfigured`（真实降级，
//!   不伪造成功）；
//! - 片段/候选行**不属于** canonical：物理行 dk_* 留空 + timeline 为 object（`kind` 判别），
//!   码前缀 `FR-`/`CF-` 与 canonical `TX/FHC/↓_EP` + 数组 timeline 谓词不重叠。
//!
//! 片段/候选行不复制原文件字节；片段 `comments` 存放**抽取派生文本**（有界），定位器与
//! 版本元数据入 `timeline` JSONB。

use std::borrow::Cow;
use std::io::Cursor;
use std::path::PathBuf;
use std::process::Command;

use calamine::Reader;
use common::error::AliothError;
use serde::{Deserialize, Serialize};

/// 单片段抽取文本上限（超出截断并在片段上标记，不静默）。
pub const FRAGMENT_TEXT_MAX_CHARS: usize = 4_000;
/// 低置信阈值（评审页高亮口径，同 `llm_adapter::FileAdapterDto::confidence` 注释 0.8）。
pub const LOW_CONFIDENCE_THRESHOLD: f64 = 0.8;
/// 单次运行候选上限（规则/LLM 提议都是有界输出；超出截断并记录）。
pub const MAX_CANDIDATES_PER_RUN: usize = 50;
/// 规则提议置信度（确定性模式匹配，永远低于人工确认阈值 ⇒ reviewRequired）。
pub const RULE_PROPOSER_CONFIDENCE: f64 = 0.6;
/// 候选提议提示词版本（LLM 面；模型/提示词版本按 design D3.5 入运行记录）。
pub const CANDIDATE_PROMPT_VERSION: &str = "candidate-proposal/v1";
/// PDF 全文解析器标识（meta/summary 的 parser 版本记录；证明走全文入口）。
pub const PDF_PARSER_FULLTEXT: &str = "doc-recognition/extract_pdf_text_full(fulltext)";
/// 混合扫描 PDF 解析器标识（文本页全文解析 + 扫描页栅格化 OCR）。
pub const PDF_FULLTEXT_PAGE_RASTER_PARSER: &str =
    "doc-recognition/extract_pdf_text_full(fulltext)+page-raster-ocr";
/// 文本/表格解析器标识。
pub const TEXT_PARSER: &str = "line-splitter/v1";
pub const TABLE_PARSER: &str = "calamine+csv+jsonl/v1";
/// DOCX 解析器标识（正文 + 内嵌图片 OCR）。
pub const DOCX_PARSER: &str = "doc-recognition/extract_docx_text+word/media(ocr)";
/// 确定性规则提议器标识。
pub const RULE_PROPOSER: &str = "rule/v1";

/// 抽取来源类别（= `SourceLocator` 五变体）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum SourceKind {
    Table,
    Pdf,
    Ocr,
    Text,
    Docx,
}

impl SourceKind {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Table => "table",
            Self::Pdf => "pdf",
            Self::Ocr => "ocr",
            Self::Text => "text",
            Self::Docx => "docx",
        }
    }

    /// 按平台文件元数据判别来源类别（扩展名优先，media type 兜底）。
    /// 不在首版格式白名单 ⇒ None（调用方落 document 级显式错误）。
    pub fn resolve(content_type: &str, filename: &str) -> Option<Self> {
        let lower_name = filename.to_ascii_lowercase();
        let ext = lower_name.rsplit('.').next().unwrap_or("");
        let ct = content_type.to_ascii_lowercase();
        let by_ext = |e: &str| !e.is_empty() && ext == e;
        let by_ct = |prefix: &str| ct.starts_with(prefix);
        if by_ext("docx")
            || by_ct("application/vnd.openxmlformats-officedocument.wordprocessingml.document")
        {
            return Some(Self::Docx);
        }
        if by_ext("pdf") || by_ct("application/pdf") {
            return Some(Self::Pdf);
        }
        if by_ext("png")
            || by_ext("jpg")
            || by_ext("jpeg")
            || by_ext("tif")
            || by_ext("tiff")
            || by_ext("bmp")
            || by_ext("webp")
            || by_ct("image/")
        {
            return Some(Self::Ocr);
        }
        if by_ext("csv")
            || by_ext("xlsx")
            || by_ext("xls")
            || by_ext("ods")
            || by_ext("jsonl")
            || by_ext("ndjson")
            || by_ct("text/csv")
            || by_ct("application/vnd.openxmlformats-officedocument.spreadsheetml.sheet")
            || by_ct("application/vnd.ms-excel")
            || by_ct("application/vnd.oasis.opendocument.spreadsheet")
            || ct.contains("ndjson")
        {
            return Some(Self::Table);
        }
        if by_ext("txt") || by_ct("text/") || by_ct("application/json") {
            return Some(Self::Text);
        }
        None
    }
}

/// 片段来源定位器（`SourceLocator`；wire 形状按变体带 `type` 判别）。
///
/// 字符区间一律按 **Unicode 标量个数**（非字节偏移）计数，前端/报告可直接回指原文切片。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "lowercase")]
pub enum SourceLocator {
    /// 表格：工作表 + 行 + 列名集 + JSON Pointer。
    Table {
        sheet: String,
        /// 数据行号（1 基，含表头偏移）。
        row: u32,
        /// 行内命中的列（整行片段 = 全部列名）。
        columns: Vec<String>,
        /// JSON Pointer（`/rows/<row>` 或 `/rows/<row>/<column>`；jsonl 行号即指针下标）。
        #[serde(rename = "jsonPointer")]
        json_pointer: String,
    },
    /// PDF：页码 + 全文字符区间 + 截断标记。
    Pdf {
        page: u32,
        #[serde(rename = "charStart")]
        char_start: usize,
        #[serde(rename = "charEnd")]
        char_end: usize,
        truncated: bool,
    },
    /// OCR：页码 + 可取得区域（sidecar 行框）+ 置信度。
    Ocr {
        page: u32,
        #[serde(rename = "region")]
        region: Option<serde_json::Value>,
        confidence: Option<f64>,
    },
    /// 纯文本：行号 + 行内字符区间。
    Text {
        line: u32,
        #[serde(rename = "lineEnd")]
        line_end: u32,
        #[serde(rename = "charStart")]
        char_start: usize,
        #[serde(rename = "charEnd")]
        char_end: usize,
    },
    /// DOCX：正文段落 + 字符区间；内嵌图片走 `imageIndex`（与段落互斥）。
    Docx {
        #[serde(skip_serializing_if = "Option::is_none")]
        paragraph: Option<u32>,
        #[serde(rename = "charStart")]
        char_start: usize,
        #[serde(rename = "charEnd")]
        char_end: usize,
        #[serde(rename = "imageIndex", skip_serializing_if = "Option::is_none")]
        image_index: Option<u32>,
    },
}

/// 逐页/行/片段失败项（失败隔离：一项一记录，不以空列表或成功摘要掩盖）。
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ExtractionErrorItem {
    /// `document` | `page` | `line` | `row`。
    pub scope: String,
    /// 页码（scope=page 时存在）。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub page: Option<u32>,
    /// 行号（scope=line 时存在）。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub line: Option<u32>,
    /// 失败原因（人读、可操作）。
    pub reason: String,
}

impl ExtractionErrorItem {
    pub(crate) fn document(reason: impl Into<String>) -> Self {
        Self {
            scope: "document".into(),
            page: None,
            line: None,
            reason: reason.into(),
        }
    }
}

/// 片段草稿（解析产物；入库由 services/repositories 承担）。
#[derive(Debug, Clone)]
pub struct FragmentDraft {
    pub locator: SourceLocator,
    pub text: String,
    /// 文本是否被 [`FRAGMENT_TEXT_MAX_CHARS`] 截断。
    pub truncated: bool,
    /// 解析器标识（片段级版本记录）。
    pub extractor: &'static str,
    /// 表格片段列名（其余变体为空）。
    pub columns: Vec<String>,
}

/// 候选草稿（提议产物；置信度低于 [`LOW_CONFIDENCE_THRESHOLD`] ⇒ reviewRequired）。
#[derive(Debug, Clone)]
pub struct CandidateDraft {
    /// 结构化提议（`{kind, amountText?, currency?, occurredOn?, party?}`）。
    pub proposed: serde_json::Value,
    pub confidence: f64,
    /// 提议器标识（`rule/v1` 或 `llm/<model>`）。
    pub proposer: String,
    /// 命中的片段下标（入库存后转片段 id 集合）。
    pub fragment_indexes: Vec<usize>,
    /// 归因口径：`matched` = 候选值在片段文本中真实命中；`fallback` = 未命中回退全片段。
    pub attribution: CandidateAttribution,
}

/// 候选归因口径（`matched` 为缺省；序列化为小写串）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum CandidateAttribution {
    #[default]
    Matched,
    Fallback,
}

impl CandidateAttribution {
    pub fn as_str(self) -> &'static str {
        match self {
            CandidateAttribution::Matched => "matched",
            CandidateAttribution::Fallback => "fallback",
        }
    }
}

/// Postgres `text` 不可承载 NUL（0x00）——真实 PDF/DOCX 抽取文本可能携带
/// （字形映射回退产物，2026-11-17 案件材料验收实测：信用报告 PDF 全链 500）。
/// 落库边界剥离；内存态与定位器区间不受影响（片段文本本就是有界投影，同截断先例）。
pub fn sanitize_db_text(raw: &str) -> Cow<'_, str> {
    if raw.contains('\0') {
        Cow::Owned(raw.replace('\0', ""))
    } else {
        Cow::Borrowed(raw)
    }
}

/// 截断到 [`FRAGMENT_TEXT_MAX_CHARS`]（返回文本 + 是否截断）。
fn bound_text(raw: &str) -> (String, bool) {
    let count = raw.chars().count();
    if count <= FRAGMENT_TEXT_MAX_CHARS {
        return (raw.to_string(), false);
    }
    (raw.chars().take(FRAGMENT_TEXT_MAX_CHARS).collect(), true)
}

// ── 纯文本抽取：行号 + 字符区间 ────────────────────────────────────────────────

/// 纯文本逐行片段（非空行；行号 1 基；字符区间按字符计数且可回指**原文**切片）。
///
/// 行终止符 `\n` 记 1 字符、`\r\n` 记 2 字符（`str::lines()` 会剥掉 `\r`，
/// 偏移累加 MUST 按原始文档计两字符，否则 CRLF 输入的后续行逐行漂移 +1）。
pub fn extract_text_fragments(
    bytes: &[u8],
) -> Result<(Vec<FragmentDraft>, Vec<ExtractionErrorItem>), AliothError> {
    let content = std::str::from_utf8(bytes)
        .map_err(|e| AliothError::BadRequest(format!("文本非 UTF-8：{e}")))?;
    let mut fragments = Vec::new();
    let mut errors = Vec::new();
    // 手工逐行扫描（不经 `str::lines()`：其吞 `\r` 会使偏移基面与原文错位）。
    // 行内容 = 直到 `\n`；行终止符 = `\r\n`（2 字符）或 `\n`（1 字符）或 EOF。
    let chars: Vec<char> = content.chars().collect();
    let mut char_pos = 0usize;
    let mut line_no = 0u32;
    while char_pos < chars.len() {
        line_no += 1;
        let mut nl = char_pos;
        while nl < chars.len() && chars[nl] != '\n' {
            nl += 1;
        }
        // `\r\n` ⇒ `\r` 属终止符（2 字符）；行尾 `\r` 且 EOF 亦同。
        let crlf = nl > char_pos && chars[nl - 1] == '\r';
        let line_end = if crlf { nl - 1 } else { nl };
        let raw_line: String = chars[char_pos..line_end].iter().collect();
        let trimmed = raw_line.trim();
        // 行内偏移：trim 掉的空白并入区间外（区间回指非空内容切片）。
        let lead = raw_line.len() - raw_line.trim_start().len();
        let lead_chars = raw_line[..lead].chars().count();
        let start = char_pos + lead_chars;
        let end = start + trimmed.chars().count();
        // 偏移基面推进 = 行内容 + 终止符（\r\n 记 2 字符——CRLF 对齐原文的关键）。
        char_pos = if nl < chars.len() {
            nl + 1
        } else {
            chars.len()
        };
        if trimmed.is_empty() {
            continue;
        }
        let (text, truncated) = bound_text(trimmed);
        fragments.push(FragmentDraft {
            locator: SourceLocator::Text {
                line: line_no,
                line_end: line_no,
                char_start: start,
                char_end: end,
            },
            text,
            truncated,
            extractor: TEXT_PARSER,
            columns: Vec::new(),
        });
    }
    if fragments.is_empty() {
        errors.push(ExtractionErrorItem::document("文本无可抽取的非空行"));
    }
    Ok((fragments, errors))
}

// ── PDF：全文解析器 + 页码 + 字符区间 ─────────────────────────────────────────

/// PDF 文本层抽取结果（解析器片段 + 失败项 + 权威全文 + 待 OCR 的扫描页页码）。
#[derive(Debug)]
pub struct PdfTextExtraction {
    pub fragments: Vec<FragmentDraft>,
    pub errors: Vec<ExtractionErrorItem>,
    /// 权威全文（解析器真值；不拼接 OCR 文本）。
    pub full: String,
    /// 空文本层页页码（升序；编排层逐页栅格化 OCR）。
    pub scanned_pages: Vec<u32>,
}

/// PDF 片段：**全文入口**（`extract_pdf_text_full`，不截断）为权威文本；
/// 页级切分经同一标准解析器的按页 API，页文本在全文中的命中位置即字符区间。
/// 无文本层（扫描件）⇒ 显式 `NoTextLayer` 错误（调用方落 document 级错误项并走
/// `render_pdf_pages` + 图片 OCR 通道）；混合件中的空文本页计入 `scanned_pages`
/// 返回，由编排层逐页栅格化 OCR（成功即片段，失败保持页级显式错误）。
pub fn extract_pdf_fragments(bytes: &[u8]) -> Result<PdfTextExtraction, AliothError> {
    // 权威全文（fail-visible：解析失败/无文本层直接错误，不静默降级）。
    let full = doc_recognition::extract_pdf_text_full(bytes)
        .map_err(|e| AliothError::BadRequest(format!("PDF 全文解析失败：{e}")))?;
    let mut errors = Vec::new();
    let pages = match doc_recognition::extract_pdf_text_pages(bytes) {
        Ok(pages) => pages,
        Err(e) => {
            // 全文可得而页级切分失败：全文作为单片段保留（定位器页码 1、区间覆盖全文），
            // 并落 document 级错误（页码不可取得 = 显式可见）。
            errors.push(ExtractionErrorItem::document(format!(
                "PDF 页级切分失败（页码不可取得，全文按单片段保留）：{e}"
            )));
            let (text, truncated) = bound_text(&full);
            return Ok(PdfTextExtraction {
                fragments: vec![FragmentDraft {
                    locator: SourceLocator::Pdf {
                        page: 1,
                        char_start: 0,
                        char_end: full.chars().count(),
                        truncated,
                    },
                    text,
                    truncated,
                    extractor: PDF_PARSER_FULLTEXT,
                    columns: Vec::new(),
                }],
                errors,
                full,
                scanned_pages: Vec::new(),
            });
        }
    };
    let full_chars: Vec<char> = full.chars().collect();
    let mut fragments = Vec::new();
    let mut scanned_pages: Vec<u32> = Vec::new();
    let mut cursor = 0usize;
    for (index, page_text) in pages.iter().enumerate() {
        let page_no = (index + 1) as u32;
        let raw_page = match page_text {
            Ok(text) => text,
            Err(e) => {
                // 该页内容流解析/解压失败：页级失败隔离（其余页继续）。
                errors.push(ExtractionErrorItem {
                    scope: "page".into(),
                    page: Some(page_no),
                    line: None,
                    reason: format!("该页文本层解析失败（解压/内容流错误）：{e}"),
                });
                continue;
            }
        };
        let page = raw_page.trim();
        if page.is_empty() {
            // 该页无文本层（扫描页）：计入 scanned_pages 交编排层逐页栅格化 OCR；
            // OCR/栅格化不可用由编排层落页级显式错误（此处不预落，避免双重错误项）。
            scanned_pages.push(page_no);
            continue;
        }
        // 在全文 char 序列中定位页文本（页序单调 ⇒ 游标前推进）。
        let page_chars: Vec<char> = page.chars().collect();
        let located = find_subslice_chars(&full_chars, &page_chars, cursor);
        let (start, end) = match located {
            Some(pos) => {
                cursor = pos;
                (pos, pos + page_chars.len())
            }
            None => {
                errors.push(ExtractionErrorItem {
                    scope: "page".into(),
                    page: Some(page_no),
                    line: None,
                    reason: "页文本未能在全文中定位（字符区间不可取得；页码仍保留）".into(),
                });
                continue;
            }
        };
        let (text, truncated) = bound_text(page);
        fragments.push(FragmentDraft {
            locator: SourceLocator::Pdf {
                page: page_no,
                char_start: start,
                char_end: end,
                truncated,
            },
            text,
            truncated,
            extractor: PDF_PARSER_FULLTEXT,
            columns: Vec::new(),
        });
    }
    // 页级切分早于全文终止（中段页失败 ⇒ 后续页丢失）：显式 document 级可见，不静默。
    let joined: usize = pages
        .iter()
        .map(|p| {
            p.as_ref()
                .map(|text| text.trim().chars().count())
                .unwrap_or(0)
        })
        .sum();
    if joined + 16 < full_chars.len() {
        errors.push(ExtractionErrorItem::document(
            "PDF 页级解析早于全文终止：部分页未取得页码（全文已保留）",
        ));
    }
    if fragments.is_empty() && errors.is_empty() && scanned_pages.is_empty() {
        errors.push(ExtractionErrorItem::document("PDF 无可抽取文本"));
    }
    Ok(PdfTextExtraction {
        fragments,
        errors,
        full,
        scanned_pages,
    })
}

/// 片段页码（PDF/OCR 定位器可取得；其余无页概念取 `u32::MAX` 保持稳定尾序）。
pub fn fragment_page(fragment: &FragmentDraft) -> u32 {
    match &fragment.locator {
        SourceLocator::Pdf { page, .. } => *page,
        SourceLocator::Ocr { page, .. } => *page,
        _ => u32::MAX,
    }
}

/// char 序列子串查找（从 `from` 起；命中返回起始 char 下标）。
fn find_subslice_chars(haystack: &[char], needle: &[char], from: usize) -> Option<usize> {
    if needle.is_empty() || haystack.len() < needle.len() {
        return None;
    }
    for start in from..=(haystack.len() - needle.len()) {
        if haystack[start..start + needle.len()] == *needle {
            return Some(start);
        }
    }
    None
}

// ── DOCX：正文段落 + 内嵌图片 ────────────────────────────────────────────────

/// DOCX 内嵌图片上限（zip 媒体条目数；超出 ⇒ 显式错误，不静默截断）。
pub const MAX_DOCX_IMAGES: usize = 200;
/// DOCX 内嵌图片总字节上限（防解压炸弹/超大媒体）。
pub const MAX_DOCX_MEDIA_BYTES: u64 = 20 * 1024 * 1024;

/// DOCX 内嵌图片（序号 1 基；OCR 由 service 层逐图调用）。
#[derive(Debug, Clone)]
pub struct DocxMediaImage {
    pub index: u32,
    pub bytes: Vec<u8>,
    pub mime: String,
}

/// DOCX 解析产物：正文片段 + 待 OCR 图片 + 显式错误。
#[derive(Debug, Clone, Default)]
pub struct DocxParts {
    pub text_fragments: Vec<FragmentDraft>,
    pub media: Vec<DocxMediaImage>,
    pub errors: Vec<ExtractionErrorItem>,
}

/// 解析 DOCX：正文走 `doc-recognition::extract_docx_text`（标准 zip+XML，非正则），
/// 内嵌图片走 `word/media/*`（序号 1 基；仅收常见光栅格式）。
///
/// 纯图片 DOCX（正文为空、媒体非空）返回空正文 + 媒体，由 service 走 OCR；
/// 正文与媒体都为空 ⇒ 显式 document 错误，**不得**报成功空抽取。
pub fn extract_docx_parts(bytes: &[u8]) -> Result<DocxParts, AliothError> {
    use std::io::Read;

    let mut parts = DocxParts::default();
    let text_result = doc_recognition::extract_docx_text(bytes);
    if let Ok(text) = &text_result {
        let mut char_pos = 0usize;
        for (index, line) in text.split('\n').enumerate() {
            let line_len = line.chars().count();
            let start = char_pos;
            let end = start + line_len;
            char_pos = end.saturating_add(1);
            let trimmed = line.trim();
            if trimmed.is_empty() {
                continue;
            }
            let (fragment_text, truncated) = bound_text(trimmed);
            parts.text_fragments.push(FragmentDraft {
                locator: SourceLocator::Docx {
                    paragraph: Some((index + 1) as u32),
                    char_start: start,
                    char_end: end,
                    image_index: None,
                },
                text: fragment_text,
                truncated,
                extractor: "doc-recognition/extract_docx_text",
                columns: Vec::new(),
            });
        }
        // 全文解析成功但所有段落为空：仍视为无正文（媒体路径兜底）。
    }

    let cursor = std::io::Cursor::new(bytes);
    let mut archive = match zip::ZipArchive::new(cursor) {
        Ok(archive) => archive,
        Err(e) => {
            if let Err(text_err) = &text_result {
                return Err(AliothError::BadRequest(format!(
                    "DOCX 解析失败：{text_err}（zip：{e}）"
                )));
            }
            parts.errors.push(ExtractionErrorItem::document(format!(
                "DOCX zip 解析失败：{e}"
            )));
            return Ok(parts);
        }
    };
    // zip 9：`file_names()` 逐项返回 `Result<Cow<str>, ZipError>`（zip 2 为 `&str`）。
    let names: Vec<String> = archive
        .file_names()
        .filter_map(|name| name.ok())
        .map(|name| name.into_owned())
        .collect();
    // 缺 document.xml = 损坏的 DOCX，不得因“有媒体”而当成纯图片文档成功处理。
    if !names.iter().any(|name| name == "word/document.xml") {
        parts.errors.push(ExtractionErrorItem::document(
            "DOCX 缺少 word/document.xml（文档损坏）",
        ));
        return Ok(parts);
    }
    // 正文解析失败但媒体存在时，仍保留媒体 OCR；解析失败本身显式可见。
    if let Err(text_err) = &text_result {
        let message = text_err.to_string();
        if !message.contains("无可用文本") {
            parts.errors.push(ExtractionErrorItem::document(format!(
                "DOCX 正文解析失败：{message}"
            )));
        }
    }
    let mut media_bytes = 0u64;
    for name in names {
        if !name.starts_with("word/media/") || name.ends_with('/') {
            continue;
        }
        let ext = name.rsplit('.').next().unwrap_or("").to_ascii_lowercase();
        let mime = match ext.as_str() {
            "png" => "image/png",
            "jpg" | "jpeg" => "image/jpeg",
            "bmp" => "image/bmp",
            "tif" | "tiff" => "image/tiff",
            "webp" => "image/webp",
            "gif" => "image/gif",
            _ => {
                parts.errors.push(ExtractionErrorItem::document(format!(
                    "DOCX 内嵌媒体格式不支持 OCR：{name}"
                )));
                continue;
            }
        };
        if parts.media.len() >= MAX_DOCX_IMAGES {
            parts.errors.push(ExtractionErrorItem::document(format!(
                "DOCX 内嵌图片超过上限 {MAX_DOCX_IMAGES}，其余图片未抽取"
            )));
            break;
        }
        let mut entry = archive
            .by_name(&name)
            .map_err(|e| AliothError::BadRequest(format!("DOCX 媒体读取失败（{name}）：{e}")))?;
        // zip 中央目录声明解压大小：先判限再物化（zip bomb 防护，同 file_load 口径）。
        let declared = entry.size();
        if media_bytes.saturating_add(declared) > MAX_DOCX_MEDIA_BYTES {
            parts.errors.push(ExtractionErrorItem::document(format!(
                "DOCX 内嵌图片总字节超过上限 {MAX_DOCX_MEDIA_BYTES}，其余图片未抽取"
            )));
            break;
        }
        let mut data = Vec::with_capacity(declared as usize);
        (&mut entry)
            .take(declared)
            .read_to_end(&mut data)
            .map_err(|e| AliothError::BadRequest(format!("DOCX 媒体解压失败（{name}）：{e}")))?;
        media_bytes = media_bytes.saturating_add(data.len() as u64);
        let index = parts.media.len() as u32 + 1;
        parts.media.push(DocxMediaImage {
            index,
            bytes: data,
            mime: mime.into(),
        });
    }

    if parts.text_fragments.is_empty() && parts.media.is_empty() && parts.errors.is_empty() {
        match text_result {
            Err(e) => parts.errors.push(ExtractionErrorItem::document(format!(
                "DOCX 无可用文本：{e}"
            ))),
            Ok(_) => parts
                .errors
                .push(ExtractionErrorItem::document("DOCX 无可抽取正文或内嵌图片")),
        }
    }
    Ok(parts)
}

/// 把平台 OCR 片段重映射为 DOCX 图片定位器（保留 OCR 文本/置信度，序号 1 基）。
pub fn docx_image_fragments(image_index: u32, ocr: Vec<FragmentDraft>) -> Vec<FragmentDraft> {
    ocr.into_iter()
        .map(|mut fragment| {
            let char_end = fragment.text.chars().count();
            fragment.locator = SourceLocator::Docx {
                paragraph: None,
                char_start: 0,
                char_end,
                image_index: Some(image_index),
            };
            fragment
        })
        .collect()
}

// ── OCR：平台 sidecar 客户端 ─────────────────────────────────────────────────

/// 无文本层 PDF：ns 侧栅格化（`pdftoppm`）→ 平台 OCR 只收图片。
///
/// 返回按页码升序的 `(page, png bytes)`；渲染器缺失/失败 ⇒ 显式错误（不伪造成功）。
pub fn render_pdf_pages(bytes: &[u8], dpi: u32) -> Result<Vec<(u32, Vec<u8>)>, String> {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or_default();
    let dir =
        std::env::temp_dir().join(format!("alioth-pdf-raster-{}-{nanos}", std::process::id()));
    std::fs::create_dir_all(&dir).map_err(|e| format!("PDF 栅格化临时目录创建失败：{e}"))?;
    let input = dir.join("input.pdf");
    std::fs::write(&input, bytes).map_err(|e| format!("PDF 临时文件写入失败：{e}"))?;
    let prefix = dir.join("page");
    let status = Command::new("pdftoppm")
        .arg("-png")
        .arg("-r")
        .arg(dpi.to_string())
        .arg(&input)
        .arg(&prefix)
        .status()
        .map_err(|e| {
            let _ = std::fs::remove_dir_all(&dir);
            format!("PDF 栅格化不可用（缺少 pdftoppm）：{e}")
        })?;
    if !status.success() {
        let _ = std::fs::remove_dir_all(&dir);
        return Err(format!("PDF 栅格化失败（pdftoppm exit {status}）"));
    }
    let mut pages: Vec<(u32, Vec<u8>)> = Vec::new();
    let entries = std::fs::read_dir(&dir).map_err(|e| format!("PDF 栅格化结果读取失败：{e}"))?;
    for entry in entries.flatten() {
        let path: PathBuf = entry.path();
        if path.extension().and_then(|e| e.to_str()) != Some("png") {
            continue;
        }
        let Some(page) = path
            .file_stem()
            .and_then(|s| s.to_str())
            .and_then(|s| s.rsplit('-').next())
            .and_then(|s| s.parse::<u32>().ok())
        else {
            continue;
        };
        let data = std::fs::read(&path).map_err(|e| format!("PDF 页 {page} 读取失败：{e}"))?;
        pages.push((page, data));
    }
    let _ = std::fs::remove_dir_all(&dir);
    pages.sort_by_key(|(page, _)| *page);
    if pages.is_empty() {
        return Err("PDF 栅格化返回零页".into());
    }
    Ok(pages)
}

/// 把单页 OCR 结果重映射到 PDF 页码，并附加页级错误前缀。
pub fn pdf_page_fragments(
    page: u32,
    ocr: Vec<FragmentDraft>,
    errors: Vec<ExtractionErrorItem>,
) -> (Vec<FragmentDraft>, Vec<ExtractionErrorItem>) {
    let fragments = ocr
        .into_iter()
        .map(|mut fragment| {
            if let SourceLocator::Ocr {
                page: ref mut p, ..
            } = fragment.locator
            {
                *p = page;
            }
            fragment
        })
        .collect();
    let errors = errors
        .into_iter()
        .map(|mut item| {
            item.page = Some(page);
            item.reason = format!("PDF 页 {page}：{}", item.reason);
            item
        })
        .collect();
    (fragments, errors)
}

/// 图片 OCR 片段：平台 `ocr` crate（sidecar `/recognize`）。
/// 未配置 / 无可用引擎 / 调用失败 ⇒ ServiceUnavailable 类**显式错误项**（零伪造片段）。
pub async fn extract_ocr_fragments(
    pool: &sqlx::PgPool,
    bytes: &[u8],
    mime: &str,
) -> (Vec<FragmentDraft>, Vec<ExtractionErrorItem>) {
    let client = match ocr::shared(pool).await {
        Ok(client) => client,
        Err(e) => {
            return (
                Vec::new(),
                vec![ExtractionErrorItem::document(ocr_failure_reason(&e))],
            )
        }
    };
    let document = match client.recognize(bytes, mime, "extraction-run").await {
        Ok(document) => document,
        Err(e) => {
            return (
                Vec::new(),
                vec![ExtractionErrorItem::document(ocr_failure_reason(&e))],
            )
        }
    };
    let mut fragments = Vec::new();
    let mut errors = Vec::new();
    let confidence = Some(document.accuracy_score).filter(|c| *c > 0.0);
    for (index, page) in document.pages.iter().enumerate() {
        let page_no = (index + 1) as u32;
        // sidecar 行结构（lines）取首行框为可取得区域；无框 ⇒ region=null（页码仍保留）。
        let region = page.lines.first().and_then(|line| {
            let object = line.as_object()?;
            let x = object.get("box")?.get(0)?.as_f64()?;
            let y = object.get("box")?.get(1)?.as_f64()?;
            let width = object.get("box")?.get(2)?.as_f64()?;
            let height = object.get("box")?.get(3)?.as_f64()?;
            Some(serde_json::json!({ "x": x, "y": y, "width": width, "height": height }))
        });
        let page_text: String = page
            .lines
            .iter()
            .filter_map(|line| line.get("text").and_then(|t| t.as_str()))
            .collect::<Vec<_>>()
            .join("\n");
        if page_text.trim().is_empty() && region.is_none() {
            errors.push(ExtractionErrorItem {
                scope: "page".into(),
                page: Some(page_no),
                line: None,
                reason: "OCR 页无可识别文本".into(),
            });
            continue;
        }
        let (text, truncated) = bound_text(page_text.trim());
        fragments.push(FragmentDraft {
            locator: SourceLocator::Ocr {
                page: page_no,
                region,
                confidence,
            },
            text,
            truncated,
            extractor: "ocr-sidecar",
            columns: Vec::new(),
        });
    }
    if fragments.is_empty() && errors.is_empty() {
        errors.push(ExtractionErrorItem::document("OCR 返回零页"));
    }
    (fragments, errors)
}

/// OCR 不可用原因（显式可见：未配置 / 已禁用 / 无可用 sidecar / 调用失败）。
fn ocr_failure_reason(e: &AliothError) -> String {
    format!("OCR 通道不可用（未配置或 sidecar 不可达）：{e}")
}

/// OCR 选路摘要（版本血缘；不可用 ⇒ None，运行 meta 记录 engine=null）。
pub async fn ocr_route_summary(pool: &sqlx::PgPool) -> Option<String> {
    let client = ocr::shared(pool).await.ok()?;
    let route = client.resolve().await.ok()?;
    let resolved = route.capabilities.resolved.as_ref()?;
    Some(format!("{}/{}", resolved.engine, resolved.model))
}

// ── 表格抽取：工作表/行/列/JSON Pointer ──────────────────────────────────────

/// 单次运行行数上限（防 OOM；超出截断并记录，不静默）。
pub const MAX_TABLE_ROWS: usize = 20_000;

/// 表格片段（csv / jsonl / xlsx / xls / ods）。
/// 行级失败隔离：非法行落 `line` 级错误项，其余行继续（部分失败显式可见）。
pub fn extract_table_fragments(
    bytes: &[u8],
    filename: &str,
) -> (Vec<FragmentDraft>, Vec<ExtractionErrorItem>) {
    let ext = filename
        .rsplit('.')
        .next()
        .unwrap_or("")
        .to_ascii_lowercase();
    match ext.as_str() {
        "csv" => table_csv(bytes),
        "jsonl" | "ndjson" => table_jsonl(bytes),
        "xlsx" | "xls" | "ods" => table_spreadsheet(bytes),
        _ => (
            Vec::new(),
            vec![ExtractionErrorItem::document(format!(
                "不支持的表格扩展名：{ext}（首版白名单 csv/xlsx/xls/ods/jsonl）"
            ))],
        ),
    }
}

fn push_row_fragment(
    fragments: &mut Vec<FragmentDraft>,
    sheet: &str,
    row: u32,
    columns: &[String],
    cells: Vec<String>,
) {
    // 行片段文本 = 列名→值 JSON（人读且可回指列）。
    let mut object = serde_json::Map::new();
    for (index, column) in columns.iter().enumerate() {
        object.insert(
            column.clone(),
            serde_json::Value::String(cells.get(index).cloned().unwrap_or_default()),
        );
    }
    let text_raw = serde_json::to_string(&object).unwrap_or_default();
    let (text, truncated) = bound_text(&text_raw);
    fragments.push(FragmentDraft {
        locator: SourceLocator::Table {
            sheet: sheet.to_string(),
            row,
            columns: columns.to_vec(),
            json_pointer: format!("/rows/{row}"),
        },
        text,
        truncated,
        extractor: TABLE_PARSER,
        columns: columns.to_vec(),
    });
}

fn table_csv(bytes: &[u8]) -> (Vec<FragmentDraft>, Vec<ExtractionErrorItem>) {
    // 严格列数（flexible=false）：字段数漂移的行 = 该行级失败（失败隔离、显式可见），
    // 其余行继续抽取（部分失败不得掩盖）。
    let mut reader = csv::ReaderBuilder::new()
        .has_headers(false)
        .flexible(false)
        .from_reader(bytes);
    let mut fragments = Vec::new();
    let mut errors = Vec::new();
    let mut columns: Option<Vec<String>> = None;
    for (index, record) in reader.records().enumerate() {
        match record {
            Ok(record) => {
                let sheet_row = (index + 1) as u32;
                if index == 0 {
                    columns = Some(record.iter().map(String::from).collect::<Vec<_>>());
                    continue;
                }
                if fragments.len() >= MAX_TABLE_ROWS {
                    errors.push(ExtractionErrorItem {
                        scope: "row".into(),
                        page: None,
                        line: None,
                        reason: format!("表格行数超过单次运行上限 {MAX_TABLE_ROWS}，其余行未抽取"),
                    });
                    break;
                }
                let columns = columns.clone().unwrap_or_default();
                push_row_fragment(
                    &mut fragments,
                    "csv",
                    sheet_row,
                    &columns,
                    record.iter().map(String::from).collect(),
                );
            }
            Err(e) => {
                errors.push(ExtractionErrorItem {
                    scope: "line".into(),
                    page: None,
                    line: Some((index + 1) as u32),
                    reason: format!("CSV 行解析失败：{e}"),
                });
            }
        }
    }
    if columns.is_none() {
        errors.push(ExtractionErrorItem::document("CSV 缺表头行"));
    }
    (fragments, errors)
}

fn table_jsonl(bytes: &[u8]) -> (Vec<FragmentDraft>, Vec<ExtractionErrorItem>) {
    let mut fragments = Vec::new();
    let mut errors = Vec::new();
    let content = match std::str::from_utf8(bytes) {
        Ok(content) => content,
        Err(e) => {
            return (
                Vec::new(),
                vec![ExtractionErrorItem::document(format!(
                    "JSONL 非 UTF-8：{e}"
                ))],
            )
        }
    };
    let mut data_row = 0u32;
    for (index, line) in content.lines().enumerate() {
        let line_no = (index + 1) as u32;
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        match serde_json::from_str::<serde_json::Value>(trimmed) {
            Ok(value) => {
                data_row += 1;
                if fragments.len() >= MAX_TABLE_ROWS {
                    errors.push(ExtractionErrorItem {
                        scope: "row".into(),
                        page: None,
                        line: None,
                        reason: format!("行数超过单次运行上限 {MAX_TABLE_ROWS}，其余行未抽取"),
                    });
                    break;
                }
                let columns: Vec<String> = value
                    .as_object()
                    .map(|object| object.keys().cloned().collect())
                    .unwrap_or_default();
                let (text, truncated) = bound_text(&value.to_string());
                fragments.push(FragmentDraft {
                    locator: SourceLocator::Table {
                        sheet: "jsonl".into(),
                        row: data_row,
                        columns,
                        json_pointer: format!("/rows/{data_row}"),
                    },
                    text,
                    truncated,
                    extractor: TABLE_PARSER,
                    columns: Vec::new(),
                });
            }
            Err(e) => {
                errors.push(ExtractionErrorItem {
                    scope: "line".into(),
                    page: None,
                    line: Some(line_no),
                    reason: format!("JSONL 行解析失败：{e}"),
                });
            }
        }
    }
    (fragments, errors)
}

fn table_spreadsheet(bytes: &[u8]) -> (Vec<FragmentDraft>, Vec<ExtractionErrorItem>) {
    let mut workbook = match calamine::open_workbook_auto_from_rs(Cursor::new(bytes)) {
        Ok(workbook) => workbook,
        Err(e) => {
            return (
                Vec::new(),
                vec![ExtractionErrorItem::document(format!(
                    "电子表格打开失败：{e}"
                ))],
            )
        }
    };
    let Some(sheet_name) = workbook.sheet_names().first().cloned() else {
        return (
            Vec::new(),
            vec![ExtractionErrorItem::document("电子表格无工作表")],
        );
    };
    let range = match workbook.worksheet_range(&sheet_name) {
        Ok(range) => range,
        Err(e) => {
            return (
                Vec::new(),
                vec![ExtractionErrorItem::document(format!(
                    "工作表 {sheet_name} 读取失败：{e}"
                ))],
            )
        }
    };
    let mut fragments = Vec::new();
    let mut errors = Vec::new();
    let mut columns: Option<Vec<String>> = None;
    for (index, row) in range.rows().enumerate() {
        if index == 0 {
            columns = Some(
                row.iter()
                    .enumerate()
                    .map(|(i, cell)| {
                        let name = cell.to_string();
                        if name.trim().is_empty() {
                            format!("col{}", i + 1)
                        } else {
                            name
                        }
                    })
                    .collect(),
            );
            continue;
        }
        if fragments.len() >= MAX_TABLE_ROWS {
            errors.push(ExtractionErrorItem {
                scope: "row".into(),
                page: None,
                line: None,
                reason: format!("表格行数超过单次运行上限 {MAX_TABLE_ROWS}，其余行未抽取"),
            });
            break;
        }
        let columns = columns.clone().unwrap_or_default();
        push_row_fragment(
            &mut fragments,
            &sheet_name,
            (index + 1) as u32,
            &columns,
            row.iter().map(|cell| cell.to_string()).collect(),
        );
    }
    if columns.is_none() {
        errors.push(ExtractionErrorItem::document("电子表格缺表头行"));
    }
    (fragments, errors)
}

// ── 候选提议：共享 LLM 优先，未配置回退确定性规则（真实降级，显式可见） ─────────

/// 规则提议（确定性；正则只作用于**已抽取**的文本叶节点 — NO_REGEX_FOR_PARSING 边界内）。
/// 金额（货币前缀/元后缀）与日期（YYYY-MM-DD）两类模式；去重；有界。
pub fn propose_candidates_rule(fragments: &[FragmentDraft]) -> Vec<CandidateDraft> {
    use std::sync::LazyLock;
    static AMOUNT_RE: LazyLock<regex::Regex> = LazyLock::new(|| {
        regex::Regex::new(r"(?:CNY|USD|EUR|JPY|¥|￥|\$|€)\s*([0-9][0-9,]*(?:\.[0-9]+)?)|([0-9][0-9,]*(?:\.[0-9]+)?)\s*(?:元|圆)")
            .expect("金额模式合法")
    });
    static DATE_RE: LazyLock<regex::Regex> = LazyLock::new(|| {
        regex::Regex::new(r"\b([0-9]{4}-[0-9]{2}-[0-9]{2})\b").expect("日期模式合法")
    });

    let mut drafts: Vec<CandidateDraft> = Vec::new();
    let mut seen: std::collections::BTreeSet<String> = std::collections::BTreeSet::new();
    for (index, fragment) in fragments.iter().enumerate() {
        // 规则提议只面向自然语言文本片段（表格行走既有映射模板审批面，不重复提议）。
        if matches!(fragment.locator, SourceLocator::Table { .. }) {
            continue;
        }
        for captures in AMOUNT_RE.captures_iter(&fragment.text) {
            let raw = captures
                .get(1)
                .or_else(|| captures.get(2))
                .map(|m| m.as_str())
                .unwrap_or_default();
            if raw.is_empty() {
                continue;
            }
            let normalized = raw.replace(',', "");
            let key = format!("amount:{normalized}");
            if seen.insert(key) {
                let currency = detect_currency(&fragment.text);
                drafts.push(CandidateDraft {
                    proposed: serde_json::json!({
                        "kind": "amount",
                        "amountText": normalized,
                        "currency": currency,
                    }),
                    confidence: RULE_PROPOSER_CONFIDENCE,
                    proposer: RULE_PROPOSER.to_string(),
                    fragment_indexes: vec![index],
                    attribution: CandidateAttribution::Matched,
                });
            }
        }
        for captures in DATE_RE.captures_iter(&fragment.text) {
            let raw = captures.get(1).map(|m| m.as_str()).unwrap_or_default();
            let key = format!("date:{raw}");
            if seen.insert(key) {
                drafts.push(CandidateDraft {
                    proposed: serde_json::json!({ "kind": "date", "occurredOn": raw }),
                    confidence: RULE_PROPOSER_CONFIDENCE,
                    proposer: RULE_PROPOSER.to_string(),
                    fragment_indexes: vec![index],
                    attribution: CandidateAttribution::Matched,
                });
            }
        }
        if drafts.len() >= MAX_CANDIDATES_PER_RUN {
            break;
        }
    }
    drafts
}

/// 片段文本内的币种探测（金额模式前置词；缺省 CNY）。
fn detect_currency(text: &str) -> &'static str {
    if text.contains("USD") || text.contains('$') {
        "USD"
    } else if text.contains("EUR") || text.contains('€') {
        "EUR"
    } else if text.contains("JPY") {
        "JPY"
    } else {
        "CNY"
    }
}

/// LLM 提议结果（None = LLM 未配置，调用方回退规则提议并记录 `llmUnconfigured`）。
pub struct LlmProposal {
    pub drafts: Vec<CandidateDraft>,
    /// 提议器标识（`llm/<model>`）。
    pub proposer: String,
}

const CANDIDATE_SYSTEM_PROMPT: &str =
    "你是交易证据候选提取引擎。从给定的材料片段中提取可能的交易候选\
（金额、日期、当事方），仅输出 JSON，不要任何额外文字。\
输出结构：{\"candidates\": [{\"kind\": \"amount\"|\"date\"|\"party\", \
\"amountText\": 金额数字文本（kind=amount 时）, \"currency\": 币种代码, \
\"occurredOn\": YYYY-MM-DD（kind=date 时）, \"party\": 当事方名称（kind=party 时）, \
\"confidence\": 0 到 1 的数字}]}。\
只提取片段中明确出现的信息，禁止编造；无法判断的字段输出 null。";

/// LLM 候选提议（共享 LLM 唯一装配入口 `llm::assist::load_llm_service`）。
/// 未配置 ⇒ Ok(None)（真实降级，不伪造）；调用/解析失败 ⇒ Err（显式错误项）。
pub async fn propose_candidates_llm(
    pool: &sqlx::PgPool,
    fragments: &[FragmentDraft],
) -> Result<Option<LlmProposal>, AliothError> {
    let service = match llm::assist::load_llm_service(pool).await {
        Ok(service) => service,
        Err(err) => {
            if llm::assist::is_unconfigured(&err) {
                return Ok(None);
            }
            return Err(AliothError::Internal(format!(
                "LLM 装配失败：{}",
                llm::assist::visible_message(&err)
            )));
        }
    };
    // 片段文本有界拼接（LLM 上下文预算；片段本身已 4k 上限）。
    let mut prompt = String::from("材料片段：\n");
    let mut budget = 8_000usize;
    for (index, fragment) in fragments.iter().enumerate() {
        if budget == 0 {
            break;
        }
        let take = fragment.text.chars().count().min(budget);
        let piece: String = fragment.text.chars().take(take).collect();
        prompt.push_str(&format!("[片段 {index}] {piece}\n"));
        budget -= take;
    }
    let raw = service
        .generate_with_system_preamble_for_role(
            llm::ModelRole::Task,
            Some(CANDIDATE_SYSTEM_PROMPT),
            &prompt,
            None,
            None,
            None,
            Some("json_object"),
        )
        .await
        .map_err(|e| AliothError::Internal(format!("LLM 候选提议调用失败：{e}")))?;
    let drafts = parse_llm_candidates(&raw, fragments)?;
    let proposer = format!("llm/{}", service.config().model);
    Ok(Some(LlmProposal { drafts, proposer }))
}

/// LLM 输出解析（直接 JSON；失败剥 ```json 围栏重试 — doc-recognition 同口径）。
/// 归因 = 候选值在片段文本中的真实出现（数值归一化：去千分位；文本 trim + 大小写不敏感）；
/// 零命中/无值候选回退全片段并标 `attribution=fallback`（显式可见，不冒充命中）。
fn parse_llm_candidates(
    raw: &str,
    fragments: &[FragmentDraft],
) -> Result<Vec<CandidateDraft>, AliothError> {
    let trimmed = raw.trim();
    let candidate_json = trimmed
        .strip_prefix("```json")
        .or_else(|| trimmed.strip_prefix("```"))
        .and_then(|s| s.strip_suffix("```"))
        .map(str::trim)
        .unwrap_or(trimmed);
    let parsed: serde_json::Value = serde_json::from_str(candidate_json)
        .map_err(|e| AliothError::Internal(format!("LLM 候选提议输出非 JSON：{e}")))?;
    let mut drafts = Vec::new();
    let items = parsed
        .get("candidates")
        .and_then(|c| c.as_array())
        .cloned()
        .unwrap_or_default();
    // 片段文本归一化（去千分位 + 小写；单次预计算）。
    let haystacks: Vec<String> = fragments
        .iter()
        .map(|f| normalize_attribution_text(&f.text))
        .collect();
    for item in items.into_iter().take(MAX_CANDIDATES_PER_RUN) {
        let object = match item.as_object() {
            Some(object) => object,
            None => continue,
        };
        let kind = object
            .get("kind")
            .and_then(|k| k.as_str())
            .unwrap_or_default();
        if kind.is_empty() {
            continue;
        }
        let confidence = object
            .get("confidence")
            .and_then(|c| c.as_f64())
            .unwrap_or(RULE_PROPOSER_CONFIDENCE)
            .clamp(0.0, 1.0);
        // 候选值真值匹配：对象叶子值（排除 kind/confidence 元字段）任一命中即计入。
        let needles = candidate_needles(object);
        let mut fragment_indexes: Vec<usize> = Vec::new();
        for (index, haystack) in haystacks.iter().enumerate() {
            if needles
                .iter()
                .any(|needle| !needle.is_empty() && haystack.contains(needle.as_str()))
            {
                fragment_indexes.push(index);
            }
        }
        let (fragment_indexes, attribution) = if !fragment_indexes.is_empty() {
            (fragment_indexes, CandidateAttribution::Matched)
        } else if !fragments.is_empty() {
            (
                (0..fragments.len()).collect(),
                CandidateAttribution::Fallback,
            )
        } else {
            (Vec::new(), CandidateAttribution::Fallback)
        };
        drafts.push(CandidateDraft {
            proposed: serde_json::Value::Object(object.clone()),
            confidence,
            proposer: String::new(), // 由调用方统一填 llm/<model>
            fragment_indexes,
            attribution,
        });
    }
    Ok(drafts)
}

/// 归一化匹配文本：去千分位分隔符 + 小写（数值/日期/文本统一口径）。
fn normalize_attribution_text(raw: &str) -> String {
    raw.replace(',', "").to_lowercase()
}

/// 提取候选对象的值匹配串（叶子字符串/数值；排除 kind/confidence 元字段）。
/// 数值序列化去尾零（`1500.0` → `1500`）；短于 2 字符的值跳过（避免噪声命中）。
fn candidate_needles(object: &serde_json::Map<String, serde_json::Value>) -> Vec<String> {
    let mut needles = Vec::new();
    for (key, value) in object {
        if key == "kind" || key == "confidence" {
            continue;
        }
        let raw = match value {
            serde_json::Value::String(text) => text.trim().to_string(),
            serde_json::Value::Number(number) => {
                if let Some(i) = number.as_i64() {
                    i.to_string()
                } else if let Some(f) = number.as_f64() {
                    let mut text = format!("{f}");
                    if text.contains('.') {
                        while text.ends_with('0') {
                            text.pop();
                        }
                        if text.ends_with('.') {
                            text.pop();
                        }
                    }
                    text
                } else {
                    continue;
                }
            }
            _ => continue,
        };
        if raw.chars().count() < 2 {
            continue;
        }
        needles.push(normalize_attribution_text(&raw));
    }
    needles
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 字符区间按字符计数：中文文本的偏移必须回指原文切片（字符语义，非字节）。
    #[test]
    fn text_fragments_char_ranges_are_char_based() {
        let body = "对账单 2026-03-15\n付款金额 CNY 1,500.00 已清算\n备注：无";
        let (fragments, errors) = extract_text_fragments(body.as_bytes()).expect("解析成功");
        assert!(errors.is_empty(), "{errors:?}");
        assert_eq!(fragments.len(), 3);
        let chars: Vec<char> = body.chars().collect();
        for (index, fragment) in fragments.iter().enumerate() {
            let SourceLocator::Text {
                line,
                line_end,
                char_start,
                char_end,
            } = fragment.locator
            else {
                panic!("text 变体: {:?}", fragment.locator);
            };
            assert_eq!(line, (index + 1) as u32);
            assert_eq!(line_end, line);
            let sliced: String = chars[char_start..char_end].iter().collect();
            assert_eq!(sliced, fragment.text, "片段 {index} 区间回指失败");
        }
    }

    /// CRLF 输入：`\r\n` 记 2 字符，后续行的 charStart/charEnd 不漂移，
    /// 且区间回指**原始**（未归一化）文档切片。
    #[test]
    fn text_fragments_crlf_offsets_reach_original_slices() {
        let body = "对账单 2026-03-15\r\n付款金额 CNY 1,500.00 已清算\r\n备注：无\r\n";
        let (fragments, errors) = extract_text_fragments(body.as_bytes()).expect("解析成功");
        assert!(errors.is_empty(), "{errors:?}");
        assert_eq!(fragments.len(), 3, "三行各一片段: {fragments:?}");
        let chars: Vec<char> = body.chars().collect();
        for (index, fragment) in fragments.iter().enumerate() {
            let SourceLocator::Text {
                line,
                char_start,
                char_end,
                ..
            } = fragment.locator
            else {
                panic!("text 变体: {:?}", fragment.locator);
            };
            assert_eq!(line, (index + 1) as u32);
            let sliced: String = chars[char_start..char_end].iter().collect();
            assert_eq!(
                sliced, fragment.text,
                "CRLF 片段 {index} 区间 MUST 回指原文切片（无逐行 +1 漂移）: {fragment:?}"
            );
        }
        // 首个偏移从 0 起、行 2 起点越过行 1 的 `\r\n`（+2 而非 +1）。
        let SourceLocator::Text {
            char_start: line2_start,
            ..
        } = fragments[1].locator
        else {
            panic!("text 变体");
        };
        assert_eq!(
            line2_start,
            "对账单 2026-03-15\r\n".chars().count(),
            "行 1 终止符计 2 字符"
        );
    }

    /// 混合行终止符（LF / CRLF / 空行 / 无尾换行）：偏移全部回指原文。
    #[test]
    fn text_fragments_mixed_line_endings_reach_original_slices() {
        let body = "first CNY 1.00\nsecond 2026-01-02\r\n\r\nlast line";
        let (fragments, errors) = extract_text_fragments(body.as_bytes()).expect("解析成功");
        assert!(errors.is_empty(), "{errors:?}");
        assert_eq!(
            fragments.len(),
            3,
            "空行不产片段（LF+CRLF+空行+无尾换行）: {fragments:?}"
        );
        let chars: Vec<char> = body.chars().collect();
        for fragment in &fragments {
            let SourceLocator::Text {
                char_start,
                char_end,
                ..
            } = fragment.locator
            else {
                panic!("text 变体");
            };
            let sliced: String = chars[char_start..char_end].iter().collect();
            assert_eq!(
                sliced, fragment.text,
                "混合终止符区间回指失败: {fragment:?}"
            );
        }
    }

    /// 最小合法 PDF（N 页；xref 偏移程序化计算）— 页码 + 字符区间与全文一致性。
    #[test]
    fn pdf_fragments_carry_pages_and_char_ranges() {
        let pages = ["First page total CNY 500.00", "Second page 2026-04-01"];
        let bytes = build_pdf(&pages);
        let outcome = extract_pdf_fragments(&bytes).expect("解析成功");
        let (fragments, errors, full, scanned_pages) = (
            outcome.fragments,
            outcome.errors,
            outcome.full,
            outcome.scanned_pages,
        );
        assert!(
            scanned_pages.is_empty(),
            "文本层 PDF 无扫描页: {scanned_pages:?}"
        );
        assert!(
            errors.iter().all(|e| e.scope != "document"),
            "合法文本层 PDF MUST 无 document 级错误: {errors:?}"
        );
        assert!(
            fragments.len() >= 2,
            "两页 MUST 至少两个片段: {fragments:?}"
        );
        let full_chars: Vec<char> = full.chars().collect();
        let mut seen_pages = Vec::new();
        for fragment in &fragments {
            let SourceLocator::Pdf {
                page,
                char_start,
                char_end,
                truncated,
            } = fragment.locator
            else {
                panic!("pdf 变体");
            };
            assert!(page >= 1);
            assert!(
                truncated == (fragment.text.chars().count() > FRAGMENT_TEXT_MAX_CHARS)
                    || !truncated
            );
            let sliced: String = full_chars[char_start..char_end].iter().collect();
            assert_eq!(sliced, fragment.text, "页 {page} 区间 MUST 回指全文切片");
            seen_pages.push(page);
        }
        seen_pages.sort_unstable();
        seen_pages.dedup();
        assert!(seen_pages.len() >= 2, "页码 MUST 覆盖两页: {seen_pages:?}");
    }

    /// 扫描件（无文本层）⇒ 显式错误（不静默当空片段）。
    #[test]
    fn scanned_pdf_is_visible_error() {
        let err = extract_pdf_fragments(b"not a pdf").unwrap_err();
        assert!(err.to_string().contains("PDF"), "{err}");
    }

    #[test]
    fn scanned_pdf_pages_rasterize_to_png() {
        if Command::new("pdftoppm").arg("-v").output().is_err() {
            return;
        }
        let bytes = build_pdf(&["第一页", "第二页"]);
        let pages = render_pdf_pages(&bytes, 72).expect("栅格化 MUST 成功");
        assert_eq!(pages.len(), 2, "两页 PDF ⇒ 两页 PNG");
        for (page, png) in pages {
            assert!(page >= 1, "页码从 1 起");
            assert!(png.starts_with(&[0x89, b'P', b'N', b'G']), "PNG magic");
        }
    }

    #[test]
    fn pdf_page_ocr_remaps_page_and_errors() {
        let fragment = FragmentDraft {
            locator: SourceLocator::Ocr {
                page: 1,
                region: None,
                confidence: None,
            },
            text: "text".into(),
            truncated: false,
            extractor: "ocr-sidecar",
            columns: Vec::new(),
        };
        let (fragments, errors) = pdf_page_fragments(
            3,
            vec![fragment],
            vec![ExtractionErrorItem::document("bad page")],
        );
        assert_eq!(fragments.len(), 1);
        assert!(matches!(
            fragments[0].locator,
            SourceLocator::Ocr { page: 3, .. }
        ));
        assert_eq!(errors[0].page, Some(3));
        assert!(errors[0].reason.contains("PDF 页 3"));
    }

    /// 混合扫描 PDF：空文本页计入 scanned_pages，文本页正常成片段，无「v1 未提供」错误残留。
    #[test]
    fn mixed_pdf_reports_scanned_pages_without_stale_error() {
        let bytes = build_pdf(&["第一页 CNY 500.00", "", "第三页 2026-04-01"]);
        let outcome = extract_pdf_fragments(&bytes).expect("解析成功");
        let (fragments, errors, scanned_pages) =
            (outcome.fragments, outcome.errors, outcome.scanned_pages);
        assert_eq!(scanned_pages, vec![2], "空文本页 MUST 计入 scanned_pages");
        assert!(
            errors.is_empty(),
            "扫描页错误由编排层 OCR 回退后落（此处不预落）: {errors:?}"
        );
        assert!(
            fragments.iter().all(|f| fragment_page(f) != 2),
            "扫描页此处无片段（编排层负责 OCR 回退）"
        );
        let pages: Vec<u32> = fragments.iter().map(fragment_page).collect();
        assert!(pages.contains(&1) && pages.contains(&3), "{pages:?}");
    }

    /// 全文本页 PDF：scanned_pages 为空；fragment_page 保持页序键语义。
    #[test]
    fn fragment_page_keys_pdf_and_ocr_locators() {
        let pdf = FragmentDraft {
            locator: SourceLocator::Pdf {
                page: 4,
                char_start: 0,
                char_end: 5,
                truncated: false,
            },
            text: "x".into(),
            truncated: false,
            extractor: PDF_PARSER_FULLTEXT,
            columns: Vec::new(),
        };
        let ocr = FragmentDraft {
            locator: SourceLocator::Ocr {
                page: 7,
                region: None,
                confidence: Some(0.9),
            },
            text: "y".into(),
            truncated: false,
            extractor: "ocr-sidecar",
            columns: Vec::new(),
        };
        let text = FragmentDraft {
            locator: SourceLocator::Text {
                line: 1,
                line_end: 1,
                char_start: 0,
                char_end: 1,
            },
            text: "z".into(),
            truncated: false,
            extractor: TEXT_PARSER,
            columns: Vec::new(),
        };
        assert_eq!(fragment_page(&pdf), 4);
        assert_eq!(fragment_page(&ocr), 7);
        assert_eq!(fragment_page(&text), u32::MAX);
    }

    /// LLM 候选归因：值命中片段子集（千分位归一）；零命中回退全片段并标 fallback。
    #[test]
    fn llm_candidate_attribution_matches_real_fragments() {
        let fragments = vec![
            FragmentDraft {
                locator: SourceLocator::Text {
                    line: 1,
                    line_end: 1,
                    char_start: 0,
                    char_end: 30,
                },
                text: "对账单付款 CNY 1,500.00".into(),
                truncated: false,
                extractor: TEXT_PARSER,
                columns: Vec::new(),
            },
            FragmentDraft {
                locator: SourceLocator::Text {
                    line: 2,
                    line_end: 2,
                    char_start: 0,
                    char_end: 20,
                },
                text: "合同编号 HT-2026-77".into(),
                truncated: false,
                extractor: TEXT_PARSER,
                columns: Vec::new(),
            },
        ];
        let raw = serde_json::json!({
            "candidates": [
                { "kind": "amount", "amountText": "1500.00", "currency": "CNY", "confidence": 0.9 },
                { "kind": "party", "party": "不存在的主体名称", "confidence": 0.7 }
            ]
        })
        .to_string();
        let drafts = parse_llm_candidates(&raw, &fragments).expect("解析成功");
        assert_eq!(drafts.len(), 2);
        assert_eq!(
            drafts[0].fragment_indexes,
            vec![0],
            "金额命中第 0 片段（千分位归一）"
        );
        assert_eq!(drafts[0].attribution, CandidateAttribution::Matched);
        assert_eq!(drafts[1].fragment_indexes, vec![0, 1], "零命中回退全片段");
        assert_eq!(drafts[1].attribution, CandidateAttribution::Fallback);
    }

    /// LLM 候选归因：无值候选（仅 kind/confidence）同样回退全片段 + fallback 标记。
    #[test]
    fn llm_candidate_without_values_falls_back() {
        let fragments = vec![FragmentDraft {
            locator: SourceLocator::Text {
                line: 1,
                line_end: 1,
                char_start: 0,
                char_end: 5,
            },
            text: "hello".into(),
            truncated: false,
            extractor: TEXT_PARSER,
            columns: Vec::new(),
        }];
        let raw = r#"{"candidates":[{"kind":"relation","confidence":0.5}]}"#;
        let drafts = parse_llm_candidates(raw, &fragments).expect("解析成功");
        assert_eq!(drafts.len(), 1);
        assert_eq!(drafts[0].fragment_indexes, vec![0]);
        assert_eq!(drafts[0].attribution, CandidateAttribution::Fallback);
    }

    /// 规则提议：金额 + 日期两类；表格行不重复提议；置信度 = 规则值（低于阈值）。
    #[test]
    fn rule_proposer_finds_amount_and_date_skips_table() {
        let fragments = vec![
            FragmentDraft {
                locator: SourceLocator::Text {
                    line: 1,
                    line_end: 1,
                    char_start: 0,
                    char_end: 20,
                },
                text: "付款金额 CNY 1,500.00 于 2026-03-15 支付".into(),
                truncated: false,
                extractor: TEXT_PARSER,
                columns: Vec::new(),
            },
            FragmentDraft {
                locator: SourceLocator::Table {
                    sheet: "csv".into(),
                    row: 2,
                    columns: vec!["amount".into()],
                    json_pointer: "/rows/2".into(),
                },
                text: r#"{"amount":"9,999.00"}"#.into(),
                truncated: false,
                extractor: TABLE_PARSER,
                columns: vec!["amount".into()],
            },
        ];
        let drafts = propose_candidates_rule(&fragments);
        let kinds: Vec<&str> = drafts
            .iter()
            .map(|d| d.proposed["kind"].as_str().unwrap_or_default())
            .collect();
        assert!(kinds.contains(&"amount"), "{kinds:?}");
        assert!(kinds.contains(&"date"), "{kinds:?}");
        for draft in &drafts {
            assert_eq!(draft.confidence, RULE_PROPOSER_CONFIDENCE);
            assert_eq!(draft.proposer, RULE_PROPOSER);
            assert!(
                draft.confidence < LOW_CONFIDENCE_THRESHOLD,
                "规则提议 MUST 低于人工确认阈值（reviewRequired）"
            );
        }
        let amounts: Vec<String> = drafts
            .iter()
            .filter(|d| d.proposed["kind"] == "amount")
            .map(|d| {
                d.proposed["amountText"]
                    .as_str()
                    .unwrap_or_default()
                    .to_string()
            })
            .collect();
        assert_eq!(
            amounts,
            vec!["1500.00"],
            "表格行 MUST NOT 重复提议，千分位归一: {amounts:?}"
        );
    }

    /// 来源类别判别（扩展名优先，media type 兜底；白名单外 None）。
    #[test]
    fn source_kind_resolution() {
        assert_eq!(
            SourceKind::resolve("application/pdf", "a.pdf"),
            Some(SourceKind::Pdf)
        );
        assert_eq!(
            SourceKind::resolve("image/png", "b.png"),
            Some(SourceKind::Ocr)
        );
        assert_eq!(
            SourceKind::resolve("text/csv", "c.csv"),
            Some(SourceKind::Table)
        );
        assert_eq!(SourceKind::resolve("", "d.jsonl"), Some(SourceKind::Table));
        assert_eq!(
            SourceKind::resolve("text/plain", "e.txt"),
            Some(SourceKind::Text)
        );
        assert_eq!(
            SourceKind::resolve(
                "application/vnd.openxmlformats-officedocument.wordprocessingml.document",
                "g.docx"
            ),
            Some(SourceKind::Docx)
        );
        assert_eq!(
            SourceKind::resolve("application/octet-stream", "f.bin"),
            None
        );
    }

    fn docx_xml(body: &str) -> String {
        format!(
            "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\
             <w:document xmlns:w=\"http://schemas.openxmlformats.org/wordprocessingml/2006/main\">\
             <w:body>{body}</w:body></w:document>"
        )
    }

    fn build_docx(body: &str, media: &[(&str, &[u8])]) -> Vec<u8> {
        use std::io::Write;
        let mut writer = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
        let options = zip::write::SimpleFileOptions::default();
        writer.start_file("word/document.xml", options).unwrap();
        writer.write_all(docx_xml(body).as_bytes()).unwrap();
        for (name, bytes) in media {
            writer.start_file(*name, options).unwrap();
            writer.write_all(bytes).unwrap();
        }
        writer.finish().unwrap().into_inner()
    }

    #[test]
    fn docx_text_fragments_keep_paragraph_ranges() {
        let body = "<w:p><w:r><w:t>第一段</w:t></w:r></w:p>\
                    <w:p><w:r><w:t>第二段</w:t></w:r></w:p>";
        let parts = extract_docx_parts(&build_docx(body, &[])).expect("DOCX 解析成功");
        assert_eq!(parts.text_fragments.len(), 2);
        assert!(parts.media.is_empty());
        assert!(parts.errors.is_empty(), "{:?}", parts.errors);
        assert_eq!(parts.text_fragments[0].text, "第一段");
        assert_eq!(parts.text_fragments[1].text, "第二段");
        match &parts.text_fragments[0].locator {
            SourceLocator::Docx {
                paragraph,
                char_start,
                char_end,
                image_index,
            } => {
                assert_eq!(*paragraph, Some(1));
                assert_eq!(*char_start, 0);
                assert_eq!(*char_end, 3);
                assert!(image_index.is_none());
            }
            other => panic!("期望 docx 定位器：{other:?}"),
        }
        match &parts.text_fragments[1].locator {
            SourceLocator::Docx {
                paragraph,
                char_start,
                char_end,
                ..
            } => {
                assert_eq!(*paragraph, Some(2));
                assert_eq!(*char_start, 4);
                assert_eq!(*char_end, 7);
            }
            other => panic!("期望 docx 定位器：{other:?}"),
        }
    }

    #[test]
    fn docx_image_only_yields_media_not_empty_success() {
        let bytes = build_docx("<w:p/>", &[("word/media/image1.png", b"not-decoded-here")]);
        let parts = extract_docx_parts(&bytes).expect("DOCX 解析成功");
        assert!(parts.text_fragments.is_empty());
        assert_eq!(parts.media.len(), 1);
        assert_eq!(parts.media[0].index, 1);
        assert_eq!(parts.media[0].mime, "image/png");
        assert!(parts.errors.is_empty(), "{:?}", parts.errors);
    }

    #[test]
    fn corrupt_docx_is_explicit_bad_request() {
        let err = extract_docx_parts(b"not a docx").unwrap_err();
        assert!(matches!(err, AliothError::BadRequest(_)), "{err:?}");
    }

    #[test]
    fn docx_missing_document_xml_with_media_is_error() {
        use std::io::Write;
        let mut writer = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
        let options = zip::write::SimpleFileOptions::default();
        writer.start_file("word/media/image1.png", options).unwrap();
        writer.write_all(b"png").unwrap();
        let bytes = writer.finish().unwrap().into_inner();

        let parts = extract_docx_parts(&bytes).expect("zip 可打开");
        assert!(parts.text_fragments.is_empty());
        assert!(
            parts.media.is_empty(),
            "缺 document.xml MUST 不进媒体路径: {parts:?}"
        );
        assert!(
            parts
                .errors
                .iter()
                .any(|error| error.reason.contains("word/document.xml")),
            "缺 document.xml MUST 显式报错: {:?}",
            parts.errors
        );
    }

    #[test]
    fn docx_ocr_fragments_remap_to_image_index() {
        let ocr = vec![FragmentDraft {
            locator: SourceLocator::Ocr {
                page: 1,
                region: None,
                confidence: Some(0.91),
            },
            text: "abc".into(),
            truncated: false,
            extractor: "ocr-sidecar",
            columns: Vec::new(),
        }];
        let mapped = docx_image_fragments(3, ocr);
        assert_eq!(mapped.len(), 1);
        match &mapped[0].locator {
            SourceLocator::Docx {
                paragraph,
                char_start,
                char_end,
                image_index,
            } => {
                assert!(paragraph.is_none());
                assert_eq!(*char_start, 0);
                assert_eq!(*char_end, 3);
                assert_eq!(*image_index, Some(3));
            }
            other => panic!("期望 docx 图片定位器：{other:?}"),
        }
    }

    /// 测试/单测共用的最小 PDF 组装器（与 tests/extraction_review_test.rs 同形）。
    pub(crate) fn build_pdf(page_texts: &[&str]) -> Vec<u8> {
        let n = page_texts.len();
        let mut objects: Vec<String> = Vec::new();
        objects.push("<< /Type /Catalog /Pages 2 0 R >>".to_string());
        let kids: Vec<String> = (0..n).map(|i| format!("{} 0 R", 3 + i)).collect();
        objects.push(format!(
            "<< /Type /Pages /Kids [{}] /Count {n} >>",
            kids.join(" ")
        ));
        for _ in 0..n {
            objects.push(String::new());
        }
        let font_id = 3 + n;
        objects.push("<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>".to_string());
        for (index, text) in page_texts.iter().enumerate() {
            let content_id = 4 + n + index;
            let stream = format!("BT /F1 14 Tf 72 720 Td ({text}) Tj ET");
            objects[2 + index] = format!(
                "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Contents {content_id} 0 R /Resources << /Font << /F1 {font_id} 0 R >> >> >>"
            );
            objects.push(format!(
                "<< /Length {} >>\nstream\n{}\nendstream",
                stream.len(),
                stream
            ));
        }
        let mut out = String::from("%PDF-1.4\n");
        let mut offsets: Vec<usize> = Vec::new();
        for (index, body) in objects.iter().enumerate() {
            offsets.push(out.len());
            out.push_str(&format!("{} 0 obj\n{}\nendobj\n", index + 1, body));
        }
        let xref_at = out.len();
        out.push_str(&format!("xref\n0 {}\n", objects.len() + 1));
        out.push_str("0000000000 65535 f \n");
        for offset in &offsets {
            out.push_str(&format!("{offset:010} 00000 n \n"));
        }
        out.push_str(&format!(
            "trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{}\n%%EOF\n",
            objects.len() + 1,
            xref_at
        ));
        out.into_bytes()
    }
}

#[cfg(test)]
mod sanitize_tests {
    use super::sanitize_db_text;

    #[test]
    fn nul_bytes_are_stripped_only_when_present() {
        assert_eq!(sanitize_db_text("对账单\0金额"), "对账单金额");
        assert_eq!(sanitize_db_text("正常文本"), "正常文本");
        // 无 NUL ⇒ 借用零拷贝（同引用指针）
        let clean = "clean";
        assert!(matches!(
            sanitize_db_text(clean),
            std::borrow::Cow::Borrowed("clean")
        ));
    }
}
