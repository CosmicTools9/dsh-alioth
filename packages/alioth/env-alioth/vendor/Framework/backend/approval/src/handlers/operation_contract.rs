//! 只读操作契约端点 — `GET /approval-flows/operations`
//!
//! 设计器与发布器消费同一生成契约。宿主未注入 OperationCatalog 时返回空列表，
//! 既有流程/设计器保持可用；非本 NS 操作不会出现在结果中。

use actix_web::{web, HttpRequest, HttpResponse};
use common::error::AliothError as ApiError;
use common::ApiResponse;

use crate::operation_contract::OperationCatalog;

pub async fn list_operations(catalog: Option<web::Data<OperationCatalog>>) -> HttpResponse {
    let items = catalog
        .as_ref()
        .map(|catalog| catalog.list())
        .unwrap_or_default();
    HttpResponse::Ok().json(ApiResponse::success(items))
}

pub fn register(cfg: &mut web::ServiceConfig) {
    cfg.route("/approval-flows/operations", web::get().to(list_operations));
    cfg.route(
        "/approval-flows/{flowId}/operations/{nodeId}/resume",
        web::post().to(resume_operation),
    );
}

/// 挂起操作续推请求（**只接受本次执行确认**）。
///
/// 事件型操作 MUST NOT 经本 HTTP 面完成：事件频道与载荷属进程内领域事件通道
/// （[`crate::advance::subscribe_operation_events`]），客户端无法提供事件来源。
#[derive(Debug, serde::Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ResumeOperationBody {
    #[serde(default)]
    pub confirm: bool,
}

/// `POST /approval-flows/{flowId}/operations/{nodeId}/resume`
///
/// 确认型：`confirm=true` 且经当前用户 NGAC 判定（确认只来自本次用户请求，
/// 图 JSON/LLM 无法提供）；事件型：`event` 标识领域事件触发。
/// 判据唯一实现 = [`crate::operation_dispatch::resume_decision`]。
pub async fn resume_operation(
    pool: web::Data<sqlx::PgPool>,
    req: HttpRequest,
    path: web::Path<(i64, i64)>,
    body: web::Json<ResumeOperationBody>,
    bus: Option<web::Data<std::sync::Arc<dyn common::event_bus::DomainEventBus>>>,
) -> Result<HttpResponse, ApiError> {
    let (flow_id, node_id) = path.into_inner();
    let user_id = common::context::require_auth(&req)?;
    common::permissions::require_resource_access(
        pool.get_ref(),
        user_id,
        "flow-node",
        flow_id,
        "approve",
    )
    .await?;
    let body = body.into_inner();
    if !body.confirm {
        return Err(ApiError::Validation {
            field: "confirm".into(),
            message: "续推 MUST 显式提交本次执行确认（confirm=true）".into(),
        });
    }
    let confirmation = crate::operation_dispatch::OperationConfirmationGrant::Confirmed { user_id };
    let outcome = crate::advance::resume_pending_operation(
        pool.get_ref(),
        flow_id,
        node_id,
        user_id,
        Some(&confirmation),
        // 事件频道/载荷只经进程内领域事件通道，公开面一律不传
        None,
        None,
        bus.as_ref().map(|bus| bus.get_ref()),
    )
    .await?;
    let status = match outcome {
        crate::operation_dispatch::OperationDispatchOutcome::Completed { .. } => "completed",
        crate::operation_dispatch::OperationDispatchOutcome::Deferred { .. } => "deferred",
    };
    Ok(HttpResponse::Ok().json(ApiResponse::success(
        serde_json::json!({ "status": status, "nodeId": node_id.to_string() }),
    )))
}
