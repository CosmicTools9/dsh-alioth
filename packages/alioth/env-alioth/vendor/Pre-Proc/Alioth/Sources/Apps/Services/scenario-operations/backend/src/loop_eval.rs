//! 服务端回环重校验（`POST /loop-evaluations`）：客户端不得提交 balance/delta。

use common::AliothError;
use rust_decimal::Decimal;
use sqlx::PgPool;

use crate::events::EventHub;
use crate::models::{AssessmentRecord, ExchangeRecord, Observation, CODE_LOOP_EVAL};
use crate::quantity::{convert, parse_quantities, required_types};
use crate::repositories::{append_even_log, read_entity};

fn status_rank(status: &str) -> u8 {
    match status {
        "broken" => 0,
        "pending" => 1,
        "closed" => 2,
        _ => 3,
    }
}

/// 一次全量重校验：按交换类型的必要回传、同单位/可换算严格缺口、时效与复核结论计算。
/// 任一必要缺口非零 ⇒ 不闭环；无统一容差。
pub async fn evaluate(
    pool: &PgPool,
    user_id: i64,
    exchange_id: i64,
) -> Result<serde_json::Value, AliothError> {
    let exchange = read_entity::<ExchangeRecord>(pool, exchange_id)
        .await?
        .ok_or_else(|| AliothError::NotFound(format!("exchange {exchange_id} 不存在")))?;
    let exchange_type = exchange
        .exchange_type
        .clone()
        .ok_or_else(|| AliothError::BadRequest("交换缺 exchangeType".into()))?;
    let required = required_types(&exchange_type);
    if required.is_empty() {
        return Err(AliothError::BadRequest(format!(
            "未知交换类型 {exchange_type}（perception / fire / support）"
        )));
    }
    let expected = parse_quantities(exchange.expected.as_ref())?;
    let action = parse_quantities(exchange.action.as_ref())?;

    let observations: Vec<Observation> = sqlx::query_as::<_, Observation>(
        r#"SELECT id, code, notice AS name, comments, fk_operator AS operator, fk_subject AS subject,
                  qk_period AS period, meta->'c4d'->>'scenarioId' AS scenario_id,
                  meta->'c4d'->>'exchangeId' AS exchange_id, meta->'c4d'->>'missionId' AS mission_id,
                  meta->'c4d'->>'targetId' AS target_id,
                  meta->'c4d'->>'sensorId' AS sensor_id,
                  (SELECT d.code FROM isahl."zc_id_devi-sensor" d WHERE d.deleted_at IS NULL AND d.id::text = meta->'c4d'->>'sensorId' LIMIT 1) AS sensor_code,
                  meta->'c4d'->'observed' AS observed,
                  meta->'c4d'->>'observedAt' AS observed_at, meta->'c4d'->'quality' AS quality,
                  meta->'c4d'->'track' AS track, meta->'c4d'->'interruption' AS interruption,
                  meta->'c4d'->'attachments' AS attachments,
                  CASE WHEN jsonb_typeof(meta->'c4d'->'voice') = 'object' THEN (meta->'c4d'->'voice') - 'base64' END AS voice,
                  created_at, updated_at
             FROM isahl."zc_id_oper-observe_prj"
            WHERE code LIKE 'C4D-OBS%' AND deleted_at IS NULL
              AND meta->'c4d'->>'exchangeId' = $1
            ORDER BY id"#,
    )
    .bind(exchange_id.to_string())
    .fetch_all(pool)
    .await
    .map_err(AliothError::from_sqlx)?;

    let assessments: Vec<AssessmentRecord> = sqlx::query_as::<_, AssessmentRecord>(
        r#"SELECT id, code, notice AS name, timeline->'c4d'->>'scenarioId' AS scenario_id,
                  timeline->'c4d'->>'missionId' AS mission_id, timeline->'c4d'->>'exchangeId' AS exchange_id,
                  timeline->'c4d'->>'observationId' AS observation_id, timeline->'c4d'->>'conclusion' AS conclusion,
                  timeline->'c4d'->>'assessorId' AS assessor_id, timeline->'c4d'->>'occurredAt' AS occurred_at,
                  timeline->'c4d'->>'effectEvaluationId' AS effect_evaluation_id,
                  timeline->'c4d'->'effects' AS effects,
                  timeline->'c4d' AS payload, created_at
             FROM isahl."zc_id_even-log"
            WHERE code = 'C4D-DEC' AND deleted_at IS NULL
              AND timeline->'c4d'->>'exchangeId' = $1
            ORDER BY id"#,
    )
    .bind(exchange_id.to_string())
    .fetch_all(pool)
    .await
    .map_err(AliothError::from_sqlx)?;

    let mut details = Vec::new();
    let mut any_broken = false;
    let mut any_pending = false;

    for kind in required {
        let expected_q = expected.iter().find(|q| q.kind == *kind);
        let action_q = action.iter().find(|q| q.kind == *kind);
        let observed: Vec<(i64, Decimal, String, Option<String>)> = {
            let mut out = Vec::new();
            for obs in &observations {
                for q in parse_quantities(obs.observed.as_ref())? {
                    if q.kind == *kind {
                        out.push((obs.id, q.value, q.unit.clone(), obs.observed_at.clone()));
                    }
                }
            }
            out
        };
        let occurred_at = observed.iter().filter_map(|o| o.3.clone()).max();

        let Some(exp) = expected_q else {
            any_broken = true;
            details.push(serde_json::json!({
                "type": kind, "status": "broken", "reason": "expected_missing",
                "unit": null, "expected": null, "observed": null, "gap": null,
                "occurredAt": occurred_at,
            }));
            continue;
        };
        if action_q.is_none() {
            any_broken = true;
            details.push(serde_json::json!({
                "type": kind, "status": "broken", "reason": "action_missing",
                "unit": exp.unit, "expected": exp.value.normalize().to_string(), "observed": null, "gap": exp.value.normalize().to_string(),
                "occurredAt": occurred_at,
            }));
            continue;
        }
        if observed.is_empty() {
            any_pending = true;
            details.push(serde_json::json!({
                "type": kind, "status": "pending", "reason": "awaiting_return",
                "unit": exp.unit, "expected": exp.value.normalize().to_string(), "observed": null, "gap": exp.value.normalize().to_string(),
                "occurredAt": occurred_at,
            }));
            continue;
        }
        let mut best: Option<(Decimal, Option<String>)> = None;
        for (_, value, unit, at) in &observed {
            let q = crate::quantity::Quantity {
                kind: (*kind).to_string(),
                value: *value,
                unit: unit.clone(),
            };
            let converted = convert(pool, &q, &exp.unit).await?;
            let better = match &best {
                Some((current, _)) => converted > *current,
                None => true,
            };
            if better {
                best = Some((converted, at.clone()));
            }
        }
        let (observed_value, at) = best.expect("observed non-empty");
        let gap = exp.value - observed_value;
        let status = if gap == Decimal::ZERO {
            "closed"
        } else {
            any_broken = true;
            "broken"
        };
        details.push(serde_json::json!({
            "type": kind,
            "status": status,
            "reason": if gap == Decimal::ZERO { "gap_zero" } else { "non_zero_gap" },
            "unit": exp.unit,
            "expected": exp.value.normalize().to_string(),
            "observed": observed_value.normalize().to_string(),
            "gap": gap.normalize().to_string(),
            "occurredAt": at.or(occurred_at),
        }));
    }

    let review_closed = assessments
        .iter()
        .any(|a| a.conclusion.as_deref() == Some("closed-loop"));
    let status = if any_broken {
        "broken"
    } else if any_pending {
        "pending"
    } else if review_closed {
        "closed"
    } else {
        "broken"
    };
    if status == "broken" && !any_broken && !any_pending && !review_closed {
        details.push(serde_json::json!({
            "type": "review", "status": "broken", "reason": "missing_review_conclusion",
            "unit": null, "expected": null, "observed": null, "gap": null, "occurredAt": null,
        }));
    }

    // 明细默认按断环 / 待回传 / 已闭环，再按 occurredAt 倒序。
    details.sort_by(|a, b| {
        let rank = status_rank(a["status"].as_str().unwrap_or(""))
            .cmp(&status_rank(b["status"].as_str().unwrap_or("")));
        if rank != std::cmp::Ordering::Equal {
            return rank;
        }
        let at = |v: &serde_json::Value| v["occurredAt"].as_str().unwrap_or("").to_string();
        at(b).cmp(&at(a))
    });

    let payload = serde_json::json!({
        "scenarioId": exchange.scenario_id,
        "exchangeId": exchange.id.to_string(),
        "exchangeType": exchange_type,
        "status": status,
        "requiredTypes": required,
        "details": details,
        "reviewConclusion": assessments.last().and_then(|a| a.conclusion.clone()),
        "evaluatedAt": chrono::Utc::now().to_rfc3339(),
    });
    append_even_log(
        pool,
        CODE_LOOP_EVAL,
        Some("loop-evaluation"),
        None,
        payload.clone(),
        user_id,
    )
    .await?;
    Ok(payload)
}

/// 一次重算并持久化 + 领域事件（显式 `POST /loop-evaluations` 与写入后自动重算共用）。
pub async fn reevaluate(
    pool: &PgPool,
    hub: &EventHub,
    user_id: i64,
    exchange_id: i64,
) -> Result<serde_json::Value, AliothError> {
    let payload = evaluate(pool, user_id, exchange_id).await?;
    hub.emit(
        pool,
        "exchange",
        "evaluated",
        exchange_id,
        payload["scenarioId"].as_str(),
        user_id,
        None,
        payload.clone(),
    )
    .await?;
    Ok(payload)
}

/// 写入后的自动重算：观测、交换、评估已提交，回环状态随之刷新。
/// 没有交换 id、或交换尚不具备可评估结构（如缺类型/量值）时不回滚主写入，只记录告警，
/// 回环状态保持上一次结果直到下一次成功重算。
pub async fn reevaluate_after_write(
    pool: &PgPool,
    hub: &EventHub,
    user_id: i64,
    exchange_id: Option<&str>,
) {
    let Some(raw) = exchange_id.map(str::trim).filter(|s| !s.is_empty()) else {
        return;
    };
    let Ok(id) = raw.parse::<i64>() else {
        log::warn!("回环自动重算跳过：exchangeId {raw} 非法");
        return;
    };
    if let Err(err) = reevaluate(pool, hub, user_id, id).await {
        log::warn!("回环自动重算失败（exchange {id}）: {err}");
    }
}
