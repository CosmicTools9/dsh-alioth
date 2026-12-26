//! causal-link 自定义端点 — 因果图派生 + 候选因果边推导（读侧计算，零写入）
use actix_web::{web, HttpRequest};
use common::error::AliothError;
use serde::Deserialize;
use sqlx::PgPool;

use crate::services::{
    causal_graph, derive_causal_candidates, derive_rules as derive_rules_catalog, fact_provenance,
    CausalDerivationDto, CausalGraphDto, DeriveRulesDto, FactProvenance, DEFAULT_DERIVE_LIMIT,
    DEFAULT_MIN_CONFIDENCE, MAX_DERIVE_LIMIT,
};
use common::RequestContextExt;

use crate::{TYPE_CAUSAL_LINKS, TYPE_EXCHANGE_EVENTS, TYPE_EXCHANGE_PLACES, TYPE_STATEMENTS};

/// GET /service/causal-analysis/causal-links/graph
///
/// 行级可见性（change add-cta-visibility-aware-reads）：link 行 / enrich 标签
/// 按 RequestContext map 谓词过滤（Q6/Q4）。
pub async fn graph(
    req: HttpRequest,
    pool: web::Data<PgPool>,
) -> Result<web::Json<CausalGraphDto>, AliothError> {
    let link_pred = common::visibility::predicate_for(req.context().as_ref(), TYPE_CAUSAL_LINKS);
    let event_pred =
        common::visibility::predicate_for(req.context().as_ref(), TYPE_EXCHANGE_EVENTS);
    let place_pred =
        common::visibility::predicate_for(req.context().as_ref(), TYPE_EXCHANGE_PLACES);
    Ok(web::Json(
        causal_graph(pool.get_ref(), &link_pred, &event_pred, &place_pred).await?,
    ))
}

/// 推导查询参数（`min_confidence` 缺省 0.5；`limit` 缺省 50、clamp 至 1..=500）。
#[derive(Debug, Deserialize)]
pub struct DeriveQuery {
    #[serde(default)]
    pub min_confidence: Option<f64>,
    #[serde(default)]
    pub limit: Option<usize>,
}

/// GET /service/causal-analysis/causal-links/derive-candidates
///
/// 由 `zc_id_event` 继承族事件的时序/空间/金额锚推导候选因果边；推导器零写入，
/// 候选接受仍走 `POST /causal-links`（人工确认制）。
pub async fn derive_candidates(
    req: HttpRequest,
    pool: web::Data<PgPool>,
    query: web::Query<DeriveQuery>,
) -> Result<web::Json<CausalDerivationDto>, AliothError> {
    let min_confidence = query.min_confidence.unwrap_or(DEFAULT_MIN_CONFIDENCE);
    let limit = query
        .limit
        .unwrap_or(DEFAULT_DERIVE_LIMIT)
        .clamp(1, MAX_DERIVE_LIMIT);
    // Q5：事件集可见性下推；压制集（已有边）在 service 内保持全量。
    let event_pred =
        common::visibility::predicate_for(req.context().as_ref(), TYPE_EXCHANGE_EVENTS);
    let place_pred =
        common::visibility::predicate_for(req.context().as_ref(), TYPE_EXCHANGE_PLACES);
    let statement_pred = common::visibility::predicate_for(req.context().as_ref(), TYPE_STATEMENTS);
    Ok(web::Json(
        derive_causal_candidates(
            pool.get_ref(),
            min_confidence,
            limit,
            &event_pred,
            &place_pred,
            &statement_pred,
        )
        .await?,
    ))
}

/// GET /service/causal-analysis/causal-links/derive-rules
///
/// 推导规则目录（只读，零 DB）：规则元数据单源 = 后端推导常量，`code` 与候选
/// `reasons` token 前缀一致；供 causal-graph 页规则卡目录与候选互链。
pub async fn derive_rules() -> Result<web::Json<DeriveRulesDto>, AliothError> {
    Ok(web::Json(derive_rules_catalog()))
}

/// 来源回跳查询参数（`eventIds` 逗号分隔，string 承载；上限 100，防无界解析）。
///
/// wire 契约 = `eventIds`（camel：service.json / 前端 service.ts 同名）——
/// 缺 rename 会把每个真实请求静默解成 None ⇒ 恒空回跳（回归面：provenance_handler_test）。
#[derive(Debug, Deserialize)]
pub struct ProvenanceQuery {
    #[serde(rename = "eventIds", default)]
    pub event_ids: Option<String>,
}

/// GET /service/causal-analysis/causal-links/provenance?eventIds=<string csv>
///
/// 事件级来源回跳（Task 5；design D5 来源链）。只读；逐跳可见性按资源类型
/// 服务端三态解析（`candidate_facts` / `content_fragments` / `extraction_runs` /
/// `source_artifacts`）——任一跳不可见 ⇒ 与「该跳不存在」同形（`incomplete`，不泄露）。
pub async fn provenance(
    req: HttpRequest,
    pool: web::Data<PgPool>,
    query: web::Query<ProvenanceQuery>,
) -> Result<web::Json<Vec<FactProvenance>>, AliothError> {
    let user_id = common::context::extract_user_id(&req)
        .ok_or_else(|| AliothError::Unauthorized("缺少调用者身份".into()))?;
    let fact_ids: Vec<i64> = match query.event_ids.as_deref() {
        None | Some("") => Vec::new(),
        Some(raw) => raw
            .split(',')
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|s| {
                s.parse::<i64>()
                    .map_err(|_| AliothError::BadRequest(format!("非法 event id：{s}")))
            })
            .collect::<Result<Vec<_>, _>>()?,
    };
    if fact_ids.len() > 100 {
        return Err(AliothError::BadRequest(
            "eventIds 上限 100（分批请求）".into(),
        ));
    }
    // 三态可见集：服务端逐类型解析（不依赖 header 作为唯一判定面）。
    let events = common::ngac_org::resolve_visible_ids(
        pool.get_ref(),
        user_id,
        TYPE_EXCHANGE_EVENTS,
        "read",
    )
    .await?
    .visible_ids;
    let candidates =
        common::ngac_org::resolve_visible_ids(pool.get_ref(), user_id, "candidate_facts", "read")
            .await?
            .visible_ids;
    let fragments =
        common::ngac_org::resolve_visible_ids(pool.get_ref(), user_id, "content_fragments", "read")
            .await?
            .visible_ids;
    let runs =
        common::ngac_org::resolve_visible_ids(pool.get_ref(), user_id, "extraction_runs", "read")
            .await?
            .visible_ids;
    let artifacts =
        common::ngac_org::resolve_visible_ids(pool.get_ref(), user_id, "source_artifacts", "read")
            .await?
            .visible_ids;
    Ok(web::Json(
        fact_provenance(
            pool.get_ref(),
            &fact_ids,
            events.as_deref(),
            candidates.as_deref(),
            fragments.as_deref(),
            runs.as_deref(),
            artifacts.as_deref(),
        )
        .await?,
    ))
}
