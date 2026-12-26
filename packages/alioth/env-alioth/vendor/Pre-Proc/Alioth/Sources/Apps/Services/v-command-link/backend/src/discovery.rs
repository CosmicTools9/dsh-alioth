//! 局域网自动发现：席位 UDP 广播探测 → Gateway 响应连接参数。
//!
//! 只广播非敏感寻址信息（Gateway / broker / topic 前缀）；身份由客户端证书与
//! SSO 会话承担，本模块不参与授权。绑定失败（端口占用/网络策略）只告警，
//! 手工地址路径保持可用。

use std::env;
use std::net::IpAddr;
use std::sync::{LazyLock, OnceLock};

use serde::{Deserialize, Serialize};

/// 探测载荷前缀；席位发送 `ALIOTH-VC-DISCOVER`，响应器按前缀匹配。
pub const PROBE: &[u8] = b"ALIOTH-VC-DISCOVER";
pub const DEFAULT_DISCOVERY_PORT: u16 = 47820;
pub const DEFAULT_GATEWAY_PORT: u16 = 41717;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct DiscoveryInfo {
    /// 固定标识，避免席位误收其它 UDP 响应。
    pub kind: String,
    pub version: u8,
    pub namespace: String,
    pub scenario_id: Option<String>,
    /// 探测源 IP 推出的 Gateway 基址；驾驶舱读面无源 IP 时取显式配置或空串。
    pub gateway_url: String,
    pub broker_url: String,
    pub topic_prefix: String,
    pub discovery_port: u16,
    pub advertised_at: String,
}

/// 本机朝 `peer` 出站的源地址（UDP `connect` 只做路由选路，不发包）。
///
/// 发现响应 MUST 通告 **Gateway 主机** 的地址；`recv_from` 给的是探测端（席位）地址，
/// 直接回填会让席位连到自己。绑定 0.0.0.0 的响应 socket 自身没有具体接口地址，
/// 故用一条临时 UDP socket 让内核选出到该席位的本机源 IP。
fn local_ip_toward(peer: IpAddr) -> Option<IpAddr> {
    let bind = if peer.is_ipv4() {
        "0.0.0.0:0"
    } else {
        "[::]:0"
    };
    let socket = std::net::UdpSocket::bind(bind).ok()?;
    socket.connect((peer, 9)).ok()?;
    socket.local_addr().ok().map(|addr| addr.ip())
}

#[derive(Debug, Clone)]
struct DiscoveryConfig {
    port: u16,
    namespace: String,
    scenario_id: Option<String>,
    gateway_url: Option<String>,
    gateway_port: u16,
    /// 网关自身连接用 broker URL（可走回环；无探测源时作为广告回退）。
    broker_url: String,
    /// 广告给席位的 broker 协议（从 broker_url 推导，默认 mqtts）。
    broker_scheme: String,
    /// 广告给席位的 broker 端口（发现面按探测源 IP 拼主机）。
    broker_port: u16,
    /// 显式广告 broker URL；为空时按探测源 IP + broker_port 推导。
    advertise_broker_url: Option<String>,
    topic_prefix: String,
}

impl DiscoveryConfig {
    fn from_env() -> Self {
        let port = env::var("V_COMMAND_DISCOVERY_PORT")
            .ok()
            .and_then(|value| value.trim().parse::<u16>().ok())
            .filter(|port| *port > 0)
            .unwrap_or(DEFAULT_DISCOVERY_PORT);
        let gateway_port = env::var("V_COMMAND_GATEWAY_PORT")
            .ok()
            .and_then(|value| value.trim().parse::<u16>().ok())
            .filter(|port| *port > 0)
            .unwrap_or(DEFAULT_GATEWAY_PORT);
        let gateway_url = env::var("V_COMMAND_GATEWAY_URL")
            .ok()
            .map(|value| value.trim().trim_end_matches('/').to_string())
            .filter(|value| !value.is_empty());
        let broker_url = env::var("V_COMMAND_LINK_BROKER_URL")
            .map(|value| value.trim().to_string())
            .unwrap_or_default();
        let broker_scheme = env::var("V_COMMAND_DISCOVERY_BROKER_SCHEME")
            .ok()
            .map(|value| value.trim().to_string())
            .filter(|value| !value.is_empty())
            .unwrap_or_else(|| {
                if broker_url.starts_with("mqtts://") {
                    "mqtts".to_string()
                } else {
                    "mqtt".to_string()
                }
            });
        let broker_port = env::var("V_COMMAND_DISCOVERY_BROKER_PORT")
            .ok()
            .and_then(|value| value.trim().parse::<u16>().ok())
            .filter(|port| *port > 0)
            .unwrap_or(8443);
        let advertise_broker_url = env::var("V_COMMAND_DISCOVERY_BROKER_URL")
            .ok()
            .map(|value| value.trim().trim_end_matches('/').to_string())
            .filter(|value| !value.is_empty());
        let topic_prefix = env::var("V_COMMAND_LINK_TOPIC_PREFIX")
            .ok()
            .map(|value| value.trim().trim_end_matches('/').to_string())
            .filter(|value| !value.is_empty())
            .unwrap_or_else(|| "alioth/vcommand".to_string());
        let namespace = env::var("V_COMMAND_DISCOVERY_NAMESPACE")
            .ok()
            .map(|value| value.trim().to_string())
            .filter(|value| !value.is_empty())
            .unwrap_or_else(|| "Alioth".to_string());
        let scenario_id = env::var("V_COMMAND_SCENARIO_ID")
            .ok()
            .map(|value| value.trim().to_string())
            .filter(|value| !value.is_empty());
        Self {
            port,
            namespace,
            scenario_id,
            gateway_url,
            gateway_port,
            broker_url,
            broker_scheme,
            broker_port,
            advertise_broker_url,
            topic_prefix,
        }
    }

    fn gateway_for(&self, peer: Option<IpAddr>) -> String {
        if let Some(url) = &self.gateway_url {
            return url.clone();
        }
        match peer.and_then(local_ip_toward) {
            Some(ip) => format!("http://{ip}:{}", self.gateway_port),
            None => String::new(),
        }
    }

    fn broker_for(&self, peer: Option<IpAddr>) -> String {
        if let Some(url) = &self.advertise_broker_url {
            return url.clone();
        }
        match peer.and_then(local_ip_toward) {
            Some(ip) => format!("{}://{ip}:{}", self.broker_scheme, self.broker_port),
            // 驾驶舱读面没有探测源：回退到网关自身连接用的 broker URL。
            None => self.broker_url.clone(),
        }
    }

    fn info(&self, peer: Option<IpAddr>) -> DiscoveryInfo {
        DiscoveryInfo {
            kind: "alioth-v-command".to_string(),
            version: 1,
            namespace: self.namespace.clone(),
            scenario_id: self.scenario_id.clone(),
            gateway_url: self.gateway_for(peer),
            broker_url: self.broker_for(peer),
            topic_prefix: self.topic_prefix.clone(),
            discovery_port: self.port,
            advertised_at: chrono::Utc::now().to_rfc3339(),
        }
    }
}

static CONFIG: LazyLock<DiscoveryConfig> = LazyLock::new(DiscoveryConfig::from_env);

fn config() -> &'static DiscoveryConfig {
    &CONFIG
}

/// 驾驶舱读面：无探测源 IP，Gateway 基址取显式配置（未配置为空串，由前端用当前 origin）。
pub fn info() -> DiscoveryInfo {
    config().info(None)
}

/// 启动 UDP 响应器（进程内单例）；未绑定成功只告警，不影响服务启动。
pub fn ensure_started() {
    static STARTED: OnceLock<()> = OnceLock::new();
    if STARTED.set(()).is_err() {
        return;
    }
    let config = config().clone();
    actix_web::rt::spawn(async move {
        let socket = match tokio::net::UdpSocket::bind(("0.0.0.0", config.port)).await {
            Ok(socket) => socket,
            Err(error) => {
                log::warn!(
                    "[v-command-link] 局域网发现端口 {} 绑定失败（手工地址仍可用）：{error}",
                    config.port
                );
                return;
            }
        };
        let mut buf = [0u8; 128];
        loop {
            match socket.recv_from(&mut buf).await {
                Ok((len, peer)) => {
                    if !buf[..len].starts_with(PROBE) {
                        continue;
                    }
                    match serde_json::to_vec(&config.info(Some(peer.ip()))) {
                        Ok(reply) => {
                            if let Err(error) = socket.send_to(&reply, peer).await {
                                log::warn!("[v-command-link] 发现响应发送失败：{error}");
                            }
                        }
                        Err(error) => log::warn!("[v-command-link] 发现响应序列化失败：{error}"),
                    }
                }
                Err(error) => {
                    log::warn!("[v-command-link] 发现端口接收失败：{error}");
                    tokio::time::sleep(std::time::Duration::from_secs(1)).await;
                }
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn config() -> DiscoveryConfig {
        DiscoveryConfig {
            port: DEFAULT_DISCOVERY_PORT,
            namespace: "Alioth".to_string(),
            scenario_id: None,
            gateway_url: None,
            gateway_port: DEFAULT_GATEWAY_PORT,
            broker_url: "mqtts://127.0.0.1:8443".to_string(),
            broker_scheme: "mqtts".to_string(),
            broker_port: 8443,
            advertise_broker_url: None,
            topic_prefix: "alioth/vcommand".to_string(),
        }
    }

    #[test]
    fn derives_gateway_from_host_route_not_probe_source() {
        let info = config().info(Some("192.168.1.23".parse().unwrap()));
        // 探测源地址是席位自身；响应必须是 Gateway 主机地址（或显式配置/空串）。
        assert_ne!(info.gateway_url, "http://192.168.1.23:41717");
        assert!(info.gateway_url.is_empty() || info.gateway_url.ends_with(":41717"));
        assert_eq!(info.kind, "alioth-v-command");
        assert_eq!(info.version, 1);
    }

    #[test]
    fn local_ip_toward_loopback_is_loopback() {
        let ip = local_ip_toward("127.0.0.1".parse().unwrap()).expect("local ip");
        assert!(ip.is_loopback());
    }

    #[test]
    fn explicit_gateway_url_wins() {
        let mut cfg = config();
        cfg.gateway_url = Some("https://cmd.example:8443".to_string());
        cfg.scenario_id = Some("352755386421055".to_string());
        let info = cfg.info(Some("10.0.0.2".parse().unwrap()));
        assert_eq!(info.gateway_url, "https://cmd.example:8443");
        assert_eq!(info.scenario_id.as_deref(), Some("352755386421055"));
        assert_eq!(
            serde_json::to_value(&info).unwrap()["scenarioId"],
            "352755386421055"
        );
    }

    #[test]
    fn cockpit_read_without_peer_keeps_gateway_empty() {
        let info = config().info(None);
        assert_eq!(info.gateway_url, "");
        assert_eq!(info.discovery_port, DEFAULT_DISCOVERY_PORT);
        assert!(serde_json::to_value(&info).unwrap()["scenarioId"].is_null());
    }

    #[test]
    fn probe_prefix_matches_payload() {
        assert!(PROBE.starts_with(b"ALIOTH-VC"));
        assert!(b"ALIOTH-VC-DISCOVER".starts_with(PROBE));
    }

    #[test]
    fn derives_broker_from_peer_route_not_client_url() {
        let info = config().info(Some("192.168.1.23".parse().unwrap()));
        // 网关客户端可走 127.0.0.1，但广告给席位的主机必须按探测源路由推导。
        assert!(info.broker_url.starts_with("mqtts://"));
        assert!(info.broker_url.ends_with(":8443"));
        assert_ne!(info.broker_url, "mqtts://127.0.0.1:8443");
    }

    #[test]
    fn explicit_advertise_broker_wins() {
        let mut cfg = config();
        cfg.advertise_broker_url = Some("mqtts://edge.example:8443".to_string());
        let info = cfg.info(Some("10.0.0.2".parse().unwrap()));
        assert_eq!(info.broker_url, "mqtts://edge.example:8443");
    }

    #[test]
    fn cockpit_read_without_peer_falls_back_to_client_broker() {
        assert_eq!(config().info(None).broker_url, "mqtts://127.0.0.1:8443");
    }
}
