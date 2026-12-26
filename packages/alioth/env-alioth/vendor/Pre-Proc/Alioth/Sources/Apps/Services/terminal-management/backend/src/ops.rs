//! R-Chess health/topology proxy.
//!
//! `/health`、`/ready` are open probes; `/raft`、`/metrics` are admin endpoints and
//! require `RARENA_HEALTH_TOKEN` (fail-closed 503 without it). The token stays on
//! the service side and is never returned to the browser.

use std::sync::LazyLock;
use std::time::Duration;

use alioth_service_v_command_link::state::SeatPresence;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct HealthResponse {
    pub link: Value,
    pub rchess: Value,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TopologyResponse {
    pub link: Value,
    pub nodes: Vec<Value>,
    pub rchess: Value,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ClusterMember {
    #[serde(with = "common::serde_zuid")]
    pub node_id: i64,
    pub leader: bool,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ClusterResponse {
    pub available: bool,
    pub base_url: String,
    #[serde(with = "common::serde_zuid::opt", default)]
    pub node_id: Option<i64>,
    pub state: Option<String>,
    pub term: Option<u64>,
    pub leader: Option<u64>,
    pub commit_index: Option<u64>,
    pub accept_index: Option<u64>,
    pub last_log_index: Option<u64>,
    pub log_size: Option<u64>,
    pub snapshot_index: Option<u64>,
    pub snapshot_term: Option<u64>,
    pub members: Vec<ClusterMember>,
    pub status: Option<u16>,
    pub reason: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MemberOpRequest {
    pub action: String,
    #[serde(with = "common::serde_zuid")]
    pub node_id: i64,
    pub addr: Option<String>,
    pub port: Option<u16>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MemberOpResponse {
    pub ok: bool,
    pub status: u16,
    pub body: String,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LinksResponse {
    pub link: Value,
    pub nodes: Vec<Value>,
}

fn health_base() -> String {
    std::env::var("RARENA_HEALTH_URL")
        .ok()
        .map(|value| value.trim().trim_end_matches('/').to_string())
        .filter(|value| !value.is_empty())
        .unwrap_or_else(|| "http://127.0.0.1:19080".to_string())
}

fn normalize_token(raw: Option<String>) -> Option<String> {
    raw.map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty())
}

/// Dev hands the broker its token through `.runtime/rchess-health.token` (single source =
/// `Pre-Proc/<ns>/scripts/dev-rchess.sh`); env still wins for production/explicit setups.
fn health_token_file() -> Option<std::path::PathBuf> {
    if let Some(path) = normalize_token(std::env::var("RARENA_HEALTH_TOKEN_FILE").ok()) {
        return Some(std::path::PathBuf::from(path));
    }
    normalize_token(std::env::var("DEPLOY_PATH").ok())
        .map(|dir| std::path::Path::new(&dir).join(".runtime/rchess-health.token"))
}

fn health_token() -> Option<String> {
    if let Some(token) = normalize_token(std::env::var("RARENA_HEALTH_TOKEN").ok()) {
        return Some(token);
    }
    let path = health_token_file()?;
    normalize_token(std::fs::read_to_string(path).ok())
}

static CLIENT: LazyLock<reqwest::Client> = LazyLock::new(|| {
    reqwest::Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(3))
        .build()
        .unwrap_or_else(|_| reqwest::Client::new())
});

fn client() -> &'static reqwest::Client {
    &CLIENT
}

async fn probe(url: &str, token: Option<&str>) -> Value {
    let mut request = client().get(url);
    if let Some(token) = token {
        request = request.bearer_auth(token);
    }
    match request.send().await {
        Ok(response) => {
            let status = response.status().as_u16();
            let ok = response.status().is_success();
            let body = response.text().await.unwrap_or_default();
            json!({ "ok": ok, "status": status, "body": body })
        }
        Err(error) => json!({ "ok": false, "status": 0, "error": error.to_string() }),
    }
}

async fn link_status() -> Value {
    json!(
        alioth_service_v_command_link::state::global()
            .status()
            .await
    )
}

async fn live_nodes() -> Vec<Value> {
    let seats = alioth_service_v_command_link::state::global()
        .seats(None)
        .await;
    // LinkState 以 `scenario/surface` 为键：同一台终端在别的想定里会留下陈旧行。
    // 拓扑按物理终端（client_id）唯一——优先在线，其次 lastSeen 更新；否则页脚节点数
    // 会与图上的节点数不一致（实测 2026-12-08：3 行 / 2 台）。
    dedupe_seats(seats)
        .into_iter()
        .map(|seat| {
            json!({
                "clientId": seat.client_id,
                "surface": seat.surface,
                "scenarioId": seat.scenario_id,
                "online": seat.online,
                "status": seat.status,
                "lastSeen": seat.last_seen,
                "certSubject": seat.cert_subject,
                "certFingerprint": seat.cert_fingerprint,
            })
        })
        .collect()
}

/// 同一 `client_id` 只保留一行：在线优先，其次 `last_seen` 较新。
fn dedupe_seats(seats: Vec<SeatPresence>) -> Vec<SeatPresence> {
    let mut rows: Vec<SeatPresence> = Vec::with_capacity(seats.len());
    let mut index: std::collections::HashMap<String, usize> = std::collections::HashMap::new();
    for seat in seats {
        match index.get(&seat.client_id) {
            Some(&at) => {
                if seat_is_newer(&seat, &rows[at]) {
                    rows[at] = seat;
                }
            }
            None => {
                index.insert(seat.client_id.clone(), rows.len());
                rows.push(seat);
            }
        }
    }
    rows
}

fn seat_is_newer(candidate: &SeatPresence, current: &SeatPresence) -> bool {
    if candidate.online != current.online {
        return candidate.online;
    }
    match (
        chrono::DateTime::parse_from_rfc3339(&candidate.last_seen),
        chrono::DateTime::parse_from_rfc3339(&current.last_seen),
    ) {
        (Ok(candidate_at), Ok(current_at)) => candidate_at > current_at,
        _ => false,
    }
}

/// `GET /service/terminal-management/health`
pub async fn health() -> HealthResponse {
    let base = health_base();
    let token = health_token();
    HealthResponse {
        link: link_status().await,
        rchess: json!({
            "baseUrl": base,
            "health": probe(&format!("{base}/health"), None).await,
            "ready": probe(&format!("{base}/ready"), None).await,
            "adminTokenConfigured": token.is_some(),
        }),
    }
}

/// `GET /service/terminal-management/topology`
pub async fn topology() -> TopologyResponse {
    let base = health_base();
    let token = health_token();
    let nodes = live_nodes().await;
    let raft = match token.as_deref() {
        Some(token) => probe(&format!("{base}/raft"), Some(token)).await,
        None => json!({
            "ok": false,
            "available": false,
            "reason": "RARENA_HEALTH_TOKEN 未配置；/raft 是 fail-closed 503",
        }),
    };
    let metrics = match token.as_deref() {
        Some(token) => probe(&format!("{base}/metrics"), Some(token)).await,
        None => json!({
            "ok": false,
            "available": false,
            "reason": "RARENA_HEALTH_TOKEN 未配置；/metrics 是 fail-closed 503",
        }),
    };
    TopologyResponse {
        link: link_status().await,
        nodes,
        rchess: json!({
            "baseUrl": base,
            "health": probe(&format!("{base}/health"), None).await,
            "ready": probe(&format!("{base}/ready"), None).await,
            "adminAvailable": token.is_some(),
            "raft": raft,
            "metrics": metrics,
        }),
    }
}

/// `GET /service/terminal-management/cluster`
pub async fn cluster() -> ClusterResponse {
    let base = health_base();
    let mut response = ClusterResponse {
        available: false,
        base_url: base.clone(),
        node_id: None,
        state: None,
        term: None,
        leader: None,
        commit_index: None,
        accept_index: None,
        last_log_index: None,
        log_size: None,
        snapshot_index: None,
        snapshot_term: None,
        members: Vec::new(),
        status: None,
        reason: None,
    };
    let Some(token) = health_token() else {
        response.reason = Some("RARENA_HEALTH_TOKEN 未配置；/raft 是 fail-closed 503".to_string());
        return response;
    };
    let probe = probe(&format!("{base}/raft"), Some(&token)).await;
    response.status = probe
        .get("status")
        .and_then(Value::as_u64)
        .map(|status| status as u16);
    if probe.get("ok").and_then(Value::as_bool) != Some(true) {
        response.reason = Some(
            probe
                .get("error")
                .and_then(Value::as_str)
                .or_else(|| probe.get("body").and_then(Value::as_str))
                .unwrap_or("raft 不可用")
                .to_string(),
        );
        return response;
    }
    let body = probe
        .get("body")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let raft: Value = serde_json::from_str(body).unwrap_or(Value::Null);
    response.node_id = raft.get("node_id").and_then(Value::as_i64);
    response.state = raft
        .get("state")
        .and_then(Value::as_str)
        .map(str::to_string);
    response.term = raft.get("term").and_then(Value::as_u64);
    response.leader = raft.get("leader").and_then(Value::as_u64);
    response.commit_index = raft.get("commit_index").and_then(Value::as_u64);
    response.accept_index = raft.get("accept_index").and_then(Value::as_u64);
    response.last_log_index = raft.get("last_log_index").and_then(Value::as_u64);
    response.log_size = raft.get("log_size").and_then(Value::as_u64);
    response.snapshot_index = raft.get("snapshot_index").and_then(Value::as_u64);
    response.snapshot_term = raft.get("snapshot_term").and_then(Value::as_u64);
    let leader = response.leader;
    response.members = raft
        .get("members")
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(Value::as_i64)
                .map(|node_id| ClusterMember {
                    node_id,
                    leader: leader.and_then(|v| i64::try_from(v).ok()) == Some(node_id),
                })
                .collect()
        })
        .unwrap_or_default();
    response.available = raft
        .get("configured")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    if !response.available {
        response.reason = Some("raft not configured".to_string());
    }
    response
}

/// `POST /service/terminal-management/cluster/members`
pub async fn member_op(request: &MemberOpRequest) -> MemberOpResponse {
    if request.action != "add" && request.action != "remove" {
        return MemberOpResponse {
            ok: false,
            status: 400,
            body: "action 必须是 add 或 remove".to_string(),
        };
    }
    if request.action == "add"
        && (request.addr.as_deref().unwrap_or("").trim().is_empty() || request.port.is_none())
    {
        return MemberOpResponse {
            ok: false,
            status: 400,
            body: "add 需要 addr 与 port".to_string(),
        };
    }
    let Some(token) = health_token() else {
        return MemberOpResponse {
            ok: false,
            status: 503,
            body: "RARENA_HEALTH_TOKEN 未配置；成员变更不可用".to_string(),
        };
    };
    let Ok(node_id) = u64::try_from(request.node_id) else {
        return MemberOpResponse {
            ok: false,
            status: 400,
            body: "node_id 必须为非负整数".to_string(),
        };
    };
    let payload = json!({
        "action": request.action,
        "node_id": Value::from(node_id),
        "addr": request.addr,
        "port": request.port,
    });
    let url = format!("{}/raft/members", health_base());
    match client()
        .post(url)
        .bearer_auth(&token)
        .json(&payload)
        .send()
        .await
    {
        Ok(response) => {
            let status = response.status().as_u16();
            let body = response.text().await.unwrap_or_default();
            MemberOpResponse {
                ok: (200..300).contains(&status),
                status,
                body,
            }
        }
        Err(error) => MemberOpResponse {
            ok: false,
            status: 502,
            body: error.to_string(),
        },
    }
}

/// `GET /service/terminal-management/links`
pub async fn links() -> LinksResponse {
    let link = link_status().await;
    let nodes = live_nodes().await;
    LinksResponse { link, nodes }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn seat(client_id: &str, online: bool, last_seen: &str) -> SeatPresence {
        SeatPresence {
            scenario_id: "s1".to_string(),
            surface: "soldier".to_string(),
            online,
            last_seen: last_seen.to_string(),
            client_reported_at: None,
            client_id: client_id.to_string(),
            user_id: None,
            display_name: None,
            subject: None,
            position: None,
            status: if online { "online" } else { "offline" }.to_string(),
            location: None,
            readiness: None,
            cert_subject: None,
            cert_fingerprint: None,
        }
    }

    #[test]
    fn dedupe_seats_prefers_online_then_latest() {
        let rows = dedupe_seats(vec![
            seat("a", false, "2026-12-08T07:00:00Z"),
            seat("a", true, "2026-12-08T08:00:00Z"),
            seat("b", true, "2026-12-08T07:30:00Z"),
            seat("b", true, "2026-12-08T08:30:00Z"),
        ]);
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].client_id, "a");
        assert!(rows[0].online);
        assert_eq!(rows[0].last_seen, "2026-12-08T08:00:00Z");
        assert_eq!(rows[1].client_id, "b");
        assert_eq!(rows[1].last_seen, "2026-12-08T08:30:00Z");
    }

    use tokio::sync::Mutex;

    /// 环境变量是进程级的：集群代理用例互相串行，避免并行测试互踩。
    /// 用 tokio 的 Mutex：守卫要跨 `.await` 持有，std 的守卫会触发
    /// `clippy::await_holding_lock`。
    static ENV_LOCK: Mutex<()> = Mutex::const_new(());

    async fn isolate_env(url: &str, token: Option<&str>) -> tokio::sync::MutexGuard<'static, ()> {
        let guard = ENV_LOCK.lock().await;
        std::env::set_var("RARENA_HEALTH_URL", url);
        match token {
            Some(value) => std::env::set_var("RARENA_HEALTH_TOKEN", value),
            None => std::env::remove_var("RARENA_HEALTH_TOKEN"),
        }
        std::env::set_var(
            "RARENA_HEALTH_TOKEN_FILE",
            std::env::temp_dir().join("rchess-health-token-absent-lib"),
        );
        guard
    }

    #[tokio::test]
    async fn cluster_degrades_without_token() {
        let _guard = isolate_env("http://127.0.0.1:1", None).await;
        let cluster = cluster().await;
        assert!(!cluster.available);
        assert!(cluster.members.is_empty());
        assert!(cluster
            .reason
            .as_deref()
            .unwrap_or_default()
            .contains("RARENA_HEALTH_TOKEN"));
    }

    #[tokio::test]
    async fn member_op_validates_and_degrades_without_token() {
        let _guard = isolate_env("http://127.0.0.1:1", None).await;
        let bad_action = member_op(&MemberOpRequest {
            action: "promote".to_string(),
            node_id: 1,
            addr: None,
            port: None,
        })
        .await;
        assert_eq!(bad_action.status, 400);

        let missing_addr = member_op(&MemberOpRequest {
            action: "add".to_string(),
            node_id: 2,
            addr: None,
            port: Some(18082),
        })
        .await;
        assert_eq!(missing_addr.status, 400);

        let no_token = member_op(&MemberOpRequest {
            action: "remove".to_string(),
            node_id: 2,
            addr: None,
            port: None,
        })
        .await;
        assert_eq!(no_token.status, 503);
    }

    #[tokio::test]
    async fn member_op_passes_through_broker_conflict() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind fake broker");
        let addr = listener.local_addr().expect("addr");
        let server = std::thread::spawn(move || {
            use std::io::{Read, Write};
            let (mut stream, _) = listener.accept().expect("accept");
            let mut buffer = [0u8; 2048];
            let _ = stream.read(&mut buffer);
            let body = "{\"error\":\"not leader (leader=2 at 127.0.0.1:18082)\"}";
            let response = format!(
                "HTTP/1.1 409 Conflict\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                body.len(),
                body
            );
            let _ = stream.write_all(response.as_bytes());
        });

        let _guard = isolate_env(&format!("http://{addr}"), Some("test-token")).await;
        let result = member_op(&MemberOpRequest {
            action: "add".to_string(),
            node_id: 2,
            addr: Some("127.0.0.1".to_string()),
            port: Some(18082),
        })
        .await;
        server.join().expect("fake broker thread");
        assert_eq!(result.status, 409);
        assert!(!result.ok);
        assert!(result.body.contains("not leader"));
    }
}
