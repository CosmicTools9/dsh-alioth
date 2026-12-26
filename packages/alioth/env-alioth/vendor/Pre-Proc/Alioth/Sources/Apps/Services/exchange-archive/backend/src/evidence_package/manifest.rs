//! 证据包 manifest / 回执构造（`cta-evidence-package/v1`）。
//!
//! 与 [`super::verification`] **共用**同一逻辑格式：成员按 UTF-8 路径字节序排序、
//! `contentDigest` 覆盖除 `manifest.json` 外的全部成员（路径/类别/媒体类型/内容），
//! `packageDigest` 由调用方以最终 ZIP 字节计算并写入回执（**不写入包内 manifest**，
//! 否则自指）。生成器只产生确定性值：不写当前时间以外的随机量，成员顺序与内容单源。

use super::verification::{
    content_digest, DigestMember, PackageManifest, PackageMember, Receipt, FORMAT_VERSION,
};
use common::AliothError;

/// 生成器版本（格式/参数变化 ⇒ 升版；同一版本 MUST 产出同一字节）。
pub const GENERATOR_VERSION: &str = "cta-evidence-package-generator/v1";

/// 包内清单路径（不进入 `contentDigest`，也不得在 manifest.members 中声明自身）。
pub const MANIFEST_PATH: &str = "manifest.json";
/// 必需追加式保管链成员。
pub const CUSTODY_PATH: &str = "custody.jsonl";
/// 必需人读报告成员。
pub const REPORT_PATH: &str = "report.html";
/// 必需基线核验快照成员。
pub const VERIFICATION_PATH: &str = "verification.json";

/// 已解析成员（字节就绪；渲染与摘要的唯一输入形状）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MemberInput {
    pub path: String,
    pub kind: String,
    pub media_type: Option<String>,
    pub content: Vec<u8>,
    /// 来源指针（原件 file id / 事实版本 / 片段定位；人读可追溯）。
    pub source_ref: Option<String>,
}

/// manifest 元数据（封存时的案件/选材/密级/分享口径）。
#[derive(Debug, Clone)]
pub struct ManifestMeta {
    pub package_id: String,
    pub case_id: String,
    pub selection_id: Option<String>,
    pub version: u32,
    pub classification: String,
    pub share_policy: String,
    pub created_at: String,
    pub created_by: String,
}

/// 按 UTF-8 路径字节序排序（ZIP 与摘要的共同固定顺序）。
pub fn sort_members(mut members: Vec<MemberInput>) -> Vec<MemberInput> {
    members.sort_by(|left, right| left.path.as_bytes().cmp(right.path.as_bytes()));
    members
}

fn sha256_hex(bytes: &[u8]) -> String {
    use sha2::{Digest, Sha256};
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    hex::encode(hasher.finalize())
}

/// 规范化内容摘要（复用核验库单源实现；manifest 不入摘要）。
pub fn compute_content_digest(members: &[MemberInput]) -> String {
    let digest_members: Vec<DigestMember<'_>> = members
        .iter()
        .map(|member| DigestMember {
            path: &member.path,
            kind: &member.kind,
            media_type: member.media_type.as_deref(),
            content: &member.content,
        })
        .collect();
    content_digest(&digest_members)
}

/// ZIP 字节摘要（`packageDigest`）。
pub fn compute_package_digest(zip_bytes: &[u8]) -> String {
    sha256_hex(zip_bytes)
}

/// 构造 manifest（成员已排序；声明全部 ZIP 成员，除 manifest 自身）。
pub fn build_manifest(
    meta: &ManifestMeta,
    members: &[MemberInput],
    content_digest_hex: &str,
) -> PackageManifest {
    PackageManifest {
        format: FORMAT_VERSION.to_string(),
        package_id: meta.package_id.clone(),
        case_id: meta.case_id.clone(),
        selection_id: meta.selection_id.clone(),
        version: meta.version,
        generator_version: GENERATOR_VERSION.to_string(),
        classification: meta.classification.clone(),
        share_policy: meta.share_policy.clone(),
        created_at: meta.created_at.clone(),
        created_by: meta.created_by.clone(),
        content_digest: content_digest_hex.to_string(),
        members: members
            .iter()
            .map(|member| PackageMember {
                path: member.path.clone(),
                kind: member.kind.clone(),
                size: member.content.len() as u64,
                sha256: sha256_hex(&member.content),
                media_type: member.media_type.clone(),
                source_ref: member.source_ref.clone(),
            })
            .collect(),
    }
}

/// manifest JSON 字节（紧凑、稳定字段序；末尾无随机空白）。
pub fn manifest_bytes(manifest: &PackageManifest) -> Result<Vec<u8>, AliothError> {
    serde_json::to_vec(manifest).map_err(AliothError::Serialization)
}

/// 构造封存/下载回执（`packageDigest` 只在回执承载）。
pub fn build_receipt(
    meta: &ManifestMeta,
    manifest: &PackageManifest,
    package_digest: &str,
) -> Receipt {
    Receipt {
        format: FORMAT_VERSION.to_string(),
        package_id: meta.package_id.clone(),
        version: meta.version,
        content_digest: manifest.content_digest.clone(),
        package_digest: package_digest.to_string(),
        generator_version: Some(GENERATOR_VERSION.to_string()),
        sealed_at: Some(meta.created_at.clone()),
        sealed_by: Some(meta.created_by.clone()),
        classification: Some(meta.classification.clone()),
        share_policy: Some(meta.share_policy.clone()),
    }
}

/// 人读报告（HTML 转义；不执行材料内脚本）。
pub fn render_report(meta: &ManifestMeta, members: &[MemberInput]) -> Vec<u8> {
    fn esc(text: &str) -> String {
        text.replace('&', "&amp;")
            .replace('<', "&lt;")
            .replace('>', "&gt;")
            .replace('"', "&quot;")
    }
    let mut rows = String::new();
    for member in members {
        rows.push_str(&format!(
            "<tr><td>{}</td><td>{}</td><td>{}</td></tr>",
            esc(&member.path),
            esc(&member.kind),
            member.content.len()
        ));
    }
    let html = format!(
        "<!doctype html><html><head><meta charset=\"utf-8\"><title>调查证据包 {package}</title></head>\
         <body><h1>调查证据包（{format}）</h1>\
         <p>包号 {package} · 版本 {version} · 案件 {case} · 密级 {classification} · 分享策略 {policy}</p>\
         <p>封存时间 {created_at} · 封存人 {created_by} · 生成器 {generator}</p>\
         <h2>成员清单</h2><table><thead><tr><th>路径</th><th>类别</th><th>字节</th></tr></thead>\
         <tbody>{rows}</tbody></table>\
         <p>本报告区分事实、推导与人工结论；机器候选为非权威材料。</p></body></html>",
        package = esc(&meta.package_id),
        version = meta.version,
        case = esc(&meta.case_id),
        classification = esc(&meta.classification),
        policy = esc(&meta.share_policy),
        created_at = esc(&meta.created_at),
        created_by = esc(&meta.created_by),
        generator = GENERATOR_VERSION,
        format = FORMAT_VERSION,
        rows = rows,
    );
    html.into_bytes()
}

/// 基线核验快照（不含双哈希——`contentDigest` 覆盖本成员，含之即自指）。
pub fn render_verification_snapshot(status: &str, checks: &[&str]) -> Vec<u8> {
    let value = serde_json::json!({
        "format": FORMAT_VERSION,
        "status": status,
        "generatorVersion": GENERATOR_VERSION,
        "checks": checks,
    });
    serde_json::to_vec(&value).expect("静态 JSON 序列化不失败")
}

/// 追加式保管链 JSONL（seq 从 1 连续递增、时间不回归；由调用方保证输入有序）。
pub fn render_custody_jsonl(records: &[super::verification::CustodyRecord]) -> Vec<u8> {
    let mut out = String::new();
    for record in records {
        out.push_str(&serde_json::to_string(record).expect("保管记录序列化"));
        out.push('\n');
    }
    out.into_bytes()
}
