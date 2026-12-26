//! R-Chess 链路配置（全部来自环境，未配置时服务保持 `not_configured`）。

use std::env;

#[derive(Debug, Clone)]
pub struct LinkConfig {
    pub broker_url: String,
    pub client_id: String,
    pub ca_path: String,
    pub cert_path: String,
    pub key_path: String,
    pub username: String,
    pub password: String,
    pub topic_prefix: String,
}

impl LinkConfig {
    /// 读取环境；`V_COMMAND_LINK_BROKER_URL` 缺省 = 未配置（返回 `Ok(None)`）。
    pub fn from_env() -> Result<Option<Self>, String> {
        let Ok(raw) = env::var("V_COMMAND_LINK_BROKER_URL") else {
            return Ok(None);
        };
        let broker_url = raw.trim().to_string();
        if broker_url.is_empty() {
            return Ok(None);
        }
        let client_id =
            env::var("V_COMMAND_LINK_CLIENT_ID").unwrap_or_else(|_| "v-command-link".to_string());
        let ca_path = env::var("V_COMMAND_LINK_CA_PATH").unwrap_or_default();
        let cert_path = env::var("V_COMMAND_LINK_CERT_PATH").unwrap_or_default();
        let key_path = env::var("V_COMMAND_LINK_KEY_PATH").unwrap_or_default();
        let username = env::var("V_COMMAND_LINK_MQTT_USERNAME").unwrap_or_default();
        let password = env::var("V_COMMAND_LINK_MQTT_PASSWORD").unwrap_or_default();
        let topic_prefix = env::var("V_COMMAND_LINK_TOPIC_PREFIX")
            .unwrap_or_else(|_| "alioth/vcommand".to_string())
            .trim_end_matches('/')
            .to_string();
        if broker_url.starts_with("mqtts://")
            && (ca_path.trim().is_empty()
                || cert_path.trim().is_empty()
                || key_path.trim().is_empty())
        {
            return Err(
                "mqtts 需要 V_COMMAND_LINK_CA_PATH / V_COMMAND_LINK_CERT_PATH / V_COMMAND_LINK_KEY_PATH（mTLS）"
                    .to_string(),
            );
        }
        if broker_url.starts_with("mqtts://")
            && (username.trim().is_empty() || password.trim().is_empty())
        {
            return Err(
                "mTLS 还需 V_COMMAND_LINK_MQTT_USERNAME / V_COMMAND_LINK_MQTT_PASSWORD（ACL 身份键）"
                    .to_string(),
            );
        }
        Ok(Some(Self {
            broker_url,
            client_id,
            ca_path,
            cert_path,
            key_path,
            username,
            password,
            topic_prefix,
        }))
    }
}

/// `mqtts://host:port` / `mqtt://host:port` → (host, port, tls)。
/// 缺省端口：mqtts = 8443（R-Chess TLS 默认），mqtt = 1883。
pub fn parse_broker(raw: &str) -> Result<(String, u16, bool), String> {
    let (rest, tls) = if let Some(rest) = raw.strip_prefix("mqtts://") {
        (rest, true)
    } else if let Some(rest) = raw.strip_prefix("mqtt://") {
        (rest, false)
    } else {
        return Err(format!("broker URL 必须是 mqtts:// 或 mqtt://：{raw}"));
    };
    if rest.is_empty() {
        return Err("broker URL 缺少 host".to_string());
    }
    let (host, port) = match rest.rsplit_once(':') {
        Some((host, port)) if !host.is_empty() && !port.is_empty() => {
            let port = port
                .parse::<u16>()
                .map_err(|_| format!("broker 端口非法：{port}"))?;
            (host.to_string(), port)
        }
        _ => (rest.to_string(), if tls { 8443 } else { 1883 }),
    };
    if host.is_empty() {
        return Err("broker URL 缺少 host".to_string());
    }
    Ok((host, port, tls))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_mqtts_default_port() {
        assert_eq!(
            parse_broker("mqtts://127.0.0.1").unwrap(),
            ("127.0.0.1".to_string(), 8443, true)
        );
    }

    #[test]
    fn parses_explicit_port() {
        assert_eq!(
            parse_broker("mqtts://rchess.local:9443").unwrap(),
            ("rchess.local".to_string(), 9443, true)
        );
    }

    #[test]
    fn rejects_plaintext_without_scheme() {
        assert!(parse_broker("127.0.0.1:8443").is_err());
    }
}
