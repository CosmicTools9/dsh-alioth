//! SourceArtifact 业务层 — 原件接收回执与封存（零 DDL，复用 file-manager 文件链）。
//!
//! 载体（design D4）：`zc_id_file-document` 文件行 + `zc_id_even-log` 接收回执行。
//! - `SourceArtifactInput` **不含 case_id**；归属只经请求/URL，不落任何成员表。
//! - 字节只经平台 file-manager（`FileService::download`）读取；不自建二进制存储。
//! - 回执 `timeline` 追加式：`acquired` → `sealed`（封存后拒绝再次封存/改写）。
//! - 文件 ACL = 平台 `files` 资源类型真实 NGAC 判定（`accessible_resource_ids`）。
//! - 三授权列（`ak_benefit_user`/`ak_permit_user`/`ak_access_user`）全空的文件拒绝登记。

use std::sync::Arc;

use common::ngac_org::accessible_resource_ids;
use common::AliothError;
use framework_file_manager::{
    resolve_local_root, FileManager, FileService, FileTableKind, SqlxFileRepository,
};
use serde::{Deserialize, Serialize};
use serde_json::json;
use sqlx::{PgPool, Row};

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct SourceArtifactInput {
    /// 已上传的平台文件 id（字符串承载）。
    #[serde(with = "common::serde_zuid")]
    pub file_id: i64,
    /// 来源端点 id（外部系统/连接端点）。
    #[serde(with = "common::serde_zuid")]
    pub source_endpoint_id: i64,
    /// 获取时间（RFC3339；回执首次步骤）。
    pub acquired_at: String,
    /// 密级/分类标签（人读）。
    pub classification: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct SourceArtifactDto {
    /// 回执事件行 id（字符串）。
    pub id: String,
    pub file_id: String,
    pub source_endpoint_id: String,
    pub acquired_at: String,
    pub classification: String,
    pub sealed: bool,
    pub sealed_at: Option<String>,
}

/// 平台 file-manager 服务（本地后端；根解析与门户/Gateway 同源 `resolve_local_root`）。
pub fn platform_file_service(pool: &PgPool) -> FileService {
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

fn err(e: framework_file_manager::FileError) -> AliothError {
    match e {
        framework_file_manager::FileError::NotFound(id) => {
            AliothError::NotFound(format!("文件 {id} 不存在"))
        }
        framework_file_manager::FileError::InvalidKey(msg)
        | framework_file_manager::FileError::Config(msg) => AliothError::BadRequest(msg),
        other => AliothError::Internal(other.to_string()),
    }
}

/// 文件行授权列三列全空 ⇒ 拒绝（预封存阶段也 MUST 有至少一个可判定的授权面）。
async fn ensure_file_authorized(pool: &PgPool, file_id: i64) -> Result<(), AliothError> {
    let (benefit, permit, access) = crate::repositories::file_authorization_ids(pool, file_id)
        .await?
        .ok_or_else(|| AliothError::NotFound(format!("文件 {file_id} 不存在")))?;
    let empty = |v: Option<Vec<i64>>| v.map(|x| x.is_empty()).unwrap_or(true);
    if empty(benefit) && empty(permit) && empty(access) {
        return Err(AliothError::BadRequest(
            "文件三授权列全空：拒绝登记原件（ak_benefit_user/ak_permit_user/ak_access_user）"
                .into(),
        ));
    }
    Ok(())
}

/// 回执可见性（生产资源类型 `source_artifacts`；文件 ACL 作为第二层）。
/// ext 行可见 = OA 三态可见集 ∪ 创建者/关联（行门同口径）。
async fn receipt_visible(
    pool: &PgPool,
    user_id: i64,
    receipt_id: i64,
) -> Result<bool, AliothError> {
    let visible = accessible_resource_ids(pool, user_id, "source_artifacts", "read")
        .await
        .map_err(AliothError::from_sqlx)?;
    Ok(visible.contains(&receipt_id)
        || crate::repositories::artifact_row_accessible(pool, user_id, receipt_id).await?)
}

/// 确保调用者的 per-user 直派 UA 存在（无 UA 则建并挂接）。
///
/// 创建者授权**不在业务写径物化**：`derive-creator-grants-from-lifecycle` 规定授权在判定时刻由
/// `zc_id_lifecycle.created_by_id` × 直派 `ngac_user_rr_attribute` 派生（`common::ngac_org`），
/// 业务面只落锚点 OA（`ensure_resource_oa`）与本函数的 UA 挂接。授权扇出（`grant_rights`）
/// 归管理员/增量授权面 ⇒ 此处出现即违约（`check-ngac-creator-grant-single-write` 判据②）。
async fn ensure_creator_ua(pool: &PgPool, user_id: i64) -> Result<(), AliothError> {
    // N2：行权只授予 per-user UA（不遍历/扩权用户持有的共享角色 UA）。
    crate::repositories::ensure_user_ua(pool, user_id).await
}

/// 文件读授权（真实 NGAC）：调用者可见集必须包含该文件。
async fn ensure_file_readable(
    pool: &PgPool,
    user_id: i64,
    file_id: i64,
) -> Result<(), AliothError> {
    let visible = accessible_resource_ids(pool, user_id, "files", "read")
        .await
        .map_err(AliothError::from_sqlx)?;
    if !visible.contains(&file_id) {
        return Err(AliothError::NotFound(format!("文件 {file_id} 不存在")));
    }
    Ok(())
}

/// 回执行 → DTO（`timeline` 数组内 `sealed` 步骤 = 封存态）。
fn dto_from_row(row: &sqlx::postgres::PgRow) -> Result<SourceArtifactDto, AliothError> {
    let id: i64 = row.try_get("id").map_err(AliothError::from_sqlx)?;
    // ext-adapter 载体（ext_cta_source.source_artifact）：标量列，非数组 ak_*。
    let notice: Option<String> = row
        .try_get("classification")
        .map_err(AliothError::from_sqlx)?;
    let file_id: i64 = row.try_get("file_id").map_err(AliothError::from_sqlx)?;
    let source_endpoint_id: i64 = row
        .try_get("source_endpoint_id")
        .map_err(AliothError::from_sqlx)?;
    let timeline: Option<serde_json::Value> =
        row.try_get("timeline").map_err(AliothError::from_sqlx)?;

    let steps = timeline
        .as_ref()
        .and_then(|t| t.as_array())
        .cloned()
        .unwrap_or_default();
    let acquired_at = steps
        .first()
        .and_then(|s| s.get("at"))
        .and_then(|v| v.as_str())
        .unwrap_or_default()
        .to_string();
    let sealed_at = steps
        .iter()
        .find(|s| s.get("label").and_then(|v| v.as_str()) == Some("sealed"))
        .and_then(|s| s.get("at"))
        .and_then(|v| v.as_str())
        .map(str::to_string);

    Ok(SourceArtifactDto {
        id: id.to_string(),
        file_id: file_id.to_string(),
        source_endpoint_id: source_endpoint_id.to_string(),
        acquired_at,
        classification: notice.unwrap_or_else(|| "unclassified".to_string()),
        sealed: sealed_at.is_some(),
        sealed_at,
    })
}

async fn load_receipt(pool: &PgPool, id: i64) -> Result<Option<SourceArtifactDto>, AliothError> {
    crate::ext_schema::ensure_ext_cta_source_schema(pool).await?;
    let row = crate::repositories::receipt_row(pool, id).await?;
    row.as_ref().map(dto_from_row).transpose()
}

/// 回执列表（仅返回调用者可见文件的回执；按 id 倒序，上限 200）。
pub async fn list_artifacts(
    pool: &PgPool,
    user_id: i64,
) -> Result<Vec<SourceArtifactDto>, AliothError> {
    let visible_files = accessible_resource_ids(pool, user_id, "files", "read")
        .await
        .map_err(AliothError::from_sqlx)?;
    let visible_receipts = accessible_resource_ids(pool, user_id, "source_artifacts", "read")
        .await
        .map_err(AliothError::from_sqlx)?;
    if visible_receipts.is_empty() {
        return Ok(Vec::new());
    }
    crate::ext_schema::ensure_ext_cta_source_schema(pool).await?;
    let rows = crate::repositories::receipt_rows(pool, 200).await?;
    let mut out = Vec::new();
    for row in &rows {
        let dto = dto_from_row(row)?;
        let receipt_id: i64 = dto.id.parse().unwrap_or_default();
        let Ok(file_id) = dto.file_id.parse::<i64>() else {
            continue;
        };
        let row_ok = visible_receipts.contains(&receipt_id)
            || crate::repositories::artifact_row_accessible(pool, user_id, receipt_id).await?;
        if row_ok && visible_files.contains(&file_id) {
            out.push(dto);
        }
    }
    Ok(out)
}

/// 登记接收回执（不落 case_id）。
pub async fn create_artifact(
    pool: &PgPool,
    user_id: i64,
    input: SourceArtifactInput,
) -> Result<SourceArtifactDto, AliothError> {
    crate::ext_schema::ensure_ext_cta_source_schema(pool).await?;
    ensure_file_authorized(pool, input.file_id).await?;
    // 文件行 OA 先行（幂等）：真实 ACL 判定的对象必须**先**存在——否则首次登记时
    // `accessible_resource_ids("files")` 无行 OA 候选，创建者派生可见性永远无法命中
    // （E2E 实测鸡生蛋：原序 OA 在判定之后才建 ⇒ 登记恒 404）。OA 本身不授任何权
    // （无 association），可见性仍由 creator 派生/关联判定收敛。
    common::ngac_grants::ensure_resource_oa(
        pool,
        &common::ngac_grants::ResourceOaSpec {
            o_name: format!("files-{}", input.file_id),
            resource_type: "files",
            resource_id: input.file_id,
            resource_identifier: Some("files"),
            created_by: Some(user_id),
            policy_class_name: Some("default"),
        },
    )
    .await
    .map_err(|e| AliothError::Internal(e.to_string()))?;
    ensure_file_readable(pool, user_id, input.file_id).await?;

    let timeline = json!([{
        "at": input.acquired_at,
        "step": 1,
        "label": "acquired"
    }]);
    let id: i64 = crate::repositories::insert_receipt(
        pool,
        &input.classification,
        &format!(
            "source_endpoint={}; classification={}; acquired_at={}",
            input.source_endpoint_id, input.classification, input.acquired_at
        ),
        input.file_id,
        input.source_endpoint_id,
        &timeline,
        user_id,
    )
    .await?;

    // 生产资源面：回执行 OA + 调用者直派 UA 的 read/update（Gateway PEP 判定对象）。
    common::ngac_grants::ensure_resource_oa(
        pool,
        &common::ngac_grants::ResourceOaSpec {
            o_name: format!("source_artifacts-{id}"),
            resource_type: "source_artifacts",
            resource_id: id,
            resource_identifier: Some("source_artifacts"),
            created_by: Some(user_id),
            policy_class_name: Some("default"),
        },
    )
    .await
    .map_err(|e| AliothError::Internal(e.to_string()))?;
    ensure_creator_ua(pool, user_id).await?;

    load_receipt(pool, id)
        .await?
        .ok_or_else(|| AliothError::Internal("回执写入后不可读".into()))
}

/// 回执读（`source_artifacts` 可见性；文件 ACL 第二层）。
pub async fn get_artifact(
    pool: &PgPool,
    user_id: i64,
    id: i64,
) -> Result<SourceArtifactDto, AliothError> {
    if !receipt_visible(pool, user_id, id).await? {
        return Err(AliothError::NotFound("原件回执不存在".into()));
    }
    let dto = load_receipt(pool, id)
        .await?
        .ok_or_else(|| AliothError::NotFound("原件回执不存在".into()))?;
    let file_id: i64 = dto.file_id.parse().unwrap_or_default();
    ensure_file_readable(pool, user_id, file_id).await?;
    Ok(dto)
}

/// 追加封存步骤（重复封存 ⇒ 409）。
pub async fn seal_artifact(
    pool: &PgPool,
    user_id: i64,
    id: i64,
) -> Result<SourceArtifactDto, AliothError> {
    let dto = get_artifact(pool, user_id, id).await?;
    if dto.sealed {
        return Err(AliothError::Conflict(
            "原件已封存：拒绝再次封存/改写".into(),
        ));
    }
    let file_id: i64 = dto
        .file_id
        .parse()
        .map_err(|_| AliothError::Internal("回执文件 id 非法".into()))?;
    let step = json!([{
        "at": chrono::Utc::now().to_rfc3339(),
        "step": 2,
        "label": "sealed"
    }]);
    // 封存 = 同一事务：追加 sealed 回执 + 文件归系统保全主体（三授权列清空、created_by 改系统）。
    // 通用文件面（/api/files/{id} 的 PUT/DELETE）以 `get_metadata_owned` 判定创建者 ⇒ 原用户此后
    // 得到 None，无法经通用面改写/删除；字节读取仍经 CTA 端点（FileService::download + checksum）。
    let mut tx = pool.begin().await.map_err(AliothError::from_sqlx)?;
    let updated = crate::repositories::append_seal_step(&mut *tx, &step, user_id, id).await?;
    if updated == 0 {
        return Err(AliothError::Conflict(
            "原件已封存：拒绝再次封存/改写".into(),
        ));
    }
    crate::repositories::seal_file_to_system(&mut *tx, user_id, file_id).await?;
    tx.commit().await.map_err(AliothError::from_sqlx)?;
    load_receipt(pool, id)
        .await?
        .ok_or_else(|| AliothError::Internal("封存后回执不可读".into()))
}

/// 内容字节（经平台 file-manager；授权先于取字节）。
pub async fn artifact_content(
    pool: &PgPool,
    user_id: i64,
    id: i64,
) -> Result<framework_file_manager::DownloadResult, AliothError> {
    let dto = get_artifact(pool, user_id, id).await?;
    let file_id: i64 = dto
        .file_id
        .parse()
        .map_err(|_| AliothError::Internal("回执文件 id 非法".into()))?;
    // 第二层：文件 ACL（`get_artifact` 已验回执可见性）。
    ensure_file_readable(pool, user_id, file_id).await?;
    platform_file_service(pool)
        .download(file_id)
        .await
        .map_err(err)
}

/// 供测试/调用方复用的文件上传（平台 file-manager 单源；不自建存储）。
pub async fn upload_file(
    pool: &PgPool,
    filename: &str,
    content_type: &str,
    data: Vec<u8>,
    auth_users: &[i64],
    user_id: i64,
) -> Result<i64, AliothError> {
    let mut req = framework_file_manager::UploadRequest::new(filename, content_type, data);
    req.table_kind = FileTableKind::Document;
    req.ak_access_user = Some(auth_users.to_vec());
    req.created_by_id = Some(user_id);
    let record = platform_file_service(pool)
        .upload("Alioth", req)
        .await
        .map_err(err)?;
    Ok(record.id)
}
