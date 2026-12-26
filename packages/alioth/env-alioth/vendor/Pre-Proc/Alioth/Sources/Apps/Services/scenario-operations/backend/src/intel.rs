//! 任务情报态势派生投影：把任务已接收的观测回传、想定事件与关联情报产品按任务归集，
//! 供 METT-TC 卡片自动呈现。全程只读既有 `isahl` 表（`zc_id_oper-observe_prj` /
//! `zc_id_even-log` / `zc_id_prod-conclusion` / `zc_id_event_rr_prod-obj`），不建表、不写库。
//!
//! 派生是确定性的：最近观测/事件按时间倒序，冲突按同 `(type, unit)` 跨席位相对差异判定，
//! 不调用 LLM（LLM 判读仅服务「融合」页签）。空情报 ⇒ `None`，由前端显式「未接收情报」。

use std::collections::{HashMap, HashSet};

use chrono::{DateTime, Utc};
use rust_decimal::prelude::ToPrimitive;
use rust_decimal::Decimal;
use sqlx::{FromRow, PgPool};

use common::AliothError;

use crate::models::{IntelEvent, IntelObservation, IntelProductRef, Mission, MissionIntel};
use crate::quantity::parse_quantities;

/// 席位间量值相对差异容差（10%）；超过即标记冲突。
const CONFLICT_TOLERANCE: f64 = 0.1;

#[derive(Debug, Clone, FromRow)]
struct ObsRow {
    id: i64,
    mission_id: Option<String>,
    target_id: Option<String>,
    operator: Option<i64>,
    name: Option<String>,
    comments: Option<String>,
    observed: Option<serde_json::Value>,
    observed_at: Option<String>,
    created_at: DateTime<Utc>,
}

#[derive(Debug, Clone, FromRow)]
struct EventRow {
    target_id: Option<String>,
    event_type: Option<String>,
    name: Option<String>,
    occurred_at: Option<String>,
    created_at: DateTime<Utc>,
}

#[derive(Debug, Clone, FromRow)]
struct ProductRow {
    id: i64,
    name: Option<String>,
    status: Option<String>,
    confidence: Option<serde_json::Value>,
    source_count: i64,
    occurred_at: Option<String>,
}

/// 批量附加任务情报态势（与 `attach_mission_environments` 同一读径）。
pub async fn attach(pool: &PgPool, missions: &mut [Mission]) -> Result<(), AliothError> {
    if missions.is_empty() {
        return Ok(());
    }
    let mission_ids: Vec<String> = missions.iter().map(|m| m.id.to_string()).collect();
    let target_ids: Vec<String> = missions
        .iter()
        .filter_map(|m| m.target_id.clone())
        .filter(|t| !t.trim().is_empty())
        .collect::<HashSet<_>>()
        .into_iter()
        .collect();
    let product_ids: Vec<i64> = missions
        .iter()
        .filter_map(|m| m.intel_product_id.as_deref())
        .filter_map(|raw| raw.trim().parse::<i64>().ok())
        .collect();

    let observations = fetch_observations(pool, &mission_ids, &target_ids).await?;
    let events = fetch_events(pool, &target_ids).await?;
    let products = fetch_products(pool, &product_ids).await?;
    let intel = build_mission_intel(missions, observations, events, products);
    for mission in missions {
        mission.intel = intel.get(&mission.id).cloned();
    }
    Ok(())
}

async fn fetch_observations(
    pool: &PgPool,
    mission_ids: &[String],
    target_ids: &[String],
) -> Result<Vec<ObsRow>, AliothError> {
    let rows = sqlx::query_as::<_, ObsRow>(
        r#"SELECT e.id,
                  e.meta->'c4d'->>'missionId' AS mission_id,
                  COALESCE(
                      (SELECT t.ref_right::text
                         FROM isahl."zc_id_oper-observe_prj_rr_target" t
                        WHERE t.ref_left = e.id AND t.deleted_at IS NULL
                        ORDER BY t.id DESC LIMIT 1),
                      e.meta->'c4d'->>'targetId'
                  ) AS target_id,
                  e.fk_operator AS operator,
                  e.notice AS name,
                  e.comments,
                  e.meta->'c4d'->'observed' AS observed,
                  e.meta->'c4d'->>'observedAt' AS observed_at,
                  e.created_at
             FROM isahl."zc_id_oper-observe_prj" e
            WHERE e.deleted_at IS NULL
              AND e.code LIKE 'C4D-OBS%'
              AND (
                  e.meta->'c4d'->>'missionId' = ANY($1)
                  OR COALESCE(
                         (SELECT t.ref_right::text
                            FROM isahl."zc_id_oper-observe_prj_rr_target" t
                           WHERE t.ref_left = e.id AND t.deleted_at IS NULL
                           ORDER BY t.id DESC LIMIT 1),
                         e.meta->'c4d'->>'targetId'
                     ) = ANY($2)
              )
            ORDER BY COALESCE(e.meta->'c4d'->>'observedAt', e.created_at::text) DESC, e.id DESC"#,
    )
    .bind(mission_ids)
    .bind(target_ids)
    .fetch_all(pool)
    .await
    .map_err(AliothError::from_sqlx)?;
    Ok(rows)
}

async fn fetch_events(pool: &PgPool, target_ids: &[String]) -> Result<Vec<EventRow>, AliothError> {
    if target_ids.is_empty() {
        return Ok(Vec::new());
    }
    let rows = sqlx::query_as::<_, EventRow>(
        r#"SELECT e.timeline->'c4d'->>'targetId' AS target_id,
                  e.timeline->'c4d'->>'eventType' AS event_type,
                  e.notice AS name,
                  e.timeline->'c4d'->>'occurredAt' AS occurred_at,
                  e.created_at
             FROM isahl."zc_id_even-log" e
            WHERE e.deleted_at IS NULL
              AND e.code LIKE 'C4D-EVT%'
              AND e.timeline->'c4d'->>'targetId' = ANY($1)
            ORDER BY COALESCE(e.timeline->'c4d'->>'occurredAt', e.created_at::text) DESC, e.id DESC"#,
    )
    .bind(target_ids)
    .fetch_all(pool)
    .await
    .map_err(AliothError::from_sqlx)?;
    Ok(rows)
}

async fn fetch_products(
    pool: &PgPool,
    product_ids: &[i64],
) -> Result<HashMap<i64, ProductRow>, AliothError> {
    if product_ids.is_empty() {
        return Ok(HashMap::new());
    }
    let rows = sqlx::query_as::<_, ProductRow>(
        r#"SELECT e.id,
                  e.notice AS name,
                  e.timeline->'c4d'->>'status' AS status,
                  e.timeline->'c4d'->'confidence' AS confidence,
                  (SELECT count(*)
                     FROM isahl."zc_id_event_rr_prod-obj" s
                    WHERE s.ref_left = e.id AND s.deleted_at IS NULL) AS source_count,
                  e.timeline->'c4d'->>'occurredAt' AS occurred_at
             FROM isahl."zc_id_prod-conclusion" e
            WHERE e.deleted_at IS NULL
              AND e.code LIKE 'C4D-INT%'
              AND e.id = ANY($1)"#,
    )
    .bind(product_ids)
    .fetch_all(pool)
    .await
    .map_err(AliothError::from_sqlx)?;
    Ok(rows.into_iter().map(|row| (row.id, row)).collect())
}

/// 纯聚合：观测/事件/情报产品按任务归集后派生情报态势。
fn build_mission_intel(
    missions: &[Mission],
    observations: Vec<ObsRow>,
    events: Vec<EventRow>,
    products: HashMap<i64, ProductRow>,
) -> HashMap<i64, MissionIntel> {
    let mission_ids: HashSet<i64> = missions.iter().map(|m| m.id).collect();
    let mut target_to_missions: HashMap<String, Vec<i64>> = HashMap::new();
    for mission in missions {
        if let Some(target) = mission
            .target_id
            .as_deref()
            .filter(|t| !t.trim().is_empty())
        {
            target_to_missions
                .entry(target.to_string())
                .or_default()
                .push(mission.id);
        }
    }

    let mut obs_by_mission: HashMap<i64, Vec<ObsRow>> = HashMap::new();
    for row in observations {
        // 先按 missionId 精确归属；否则按 targetId 归到所有同目标任务。
        let owners: Vec<i64> = match row
            .mission_id
            .as_deref()
            .and_then(|raw| raw.trim().parse::<i64>().ok())
            .filter(|id| mission_ids.contains(id))
        {
            Some(id) => vec![id],
            None => row
                .target_id
                .as_deref()
                .and_then(|t| target_to_missions.get(t))
                .cloned()
                .unwrap_or_default(),
        };
        for id in owners {
            obs_by_mission.entry(id).or_default().push(row.clone());
        }
    }

    let mut events_by_target: HashMap<String, Vec<EventRow>> = HashMap::new();
    for row in events {
        if let Some(target) = row.target_id.as_deref() {
            events_by_target
                .entry(target.to_string())
                .or_default()
                .push(row);
        }
    }

    let mut out = HashMap::new();
    for mission in missions {
        let obs = obs_by_mission
            .get(&mission.id)
            .map(Vec::as_slice)
            .unwrap_or(&[]);
        let evs = mission
            .target_id
            .as_deref()
            .and_then(|t| events_by_target.get(t))
            .map(Vec::as_slice)
            .unwrap_or(&[]);
        let product = mission
            .intel_product_id
            .as_deref()
            .and_then(|raw| raw.trim().parse::<i64>().ok())
            .and_then(|id| products.get(&id));
        if let Some(intel) = assemble(obs, evs, product) {
            out.insert(mission.id, intel);
        }
    }
    out
}

fn assemble(
    observations: &[ObsRow],
    events: &[EventRow],
    product: Option<&ProductRow>,
) -> Option<MissionIntel> {
    if observations.is_empty() && events.is_empty() && product.is_none() {
        return None;
    }

    let mut seats: HashSet<String> = HashSet::new();
    let mut latest: Option<(&ObsRow, String)> = None;
    for row in observations {
        seats.insert(
            row.operator
                .map(|o| format!("user:{o}"))
                .unwrap_or_else(|| format!("obs:{}", row.id)),
        );
        let stamp = obs_stamp(row);
        if latest
            .as_ref()
            .map(|(_, best)| stamp > *best)
            .unwrap_or(true)
        {
            latest = Some((row, stamp));
        }
    }
    let (latest_row, latest_observation_at) = match latest {
        Some((row, stamp)) => (Some(row), Some(stamp)),
        None => (None, None),
    };

    let latest_observation = latest_row.map(|row| IntelObservation {
        name: row.name.clone(),
        observed: row.observed.clone(),
        comments: row.comments.clone(),
        operator: row.operator.map(|o| o.to_string()),
        observed_at: row.observed_at.clone(),
    });

    let mut latest_event: Option<(&EventRow, String)> = None;
    for row in events {
        let stamp = event_stamp(row);
        if latest_event
            .as_ref()
            .map(|(_, best)| stamp > *best)
            .unwrap_or(true)
        {
            latest_event = Some((row, stamp));
        }
    }
    let (latest_event_row, latest_event_at) = match latest_event {
        Some((row, stamp)) => (Some(row), Some(stamp)),
        None => (None, None),
    };

    let intel_product = product.map(|row| IntelProductRef {
        id: row.id.to_string(),
        name: row.name.clone(),
        status: row.status.clone(),
        confidence: row.confidence.clone(),
        source_count: row.source_count,
        occurred_at: row.occurred_at.clone(),
    });

    let updated_at = [
        latest_observation_at.clone(),
        latest_event_at.clone(),
        intel_product.as_ref().and_then(|p| p.occurred_at.clone()),
    ]
    .into_iter()
    .flatten()
    .max();

    Some(MissionIntel {
        observation_count: observations.len() as i64,
        seat_count: seats.len() as i64,
        latest_observation,
        latest_observation_at,
        conflict: detect_conflict(observations),
        event_count: events.len() as i64,
        latest_event: latest_event_row.map(|row| IntelEvent {
            event_type: row.event_type.clone(),
            name: row.name.clone(),
            occurred_at: row.occurred_at.clone(),
        }),
        latest_event_at,
        intel_product,
        updated_at,
    })
}

/// 观测时间戳：`observedAt` 优先，缺失回退 `created_at`（RFC3339）。
fn obs_stamp(row: &ObsRow) -> String {
    row.observed_at
        .clone()
        .unwrap_or_else(|| row.created_at.to_rfc3339())
}

/// 事件时间戳：`occurredAt` 优先，缺失回退 `created_at`（RFC3339）。
fn event_stamp(row: &EventRow) -> String {
    row.occurred_at
        .clone()
        .unwrap_or_else(|| row.created_at.to_rfc3339())
}

/// 冲突：同 `(type, unit)` 跨席位（不同上报者）量值相对差异超过容差。
fn detect_conflict(observations: &[ObsRow]) -> bool {
    // (kind, unit) -> source -> 累计量值
    let mut buckets: HashMap<(String, String), HashMap<String, Decimal>> = HashMap::new();
    for row in observations {
        let Ok(quantities) = parse_quantities(row.observed.as_ref()) else {
            continue;
        };
        let source = row
            .operator
            .map(|o| format!("user:{o}"))
            .unwrap_or_else(|| format!("obs:{}", row.id));
        for quantity in quantities {
            buckets
                .entry((quantity.kind, quantity.unit))
                .or_default()
                .entry(source.clone())
                .and_modify(|value| *value += quantity.value)
                .or_insert(quantity.value);
        }
    }
    buckets.values().any(|per_source| {
        let values: Vec<Decimal> = per_source.values().copied().collect();
        if values.len() < 2 {
            return false;
        }
        for (i, a) in values.iter().enumerate() {
            for b in values.iter().skip(i + 1) {
                if relative_delta(*a, *b) > CONFLICT_TOLERANCE {
                    return true;
                }
            }
        }
        false
    })
}

fn relative_delta(a: Decimal, b: Decimal) -> f64 {
    let Some(a) = a.to_f64() else { return 0.0 };
    let Some(b) = b.to_f64() else { return 0.0 };
    let denominator = a.abs().max(b.abs()).max(1.0);
    (a - b).abs() / denominator
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn mission(id: i64, target: Option<&str>, product: Option<&str>) -> Mission {
        Mission {
            id,
            code: None,
            notice: None,
            comments: None,
            operator: None,
            subject: None,
            period: None,
            effort: None,
            scenario_id: Some("s1".into()),
            place_id: None,
            assigned_user_id: None,
            status: None,
            target_id: target.map(str::to_string),
            intel_product_id: product.map(str::to_string),
            exchange_id: None,
            authorization_basis: None,
            authorization_post_id: None,
            expected_observation: None,
            action_side: None,
            mett_tc: None,
            environment: None,
            annotations: None,
            occurred_at: None,
            replan_of_mission_id: None,
            created_at: Utc::now(),
            updated_at: Utc::now(),
            _refs: None,
            intel: None,
        }
    }

    fn obs(
        id: i64,
        mission: Option<&str>,
        target: Option<&str>,
        operator: i64,
        at: &str,
        value: f64,
    ) -> ObsRow {
        ObsRow {
            id,
            mission_id: mission.map(str::to_string),
            target_id: target.map(str::to_string),
            operator: Some(operator),
            name: Some(format!("观测{id}")),
            comments: None,
            observed: Some(json!([{ "type": "detection", "value": value, "unit": "pcs" }])),
            observed_at: Some(at.into()),
            created_at: Utc::now(),
        }
    }

    fn event(target: &str, at: &str) -> EventRow {
        EventRow {
            target_id: Some(target.into()),
            event_type: Some("warning".into()),
            name: Some("告警".into()),
            occurred_at: Some(at.into()),
            created_at: Utc::now(),
        }
    }

    #[test]
    fn attributes_by_mission_then_target_and_picks_latest() {
        let missions = vec![mission(1, Some("t1"), None), mission(2, Some("t1"), None)];
        let observations = vec![
            obs(10, Some("1"), Some("t1"), 100, "2026-12-08T10:00:00Z", 2.0),
            obs(11, None, Some("t1"), 200, "2026-12-08T11:00:00Z", 2.0),
        ];
        let intel = build_mission_intel(&missions, observations, vec![], HashMap::new());
        let m1 = intel.get(&1).expect("mission 1 intel");
        assert_eq!(m1.observation_count, 2);
        assert_eq!(m1.seat_count, 2);
        assert_eq!(
            m1.latest_observation_at.as_deref(),
            Some("2026-12-08T11:00:00Z")
        );
        // 显式 missionId 的观测归 mission 1；mission 2 只按目标收未分配观测。
        let m2 = intel.get(&2).expect("mission 2 via target");
        assert_eq!(m2.observation_count, 1);
    }

    #[test]
    fn detects_seat_conflict_beyond_tolerance() {
        let missions = vec![mission(1, Some("t1"), None)];
        let observations = vec![
            obs(10, Some("1"), Some("t1"), 100, "2026-12-08T10:00:00Z", 2.0),
            obs(11, None, Some("t1"), 200, "2026-12-08T11:00:00Z", 5.0),
        ];
        let intel = build_mission_intel(&missions, observations, vec![], HashMap::new());
        assert!(intel.get(&1).unwrap().conflict);
    }

    #[test]
    fn no_conflict_within_tolerance() {
        let missions = vec![mission(1, Some("t1"), None)];
        let observations = vec![
            obs(10, None, Some("t1"), 100, "2026-12-08T10:00:00Z", 2.0),
            obs(11, None, Some("t1"), 200, "2026-12-08T11:00:00Z", 2.1),
        ];
        let intel = build_mission_intel(&missions, observations, vec![], HashMap::new());
        assert!(!intel.get(&1).unwrap().conflict);
    }

    #[test]
    fn empty_intel_is_none() {
        let missions = vec![mission(1, Some("t1"), None)];
        let intel = build_mission_intel(&missions, vec![], vec![], HashMap::new());
        assert!(!intel.contains_key(&1));
    }

    #[test]
    fn includes_events_and_product() {
        let missions = vec![mission(1, Some("t1"), Some("900"))];
        let products = HashMap::from([(
            900,
            ProductRow {
                id: 900,
                name: Some("情报产品甲".into()),
                status: Some("reviewed".into()),
                confidence: None,
                source_count: 3,
                occurred_at: Some("2026-12-08T12:00:00Z".into()),
            },
        )]);
        let intel = build_mission_intel(
            &missions,
            vec![],
            vec![event("t1", "2026-12-08T09:00:00Z")],
            products,
        );
        let m1 = intel.get(&1).unwrap();
        assert_eq!(m1.event_count, 1);
        assert_eq!(m1.latest_event_at.as_deref(), Some("2026-12-08T09:00:00Z"));
        let product = m1.intel_product.as_ref().unwrap();
        assert_eq!(product.name.as_deref(), Some("情报产品甲"));
        assert_eq!(product.source_count, 3);
        assert_eq!(m1.updated_at.as_deref(), Some("2026-12-08T12:00:00Z"));
    }
}
