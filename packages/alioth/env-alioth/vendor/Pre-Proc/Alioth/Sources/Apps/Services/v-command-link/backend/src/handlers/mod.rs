//! 驾驶舱读面：状态 / 席位 / 事件 / SSE。

use actix_web::{web, HttpRequest, HttpResponse};
use common::data::JsonResponse;
use common::progress::ProgressEvent;
use common::AliothError;
use serde::Deserialize;
use tokio::sync::{broadcast, mpsc};

use crate::state;

#[derive(Debug, Default, Deserialize)]
pub struct StatusQuery {}

#[derive(Debug, Default, Deserialize)]
pub struct DiscoveryQuery {}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SeatQuery {
    pub scenario_id: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EventQuery {
    pub scenario_id: Option<String>,
    /// 兼容字段：按 `occurredAt` 字符串比较，不是游标。
    pub since: Option<String>,
    /// 回放游标 = 客户端最后收到的事件 `eventId`。
    pub after: Option<String>,
}

pub async fn status(_query: web::Query<StatusQuery>) -> JsonResponse<state::LinkStatus> {
    JsonResponse(state::global().status().await)
}

/// 局域网发现读面（驾驶舱展示席位将要发现的 Gateway / broker / 发现端口）。
pub async fn discovery(
    _query: web::Query<DiscoveryQuery>,
) -> JsonResponse<crate::discovery::DiscoveryInfo> {
    JsonResponse(crate::discovery::info())
}

pub async fn seats(query: web::Query<SeatQuery>) -> JsonResponse<state::SeatPresenceList> {
    JsonResponse(state::SeatPresenceList {
        items: state::global().seats(query.scenario_id.as_deref()).await,
    })
}

/// 席位 presence 上报（HTTP 兜底 / Web 席位）：载荷与 MQTT presence 内层同形，
/// 与 MQTT 通道按 `(scenarioId, surface)` 幂等合并，并只向 SSE 广播 `presence` 信号
/// （不写事件队列，避免在位心跳挤占战术事件）。
pub async fn report_presence(
    req: HttpRequest,
    body: web::Json<state::SeatReport>,
) -> Result<JsonResponse<state::SeatPresence>, AliothError> {
    let mut report = body.into_inner();
    if report.scenario_id.trim().is_empty() || report.surface.trim().is_empty() {
        return Err(AliothError::BadRequest("scenarioId / surface 必填".into()));
    }
    if report.surface.trim() == "cockpit" {
        return Err(AliothError::BadRequest("cockpit 不是席位".into()));
    }
    // 身份键以 HTTP 会话主体为准（PEP 注入的 user_id），客户端自述 userId 被覆盖；
    // 显示名/主体/岗位由客户端申报，只用于名录展示，不参与任何写径授权。
    if let Some(user_id) = common::context::extract_user_id(&req) {
        report.user_id = Some(user_id.to_string());
    }
    let row = state::global().upsert_seat(&report).await;
    state::global().broadcast_event(state::LinkEvent::presence(&row));
    Ok(JsonResponse(row))
}

pub async fn events(query: web::Query<EventQuery>) -> JsonResponse<state::LinkEventList> {
    let global = state::global();
    let items = match query.after.as_deref() {
        // 带游标且游标仍在队列 ⇒ 只返回其后的事件。
        Some(after) => match global
            .events_after(query.scenario_id.as_deref(), after)
            .await
        {
            Some(events) => events,
            // 游标已失效：读面没有对账帧，回退为全量（多给是安全方向）。
            None => global.events(query.scenario_id.as_deref(), None).await,
        },
        None => {
            global
                .events(query.scenario_id.as_deref(), query.since.as_deref())
                .await
        }
    };
    JsonResponse(state::LinkEventList { items })
}

pub async fn stream(query: web::Query<EventQuery>) -> HttpResponse {
    let global = state::global();
    let scenario_id = query.scenario_id.clone();
    // 先订阅再回放：两者之间的事件可能在回放与实时里各出现一次，客户端按 eventId 去重。
    let receiver = global.subscribe();
    let replay = match query.after.as_deref() {
        None => Replay::Skipped,
        Some(after) => match global.events_after(scenario_id.as_deref(), after).await {
            Some(events) => Replay::Events(events),
            None => Replay::Lost,
        },
    };
    let (sender, output) = common::progress::progress_channel(64);
    actix_web::rt::spawn(forward_events(replay, receiver, sender, scenario_id));
    common::progress::sse_response(output)
}

/// 回放阶段的结果。
#[derive(Debug)]
enum Replay {
    /// 首连：客户端没带游标，不回放。
    Skipped,
    /// 客户端带了游标但游标已不在事件队列：先发对账帧，再转实时。
    Lost,
    /// 补发游标之后的事件，再转实时。
    Events(Vec<state::LinkEvent>),
}

const STREAM: &str = "v-command-link";

fn event_frame(event: &state::LinkEvent) -> ProgressEvent {
    let data = serde_json::to_value(event).unwrap_or_default();
    ProgressEvent::info(
        STREAM,
        event.event_type.clone(),
        event.event_id.clone(),
        100,
    )
    .with_data(data)
}

/// 对账帧：`data.reconcile = true`，与 `scenario-operations` 的事件流同形；
/// 驾驶舱共享 hook 据此触发 HTTP 全量对账。
fn reconcile_frame(
    severity: &str,
    label: &str,
    detail: String,
    mut data: serde_json::Value,
) -> ProgressEvent {
    if let Some(fields) = data.as_object_mut() {
        fields.insert("reconcile".to_string(), serde_json::Value::Bool(true));
    }
    let mut frame = ProgressEvent::info(STREAM, label, detail, 0).with_data(data);
    frame.severity = severity.to_string();
    frame
}

/// 回放 + 实时广播 → SSE。游标失效先发对账帧；慢消费者溢出发 `stream-overflow` 对账帧后收口。
/// 两种情况都不静默。
async fn forward_events(
    replay: Replay,
    mut receiver: broadcast::Receiver<state::LinkEvent>,
    sender: mpsc::Sender<ProgressEvent>,
    scenario_id: Option<String>,
) {
    match replay {
        Replay::Events(events) => {
            for event in &events {
                if sender.send(event_frame(event)).await.is_err() {
                    return;
                }
            }
        }
        Replay::Lost => {
            let frame = reconcile_frame(
                "info",
                "replay-cursor-lost",
                "重放游标已不在事件队列，请 HTTP 全量对账".to_string(),
                serde_json::json!({}),
            );
            if sender.send(frame).await.is_err() {
                return;
            }
        }
        Replay::Skipped => {}
    }
    loop {
        match receiver.recv().await {
            Ok(event) => {
                // 通配对账信号（未知想定时的 `stream-overflow`，scenarioId 为空）对所有
                // 活跃驾驶舱链路流生效；业务事件仍严格按想定过滤。
                let wildcard_reconcile = event.event_type == state::event_type::STREAM_OVERFLOW
                    && event.scenario_id.is_empty();
                if !wildcard_reconcile
                    && scenario_id
                        .as_deref()
                        .is_some_and(|id| id != event.scenario_id)
                {
                    continue;
                }
                if sender.send(event_frame(&event)).await.is_err() {
                    break;
                }
            }
            Err(broadcast::error::RecvError::Lagged(skipped)) => {
                // 慢消费者：显式收口（客户端据 HTTP 全量对账恢复）。
                let frame = reconcile_frame(
                    "error",
                    state::event_type::STREAM_OVERFLOW,
                    format!("慢消费者丢弃 {skipped} 帧，请 HTTP 全量对账"),
                    serde_json::json!({ "skipped": skipped }),
                );
                let _ = sender.send(frame).await;
                break;
            }
            Err(_) => break,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::LinkEvent;

    fn event(id: &str, scenario: &str) -> LinkEvent {
        LinkEvent {
            event_id: id.to_string(),
            event_type: "mission.issued".to_string(),
            scenario_id: scenario.to_string(),
            surface: "vehicle-commander".to_string(),
            entity_id: None,
            occurred_at: "2026-12-02T12:00:00Z".to_string(),
            actor_id: None,
            payload: serde_json::json!({}),
        }
    }

    /// 收到通道关闭为止的全部帧。
    async fn drain(mut output: mpsc::Receiver<ProgressEvent>) -> Vec<ProgressEvent> {
        let mut frames = Vec::new();
        while let Some(frame) = output.recv().await {
            frames.push(frame);
        }
        frames
    }

    fn event_ids(frames: &[ProgressEvent]) -> Vec<String> {
        frames
            .iter()
            .map(|frame| {
                frame
                    .data
                    .as_ref()
                    .and_then(|data| data["eventId"].as_str())
                    .unwrap_or_default()
                    .to_string()
            })
            .collect()
    }

    fn reconciles(frame: &ProgressEvent) -> bool {
        frame
            .data
            .as_ref()
            .and_then(|data| data["reconcile"].as_bool())
            .unwrap_or(false)
    }

    #[tokio::test]
    async fn replays_after_the_cursor_then_follows_live_events() {
        let state = state::LinkState::new();
        for id in ["e5", "e6", "e7"] {
            state.push_event(event(id, "s1")).await;
        }
        // 先订阅再取回放快照：订阅之后入队的 e8 走实时，而不是回放。
        let receiver = state.subscribe();
        let replay = state.events_after(None, "e5").await.expect("游标在队列中");
        let (sender, output) = common::progress::progress_channel(16);
        let task = tokio::spawn(forward_events(
            Replay::Events(replay),
            receiver,
            sender,
            None,
        ));
        state.push_event(event("e8", "s1")).await;
        drop(state);
        let frames = drain(output).await;
        task.await.expect("forward task");
        assert_eq!(event_ids(&frames), ["e6", "e7", "e8"]);
    }

    #[tokio::test]
    async fn lost_cursor_emits_a_reconcile_frame_before_live_events() {
        let (updates, receiver) = broadcast::channel::<LinkEvent>(4);
        let (sender, output) = common::progress::progress_channel(16);
        tokio::spawn(forward_events(Replay::Lost, receiver, sender, None));
        updates.send(event("e9", "s1")).expect("有订阅者");
        drop(updates);
        let frames = drain(output).await;
        assert_eq!(frames.len(), 2);
        assert_eq!(frames[0].label, "replay-cursor-lost");
        assert_eq!(frames[0].severity, "info");
        assert!(reconciles(&frames[0]), "游标失效必须先发对账帧");
        assert_eq!(event_ids(&frames[1..]), ["e9"]);
    }

    #[tokio::test]
    async fn first_connect_without_a_cursor_does_not_reconcile() {
        let (updates, receiver) = broadcast::channel::<LinkEvent>(4);
        let (sender, output) = common::progress::progress_channel(16);
        tokio::spawn(forward_events(Replay::Skipped, receiver, sender, None));
        updates.send(event("e1", "s1")).expect("有订阅者");
        drop(updates);
        let frames = drain(output).await;
        assert_eq!(event_ids(&frames), ["e1"], "不带游标的首连只收实时帧");
    }

    #[tokio::test]
    async fn slow_consumer_gets_a_stream_overflow_frame_and_the_stream_closes() {
        let (updates, receiver) = broadcast::channel::<LinkEvent>(1);
        let (sender, output) = common::progress::progress_channel(16);
        let task = tokio::spawn(forward_events(Replay::Skipped, receiver, sender, None));
        for id in ["a", "b", "c"] {
            let _ = updates.send(event(id, "s1"));
        }
        // 发送端仍在：收口必须来自溢出分支本身。
        let frames = drain(output).await;
        task.await.expect("forward task");
        assert_eq!(frames.len(), 1);
        assert_eq!(frames[0].label, state::event_type::STREAM_OVERFLOW);
        assert_eq!(frames[0].severity, "error");
        assert!(reconciles(&frames[0]));
        assert!(frames[0]
            .data
            .as_ref()
            .is_some_and(|data| data["skipped"].is_u64()));
    }

    #[tokio::test]
    async fn wildcard_reconcile_signal_reaches_scenario_filtered_streams() {
        let (updates, receiver) = broadcast::channel::<LinkEvent>(8);
        let (sender, output) = common::progress::progress_channel(16);
        tokio::spawn(forward_events(
            Replay::Skipped,
            receiver,
            sender,
            Some("s1".to_string()),
        ));
        let _ = updates.send(LinkEvent::reconcile("", "domain-event-lagged"));
        let _ = updates.send(LinkEvent::reconcile("s2", "domain-event-lagged"));
        let _ = updates.send(event("x1", "s1"));
        drop(updates);
        let frames = drain(output).await;
        let ids = event_ids(&frames);
        assert_eq!(ids.len(), 2, "通配对账帧 + s1 业务帧：{ids:?}");
        assert!(ids[0].starts_with("reconcile:*:"));
        assert_eq!(ids[1], "x1");
        assert_eq!(frames[0].label, state::event_type::STREAM_OVERFLOW);
    }

    #[tokio::test]
    async fn live_events_are_filtered_by_scenario() {
        let (updates, receiver) = broadcast::channel::<LinkEvent>(8);
        let (sender, output) = common::progress::progress_channel(16);
        tokio::spawn(forward_events(
            Replay::Skipped,
            receiver,
            sender,
            Some("s1".to_string()),
        ));
        let _ = updates.send(event("x1", "s1"));
        let _ = updates.send(event("x2", "s2"));
        drop(updates);
        let frames = drain(output).await;
        assert_eq!(event_ids(&frames), ["x1"]);
    }
}
