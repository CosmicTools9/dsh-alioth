//! 实例附件 Handler（instance-attachment-actions，add-approval-attachments）
//!
//! 附件 = 一次留痕动作（复用 `zc_id_deta-opinion` 意见留痕通道；notice=`审批附件`
//! 承载行，`ak_attachment` 落 file-manager file id 数组）——零新表零 DDL（意见叶表
//! 列已存在；文件体走 Gateway 既有 `GET /api/files/{id}` 下载与行级授权）。
//!
//! - `POST /approval-instances/{id}/attachments`（body `{fileIds: [zuid]}`）— 上传后
//!   挂引用（悬空 file id → 400 不落）
//! - `GET  /approval-instances/{id}/attachments` — 实例全部意见行附件并集投影
//!   （去重；name/size/uploader/time；同 driver_directory 投影形态）
//! - `DELETE /approval-instances/{id}/attachments/{fileId}` — 摘除（uploader 本人或
//!   admin UA 成员；从承载行数组移除该 id，行保留作留痕）

use actix_web::{web, HttpRequest, HttpResponse};
use common::context;
use common::error::AliothError as ApiError;
use common::permissions::{is_admin_user, require_row_or_collection_access};
use common::ApiResponse;
use serde::Deserialize;
use sqlx::PgPool;

use super::approve_reject::{assert_files_exist, today_date_anchor};
use super::instance_detail::load_attachments;

/// 承载意见行 notice（留痕语义；非审批动作面——时间线按附件类呈现）
pub const ATTACHMENT_NOTICE: &str = "审批附件";

#[derive(Debug, Deserialize)]
pub struct AddAttachmentsBody {
    /// file-manager file id（zuid 字符串序列化；先经 `POST /api/files` 上传获得）
    #[serde(default, with = "common::serde_zuid::seq")]
    pub file_ids: Vec<i64>,
}

/// 写承载意见行（notice=`审批附件`；ak_attachment 落数组；同意见写形坐标/时间锚）
async fn insert_attachment_opinion(
    pool: &PgPool,
    instance_id: i64,
    user_id: i64,
    file_ids: &[i64],
) -> Result<(), ApiError> {
    let date_anchor = today_date_anchor(pool).await?;
    let (dk_scene, dk_factor, dk_function) =
        crate::dk::resolve_ontology_coords_pool(pool, crate::dk::DkEntity::JcFtaNc).await?;
    sqlx::query(
        r#"INSERT INTO isahl."zc_id_deta-opinion"
           (id, notice, opinion, fk_list, fk_biller, ak_attachment, qk_date, created_at, dk_scene, dk_factor, dk_function)
           VALUES (isahl.gen_next_zuid(), $1, '', $2, $3, $4, $5, NOW(), $6, $7, $8)"#,
    )
    .bind(ATTACHMENT_NOTICE)
    .bind(instance_id)
    .bind(user_id)
    .bind(file_ids)
    .bind(Some(date_anchor))
    .bind(dk_scene)
    .bind(dk_factor)
    .bind(dk_function)
    .execute(pool)
    .await
    .map_err(|e| ApiError::Database(e.to_string()))?;
    Ok(())
}

/// POST /approval-instances/{id}/attachments
pub async fn add_attachments(
    pool: web::Data<PgPool>,
    req: HttpRequest,
    path: web::Path<i64>,
    body: web::Json<AddAttachmentsBody>,
) -> Result<HttpResponse, ApiError> {
    let instance_id = path.into_inner();
    let user_id = context::require_auth(&req)?;
    // 授权面与审批动作同源同动作（附件是审批协作面的一部分）
    require_row_or_collection_access(
        pool.get_ref(),
        user_id,
        "approval_instances",
        instance_id,
        "approve",
    )
    .await?;

    let file_ids = &body.file_ids;
    if file_ids.is_empty() {
        return Err(ApiError::Validation {
            field: "fileIds".into(),
            message: "fileIds 不能为空".into(),
        });
    }
    super::approve_reject::ensure_instance_exists(pool.get_ref(), instance_id).await?;
    assert_files_exist(pool.get_ref(), file_ids).await?;
    insert_attachment_opinion(pool.get_ref(), instance_id, user_id, file_ids).await?;

    Ok(
        HttpResponse::Ok().json(ApiResponse::success(serde_json::json!({
            "id": instance_id.to_string(),
            "attached": file_ids.len(),
        }))),
    )
}

/// GET /approval-instances/{id}/attachments
pub async fn list_attachments(
    pool: web::Data<PgPool>,
    req: HttpRequest,
    path: web::Path<i64>,
) -> Result<HttpResponse, ApiError> {
    let instance_id = path.into_inner();
    context::require_auth(&req)?;
    super::approve_reject::ensure_instance_exists(pool.get_ref(), instance_id).await?;

    // 实例全部意见行的 ak_attachment 并集（去重保序）——含承载行与动作意见行
    let arrays: Vec<(Option<Vec<i64>>,)> = sqlx::query_as(
        r#"SELECT ak_attachment FROM isahl."zc_id_deta-opinion"
           WHERE fk_list = $1 AND deleted_at IS NULL AND ak_attachment IS NOT NULL"#,
    )
    .bind(instance_id)
    .fetch_all(pool.get_ref())
    .await
    .map_err(|e| ApiError::Database(e.to_string()))?;
    let arrays: Vec<Option<Vec<i64>>> = arrays.into_iter().map(|(a,)| a).collect();

    let mut seen = std::collections::HashSet::new();
    let mut ids = Vec::new();
    for arr in arrays.into_iter().flatten() {
        for fid in arr {
            if seen.insert(fid) {
                ids.push(fid);
            }
        }
    }
    let attachments = load_attachments(pool.get_ref(), &ids).await;
    Ok(HttpResponse::Ok().json(ApiResponse::success(attachments)))
}

/// DELETE /approval-instances/{id}/attachments/{fileId}
pub async fn remove_attachment(
    pool: web::Data<PgPool>,
    req: HttpRequest,
    path: web::Path<(i64, i64)>,
) -> Result<HttpResponse, ApiError> {
    let (instance_id, file_id) = path.into_inner();
    let user_id = context::require_auth(&req)?;
    require_row_or_collection_access(
        pool.get_ref(),
        user_id,
        "approval_instances",
        instance_id,
        "approve",
    )
    .await?;

    // 定位承载行（含该 file_id 的审批附件意见行）；无 → 404
    let row: Option<(i64, Option<Vec<i64>>)> = sqlx::query_as(
        r#"SELECT id, ak_attachment FROM isahl."zc_id_deta-opinion"
           WHERE fk_list = $1 AND notice = $2 AND deleted_at IS NULL
             AND $3 = ANY(ak_attachment)
           ORDER BY created_at DESC LIMIT 1"#,
    )
    .bind(instance_id)
    .bind(ATTACHMENT_NOTICE)
    .bind(file_id)
    .fetch_optional(pool.get_ref())
    .await
    .map_err(|e| ApiError::Database(e.to_string()))?;
    let Some((row_id, arr)) = row else {
        return Err(ApiError::NotFound(format!(
            "attachment {file_id} not found on instance {instance_id}"
        )));
    };

    // 摘除权限：承载行上传者本人 或 admin UA 成员
    let (biller,): (i64,) =
        sqlx::query_as(r#"SELECT fk_biller FROM isahl."zc_id_deta-opinion" WHERE id = $1"#)
            .bind(row_id)
            .fetch_one(pool.get_ref())
            .await
            .map_err(|e| ApiError::Database(e.to_string()))?;
    if biller != user_id && !is_admin_user(pool.get_ref(), user_id).await? {
        return Err(ApiError::Forbidden(format!(
            "only the uploader or an admin can remove attachment {file_id}"
        )));
    }

    // 数组移除该 id（行保留作留痕——审计连续性）
    let mut next = arr.unwrap_or_default();
    next.retain(|x| *x != file_id);
    sqlx::query(r#"UPDATE isahl."zc_id_deta-opinion" SET ak_attachment = $2 WHERE id = $1"#)
        .bind(row_id)
        .bind(&next)
        .execute(pool.get_ref())
        .await
        .map_err(|e| ApiError::Database(e.to_string()))?;

    Ok(
        HttpResponse::Ok().json(ApiResponse::success(serde_json::json!({
            "id": instance_id.to_string(),
            "removed": file_id.to_string(),
        }))),
    )
}

pub fn register(cfg: &mut web::ServiceConfig) {
    // 字面路径须在 approval_instance CRUD scope 之前（同 add-approver 族）
    cfg.service(
        web::resource("/approval-instances/{id}/attachments")
            .route(web::post().to(add_attachments))
            .route(web::get().to(list_attachments)),
    )
    .service(
        web::resource("/approval-instances/{id}/attachments/{fileId}")
            .route(web::delete().to(remove_attachment)),
    );
}
