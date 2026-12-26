//! R-Chess MQTT over TLS 客户端：连接、订阅、事件解析与重连。

use std::sync::{Arc, LazyLock, OnceLock};
use std::time::{Duration, Instant};

use chrono::Utc;
use common::event_bus::{DomainEvent, DomainEventBus};
use serde_json::Value;
use tokio::sync::mpsc;
use tokio::time::MissedTickBehavior;

use crate::config::{parse_broker, LinkConfig};
use crate::mqtt_codec::{self, ClientHandle, IncomingPublish};
use crate::state::{self, error_code, event_type, surface, ErrorOrigin, LinkEvent, LinkState};

const RECONNECT_DELAY: Duration = Duration::from_secs(5);
const KEEP_ALIVE: Duration = Duration::from_secs(30);

/// `scenario-operations` 的领域事件频道（单源 = 该服务 `events.rs::CHANNEL`）。
pub const DOMAIN_CHANNEL: &str = "Alioth.scenario-operations";

/// 连接建立后的 MQTT 客户端；领域事件转发任务据此发布到 R-Chess。
static CLIENT: LazyLock<tokio::sync::RwLock<Option<ClientHandle>>> =
    LazyLock::new(|| tokio::sync::RwLock::new(None));

/// 可注入的 MQTT 发布面：真实路径用 `ClientHandle`，单测用假实现验证对账信号。
#[async_trait::async_trait]
pub trait MqttPublisher: Send + Sync {
    async fn publish_raw(&self, topic: &str, payload: &[u8], retain: bool) -> Result<(), String>;
}

#[async_trait::async_trait]
impl MqttPublisher for ClientHandle {
    async fn publish_raw(&self, topic: &str, payload: &[u8], retain: bool) -> Result<(), String> {
        ClientHandle::publish(self, topic, payload, retain).await
    }
}

/// 未配置/空态 prefix 的兜底（与领域事件转发同一口径）。
fn effective_prefix(prefix: &str) -> String {
    if prefix.is_empty() {
        "alioth/vcommand".to_string()
    } else {
        prefix.to_string()
    }
}

/// 席位 MQTT intent → `scenario-operations` 写径；由 ns 组合根注入。
#[async_trait::async_trait]
pub trait IntentWriter: Send + Sync {
    async fn write(&self, username: &str, kind: &str, payload: &Value) -> Result<(), String>;
}

static INTENT_WRITER: OnceLock<Arc<dyn IntentWriter>> = OnceLock::new();

/// 注入写径实现；进程内单例，重复注入忽略。
pub fn set_intent_writer(writer: Arc<dyn IntentWriter>) {
    let _ = INTENT_WRITER.set(writer);
}

/// 启动一次（进程内单例）；未配置时把状态置为 `not_configured`，不阻塞网关启动。
pub fn ensure_started(state: Arc<LinkState>) {
    static STARTED: OnceLock<()> = OnceLock::new();
    match LinkConfig::from_env() {
        Ok(Some(config)) => {
            if STARTED.set(()).is_err() {
                return;
            }
            actix_web::rt::spawn(run(config, state));
        }
        Ok(None) => {
            actix_web::rt::spawn(async move {
                state
                    .mark_not_configured("V_COMMAND_LINK_BROKER_URL 未配置")
                    .await;
            });
        }
        Err(error) => {
            actix_web::rt::spawn(async move {
                state.mark_error(&error).await;
            });
        }
    }
}

/// 订阅 `scenario-operations` 领域事件并转发到 MQTT/驾驶舱 SSE；进程内单例。
///
/// 由 ns 组合根在 `wire_ns_subscriptions` 中接线（总线由平台 main 创建）。
pub fn spawn_domain_forwarder(bus: Arc<dyn DomainEventBus>) {
    static STARTED: OnceLock<()> = OnceLock::new();
    if STARTED.set(()).is_err() {
        return;
    }
    actix_web::rt::spawn(async move {
        let mut receiver = match bus.subscribe(DOMAIN_CHANNEL).await {
            Ok(receiver) => receiver,
            Err(error) => {
                log::error!("[v-command-link] 订阅领域事件失败：{error}");
                return;
            }
        };
        loop {
            match receiver.recv().await {
                Ok(event) => publish_domain_event(&event).await,
                Err(tokio::sync::broadcast::error::RecvError::Lagged(skipped)) => {
                    log::warn!("[v-command-link] 领域事件慢消费者丢弃 {skipped} 帧");
                    // 每个 Lagged 事件只触发一轮对账信号（不按跳过帧数放大），不伪造状态。
                    let state = state::global();
                    let prefix = effective_prefix(&state.status().await.topic_prefix);
                    let client = CLIENT.read().await.clone();
                    reconcile_on_forwarder_lag(
                        client.as_ref().map(|client| client as &dyn MqttPublisher),
                        &state,
                        &prefix,
                        skipped,
                    )
                    .await;
                }
                Err(_) => break,
            }
        }
    });
}

/// 领域事件 → 驾驶舱 topic + SSE 状态；未连接时只保留 SSE 读面，不伪造发布成功。
pub async fn publish_domain_event(event: &DomainEvent) {
    let state = state::global();
    let client = CLIENT.read().await.clone();
    publish_domain_event_with(
        &state,
        client.as_ref().map(|client| client as &dyn MqttPublisher),
        event,
    )
    .await;
}

/// `publish_domain_event` 的可注入核心：MQTT 不可用/发布失败时登记可见的 `link.error`
/// （`MQTT_PUBLISH_FAILED`）、置待补发标记并尝试发对账信号；MQTT 只是通知通道，不是状态真源。
async fn publish_domain_event_with(
    state: &LinkState,
    client: Option<&dyn MqttPublisher>,
    event: &DomainEvent,
) {
    let prefix = effective_prefix(&state.status().await.topic_prefix);
    let Some((topic, link_event, bytes)) = domain_event_envelope(&prefix, event) else {
        // 不可路由帧（缺想定归属）：显式登记带内 link.error 后再返回，不再静默丢弃。
        // 事件缺 scenario_id（空串占位），不登记进 `service.json#publishes`（带内诊断不落声明面）。
        state
            .push_event(LinkEvent::error(
                "routing",
                &event.entity_id.to_string(),
                error_code::ROUTING_MISSING_SCENARIO,
                "事件缺少想定归属，未转发 MQTT",
                ErrorOrigin {
                    surface: surface::COCKPIT.to_string(),
                    entity_id: Some(event.entity_id.to_string()),
                    ..Default::default()
                },
            ))
            .await;
        return;
    };
    let scenario_id = link_event.scenario_id.clone();
    state.push_event(link_event).await;

    let Some(client) = client else {
        log::warn!(
            "[v-command-link] MQTT 未连接，领域事件 {} 仅保留 SSE 读面",
            event.entity_id
        );
        state.mark_reconcile_pending();
        state
            .push_event(LinkEvent::error(
                "publish",
                &event.entity_id.to_string(),
                error_code::MQTT_PUBLISH_FAILED,
                "MQTT 未连接，领域事件未转发",
                ErrorOrigin {
                    scenario_id: scenario_id.clone(),
                    surface: surface::COCKPIT.to_string(),
                    entity_id: Some(event.entity_id.to_string()),
                    actor_id: None,
                },
            ))
            .await;
        publish_reconcile_signals(
            None,
            state,
            &prefix,
            std::slice::from_ref(&scenario_id),
            "mqtt-publish-failed",
        )
        .await;
        return;
    };
    if let Err(error) = client.publish_raw(&topic, &bytes, false).await {
        log::warn!("[v-command-link] 发布领域事件到 {topic} 失败：{error}");
        state.mark_reconcile_pending();
        state
            .push_event(LinkEvent::error(
                "publish",
                &event.entity_id.to_string(),
                error_code::MQTT_PUBLISH_FAILED,
                &error.to_string(),
                ErrorOrigin {
                    scenario_id: scenario_id.clone(),
                    surface: surface::COCKPIT.to_string(),
                    entity_id: Some(event.entity_id.to_string()),
                    actor_id: None,
                },
            ))
            .await;
        // 连接可能已不可用：尝试发信号；失败不伪造成功，重连路径会按已知想定补发。
        publish_reconcile_signals(
            Some(client),
            state,
            &prefix,
            std::slice::from_ref(&scenario_id),
            "mqtt-publish-failed",
        )
        .await;
    }
}

/// 显式对账信号信封：与领域事件同主题（`{prefix}/{scenario}/cockpit/order`），非 retained。
fn reconcile_envelope(
    prefix: &str,
    scenario_id: &str,
    reason: &str,
) -> (String, LinkEvent, Vec<u8>) {
    let signal = LinkEvent::reconcile(scenario_id, reason);
    let envelope = serde_json::json!({
        "eventId": signal.event_id,
        "eventType": signal.event_type,
        "scenarioId": scenario_id, // id-json-ok: 值本身已是 &str
        "surface": surface::COCKPIT,
        "entityId": serde_json::Value::Null,
        "occurredAt": signal.occurred_at,
        "actorId": serde_json::Value::Null,
        "payload": signal.payload,
    });
    let bytes = serde_json::to_vec(&envelope).unwrap_or_default();
    let topic = format!("{prefix}/{scenario_id}/cockpit/order");
    (topic, signal, bytes)
}

/// 向每个想定广播 SSE 对账信号并在有发布面时发布 MQTT 对账信号（非 retained）。
///
/// - 想去重、去空白；无任何想定时只广播一帧通配 SSE 对账信号（`scenarioId = ""`），
///   MUST NOT 伪造 MQTT 主题。
/// - 返回 `(想定目标数, MQTT 失败数)`；失败只记日志、不伪造成功。
async fn publish_reconcile_signals(
    publisher: Option<&dyn MqttPublisher>,
    state: &LinkState,
    prefix: &str,
    scenarios: &[String],
    reason: &str,
) -> (usize, usize) {
    let mut deduped: Vec<String> = Vec::new();
    for scenario in scenarios {
        let id = scenario.trim();
        if !id.is_empty() && !deduped.iter().any(|seen| seen == id) {
            deduped.push(id.to_string());
        }
    }
    if deduped.is_empty() {
        state.broadcast_event(LinkEvent::reconcile("", reason));
        return (0, 0);
    }
    let mut failures = 0;
    for scenario in &deduped {
        let (topic, signal, bytes) = reconcile_envelope(prefix, scenario, reason);
        state.broadcast_event(signal);
        if let Some(publisher) = publisher {
            if let Err(error) = publisher.publish_raw(&topic, &bytes, false).await {
                log::warn!("[v-command-link] 发布对账信号到 {topic} 失败：{error}");
                failures += 1;
            }
        }
    }
    (deduped.len(), failures)
}

/// DomainEventBus 滞后处理：一次 `Lagged` 触发一轮对账信号（对已知想定逐个发，有界）。
/// 已知想定为空时不伪造想定：只广播通配 SSE 对账帧并登记显式 `link.error`。
async fn reconcile_on_forwarder_lag(
    publisher: Option<&dyn MqttPublisher>,
    state: &LinkState,
    prefix: &str,
    skipped: u64,
) -> (usize, usize) {
    if skipped == 0 {
        return (0, 0);
    }
    let scenarios = state.known_scenarios().await;
    let (targets, failures) =
        publish_reconcile_signals(publisher, state, prefix, &scenarios, "domain-event-lagged")
            .await;
    if targets == 0 {
        state
            .push_event(LinkEvent::error(
                "reconcile",
                "lagged",
                error_code::ROUTING_MISSING_SCENARIO,
                "领域事件慢消费者滞后且无已知想定可路由，已广播 SSE 通配对账帧",
                ErrorOrigin {
                    surface: surface::COCKPIT.to_string(),
                    ..Default::default()
                },
            ))
            .await;
    }
    (targets, failures)
}

/// 连接建立/重连成功后的补发：对桥已知想定逐个发对账信号（非 retained），并清除待补发标记。
/// 首连也安全：客户端只是多一次 HTTP 全量对账。
async fn flush_reconcile_on_connect(
    publisher: &dyn MqttPublisher,
    state: &LinkState,
    prefix: &str,
    reason: &str,
) -> (usize, usize) {
    state.take_reconcile_pending();
    let scenarios = state.known_scenarios().await;
    publish_reconcile_signals(Some(publisher), state, prefix, &scenarios, reason).await
}

/// 领域事件 → (`cockpit/order` topic, 驾驶舱事件, MQTT 信封)。
/// 席位 intent：身份只认 broker 透传的 `x-rchess-username`（每席位 ACL 凭据）；
/// 载荷自述 userId/actorId 只用于展示与 presence，MUST NOT 进入写径授权。
/// `entityId` 随载荷下传供写径判重；失败只发布 `link.error`，不伪造成功。
async fn handle_intent(event: &LinkEvent) {
    let Some(writer) = INTENT_WRITER.get().cloned() else {
        return;
    };
    let kind = event
        .event_type
        .strip_suffix(".intent")
        .unwrap_or(&event.event_type);
    if kind != "receipt" && kind != "observation" {
        return;
    }
    let actor = event.actor_id.clone().unwrap_or_default();
    let mut payload = event
        .payload
        .get("payload")
        .cloned()
        .unwrap_or_else(|| event.payload.clone());
    if let Some(entity_id) = &event.entity_id {
        if let Some(object) = payload.as_object_mut() {
            object.insert("entityId".to_string(), Value::String(entity_id.clone()));
        }
    }
    if actor.trim().is_empty() {
        push_link_error(
            event,
            error_code::INTENT_UNAUTHENTICATED,
            "intent 缺少 broker 认证身份（x-rchess-username）",
        )
        .await;
        return;
    }
    if let Err(error) = writer.write(&actor, kind, &payload).await {
        log::warn!("[v-command-link] intent 写径失败（{actor}/{kind}）：{error}");
        push_link_error(event, error_code::INTENT_WRITE_FAILED, &error).await;
    }
}

/// intent 写径失败：登记一条带错误码的链路错误，沿用源事件（席位）的归属。
async fn push_link_error(event: &LinkEvent, code: &'static str, error: &str) {
    state::global()
        .push_event(LinkEvent::error(
            "intent",
            &event.event_id,
            code,
            error,
            ErrorOrigin {
                scenario_id: event.scenario_id.clone(),
                surface: event.surface.clone(),
                entity_id: event.entity_id.clone(),
                actor_id: event.actor_id.clone(),
            },
        ))
        .await;
}

fn domain_event_envelope(
    prefix: &str,
    event: &DomainEvent,
) -> Option<(String, LinkEvent, Vec<u8>)> {
    let payload = &event.payload;
    let scenario_id = payload
        .get("scenarioId")
        .and_then(Value::as_str)?
        .to_string();
    let event_id = payload
        .get("eventId")
        .and_then(Value::as_str)
        .map(str::to_string)
        .unwrap_or_else(|| event.entity_id.to_string());
    let event_type = payload
        .get("eventType")
        .and_then(Value::as_str)
        .unwrap_or(&event.event_type)
        .to_string();
    let occurred_at = payload
        .get("occurredAt")
        .and_then(Value::as_str)
        .map(str::to_string)
        .unwrap_or_else(|| event.timestamp.to_rfc3339());
    let actor_id = payload
        .get("actorId")
        .and_then(Value::as_str)
        .map(str::to_string);
    let envelope = serde_json::json!({
        "eventId": event_id, // id-json-ok: 值本身已是 String（上方 Value::as_str）
        "eventType": event_type,
        "scenarioId": scenario_id, // id-json-ok: 值本身已是 String（上方 Value::as_str）
        "surface": surface::COCKPIT,
        "entityId": event.entity_id.to_string(),
        "occurredAt": occurred_at,
        "actorId": actor_id, // id-json-ok: 值本身已是 Option<String>
        "payload": payload,
    });
    let bytes = serde_json::to_vec(&envelope).ok()?;
    let topic = format!("{prefix}/{scenario_id}/cockpit/order");
    Some((
        topic,
        LinkEvent::domain(
            event_id,
            event_type,
            scenario_id,
            event.entity_id.to_string(),
            occurred_at,
            actor_id,
            payload.clone(),
        ),
        bytes,
    ))
}

async fn run(config: LinkConfig, state: Arc<LinkState>) {
    if let Some((not_after, soon)) = certificate_expiry(&config.cert_path) {
        if soon {
            log::warn!("[v-command-link] 客户端证书将在 30 天内到期：{not_after}");
        }
        state.set_cert_info(not_after, soon).await;
    }
    loop {
        state.mark_connecting().await;
        let mut denied = false;
        if let Err(error) = connect_once(&config, state.clone()).await {
            log::warn!("[v-command-link] {error}");
            denied = is_auth_failure(&error);
            if denied {
                state.mark_denied(&error).await;
            } else {
                state.mark_error(&error).await;
            }
        }
        // TLS/认证失败 fail-closed：拉长重试间隔，避免凭据错误造成重连风暴。
        tokio::time::sleep(if denied {
            Duration::from_secs(60)
        } else {
            RECONNECT_DELAY
        })
        .await;
    }
}

/// 读取 mTLS 客户端证书到期时间；返回 (RFC3339, 是否 30 天内到期)。
fn certificate_expiry(path: &str) -> Option<(String, bool)> {
    let bytes = std::fs::read(path).ok()?;
    let (_, pem) = x509_parser::pem::parse_x509_pem(&bytes).ok()?;
    let cert = pem.parse_x509().ok()?;
    let not_after = cert.validity().not_after.to_datetime();
    Some((
        not_after.to_string(),
        expires_soon(not_after.unix_timestamp(), Utc::now().timestamp()),
    ))
}

fn expires_soon(not_after: i64, now: i64) -> bool {
    not_after - now < 30 * 24 * 60 * 60
}

/// SUBACK 等待：broker 可能在 SUBACK 之前推送 retained PUBLISH（QoS0 / retain 位=1，
/// 首字节 0x31 等），连接期跳过并由 HTTP 快照对账兜底；其它非 SUBACK 帧仍视为协议错误。
async fn wait_for_suback<R>(reader: &mut R) -> Result<Vec<u8>, String>
where
    R: tokio::io::AsyncRead + Unpin,
{
    loop {
        let (frame_first, frame_body) = mqtt_codec::read_frame(reader)
            .await
            .map_err(|error| format!("SUBACK 阶段：{error}"))?;
        if frame_first == 0x90 {
            return Ok(frame_body);
        }
        if frame_first & 0xf0 == 0x30 {
            continue;
        }
        return Err(format!("SUBACK 首字节非法：0x{frame_first:02x}"));
    }
}

/// TLS 握手 / mTLS / MQTT 认证失败 → denied；broker 断线等仍走 reconnect。
fn is_auth_failure(error: &str) -> bool {
    let text = error.to_ascii_lowercase();
    [
        "certificate",
        "cert",
        "tls",
        "ssl",
        "auth",
        "credential",
        "badusernamepassword",
        "bad user name",
        "not authorized",
        "access denied",
        "permission denied",
    ]
    .iter()
    .any(|needle| text.contains(needle))
}

async fn connect_once(config: &LinkConfig, state: Arc<LinkState>) -> Result<(), String> {
    *CLIENT.write().await = None;
    let (_, _, tls) = parse_broker(&config.broker_url)?;
    state
        .set_metadata(
            &config.broker_url,
            tls,
            &config.client_id,
            &config.topic_prefix,
        )
        .await;

    let mut stream = mqtt_codec::open_stream(config).await?;

    // CONNECT / CONNACK
    let connect = mqtt_codec::build_connect(
        &config.client_id,
        &config.username,
        &config.password,
        KEEP_ALIVE.as_secs() as u16,
    );
    mqtt_codec::write_frame(&mut stream, &connect).await?;
    let (first, body) = mqtt_codec::read_frame(&mut stream)
        .await
        .map_err(|error| format!("CONNACK 阶段：{error}"))?;
    if first != 0x20 {
        return Err(format!("CONNACK 首字节非法：0x{first:02x}"));
    }
    match mqtt_codec::parse_connack(&body)? {
        0x00 => {}
        0x86 => {
            return Err("MQTT 认证失败（auth）：bad username/password（CONNACK 0x86）".to_string())
        }
        0x87 => return Err("MQTT 认证失败（auth）：not authorized（CONNACK 0x87）".to_string()),
        reason => return Err(format!("MQTT CONNACK 拒绝：0x{reason:02x}")),
    }

    // SUBSCRIBE / SUBACK
    let subscriptions = vec![
        format!("{}/+/surface/+/#", config.topic_prefix),
        format!("{}/+/cockpit/#", config.topic_prefix),
    ];
    let subscribe = mqtt_codec::build_subscribe(1, &subscriptions);
    mqtt_codec::write_frame(&mut stream, &subscribe).await?;
    let body = wait_for_suback(&mut stream).await?;
    mqtt_codec::parse_suback(&body)?;

    state.mark_connected(subscriptions).await;
    let (mut reader, mut writer) = tokio::io::split(stream);
    let (to_writer, mut from_commands) = mpsc::channel::<Vec<u8>>(64);
    let (client, pending) = ClientHandle::new(to_writer.clone());
    *CLIENT.write().await = Some(client.clone());

    let writer_task = tokio::spawn(async move {
        while let Some(frame) = from_commands.recv().await {
            if let Err(error) = mqtt_codec::write_frame(&mut writer, &frame).await {
                log::warn!("[v-command-link] MQTT 写失败：{error}");
                break;
            }
        }
    });

    let (frame_tx, mut frame_rx) = mpsc::channel::<(u8, Vec<u8>)>(64);
    let reader_task = tokio::spawn(async move {
        loop {
            match mqtt_codec::read_frame(&mut reader).await {
                Ok((first, body)) => {
                    if first & 0xf0 == 0x40 {
                        if body.len() >= 2 {
                            let packet_id = u16::from_be_bytes([body[0], body[1]]);
                            if let Some(ack) = pending.lock().await.remove(&packet_id) {
                                let _ = ack.send(());
                            }
                        }
                        continue;
                    }
                    if frame_tx.send((first, body)).await.is_err() {
                        break;
                    }
                }
                Err(error) => {
                    log::warn!("[v-command-link] 已连接后 MQTT 读失败：{error}");
                    break;
                }
            }
        }
    });

    let status_payload = serde_json::to_vec(&state.status().await)
        .map_err(|error| format!("serialize link status: {error}"))?;
    if let Err(error) = client
        .publish(
            &format!("{}/link", config.topic_prefix),
            &status_payload,
            true,
        )
        .await
    {
        reader_task.abort();
        writer_task.abort();
        *CLIENT.write().await = None;
        return Err(error);
    }

    // 重连/首连后不假定断线窗口由 MQTT 自动补齐：对已知想定补发显式对账信号。
    let prefix = effective_prefix(&config.topic_prefix);
    let reason = if state.reconcile_pending() {
        "mqtt-reconnected"
    } else {
        "mqtt-connected"
    };
    flush_reconcile_on_connect(&client, &state, &prefix, reason).await;

    let mut keepalive = tokio::time::interval(KEEP_ALIVE);
    keepalive.set_missed_tick_behavior(MissedTickBehavior::Delay);
    let mut last_inbound = Instant::now();
    let result = loop {
        tokio::select! {
            frame = frame_rx.recv() => {
                let Some((first, body)) = frame else {
                    break Err("MQTT 连接已关闭".to_string());
                };
                last_inbound = Instant::now();
                match first & 0xf0 {
                    0x30 => match mqtt_codec::parse_publish(first, &body) {
                        Ok(publish) => {
                            if publish.qos == 1 {
                                if let Some(packet_id) = publish.packet_id {
                                    if to_writer
                                        .send(mqtt_codec::build_puback(packet_id))
                                        .await
                                        .is_err()
                                    {
                                        break Err("MQTT 写通道已关闭".to_string());
                                    }
                                }
                            }
                            handle_incoming_publish(&config.topic_prefix, &publish, state.clone())
                                .await;
                        }
                        Err(error) => {
                            log::warn!("[v-command-link] 丢弃无法解析的 PUBLISH：{error}");
                        }
                    },
                    0x40 | 0xd0 => {}
                    _ => {}
                }
            }
            _ = keepalive.tick() => {
                if last_inbound.elapsed() >= KEEP_ALIVE * 2 {
                    break Err("MQTT keepalive 超时".to_string());
                }
                if to_writer.send(mqtt_codec::build_pingreq()).await.is_err() {
                    break Err("MQTT 写通道已关闭".to_string());
                }
            }
        }
    };

    reader_task.abort();
    writer_task.abort();
    *CLIENT.write().await = None;
    result
}

/// 入站 PUBLISH → 链路事件/席位 presence/intent 写径。
async fn handle_incoming_publish(prefix: &str, publish: &IncomingPublish, state: Arc<LinkState>) {
    // 席位连接时为清除 broker 上残留 retained 在位帧而发出的零字节 PUBLISH：不是链路帧。
    // 不拦的话 `event_from_publish` 会把它回退成 presence，凭空登记一条在线席位。
    if publish.payload.is_empty() {
        return;
    }
    let username = publish
        .user_properties
        .iter()
        .find(|(key, _)| key == "x-rchess-username")
        .map(|(_, value)| value.as_str());
    let Some(event) = event_from_publish(prefix, &publish.topic, &publish.payload, username) else {
        return;
    };
    if let Some(reason) = reserved_frame_reason(&event) {
        // 流控保留字不进事件流（驾驶舱共享 hook 会把它识别成对账帧）：显式登记带内错误。
        state
            .push_event(LinkEvent::error(
                "reserved",
                &event.event_id,
                error_code::STREAM_RESERVED_FRAME,
                &reason,
                ErrorOrigin {
                    scenario_id: event.scenario_id.clone(),
                    surface: event.surface.clone(),
                    entity_id: event.entity_id.clone(),
                    actor_id: event.actor_id.clone(),
                },
            ))
            .await;
        return;
    }
    let is_presence = matches!(
        event.event_type.as_str(),
        event_type::PRESENCE | event_type::PRESENCE_HEARTBEAT
    );
    if event.surface != surface::COCKPIT && is_presence {
        state.upsert_seat(&seat_report_from_event(&event)).await;
    }
    if event.event_type == event_type::PRESENCE_HEARTBEAT {
        return;
    }
    let is_new = state.push_event(event.clone()).await;
    if is_new && event.event_type.ends_with(".intent") {
        handle_intent(&event).await;
    }
}

/// 入站帧若带流控保留字，返回原因。驾驶舱共享 hook 把 `eventType: "stream-overflow"` 与
/// `reconcile: true` 识别为对账帧；不拦的话席位可以让驾驶舱反复全量对账。
fn reserved_frame_reason(event: &LinkEvent) -> Option<String> {
    if event.event_type == event_type::STREAM_OVERFLOW {
        return Some("eventType 使用了流控保留字 stream-overflow，未进入链路事件流".to_string());
    }
    if event.payload.get("reconcile").and_then(Value::as_bool) == Some(true) {
        return Some("载荷携带流控保留字 reconcile，未进入链路事件流".to_string());
    }
    None
}

/// `{prefix}/{scenario}/surface/{surface}/{kind}` 或 `{prefix}/{scenario}/cockpit/{kind}`。
pub fn parse_topic(prefix: &str, topic: &str) -> Option<(String, String, String)> {
    let rest = topic.strip_prefix(prefix)?.strip_prefix('/')?;
    let mut parts = rest.split('/');
    let scenario = parts.next()?.to_string();
    match parts.next()? {
        "surface" => {
            let surface = parts.next()?.to_string();
            let kind = parts.next()?.to_string();
            Some((scenario, surface, kind))
        }
        "cockpit" => Some((scenario, "cockpit".to_string(), parts.next()?.to_string())),
        _ => None,
    }
}

fn event_from_publish(
    prefix: &str,
    topic: &str,
    payload: &[u8],
    username: Option<&str>,
) -> Option<LinkEvent> {
    let (scenario_id, surface, kind) = parse_topic(prefix, topic)?;
    let value: Value = serde_json::from_slice(payload).unwrap_or_else(|_| serde_json::json!({}));
    let event_type = value
        .get("eventType")
        .and_then(Value::as_str)
        .map(str::to_string)
        .unwrap_or_else(|| kind.clone());
    let occurred_at = value
        .get("occurredAt")
        .and_then(Value::as_str)
        .map(str::to_string)
        .unwrap_or_else(|| Utc::now().to_rfc3339());
    let event_id = value
        .get("eventId")
        .and_then(Value::as_str)
        .map(str::to_string)
        .unwrap_or_else(|| format!("{topic}:{}", Utc::now().timestamp_micros()));
    Some(LinkEvent {
        event_id,
        event_type,
        scenario_id,
        surface,
        entity_id: value
            .get("entityId")
            .and_then(Value::as_str)
            .map(str::to_string),
        occurred_at,
        // actor 只取 broker 透传的认证用户名；载荷 actorId 是客户端自述，不作身份。
        actor_id: username.map(str::to_string),
        payload: value,
    })
}

/// presence 帧 → `SeatReport`：兼容旧客户端（只有 clientId）与新客户端（身份/状态/定位）。
fn seat_report_from_event(event: &LinkEvent) -> state::SeatReport {
    use state::{SeatLocation, SeatPosition, SeatReadinessPatch, SeatReport, SeatSubject};
    let inner = event.payload.get("payload").unwrap_or(&event.payload);
    let text = |key: &str| {
        inner
            .get(key)
            .and_then(Value::as_str)
            .map(str::to_string)
            .filter(|value| !value.trim().is_empty())
    };
    SeatReport {
        scenario_id: event.scenario_id.clone(),
        surface: event.surface.clone(),
        client_id: text("clientId").unwrap_or_else(|| event.surface.clone()),
        user_id: text("userId"),
        display_name: text("displayName"),
        subject: inner
            .get("subject")
            .cloned()
            .and_then(|value| serde_json::from_value::<SeatSubject>(value).ok()),
        position: inner
            .get("position")
            .cloned()
            .and_then(|value| serde_json::from_value::<SeatPosition>(value).ok()),
        status: text("status"),
        location: inner
            .get("location")
            .cloned()
            .and_then(|value| serde_json::from_value::<SeatLocation>(value).ok()),
        readiness: inner
            .get("readiness")
            .cloned()
            .and_then(|value| serde_json::from_value::<SeatReadinessPatch>(value).ok()),
        cert_subject: text("certSubject"),
        cert_fingerprint: text("certFingerprint"),
        reported_at: Some(event.occurred_at.clone()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct FakePublisher {
        fail: bool,
        published: std::sync::Mutex<Vec<(String, Vec<u8>, bool)>>,
    }

    impl FakePublisher {
        fn ok() -> Self {
            Self {
                fail: false,
                published: std::sync::Mutex::new(Vec::new()),
            }
        }
        fn failing() -> Self {
            Self {
                fail: true,
                published: std::sync::Mutex::new(Vec::new()),
            }
        }
        fn published(&self) -> Vec<(String, Vec<u8>, bool)> {
            self.published.lock().expect("发布记录锁").clone()
        }
    }

    #[async_trait::async_trait]
    impl MqttPublisher for FakePublisher {
        async fn publish_raw(
            &self,
            topic: &str,
            payload: &[u8],
            retain: bool,
        ) -> Result<(), String> {
            self.published.lock().expect("发布记录锁").push((
                topic.to_string(),
                payload.to_vec(),
                retain,
            ));
            if self.fail {
                Err("broker down".to_string())
            } else {
                Ok(())
            }
        }
    }

    fn domain_event(scenario: &str, id: &str) -> DomainEvent {
        DomainEvent::new(
            "Alioth.scenario-operations.mission.created",
            "scenario-operations",
            42,
            serde_json::json!({
                "eventId": id, // id-json-ok: 测试夹具值本身已是 &str
                "eventType": "Alioth.scenario-operations.mission.created",
                "scenarioId": scenario, // id-json-ok: 测试夹具值本身已是 &str
                "occurredAt": "2026-12-20T08:00:00Z"
            }),
        )
        .expect("domain event")
    }

    fn drain_reconcile_signals(
        receiver: &mut tokio::sync::broadcast::Receiver<LinkEvent>,
    ) -> Vec<LinkEvent> {
        let mut rows = Vec::new();
        while let Ok(event) = receiver.try_recv() {
            if event.event_type == event_type::STREAM_OVERFLOW {
                rows.push(event);
            }
        }
        rows
    }

    #[test]
    fn parses_surface_topic() {
        assert_eq!(
            parse_topic(
                "alioth/vcommand",
                "alioth/vcommand/s1/surface/vehicle-commander/receipt"
            ),
            Some((
                "s1".to_string(),
                "vehicle-commander".to_string(),
                "receipt".to_string()
            ))
        );
    }

    #[test]
    fn parses_cockpit_topic() {
        assert_eq!(
            parse_topic("alioth/vcommand", "alioth/vcommand/s1/cockpit/order"),
            Some(("s1".to_string(), "cockpit".to_string(), "order".to_string()))
        );
    }

    #[test]
    fn rejects_foreign_topic() {
        assert_eq!(parse_topic("alioth/vcommand", "other/s1/order"), None);
    }

    #[test]
    fn builds_event_from_payload() {
        let raw =
            br#"{"eventId":"e1","eventType":"mission.issued","occurredAt":"2026-12-02T12:00:00Z"}"#;
        let event = event_from_publish(
            "alioth/vcommand",
            "alioth/vcommand/s1/surface/vehicle-commander/receipt",
            raw,
            Some("seat-commander"),
        )
        .expect("event");
        assert_eq!(event.event_id, "e1");
        assert_eq!(event.scenario_id, "s1");
        assert_eq!(event.surface, "vehicle-commander");
        assert_eq!(event.event_type, "mission.issued");
        assert_eq!(event.actor_id.as_deref(), Some("seat-commander"));
    }

    #[test]
    fn forwards_domain_event_to_cockpit_order() {
        let event = DomainEvent::new(
            "Alioth.scenario-operations.mission.created",
            "scenario-operations",
            42,
            serde_json::json!({
                "eventId": "e42",
                "eventType": "Alioth.scenario-operations.mission.created",
                "scenarioId": "s1",
                "occurredAt": "2026-12-02T12:00:00Z",
                "actorId": "7"
            }),
        )
        .expect("domain event");
        let (topic, link, bytes) =
            domain_event_envelope("alioth/vcommand", &event).expect("envelope");
        assert_eq!(topic, "alioth/vcommand/s1/cockpit/order");
        assert_eq!(link.surface, "cockpit");
        assert_eq!(link.event_id, "e42");
        let wire: Value = serde_json::from_slice(&bytes).expect("wire json");
        assert_eq!(wire["surface"], "cockpit");
        assert_eq!(wire["scenarioId"], "s1");
    }

    #[tokio::test]
    async fn unroutable_domain_event_registers_link_error() {
        // 缺 scenarioId ⇒ 信封为 None（不可路由）：必须显式登记 link.error，不再静默返回。
        let event = DomainEvent::new(
            "Alioth.scenario-operations.observation.created",
            "scenario-operations",
            42,
            serde_json::json!({
                "eventId": "e-unroutable",
                "eventType": "Alioth.scenario-operations.observation.created",
                "occurredAt": "2026-12-20T08:00:00Z"
            }),
        )
        .expect("domain event");
        let before = state::global().events(None, None).await.len();
        publish_domain_event(&event).await;
        let events = state::global().events(None, None).await;
        assert_eq!(
            events.len(),
            before + 1,
            "不可路由帧必须显式登记一条 link.error"
        );
        let logged = events.last().expect("事件已登记");
        assert_eq!(logged.event_type, "link.error");
        assert!(
            logged.event_id.starts_with("link-error:routing:42:")
                && logged.event_id.len() > "link-error:routing:42:".len(),
            "event_id 形如 link-error:routing:{{entity_id}}:{{micros}}：{}",
            logged.event_id
        );
        assert_eq!(logged.scenario_id, "", "scenario_id 以空串占位");
        assert_eq!(logged.surface, "cockpit");
        assert_eq!(logged.entity_id.as_deref(), Some("42"));
        assert_eq!(logged.payload["error"], "事件缺少想定归属，未转发 MQTT");
        assert_eq!(logged.payload["code"], "ROUTING_MISSING_SCENARIO");
    }

    #[test]
    fn flags_cert_expiring_within_30_days() {
        let now = 1_800_000_000;
        assert!(expires_soon(now + 29 * 24 * 60 * 60, now));
        assert!(!expires_soon(now + 31 * 24 * 60 * 60, now));
    }

    #[tokio::test]
    async fn skips_retained_publish_before_suback() {
        let mut wire = Vec::new();
        // retained QoS0 PUBLISH（0x31） + 普通 QoS0 PUBLISH（0x30） + 合法 SUBACK（0x90）
        wire.extend_from_slice(&[0x31, 0x03, b'a', b'b', b'c']);
        wire.extend_from_slice(&[0x30, 0x02, b'x', b'y']);
        wire.extend_from_slice(&[0x90, 0x03, 0x00, 0x01, 0x00]);
        let mut cursor = std::io::Cursor::new(wire);
        let body = wait_for_suback(&mut cursor).await.expect("SUBACK");
        assert_eq!(body, vec![0x00, 0x01, 0x00]);
    }

    #[tokio::test]
    async fn rejects_unexpected_frame_before_suback() {
        let mut cursor = std::io::Cursor::new(vec![0x20, 0x02, 0x00, 0x00]);
        let error = wait_for_suback(&mut cursor)
            .await
            .expect_err("非 SUBACK/PUBLISH 帧必须报错");
        assert!(error.contains("SUBACK 首字节非法"), "{error}");
    }

    #[test]
    fn classifies_auth_failures_as_denied() {
        assert!(is_auth_failure("invalid peer certificate"));
        assert!(is_auth_failure("Invalid credentials"));
        assert!(is_auth_failure("Not authorized to publish"));
        assert!(!is_auth_failure("Connection closed by peer abruptly"));
        assert!(!is_auth_failure("Connection refused"));
    }

    #[test]
    fn payload_actor_id_is_not_trusted_as_identity() {
        let raw = br#"{"eventId":"e2","eventType":"receipt.intent","actorId":"356099400423426"}"#;
        let event = event_from_publish(
            "alioth/vcommand",
            "alioth/vcommand/s1/surface/vehicle-commander/receipt",
            raw,
            None,
        )
        .expect("event");
        assert_eq!(event.actor_id, None);
    }

    #[test]
    fn parses_simple_presence_payload() {
        let event = LinkEvent {
            event_id: "p1".to_string(),
            event_type: "presence".to_string(),
            scenario_id: "s1".to_string(),
            surface: "soldier".to_string(),
            entity_id: None,
            occurred_at: "2026-12-05T10:00:00Z".to_string(),
            actor_id: None,
            payload: serde_json::json!({
                "eventType": "presence",
                "payload": { "clientId": "seat-soldier-01", "online": true }
            }),
        };
        let report = seat_report_from_event(&event);
        assert_eq!(report.scenario_id, "s1");
        assert_eq!(report.surface, "soldier");
        assert_eq!(report.client_id, "seat-soldier-01");
        assert_eq!(report.user_id, None);
        assert_eq!(report.reported_at.as_deref(), Some("2026-12-05T10:00:00Z"));
    }

    #[test]
    fn parses_identity_presence_payload() {
        let event = LinkEvent {
            event_id: "p2".to_string(),
            event_type: "presence".to_string(),
            scenario_id: "s1".to_string(),
            surface: "vehicle-commander".to_string(),
            entity_id: None,
            occurred_at: "2026-12-05T10:00:00Z".to_string(),
            actor_id: Some("42".to_string()),
            payload: serde_json::json!({
                "eventType": "presence",
                "payload": {
                    "clientId": "seat-vehicle-co-01",
                    "userId": "42",
                    "displayName": "车长 张三",
                    "subject": { "id": "7", "code": "C4D-ORG", "name": "一连", "entityTable": "zc_id_team-military" },
                    "position": { "id": "9", "code": "POST-1", "name": "车长" },
                    "status": "degraded",
                    "location": { "lat": 30.1, "lon": 120.2, "accuracyM": 5.0 },
                    "certSubject": "CN=seat-soldier-abc",
                    "certFingerprint": "AA:BB:CC"
                }
            }),
        };
        let report = seat_report_from_event(&event);
        assert_eq!(report.user_id.as_deref(), Some("42"));
        assert_eq!(report.display_name.as_deref(), Some("车长 张三"));
        assert_eq!(
            report.subject.as_ref().map(|s| s.entity_table.as_str()),
            Some("zc_id_team-military")
        );
        assert_eq!(
            report.position.as_ref().map(|p| p.name.as_str()),
            Some("车长")
        );
        assert_eq!(report.status.as_deref(), Some("degraded"));
        assert_eq!(report.location.as_ref().map(|l| l.lon), Some(120.2));
        assert_eq!(report.cert_subject.as_deref(), Some("CN=seat-soldier-abc"));
        assert_eq!(report.cert_fingerprint.as_deref(), Some("AA:BB:CC"));
    }

    fn incoming(topic: &str, payload: &[u8]) -> IncomingPublish {
        IncomingPublish {
            topic: topic.to_string(),
            payload: payload.to_vec(),
            qos: 0,
            retain: false,
            dup: false,
            packet_id: None,
            user_properties: Vec::new(),
        }
    }

    #[tokio::test]
    async fn empty_payload_publish_never_registers_a_seat() {
        // 席位连接时清除残留 retained 在位帧的那一帧：零字节载荷，按 MQTT 语义仍会投递给桥。
        let state = Arc::new(LinkState::new());
        handle_incoming_publish(
            "alioth/vcommand",
            &incoming("alioth/vcommand/s1/surface/soldier/presence", b""),
            state.clone(),
        )
        .await;
        assert!(
            state.seats(Some("s1")).await.is_empty(),
            "零字节载荷不得登记在位"
        );
        assert!(
            state.events(None, None).await.is_empty(),
            "零字节载荷不得入队"
        );
    }

    #[tokio::test]
    async fn reserved_stream_control_words_are_rejected_and_logged() {
        let state = Arc::new(LinkState::new());
        let frames: [(&[u8], &str); 2] = [
            (
                br#"{"eventId":"r1","eventType":"stream-overflow"}"#,
                "r1",
            ),
            (
                br#"{"eventId":"r2","eventType":"presence","reconcile":true,"payload":{"clientId":"c1"}}"#,
                "r2",
            ),
        ];
        for (payload, _) in frames {
            handle_incoming_publish(
                "alioth/vcommand",
                &incoming("alioth/vcommand/s1/surface/soldier/presence", payload),
                state.clone(),
            )
            .await;
            // 错误帧 id 以微秒收尾：隔开两次登记，避免落在同一微秒被按 id 去重。
            tokio::time::sleep(Duration::from_millis(2)).await;
        }
        let events = state.events(None, None).await;
        assert_eq!(events.len(), 2, "每条保留字帧登记一条链路错误");
        for (event, (_, id)) in events.iter().zip(frames) {
            assert_eq!(event.event_type, event_type::LINK_ERROR);
            assert!(
                event
                    .event_id
                    .starts_with(&format!("link-error:reserved:{id}:")),
                "{}",
                event.event_id
            );
            assert_eq!(event.payload["code"], "STREAM_RESERVED_FRAME");
            assert_eq!(event.surface, "soldier");
        }
        // 带 reconcile 的那一帧本来是一条 presence：不得据此登记在位。
        assert!(
            state.seats(Some("s1")).await.is_empty(),
            "保留字帧不得登记在位"
        );
    }

    #[tokio::test]
    async fn lagged_forwarder_signals_each_known_scenario_once_and_queues_no_fake_events() {
        let state = LinkState::new();
        state
            .push_event(LinkEvent::domain(
                "e1".into(),
                "Alioth.scenario-operations.mission.created".into(),
                "s1".into(),
                "1".into(),
                "2026-12-20T08:00:00Z".into(),
                None,
                serde_json::json!({}),
            ))
            .await;
        state
            .push_event(LinkEvent::domain(
                "e2".into(),
                "Alioth.scenario-operations.mission.created".into(),
                "s2".into(),
                "2".into(),
                "2026-12-20T08:00:01Z".into(),
                None,
                serde_json::json!({}),
            ))
            .await;
        let mut receiver = state.subscribe();
        let publisher = FakePublisher::ok();

        let (targets, failures) =
            reconcile_on_forwarder_lag(Some(&publisher), &state, "alioth/vcommand", 7).await;
        assert_eq!((targets, failures), (2, 0));

        let mut topics: Vec<String> = publisher
            .published()
            .into_iter()
            .map(|(topic, _, _)| topic)
            .collect();
        topics.sort();
        assert_eq!(
            topics,
            vec![
                "alioth/vcommand/s1/cockpit/order".to_string(),
                "alioth/vcommand/s2/cockpit/order".to_string(),
            ]
        );
        for (_, bytes, retain) in publisher.published() {
            assert!(!retain, "对账信号 MUST 非 retained");
            let wire: Value = serde_json::from_slice(&bytes).expect("对账信封 JSON");
            assert_eq!(wire["eventType"], event_type::STREAM_OVERFLOW);
            assert_eq!(wire["payload"]["reconcile"], true);
            assert_eq!(wire["payload"]["reason"], "domain-event-lagged");
            assert_eq!(wire["surface"], surface::COCKPIT);
        }
        // 信号走广播、不污染业务事件队列：队列仍只有两条领域事件。
        let queued = state.events(None, None).await;
        assert_eq!(queued.len(), 2);
        assert!(queued
            .iter()
            .all(|event| event.event_type != event_type::STREAM_OVERFLOW));

        // 活跃 SSE 订阅者也收到每个想定一帧对账信号。
        let signals = drain_reconcile_signals(&mut receiver);
        assert_eq!(signals.len(), 2);
        for signal in signals {
            assert!(signal.payload["reconcile"].as_bool().unwrap_or(false));
            assert!(signal.event_id.starts_with("reconcile:"));
        }

        // skipped=0：不放大、不发信号。
        assert_eq!(
            reconcile_on_forwarder_lag(Some(&publisher), &state, "alioth/vcommand", 0).await,
            (0, 0)
        );
        assert_eq!(publisher.published().len(), 2);
    }

    #[tokio::test]
    async fn lagged_forwarder_without_known_scenarios_records_link_error_not_fake_topic() {
        let state = LinkState::new();
        let mut receiver = state.subscribe();
        let publisher = FakePublisher::ok();

        let outcome =
            reconcile_on_forwarder_lag(Some(&publisher), &state, "alioth/vcommand", 3).await;
        assert_eq!(outcome, (0, 0));
        assert!(
            publisher.published().is_empty(),
            "无已知想定时 MUST NOT 伪造 MQTT 主题"
        );
        let signals = drain_reconcile_signals(&mut receiver);
        assert_eq!(signals.len(), 1, "至少广播一帧通配 SSE 对账信号");
        assert_eq!(signals[0].scenario_id, "");
        assert_eq!(signals[0].event_type, event_type::STREAM_OVERFLOW);
        assert_eq!(signals[0].payload["reconcile"], true);

        let queued = state.events(None, None).await;
        assert_eq!(queued.len(), 1);
        assert_eq!(queued[0].event_type, event_type::LINK_ERROR);
        assert_eq!(queued[0].payload["code"], "ROUTING_MISSING_SCENARIO");
        assert!(queued[0]
            .event_id
            .starts_with("link-error:reconcile:lagged:"));
    }

    #[tokio::test]
    async fn publish_failure_records_link_error_and_marks_pending_then_reconnect_flushes() {
        let state = Arc::new(LinkState::new());
        state
            .set_metadata("mqtts://broker:8883", true, "bridge-1", "alioth/vcommand")
            .await;
        let mut receiver = state.subscribe();
        let failing = FakePublisher::failing();
        publish_domain_event_with(&state, Some(&failing), &domain_event("s1", "e-fail")).await;

        // 领域事件发布尝试 + 对账信号发布尝试（都失败、不伪造成功）。
        let attempts = failing.published();
        assert_eq!(attempts.len(), 2);
        assert!(attempts
            .iter()
            .all(|(topic, _, retain)| topic == "alioth/vcommand/s1/cockpit/order" && !retain));

        assert!(state.reconcile_pending(), "发布失败必须置待重连补发标记");
        let queued = state.events(None, None).await;
        let error = queued
            .iter()
            .find(|event| event.event_type == event_type::LINK_ERROR)
            .expect("保留可见 link.error");
        assert_eq!(error.payload["code"], "MQTT_PUBLISH_FAILED");
        assert_eq!(error.scenario_id, "s1");
        // SSE 仍收到对账信号（发布失败不影响活跃链路流）。
        let signals = drain_reconcile_signals(&mut receiver);
        assert!(signals.iter().any(|signal| signal.scenario_id == "s1"));

        // 重连：另一想定经在位席位进入已知集合，补发后清除待补发标记。
        state
            .upsert_seat(&state::SeatReport {
                scenario_id: "s2".to_string(),
                surface: "soldier".to_string(),
                ..Default::default()
            })
            .await;
        let recovered = FakePublisher::ok();
        let (targets, failures) =
            flush_reconcile_on_connect(&recovered, &state, "alioth/vcommand", "mqtt-reconnected")
                .await;
        assert_eq!((targets, failures), (2, 0));
        assert!(!state.reconcile_pending(), "重连补发后清除待补发标记");
        let mut topics: Vec<String> = recovered
            .published()
            .into_iter()
            .map(|(topic, _, _)| topic)
            .collect();
        topics.sort();
        assert_eq!(
            topics,
            vec![
                "alioth/vcommand/s1/cockpit/order".to_string(),
                "alioth/vcommand/s2/cockpit/order".to_string(),
            ]
        );
    }

    #[tokio::test]
    async fn missing_mqtt_client_records_link_error_and_flushes_after_reconnect() {
        let state = Arc::new(LinkState::new());
        state
            .set_metadata("mqtts://broker:8883", true, "bridge-1", "alioth/vcommand")
            .await;
        let mut receiver = state.subscribe();
        publish_domain_event_with(&state, None, &domain_event("s1", "e-offline")).await;
        assert!(state.reconcile_pending());
        let queued = state.events(None, None).await;
        let error = queued
            .iter()
            .find(|event| event.event_type == event_type::LINK_ERROR)
            .expect("未连接也必须有可见 link.error");
        assert_eq!(error.payload["code"], "MQTT_PUBLISH_FAILED");
        assert_eq!(error.scenario_id, "s1");
        // 连接不可用时仍经 SSE 广播对账信号，不伪造 MQTT 发布。
        assert!(drain_reconcile_signals(&mut receiver)
            .iter()
            .any(|signal| signal.scenario_id == "s1"));

        let publisher = FakePublisher::ok();
        let outcome =
            flush_reconcile_on_connect(&publisher, &state, "alioth/vcommand", "mqtt-reconnected")
                .await;
        assert_eq!(outcome, (1, 0));
        assert!(!state.reconcile_pending());
        assert_eq!(publisher.published().len(), 1);
    }

    #[tokio::test]
    async fn reconcile_envelope_is_rejected_by_inbound_reserved_guard() {
        let (topic, signal, bytes) =
            reconcile_envelope("alioth/vcommand", "s1", "domain-event-lagged");
        assert_eq!(topic, "alioth/vcommand/s1/cockpit/order");
        assert_eq!(signal.event_type, event_type::STREAM_OVERFLOW);
        let wire: Value = serde_json::from_slice(&bytes).expect("reconcile wire json");
        assert_eq!(wire["eventId"], signal.event_id);
        assert_eq!(wire["eventType"], "stream-overflow");
        assert_eq!(wire["scenarioId"], "s1");
        assert_eq!(wire["payload"]["reconcile"], true);

        // 若这类帧被伪造入站，桥按保留字拦截登记 STREAM_RESERVED_FRAME，而非当业务事件。
        let inbound = event_from_publish("alioth/vcommand", &topic, &bytes, Some("seat-soldier"))
            .expect("event parsed");
        assert!(reserved_frame_reason(&inbound).is_some());

        let state = Arc::new(LinkState::new());
        handle_incoming_publish("alioth/vcommand", &incoming(&topic, &bytes), state.clone()).await;
        let queued = state.events(None, None).await;
        assert_eq!(queued.len(), 1);
        assert_eq!(queued[0].event_type, event_type::LINK_ERROR);
        assert_eq!(queued[0].payload["code"], "STREAM_RESERVED_FRAME");
    }

    #[tokio::test]
    async fn intent_error_carries_its_code_and_the_seat_of_the_source() {
        let source = event_from_publish(
            "alioth/vcommand",
            "alioth/vcommand/s1/surface/vehicle-commander/observation",
            br#"{"eventId":"src-7","eventType":"observation.intent"}"#,
            Some("seat-commander"),
        )
        .expect("event");
        push_link_error(&source, error_code::INTENT_WRITE_FAILED, "写径失败").await;
        let events = state::global().events(None, None).await;
        let logged = events
            .iter()
            .rev()
            .find(|event| event.event_id.starts_with("link-error:intent:src-7:"))
            .expect("错误帧已登记");
        assert_eq!(logged.event_type, event_type::LINK_ERROR);
        assert_eq!(logged.scenario_id, "s1");
        assert_eq!(logged.surface, "vehicle-commander");
        assert_eq!(logged.actor_id.as_deref(), Some("seat-commander"));
        assert_eq!(logged.payload["error"], "写径失败");
        assert_eq!(logged.payload["code"], "INTENT_WRITE_FAILED");
    }
}
