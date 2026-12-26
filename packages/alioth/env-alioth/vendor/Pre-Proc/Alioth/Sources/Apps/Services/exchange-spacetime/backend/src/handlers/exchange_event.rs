//! exchange-event 自定义端点 — 时空序还原（读侧计算）+ 只读交易链装配（Task 5）
//!
//! 行级可见性（change `add-cta-visibility-aware-reads` + `add-cta-investigation-evidence-loop`
//! Task 5）：场所锚行/事件行分别按 `exchange_places` / `exchange_events` 谓词过滤（Q4 同口径）；
//! 交易链为请求级派生读值，派生锚/依赖按各资源类型可见集服务端解析（observation 同口径，
//! 不依赖 header 作为唯一判定面）。
use actix_web::{web, HttpRequest};
use common::error::AliothError;
use sqlx::PgPool;

use crate::services::{spacetime_timeline, SpacetimeTimelineDto};
use crate::transaction_chain::{transaction_chain, ChainScopes, TransactionChainDto};
use common::RequestContextExt;

use crate::{TYPE_EXCHANGE_EVENTS, TYPE_EXCHANGE_PLACES, TYPE_STATEMENTS};

/// GET /service/exchange-spacetime/exchange-events/timeline
pub async fn timeline(
    req: HttpRequest,
    pool: web::Data<PgPool>,
) -> Result<web::Json<SpacetimeTimelineDto>, AliothError> {
    let place_pred =
        common::visibility::predicate_for(req.context().as_ref(), TYPE_EXCHANGE_PLACES);
    let event_pred =
        common::visibility::predicate_for(req.context().as_ref(), TYPE_EXCHANGE_EVENTS);
    let statement_pred = common::visibility::predicate_for(req.context().as_ref(), TYPE_STATEMENTS);
    Ok(web::Json(
        spacetime_timeline(pool.get_ref(), &place_pred, &event_pred, &statement_pred).await?,
    ))
}

/// 交易链资源可见性类型清单（派生锚/依赖逐类型三态解析；案件守卫单列）。
const CHAIN_SCOPE_TYPES: [&str; 9] = [
    "exchange_events",
    "statements",
    "exchange_places",
    "subjects",
    "causal_links",
    "candidate_facts",
    "content_fragments",
    "extraction_runs",
    "source_artifacts",
];

/// GET /service/exchange-spacetime/exchange-events/transaction-chain?caseId=<string>
///
/// 只读派生（零写入）；案件不可见/不存在 ⇒ 404（不泄露存在性）；未建模筛选 ⇒ 400。
pub async fn transaction_chain_endpoint(
    req: HttpRequest,
    pool: web::Data<PgPool>,
    query: web::Query<crate::transaction_chain::TransactionChainQuery>,
) -> Result<web::Json<TransactionChainDto>, AliothError> {
    let user_id = common::context::extract_user_id(&req)
        .ok_or_else(|| AliothError::Unauthorized("缺少调用者身份".into()))?;
    let query = query.into_inner();
    let case_id = match query.case_id.as_deref() {
        Some(raw) if !raw.trim().is_empty() => raw.trim().parse::<i64>().map_err(|_| {
            AliothError::BadRequest(format!("非法 caseId：{raw}（需为数值 id 字符串）"))
        })?,
        _ => {
            return Err(AliothError::BadRequest(
                "缺少 caseId（string 承载的案件 id）".into(),
            ))
        }
    };
    // 三态可见集：全部服务端解析（`None` = admin/bootstrap 无约束；`Some(空)` = 零行）。
    let investigation_cases = common::ngac_org::resolve_visible_ids(
        pool.get_ref(),
        user_id,
        "investigation_cases",
        "read",
    )
    .await?
    .visible_ids;
    let mut scopes = ChainScopes {
        investigation_cases,
        ..Default::default()
    };
    for resource_type in CHAIN_SCOPE_TYPES {
        let visible =
            common::ngac_org::resolve_visible_ids(pool.get_ref(), user_id, resource_type, "read")
                .await?
                .visible_ids;
        scopes.assign(resource_type, visible);
    }
    Ok(web::Json(
        transaction_chain(pool.get_ref(), case_id, &query, &scopes).await?,
    ))
}
