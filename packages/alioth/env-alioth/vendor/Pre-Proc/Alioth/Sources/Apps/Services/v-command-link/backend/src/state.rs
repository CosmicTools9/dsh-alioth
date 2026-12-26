//! 链路状态：进程内单例；MQTT 任务写，HTTP/SSE 读。

use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, LazyLock};

use chrono::{DateTime, Duration, Utc};
use serde::{Deserialize, Serialize};
use tokio::sync::{broadcast, RwLock};

const EVENT_CAP: usize = 512;
const UPDATE_CAP: usize = 256;
/// 已知想定集合上限：只服务对账信号路由（去重、有界），不承载业务状态真源。
const KNOWN_SCENARIO_CAP: usize = 32;
/// 心跳 60s；超过 180s 未刷新即视为离线（防进程崩溃后永久在线）。
const SEAT_ONLINE_TTL_SECS: i64 = 180;

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LinkStatus {
    pub state: String,
    pub broker: Option<String>,
    pub tls: bool,
    pub client_id: String,
    pub topic_prefix: String,
    pub connected_at: Option<String>,
    pub last_error: Option<String>,
    pub subscriptions: Vec<String>,
    pub cert_not_after: Option<String>,
    pub cert_expires_soon: bool,
}

impl Default for LinkStatus {
    fn default() -> Self {
        Self {
            state: "not_configured".to_string(),
            broker: None,
            tls: false,
            client_id: String::new(),
            topic_prefix: String::new(),
            connected_at: None,
            last_error: None,
            subscriptions: Vec::new(),
            cert_not_after: None,
            cert_expires_soon: false,
        }
    }
}

/// 「我」的业务主体（`/api/auth/me` 的 `subject`；未绑定为 null）。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct SeatSubject {
    pub id: String,
    #[serde(default)]
    pub code: String,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub entity_table: String,
}

/// 「我」的任职岗位（`/api/auth/me` 的 `positions[]` 之一）。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct SeatPosition {
    pub id: String,
    #[serde(default)]
    pub code: String,
    #[serde(default)]
    pub name: String,
}

/// 设备定位（真实经纬度；只进档案，不投影到示意战术图）。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct SeatLocation {
    pub lat: f64,
    pub lon: f64,
    #[serde(default)]
    pub accuracy_m: Option<f64>,
    #[serde(default)]
    pub altitude: Option<f64>,
    #[serde(default)]
    pub bearing: Option<f64>,
    #[serde(default)]
    pub captured_at: Option<String>,
}

/// 战备物资项：`{type, value, unit}`；`unit` 使用 `zc_id_unit` 字典码（pcs / box / kg …）。
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct LoadoutItem {
    #[serde(rename = "type")]
    pub kind: String,
    #[serde(default)]
    pub value: f64,
    #[serde(default)]
    pub unit: String,
}

/// 席位战备完整态（服务端保存并回传的形状）：自身状态 + 武器弹药 + 给养 + 给养充足度 + 方向。
/// 明细恒为数组，从未提供过即 `[]`（随 presence 上报按字段合并，进程内保留）。
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct SeatReadiness {
    /// `combat-ready` / `degraded` / `injured`（客户端词表，服务端只做形状校验）。
    pub self_status: Option<String>,
    #[serde(default)]
    pub ammunition: Vec<LoadoutItem>,
    #[serde(default)]
    pub supplies: Vec<LoadoutItem>,
    /// 给养充足度 `sufficient` / `low` / `critical` / `empty`（客户端词表，服务端只做形状校验）。
    pub supply_status: Option<String>,
    /// 方向 `auto` / `north` / `east` / `south` / `west` / `static`（`auto` = 自动）。
    pub direction: Option<String>,
    /// 服务端写入的刷新时间（客户端值被忽略）。
    pub updated_at: Option<String>,
}

/// 席位战备上报补丁：缺省 / null = 未携带（保留上次值），携带空数组 = 清空。
/// 旧客户端键名 `supply` 兼容解析；回传键恒为 `supplyStatus`；`updatedAt` 由服务端刷新。
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct SeatReadinessPatch {
    #[serde(default)]
    pub self_status: Option<String>,
    #[serde(default)]
    pub ammunition: Option<Vec<LoadoutItem>>,
    #[serde(default)]
    pub supplies: Option<Vec<LoadoutItem>>,
    #[serde(default, alias = "supply")]
    pub supply_status: Option<String>,
    #[serde(default)]
    pub direction: Option<String>,
    #[serde(default)]
    pub updated_at: Option<String>,
}

pub const MAX_READINESS_ITEMS: usize = 24;
const MAX_READINESS_TEXT_CHARS: usize = 64;
const MAX_READINESS_VALUE: f64 = 1_000_000_000.0;

impl SeatReadinessPatch {
    /// 补丁合并进完整态：携带字段经形状收敛后覆盖，未携带字段保留上次值（无上次值取默认）。
    /// 三个状态字段只做形状校验，不校验词表成员资格；`updatedAt` 每次携带补丁都刷新为服务端时间。
    fn merge(&self, previous: Option<SeatReadiness>) -> SeatReadiness {
        let previous = previous.unwrap_or_default();
        let clean_text =
            |value: &str, max: usize| -> String { value.trim().chars().take(max).collect() };
        let clean_items = |items: &[LoadoutItem]| -> Vec<LoadoutItem> {
            items
                .iter()
                .filter_map(|item| {
                    let kind = clean_text(&item.kind, MAX_READINESS_TEXT_CHARS);
                    let unit = clean_text(&item.unit, 16);
                    if kind.is_empty() || unit.is_empty() {
                        return None;
                    }
                    if !item.value.is_finite() || item.value < 0.0 {
                        return None;
                    }
                    Some(LoadoutItem {
                        kind,
                        value: item.value.min(MAX_READINESS_VALUE),
                        unit,
                    })
                })
                .take(MAX_READINESS_ITEMS)
                .collect()
        };
        // 文本字段携带但去空白后为空 ⇒ 与「丢弃空值」同口径，视为未携带，不抹掉上次值。
        let carried_text = |raw: &Option<String>, max: usize| -> Option<String> {
            raw.as_ref()
                .map(|value| clean_text(value, max))
                .filter(|value| !value.is_empty())
        };
        SeatReadiness {
            self_status: carried_text(&self.self_status, 32).or(previous.self_status),
            ammunition: self
                .ammunition
                .as_ref()
                .map(|items| clean_items(items))
                .unwrap_or(previous.ammunition),
            supplies: self
                .supplies
                .as_ref()
                .map(|items| clean_items(items))
                .unwrap_or(previous.supplies),
            supply_status: carried_text(&self.supply_status, 32).or(previous.supply_status),
            direction: carried_text(&self.direction, 32).or(previous.direction),
            updated_at: Some(Utc::now().to_rfc3339()),
        }
    }
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SeatPresence {
    pub scenario_id: String,
    pub surface: String,
    pub online: bool,
    /// 服务端接收时间（`Utc::now()`）——在位 TTL 的唯一判据。
    pub last_seen: String,
    /// 客户端申报时间，仅审计/对照，MUST NOT 参与在线判定。
    pub client_reported_at: Option<String>,
    pub client_id: String,
    /// 登录用户 id（`auth_users.id`，字符串化）；旧客户端可为 null。
    pub user_id: Option<String>,
    pub display_name: Option<String>,
    pub subject: Option<SeatSubject>,
    pub position: Option<SeatPosition>,
    /// 客户端申报状态：`online` / `degraded` / `offline`；`seats()` 对 TTL 过期改为 `offline`。
    pub status: String,
    pub location: Option<SeatLocation>,
    /// 席位战备完整态（自身状态 / 弹药 / 给养 / 给养充足度 / 方向）；未上报为 null。
    pub readiness: Option<SeatReadiness>,
    /// 安装期客户端证书主体（CN / Subject DN）；未安装证书为 null。
    pub cert_subject: Option<String>,
    /// 客户端证书 SHA-256 指纹；只用于身份展示与审计。
    pub cert_fingerprint: Option<String>,
}

/// presence 上报载荷（MQTT presence 帧内层与 HTTP POST body 同形）。
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SeatReport {
    pub scenario_id: String,
    pub surface: String,
    #[serde(default)]
    pub client_id: String,
    #[serde(default)]
    pub user_id: Option<String>,
    #[serde(default)]
    pub display_name: Option<String>,
    #[serde(default)]
    pub subject: Option<SeatSubject>,
    #[serde(default)]
    pub position: Option<SeatPosition>,
    /// `online` / `degraded` / `offline`；缺省按 `online`。
    #[serde(default)]
    pub status: Option<String>,
    #[serde(default)]
    pub location: Option<SeatLocation>,
    /// 战备补丁（可选；缺省 / null = 未携带，按字段合并，心跳不抹掉他端编辑）。
    #[serde(default)]
    pub readiness: Option<SeatReadinessPatch>,
    #[serde(default)]
    pub cert_subject: Option<String>,
    #[serde(default)]
    pub cert_fingerprint: Option<String>,
    /// 客户端申报时间，仅审计（回显 `clientReportedAt`）；在位 TTL 用服务端 `Utc::now()`，
    /// MUST NOT 采信本字段（回拨时钟可绕过在线判定）。
    #[serde(default)]
    pub reported_at: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LinkEvent {
    pub event_id: String,
    pub event_type: String,
    pub scenario_id: String,
    pub surface: String,
    pub entity_id: Option<String>,
    pub occurred_at: String,
    pub actor_id: Option<String>,
    pub payload: serde_json::Value,
}

/// 事件类型词表（单源）：桥内不再手写事件名字面量。
pub mod event_type {
    /// 席位在位信号（HTTP 上报只广播；MQTT 初始在位入队）。
    pub const PRESENCE: &str = "presence";
    /// 在位心跳：只刷新名录，不入事件队列。
    pub const PRESENCE_HEARTBEAT: &str = "presence.heartbeat";
    /// 带内链路错误。
    pub const LINK_ERROR: &str = "link.error";
    /// 慢消费者溢出的对账帧事件名；也是流控保留字，入站帧不得使用。
    pub const STREAM_OVERFLOW: &str = "stream-overflow";
}

/// 事件来源面词表。
pub mod surface {
    /// 驾驶舱（桥自产事件的来源面）。
    pub const COCKPIT: &str = "cockpit";
}

/// 链路错误码词表：链路帧里的带内诊断码，不是 HTTP 响应的 `ServiceError` code。
pub mod error_code {
    /// 领域事件缺想定归属，无法路由到 MQTT。
    pub const ROUTING_MISSING_SCENARIO: &str = "ROUTING_MISSING_SCENARIO";
    /// 发布到 MQTT 失败。
    pub const MQTT_PUBLISH_FAILED: &str = "MQTT_PUBLISH_FAILED";
    /// 席位 intent 缺少 broker 透传的认证身份。
    pub const INTENT_UNAUTHENTICATED: &str = "INTENT_UNAUTHENTICATED";
    /// 席位 intent 的写径失败。
    pub const INTENT_WRITE_FAILED: &str = "INTENT_WRITE_FAILED";
    /// 入站帧携带流控保留字（`stream-overflow` / `reconcile`），未进事件流。
    pub const STREAM_RESERVED_FRAME: &str = "STREAM_RESERVED_FRAME";
}

/// 链路错误的来源面：错误帧沿用源事件的归属，驾驶舱可按想定 / 席位过滤。
#[derive(Debug, Clone, Default)]
pub struct ErrorOrigin {
    pub scenario_id: String,
    pub surface: String,
    pub entity_id: Option<String>,
    pub actor_id: Option<String>,
}

impl LinkEvent {
    /// 席位在位信号：`presence:{scenario}:{surface}:{micros}`，载荷是名录行全量。
    pub fn presence(row: &SeatPresence) -> Self {
        Self {
            event_id: format!(
                "presence:{}:{}:{}",
                row.scenario_id,
                row.surface,
                Utc::now().timestamp_micros()
            ),
            event_type: event_type::PRESENCE.to_string(),
            scenario_id: row.scenario_id.clone(),
            surface: row.surface.clone(),
            entity_id: None,
            occurred_at: row.last_seen.clone(),
            actor_id: row.user_id.clone(),
            payload: serde_json::to_value(row).unwrap_or_default(),
        }
    }

    /// 驾驶舱面的领域事件转发：`eventId` / `eventType` 沿用载荷，来源面固定为驾驶舱。
    pub fn domain(
        event_id: String,
        event_type: String,
        scenario_id: String,
        entity_id: String,
        occurred_at: String,
        actor_id: Option<String>,
        payload: serde_json::Value,
    ) -> Self {
        Self {
            event_id,
            event_type,
            scenario_id,
            surface: surface::COCKPIT.to_string(),
            entity_id: Some(entity_id),
            occurred_at,
            actor_id,
            payload,
        }
    }

    /// 显式对账信号：`reconcile:{scenario}:{micros}`，`eventType = stream-overflow`，
    /// 载荷 `{reconcile: true, reason}`。只作"请 HTTP 全量对账"的通知，MUST NOT 写入业务
    /// 事件队列，也 MUST NOT 作为状态真相。`scenario_id` 为空表示通配 SSE 信号（不伪造想定）。
    pub fn reconcile(scenario_id: &str, reason: &str) -> Self {
        let subject = if scenario_id.trim().is_empty() {
            "*"
        } else {
            scenario_id
        };
        Self {
            event_id: format!("reconcile:{subject}:{}", Utc::now().timestamp_micros()),
            event_type: event_type::STREAM_OVERFLOW.to_string(),
            scenario_id: scenario_id.to_string(),
            surface: surface::COCKPIT.to_string(),
            entity_id: None,
            occurred_at: Utc::now().to_rfc3339(),
            actor_id: None,
            payload: serde_json::json!({ "reconcile": true, "reason": reason }),
        }
    }

    /// 链路错误：`link-error:{scope}:{subject}:{micros}`，载荷同时带可读文案与错误码。
    pub fn error(
        scope: &str,
        subject: &str,
        code: &'static str,
        message: &str,
        origin: ErrorOrigin,
    ) -> Self {
        Self {
            event_id: format!(
                "link-error:{scope}:{subject}:{}",
                Utc::now().timestamp_micros()
            ),
            event_type: event_type::LINK_ERROR.to_string(),
            scenario_id: origin.scenario_id,
            surface: origin.surface,
            entity_id: origin.entity_id,
            occurred_at: Utc::now().to_rfc3339(),
            actor_id: origin.actor_id,
            payload: serde_json::json!({ "error": message, "code": code }),
        }
    }
}

/// 席位列表 wire DTO（OpenAPI 契约名；handler 返回 `{ items: [...] }`）。
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SeatPresenceList {
    pub items: Vec<SeatPresence>,
}

/// 战术事件列表 wire DTO（OpenAPI 契约名）。
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LinkEventList {
    pub items: Vec<LinkEvent>,
}

/// SSE 帧的契约投影（仅供 OpenAPI 生成；实际响应为 `text/event-stream`）。
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SseStream {
    pub event_type: String,
    pub data: serde_json::Value,
}

pub struct LinkState {
    status: RwLock<LinkStatus>,
    seats: RwLock<HashMap<String, SeatPresence>>,
    events: RwLock<VecDeque<LinkEvent>>,
    /// 桥已知想定（由在位席位与已入队事件派生；去重、最近使用有界）。
    known_scenarios: RwLock<VecDeque<String>>,
    /// 发布失败窗口的待补发标记：重连成功后补发对账信号并清除。
    reconcile_pending: AtomicBool,
    updates: broadcast::Sender<LinkEvent>,
}

impl LinkState {
    pub(crate) fn new() -> Self {
        let (updates, _) = broadcast::channel(UPDATE_CAP);
        Self {
            status: RwLock::new(LinkStatus::default()),
            seats: RwLock::new(HashMap::new()),
            events: RwLock::new(VecDeque::new()),
            known_scenarios: RwLock::new(VecDeque::new()),
            reconcile_pending: AtomicBool::new(false),
            updates,
        }
    }

    /// 记录一个已知想定（去重、有界，按最近使用排序；空白 id 忽略）。
    pub async fn note_scenario(&self, scenario_id: &str) {
        let id = scenario_id.trim();
        if id.is_empty() {
            return;
        }
        let mut known = self.known_scenarios.write().await;
        if let Some(index) = known.iter().position(|row| row == id) {
            if let Some(row) = known.remove(index) {
                known.push_back(row);
            }
        } else {
            known.push_back(id.to_string());
            while known.len() > KNOWN_SCENARIO_CAP {
                known.pop_front();
            }
        }
    }

    /// 桥已知想定快照（用于对账信号路由；有界、去重）。
    pub async fn known_scenarios(&self) -> Vec<String> {
        self.known_scenarios.read().await.iter().cloned().collect()
    }

    /// 标记存在需在 MQTT 重连后补发对账信号的窗口（发布失败/未连接）。
    pub fn mark_reconcile_pending(&self) {
        self.reconcile_pending.store(true, Ordering::SeqCst);
    }

    /// 是否有待补发的对账信号（不清除）。
    pub fn reconcile_pending(&self) -> bool {
        self.reconcile_pending.load(Ordering::SeqCst)
    }

    /// 取出并清除待补发标记；返回此前是否置位。
    pub fn take_reconcile_pending(&self) -> bool {
        self.reconcile_pending.swap(false, Ordering::SeqCst)
    }

    pub async fn status(&self) -> LinkStatus {
        self.status.read().await.clone()
    }

    pub async fn seats(&self, scenario_id: Option<&str>) -> Vec<SeatPresence> {
        let seats = self.seats.read().await;
        let now = Utc::now();
        let mut rows: Vec<SeatPresence> = seats
            .values()
            .filter(|seat| scenario_id.is_none_or(|id| id == seat.scenario_id))
            .map(|seat| {
                let mut row = seat.clone();
                row.online = row.status != "offline" && is_seat_online(&row.last_seen, now);
                if !row.online {
                    row.status = "offline".to_string();
                }
                row
            })
            .collect();
        rows.sort_by(|left, right| {
            (&left.scenario_id, &left.surface).cmp(&(&right.scenario_id, &right.surface))
        });
        rows
    }

    pub async fn events(&self, scenario_id: Option<&str>, since: Option<&str>) -> Vec<LinkEvent> {
        let events = self.events.read().await;
        events
            .iter()
            .filter(|event| scenario_id.is_none_or(|id| id == event.scenario_id))
            .filter(|event| since.is_none_or(|at| event.occurred_at.as_str() > at))
            .cloned()
            .collect()
    }

    /// 游标回放：返回队列里 `after` 之后（按想定过滤）的事件。游标不在队列——被容量上限挤出，
    /// 或从未入队（HTTP 在位与心跳只广播不入队）——时返回 `None`，由调用方发对账帧。
    pub async fn events_after(
        &self,
        scenario_id: Option<&str>,
        after: &str,
    ) -> Option<Vec<LinkEvent>> {
        let events = self.events.read().await;
        let index = events.iter().position(|event| event.event_id == after)?;
        Some(
            events
                .iter()
                .skip(index + 1)
                .filter(|event| scenario_id.is_none_or(|id| id == event.scenario_id))
                .cloned()
                .collect(),
        )
    }

    pub fn subscribe(&self) -> broadcast::Receiver<LinkEvent> {
        self.updates.subscribe()
    }

    pub async fn set_metadata(&self, broker: &str, tls: bool, client_id: &str, topic_prefix: &str) {
        let mut status = self.status.write().await;
        status.broker = Some(broker.to_string());
        status.tls = tls;
        status.client_id = client_id.to_string();
        status.topic_prefix = topic_prefix.to_string();
    }

    pub async fn set_cert_info(&self, not_after: String, expires_soon: bool) {
        let mut status = self.status.write().await;
        status.cert_not_after = Some(not_after);
        status.cert_expires_soon = expires_soon;
    }

    pub async fn mark_not_configured(&self, reason: &str) {
        let mut status = self.status.write().await;
        status.state = "not_configured".to_string();
        status.last_error = Some(reason.to_string());
    }

    pub async fn mark_connecting(&self) {
        let mut status = self.status.write().await;
        status.state = "connecting".to_string();
        status.connected_at = None;
        status.subscriptions.clear();
    }

    pub async fn mark_connected(&self, subscriptions: Vec<String>) {
        let mut status = self.status.write().await;
        status.state = "connected".to_string();
        status.connected_at = Some(Utc::now().to_rfc3339());
        status.last_error = None;
        status.subscriptions = subscriptions;
    }

    pub async fn mark_error(&self, error: &str) {
        let mut status = self.status.write().await;
        status.state = "reconnecting".to_string();
        status.last_error = Some(error.to_string());
        status.subscriptions.clear();
    }

    /// TLS/认证失败：fail-closed，不进入重连风暴。
    pub async fn mark_denied(&self, error: &str) {
        let mut status = self.status.write().await;
        status.state = "denied".to_string();
        status.last_error = Some(error.to_string());
        status.subscriptions.clear();
    }

    /// 幂等合并一次 presence 上报；`(scenarioId, surface)` 为唯一键。
    pub async fn upsert_seat(&self, report: &SeatReport) -> SeatPresence {
        // 在位判据 MUST 用服务端时钟：客户端 `reportedAt` 可伪造（回拨时钟可绕过 TTL），
        // 只落 `clientReportedAt` 供审计/对照，MUST NOT 进入 `last_seen`。
        let seen = Utc::now().to_rfc3339();
        let client_reported_at = report
            .reported_at
            .clone()
            .filter(|raw| DateTime::parse_from_rfc3339(raw).is_ok());
        let client_id = if report.client_id.trim().is_empty() {
            report.surface.clone()
        } else {
            report.client_id.clone()
        };
        let status = report
            .status
            .clone()
            .filter(|value| !value.trim().is_empty())
            .unwrap_or_else(|| "online".to_string());
        let key = format!("{}/{}", report.scenario_id, report.surface);
        let mut seats = self.seats.write().await;
        let previous_readiness = seats.get(&key).and_then(|seat| seat.readiness.clone());
        let readiness = match report.readiness.as_ref() {
            // 携带补丁 ⇒ 逐字段覆盖（经形状校验），未携带字段保留上次值，updatedAt 刷新。
            Some(patch) => Some(patch.merge(previous_readiness)),
            // 未携带 ⇒ 保留上一次战备（心跳不抹掉他端编辑的明细）。
            None => previous_readiness,
        };
        let row = SeatPresence {
            scenario_id: report.scenario_id.clone(),
            surface: report.surface.clone(),
            online: true,
            last_seen: seen,
            client_reported_at,
            client_id,
            user_id: report.user_id.clone(),
            display_name: report.display_name.clone(),
            subject: report.subject.clone(),
            position: report.position.clone(),
            status,
            location: report.location.clone(),
            readiness,
            cert_subject: report.cert_subject.clone(),
            cert_fingerprint: report.cert_fingerprint.clone(),
        };
        seats.insert(key, row.clone());
        drop(seats);
        self.note_scenario(&row.scenario_id).await;
        row
    }

    pub async fn push_event(&self, event: LinkEvent) -> bool {
        self.note_scenario(&event.scenario_id).await;
        {
            let mut events = self.events.write().await;
            if events.iter().any(|row| row.event_id == event.event_id) {
                return false;
            }
            events.push_back(event.clone());
            while events.len() > EVENT_CAP {
                events.pop_front();
            }
        }
        let _ = self.updates.send(event);
        true
    }

    /// 只广播给 SSE 订阅者，不写事件队列。
    /// presence 心跳是名录刷新信号，不是战术事件——不能挤占 `EVENT_CAP` 里的任务/目标事件。
    pub fn broadcast_event(&self, event: LinkEvent) {
        let _ = self.updates.send(event);
    }
}

fn is_seat_online(last_seen: &str, now: DateTime<Utc>) -> bool {
    DateTime::parse_from_rfc3339(last_seen)
        .map(|seen| {
            let age = now.signed_duration_since(seen.with_timezone(&Utc));
            age >= Duration::zero() && age <= Duration::seconds(SEAT_ONLINE_TTL_SECS)
        })
        .unwrap_or(false)
}

static GLOBAL: LazyLock<Arc<LinkState>> = LazyLock::new(|| Arc::new(LinkState::new()));

pub fn global() -> Arc<LinkState> {
    GLOBAL.clone()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn event(id: &str) -> LinkEvent {
        LinkEvent {
            event_id: id.to_string(),
            event_type: "mission.issued".to_string(),
            scenario_id: "s1".to_string(),
            surface: "vehicle-commander".to_string(),
            entity_id: None,
            occurred_at: "2026-12-02T12:00:00Z".to_string(),
            actor_id: None,
            payload: serde_json::json!({}),
        }
    }

    #[tokio::test]
    async fn dedupes_events_by_id() {
        let state = LinkState::new();
        state.push_event(event("e1")).await;
        state.push_event(event("e1")).await;
        assert_eq!(state.events(None, None).await.len(), 1);
    }

    #[test]
    fn seat_online_uses_ttl() {
        let now = DateTime::parse_from_rfc3339("2026-12-03T08:00:00Z")
            .unwrap()
            .with_timezone(&Utc);
        assert!(is_seat_online("2026-12-03T07:58:00Z", now));
        assert!(!is_seat_online("2026-12-03T07:50:00Z", now));
        assert!(!is_seat_online("not-a-time", now));
    }

    #[tokio::test]
    async fn client_clock_cannot_expire_seat_presence() {
        let state = LinkState::new();
        state
            .upsert_seat(&SeatReport {
                scenario_id: "s1".to_string(),
                surface: "vehicle-commander".to_string(),
                client_id: "c1".to_string(),
                // 回拨/伪造的客户端时间：只进审计字段，MUST NOT 让席位掉线。
                reported_at: Some("2020-01-01T00:00:00Z".to_string()),
                ..Default::default()
            })
            .await;
        let seats = state.seats(Some("s1")).await;
        assert_eq!(seats.len(), 1);
        assert!(seats[0].online);
        assert_ne!(seats[0].last_seen, "2020-01-01T00:00:00Z");
        assert_eq!(
            seats[0].client_reported_at.as_deref(),
            Some("2020-01-01T00:00:00Z")
        );
    }

    #[tokio::test]
    async fn invalid_client_time_is_not_audited() {
        let state = LinkState::new();
        state
            .upsert_seat(&SeatReport {
                scenario_id: "s1".to_string(),
                surface: "soldier".to_string(),
                client_id: "c1".to_string(),
                reported_at: Some("not-a-time".to_string()),
                ..Default::default()
            })
            .await;
        let seats = state.seats(Some("s1")).await;
        assert!(seats[0].online);
        assert!(seats[0].client_reported_at.is_none());
        assert!(DateTime::parse_from_rfc3339(&seats[0].last_seen).is_ok());
    }

    #[tokio::test]
    async fn upserts_seat_presence_with_identity() {
        let state = LinkState::new();
        let now = Utc::now().to_rfc3339();
        state
            .upsert_seat(&SeatReport {
                scenario_id: "s1".to_string(),
                surface: "vehicle-commander".to_string(),
                client_id: "c1".to_string(),
                user_id: Some("42".to_string()),
                display_name: Some("车长 张三".to_string()),
                subject: Some(SeatSubject {
                    id: "7".to_string(),
                    code: "C4D-ORG".to_string(),
                    name: "一连".to_string(),
                    entity_table: "zc_id_team-military".to_string(),
                }),
                position: Some(SeatPosition {
                    id: "9".to_string(),
                    code: "POST-1".to_string(),
                    name: "车长".to_string(),
                }),
                status: Some("online".to_string()),
                location: Some(SeatLocation {
                    lat: 30.1,
                    lon: 120.2,
                    accuracy_m: Some(5.0),
                    altitude: None,
                    bearing: None,
                    captured_at: Some(now.clone()),
                }),
                readiness: None,
                cert_subject: Some("CN=seat-commander-abc".to_string()),
                cert_fingerprint: Some("AA:BB".to_string()),
                reported_at: Some(now.clone()),
            })
            .await;
        let seats = state.seats(Some("s1")).await;
        assert_eq!(seats.len(), 1);
        assert!(seats[0].online);
        assert_eq!(seats[0].client_reported_at.as_deref(), Some(now.as_str()));
        assert_eq!(seats[0].user_id.as_deref(), Some("42"));
        assert_eq!(seats[0].display_name.as_deref(), Some("车长 张三"));
        assert_eq!(
            seats[0].subject.as_ref().map(|s| s.code.as_str()),
            Some("C4D-ORG")
        );
        assert_eq!(seats[0].status, "online");
        assert_eq!(seats[0].location.as_ref().map(|l| l.lat), Some(30.1));
        assert_eq!(
            seats[0].cert_subject.as_deref(),
            Some("CN=seat-commander-abc")
        );
        assert_eq!(seats[0].cert_fingerprint.as_deref(), Some("AA:BB"));
    }

    #[tokio::test]
    async fn same_seat_surface_merges_latest_report() {
        let state = LinkState::new();
        let base = SeatReport {
            scenario_id: "s1".to_string(),
            surface: "soldier".to_string(),
            client_id: "c1".to_string(),
            user_id: Some("42".to_string()),
            ..Default::default()
        };
        state.upsert_seat(&base).await;
        state
            .upsert_seat(&SeatReport {
                user_id: Some("43".to_string()),
                status: Some("offline".to_string()),
                ..base
            })
            .await;
        let seats = state.seats(Some("s1")).await;
        assert_eq!(seats.len(), 1);
        assert_eq!(seats[0].user_id.as_deref(), Some("43"));
        assert_eq!(seats[0].status, "offline");
        assert!(!seats[0].online);
    }

    #[tokio::test]
    async fn readiness_updates_and_is_retained_between_reports() {
        let state = LinkState::new();
        let base = SeatReport {
            scenario_id: "s1".to_string(),
            surface: "vehicle-commander".to_string(),
            client_id: "c1".to_string(),
            ..Default::default()
        };
        state
            .upsert_seat(&SeatReport {
                readiness: Some(SeatReadinessPatch {
                    self_status: Some("  combat-ready  ".to_string()),
                    ammunition: Some(vec![
                        LoadoutItem {
                            kind: " 5.8mm ".to_string(),
                            value: 12.0,
                            unit: "box".to_string(),
                        },
                        LoadoutItem {
                            kind: " ".to_string(),
                            value: 1.0,
                            unit: "box".to_string(),
                        },
                        LoadoutItem {
                            kind: "bad".to_string(),
                            value: f64::NAN,
                            unit: "box".to_string(),
                        },
                    ]),
                    supplies: Some(vec![LoadoutItem {
                        kind: "饮用水".to_string(),
                        value: 45.0,
                        unit: "kg".to_string(),
                    }]),
                    supply_status: Some("sufficient".to_string()),
                    direction: Some("north".to_string()),
                    updated_at: Some("client-forged".to_string()),
                }),
                ..base.clone()
            })
            .await;
        let first = state.seats(Some("s1")).await.remove(0);
        let readiness = first.readiness.expect("readiness 已上报");
        assert_eq!(readiness.self_status.as_deref(), Some("combat-ready"));
        assert_eq!(readiness.ammunition.len(), 1);
        assert_eq!(readiness.ammunition[0].kind, "5.8mm");
        assert_eq!(readiness.supplies[0].value, 45.0);
        assert_eq!(readiness.supply_status.as_deref(), Some("sufficient"));
        assert_eq!(readiness.direction.as_deref(), Some("north"));
        assert_ne!(readiness.updated_at.as_deref(), Some("client-forged"));

        // 后续仅刷在线状态（不带 readiness）⇒ 保留上一次战备。
        state
            .upsert_seat(&SeatReport {
                status: Some("degraded".to_string()),
                ..base
            })
            .await;
        let second = state.seats(Some("s1")).await.remove(0);
        assert_eq!(second.status, "degraded");
        assert_eq!(
            second
                .readiness
                .as_ref()
                .and_then(|row| row.self_status.as_deref()),
            Some("combat-ready")
        );
        assert_eq!(
            second
                .readiness
                .as_ref()
                .and_then(|row| row.direction.as_deref()),
            Some("north")
        );
    }

    #[tokio::test]
    async fn readiness_patch_merges_fields_and_keeps_direction() {
        let state = LinkState::new();
        let base = SeatReport {
            scenario_id: "s1".to_string(),
            surface: "soldier".to_string(),
            client_id: "c1".to_string(),
            ..Default::default()
        };
        state
            .upsert_seat(&SeatReport {
                readiness: Some(SeatReadinessPatch {
                    self_status: Some("combat-ready".to_string()),
                    supply_status: Some("low".to_string()),
                    direction: Some("east".to_string()),
                    ..Default::default()
                }),
                ..base.clone()
            })
            .await;
        // 只改给养充足度的心跳不得抹掉方向与自身状态。
        state
            .upsert_seat(&SeatReport {
                readiness: Some(SeatReadinessPatch {
                    supply_status: Some("critical".to_string()),
                    ..Default::default()
                }),
                ..base.clone()
            })
            .await;
        let row = state.seats(Some("s1")).await.remove(0);
        let readiness = row.readiness.expect("readiness 已上报");
        assert_eq!(readiness.self_status.as_deref(), Some("combat-ready"));
        assert_eq!(readiness.supply_status.as_deref(), Some("critical"));
        assert_eq!(readiness.direction.as_deref(), Some("east"));
        assert!(readiness.ammunition.is_empty());

        // 旧客户端 `supply` 键兼容解析；显式空给养明细清空列表。
        let legacy: SeatReadinessPatch = serde_json::from_value(serde_json::json!({
            "selfStatus": "degraded",
            "supply": "sufficient",
            "supplies": []
        }))
        .expect("兼容 supply 键");
        let merged = legacy.merge(Some(readiness));
        assert_eq!(merged.self_status.as_deref(), Some("degraded"));
        assert_eq!(merged.supply_status.as_deref(), Some("sufficient"));
        assert_eq!(merged.direction.as_deref(), Some("east"));
        assert!(merged.supplies.is_empty());
    }

    #[tokio::test]
    async fn heartbeat_without_details_retains_items() {
        // 第一次上报带明细与方向；第二次心跳不带 readiness ⇒ 明细与方向保留（不抹掉他端编辑）。
        let state = LinkState::new();
        let base = SeatReport {
            scenario_id: "s1".to_string(),
            surface: "soldier".to_string(),
            client_id: "c1".to_string(),
            ..Default::default()
        };
        state
            .upsert_seat(&SeatReport {
                readiness: Some(SeatReadinessPatch {
                    ammunition: Some(vec![LoadoutItem {
                        kind: "5.8mm".to_string(),
                        value: 120.0,
                        unit: "pcs".to_string(),
                    }]),
                    supplies: Some(vec![LoadoutItem {
                        kind: "饮用水".to_string(),
                        value: 45.0,
                        unit: "kg".to_string(),
                    }]),
                    direction: Some("north".to_string()),
                    ..Default::default()
                }),
                ..base.clone()
            })
            .await;
        state.upsert_seat(&base).await;
        let seat = state.seats(Some("s1")).await.remove(0);
        let readiness = seat.readiness.expect("readiness 保留");
        assert_eq!(
            readiness.ammunition,
            vec![LoadoutItem {
                kind: "5.8mm".to_string(),
                value: 120.0,
                unit: "pcs".to_string()
            }]
        );
        assert_eq!(
            readiness.supplies,
            vec![LoadoutItem {
                kind: "饮用水".to_string(),
                value: 45.0,
                unit: "kg".to_string()
            }]
        );
        assert_eq!(readiness.direction.as_deref(), Some("north"));
    }

    #[tokio::test]
    async fn carried_empty_array_clears_details_but_keeps_uncarried() {
        // 携带空数组 = 清空；未携带的 ammunition 保留上次值。
        let state = LinkState::new();
        let base = SeatReport {
            scenario_id: "s1".to_string(),
            surface: "soldier".to_string(),
            client_id: "c1".to_string(),
            ..Default::default()
        };
        state
            .upsert_seat(&SeatReport {
                readiness: Some(SeatReadinessPatch {
                    ammunition: Some(vec![LoadoutItem {
                        kind: "5.8mm".to_string(),
                        value: 120.0,
                        unit: "pcs".to_string(),
                    }]),
                    supplies: Some(vec![LoadoutItem {
                        kind: "饮用水".to_string(),
                        value: 45.0,
                        unit: "kg".to_string(),
                    }]),
                    ..Default::default()
                }),
                ..base.clone()
            })
            .await;
        state
            .upsert_seat(&SeatReport {
                readiness: Some(SeatReadinessPatch {
                    supplies: Some(Vec::new()),
                    ..Default::default()
                }),
                ..base
            })
            .await;
        let readiness = state
            .seats(Some("s1"))
            .await
            .remove(0)
            .readiness
            .expect("readiness 保留");
        assert!(readiness.supplies.is_empty(), "携带空数组必须清空给养明细");
        assert_eq!(readiness.ammunition.len(), 1, "未携带的弹药明细必须保留");
    }

    #[test]
    fn supply_alias_parses_and_output_key_is_supply_status() {
        // 旧客户端键名 `supply` 兼容解析；回传键恒为 `supplyStatus`。
        let patch: SeatReadinessPatch =
            serde_json::from_value(serde_json::json!({ "supply": "low" })).expect("旧键名解析");
        assert_eq!(patch.supply_status.as_deref(), Some("low"));
        let wire = serde_json::to_value(patch.merge(None)).expect("完整态序列化");
        assert_eq!(wire["supplyStatus"], "low");
        assert!(
            wire.get("supply").is_none(),
            "回传不得再携带旧键名 supply：{wire}"
        );
    }

    #[test]
    fn client_updated_at_is_ignored_on_merge() {
        let patch: SeatReadinessPatch = serde_json::from_value(serde_json::json!({
            "selfStatus": "combat-ready",
            "updatedAt": "2000-01-01T00:00:00Z"
        }))
        .expect("补丁解析");
        let merged = patch.merge(None);
        assert_ne!(
            merged.updated_at.as_deref(),
            Some("2000-01-01T00:00:00Z"),
            "客户端 updatedAt 必须被忽略"
        );
        assert!(
            DateTime::parse_from_rfc3339(merged.updated_at.as_deref().expect("服务端刷新时间"))
                .is_ok(),
            "updatedAt 必须是服务端刷新的 RFC3339 时间"
        );
    }

    #[test]
    fn seat_presence_serialization_matches_contract_fixture() {
        // 契约夹具单源（contract-fixtures）：真实序列化输出逐键比对，钉住席位在位 wire 形状。
        const FIXTURE: &str = include_str!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../../../../Apps/alioth-v-command/contract-fixtures/seat-presence-with-readiness.json"
        ));
        let presence = SeatPresence {
            scenario_id: "9007199254741003".to_string(),
            surface: "soldier".to_string(),
            online: true,
            last_seen: "2026-12-20T08:00:00Z".to_string(),
            client_reported_at: Some("2026-12-20T07:59:58Z".to_string()),
            client_id: "seat-soldier-7f3a9c2d".to_string(),
            user_id: Some("9007199254741002".to_string()),
            display_name: Some("单兵甲".to_string()),
            subject: Some(SeatSubject {
                id: "9007199254741007".to_string(),
                code: "C4D-ORG-FIXTURE".to_string(),
                name: "一连".to_string(),
                entity_table: "zc_id_team-military".to_string(),
            }),
            position: Some(SeatPosition {
                id: "9007199254741008".to_string(),
                code: "C4D-POST-FIXTURE".to_string(),
                name: "单兵".to_string(),
            }),
            status: "online".to_string(),
            location: Some(SeatLocation {
                lat: 30.123456,
                lon: 120.654321,
                accuracy_m: Some(5.5),
                altitude: None,
                bearing: None,
                captured_at: Some("2026-12-20T07:59:58Z".to_string()),
            }),
            readiness: Some(SeatReadiness {
                self_status: Some("combat-ready".to_string()),
                ammunition: vec![LoadoutItem {
                    kind: "5.8mm".to_string(),
                    value: 120.0,
                    unit: "pcs".to_string(),
                }],
                supplies: vec![LoadoutItem {
                    kind: "饮用水".to_string(),
                    value: 45.0,
                    unit: "kg".to_string(),
                }],
                supply_status: Some("sufficient".to_string()),
                direction: Some("north".to_string()),
                updated_at: Some("2026-12-20T08:00:00Z".to_string()),
            }),
            cert_subject: Some("CN=seat-soldier-7f3a9c2d".to_string()),
            cert_fingerprint: Some(
                "AB:CD:EF:01:02:03:04:05:06:07:08:09:0A:0B:0C:0D:0E:0F:10:11:12:13:14:15:16:17:18:19:1A:1B:1C:1D:1E:1F"
                    .to_string(),
            ),
        };
        let wire = serde_json::to_value(&presence).expect("席位在位序列化");
        let fixture: serde_json::Value = serde_json::from_str(FIXTURE).expect("夹具 JSON");
        let keys = fixture.as_object().expect("夹具为对象");
        assert!(!keys.is_empty(), "夹具不得为空对象");
        for (key, expected) in keys {
            assert_eq!(
                wire.get(key),
                Some(expected),
                "键 {key} 与夹具不一致（类型敏感：\"1\" 与 1 不等）：wire = {}",
                wire.get(key).map(|v| v.to_string()).unwrap_or_default()
            );
        }
    }

    #[tokio::test]
    async fn events_after_replays_only_events_after_the_cursor() {
        let state = LinkState::new();
        for id in ["e5", "e6", "e7"] {
            state.push_event(event(id)).await;
        }
        let replay = state.events_after(None, "e5").await.expect("游标在队列中");
        assert_eq!(
            replay
                .iter()
                .map(|row| row.event_id.as_str())
                .collect::<Vec<_>>(),
            ["e6", "e7"]
        );
    }

    #[tokio::test]
    async fn events_after_is_none_when_the_cursor_left_the_queue() {
        let state = LinkState::new();
        state.push_event(event("e6")).await;
        // 游标从未入队（例如只广播不入队的 HTTP 在位帧）。
        assert!(state
            .events_after(None, "presence:s1:soldier:1")
            .await
            .is_none());
        // 队列为空时同样没有可回放的位置。
        assert!(LinkState::new().events_after(None, "e0").await.is_none());
    }

    #[tokio::test]
    async fn events_after_honours_the_scenario_filter() {
        let state = LinkState::new();
        state.push_event(event("e6")).await;
        let mut other = event("e7");
        other.scenario_id = "s2".to_string();
        state.push_event(other).await;
        let replay = state
            .events_after(Some("s2"), "e6")
            .await
            .expect("游标在队列中");
        assert_eq!(replay.len(), 1);
        assert_eq!(replay[0].event_id, "e7");
    }

    #[tokio::test]
    async fn presence_event_carries_the_roster_row() {
        let state = LinkState::new();
        let row = state
            .upsert_seat(&SeatReport {
                scenario_id: "s1".to_string(),
                surface: "soldier".to_string(),
                client_id: "c1".to_string(),
                user_id: Some("42".to_string()),
                ..Default::default()
            })
            .await;
        let frame = LinkEvent::presence(&row);
        assert!(
            frame.event_id.starts_with("presence:s1:soldier:"),
            "{}",
            frame.event_id
        );
        assert_eq!(frame.event_type, event_type::PRESENCE);
        assert_eq!(frame.scenario_id, "s1");
        assert_eq!(frame.surface, "soldier");
        assert_eq!(frame.actor_id.as_deref(), Some("42"));
        assert_eq!(frame.occurred_at, row.last_seen);
        assert_eq!(frame.payload["clientId"], "c1");
    }

    #[test]
    fn error_event_has_one_id_rule_and_carries_the_code() {
        let frame = LinkEvent::error(
            "routing",
            "42",
            error_code::ROUTING_MISSING_SCENARIO,
            "事件缺少想定归属，未转发 MQTT",
            ErrorOrigin {
                surface: surface::COCKPIT.to_string(),
                entity_id: Some("42".to_string()),
                ..Default::default()
            },
        );
        assert!(frame.event_id.starts_with("link-error:routing:42:"));
        assert_eq!(frame.event_type, event_type::LINK_ERROR);
        assert_eq!(frame.scenario_id, "");
        assert_eq!(frame.surface, "cockpit");
        assert_eq!(frame.entity_id.as_deref(), Some("42"));
        assert_eq!(frame.payload["error"], "事件缺少想定归属，未转发 MQTT");
        assert_eq!(frame.payload["code"], "ROUTING_MISSING_SCENARIO");
    }

    #[test]
    fn error_event_inherits_the_seat_of_the_source_frame() {
        let frame = LinkEvent::error(
            "intent",
            "src-1",
            error_code::INTENT_WRITE_FAILED,
            "写径失败",
            ErrorOrigin {
                scenario_id: "s1".to_string(),
                surface: "soldier".to_string(),
                entity_id: Some("9".to_string()),
                actor_id: Some("seat-soldier".to_string()),
            },
        );
        assert!(frame.event_id.starts_with("link-error:intent:src-1:"));
        assert_eq!(frame.surface, "soldier");
        assert_eq!(frame.scenario_id, "s1");
        assert_eq!(frame.actor_id.as_deref(), Some("seat-soldier"));
        assert_eq!(frame.payload["code"], "INTENT_WRITE_FAILED");
    }

    #[test]
    fn reconcile_signal_carries_overflow_type_and_reconcile_flag() {
        let frame = LinkEvent::reconcile("s1", "domain-event-lagged");
        assert!(
            frame.event_id.starts_with("reconcile:s1:"),
            "{}",
            frame.event_id
        );
        assert_eq!(frame.event_type, event_type::STREAM_OVERFLOW);
        assert_eq!(frame.scenario_id, "s1");
        assert_eq!(frame.surface, surface::COCKPIT);
        assert_eq!(frame.payload["reconcile"], true);
        assert_eq!(frame.payload["reason"], "domain-event-lagged");

        let wildcard = LinkEvent::reconcile("", "domain-event-lagged");
        assert!(
            wildcard.event_id.starts_with("reconcile:*:"),
            "{}",
            wildcard.event_id
        );
        assert_eq!(wildcard.scenario_id, "");
        assert_eq!(wildcard.event_type, event_type::STREAM_OVERFLOW);
    }

    #[tokio::test]
    async fn known_scenarios_are_collected_bounded_and_deduplicated() {
        let state = LinkState::new();
        for index in 0..(KNOWN_SCENARIO_CAP + 5) {
            state.push_event(event(&format!("e{index}"))).await;
            let mut scoped = event(&format!("scoped{index}"));
            scoped.scenario_id = format!("s{index}");
            state.push_event(scoped).await;
        }
        let known = state.known_scenarios().await;
        assert_eq!(known.len(), KNOWN_SCENARIO_CAP, "已知想定必须有界");
        assert_eq!(known.last().map(String::as_str), Some("s36"));
        // 去重并刷新到最近端。
        state.note_scenario("s36").await;
        assert_eq!(state.known_scenarios().await.len(), KNOWN_SCENARIO_CAP);
        state
            .upsert_seat(&SeatReport {
                scenario_id: "seat-scenario".to_string(),
                surface: "soldier".to_string(),
                ..Default::default()
            })
            .await;
        let known = state.known_scenarios().await;
        assert_eq!(known.last().map(String::as_str), Some("seat-scenario"));
        assert_eq!(known.len(), KNOWN_SCENARIO_CAP);
    }

    #[tokio::test]
    async fn reconcile_pending_flag_round_trips() {
        let state = LinkState::new();
        assert!(!state.reconcile_pending());
        state.mark_reconcile_pending();
        assert!(state.reconcile_pending());
        assert!(state.take_reconcile_pending());
        assert!(!state.reconcile_pending());
        assert!(!state.take_reconcile_pending());
    }

    #[test]
    fn domain_event_keeps_the_source_event_id() {
        let frame = LinkEvent::domain(
            "e42".to_string(),
            "Alioth.scenario-operations.mission.created".to_string(),
            "s1".to_string(),
            "42".to_string(),
            "2026-12-02T12:00:00Z".to_string(),
            Some("7".to_string()),
            serde_json::json!({ "eventId": "e42" }),
        );
        assert_eq!(frame.event_id, "e42");
        assert_eq!(frame.surface, surface::COCKPIT);
        assert_eq!(frame.entity_id.as_deref(), Some("42"));
    }
}
