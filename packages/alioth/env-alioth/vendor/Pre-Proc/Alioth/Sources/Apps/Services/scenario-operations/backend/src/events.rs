//! 领域事件：持久行（eventId = even-log 行 zuid）+ DomainEvent 发布 + SSE 映射。

use common::event_bus::{DomainEvent, DomainEventBus};
use common::progress::ProgressEvent;
use common::AliothError;
use sqlx::PgPool;
use std::sync::Arc;

use crate::models::{DomainEventRecord, CODE_DOMAIN_EVENT};
use crate::repositories::append_even_log;

/// SSE/事件总线的固定频道。
pub const CHANNEL: &str = "Alioth.scenario-operations";

/// 重连补发上限：超过即先发 `reconcile` 帧，不再静默截断。
pub const BACKFILL_LIMIT: i64 = 200;

/// 持久缺口补发查询：`$1` = after、`$2` = 条数上限、`$3` = scenarioId（null = 全部可见想定）。
const EVENTS_AFTER_SQL: &str = r#"SELECT id, notice AS event_type, timeline->'c4d'->>'entityId' AS entity_id,
                  timeline->'c4d'->>'actorId' AS actor_id, timeline->'c4d'->>'scenarioId' AS scenario_id,
                  timeline->'c4d'->>'occurredAt' AS occurred_at, timeline->'c4d'->>'action' AS action,
                  timeline->'c4d' AS payload, created_at
             FROM isahl."zc_id_even-log"
            WHERE code = 'C4D-DEV' AND deleted_at IS NULL AND ($1::bigint IS NULL OR id > $1)
              AND ($3::text IS NULL OR timeline->'c4d'->>'scenarioId' = $3)
            ORDER BY id ASC
            LIMIT $2"#;

/// 事件名唯一构造：`Alioth.scenario-operations.<entity>.<action>`。
pub fn event_name(entity: &str, action: &str) -> String {
    format!("Alioth.scenario-operations.{entity}.{action}")
}

#[derive(Clone)]
pub struct EventHub {
    bus: Arc<dyn DomainEventBus>,
}

impl EventHub {
    pub fn new(bus: Arc<dyn DomainEventBus>) -> Self {
        Self { bus }
    }

    pub fn bus(&self) -> Arc<dyn DomainEventBus> {
        self.bus.clone()
    }

    /// 事务提交后发布（业务行已落库）；`dedupe_key` 相同的事件只落一行并只发布一次。
    #[allow(clippy::too_many_arguments)]
    pub async fn emit(
        &self,
        pool: &PgPool,
        entity: &str,
        action: &str,
        entity_id: i64,
        scenario_id: Option<&str>,
        actor_id: i64,
        dedupe_key: Option<&str>,
        extra: serde_json::Value,
    ) -> Result<i64, AliothError> {
        let event_type = event_name(entity, action);
        let occurred_at = chrono::Utc::now().to_rfc3339();
        let dedupe = dedupe_key
            .map(|s| s.to_string())
            .unwrap_or_else(|| format!("{entity}:{action}:{entity_id}:{occurred_at}"));

        if let Some(existing) = sqlx::query_scalar::<_, i64>(
            r#"SELECT id FROM isahl."zc_id_even-log" WHERE code = 'C4D-DEV' AND deleted_at IS NULL AND timeline->'c4d'->>'dedupeKey' = $1 ORDER BY id LIMIT 1"#,
        )
        .bind(&dedupe)
        .fetch_optional(pool)
        .await
        .map_err(AliothError::from_sqlx)?
        {
            return Ok(existing);
        }

        let mut payload = serde_json::json!({
            "eventId": "",
            "eventType": event_type,
            "entityId": entity_id.to_string(),
            "actorId": actor_id.to_string(),
            "scenarioId": scenario_id, // id-json-ok
            "occurredAt": occurred_at,
            "action": action,
            "dedupeKey": dedupe,
        });
        let event_id = append_even_log(
            pool,
            CODE_DOMAIN_EVENT,
            Some(&event_type),
            None,
            payload.clone(),
            actor_id,
        )
        .await?;
        payload["eventId"] = serde_json::Value::String(event_id.to_string());
        // eventId 回填（持久可检索 ID）。
        sqlx::query(
            r#"UPDATE isahl."zc_id_even-log" SET timeline = jsonb_set(timeline, '{c4d,eventId}', to_jsonb($2::text), true) WHERE id = $1"#,
        )
        .bind(event_id)
        .bind(event_id.to_string())
        .execute(pool)
        .await
        .map_err(AliothError::from_sqlx)?;

        let mut body = payload.clone();
        if let Some(obj) = body.as_object_mut() {
            obj.insert(
                "extra".to_string(),
                if extra.is_null() {
                    serde_json::json!({})
                } else {
                    extra
                },
            );
        }
        if let Ok(evt) = DomainEvent::new(event_type, "scenario-operations", entity_id, body) {
            if let Err(e) = self.bus.publish(CHANNEL, &evt).await {
                log::warn!("scenario-operations 事件发布失败（已持久化 {event_id}）: {e}");
            }
        }
        Ok(event_id)
    }
}

/// 持久缺口补发：`after` 之后（不含）按 eventId 升序。
pub async fn events_after(
    pool: &PgPool,
    after: Option<i64>,
    limit: i64,
    scenario: Option<&str>,
) -> Result<Vec<DomainEventRecord>, AliothError> {
    sqlx::query_as::<_, DomainEventRecord>(EVENTS_AFTER_SQL)
        .bind(after)
        .bind(limit)
        .bind(scenario.map(str::to_string))
        .fetch_all(pool)
        .await
        .map_err(AliothError::from_sqlx)
}

/// DomainEvent 行 → 带结构化 `data` 的 ProgressEvent（复用 `sse_response`）。
pub fn progress_event(record: &DomainEventRecord) -> ProgressEvent {
    let data = serde_json::json!({
        "eventId": record.id.to_string(),
        "eventType": record.event_type,
        "entityId": record.entity_id,
        "occurredAt": record.occurred_at,
        "actorId": record.actor_id,
        "scenarioId": record.scenario_id,
        "action": record.action,
    });
    ProgressEvent::info(
        "scenario-event",
        record.event_type.clone().unwrap_or_default(),
        record
            .entity_id
            .clone()
            .map(|id| format!("entity {id}"))
            .unwrap_or_default(),
        100,
    )
    .with_data(data)
}

/// 持久补发 + 实时总线 → ProgressEvent；慢消费者 lag 时发 `stream-overflow` 后收口。
pub async fn forward_records(
    backfill: Vec<DomainEventRecord>,
    mut bus_rx: tokio::sync::broadcast::Receiver<DomainEvent>,
    tx: tokio::sync::mpsc::Sender<ProgressEvent>,
    scenario: Option<String>,
    backfill_truncated: bool,
) {
    if backfill_truncated {
        // 缺口超过补发上限：显式对账帧后转实时（客户端 HTTP 全量对账），不静默截断。
        let _ = tx
            .send(
                ProgressEvent::info(
                    "scenario-event",
                    "backfill-truncated",
                    format!("断线期间事件超过 {BACKFILL_LIMIT} 条，请 HTTP 全量对账"),
                    100,
                )
                .with_data(serde_json::json!({
                    "reconcile": true,
                    "truncated": true,
                    "limit": BACKFILL_LIMIT,
                })),
            )
            .await;
    }
    for record in backfill {
        if tx.send(progress_event(&record)).await.is_err() {
            return;
        }
    }
    loop {
        match bus_rx.recv().await {
            Ok(evt) => {
                let payload = &evt.payload;
                // 按想定过滤：订阅了具体想定的客户端收不到其他想定的帧。
                if let Some(want) = scenario.as_deref() {
                    if payload["scenarioId"].as_str() != Some(want) {
                        continue;
                    }
                }
                let progress = ProgressEvent::info(
                    "scenario-event",
                    evt.event_type.clone(),
                    payload["entityId"].as_str().unwrap_or_default().to_string(),
                    100,
                )
                .with_data(serde_json::json!({
                    "eventId": payload["eventId"],
                    "eventType": evt.event_type,
                    "entityId": payload["entityId"],
                    "occurredAt": payload["occurredAt"],
                    "actorId": payload["actorId"],
                    "scenarioId": payload["scenarioId"],
                }));
                if tx.send(progress).await.is_err() {
                    return;
                }
            }
            Err(tokio::sync::broadcast::error::RecvError::Lagged(skipped)) => {
                // 慢消费者：显式收口（客户端据 HTTP 全量对账恢复）。
                let _ = tx
                    .send(
                        ProgressEvent::error(
                            "scenario-event",
                            "stream-overflow",
                            format!("慢消费者丢弃 {skipped} 帧，请 HTTP 全量对账"),
                            0,
                        )
                        .with_data(serde_json::json!({"reconcile": true, "skipped": skipped})),
                    )
                    .await;
                return;
            }
            Err(_) => return,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use common::event_bus::InMemoryEventBus;
    use std::sync::Arc;

    #[tokio::test]
    async fn slow_consumer_emits_reconcile_frame() {
        let bus = Arc::new(InMemoryEventBus::with_capacity(1));
        let rx = bus.subscribe(CHANNEL).await.expect("subscribe");
        let (tx, mut out) = common::progress::progress_channel(1);
        let task = tokio::spawn(forward_records(Vec::new(), rx, tx, None, false));
        for i in 0..10_i64 {
            let evt = DomainEvent::new(
                "probe",
                "test",
                i,
                serde_json::json!({"eventId": i.to_string(), "entityId": i.to_string()}),
            )
            .expect("event");
            bus.publish(CHANNEL, &evt).await.expect("publish");
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        let mut overflow = None;
        for _ in 0..10 {
            if let Some(frame) = out.recv().await {
                if frame.label == "stream-overflow" {
                    overflow = Some(frame);
                    break;
                }
            }
        }
        let overflow = overflow.expect("overflow frame");
        assert_eq!(
            overflow
                .data
                .as_ref()
                .and_then(|d| d.get("reconcile"))
                .and_then(|v| v.as_bool()),
            Some(true)
        );
        task.await.expect("forward task");
    }
}
