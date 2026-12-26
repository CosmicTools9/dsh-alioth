//! `GET /scenario-audit`：驾驶舱审计页签的服务端权威聚合读径（F10）。
//!
//! 六源（领域事件流帧 / 融合裁决 / 任务回执 / 观测 / 当前指引 / 想定事件）由服务端
//! 统一查询、裁剪、合并与排序；前端只做展示过滤与导出，不再以 SSE 帧拼接或客户端
//! 派生视图冒充审计权威（ns-app-surface :: Cockpit audit view consumes the server
//! audit read path / Audit view and seat visibility scope）。
//!
//! 授权语义与既有 SSE stream 等义：入口 `resolve_visible_ids("scenario_events","read")`
//! fail-closed 门 + 请求想定过滤；observation / scenario-event / 任务与目标 label
//! 另按 Gateway PEP 注入的 `X-Visible-Ids` 行级裁剪（与既有 typed list 同形态）。
//! 聚合读径非实体分页列表：每源各取一个倒序窗口，逐源计数与截断显式回传。

use std::collections::HashMap;

use actix_web::{web, HttpRequest, HttpResponse};
use common::{AliothError, ApiResponse};
use crud::handler::parse_visible_ids;
use sqlx::PgPool;

use super::user_of;
use crate::fusion;
use crate::models::{AuditEntry, AuditSourceStats, Scenario, ScenarioAuditReport};
use crate::repositories;

#[derive(Debug, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ScenarioAuditQuery {
    limit_per_source: Option<i64>,
}

/// `Alioth.scenario-operations.` 前缀剥离（与前端 audit.ts 同语义）。
fn audit_action(event_type: Option<&str>) -> String {
    const PREFIX: &str = "Alioth.scenario-operations.";
    match event_type {
        Some(value) if value.starts_with(PREFIX) => value[PREFIX.len()..].to_string(),
        Some(value) => value.to_string(),
        None => "unknown".to_string(),
    }
}

/// RFC3339 排序键（不可解析/缺失 = 最旧，防护与前端同构）。
fn occurred_ms(value: Option<&str>) -> i64 {
    value
        .and_then(|v| chrono::DateTime::parse_from_rfc3339(v).ok())
        .map(|dt| dt.timestamp_millis())
        .unwrap_or(i64::MIN)
}

fn label_map(rows: Vec<repositories::AuditLabelRow>) -> HashMap<i64, String> {
    rows.into_iter()
        .map(|(id, code, name)| {
            let label = [code.as_deref(), name.as_deref()]
                .into_iter()
                .flatten()
                .collect::<Vec<_>>()
                .join(" ")
                .trim()
                .to_string();
            (id, label)
        })
        .collect()
}

/// `GET /scenarios/{id}/audit?limitPerSource=`：想定级审计聚合（只读）。
pub(crate) async fn get_scenario_audit(
    pool: web::Data<PgPool>,
    req: HttpRequest,
    path: web::Path<i64>,
    query: web::Query<ScenarioAuditQuery>,
) -> Result<HttpResponse, AliothError> {
    let user_id = user_of(&req)?;
    let scenario_num = path.into_inner();
    let scenario_id = scenario_num.to_string();
    // 校验顺序固定：想定存在（未知想定恒 404）→ 入口授权门 → 查询（同 guidance GET）。
    let scenario = repositories::read_entity::<Scenario>(pool.get_ref(), scenario_num)
        .await?
        .ok_or_else(|| AliothError::NotFound(format!("scenario {scenario_id} 不存在")))?;
    let scope =
        common::ngac_org::resolve_visible_ids(pool.get_ref(), user_id, "scenario_events", "read")
            .await?;
    if !scope.permitted {
        return Err(AliothError::Forbidden(
            "无当前想定审计读权限（NGAC read denied）".into(),
        ));
    }
    let visible = parse_visible_ids(&req);
    let limit = query
        .limit_per_source
        .unwrap_or(repositories::AUDIT_PER_SOURCE_DEFAULT)
        .clamp(1, repositories::AUDIT_PER_SOURCE_MAX);

    let scenario_text = scenario_id.to_string();
    let stream =
        repositories::audit_stream_events(pool.get_ref(), &scenario_text, limit + 1).await?;
    let stream_truncated = stream.len() as i64 > limit;
    let stream: Vec<_> = stream.into_iter().take(limit as usize).collect();

    let observations_page = repositories::list_observations(
        pool.get_ref(),
        Some(scenario_text.clone()),
        None,
        None,
        None,
        visible.as_deref(),
        1,
        limit,
    )
    .await?;
    let observation_truncated = observations_page.total > observations_page.items.len() as i64;
    let observations = observations_page.items;

    let scenario_events_page = repositories::list_scenario_events(
        pool.get_ref(),
        Some(scenario_text.clone()),
        None,
        (None, None, None),
        visible.as_deref(),
        1,
        limit,
    )
    .await?;
    let scenario_event_truncated =
        scenario_events_page.total > scenario_events_page.items.len() as i64;
    let scenario_events = scenario_events_page.items;

    let receipts =
        repositories::audit_mission_receipts(pool.get_ref(), &scenario_text, limit + 1).await?;
    let receipt_truncated = receipts.len() as i64 > limit;
    let receipts: Vec<_> = receipts.into_iter().take(limit as usize).collect();

    let decisions = fusion::latest_decisions(pool.get_ref(), Some(&scenario_text)).await?;
    let decision_truncated = decisions.len() as i64 > limit;

    let verdicts =
        crate::suggestions::list_verdicts_by_scenario(pool.get_ref(), &scenario_text, limit + 1)
            .await?;
    let verdict_truncated = verdicts.len() as i64 > limit;
    let verdicts: Vec<_> = verdicts.into_iter().take(limit as usize).collect();

    let guidance_row = repositories::scenario_guidance(pool.get_ref(), scenario_num).await?;

    let mission_labels = label_map(
        repositories::audit_mission_labels(pool.get_ref(), &scenario_text, visible.as_deref())
            .await?,
    );
    let target_labels = label_map(
        repositories::audit_target_labels(pool.get_ref(), &scenario_text, visible.as_deref())
            .await?,
    );
    let mission_label = |id: Option<&str>, map: &HashMap<i64, String>| -> Option<String> {
        let raw = id?;
        Some(match raw.parse::<i64>() {
            Ok(num) => map.get(&num).cloned().unwrap_or_else(|| raw.to_string()),
            Err(_) => raw.to_string(),
        })
    };

    let observation_labels: HashMap<String, String> = observations
        .iter()
        .map(|item| {
            let label = [item.code.as_deref(), item.name.as_deref()]
                .into_iter()
                .flatten()
                .collect::<Vec<_>>()
                .join(" ")
                .trim()
                .to_string();
            (item.id.to_string(), label)
        })
        .collect();

    let mut stats = AuditSourceStats::default();
    let mut entries: Vec<AuditEntry> = Vec::new();

    // ── stream（领域事件流持久帧） ──────────────────────────────────────────
    let mut observation_from_frame = std::collections::HashSet::new();
    for record in &stream {
        let Some(event_type) = record.event_type.as_deref() else {
            continue;
        };
        let action = audit_action(Some(event_type));
        let is_observation = action.contains("observation");
        let entity_id = record.entity_id.clone();
        if is_observation {
            if let Some(id) = entity_id.as_deref() {
                observation_from_frame.insert(id.to_string());
            }
        }
        let observation_row = entity_id
            .as_deref()
            .and_then(|id| observations.iter().find(|item| item.id.to_string() == id));
        let object_label = if is_observation {
            entity_id
                .as_deref()
                .and_then(|id| observation_labels.get(id).cloned())
                .or_else(|| entity_id.clone())
        } else {
            mission_label(entity_id.as_deref(), &mission_labels)
                .or_else(|| mission_label(entity_id.as_deref(), &target_labels))
        };
        let detail = observation_row.map(|item| {
            [
                item.sensor_code.as_deref(),
                mission_label(item.mission_id.as_deref(), &mission_labels).as_deref(),
            ]
            .into_iter()
            .flatten()
            .collect::<Vec<_>>()
            .join(" · ")
        });
        stats.stream += 1;
        entries.push(AuditEntry {
            id: format!("stream:{}", record.id),
            source: "stream".into(),
            action,
            actor_id: record.actor_id.clone(),
            object_id: entity_id,
            object_label,
            occurred_at: record.occurred_at.clone(),
            reason: observation_row
                .and_then(|item| item.comments.clone())
                .filter(|value| !value.trim().is_empty()),
            detail: detail.filter(|value| !value.is_empty()),
        });
    }
    stats.stream_truncated = stream_truncated;

    // ── observation（帧里已出现的观测不再重复产出） ─────────────────────────
    for item in &observations {
        let id_text = item.id.to_string();
        if observation_from_frame.contains(&id_text) {
            continue;
        }
        let joined = [
            item.sensor_code.as_deref(),
            mission_label(item.mission_id.as_deref(), &mission_labels).as_deref(),
        ]
        .into_iter()
        .flatten()
        .collect::<Vec<_>>()
        .join(" · ");
        stats.observation += 1;
        entries.push(AuditEntry {
            id: format!("observation:{}", id_text),
            source: "observation".into(),
            action: "observation.created".into(),
            actor_id: item.operator.map(|value| value.to_string()),
            object_id: Some(id_text.clone()),
            object_label: observation_labels.get(&id_text).cloned(),
            occurred_at: item
                .observed_at
                .clone()
                .or_else(|| Some(item.created_at.to_rfc3339())),
            reason: item
                .comments
                .clone()
                .filter(|value| !value.trim().is_empty()),
            detail: if joined.is_empty() {
                None
            } else {
                Some(joined)
            },
        });
    }
    stats.observation_truncated = observation_truncated;

    // ── decision（融合裁决：每组最新一条） ──────────────────────────────────
    for decision in decisions.values() {
        stats.decision += 1;
        entries.push(AuditEntry {
            id: format!("decision:{}", decision.id),
            source: "decision".into(),
            action: format!("fusion.{}", decision.action),
            actor_id: decision.decided_by.clone(),
            object_id: Some(decision.group_key.clone()),
            object_label: None,
            occurred_at: decision.decided_at.clone(),
            reason: decision
                .note
                .clone()
                .filter(|value| !value.trim().is_empty()),
            detail: decision
                .chosen_observation_id
                .as_deref()
                .map(|value| format!("chosen:{value}")),
        });
    }
    stats.decision_truncated = decision_truncated;

    // ── verdict（资源建议裁定：既有操作叶 + reason 桥） ────────────────────
    for verdict in &verdicts {
        stats.verdict += 1;
        let detail = [
            verdict.candidate_label.as_deref(),
            Some(verdict.candidate_key.as_str()),
        ]
        .into_iter()
        .flatten()
        .collect::<Vec<_>>()
        .join(" · ");
        entries.push(AuditEntry {
            id: format!("verdict:{}", verdict.id),
            source: "verdict".into(),
            action: format!("suggestion.{}", verdict.action),
            actor_id: Some(verdict.actor_id.clone()),
            object_id: Some(verdict.mission_id.clone()),
            object_label: mission_label(Some(&verdict.mission_id), &mission_labels),
            occurred_at: Some(verdict.created_at.clone()),
            reason: verdict.reason.clone(),
            detail: (!detail.is_empty()).then_some(detail),
        });
    }
    stats.verdict_truncated = verdict_truncated;

    // ── receipt（任务回执） ─────────────────────────────────────────────────
    for receipt in &receipts {
        stats.receipt += 1;
        entries.push(AuditEntry {
            id: format!("receipt:{}", receipt.id),
            source: "receipt".into(),
            action: format!(
                "receipt.{}",
                receipt.receipt_kind.as_deref().unwrap_or("unknown")
            ),
            actor_id: receipt.actor_id.clone(),
            object_id: receipt.mission_id.clone(),
            object_label: mission_label(receipt.mission_id.as_deref(), &mission_labels),
            occurred_at: receipt
                .occurred_at
                .clone()
                .or_else(|| Some(receipt.created_at.to_rfc3339())),
            reason: receipt
                .note
                .clone()
                .filter(|value| !value.trim().is_empty()),
            detail: None,
        });
    }
    stats.receipt_truncated = receipt_truncated;

    // ── guidance（当前指引：有正文或时间才产出一条，语义同前端派生） ────────
    if let Some((Some(guidance_value), row_updated_at)) = guidance_row {
        let text = guidance_value
            .get("text")
            .and_then(|value| value.as_str())
            .map(str::to_string);
        let has_updated_at = guidance_value.get("updatedAt").is_some();
        if text.as_deref().map(str::trim).is_some() || has_updated_at {
            let target_id = guidance_value
                .get("targetId")
                .and_then(|value| value.as_str())
                .map(str::to_string);
            let updated_at = guidance_value
                .get("updatedAt")
                .and_then(|value| value.as_str())
                .map(str::to_string)
                .unwrap_or_else(|| row_updated_at.to_rfc3339());
            stats.guidance += 1;
            entries.push(AuditEntry {
                id: format!("guidance:{}", updated_at),
                source: "guidance".into(),
                action: "guidance.updated".into(),
                actor_id: guidance_value
                    .get("updatedBy")
                    .and_then(|value| value.as_str())
                    .map(str::to_string),
                object_id: target_id.clone().or_else(|| Some(scenario_id.to_string())),
                object_label: mission_label(target_id.as_deref(), &target_labels)
                    .or_else(|| scenario.code.clone()),
                occurred_at: Some(updated_at),
                reason: None,
                detail: text,
            });
        }
    }

    // ── scenario-event（想定事件实体） ─────────────────────────────────────
    for event in &scenario_events {
        stats.scenario_event += 1;
        entries.push(AuditEntry {
            id: format!("scenario-event:{}", event.id),
            source: "scenario-event".into(),
            action: event.event_type.clone().unwrap_or_else(|| "event".into()),
            actor_id: None,
            object_id: event.target_id.clone(),
            object_label: mission_label(event.target_id.as_deref(), &target_labels),
            occurred_at: event.occurred_at.clone(),
            reason: None,
            detail: event.name.clone(),
        });
    }
    stats.scenario_event_truncated = scenario_event_truncated;

    entries.sort_by(|a, b| {
        let key = occurred_ms(b.occurred_at.as_deref()).cmp(&occurred_ms(a.occurred_at.as_deref()));
        if key == std::cmp::Ordering::Equal {
            a.id.cmp(&b.id)
        } else {
            key
        }
    });

    Ok(
        HttpResponse::Ok().json(ApiResponse::success(ScenarioAuditReport {
            scenario_id: scenario_id.to_string(),
            items: entries,
            stats,
        })),
    )
}
