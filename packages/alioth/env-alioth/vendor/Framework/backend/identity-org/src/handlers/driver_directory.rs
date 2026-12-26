//! 司机名录（平台车队管理列表增强读径；2026-10-18）。
//!
//! `GET /natural-persons/enriched` —— 在自然人基表之上补三项（平台列表用）：
//! - **电话**：联系方式链（`zc_id_entity_rr_contacts` → `zc_id_contacts` →
//!   `zc_id_contacts_rr_infos` → `zc_id_info-telephone`，`default_info` 优先），
//!   回退 `comments` 文本里的电话；口径同 OA `DRIVER_PHONE_EXPR_SQL`。
//! - **主体**：雇佣桥 `zc_id_subj-org_rr_employee`（`ref_left = org`、`ref_right = 员工`）
//!   聚合组织 notice。
//! - **证件**：身份桥 `zc_id_entity_rr_identity` + 分类字典 + 有效期段（`qk_period`）。
//!
//! 只读；写径仍走通用 CRUD（`/natural-persons`）。
use actix_web::{web, HttpResponse};
use serde::Serialize;
use sqlx::PgPool;
use sqlx::Row;

use common::AliothError as ApiError;

#[derive(Serialize)]
struct EnrichedDriver {
    id: String,
    code: Option<String>,
    notice: Option<String>,
    #[serde(rename = "oNumber")]
    o_number: Option<String>,
    comments: Option<String>,
    #[serde(rename = "fkUser")]
    fk_user: Option<String>,
    phone: Option<String>,
    orgs: Option<String>,
    credentials: serde_json::Value,
    #[serde(rename = "createdAt")]
    created_at: Option<String>,
    /// 注册态（`zc_id_stus-entity`：ENT-PENDING 待审核 / ENT-ACTIVE 正常 / ENT-DISABLED 停用）
    #[serde(rename = "statusCode")]
    status_code: Option<String>,
    #[serde(rename = "statusLabel")]
    status_label: Option<String>,
    /// 待审核临时使用截止（建档 + 3 天；非 ENT-PENDING → null）
    #[serde(rename = "tempUntil")]
    temp_until: Option<String>,
    /// 曾被平台审核通过（ENTAP 事件）
    #[serde(rename = "approvedOnce")]
    approved_once: bool,
    /// 可用性机读码（free / occupied / accident；与门户 availability_display 同口径）
    #[serde(rename = "availability")]
    availability: Option<String>,
}

/// 待审核临时使用窗口（天）——与门户 `portal_write::plates::TEMP_USE_DAYS` 同值同义。
const TEMP_USE_DAYS: i64 = 3;

pub fn configure(cfg: &mut web::ServiceConfig) {
    cfg.route("/natural-persons/enriched", web::get().to(list_enriched))
        .route("/natural-persons/{id}/status", web::put().to(set_status))
        .route(
            "/entities/{entity_id}/attachments/{file_id}",
            web::delete().to(detach_attachment),
        );
}

/// `DELETE /entities/{entity_id}/attachments/{file_id}` —— 摘除实体证件附件引用。
///
/// 附件归属 = 身份桥 `zc_id_entity_rr_identity` → `zc_id_identity.ak_attachment`；
/// 只摘引用，不删文件行（文件可能被其他实体复用）。司机/车辆共用（均为实体）。
async fn detach_attachment(
    pool: web::Data<PgPool>,
    req: actix_web::HttpRequest,
    path: web::Path<(i64, i64)>,
) -> Result<HttpResponse, ApiError> {
    let user_id = common::context::require_auth(&req)?;
    let (entity_id, file_id) = path.into_inner();
    let updated: Option<i64> = sqlx::query_scalar(
        r#"UPDATE "isahl"."zc_id_identity" i
              SET ak_attachment = array_remove(i.ak_attachment, $2::bigint),
                  updated_at = NOW(), updated_by_id = $3
             FROM "isahl"."zc_id_entity_rr_identity" r
            WHERE r.ref_left = $1 AND r.ref_right = i.id
              AND r.deleted_at IS NULL AND i.deleted_at IS NULL
              AND $2 = ANY(COALESCE(i.ak_attachment, '{}'::bigint[]))
            RETURNING i.id"#,
    )
    .bind(entity_id)
    .bind(file_id)
    .bind(user_id)
    .fetch_optional(pool.get_ref())
    .await
    .map_err(|e| ApiError::Internal(format!("附件摘除失败: {e}")))?;
    if updated.is_none() {
        return Ok(HttpResponse::NotFound().json(serde_json::json!({
            "code": "ATTACHMENT_NOT_FOUND", "message": "附件不存在或不属于该实体",
        })));
    }
    Ok(HttpResponse::Ok().json(serde_json::json!({ "ok": true })))
}

#[derive(serde::Deserialize)]
struct SetStatusBody {
    #[serde(rename = "statusCode", alias = "status_code")]
    status_code: Option<String>,
}

/// `PUT /natural-persons/{id}/status` —— 司机注册态（平台审核：通过 = `ENT-ACTIVE`，
/// 驳回 = `ENT-DISABLED`；用户 2026-10-20「永久用要在平台审核才行」）。
///
/// 与车辆状态端点同语义：白名单二值、字典反查、存在性 → `common::status::upsert_status_tx`
/// （状态桥唯一键 ref_left，转状态不重置 created_at ⇒ 临时窗口锚点不变）。
async fn set_status(
    pool: web::Data<PgPool>,
    req: actix_web::HttpRequest,
    path: web::Path<i64>,
    body: web::Json<SetStatusBody>,
) -> Result<HttpResponse, ApiError> {
    let _user_id = common::context::require_auth(&req)?;
    let driver_id = path.into_inner();
    let code = body.status_code.as_deref().map(str::trim).unwrap_or("");
    if !matches!(code, "ENT-ACTIVE" | "ENT-DISABLED") {
        return Ok(HttpResponse::BadRequest().json(serde_json::json!({
            "code": "UNSUPPORTED_STATUS",
            "message": format!(
                "statusCode 仅支持 ENT-ACTIVE（通过）/ ENT-DISABLED（驳回/停用），收到: {code}"
            ),
        })));
    }
    let status_id: Option<i64> = sqlx::query_scalar(
        r#"SELECT id FROM "isahl"."zc_id_stus-entity"
           WHERE code = $1 AND deleted_at IS NULL ORDER BY id LIMIT 1"#,
    )
    .bind(code)
    .fetch_optional(pool.get_ref())
    .await
    .map_err(|e| ApiError::Internal(format!("实体状态字典查询失败: {e}")))?;
    let Some(status_id) = status_id else {
        return Ok(HttpResponse::BadRequest().json(serde_json::json!({
            "code": "UNKNOWN_STATUS", "message": "实体状态字典项不存在",
        })));
    };
    let exists: Option<i64> = sqlx::query_scalar(
        r#"SELECT id FROM "isahl"."zc_id_empl-natural"
           WHERE id = $1 AND deleted_at IS NULL LIMIT 1"#,
    )
    .bind(driver_id)
    .fetch_optional(pool.get_ref())
    .await
    .map_err(|e| ApiError::Internal(format!("司机存在性查询失败: {e}")))?;
    if exists.is_none() {
        return Ok(HttpResponse::NotFound().json(serde_json::json!({
            "code": "DRIVER_NOT_FOUND", "message": "司机不存在",
        })));
    }
    let mut tx = pool
        .begin()
        .await
        .map_err(|e| ApiError::Internal(format!("司机状态事务开启失败: {e}")))?;
    common::status::upsert_status_tx(&mut tx, driver_id, status_id, _user_id)
        .await
        .map_err(|e| ApiError::Internal(format!("司机状态写入失败: {e}")))?;
    // 审核通过留痕（用户 2026-10-21「已审核过的可直接启用」）：幂等落
    // `zc_id_even-approve`（code `ENTAP-{司机id}`），门户据此允许停用后直接启用。
    if code == "ENT-ACTIVE" {
        let (form, layer) =
            trigger_registry::lifecycle::derive_form_type("↑_NA").ok_or_else(|| {
                ApiError::Internal("审核留痕 function code ↑_NA 无法派生类列".to_string())
            })?;
        sqlx::query(
            r#"INSERT INTO "isahl"."zc_id_appr-authorization"
                   (id, code, notice, created_by_id, dk_scene, dk_factor, dk_function, _f_, _t_)
               SELECT isahl.gen_next_zuid(), 'ENTAP-' || $1, '实体审核通过', $2,
                      (SELECT id FROM "isahl"."zc_id_scene" WHERE code = 'JC' AND deleted_at IS NULL LIMIT 1),
                      (SELECT id FROM "isahl"."zc_id_factor" WHERE code = 'FTA' AND deleted_at IS NULL LIMIT 1),
                      (SELECT id FROM "isahl"."zc_id_function" WHERE code = '↑_NA' AND deleted_at IS NULL LIMIT 1),
                      $3, $4
                WHERE NOT EXISTS (
                    SELECT 1 FROM "isahl"."zc_id_appr-authorization"
                     WHERE code = 'ENTAP-' || $1 AND deleted_at IS NULL)"#,
        )
        .bind(driver_id)
        .bind(_user_id)
        .bind(form)
        .bind(layer)
        .execute(&mut *tx)
        .await
        .map_err(|e| ApiError::Internal(format!("司机审核留痕写入失败: {e}")))?;
    }
    tx.commit()
        .await
        .map_err(|e| ApiError::Internal(format!("司机状态提交失败: {e}")))?;
    Ok(HttpResponse::Ok().json(serde_json::json!({
        "ok": true, "statusCode": code,
    })))
}

async fn list_enriched(pool: web::Data<PgPool>) -> Result<HttpResponse, ApiError> {
    // 静态 SQL（raw-sql-escape 门禁）；电话链口径同 OA `DRIVER_PHONE_EXPR_SQL`
    let sql = r#"SELECT e.id::text AS id, e.code, e.notice, e.o_number, e.comments,
                  e.fk_user::text AS fk_user, e.created_at::text AS created_at,
                  COALESCE((SELECT t.notice FROM "isahl"."zc_id_entity_rr_contacts" rc
                     JOIN "isahl"."zc_id_contacts" c ON c.id = rc.ref_right AND c.deleted_at IS NULL
                     JOIN "isahl"."zc_id_contacts_rr_infos" ri ON ri.ref_left = c.id AND ri.deleted_at IS NULL
                     JOIN "isahl"."zc_id_info-telephone" t ON t.id = ri.ref_right AND t.deleted_at IS NULL
                    WHERE rc.ref_left = e.id AND rc.deleted_at IS NULL
                    ORDER BY ri.default_info DESC NULLS LAST, t.id DESC LIMIT 1),
                  substring(e.comments from '电话[:：]?\s*([0-9+\-]{5,20})')) AS phone,
                  (SELECT string_agg(DISTINCT o.notice, ' / ' ORDER BY o.notice)
                     FROM "isahl"."zc_id_subj-org_rr_employee" emp
                     JOIN "isahl"."zc_id_subj-org" o ON o.id = emp.ref_left AND o.deleted_at IS NULL
                    WHERE emp.ref_right = e.id AND emp.deleted_at IS NULL) AS orgs,
                  COALESCE((SELECT jsonb_agg(jsonb_build_object(
                              'type', c.notice, 'code', c.code, 'no', i.identity,
                              'validFrom', to_char(sg.date_st AT TIME ZONE 'UTC', 'YYYY-MM-DD'), 'validTo', to_char(sg.date_ed AT TIME ZONE 'UTC', 'YYYY-MM-DD'), 'fileIds', to_jsonb(i.ak_attachment), 'files', COALESCE((SELECT jsonb_agg(jsonb_build_object('id', f.id, 'name', f.notice, 'size', f.qk_size, 'createdAt', f.created_at) ORDER BY f.created_at NULLS LAST, f.id) FROM "isahl"."zc_id_file-document" f WHERE f.id = ANY(i.ak_attachment) AND f.deleted_at IS NULL), '[]'::jsonb)) ORDER BY c.code)
                     FROM "isahl"."zc_id_entity_rr_identity" r
                     JOIN "isahl"."zc_id_identity" i ON i.id = r.ref_right AND i.deleted_at IS NULL
                     JOIN "isahl"."zc_id_cate-identity" c ON c.id = i.ck_category AND c.deleted_at IS NULL
                     LEFT JOIN "isahl"."zc_id_segm-date" sg ON sg.id = r.qk_period AND sg.deleted_at IS NULL
                    WHERE r.ref_left = e.id AND r.deleted_at IS NULL), '[]'::jsonb) AS credentials,
                  st.code AS status_code, st.notice AS status_label, st.status_created_at,
                  EXISTS (SELECT 1 FROM "isahl"."zc_id_even-approve" ea
                           WHERE ea.code = 'ENTAP-' || e.id AND ea.deleted_at IS NULL) AS approved_once,
                  CASE WHEN occ.accident THEN 'accident'
                       WHEN occ.busy THEN 'occupied'
                       ELSE 'free' END AS availability
             FROM "isahl"."zc_id_empl-natural" e
             LEFT JOIN LATERAL (
                 SELECT se.code, se.notice, ps.created_at AS status_created_at
                   FROM "isahl"."zc_id_lifecycle_r_primary-status" ps
                   JOIN "isahl"."zc_id_stus-entity" se
                     ON se.id = ps.ref_right AND se.deleted_at IS NULL
                  WHERE ps.ref_left = e.id AND ps.deleted_at IS NULL
                  ORDER BY ps.id DESC LIMIT 1
             ) st ON TRUE
             LEFT JOIN LATERAL (
                 SELECT COUNT(*) > 0 AS busy,
                        COALESCE(BOOL_OR(wst.code = 'ST-ACCIDENT'), FALSE) AS accident
                   FROM "isahl"."zc_id_oper-transport_tracking" t
                   JOIN "isahl"."zc_id_orde-land" wb
                     ON wb.code = t.code AND wb.deleted_at IS NULL
                   LEFT JOIN "isahl"."zc_id_lifecycle_r_primary-status" wls
                          ON wls.ref_left = wb.id AND wls.deleted_at IS NULL
                   LEFT JOIN "isahl".zc_id_status wst
                          ON wst.id = wls.ref_right AND wst.deleted_at IS NULL
                  WHERE t.fk_operator = e.id AND t.deleted_at IS NULL
                    AND wb.code LIKE 'WB-%'
                    AND COALESCE(wst.code, '') <> ALL(ARRAY[
                        'ST-SIGNED','ST-CANCELLED','ST-CLOSED','ST-COMPLETED','ST-SETTLED'])
             ) occ ON TRUE
            WHERE e.deleted_at IS NULL
            ORDER BY e.created_at DESC NULLS LAST, e.id DESC"#;
    let rows = sqlx::query(sql)
        .fetch_all(pool.get_ref())
        .await
        .map_err(|e| ApiError::Internal(format!("司机增强列表查询失败: {e}")))?;
    let items: Vec<EnrichedDriver> = rows
        .into_iter()
        .map(|r| EnrichedDriver {
            id: r.get("id"),
            code: r.get("code"),
            notice: r.get("notice"),
            o_number: r.get("o_number"),
            comments: r.get("comments"),
            fk_user: r.get("fk_user"),
            phone: r.get("phone"),
            orgs: r.get("orgs"),
            credentials: r.get::<serde_json::Value, _>("credentials"),
            created_at: r.get("created_at"),
            status_code: r.get("status_code"),
            status_label: r.get("status_label"),
            temp_until: r
                .get::<Option<chrono::DateTime<chrono::Utc>>, _>("status_created_at")
                .filter(|_| {
                    r.get::<Option<String>, _>("status_code").as_deref() == Some("ENT-PENDING")
                })
                .map(|d| (d + chrono::Duration::days(TEMP_USE_DAYS)).to_rfc3339()),
            approved_once: r.get::<bool, _>("approved_once"),
            availability: r.get("availability"),
        })
        .collect();
    Ok(HttpResponse::Ok().json(serde_json::json!({ "items": items })))
}
