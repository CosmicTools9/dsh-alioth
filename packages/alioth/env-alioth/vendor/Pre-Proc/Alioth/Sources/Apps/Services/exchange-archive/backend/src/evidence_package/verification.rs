//! 核验实现：标准 ZIP 解析 + manifest/custody/回执比对。
//!
//! 复用约定（Task 9 生成器必须复用同一 `content_digest` 与 manifest 结构）：
//! 成员按 UTF-8 路径字节序排序；每个成员依次进入长度前缀的 `path`、`kind`、
//! `mediaType`（缺省 `-`）与内容字节；摘要域分隔符为 `cta-evidence-content/v1\n`。

use std::collections::{HashMap, HashSet};
use std::io::{Cursor, Read};

use chrono::DateTime as ChronoDateTime;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use zip::{CompressionMethod, DateTime as ZipDateTime, ZipArchive};

/// 证据包逻辑格式标识。
pub const FORMAT_VERSION: &str = "cta-evidence-package/v1";
/// `contentDigest` 域分隔符（纳入摘要，避免与成员摘要混用）。
const CONTENT_DIGEST_DOMAIN: &[u8] = b"cta-evidence-content/v1\n";
/// 生成器固定的条目权限（仅权限位）。
const FIXED_UNIX_MODE: u32 = 0o600;
/// 单成员解压上限（防御 ZIP 炸弹；CLI 已把整包读入内存）。
const MAX_MEMBER_BYTES: u64 = 1 << 30;
/// manifest 必需成员（`cta-evidence-package/v1` 逻辑格式）。
const REQUIRED_MEMBERS: [&str; 3] = ["custody.jsonl", "report.html", "verification.json"];
/// 内容哈希承载者自身，不进入 `contentDigest`。
const MANIFEST_PATH: &str = "manifest.json";
/// POSIX 文件类型位（ZIP `external attributes` 高 16 位 = Unix 模式）。
const S_IFMT: u32 = 0o170_000;
const S_IFREG: u32 = 0o100_000;
/// ZIP `version made by` 高位：3 = Unix。
const SYSTEM_UNIX: u16 = 3;

// ── 数据结构 ───────────────────────────────────────────────────────────────

/// 下载/封存回执（JSON）。包号、版本与双哈希用于与包内重建值比对。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Receipt {
    pub format: String,
    pub package_id: String,
    pub version: u32,
    pub content_digest: String,
    pub package_digest: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub generator_version: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sealed_at: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sealed_by: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub classification: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub share_policy: Option<String>,
}

impl Receipt {
    /// 解析回执 JSON 并校验必需字段形状（格式、包号、版本、64 位小写十六进制哈希）。
    pub fn from_json_bytes(bytes: &[u8]) -> Result<Self, String> {
        let receipt: Self =
            serde_json::from_slice(bytes).map_err(|error| format!("回执不是合法 JSON：{error}"))?;
        if receipt.format != FORMAT_VERSION {
            return Err(format!(
                "回执格式 {} 不受支持（期望 {FORMAT_VERSION}）",
                receipt.format
            ));
        }
        if receipt.package_id.trim().is_empty() {
            return Err("回执缺少 packageId".to_string());
        }
        if receipt.version == 0 {
            return Err("回执 version 必须 >= 1".to_string());
        }
        for (field, value) in [
            ("contentDigest", &receipt.content_digest),
            ("packageDigest", &receipt.package_digest),
        ] {
            if !is_sha256_hex(value) {
                return Err(format!("回执 {field} 不是 64 位十六进制 SHA-256"));
            }
        }
        Ok(receipt)
    }
}

/// 包内 manifest 成员声明。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PackageMember {
    pub path: String,
    pub kind: String,
    pub size: u64,
    pub sha256: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub media_type: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_ref: Option<String>,
}

/// 包内 `manifest.json`。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PackageManifest {
    pub format: String,
    pub package_id: String,
    pub case_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub selection_id: Option<String>,
    pub version: u32,
    pub generator_version: String,
    pub classification: String,
    pub share_policy: String,
    pub created_at: String,
    pub created_by: String,
    pub content_digest: String,
    pub members: Vec<PackageMember>,
}

/// 包内 `custody.jsonl` 单条追加式保管记录。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CustodyRecord {
    pub seq: u64,
    pub at: String,
    pub action: String,
    pub actor: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub evidence_ref: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

/// 规范化内容摘要输入（`manifest.json` 除外）。
#[derive(Debug, Clone, Copy)]
pub struct DigestMember<'a> {
    pub path: &'a str,
    pub kind: &'a str,
    pub media_type: Option<&'a str>,
    pub content: &'a [u8],
}

/// 核验结论。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VerificationStatus {
    /// 包内自洽且回执双哈希/包号/版本全部匹配。
    Verified,
    /// 无回执的包内一致结论；不构成来源可信声明。
    InternalConsistent,
    /// 任一核验项失败或输入/格式错误。
    Failed,
}

impl VerificationStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Verified => "verified",
            Self::InternalConsistent => "internal-consistent",
            Self::Failed => "failed",
        }
    }
}

/// 单条核验问题。`code` 前缀 `input.` 表示输入/格式错误（CLI 退出码 2）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VerificationIssue {
    pub code: String,
    pub member: Option<String>,
    pub message: String,
}

impl VerificationIssue {
    fn new(code: &str, member: Option<&str>, message: impl Into<String>) -> Self {
        Self {
            code: code.to_string(),
            member: member.map(str::to_string),
            message: message.into(),
        }
    }

    /// 输入/格式错误（不是包内容核验失败）。
    pub fn is_input_error(&self) -> bool {
        self.code.starts_with("input.")
    }
}

/// 核验报告。`trusted_origin` 仅在 `Verified` 时为真。
#[derive(Debug, Clone)]
pub struct VerificationReport {
    pub status: VerificationStatus,
    pub package_id: Option<String>,
    pub version: Option<u32>,
    /// 由成员重建的 `contentDigest`；成员不可读/缺失时为 `None`。
    pub content_digest: Option<String>,
    /// 实际 ZIP 字节的 SHA-256。
    pub package_digest: String,
    pub members_checked: usize,
    pub receipt_present: bool,
    /// `None` = 未提供回执；`Some(false)` = 提供了但不匹配。
    pub receipt_matched: Option<bool>,
    pub trusted_origin: bool,
    pub issues: Vec<VerificationIssue>,
}

impl VerificationReport {
    fn base(package_digest: String, receipt_present: bool) -> Self {
        Self {
            status: VerificationStatus::Failed,
            package_id: None,
            version: None,
            content_digest: None,
            package_digest,
            members_checked: 0,
            receipt_present,
            receipt_matched: None,
            trusted_origin: false,
            issues: Vec::new(),
        }
    }

    fn push(&mut self, code: &str, member: Option<&str>, message: impl Into<String>) {
        self.issues
            .push(VerificationIssue::new(code, member, message));
    }

    /// 是否包含输入/格式错误（CLI 退出码 2 面）。
    pub fn has_input_error(&self) -> bool {
        self.issues.iter().any(VerificationIssue::is_input_error)
    }
}

// ── 内容摘要 ───────────────────────────────────────────────────────────────

/// 计算规范化内容摘要：域分隔符 + 按路径字节序排序的
/// `path`/`kind`/`mediaType`（缺省 `-`）/内容字节，每段长度前缀（u64 小端）。
pub fn content_digest(members: &[DigestMember<'_>]) -> String {
    let mut ordered: Vec<&DigestMember<'_>> = members.iter().collect();
    ordered.sort_by(|left, right| left.path.as_bytes().cmp(right.path.as_bytes()));

    let mut hasher = Sha256::new();
    hasher.update(CONTENT_DIGEST_DOMAIN);
    for member in ordered {
        update_len_prefixed(&mut hasher, member.path.as_bytes());
        update_len_prefixed(&mut hasher, member.kind.as_bytes());
        update_len_prefixed(&mut hasher, member.media_type.unwrap_or("-").as_bytes());
        update_len_prefixed(&mut hasher, member.content);
    }
    hex::encode(hasher.finalize())
}

fn update_len_prefixed(hasher: &mut Sha256, bytes: &[u8]) {
    hasher.update((bytes.len() as u64).to_le_bytes());
    hasher.update(bytes);
}

fn sha256_hex(bytes: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    hex::encode(hasher.finalize())
}

fn is_sha256_hex(value: &str) -> bool {
    value.len() == 64 && value.as_bytes().iter().all(u8::is_ascii_hexdigit)
}

// ── 路径安全 ───────────────────────────────────────────────────────────────

/// 安全相对路径：非空、UTF-8、无控制字符/反斜杠、非绝对/盘符、无 `.`/`..`/空段。
fn unsafe_path_reason(path: &str) -> Option<String> {
    if path.is_empty() {
        return Some("路径为空".to_string());
    }
    if path.len() > 1024 {
        return Some("路径超过 1024 字节".to_string());
    }
    if path.contains('\\') {
        return Some("路径包含反斜杠".to_string());
    }
    if path.starts_with('/') {
        return Some("路径为绝对路径".to_string());
    }
    if path
        .as_bytes()
        .iter()
        .any(|byte| *byte < 0x20 || *byte == 0x7f)
    {
        return Some("路径包含控制字符".to_string());
    }
    let bytes = path.as_bytes();
    if bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
        return Some("路径带 Windows 盘符".to_string());
    }
    for segment in path.split('/') {
        if segment.is_empty() {
            return Some("路径包含空段（重复或首尾分隔符）".to_string());
        }
        if segment == "." || segment == ".." {
            return Some(format!("路径包含危险段 `{segment}`"));
        }
    }
    None
}

// ── ZIP 扫描 ───────────────────────────────────────────────────────────────

const EOCD_SIGNATURE: u32 = 0x0605_4b50;
const CENTRAL_HEADER_SIGNATURE: u32 = 0x0201_4b50;
const EOCD_LEN: usize = 22;
const CENTRAL_HEADER_LEN: usize = 46;

struct ScannedEntry {
    name: String,
    content: Option<Vec<u8>>,
    declared_size: u64,
}

/// 生成器固定的 ZIP 条目时间戳（DOS 1980-01-01 00:00:00）。
fn fixed_entry_timestamp() -> ZipDateTime {
    ZipDateTime::default()
}

/// 中央目录条目：原始名称、宿主系统与外部属性。
///
/// 名称去重/重名/路径安全/文件类型必须在读取器（会按名称静默去重）之前
/// 从中央目录层判定，否则被遮蔽的恶意条目不可见。
struct CentralEntry {
    name: Vec<u8>,
    version_made_by: u16,
    external_attributes: u32,
}

impl CentralEntry {
    /// ZIP `external attributes` 高 16 位的 Unix 模式（宿主为 Unix 且非零时）。
    fn unix_mode(&self) -> Option<u32> {
        if self.version_made_by >> 8 != SYSTEM_UNIX || self.external_attributes == 0 {
            return None;
        }
        Some(self.external_attributes >> 16)
    }
}

/// 读取中央目录全部条目；任何结构不一致都 fail-closed 为输入错误。
fn central_directory_entries(bytes: &[u8]) -> Result<Vec<CentralEntry>, String> {
    let eocd = find_eocd(bytes).ok_or_else(|| "找不到 ZIP 尾部目录（EOCD）".to_string())?;
    let total = read_u16(bytes, eocd + 10)? as u64;
    let size = read_u32(bytes, eocd + 12)? as u64;
    let offset = read_u32(bytes, eocd + 16)? as u64;
    if total == u16::MAX as u64 || size == u32::MAX as u64 || offset == u32::MAX as u64 {
        return Err("不支持 ZIP64 证据包".to_string());
    }
    let cd_start = usize::try_from(offset).map_err(|_| "中央目录偏移越界".to_string())?;
    let cd_end = usize::try_from(offset + size).map_err(|_| "中央目录长度越界".to_string())?;
    if cd_end > bytes.len() || cd_start > cd_end {
        return Err("中央目录越界".to_string());
    }

    let mut entries = Vec::with_capacity(total as usize);
    let mut position = cd_start;
    while position < cd_end {
        if read_u32(bytes, position)? != CENTRAL_HEADER_SIGNATURE {
            return Err(format!("中央目录条目签名不符（偏移 {position}）"));
        }
        let version_made_by = read_u16(bytes, position + 4)?;
        let name_len = read_u16(bytes, position + 28)? as usize;
        let extra_len = read_u16(bytes, position + 30)? as usize;
        let comment_len = read_u16(bytes, position + 32)? as usize;
        let external_attributes = read_u32(bytes, position + 38)?;
        let name_start = position + CENTRAL_HEADER_LEN;
        let name_end = name_start + name_len;
        if name_end > cd_end {
            return Err("成员名越出中央目录".to_string());
        }
        entries.push(CentralEntry {
            name: bytes[name_start..name_end].to_vec(),
            version_made_by,
            external_attributes,
        });
        position = name_end + extra_len + comment_len;
    }
    if position != cd_end || entries.len() as u64 != total {
        return Err("中央目录计数与条目数不一致".to_string());
    }
    Ok(entries)
}

fn find_eocd(bytes: &[u8]) -> Option<usize> {
    if bytes.len() < EOCD_LEN {
        return None;
    }
    let start = bytes.len().saturating_sub(EOCD_LEN + u16::MAX as usize);
    (start..=bytes.len() - EOCD_LEN).rev().find(|position| {
        read_u32(bytes, *position).ok() == Some(EOCD_SIGNATURE)
            && read_u16(bytes, *position + 20)
                .map(|comment_len| *position + EOCD_LEN + comment_len as usize == bytes.len())
                .unwrap_or(false)
    })
}

fn read_u16(bytes: &[u8], offset: usize) -> Result<u16, String> {
    let slice = bytes
        .get(offset..offset + 2)
        .ok_or_else(|| format!("读取 u16 越界（偏移 {offset}）"))?;
    Ok(u16::from_le_bytes([slice[0], slice[1]]))
}

fn read_u32(bytes: &[u8], offset: usize) -> Result<u32, String> {
    let slice = bytes
        .get(offset..offset + 4)
        .ok_or_else(|| format!("读取 u32 越界（偏移 {offset}）"))?;
    Ok(u32::from_le_bytes([slice[0], slice[1], slice[2], slice[3]]))
}

/// 中央目录层检查：固定排序、目录条目、文件类型、危险路径与重名。
fn check_entry_names(entries: &[CentralEntry], report: &mut VerificationReport) {
    let mut seen: HashSet<&str> = HashSet::new();
    let mut previous: Option<&str> = None;
    for entry in entries {
        let name = match std::str::from_utf8(&entry.name) {
            Ok(name) => name,
            Err(_) => {
                report.push(
                    "member.unsafe-path",
                    Some(&String::from_utf8_lossy(&entry.name)),
                    "成员名不是 UTF-8",
                );
                continue;
            }
        };
        if let Some(previous_name) = previous {
            if name.as_bytes() < previous_name.as_bytes() {
                report.push(
                    "member.order-drift",
                    Some(name),
                    format!(
                        "成员顺序不符固定生成器规范（须按路径升序；前一条为 `{previous_name}`）"
                    ),
                );
            }
        }
        previous = Some(name);
        if name.ends_with('/') {
            report.push(
                "member.directory-entry",
                Some(name),
                "包内不允许目录条目（生成器只写文件条目）",
            );
            continue;
        }
        if let Some(reason) = unsafe_path_reason(name) {
            report.push("member.unsafe-path", Some(name), reason);
            continue;
        }
        if let Some(mode) = entry.unix_mode() {
            let file_type = mode & S_IFMT;
            if file_type != 0 && file_type != S_IFREG {
                report.push(
                    "member.unsafe-type",
                    Some(name),
                    format!("成员不是普通文件（Unix 类型位 0o{file_type:o}；符号链接等一律拒绝）"),
                );
                continue;
            }
        }
        if !seen.insert(name) {
            report.push(
                "member.duplicate",
                Some(name),
                "ZIP 内存在重复成员名（可能在解析前互相覆盖）",
            );
        }
    }
}

/// 读取文件条目的确定性元数据与内容。
///
/// 名称安全、重名与目录条目已由 [`check_entry_names`] 在中央目录层检查；
/// 本函数只负责确定性生成器契约与内容/CRC。
fn scan_entries(
    archive: &mut ZipArchive<Cursor<&[u8]>>,
    report: &mut VerificationReport,
) -> Vec<ScannedEntry> {
    let mut entries = Vec::with_capacity(archive.len());

    for index in 0..archive.len() {
        let mut file = match archive.by_index(index) {
            Ok(file) => file,
            Err(error) => {
                report.push(
                    "member.read-error",
                    None,
                    format!("第 {index} 个条目无法打开：{error}"),
                );
                continue;
            }
        };

        let name = match String::from_utf8(file.name_raw().to_vec()) {
            Ok(name) => name,
            Err(_) => continue, // 非 UTF-8 名称已由名称检查报告
        };
        let last_modified = file.last_modified();
        let unix_mode = file.unix_mode();
        let compression = file.compression();
        let declared_size = file.size();

        if file.is_dir() || name.ends_with('/') {
            continue; // 目录条目已由名称检查报告
        }
        if file.is_symlink() {
            continue; // 非常规文件类型已由中央目录检查报告
        }
        if last_modified != Some(fixed_entry_timestamp()) {
            report.push(
                "member.metadata-drift",
                Some(&name),
                "条目时间戳不是生成器固定的 1980-01-01 00:00:00",
            );
        }
        if unix_mode.map(|mode| mode & 0o777) != Some(FIXED_UNIX_MODE) {
            report.push(
                "member.metadata-drift",
                Some(&name),
                format!("条目权限不是生成器固定的 0o{FIXED_UNIX_MODE:o}"),
            );
        }
        if compression != CompressionMethod::Deflated {
            report.push(
                "member.metadata-drift",
                Some(&name),
                format!("条目压缩方法不是 DEFLATED（实际 {compression:?}）"),
            );
        }

        let mut content = Vec::new();
        let read_result = file
            .by_ref()
            .take(MAX_MEMBER_BYTES + 1)
            .read_to_end(&mut content);
        let content = match read_result {
            Ok(_) if content.len() as u64 > MAX_MEMBER_BYTES => {
                report.push(
                    "member.size-limit",
                    Some(&name),
                    format!("解压后超过 {MAX_MEMBER_BYTES} 字节上限"),
                );
                None
            }
            Ok(_) => Some(content),
            Err(error) => {
                report.push(
                    "member.read-error",
                    Some(&name),
                    format!("成员读取/CRC 校验失败：{error}"),
                );
                None
            }
        };

        entries.push(ScannedEntry {
            name,
            content,
            declared_size,
        });
    }

    entries
}

// ── manifest / custody / verification.json ─────────────────────────────────

fn validate_manifest(manifest: &PackageManifest) -> Result<(), String> {
    if manifest.format != FORMAT_VERSION {
        return Err(format!(
            "manifest 格式 {} 不受支持（期望 {FORMAT_VERSION}）",
            manifest.format
        ));
    }
    if manifest.package_id.trim().is_empty() {
        return Err("manifest 缺少 packageId".to_string());
    }
    if manifest.case_id.trim().is_empty() {
        return Err("manifest 缺少 caseId".to_string());
    }
    if manifest.version == 0 {
        return Err("manifest version 必须 >= 1".to_string());
    }
    if manifest.generator_version.trim().is_empty() {
        return Err("manifest 缺少 generatorVersion".to_string());
    }
    if manifest.classification.trim().is_empty() {
        return Err("manifest 缺少 classification".to_string());
    }
    if manifest.share_policy.trim().is_empty() {
        return Err("manifest 缺少 sharePolicy".to_string());
    }
    if manifest.created_by.trim().is_empty() {
        return Err("manifest 缺少 createdBy".to_string());
    }
    if ChronoDateTime::parse_from_rfc3339(&manifest.created_at).is_err() {
        return Err(format!(
            "manifest createdAt 不是 RFC3339：{}",
            manifest.created_at
        ));
    }
    if !is_sha256_hex(&manifest.content_digest) {
        return Err("manifest contentDigest 不是 64 位十六进制 SHA-256".to_string());
    }
    if manifest.members.is_empty() {
        return Err("manifest 没有成员".to_string());
    }
    for member in &manifest.members {
        if let Some(reason) = unsafe_path_reason(&member.path) {
            return Err(format!(
                "manifest 成员路径 {} 不安全：{reason}",
                member.path
            ));
        }
        if member.kind.trim().is_empty() {
            return Err(format!("manifest 成员 {} 缺少 kind", member.path));
        }
        if !is_sha256_hex(&member.sha256) {
            return Err(format!(
                "manifest 成员 {} 的 sha256 不是 64 位十六进制",
                member.path
            ));
        }
    }
    Ok(())
}

fn check_custody(content: &str, report: &mut VerificationReport) {
    let mut previous_at: Option<ChronoDateTime<chrono::Utc>> = None;
    let mut expected_seq: u64 = 1;
    let mut count = 0usize;

    for (line_index, line) in content.lines().enumerate() {
        let line_number = line_index + 1;
        if line.trim().is_empty() {
            report.push(
                "custody.invalid-line",
                Some("custody.jsonl"),
                format!("第 {line_number} 行为空行"),
            );
            continue;
        }
        let record: CustodyRecord = match serde_json::from_str(line) {
            Ok(record) => record,
            Err(error) => {
                report.push(
                    "custody.invalid-line",
                    Some("custody.jsonl"),
                    format!("第 {line_number} 行不是合法保管记录：{error}"),
                );
                continue;
            }
        };
        count += 1;
        if record.action.trim().is_empty() || record.actor.trim().is_empty() {
            report.push(
                "custody.invalid-line",
                Some("custody.jsonl"),
                format!("第 {line_number} 行缺少 action/actor"),
            );
        }
        if record.seq != expected_seq {
            report.push(
                "custody.sequence-break",
                Some("custody.jsonl"),
                format!(
                    "第 {line_number} 行 seq={}，期望 {expected_seq}（保管链必须从 1 连续递增）",
                    record.seq
                ),
            );
        }
        expected_seq = record.seq.saturating_add(1);
        match ChronoDateTime::parse_from_rfc3339(&record.at) {
            Ok(at) => {
                let at = at.with_timezone(&chrono::Utc);
                if let Some(previous) = previous_at {
                    if at < previous {
                        report.push(
                            "custody.time-regression",
                            Some("custody.jsonl"),
                            format!("第 {line_number} 行时间早于前一条保管记录"),
                        );
                    }
                }
                previous_at = Some(at);
            }
            Err(_) => {
                report.push(
                    "custody.invalid-line",
                    Some("custody.jsonl"),
                    format!("第 {line_number} 行 at 不是 RFC3339：{}", record.at),
                );
            }
        }
    }

    if count == 0 {
        report.push("custody.empty", Some("custody.jsonl"), "保管链没有任何记录");
    }
}

fn check_verification_snapshot(content: &str, report: &mut VerificationReport) {
    let snapshot: serde_json::Value = match serde_json::from_str(content) {
        Ok(snapshot) => snapshot,
        Err(error) => {
            report.push(
                "verification.invalid",
                Some("verification.json"),
                format!("不是合法 JSON：{error}"),
            );
            return;
        }
    };
    match snapshot.get("format") {
        Some(serde_json::Value::String(format)) if format == FORMAT_VERSION => {}
        Some(serde_json::Value::String(format)) => {
            report.push(
                "verification.invalid",
                Some("verification.json"),
                format!("格式 {format} 不受支持（期望 {FORMAT_VERSION}）"),
            );
        }
        Some(_) => {
            report.push(
                "verification.invalid",
                Some("verification.json"),
                "format 必须是字符串",
            );
        }
        None => {
            report.push(
                "verification.invalid",
                Some("verification.json"),
                format!("缺少 format（期望 {FORMAT_VERSION}）"),
            );
        }
    }
    let status_ok = snapshot
        .get("status")
        .and_then(serde_json::Value::as_str)
        .is_some_and(|status| !status.trim().is_empty());
    if !status_ok {
        report.push(
            "verification.invalid",
            Some("verification.json"),
            "缺少非空 status",
        );
    }
}

// ── 核验入口 ───────────────────────────────────────────────────────────────

/// 核验证据包 ZIP 字节；`receipt` 为服务端封存记录或下载回执。
///
/// 不读取业务数据库，不执行包内脚本，也绝不依赖 ZIP 成员顺序。
pub fn verify_package(bytes: &[u8], receipt: Option<&Receipt>) -> VerificationReport {
    let package_digest = sha256_hex(bytes);
    let mut report = VerificationReport::base(package_digest, receipt.is_some());

    // 名称安全/重名/顺序/文件类型必须在解析读取器去重之前，从中央目录层检查。
    let central_entries = match central_directory_entries(bytes) {
        Ok(entries) => entries,
        Err(error) => {
            report.push(
                "input.unreadable-zip",
                None,
                format!("无法解析 ZIP 中央目录：{error}"),
            );
            return report;
        }
    };
    check_entry_names(&central_entries, &mut report);

    let mut archive = match ZipArchive::new(Cursor::new(bytes)) {
        Ok(archive) => archive,
        Err(error) => {
            report.push(
                "input.unreadable-zip",
                None,
                format!("无法解析 ZIP 结构：{error}"),
            );
            return report;
        }
    };

    let entries = scan_entries(&mut archive, &mut report);
    let by_name: HashMap<&str, usize> = entries
        .iter()
        .enumerate()
        .map(|(index, entry)| (entry.name.as_str(), index))
        .collect();

    let manifest_index = match by_name.get(MANIFEST_PATH) {
        Some(index) => *index,
        None => {
            report.push(
                "input.missing-manifest",
                Some(MANIFEST_PATH),
                "包内缺少 manifest.json",
            );
            return report;
        }
    };
    let manifest_bytes = match entries[manifest_index].content.as_deref() {
        Some(content) => content,
        None => {
            report.push(
                "input.invalid-manifest",
                Some(MANIFEST_PATH),
                "manifest.json 无法读取",
            );
            return report;
        }
    };
    let manifest: PackageManifest = match serde_json::from_slice(manifest_bytes) {
        Ok(manifest) => manifest,
        Err(error) => {
            report.push(
                "input.invalid-manifest",
                Some(MANIFEST_PATH),
                format!("manifest.json 不是合法清单：{error}"),
            );
            return report;
        }
    };
    if let Err(reason) = validate_manifest(&manifest) {
        report.push("input.invalid-manifest", Some(MANIFEST_PATH), reason);
        return report;
    }
    if let Ok(raw_manifest) = serde_json::from_slice::<serde_json::Value>(manifest_bytes) {
        if raw_manifest.get("packageDigest").is_some() {
            report.push(
                "manifest.package-digest-in-package",
                Some(MANIFEST_PATH),
                "包内 manifest.json 不得包含 packageDigest（ZIP 字节哈希由外部封存记录/回执承载，包内值必然自指）",
            );
        }
    }

    report.package_id = Some(manifest.package_id.clone());
    report.version = Some(manifest.version);
    report.members_checked = manifest.members.len();

    // manifest 引用 ↔ ZIP 成员交叉核对。
    let mut declared_paths: HashSet<&str> = HashSet::new();
    for member in &manifest.members {
        if member.path == MANIFEST_PATH {
            report.push(
                "manifest.self-reference",
                Some(MANIFEST_PATH),
                "manifest.json 不能声明自身为成员",
            );
            continue;
        }
        if !declared_paths.insert(member.path.as_str()) {
            report.push(
                "manifest.duplicate-member",
                Some(&member.path),
                "manifest 重复声明同一成员",
            );
            continue;
        }
        if member.path.ends_with('/') {
            report.push(
                "member.directory-entry",
                Some(&member.path),
                "manifest 不允许声明目录条目",
            );
            continue;
        }
        if let Some(reason) = unsafe_path_reason(&member.path) {
            report.push("member.unsafe-path", Some(&member.path), reason);
            continue;
        }
        let Some(index) = by_name.get(member.path.as_str()) else {
            report.push(
                "member.missing",
                Some(&member.path),
                "manifest 声明的成员在 ZIP 中缺失",
            );
            continue;
        };
        let entry = &entries[*index];
        if entry.content.is_none() {
            continue; // 读取失败已单独报告
        }
        if entry.declared_size != member.size {
            report.push(
                "member.size-mismatch",
                Some(&member.path),
                format!(
                    "manifest 声明 {} 字节，实际条目 {} 字节",
                    member.size, entry.declared_size
                ),
            );
        }
        let actual_sha = sha256_hex(entry.content.as_deref().unwrap_or_default());
        if !actual_sha.eq_ignore_ascii_case(&member.sha256) {
            report.push(
                "member.digest-mismatch",
                Some(&member.path),
                "成员内容 SHA-256 与 manifest 声明不符",
            );
        }
    }

    for entry in &entries {
        if entry.name == MANIFEST_PATH {
            continue;
        }
        if !declared_paths.contains(entry.name.as_str()) {
            report.push(
                "member.unlisted",
                Some(&entry.name),
                "ZIP 成员未在 manifest 中声明",
            );
        }
    }

    // 逻辑格式必需成员与类别目录。
    for required in REQUIRED_MEMBERS {
        if !declared_paths.contains(required) || !by_name.contains_key(required) {
            report.push(
                "member.structure-missing",
                Some(required),
                format!("包缺少必需成员 {required}"),
            );
        }
    }
    if !declared_paths
        .iter()
        .any(|path| path.starts_with("originals/"))
    {
        report.push(
            "member.structure-missing",
            None,
            "包内没有 originals/ 原始材料",
        );
    }
    if !declared_paths
        .iter()
        .any(|path| path.starts_with("derived/"))
    {
        report.push(
            "member.structure-missing",
            None,
            "包内没有 derived/ 派生快照",
        );
    }

    // 规范化内容哈希：仅当全部 manifest 成员可读时计算。
    let digest_members: Vec<DigestMember<'_>> = manifest
        .members
        .iter()
        .filter(|member| member.path != MANIFEST_PATH)
        .filter_map(|member| {
            let index = by_name.get(member.path.as_str())?;
            let entry = &entries[*index];
            let content = entry.content.as_deref()?;
            Some(DigestMember {
                path: &member.path,
                kind: &member.kind,
                media_type: member.media_type.as_deref(),
                content,
            })
        })
        .collect();
    let digest_complete = digest_members.len()
        == manifest
            .members
            .iter()
            .filter(|member| member.path != MANIFEST_PATH)
            .count();
    if digest_complete {
        let computed = content_digest(&digest_members);
        if !computed.eq_ignore_ascii_case(&manifest.content_digest) {
            report.push(
                "content.digest-mismatch",
                Some(MANIFEST_PATH),
                format!(
                    "重建内容摘要 {computed} 与 manifest 声明 {} 不符",
                    manifest.content_digest
                ),
            );
        }
        report.content_digest = Some(computed);
    }

    if let Some(content) = by_name
        .get("custody.jsonl")
        .and_then(|index| entries[*index].content.as_deref())
    {
        match std::str::from_utf8(content) {
            Ok(text) => check_custody(text, &mut report),
            Err(_) => report.push(
                "custody.invalid-encoding",
                Some("custody.jsonl"),
                "custody.jsonl 不是 UTF-8 文本",
            ),
        }
    }
    if let Some(content) = by_name
        .get("verification.json")
        .and_then(|index| entries[*index].content.as_deref())
    {
        match std::str::from_utf8(content) {
            Ok(text) => check_verification_snapshot(text, &mut report),
            Err(_) => report.push(
                "verification.invalid-encoding",
                Some("verification.json"),
                "verification.json 不是 UTF-8 文本",
            ),
        }
    }

    // 回执比对：包号/版本/双哈希。
    if let Some(receipt) = receipt {
        let mut matched = true;
        if receipt.format != FORMAT_VERSION {
            report.push(
                "input.unsupported-receipt-format",
                None,
                format!("回执格式 {} 不受支持", receipt.format),
            );
            matched = false;
        }
        for (field, value) in [
            ("generatorVersion", receipt.generator_version.as_deref()),
            ("sealedBy", receipt.sealed_by.as_deref()),
            ("classification", receipt.classification.as_deref()),
            ("sharePolicy", receipt.share_policy.as_deref()),
        ] {
            if value.is_none_or(|value| value.trim().is_empty()) {
                report.push(
                    "receipt.missing-metadata",
                    None,
                    format!("回执缺少必填封存元数据 {field}"),
                );
                matched = false;
            }
        }
        match receipt.sealed_at.as_deref() {
            Some(at) if ChronoDateTime::parse_from_rfc3339(at).is_ok() => {}
            Some(at) => {
                report.push(
                    "receipt.invalid-sealed-at",
                    None,
                    format!("回执 sealedAt 不是 RFC3339：{at}"),
                );
                matched = false;
            }
            None => {
                report.push(
                    "receipt.missing-metadata",
                    None,
                    "回执缺少必填封存元数据 sealedAt",
                );
                matched = false;
            }
        }
        if receipt.package_id != manifest.package_id {
            report.push(
                "receipt.package-id-mismatch",
                None,
                format!(
                    "回执 packageId={} 与 manifest packageId={} 不符",
                    receipt.package_id, manifest.package_id
                ),
            );
            matched = false;
        }
        if receipt.version != manifest.version {
            report.push(
                "receipt.version-mismatch",
                None,
                format!(
                    "回执 version={} 与 manifest version={} 不符",
                    receipt.version, manifest.version
                ),
            );
            matched = false;
        }
        match report.content_digest.as_deref() {
            Some(computed) => {
                if !computed.eq_ignore_ascii_case(&receipt.content_digest) {
                    report.push(
                        "receipt.content-digest-mismatch",
                        None,
                        "回执 contentDigest 与重建内容摘要不符",
                    );
                    matched = false;
                }
            }
            None => {
                report.push(
                    "receipt.content-digest-unverifiable",
                    None,
                    "内容摘要无法重建，不能与回执比对",
                );
                matched = false;
            }
        }
        if !report
            .package_digest
            .eq_ignore_ascii_case(&receipt.package_digest)
        {
            report.push(
                "receipt.package-digest-mismatch",
                None,
                "回执 packageDigest 与实际 ZIP 字节哈希不符",
            );
            matched = false;
        }
        report.receipt_matched = Some(matched);
    }

    report.status = if report.has_input_error() || !report.issues.is_empty() {
        VerificationStatus::Failed
    } else if receipt.is_some() {
        if report.receipt_matched == Some(true) {
            VerificationStatus::Verified
        } else {
            VerificationStatus::Failed
        }
    } else {
        VerificationStatus::InternalConsistent
    };
    report.trusted_origin = report.status == VerificationStatus::Verified;
    report
}
