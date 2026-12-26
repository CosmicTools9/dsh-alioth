//! 视图配置只读端点 — `GET /approval-flows/view-configs`
//! 与 `GET /approval-flows/view-configs/{kind}/{code}`
//!
//! 配置正本 = 模型既有 `isahl."zc_id_prot-form_config"` / `"zc_id_prot-page_config"`
//! （加载/解析/校验唯一实现见 [`crate::view_config`]）。本端点只读、不回传凭据列，
//! 也不回传清单的 `settings`（体积与信息面收敛）；详情按 code 取一行。
//!
//! 权限：与流程设计面同源——集合级 `approval_flows:0` 的 `read`。配置表缺失（旧模型库）
//! 返回 `detected=false` 与空集，MUST NOT 5xx。

use actix_web::{web, HttpRequest, HttpResponse};
use common::context;
use common::error::AliothError as ApiError;
use common::permissions::require_row_or_collection_access;
use common::ApiResponse;
use serde::Serialize;
use serde_json::Value;
use sqlx::PgPool;

use crate::operation_contract::content_fingerprint;
use crate::view_config::{
    detect_view_table, list_view_configs, load_view_config, parse_form_descriptor,
    parse_page_descriptor, ViewKind,
};

#[derive(Serialize)]
struct DetectionView {
    form: bool,
    page: bool,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct ViewConfigListResponse {
    detected: DetectionView,
    forms: Vec<crate::view_config::ViewConfigSummary>,
    pages: Vec<crate::view_config::ViewConfigSummary>,
}

async fn require_design_read(pool: &PgPool, req: &HttpRequest) -> Result<i64, ApiError> {
    let user_id = context::require_auth(req)?;
    require_row_or_collection_access(pool, user_id, "approval_flows", 0, "read").await?;
    Ok(user_id)
}

pub async fn list_view_configs_handler(
    pool: web::Data<PgPool>,
    req: HttpRequest,
) -> Result<HttpResponse, ApiError> {
    require_design_read(pool.get_ref(), &req).await?;

    let form_detected = detect_view_table(pool.get_ref(), ViewKind::Form)
        .await
        .unwrap_or(false);
    let page_detected = detect_view_table(pool.get_ref(), ViewKind::Page)
        .await
        .unwrap_or(false);

    let forms = if form_detected {
        list_view_configs(pool.get_ref(), ViewKind::Form)
            .await
            .map_err(|e| ApiError::Database(e.to_string()))?
    } else {
        Vec::new()
    };
    let pages = if page_detected {
        list_view_configs(pool.get_ref(), ViewKind::Page)
            .await
            .map_err(|e| ApiError::Database(e.to_string()))?
    } else {
        Vec::new()
    };

    Ok(
        HttpResponse::Ok().json(ApiResponse::success(ViewConfigListResponse {
            detected: DetectionView {
                form: form_detected,
                page: page_detected,
            },
            forms,
            pages,
        })),
    )
}

#[derive(serde::Deserialize)]
pub struct KindCodePath {
    kind: String,
    code: String,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct ViewConfigDetailResponse {
    kind: &'static str,
    code: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    notice: Option<String>,
    descriptor: Value,
    fingerprint: String,
}

pub async fn get_view_config_handler(
    pool: web::Data<PgPool>,
    req: HttpRequest,
    path: web::Path<KindCodePath>,
) -> Result<HttpResponse, ApiError> {
    require_design_read(pool.get_ref(), &req).await?;
    let path = path.into_inner();
    let kind = ViewKind::parse(&path.kind).ok_or_else(|| {
        ApiError::BadRequest(format!("kind 非法: {}（允许 form / page）", path.kind))
    })?;

    let detected = detect_view_table(pool.get_ref(), kind)
        .await
        .unwrap_or(false);
    if !detected {
        return Err(ApiError::NotFound(
            "视图配置表不存在（旧模型库）——请先升级模型".to_string(),
        ));
    }

    let row = load_view_config(pool.get_ref(), kind, &path.code)
        .await
        .map_err(|e| ApiError::Database(e.to_string()))?
        .ok_or_else(|| ApiError::NotFound(format!("视图配置不存在或已删除: {}", path.code)))?;

    let settings = row.settings.clone().unwrap_or(Value::Null);
    let descriptor = match kind {
        ViewKind::Form => {
            serde_json::to_value(parse_form_descriptor(&settings).map_err(|message| {
                ApiError::Validation {
                    field: "settings".into(),
                    message,
                }
            })?)
        }
        ViewKind::Page => {
            serde_json::to_value(parse_page_descriptor(&settings).map_err(|message| {
                ApiError::Validation {
                    field: "settings".into(),
                    message,
                }
            })?)
        }
    }
    .map_err(|e| ApiError::Internal(format!("descriptor serialize: {e}")))?;

    Ok(
        HttpResponse::Ok().json(ApiResponse::success(ViewConfigDetailResponse {
            kind: kind.as_str(),
            code: row.code,
            notice: row.notice,
            descriptor,
            fingerprint: content_fingerprint(&settings),
        })),
    )
}

pub fn register(cfg: &mut web::ServiceConfig) {
    // 字面路径须在 approval_flow CRUD scope（`/approval-flows/{id}`）之前注册。
    cfg.route(
        "/approval-flows/view-configs",
        web::get().to(list_view_configs_handler),
    );
    cfg.route(
        "/approval-flows/view-configs/{kind}/{code}",
        web::get().to(get_view_config_handler),
    );
}
