//! MQTT 5.0 传输层：TLS/流 I/O、帧读取与发布句柄。
//!
//! 纯编解码（CONNECT/SUBSCRIBE/PUBLISH/PUBACK/PINGREQ 与 CONNACK/SUBACK/PUBLISH 解析）
//! 的唯一来源 = `vcommand-codec` crate，与 Android 席位 App 共用；本文件不再保留第二份实现。

use std::collections::HashMap;
use std::fs::File;
use std::io::BufReader;
use std::net::IpAddr;
use std::sync::atomic::{AtomicU16, Ordering};
use std::sync::Arc;
use std::time::Duration;

use rustls::pki_types::{CertificateDer, PrivateKeyDer, ServerName};
use rustls::{ClientConfig, RootCertStore};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::sync::{mpsc, oneshot, Mutex};
use tokio_rustls::TlsConnector;

pub use vcommand_codec::{
    build_connect, build_pingreq, build_puback, build_publish, build_subscribe, parse_connack,
    parse_publish, parse_suback, IncomingPublish,
};

use crate::config::{parse_broker, LinkConfig};

/// 流对象：明文 TCP 或 TLS 会话。
pub trait AsyncStream: AsyncRead + AsyncWrite + Unpin + Send {}
impl<T: AsyncRead + AsyncWrite + Unpin + Send> AsyncStream for T {}

/// 未确认的 QoS1 packet id → PUBACK 等待者。
pub type PendingAcks = Arc<Mutex<HashMap<u16, oneshot::Sender<()>>>>;

/// 连接建立后的发布句柄；`publish` 发送 QoS1 帧并等待 broker PUBACK。
#[derive(Clone)]
pub struct ClientHandle {
    tx: mpsc::Sender<Vec<u8>>,
    pending: PendingAcks,
    next_packet_id: Arc<AtomicU16>,
}

impl ClientHandle {
    pub fn new(tx: mpsc::Sender<Vec<u8>>) -> (Self, PendingAcks) {
        let pending: PendingAcks = Arc::new(Mutex::new(HashMap::new()));
        (
            Self {
                tx,
                pending: pending.clone(),
                next_packet_id: Arc::new(AtomicU16::new(2)),
            },
            pending,
        )
    }

    /// 发布 QoS1 帧并等待 PUBACK；连接关闭/超时返回错误。
    pub async fn publish(&self, topic: &str, payload: &[u8], retain: bool) -> Result<(), String> {
        let id = next_packet_id(&self.next_packet_id);
        let (ack_tx, ack_rx) = oneshot::channel();
        self.pending.lock().await.insert(id, ack_tx);
        let frame = build_publish(topic, payload, 1, retain, id);
        if self.tx.send(frame).await.is_err() {
            self.pending.lock().await.remove(&id);
            return Err("MQTT 连接已关闭".to_string());
        }
        match tokio::time::timeout(Duration::from_secs(5), ack_rx).await {
            Ok(Ok(())) => Ok(()),
            Ok(Err(_)) => Err("MQTT PUBACK 通道已关闭".to_string()),
            Err(_) => {
                self.pending.lock().await.remove(&id);
                Err(format!("MQTT PUBACK 超时（packet {id}）"))
            }
        }
    }
}

fn next_packet_id(counter: &AtomicU16) -> u16 {
    loop {
        let id = counter.fetch_add(1, Ordering::Relaxed);
        if id != 0 {
            return id;
        }
    }
}

/// 建立 TCP/TLS 流；`mqtts://` 要求 CA + 客户端证书/私钥齐全。
pub async fn open_stream(config: &LinkConfig) -> Result<Box<dyn AsyncStream>, String> {
    let (host, port, tls) = parse_broker(&config.broker_url)?;
    let tcp = TcpStream::connect((host.as_str(), port))
        .await
        .map_err(|error| format!("连接 broker {host}:{port} 失败：{error}"))?;
    let _ = tcp.set_nodelay(true);
    if !tls {
        return Ok(Box::new(tcp));
    }

    let mut roots = RootCertStore::empty();
    for cert in load_certs(&config.ca_path)? {
        roots
            .add(cert)
            .map_err(|error| format!("CA {} 非法：{error}", config.ca_path))?;
    }
    let certs = load_certs(&config.cert_path)?;
    let key = load_key(&config.key_path)?;
    let provider = Arc::new(rustls::crypto::aws_lc_rs::default_provider());
    // 固定 TLS 1.2：r-bishop 的 TLS 1.3 与 rustls 客户端实测间歇性
    // `cannot decrypt peer's message`（同一证书/账号，TLS 1.2 稳定）；
    // 仍是 mTLS + 客户端证书，不降级明文。
    let tls_config = ClientConfig::builder_with_provider(provider)
        .with_protocol_versions(&[&rustls::version::TLS12])
        .map_err(|error| format!("TLS 协议版本配置失败：{error}"))?
        .with_root_certificates(roots)
        .with_client_auth_cert(certs, key)
        .map_err(|error| format!("TLS 客户端证书配置失败：{error}"))?;
    let connector = TlsConnector::from(Arc::new(tls_config));
    let server_name = server_name(&host)?;
    let stream = connector
        .connect(server_name, tcp)
        .await
        .map_err(|error| format!("TLS 握手失败（{host}）：{error}"))?;
    Ok(Box::new(stream))
}

fn load_certs(path: &str) -> Result<Vec<CertificateDer<'static>>, String> {
    let file = File::open(path).map_err(|error| format!("读取证书 {path} 失败：{error}"))?;
    let mut reader = BufReader::new(file);
    let certs = rustls_pemfile::certs(&mut reader)
        .collect::<Result<Vec<_>, _>>()
        .map_err(|error| format!("解析证书 {path} 失败：{error}"))?;
    if certs.is_empty() {
        return Err(format!("证书 {path} 不含 PEM 证书"));
    }
    Ok(certs)
}

fn load_key(path: &str) -> Result<PrivateKeyDer<'static>, String> {
    let file = File::open(path).map_err(|error| format!("读取私钥 {path} 失败：{error}"))?;
    let mut reader = BufReader::new(file);
    rustls_pemfile::private_key(&mut reader)
        .map_err(|error| format!("解析私钥 {path} 失败：{error}"))?
        .ok_or_else(|| format!("私钥 {path} 不含 PEM 私钥"))
}

fn server_name(host: &str) -> Result<ServerName<'static>, String> {
    if let Ok(ip) = host.parse::<IpAddr>() {
        return Ok(ServerName::IpAddress(ip.into()));
    }
    ServerName::try_from(host.to_string()).map_err(|error| format!("broker host 非法：{error}"))
}

/// 读取一个完整 MQTT 帧；返回 (首字节, 可变头+载荷)。
pub async fn read_frame<R>(reader: &mut R) -> Result<(u8, Vec<u8>), String>
where
    R: AsyncRead + Unpin,
{
    let first = reader
        .read_u8()
        .await
        .map_err(|error| format!("读取 MQTT 帧头失败：{error}"))?;
    let mut remaining = 0usize;
    let mut multiplier = 1usize;
    for _ in 0..4 {
        let byte = reader
            .read_u8()
            .await
            .map_err(|error| format!("读取 MQTT 剩余长度失败：{error}"))?;
        remaining = remaining
            .checked_add(((byte & 0x7f) as usize) * multiplier)
            .ok_or_else(|| "MQTT 剩余长度溢出".to_string())?;
        if byte & 0x80 == 0 {
            let mut body = vec![0u8; remaining];
            reader
                .read_exact(&mut body)
                .await
                .map_err(|error| format!("读取 MQTT 帧体失败：{error}"))?;
            return Ok((first, body));
        }
        multiplier = multiplier
            .checked_mul(128)
            .ok_or_else(|| "MQTT 剩余长度溢出".to_string())?;
    }
    Err("MQTT 剩余长度超过 4 字节".to_string())
}

pub async fn write_frame<W>(writer: &mut W, frame: &[u8]) -> Result<(), String>
where
    W: AsyncWrite + Unpin,
{
    writer
        .write_all(frame)
        .await
        .map_err(|error| format!("写 MQTT 帧失败：{error}"))?;
    writer
        .flush()
        .await
        .map_err(|error| format!("刷新 MQTT 帧失败：{error}"))
}
