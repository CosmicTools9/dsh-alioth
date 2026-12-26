//! 评估面 HTTP Handler（scope `/service/measurement/evaluation`）。

use std::collections::BTreeMap;

use actix_web::{web, HttpRequest, HttpResponse};
use chrono::{DateTime, Utc};
use common::data::ApiResponse;
use common::error::AliothError;
use rust_decimal::Decimal;
use sqlx::PgPool;

use crate::evaluation::expression;
use crate::evaluation::{
    decimal_from_json, effect_spec, opt_decimal_from_json, repository, validate_unit, EffectSpec,
    EvaluateRequest, EvaluationDto, EvaluationError, FormulaDto, RESOURCE_EVALUATION,
};

pub fn register(cfg: &mut web::ServiceConfig) {
    cfg.service(
        web::scope("/evaluation")
            .route("/formulas", web::get().to(list_formulas))
            .route("/evaluations", web::post().to(evaluate))
            .route("/evaluations/{id}", web::get().to(get_evaluation))
            .route("/effect-summary", web::get().to(effect_summary)),
    );
}

/// 效果聚合 DTO（读模型叶表；数值按十进制字符串序列化，保持与落库同精度）。
#[derive(Debug, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct EffectAggregateDto {
    pub effect: String,
    pub count: i64,
    pub sum: String,
    pub avg: String,
    pub avg_uncertainty: String,
    pub retained: i64,
    pub avg_precision: String,
}

/// GET /service/measurement/evaluation/effect-summary?since=&until=&scenarioId=
///
/// 四类效果（damage / exposure / readiness / suppress）的模型叶聚合：
/// 计数、合计、均值、平均不确定度、保留信号计数、平均精度。
/// 模拟分区 = 叶行 `code` 的 `C4D-` 前缀；想定过滤靠 `zc_id_oper-effect_evaluate`
/// 的 `meta.c4d.scenarioId` + `effectIds` 反查（叶行无 scenario 列）。
async fn effect_summary(
    pool: web::Data<PgPool>,
    query: web::Query<BTreeMap<String, String>>,
) -> Result<HttpResponse, AliothError> {
    let since = query.get("since").map(|raw| parse_time(raw)).transpose()?;
    let until = query.get("until").map(|raw| parse_time(raw)).transpose()?;
    let scenario_id = query
        .get("scenarioId")
        .map(|raw| raw.trim())
        .filter(|raw| !raw.is_empty());
    let rows = repository::effect_summary(pool.get_ref(), since, until, scenario_id).await?;
    let items: Vec<EffectAggregateDto> = rows
        .into_iter()
        .map(|row| EffectAggregateDto {
            effect: row.effect.to_string(),
            count: row.count,
            sum: row.sum.to_string(),
            avg: row.avg.to_string(),
            avg_uncertainty: row.avg_uncertainty.to_string(),
            retained: row.retained,
            avg_precision: row.avg_precision.to_string(),
        })
        .collect();
    Ok(HttpResponse::Ok().json(ApiResponse::success(items)))
}

/// 调用者身份（缺失 ⇒ 401）。
fn caller(req: &HttpRequest) -> Result<i64, AliothError> {
    common::context::extract_user_id(req)
        .ok_or_else(|| AliothError::Unauthorized("缺少调用者身份".into()))
}

/// 写鉴权：先判定实际写资源，再落库（admin 豁免由 NGAC 判定面承担）。
async fn ensure_write(pool: &PgPool, user_id: i64) -> Result<(), AliothError> {
    let scope =
        common::ngac_org::resolve_visible_ids(pool, user_id, RESOURCE_EVALUATION, "update").await?;
    if scope.permitted {
        Ok(())
    } else {
        Err(AliothError::Forbidden(format!(
            "无权写入 {RESOURCE_EVALUATION}（{}）",
            scope.reason
        )))
    }
}

fn to_bad_request(err: EvaluationError) -> AliothError {
    AliothError::BadRequest(format!("{}: {}", err.code(), err))
}

fn parse_id(raw: &str, what: &str) -> Result<i64, AliothError> {
    raw.trim()
        .parse::<i64>()
        .map_err(|_| AliothError::BadRequest(format!("非法 {what}：{raw}（需为数值 id 字符串）")))
}

fn parse_time(raw: &str) -> Result<DateTime<Utc>, AliothError> {
    DateTime::parse_from_rfc3339(raw)
        .map(|dt| dt.with_timezone(&Utc))
        .map_err(|_| AliothError::BadRequest(format!("非法时间：{raw}（需 RFC3339）")))
}

fn dt_opt(value: Option<DateTime<Utc>>) -> Option<String> {
    value.map(|v| v.to_rfc3339())
}

fn formula_dto(row: repository::FormulaRow) -> FormulaDto {
    let standard = row
        .context
        .get("standard")
        .and_then(|v| v.as_str())
        .map(str::to_string);
    let effect = row
        .context
        .get("effect")
        .and_then(|v| v.as_str())
        .map(str::to_string);
    FormulaDto {
        id: row.id.to_string(),
        code: row.code,
        name: row.name,
        expression: row.expression,
        active: row.active,
        valid_at: dt_opt(row.valid_at),
        invalid_at: dt_opt(row.invalid_at),
        standard,
        effect,
        context: row.context,
    }
}

/// GET /service/measurement/evaluation/formulas
pub async fn list_formulas(
    pool: web::Data<PgPool>,
    req: HttpRequest,
) -> Result<web::Json<ApiResponse<Vec<FormulaDto>>>, AliothError> {
    let _user = caller(&req)?;
    let rows = repository::list_active(pool.get_ref()).await?;
    Ok(web::Json(ApiResponse::success(
        rows.into_iter().map(formula_dto).collect(),
    )))
}

/// POST /service/measurement/evaluation/evaluations
pub async fn evaluate(
    pool: web::Data<PgPool>,
    req: HttpRequest,
    body: web::Json<EvaluateRequest>,
) -> Result<web::Json<ApiResponse<EvaluationDto>>, AliothError> {
    let user = caller(&req)?;
    ensure_write(pool.get_ref(), user).await?;

    let body = body.into_inner();
    let spec: &EffectSpec = effect_spec(&body.effect)
        .ok_or_else(|| to_bad_request(EvaluationError::UnknownEffect(body.effect.clone())))?;

    let formula = repository::resolve(
        pool.get_ref(),
        body.formula_code.as_deref(),
        body.standard_code.as_deref(),
    )
    .await
    .map_err(to_bad_request)?;

    let mut env: BTreeMap<String, Decimal> = BTreeMap::new();
    for (name, raw) in &body.inputs {
        env.insert(
            name.clone(),
            decimal_from_json(raw).map_err(to_bad_request)?,
        );
    }

    let value = expression::evaluate(&formula.expression, &env).map_err(|e| {
        to_bad_request(EvaluationError::Expression {
            code: e.code(),
            detail: e.detail(),
        })
    })?;

    let unit_id = match body.unit_id.as_deref() {
        Some(raw) => Some(parse_id(raw, "unitId")?),
        None => None,
    };
    let in_domain = match (spec.unit_domain, unit_id) {
        (Some(table), Some(id)) => repository::unit_in_domain(pool.get_ref(), table, id).await?,
        _ => true,
    };
    validate_unit(spec, unit_id, in_domain).map_err(to_bad_request)?;

    let uncertainty = opt_decimal_from_json(body.uncertainty.as_ref()).map_err(to_bad_request)?;
    let start_at = body.start_at.as_deref().map(parse_time).transpose()?;
    let end_at = body.end_at.as_deref().map(parse_time).transpose()?;
    let operated_by = match body.operated_by.as_deref() {
        Some(raw) => parse_id(raw, "operatedBy")?,
        None => user,
    };

    if !repository::start_at_is_temporal(pool.get_ref(), spec.table).await? {
        return Err(AliothError::Conflict(format!(
            "EFFECT_SCHEMA_DRIFT: {} 的 start_at 不是时序类型（模型漂移，需平台侧修正该列类型并下发后重试）",
            spec.table
        )));
    }

    let code = format!(
        "{}-{}",
        spec.code_prefix,
        Utc::now().timestamp_nanos_opt().unwrap_or_default()
    );
    let id = repository::insert_effect(
        pool.get_ref(),
        spec,
        &code,
        Some(formula.name.as_deref().unwrap_or(&formula.code)),
        value,
        unit_id,
        uncertainty,
        start_at,
        end_at,
        operated_by,
    )
    .await?;

    Ok(web::Json(ApiResponse::success(EvaluationDto {
        id: id.to_string(),
        effect: spec.effect.to_string(),
        value: value.to_string(),
        unit_id: unit_id.map(|v| v.to_string()),
        uncertainty: uncertainty.map(|v| v.to_string()),
        start_at: dt_opt(start_at),
        end_at: dt_opt(end_at),
        formula_id: formula.id.to_string(),
        formula_code: formula.code,
        formula_version: formula
            .context
            .get("version")
            .and_then(|v| v.as_str())
            .map(str::to_string),
    })))
}

#[derive(Debug, serde::Deserialize)]
pub struct EffectQuery {
    pub effect: String,
}

/// GET /service/measurement/evaluation/evaluations/{id}?effect=...
pub async fn get_evaluation(
    pool: web::Data<PgPool>,
    req: HttpRequest,
    path: web::Path<String>,
    query: web::Query<EffectQuery>,
) -> Result<web::Json<ApiResponse<EvaluationDto>>, AliothError> {
    let _user = caller(&req)?;
    let spec = effect_spec(&query.effect)
        .ok_or_else(|| to_bad_request(EvaluationError::UnknownEffect(query.effect.clone())))?;
    let id = parse_id(&path.into_inner(), "id")?;
    let row = repository::get_effect(pool.get_ref(), spec, id)
        .await?
        .ok_or_else(|| AliothError::NotFound(format!("效果值 {id} 不存在")))?;
    Ok(web::Json(ApiResponse::success(EvaluationDto {
        id: row.id.to_string(),
        effect: spec.effect.to_string(),
        value: row.mark.map(|v| v.to_string()).unwrap_or_default(),
        unit_id: row.sk_unit.map(|v| v.to_string()),
        uncertainty: row.uncertainty.map(|v| v.to_string()),
        start_at: dt_opt(row.start_at),
        end_at: dt_opt(row.end_at),
        formula_id: String::new(),
        formula_code: String::new(),
        formula_version: None,
    })))
}
