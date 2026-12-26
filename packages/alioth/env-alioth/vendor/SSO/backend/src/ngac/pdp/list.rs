use actix_web::{web, HttpRequest, HttpResponse};
use sqlx::PgPool;

/// List accessible resource IDs for row-level filtering (RLS)。
///
/// **薄壳**（openspec add-ai-agent-relation-search D1-A）：`enforce_decision_subject`
/// （HTTP 层主体一致性）→ 委托判定语义单源 `common::ngac_org::resolve_visible_ids`
/// → 1:1 映射 `PdpListResponse`。返回 `visible_ids: None` = admin/bootstrap 全量不过滤；
/// `Some(ids)` = 过滤集；`Some([])` = 无权限（fail-closed）。
pub async fn list_resource_access(
    req_http: HttpRequest,
    pool: web::Data<PgPool>,
    body: web::Json<ngac_contract::PdpListRequest>,
) -> HttpResponse {
    let req = body.into_inner();
    // tighten-pdp-decision-surface A：调用者主体必须等于决策主体
    if let Err(resp) = super::enforce_decision_subject(&req_http, req.user_id) {
        return resp;
    }
    match evaluate_list(pool.get_ref(), &req, None).await {
        Ok(response) => HttpResponse::Ok().json(response),
        Err(e) => {
            log::error!("Failed to list resource access: {}", e);
            match e {
                // bootstrap 判据查询失败分支：逐字段保留历史响应体形状（无 `visible_ids` 键；
                // 载荷 = 既有 reason 文本 `Database error: …`），勿改。
                common::AliothError::Database(reason) => {
                    HttpResponse::InternalServerError().json(serde_json::json!({
                        "permitted": false,
                        "reason": reason
                    }))
                }
                // 可见集解析/策略图装载失败分支：逐字段保留历史响应体形状（`visible_ids: null`）。
                common::AliothError::Internal(reason) => {
                    HttpResponse::InternalServerError().json(ngac_contract::PdpListResponse {
                        permitted: false,
                        reason,
                        visible_ids: None,
                        params: None,
                    })
                }
                other => HttpResponse::InternalServerError().json(ngac_contract::PdpListResponse {
                    permitted: false,
                    reason: other.to_string(),
                    visible_ids: None,
                    params: None,
                }),
            }
        }
    }
}

pub(crate) async fn evaluate_list(
    pool: &PgPool,
    req: &ngac_contract::PdpListRequest,
    table_override: Option<&str>,
) -> Result<ngac_contract::PdpListResponse, common::AliothError> {
    crate::ngac::ensure::ensure_ngac_extension_tables(pool).await;
    let resource_table = super::decide::resolve_table(&req.resource_type, table_override);
    let scope = common::ngac_org::resolve_visible_ids_scoped(
        pool,
        req.user_id,
        &req.resource_type,
        &req.action,
        resource_table.as_deref(),
    )
    .await?;
    Ok(ngac_contract::PdpListResponse {
        permitted: scope.permitted,
        reason: scope.reason,
        visible_ids: scope.visible_ids,
        params: None,
    })
}

/// NGAC 列级授权——返回用户对某资源类型可访问的列集合（DTO 字段名）。
///
/// 语义：遍历 user_attrs × resource_type 的 collection OA（fk_resource=0）的 association，
/// 收集 `read:*`（通配 → 返回 `["*"]`）与 `read:{col}`（具体列）动作。bootstrap 阶段
/// （无策略）或 admin 全通配时返回 `["*"]`（无列级限制）。
pub async fn list_column_access(
    req_http: HttpRequest,
    pool: web::Data<PgPool>,
    body: web::Json<ngac_contract::PdpColumnsRequest>,
) -> HttpResponse {
    let req = body.into_inner();
    if let Err(resp) = super::enforce_decision_subject(&req_http, req.user_id) {
        return resp;
    }
    match evaluate_columns(pool.get_ref(), &req).await {
        Ok(response) => HttpResponse::Ok().json(response),
        Err(e) => {
            log::error!("Failed to get authorized columns: {}", e);
            HttpResponse::InternalServerError().json(ngac_contract::PdpColumnsResponse {
                permitted: false,
                reason: format!("Database error: {}", e),
                columns: vec![],
            })
        }
    }
}

pub(crate) async fn evaluate_columns(
    pool: &PgPool,
    req: &ngac_contract::PdpColumnsRequest,
) -> Result<ngac_contract::PdpColumnsResponse, common::AliothError> {
    let has_policies: (bool,) = sqlx::query_as(
        "SELECT EXISTS (SELECT 1 FROM isahl_auth.ngac_association WHERE deleted_at IS NULL)",
    )
    .fetch_one(pool)
    .await?;
    match ngac_host::label_clearance_denies(pool, &req.resource_type, 0, req.user_id).await {
        Ok(true) => {
            return Ok(ngac_contract::PdpColumnsResponse {
                permitted: true,
                reason: "Denied by label ceiling: subject clearance below resource label".into(),
                columns: vec![],
            });
        }
        Ok(false) => {}
        Err(e) => log::warn!("column label ceiling unavailable, skipping: {e}"),
    }
    if !has_policies.0 {
        return Ok(ngac_contract::PdpColumnsResponse {
            permitted: true,
            reason: "Bootstrap phase — no policies, all columns visible".into(),
            columns: vec!["*".into()],
        });
    }
    let cols: Vec<String> = sqlx::query_scalar(
        r#"
        WITH user_attrs AS (
            SELECT ua_id, 0 as depth FROM isahl_auth.effective_ua_ids($1)
        )
        SELECT DISTINCT ar.o_name
        FROM isahl_auth.ngac_association a
        INNER JOIN user_attrs AS ua ON a.fk_user_attribute = ua.ua_id
        INNER JOIN isahl_auth.ngac_object_attribute oa ON a.fk_object_attribute = oa.id
        INNER JOIN isahl_auth.ngac_access_right ar ON ar.id = ANY(a.ak_access_rights)
        WHERE oa.resource_type = $2 AND oa.fk_resource = 0 AND oa.deleted_at IS NULL
          AND a.deleted_at IS NULL
          AND (ar.o_name = 'read:*' OR ar.o_name LIKE 'read:%')
        "#,
    )
    .bind(req.user_id)
    .bind(&req.resource_type)
    .fetch_all(pool)
    .await?;
    if cols.iter().any(|c| c == "read:*") {
        return Ok(ngac_contract::PdpColumnsResponse {
            permitted: true,
            reason: "Wildcard column access granted".into(),
            columns: vec!["*".into()],
        });
    }
    let columns: Vec<String> = cols
        .iter()
        .filter_map(|c| c.strip_prefix("read:"))
        .map(str::to_string)
        .collect();
    Ok(ngac_contract::PdpColumnsResponse {
        permitted: true,
        reason: format!("{} authorized columns", columns.len()),
        columns,
    })
}
