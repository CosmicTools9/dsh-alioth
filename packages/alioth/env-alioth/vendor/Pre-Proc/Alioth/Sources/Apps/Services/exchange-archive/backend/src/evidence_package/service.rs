//! 证据包封存/下载/核验编排（change `add-cta-investigation-evidence-loop` Task 9）。
//!
//! 语义（design D7 + delta「Server-side evidence package sealing」）：
//! - **封存前置**：选材关系（CTA-MODEL-002）与追加式保管事件叶（CTA-MODEL-003）必须就绪；
//!   未就绪 ⇒ `seal_package` **fail-closed**（`ServiceUnavailable` 点名申请编号），
//!   不留下可冒充正式包的半成品记录。
//! - **确定性**：ZIP 参数固定（[`super::zip_writer`]）、成员排序固定、内容摘要复用
//!   [`super::verification::content_digest`]；同一封存重复渲染 MUST 得到相同
//!   `contentDigest` 与 `packageDigest`。ZIP 字节不持久化；下载按需重建。
//! - **持久化**：封存记录经 `audit-writer` 落 `zc_id_audi-project`（`EP-` 码），
//!   manifest/回执/spec 作为 file-manager 附件由 `ak_attachment` 引用；业务记录与
//!   `isahl_audit.audit_outbox` 事件**同事务**提交（`crud::audit_outbox::enqueue_conn`）。
//! - **授权**：封存/下载/核验都先解析调用者三态可见集并授权实际读集；
//!   跨案件/不可见封存记录 ⇒ 404（不泄露存在性）。
//! - spec 附件是唯一重建依据（成员 `fileId` 指向原件；派生文本内联），
//!   不含 ZIP 字节、不含业务行快照。

use std::sync::Arc;

use common::permissions::require_resource_access_with_mode;
use common::AliothError;
use framework_file_manager::{
    resolve_local_root, FileManager, FileService, FileTableKind, SqlxFileRepository,
};
use serde::{Deserialize, Serialize};
use sqlx::{PgPool, Row};

use super::manifest::{
    build_manifest, build_receipt, compute_content_digest, compute_package_digest, manifest_bytes,
    render_custody_jsonl, render_report, render_verification_snapshot, sort_members, ManifestMeta,
    MemberInput, CUSTODY_PATH, MANIFEST_PATH, REPORT_PATH, VERIFICATION_PATH,
};
use super::verification::{
    verify_package, CustodyRecord, PackageManifest, Receipt, VerificationReport, FORMAT_VERSION,
};
use super::zip_writer::{write_zip, RenderedPackage};
use crate::custody::{custody_probe, custody_unavailable_reason};
use crate::services::RESOURCE_EVIDENCE_PACKAGES;

/// 封存记录码前缀（`zc_id_audi-project` 行分区；下载/核验按此前缀解析）。
pub const SEAL_CODE_PREFIX: &str = "EP-";
/// 封存审计项目静态坐标（审计-项目执行族；管理·审批处理·管理职能）。
pub const SEAL_COORD: (&str, &str, &str) = ("JC", "FTA", "↑_NA");
/// 单包成员上限（显式预算；超限 400，不静默截断）。
pub const MAX_MEMBERS: usize = 256;
/// 单包内容总字节上限（显式预算；超限 400）。
pub const MAX_TOTAL_BYTES: usize = 64 * 1024 * 1024;
/// 缺失的选材模型申请编号。
pub const MODEL_REQUEST_SELECTION: &str = "CTA-MODEL-002";

/// 选材成员关系探针（只读；与 investigation-case `selection_bridge_probe` 同判据的
/// 精确四表谓词——两 crate 各自内联同一 SQL，改动 MUST 双侧同步）。
const RELATION_TABLE_PROBE: &str = r#"SELECT table_name
       FROM information_schema.tables
      WHERE table_schema = 'isahl'
        AND table_name IN (
            'zc_id_prod-investigation',
            'zc_id_prod-investigation_rr_event-evidence',
            'zc_id_prod-investigation_rr_smt-evidence',
            'zc_id_prod-investigation_rr_bill-evidence')
      ORDER BY table_name"#;

async fn selection_ready(pool: &PgPool) -> Result<bool, AliothError> {
    let names: Vec<String> = sqlx::query_scalar(RELATION_TABLE_PROBE)
        .fetch_all(pool)
        .await
        .map_err(AliothError::from_sqlx)?;
    // MUST 四表齐备：头表单独存在时成员枚举会打到缺失的 rr_* 表
    // ⇒ 500 SQL 错误而不是设计内 503 fail-closed。判据与
    // investigation-case::evidence_selection::selection_bridge_probe 同步。
    Ok(names.len() == 4)
}

// ── spec / DTO ──────────────────────────────────────────────────────────────

/// 封存规格中的成员来源：原件经 file-manager 读取；派生文本内联（确定性重建依据）。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SpecMember {
    pub path: String,
    pub kind: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub media_type: Option<String>,
    /// 原件 file-manager 行 id（string 承载）。
    #[serde(
        default,
        with = "common::serde_zuid::opt",
        skip_serializing_if = "Option::is_none"
    )]
    pub file_id: Option<i64>,
    /// 派生文本内容（UTF-8；与 `file_id` 二选一）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub content: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_ref: Option<String>,
}

/// 封存规格（下载重建的唯一依据；作为附件持久化）。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PackageSpec {
    pub package_id: String,
    pub case_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub selection_id: Option<String>,
    pub version: u32,
    pub classification: String,
    pub share_policy: String,
    pub created_at: String,
    pub created_by: String,
    #[serde(default)]
    pub custody: Vec<CustodyRecord>,
    pub members: Vec<SpecMember>,
}

/// `POST /evidence-packages/seal` 请求（正式封存入口；模型未就绪 ⇒ fail-closed）。
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SealRequest {
    #[serde(with = "common::serde_zuid::opt", default)]
    pub case_id: Option<i64>,
    #[serde(with = "common::serde_zuid::opt", default)]
    pub selection_id: Option<i64>,
    pub classification: Option<String>,
    pub share_policy: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SealDto {
    #[serde(with = "common::serde_zuid")]
    pub id: i64,
    pub code: String,
    pub package_id: String,
    pub case_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub selection_id: Option<String>,
    pub version: u32,
    pub content_digest: String,
    pub package_digest: String,
    pub generator_version: String,
    pub classification: String,
    pub share_policy: String,
    pub created_at: String,
    pub created_by: String,
    /// 附件（spec/manifest/receipt file id；顺序固定）。
    pub attachments: Vec<String>,
}

#[derive(Debug, Clone)]
pub struct DownloadPayload {
    pub bytes: Vec<u8>,
    pub receipt: Receipt,
    pub filename: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PackageVerifyDto {
    pub status: String,
    pub trusted_origin: bool,
    pub content_digest: Option<String>,
    pub package_digest: String,
    pub members_checked: usize,
    pub issues: Vec<String>,
}

// ── file-manager 接入（本地后端；根与门户/Gateway 同源）────────────────────

fn file_service(pool: &PgPool) -> FileService {
    let root = resolve_local_root(None);
    let manager = Arc::new(FileManager::local_only(root, ""));
    let storage = manager.default_backend();
    FileService::new(
        storage,
        Box::new(SqlxFileRepository::new(pool.clone())),
        pool.clone(),
        manager,
    )
}

fn file_err(error: framework_file_manager::FileError) -> AliothError {
    use framework_file_manager::FileError;
    match error {
        FileError::NotFound(id) => AliothError::NotFound(format!("证据包附件 {id} 不存在")),
        FileError::InvalidKey(message) | FileError::Config(message) => {
            AliothError::BadRequest(message)
        }
        other => AliothError::Internal(format!("证据包附件读失败：{other}")),
    }
}

/// 上传附件（复核/下载都需按 id 回读；字节存平台 file-manager）。
async fn upload_attachment(
    pool: &PgPool,
    filename: &str,
    content_type: &str,
    bytes: Vec<u8>,
    user_id: i64,
) -> Result<i64, AliothError> {
    let mut request = framework_file_manager::UploadRequest::new(filename, content_type, bytes);
    request.table_kind = FileTableKind::Document;
    request.ak_access_user = Some(vec![user_id]);
    request.created_by_id = Some(user_id);
    let record = file_service(pool)
        .upload("Alioth", request)
        .await
        .map_err(file_err)?;
    Ok(record.id)
}

// ── 渲染（封存与下载共用；ZIP 不落地）──────────────────────────────────────

/// 解析 spec 成员：原件经 file-manager 读取；派生文本内联。显式预算，超限 400。
pub async fn resolve_members(
    pool: &PgPool,
    spec: &PackageSpec,
) -> Result<Vec<MemberInput>, AliothError> {
    if spec.members.is_empty() {
        return Err(AliothError::BadRequest(
            "证据包规格没有成员（正式包必须包含原件与派生快照）".into(),
        ));
    }
    if spec.members.len() > MAX_MEMBERS {
        return Err(AliothError::BadRequest(format!(
            "证据包成员 {} 超过上限 {MAX_MEMBERS}（显式预算，不静默截断）",
            spec.members.len()
        )));
    }
    let service = file_service(pool);
    let mut members = Vec::with_capacity(spec.members.len());
    let mut total = 0usize;
    for member in &spec.members {
        if [MANIFEST_PATH, CUSTODY_PATH, REPORT_PATH, VERIFICATION_PATH]
            .contains(&member.path.as_str())
        {
            return Err(AliothError::BadRequest(format!(
                "成员路径 {} 由生成器独占（不得由规格提供）",
                member.path
            )));
        }
        if !(member.path.starts_with("originals/") || member.path.starts_with("derived/")) {
            return Err(AliothError::BadRequest(format!(
                "成员路径 {} 必须位于 originals/ 或 derived/ 下（安全相对路径）",
                member.path
            )));
        }
        let content = match (member.file_id, member.content.as_deref()) {
            (Some(file_id), None) => service.download(file_id).await.map_err(file_err)?.data,
            (None, Some(text)) => text.as_bytes().to_vec(),
            (Some(_), Some(_)) => {
                return Err(AliothError::BadRequest(format!(
                    "成员 {} 同时给出 fileId 与 content（二选一）",
                    member.path
                )))
            }
            (None, None) => {
                return Err(AliothError::BadRequest(format!(
                    "成员 {} 缺少 fileId 或 content",
                    member.path
                )))
            }
        };
        total = total.saturating_add(content.len());
        if total > MAX_TOTAL_BYTES {
            return Err(AliothError::BadRequest(format!(
                "证据包内容累计超过 {MAX_TOTAL_BYTES} 字节预算（显式资源错误，不静默截断）"
            )));
        }
        members.push(MemberInput {
            path: member.path.clone(),
            kind: member.kind.clone(),
            media_type: member.media_type.clone(),
            content,
            source_ref: member.source_ref.clone(),
        });
    }
    Ok(members)
}

/// 按 spec 渲染完整包（成员 + 生成器成员 + manifest + ZIP + 回执字节）。
pub async fn render_spec(
    pool: &PgPool,
    spec: &PackageSpec,
) -> Result<(RenderedPackage, PackageManifest), AliothError> {
    if spec.custody.is_empty() {
        return Err(AliothError::BadRequest(
            "证据包缺少保管链记录（custody 不得为空）".into(),
        ));
    }
    if spec.package_id.trim().is_empty() || spec.case_id.trim().is_empty() {
        return Err(AliothError::BadRequest("spec 缺少 packageId/caseId".into()));
    }
    if spec.version == 0 {
        return Err(AliothError::BadRequest("spec version 必须 >= 1".into()));
    }
    let meta = ManifestMeta {
        package_id: spec.package_id.clone(),
        case_id: spec.case_id.clone(),
        selection_id: spec.selection_id.clone(),
        version: spec.version,
        classification: spec.classification.clone(),
        share_policy: spec.share_policy.clone(),
        created_at: spec.created_at.clone(),
        created_by: spec.created_by.clone(),
    };

    let base = resolve_members(pool, spec).await?;
    // 生成器成员：人读报告 + 追加式保管链 + 基线核验快照。
    let report = render_report(&meta, &base);
    let custody = render_custody_jsonl(&spec.custody);
    let verification = render_verification_snapshot(
        "internal-consistent",
        &[
            "members-resolved",
            "custody-ordered",
            "manifest-canonical-paths",
        ],
    );
    let mut members = base;
    members.push(MemberInput {
        path: REPORT_PATH.to_string(),
        kind: "report".to_string(),
        media_type: Some("text/html".to_string()),
        content: report,
        source_ref: None,
    });
    members.push(MemberInput {
        path: CUSTODY_PATH.to_string(),
        kind: "custody".to_string(),
        media_type: Some("application/x-ndjson".to_string()),
        content: custody,
        source_ref: None,
    });
    members.push(MemberInput {
        path: VERIFICATION_PATH.to_string(),
        kind: "verification".to_string(),
        media_type: Some("application/json".to_string()),
        content: verification,
        source_ref: None,
    });
    let members = sort_members(members);

    let content_digest = compute_content_digest(&members);
    let manifest = build_manifest(&meta, &members, &content_digest);
    let manifest_json = manifest_bytes(&manifest)?;

    let mut zip_members = members.clone();
    zip_members.push(MemberInput {
        path: MANIFEST_PATH.to_string(),
        kind: "manifest".to_string(),
        media_type: Some("application/json".to_string()),
        content: manifest_json.clone(),
        source_ref: None,
    });
    let zip_members = sort_members(zip_members);
    let zip = write_zip(&zip_members)?;
    // 回读自检：生成即可独立核验（内部一致；来源可信需回执比对）。
    let self_check = verify_package(&zip, None);
    if self_check.status != super::verification::VerificationStatus::InternalConsistent {
        return Err(AliothError::Internal(format!(
            "证据包自检失败（{}）：{:?}",
            self_check.status.as_str(),
            self_check
                .issues
                .iter()
                .map(|issue| format!("{}:{}", issue.code, issue.message))
                .collect::<Vec<_>>()
        )));
    }
    let package_digest = compute_package_digest(&zip);
    let receipt = build_receipt(&meta, &manifest, &package_digest);
    let receipt_json = serde_json::to_vec(&receipt).map_err(AliothError::Serialization)?;
    Ok((
        RenderedPackage {
            zip,
            content_digest,
            package_digest,
            manifest_json,
            receipt_json,
        },
        manifest,
    ))
}

// ── 封存 ────────────────────────────────────────────────────────────────────

/// `POST /evidence-packages/seal`：授权 → 模型前置检查 → fail-closed（未就绪）→
/// 从持久化选材构建 PackageSpec → `seal_from_spec`（渲染/双哈希/审计/outbox 同事务）。
pub async fn seal_package(
    pool: &PgPool,
    user_id: i64,
    standalone: bool,
    req: SealRequest,
) -> Result<SealDto, AliothError> {
    require_resource_access_with_mode(
        pool,
        user_id,
        RESOURCE_EVIDENCE_PACKAGES,
        0,
        "create",
        standalone,
    )
    .await?;
    let selection = selection_ready(pool).await?;
    let custody = custody_probe(pool).await?;
    let mut blockers = Vec::new();
    if !selection {
        blockers.push(format!(
            "{MODEL_REQUEST_SELECTION} 缺失：选材成员关系未物化 ⇒ 无法判定包成员完整性"
        ));
    }
    if !custody.ready {
        blockers.push(custody_unavailable_reason(&custody));
    }
    if !blockers.is_empty() {
        return Err(AliothError::ServiceUnavailable(format!(
            "正式证据包封存停止：{}",
            blockers.join("；")
        )));
    }
    let spec = build_spec_from_selection(pool, user_id, req).await?;
    seal_from_spec(pool, user_id, spec).await
}

/// 选材成员 statement 行（id/code/notice/qk_date/fk_subject/fk_object）。
type StatementMemberRow = (
    i64,
    Option<String>,
    Option<String>,
    Option<i64>,
    Option<i64>,
    Option<i64>,
);
/// 风险/线索成员行（id/code/notice/comments）。
type IssueMemberRow = (i64, Option<String>, Option<String>, Option<String>);
/// 保管行（id/notice/comments/fk_operator/created_at/event_ref/statement_ref）。
type CustodyJoinRow = (
    i64,
    String,
    Option<String>,
    Option<i64>,
    chrono::DateTime<chrono::Utc>,
    Option<i64>,
    Option<i64>,
);

/// 从持久化选材构建封存规格（design D4）：
/// 选材头 → 三桥成员（derived 快照 + 溯源链原件）→ 保管链 → 版本 = 既有 + 1。
async fn build_spec_from_selection(
    pool: &PgPool,
    user_id: i64,
    req: SealRequest,
) -> Result<PackageSpec, AliothError> {
    let selection_id = req.selection_id.ok_or_else(|| {
        AliothError::BadRequest("缺少 selectionId（正式封存必须指向一个选材）".into())
    })?;
    // 选材头（可见性：evidence_selections 三态可见集 + 行授权；404 不泄露存在性）。
    let visible =
        common::ngac_org::resolve_visible_ids(pool, user_id, "evidence_selections", "read")
            .await?
            .visible_ids;
    if let Some(ids) = visible.as_deref() {
        if !ids.contains(&selection_id) {
            return Err(AliothError::NotFound(format!(
                "evidence_selections {selection_id} 不存在"
            )));
        }
    }
    let head = sqlx::query(
        r#"SELECT p.id, rp.ref_right AS case_id
             FROM isahl."zc_id_prod-investigation" p
             LEFT JOIN LATERAL (
                  SELECT ref_right FROM isahl.zc_id_production_rr_project rp
                   WHERE rp.ref_left = p.id AND rp.deleted_at IS NULL
                   ORDER BY rp.id DESC LIMIT 1
             ) rp ON TRUE
            WHERE p.id = $1 AND p.deleted_at IS NULL"#,
    )
    .bind(selection_id)
    .fetch_optional(pool)
    .await
    .map_err(AliothError::from_sqlx)?;
    let head = head.ok_or_else(|| {
        AliothError::NotFound(format!("evidence_selections {selection_id} 不存在"))
    })?;
    let case_of_selection: Option<i64> = head
        .try_get::<Option<i64>, _>("case_id")
        .map_err(AliothError::from)?;
    if let Some(declared_case) = req.case_id {
        if Some(declared_case) != case_of_selection {
            return Err(AliothError::BadRequest(format!(
                "caseId {declared_case} 与选材 {selection_id} 的案件绑定不一致\
                 （选材案件 = {case_of_selection:?}）"
            )));
        }
    }
    let case_id = case_of_selection.ok_or_else(|| {
        AliothError::BadRequest(format!(
            "选材 {selection_id} 缺少案件绑定（zc_id_production_rr_project）：不能正式封存无案选材"
        ))
    })?;

    // ── 成员：三桥并集（ref_right 升序稳定）──
    struct MemberRow {
        evidence_id: i64,
        kind: &'static str,
        snapshot: serde_json::Value,
        // exchange-fact 成员可解析的原件（artifact id, file id）；不可解析 ⇒ None。
        original: Option<(i64, i64)>,
    }
    let mut members: Vec<MemberRow> = Vec::new();

    // statement 事实成员 + 溯源链原件（与 investigation-case risk_evaluation::load_provenance
    // 同构：CF- 候选 → XR- 运行 meta.pipeline.artifactId → SA- 原件 ak_attachment[1]）。
    let fact_rows: Vec<StatementMemberRow> = sqlx::query_as(
        r#"SELECT s.id, s.code, s.notice, s.qk_date, s.fk_subject, s.fk_object
                 FROM isahl."zc_id_prod-investigation_rr_smt-evidence" b
                 JOIN isahl.zc_id_statement s ON s.id = b.ref_right AND s.deleted_at IS NULL
                WHERE b.ref_left = $1 AND b.deleted_at IS NULL
                ORDER BY b.ref_right"#,
    )
    .bind(selection_id)
    .fetch_all(pool)
    .await
    .map_err(AliothError::from_sqlx)?;
    let fact_ids: Vec<String> = fact_rows.iter().map(|r| r.0.to_string()).collect();
    let fact_artifacts = resolve_fact_artifacts(pool, user_id, &fact_ids).await?;
    for row in fact_rows {
        // 父表可见列快照（金额真值在叶表标量列，此处保留引用不复制真值）。
        let snapshot = serde_json::json!({
            "kind": "exchange-fact",
            "id": row.0.to_string(),
            "code": row.1,
            "notice": row.2,
            "qkDate": row.3.map(|v| v.to_string()),
            "fkSubject": row.4.map(|v| v.to_string()),
            "fkObject": row.5.map(|v| v.to_string()),
        });
        members.push(MemberRow {
            evidence_id: row.0,
            kind: "exchange-fact",
            snapshot,
            original: fact_artifacts.get(&row.0).copied(),
        });
    }

    // 风险/线索成员（事件族 even-issue 行）。
    let issue_rows: Vec<IssueMemberRow> = sqlx::query_as(
        r#"SELECT i.id, i.code, i.notice, i.comments
             FROM isahl."zc_id_prod-investigation_rr_event-evidence" b
             JOIN isahl."zc_id_even-issue" i ON i.id = b.ref_right AND i.deleted_at IS NULL
            WHERE b.ref_left = $1 AND b.deleted_at IS NULL
            ORDER BY b.ref_right"#,
    )
    .bind(selection_id)
    .fetch_all(pool)
    .await
    .map_err(AliothError::from_sqlx)?;
    for row in issue_rows {
        let kind = match row.1.as_deref() {
            Some(code) if code.starts_with("RF-") => "risk",
            Some(code) if code.starts_with("LD-") => "lead",
            _ => "event",
        };
        let snapshot = serde_json::json!({
            "kind": kind,
            "id": row.0.to_string(),
            "code": row.1,
            "notice": row.2,
            "comments": row.3,
        });
        members.push(MemberRow {
            evidence_id: row.0,
            kind,
            snapshot,
            original: None,
        });
    }

    // 票据成员（zc_id_bill 行；无保管桥 ⇒ 保管链不覆盖，见下）。
    let bill_rows: Vec<(i64, Option<String>, Option<String>)> = sqlx::query_as(
        r#"SELECT l.id, l.code, l.notice
             FROM isahl."zc_id_prod-investigation_rr_bill-evidence" b
             JOIN isahl.zc_id_bill l ON l.id = b.ref_right AND l.deleted_at IS NULL
            WHERE b.ref_left = $1 AND b.deleted_at IS NULL
            ORDER BY b.ref_right"#,
    )
    .bind(selection_id)
    .fetch_all(pool)
    .await
    .map_err(AliothError::from_sqlx)?;
    for row in bill_rows {
        let snapshot = serde_json::json!({
            "kind": "bill",
            "id": row.0.to_string(),
            "code": row.1,
            "notice": row.2,
        });
        members.push(MemberRow {
            evidence_id: row.0,
            kind: "bill",
            snapshot,
            original: None,
        });
    }
    if members.is_empty() {
        return Err(AliothError::BadRequest(
            "选材没有任何可解析成员（三桥皆空）：不能封存空包".into(),
        ));
    }

    // ── SpecMember：derived 快照 + 溯源原件（同包去重）──
    let mut spec_members: Vec<SpecMember> = Vec::new();
    let mut seen_originals: std::collections::BTreeSet<i64> = std::collections::BTreeSet::new();
    for member in &members {
        spec_members.push(SpecMember {
            path: format!("derived/{}/{}.json", member.kind, member.evidence_id),
            kind: member.kind.to_string(),
            media_type: Some("application/json".to_string()),
            file_id: None,
            content: Some(
                serde_json::to_string_pretty(&member.snapshot)
                    .map_err(AliothError::Serialization)?,
            ),
            source_ref: Some(format!(
                "selection/{selection_id}/member/{}",
                member.evidence_id
            )),
        });
        match member.original {
            Some((artifact_id, file_id)) if seen_originals.insert(artifact_id) => {
                spec_members.push(SpecMember {
                    path: format!("originals/SA-{artifact_id}"),
                    kind: "original".to_string(),
                    media_type: None,
                    file_id: Some(file_id),
                    content: None,
                    source_ref: Some(format!("artifact/{artifact_id}")),
                });
            }
            Some(_) => {}
            None if member.kind == "exchange-fact" => {
                // 事实成员溯源链不可解析（不可见/悬挂跳）：显式标记，不伪造原件。
                let last = spec_members.last_mut().expect("刚推入的快照成员");
                last.source_ref = Some(format!(
                    "selection/{selection_id}/member/{}/provenance-unresolved",
                    member.evidence_id
                ));
            }
            _ => {}
        }
    }

    // ── 保管链（两条已声明桥；bill 无桥 ⇒ 不覆盖，CTA-MODEL-009 跟进）──
    let statement_ids: Vec<i64> = members
        .iter()
        .filter(|m| m.kind == "exchange-fact")
        .map(|m| m.evidence_id)
        .collect();
    let event_ids: Vec<i64> = members
        .iter()
        .filter(|m| matches!(m.kind, "risk" | "lead" | "event"))
        .map(|m| m.evidence_id)
        .collect();
    let custody_rows: Vec<CustodyJoinRow> = sqlx::query_as(
        r#"SELECT c.id, c.notice, c.comments, c.fk_operator, c.created_at,
                      e.ref_right AS event_ref, s.ref_right AS statement_ref
                 FROM isahl."zc_id_oper-custody" c
                 LEFT JOIN isahl.zc_id_operation_rr_event e
                   ON e.ref_left = c.id AND e.deleted_at IS NULL
                 LEFT JOIN isahl.zc_id_operation_rr_statement s
                   ON s.ref_left = c.id AND s.deleted_at IS NULL
                WHERE c.deleted_at IS NULL
                  AND (e.ref_right = ANY($1) OR s.ref_right = ANY($2))
                ORDER BY c.created_at, c.id"#,
    )
    .bind(&event_ids)
    .bind(&statement_ids)
    .fetch_all(pool)
    .await
    .map_err(AliothError::from_sqlx)?;
    if custody_rows.is_empty() {
        return Err(AliothError::BadRequest(
            "证据包缺少保管链记录（custody 不得为空；先经保管事件端点登记获取/封存）".into(),
        ));
    }
    let mut custody_records: Vec<CustodyRecord> = Vec::new();
    for (seq, row) in custody_rows.into_iter().enumerate() {
        let evidence_ref = row.6.or(row.5).map(|v| v.to_string());
        custody_records.push(CustodyRecord {
            seq: (seq + 1) as u64,
            at: row.4.to_rfc3339_opts(chrono::SecondsFormat::Secs, true),
            action: row.1,
            actor: row.3.map(|v| v.to_string()).unwrap_or_default(),
            evidence_ref,
            note: row.2,
        });
    }

    // ── 版本：同 selection 既有封存数 + 1（幂等由 seal code 唯一性兜底）──
    let package_id = format!("PKG-{selection_id}");
    let sealed: i64 = sqlx::query_scalar(
        r#"SELECT COUNT(*) FROM "isahl"."zc_id_audi-project"
            WHERE code LIKE 'EP-PKG-' || $1::text || '-v%'"#,
    )
    .bind(selection_id.to_string())
    .fetch_one(pool)
    .await
    .map_err(AliothError::from_sqlx)?;

    Ok(PackageSpec {
        package_id,
        case_id: case_id.to_string(),
        selection_id: Some(selection_id.to_string()),
        version: (sealed + 1) as u32,
        classification: req
            .classification
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("internal")
            .to_string(),
        share_policy: req
            .share_policy
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("need-to-know")
            .to_string(),
        created_at: chrono::Utc::now().to_rfc3339(),
        created_by: user_id.to_string(),
        custody: custody_records,
        members: spec_members,
    })
}

/// 事实 → 原件 溯源链（与 `investigation-case` risk_evaluation::load_provenance 同构；
/// archive 侧内联，改动 MUST 双侧同步）：
/// `CF-` 候选(timeline.factId) → `XR-` 运行(meta.pipeline.artifactId) → `SA-` 原件
/// (ak_attachment[1] = fileId)。封存者须对原件可见；任一跳不可解析 ⇒ 该事实无原件。
async fn resolve_fact_artifacts(
    pool: &PgPool,
    user_id: i64,
    fact_ids: &[String],
) -> Result<std::collections::BTreeMap<i64, (i64, i64)>, AliothError> {
    let mut out: std::collections::BTreeMap<i64, (i64, i64)> = std::collections::BTreeMap::new();
    if fact_ids.is_empty() {
        return Ok(out);
    }
    // 事实 → 运行（经晋级候选的 runId）。
    let cand_rows: Vec<(String, Option<String>)> = sqlx::query_as(
        // 候选行已迁 ext_cta_extract（migrate-extraction-store-to-ext-adapter）。
        r#"SELECT timeline->>'factId' AS fact_id, timeline->>'runId' AS run_id
             FROM ext_cta_extract.candidate_fact
            WHERE deleted_at IS NULL
              AND timeline->>'reviewStatus' = 'promoted'
              AND timeline->>'factId' = ANY($1)"#,
    )
    .bind(fact_ids)
    .fetch_all(pool)
    .await
    .map_err(AliothError::from_sqlx)?;
    let run_by_fact: std::collections::BTreeMap<i64, i64> = cand_rows
        .into_iter()
        .filter_map(|(fact, run)| Some((fact.parse::<i64>().ok()?, run?.parse::<i64>().ok()?)))
        .collect();
    if run_by_fact.is_empty() {
        return Ok(out);
    }
    let run_ids: Vec<i64> = run_by_fact.values().copied().collect();
    // 运行 → 原件（meta.pipeline.artifactId）。
    let run_rows: Vec<(i64, Option<String>)> = sqlx::query_as(
        r#"SELECT id, meta->'pipeline'->>'artifactId' AS artifact
             FROM ext_cta_extract.extraction_run
            WHERE deleted_at IS NULL AND id = ANY($1)"#,
    )
    .bind(&run_ids)
    .fetch_all(pool)
    .await
    .map_err(AliothError::from_sqlx)?;
    let artifact_by_run: std::collections::BTreeMap<i64, i64> = run_rows
        .into_iter()
        .filter_map(|(run, artifact)| Some((run, artifact?.parse::<i64>().ok()?)))
        .collect();
    if artifact_by_run.is_empty() {
        return Ok(out);
    }
    let artifact_ids: Vec<i64> = artifact_by_run.values().copied().collect();
    // 原件行 + 封存者可见集交集（不可见 ⇒ 无原件伴随，不披露存在性）。
    let artifact_visible =
        common::ngac_org::resolve_visible_ids(pool, user_id, "source_artifacts", "read")
            .await?
            .visible_ids;
    let sa_rows: Vec<(i64, Option<i64>)> = sqlx::query_as(
        r#"SELECT id, file_id FROM ext_cta_source.source_artifact
            WHERE deleted_at IS NULL AND id = ANY($1)"#,
    )
    .bind(&artifact_ids)
    .fetch_all(pool)
    .await
    .map_err(AliothError::from_sqlx)?;
    let file_by_artifact: std::collections::BTreeMap<i64, i64> = sa_rows
        .into_iter()
        .filter_map(|(artifact, file_id)| Some((artifact, file_id?)))
        .collect();
    for (fact, run) in run_by_fact {
        if let Some(&artifact) = artifact_by_run.get(&run) {
            if let Some(&file_id) = file_by_artifact.get(&artifact) {
                let visible = match artifact_visible.as_deref() {
                    Some(ids) => ids.contains(&artifact),
                    None => true,
                };
                if visible {
                    out.insert(fact, (artifact, file_id));
                }
            }
        }
    }
    Ok(out)
}

/// spec 驱动的封存（模型就绪后的落库路径；测试与后续接线复用）。
///
/// 顺序：渲染（含自检）→ 上传 spec/manifest/回执附件 → 单事务写
/// `zc_id_audi-project`（`audit-writer`）+ `ak_attachment` + `audit_outbox`。
/// 事务失败 ⇒ 回滚业务记录与 outbox，并尽力删除已上传附件。
pub async fn seal_from_spec(
    pool: &PgPool,
    user_id: i64,
    spec: PackageSpec,
) -> Result<SealDto, AliothError> {
    let (rendered, _manifest) = render_spec(pool, &spec).await?;
    let receipt: Receipt =
        serde_json::from_slice(&rendered.receipt_json).map_err(AliothError::Serialization)?;
    let spec_json = serde_json::to_vec(&spec).map_err(AliothError::Serialization)?;

    let spec_file = upload_attachment(
        pool,
        &format!("{}-spec.json", spec.package_id),
        "application/json",
        spec_json,
        user_id,
    )
    .await?;
    let manifest_file = upload_attachment(
        pool,
        &format!("{}-manifest.json", spec.package_id),
        "application/json",
        rendered.manifest_json.clone(),
        user_id,
    )
    .await?;
    let receipt_file = upload_attachment(
        pool,
        &format!("{}-receipt.json", spec.package_id),
        "application/json",
        rendered.receipt_json.clone(),
        user_id,
    )
    .await?;

    let attachments = vec![spec_file, manifest_file, receipt_file];
    let code = format!("{SEAL_CODE_PREFIX}{}-v{}", spec.package_id, spec.version);
    let notice = format!("调查证据包 {} 版本 {}", spec.package_id, spec.version);
    let comments = format!(
        "格式 {FORMAT_VERSION}；密级 {}；分享策略 {}；生成器 {}",
        spec.classification,
        spec.share_policy,
        receipt.generator_version.as_deref().unwrap_or("-")
    );

    let write = async {
        let mut tx = pool.begin().await.map_err(AliothError::from)?;
        let (dk_scene, dk_factor, dk_function) =
            ontology_binding::resolve_conn(&mut tx, SEAL_COORD)
                .await
                .map_err(AliothError::from)?;
        let (dk_scene, dk_factor, dk_function) = match (dk_scene, dk_factor, dk_function) {
            (Some(scene), Some(factor), Some(function)) => (scene, factor, function),
            _ => {
                return Err(AliothError::Internal(format!(
                    "封存审计项目坐标 {:?} 无法解析（模型维度行缺失）",
                    SEAL_COORD
                )))
            }
        };
        let input = audit_writer::AuditProjectInput {
            code: code.clone(),
            notice: notice.clone(),
            comments: Some(comments.clone()),
            fk_launcher: None,
            ak_source: None,
            dk_scene,
            dk_factor,
            dk_function,
        };
        let id = audit_writer::insert_audit_project_tx(&mut tx, &input, user_id).await?;
        // 附件引用（audit-writer 未暴露附件参数；同事务限定真实列写入）。
        sqlx::query(
            r#"UPDATE "isahl"."zc_id_audi-project"
                  SET ak_attachment = $2, updated_at = NOW(), updated_by_id = $3
                WHERE id = $1"#,
        )
        .bind(id)
        .bind(&attachments)
        .bind(user_id)
        .execute(&mut *tx)
        .await
        .map_err(AliothError::from_sqlx)?;
        let event = crud::audit_outbox::OutboxEvent::for_table(
            "isahl.zc_id_audi-project",
            id,
            crud::audit_outbox::AuditAction::Insert,
        )
        .with_user(user_id);
        crud::audit_outbox::enqueue_conn(&mut tx, &event)
            .await
            .map_err(AliothError::from_sqlx)?;
        let created_at: chrono::DateTime<chrono::Utc> = sqlx::query_scalar(
            r#"SELECT created_at FROM "isahl"."zc_id_audi-project" WHERE id = $1"#,
        )
        .bind(id)
        .fetch_one(&mut *tx)
        .await
        .map_err(AliothError::from_sqlx)?;
        tx.commit().await.map_err(AliothError::from)?;
        Ok::<_, AliothError>((id, created_at))
    }
    .await;

    let (id, created_at) = match write {
        Ok(value) => value,
        Err(error) => {
            let service = file_service(pool);
            for file_id in attachments {
                let _ = service.delete(file_id, Some(user_id)).await;
            }
            return Err(error);
        }
    };

    Ok(SealDto {
        id,
        code,
        package_id: spec.package_id.clone(),
        case_id: spec.case_id.clone(),
        selection_id: spec.selection_id.clone(),
        version: spec.version,
        content_digest: rendered.content_digest,
        package_digest: rendered.package_digest,
        generator_version: receipt.generator_version.unwrap_or_default(),
        classification: spec.classification.clone(),
        share_policy: spec.share_policy.clone(),
        created_at: created_at.to_rfc3339(),
        created_by: spec.created_by.clone(),
        attachments: attachments.iter().map(|id| id.to_string()).collect(),
    })
}

// ── 读径：封存记录 / 下载 / 核验 ────────────────────────────────────────────

struct SealRow {
    id: i64,
    code: String,
    attachments: Vec<i64>,
    created_at: chrono::DateTime<chrono::Utc>,
}

async fn load_seal(pool: &PgPool, user_id: i64, seal_id: i64) -> Result<SealRow, AliothError> {
    let visible =
        common::ngac_org::resolve_visible_ids(pool, user_id, RESOURCE_EVIDENCE_PACKAGES, "read")
            .await?
            .visible_ids;
    let row = sqlx::query(
        r#"SELECT id, code, ak_attachment, created_at
             FROM "isahl"."zc_id_audi-project"
            WHERE id = $1 AND deleted_at IS NULL AND code LIKE 'EP-%'
              AND ($2::boolean OR id = ANY($3))
            LIMIT 1"#,
    )
    .bind(seal_id)
    .bind(visible.is_none())
    .bind(visible.as_deref())
    .fetch_optional(pool)
    .await
    .map_err(AliothError::from_sqlx)?
    .ok_or_else(|| {
        AliothError::NotFound(format!("{RESOURCE_EVIDENCE_PACKAGES} {seal_id} 不存在"))
    })?;
    let id: i64 = row.try_get("id").map_err(AliothError::from_sqlx)?;
    let code: String = row.try_get("code").map_err(AliothError::from_sqlx)?;
    let attachments: Option<Vec<i64>> = row
        .try_get("ak_attachment")
        .map_err(AliothError::from_sqlx)?;
    let created_at: chrono::DateTime<chrono::Utc> =
        row.try_get("created_at").map_err(AliothError::from_sqlx)?;
    Ok(SealRow {
        id,
        code,
        attachments: attachments.unwrap_or_default(),
        created_at,
    })
}

async fn read_attachment(pool: &PgPool, file_id: i64) -> Result<Vec<u8>, AliothError> {
    Ok(file_service(pool)
        .download(file_id)
        .await
        .map_err(file_err)?
        .data)
}

/// 从封存记录重建 ZIP + 回执（同一封存版本 MUST 字节相同）。
pub async fn render_sealed(
    pool: &PgPool,
    user_id: i64,
    standalone: bool,
    seal_id: i64,
) -> Result<DownloadPayload, AliothError> {
    let seal = load_seal(pool, user_id, seal_id).await?;
    require_resource_access_with_mode(
        pool,
        user_id,
        RESOURCE_EVIDENCE_PACKAGES,
        seal.id,
        "read",
        standalone,
    )
    .await?;
    if seal.attachments.len() < 3 {
        return Err(AliothError::Internal(format!(
            "封存记录 {} 附件不足（spec/manifest/回执 三件套缺失）",
            seal.id
        )));
    }
    // 顺序固定：[spec, manifest, receipt]（封存写径约定）。
    let spec_json = read_attachment(pool, seal.attachments[0]).await?;
    let sealed_manifest = read_attachment(pool, seal.attachments[1]).await?;
    let receipt_json = read_attachment(pool, seal.attachments[2]).await?;
    let spec: PackageSpec =
        serde_json::from_slice(&spec_json).map_err(AliothError::Serialization)?;
    let receipt = Receipt::from_json_bytes(&receipt_json)
        .map_err(|message| AliothError::Internal(format!("封存回执不可读：{message}")))?;

    let (rendered, _manifest) = render_spec(pool, &spec).await?;
    if rendered.manifest_json != sealed_manifest {
        return Err(AliothError::Conflict(format!(
            "封存记录 {} 的 manifest 与重建结果不一致（封存规格被改动或生成器版本漂移）",
            seal.id
        )));
    }
    if !rendered
        .package_digest
        .eq_ignore_ascii_case(&receipt.package_digest)
        || !rendered
            .content_digest
            .eq_ignore_ascii_case(&receipt.content_digest)
    {
        return Err(AliothError::Conflict(format!(
            "封存记录 {} 重建哈希与回执不符（content {} vs {}；package {} vs {}）",
            seal.id,
            rendered.content_digest,
            receipt.content_digest,
            rendered.package_digest,
            receipt.package_digest
        )));
    }
    let filename = format!("{}.zip", seal.code);
    Ok(DownloadPayload {
        bytes: rendered.zip,
        receipt,
        filename,
    })
}

/// `GET /evidence-packages/{id}`：封存记录元数据（不返回 ZIP 字节）。
pub async fn get_seal(pool: &PgPool, user_id: i64, seal_id: i64) -> Result<SealDto, AliothError> {
    let seal = load_seal(pool, user_id, seal_id).await?;
    let receipt_bytes = if seal.attachments.len() >= 3 {
        read_attachment(pool, seal.attachments[2]).await?
    } else {
        Vec::new()
    };
    let receipt = Receipt::from_json_bytes(&receipt_bytes)
        .map_err(|message| AliothError::Internal(format!("封存回执不可读：{message}")))?;
    Ok(SealDto {
        id: seal.id,
        code: seal.code.clone(),
        package_id: receipt.package_id.clone(),
        case_id: String::new(),
        selection_id: None,
        version: receipt.version,
        content_digest: receipt.content_digest.clone(),
        package_digest: receipt.package_digest.clone(),
        generator_version: receipt.generator_version.unwrap_or_default(),
        classification: receipt.classification.unwrap_or_default(),
        share_policy: receipt.share_policy.unwrap_or_default(),
        created_at: seal.created_at.to_rfc3339(),
        created_by: receipt.sealed_by.unwrap_or_default(),
        attachments: seal.attachments.iter().map(|id| id.to_string()).collect(),
    })
}

/// `GET /evidence-packages/{id}/receipt`：服务端落库的回执 JSON（离线核验输入）。
///
/// 授权面与 `GET /evidence-packages/{id}` 同源（`load_seal` 的 NGAC 可见性判定）。
/// 原样返回封存时落库的附件第 3 项（`[spec, manifest, receipt]` 顺序固定），
/// 以便离线核验器直接比对服务端回执；回执损坏不得以 200 流出。
pub async fn get_receipt(
    pool: &PgPool,
    user_id: i64,
    seal_id: i64,
    standalone: bool,
) -> Result<(Vec<u8>, String), AliothError> {
    let seal = load_seal(pool, user_id, seal_id).await?;
    // 与下载路径同口径的行级 read 判定（`load_seal` 的可见集之外再走一次资源动作探针）。
    require_resource_access_with_mode(
        pool,
        user_id,
        RESOURCE_EVIDENCE_PACKAGES,
        seal.id,
        "read",
        standalone,
    )
    .await?;
    if seal.attachments.len() < 3 {
        return Err(AliothError::NotFound(format!(
            "封存记录 {} 缺少回执附件",
            seal.id
        )));
    }
    let bytes = read_attachment(pool, seal.attachments[2]).await?;
    Receipt::from_json_bytes(&bytes)
        .map_err(|message| AliothError::Internal(format!("封存回执不可读：{message}")))?;
    Ok((bytes, seal.code.clone()))
}

/// `POST /evidence-packages/{id}/verify`：与服务端封存记录比对后的核验结论。
pub async fn verify_against_seal(
    pool: &PgPool,
    user_id: i64,
    standalone: bool,
    seal_id: i64,
) -> Result<PackageVerifyDto, AliothError> {
    let payload = render_sealed(pool, user_id, standalone, seal_id).await?;
    let report: VerificationReport = verify_package(&payload.bytes, Some(&payload.receipt));
    Ok(PackageVerifyDto {
        status: report.status.as_str().to_string(),
        trusted_origin: report.trusted_origin,
        content_digest: report.content_digest,
        package_digest: report.package_digest,
        members_checked: report.members_checked,
        issues: report
            .issues
            .iter()
            .map(|issue| format!("{}:{}", issue.code, issue.message))
            .collect(),
    })
}
