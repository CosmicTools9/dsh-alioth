//! investigation-case 风险面 HTTP Handler（change Task 6；同一 scope 手工展开）。
//!
//! 端点（与 causal `derive-rules` 完全分离——不同目录/载体/契约）：
//! - `GET  /risk-rules`：四类内建规则目录 + 当前配置版本（只读）；
//! - `POST /risk-rules`：创建结构化配置新版本（typed params；任意脚本字段 400）；
//! - `POST /risk-rules/{id}/evaluate`：确定性评估（可见性先行；输入不完整 ⇒ incomplete）；
//! - `GET  /risk-findings`：发现列表（severity/confidence/evidenceStrength 派生 DTO）。
//!
//! 响应统一 `ApiResponse::{success,data}` 信封（crud list 同形；共享 transport 消费）。

use actix_web::{web, HttpRequest};
use common::data::ApiResponse;
use common::error::AliothError;
use common::RequestContextExt;
use sqlx::PgPool;

use crate::risk_evaluation::{
    create_risk_rule_config, evaluate_risk_rule, list_risk_findings, risk_rule_catalog,
    CreateRiskRuleRequest, RiskEvaluationDto, RiskFindingsPage, RiskFindingsQuery,
    RiskRuleCatalogDto, RiskRuleConfigDto,
};

fn caller(req: &HttpRequest) -> Result<(i64, bool), AliothError> {
    let user_id = common::context::extract_user_id(req)
        .ok_or_else(|| AliothError::Unauthorized("缺少调用者身份".into()))?;
    let standalone = req
        .context()
        .map(|ctx| ctx.ngac_standalone)
        .unwrap_or(false);
    Ok((user_id, standalone))
}

fn path_id(raw: String) -> Result<i64, AliothError> {
    raw.trim()
        .parse::<i64>()
        .map_err(|_| AliothError::BadRequest(format!("非法 id：{raw}（需为数值 id 字符串）")))
}

/// GET /service/investigation-case/risk-rules
pub async fn list_risk_rules(
    pool: web::Data<PgPool>,
    req: HttpRequest,
) -> Result<web::Json<ApiResponse<RiskRuleCatalogDto>>, AliothError> {
    let (user_id, _) = caller(&req)?;
    let dto = risk_rule_catalog(pool.get_ref(), user_id).await?;
    Ok(web::Json(ApiResponse::success(dto)))
}

/// POST /service/investigation-case/risk-rules
pub async fn create_risk_rule(
    pool: web::Data<PgPool>,
    req: HttpRequest,
    body: web::Json<CreateRiskRuleRequest>,
) -> Result<web::Json<ApiResponse<RiskRuleConfigDto>>, AliothError> {
    let (user_id, standalone) = caller(&req)?;
    let dto =
        create_risk_rule_config(pool.get_ref(), user_id, standalone, body.into_inner()).await?;
    Ok(web::Json(ApiResponse::success(dto)))
}

/// POST /service/investigation-case/risk-rules/{id}/evaluate
pub async fn evaluate_rule(
    pool: web::Data<PgPool>,
    req: HttpRequest,
    path: web::Path<String>,
) -> Result<web::Json<ApiResponse<RiskEvaluationDto>>, AliothError> {
    let (user_id, standalone) = caller(&req)?;
    let config_id = path_id(path.into_inner())?;
    let dto = evaluate_risk_rule(pool.get_ref(), user_id, standalone, config_id).await?;
    Ok(web::Json(ApiResponse::success(dto)))
}

/// GET /service/investigation-case/risk-findings
pub async fn list_findings(
    pool: web::Data<PgPool>,
    req: HttpRequest,
    query: web::Query<RiskFindingsQuery>,
) -> Result<web::Json<ApiResponse<RiskFindingsPage>>, AliothError> {
    let (user_id, _) = caller(&req)?;
    let dto = list_risk_findings(pool.get_ref(), user_id, query.into_inner()).await?;
    Ok(web::Json(ApiResponse::success(dto)))
}
