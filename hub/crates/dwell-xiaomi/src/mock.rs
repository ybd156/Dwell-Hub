//! 回环 Mock 中枢：**真实的** mTLS MQTT 5 broker（自签 CA + 服务端/客户端证书，`tokio-rustls`），
//! 在 broker 内实现中枢的 MIPS 方法（`proxy/getDevList` / `proxy/get` / `proxy/rpcReq` /
//! `proxy/getMijiaActionGroupList` / `proxy/execMijiaActionGroup`）与推送转发规则。
//!
//! [`MockHub::start`] 生成一套自签 PKI 并把 CA/客户端证书/私钥 PEM 填进 [`XiaomiConfig`]，
//! 因此 [`crate::XiaomiAdapter`] 走的是与真实中枢完全相同的 mTLS + MQTT 5 代码路径；
//! 唯一的差别是网络地址为 `127.0.0.1:<随机端口>`，且证书不是小米云签发的。
//!
//! 诚实声明：Mock 通过 ≠ 真机验证。broker 是测试用的最小实现（不支持 topic alias、消息重传、
//! 会话持久化、retain、遗嘱消息等），只覆盖 dwell-xiaomi 用到的 MQTT 5 子集。

use std::collections::{HashMap, HashSet};
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::atomic::{AtomicU16, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use dwell_core::AdapterError;
use rcgen::{
    BasicConstraints, CertificateParams, DistinguishedName, DnType, ExtendedKeyUsagePurpose, IsCa,
    Issuer, KeyPair, KeyUsagePurpose, SanType,
};
use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer};
use rustls::server::WebPkiClientVerifier;
use rustls::{RootCertStore, ServerConfig};
use serde_json::{json, Map, Value};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::mpsc;
use tokio::task::JoinHandle;
use tokio_rustls::TlsAcceptor;
use tokio_util::sync::CancellationToken;

use crate::adapter::{error_code, XiaomiConfig, XiaomiCredentials};
use crate::frame::MipsFrame;

/// Mock 客户端（`XiaomiAdapter`）使用的 virtual_did，同时是 MQTT client id 与推送主题前缀。
pub const MOCK_VIRTUAL_DID: &str = "9000000000000001";
/// Mock 客户端证书 CN（形状与云端签发规则一致：`mips.<uid>.<sha1(virtual_did)>.2`，sha1 值仅占位）。
const MOCK_CLIENT_CERT_CN: &str = "mips.1001.0000000000000000000000000000000000000000.2";
/// Mock 中枢的 group_id。
pub const MOCK_GROUP_ID: &str = "0011223344556677";
/// 单个 MQTT 包上限（broker 侧读缓冲保护）。
const MAX_MQTT_PACKET: usize = 8 * 1024 * 1024;
/// TLS 握手超时。
const TLS_HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(10);
/// 等待 CONNECT 包的时长。
const CONNECT_WAIT: Duration = Duration::from_secs(10);

fn mlock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

// ============================================================================
// 公开 API
// ============================================================================

/// Mock 设备描述。字段全部公开，可直接用结构体字面量构造，也可用 [`MockDevice::new`] + builder。
#[derive(Debug, Clone)]
pub struct MockDevice {
    pub did: String,
    pub name: String,
    pub model: String,
    pub urn: String,
    pub online: bool,
    pub spec_v2_access: bool,
    pub push_available: bool,
    pub properties: Vec<((u32, u32), Value)>,
}

impl MockDevice {
    /// 默认 `online = true`、`spec_v2_access = true`、`push_available = true`、无属性。
    pub fn new(
        did: impl Into<String>,
        name: impl Into<String>,
        model: impl Into<String>,
        urn: impl Into<String>,
    ) -> Self {
        Self {
            did: did.into(),
            name: name.into(),
            model: model.into(),
            urn: urn.into(),
            online: true,
            spec_v2_access: true,
            push_available: true,
            properties: Vec::new(),
        }
    }

    pub fn with_online(mut self, online: bool) -> Self {
        self.online = online;
        self
    }

    pub fn with_spec_v2_access(mut self, spec_v2_access: bool) -> Self {
        self.spec_v2_access = spec_v2_access;
        self
    }

    pub fn with_push_available(mut self, push_available: bool) -> Self {
        self.push_available = push_available;
        self
    }

    pub fn with_property(mut self, siid: u32, piid: u32, value: Value) -> Self {
        self.properties.push(((siid, piid), value));
        self
    }

    pub fn with_properties(mut self, properties: Vec<((u32, u32), Value)>) -> Self {
        self.properties = properties;
        self
    }
}

/// 回环 Mock 中枢。Drop 或 [`MockHub::shutdown`] 会停止接受新连接并关闭现有连接。
pub struct MockHub {
    addr: SocketAddr,
    config: XiaomiConfig,
    state: Arc<BrokerState>,
    cancel: CancellationToken,
    accept_task: JoinHandle<()>,
}

impl std::fmt::Debug for MockHub {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MockHub")
            .field("addr", &self.addr)
            .field("virtual_did", &self.config.credentials.virtual_did)
            .finish_non_exhaustive()
    }
}

impl MockHub {
    /// 在 `127.0.0.1:0` 启动回环 mTLS MQTT 5 broker。
    pub async fn start(devices: Vec<MockDevice>) -> Result<MockHub, AdapterError> {
        let pki = generate_pki()?;
        let server_config = build_server_tls(&pki)?;
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))
            .await
            .map_err(AdapterError::Io)?;
        let addr = listener.local_addr().map_err(AdapterError::Io)?;

        let mut map = HashMap::new();
        for device in devices {
            map.insert(device.did.clone(), MockDeviceState::from(device));
        }
        let state = Arc::new(BrokerState {
            devices: Mutex::new(map),
            clients: Mutex::new(HashMap::new()),
            next_conn_id: AtomicU64::new(1),
            delays_ms: Mutex::new(HashMap::new()),
            errors: Mutex::new(HashMap::new()),
            rpc_codes: Mutex::new(HashMap::new()),
            received: Mutex::new(Vec::new()),
        });
        let cancel = CancellationToken::new();
        let accept_task = tokio::spawn(accept_loop(
            listener,
            TlsAcceptor::from(server_config),
            state.clone(),
            cancel.clone(),
        ));

        let credentials = XiaomiCredentials {
            uid: "1001".to_string(),
            virtual_did: MOCK_VIRTUAL_DID.to_string(),
            group_id: MOCK_GROUP_ID.to_string(),
            client_cert_pem: pki.client_cert_pem,
            client_key_pem: pki.client_key_pem,
            ca_pem: pki.ca_pem,
            hub_ip: Some(Ipv4Addr::LOCALHOST),
            hub_port: addr.port(),
        };
        let config = XiaomiConfig::new(credentials);
        Ok(MockHub {
            addr,
            config,
            state,
            cancel,
            accept_task,
        })
    }

    /// 可直接交给 [`crate::XiaomiAdapter::connect`] 的配置（已含自签 PKI 与回环地址/端口）。
    pub fn config(&self) -> XiaomiConfig {
        self.config.clone()
    }

    /// broker 监听地址（`127.0.0.1:<port>`）。
    pub fn addr(&self) -> SocketAddr {
        self.addr
    }

    /// broker 监听端口。
    pub fn port(&self) -> u16 {
        self.addr.port()
    }

    /// 当前已连接的 MQTT 客户端 id 列表。
    pub fn connected_clients(&self) -> Vec<String> {
        mlock(&self.state.clients).keys().cloned().collect()
    }

    /// 模拟设备主动上报属性：更新网关内状态并向已订阅该设备属性推送的客户端转发。
    pub fn push_property(&self, did: &str, siid: u32, piid: u32, value: Value) {
        {
            let mut devices = mlock(&self.state.devices);
            if let Some(device) = devices.get_mut(did) {
                device.properties.insert((siid, piid), value.clone());
            }
        }
        self.state
            .push_property_to_subscribers(did, siid, piid, &value);
    }

    /// 模拟设备在线状态变化：更新状态并发送 `devListChange`（只列这个 did）。
    pub fn set_device_online(&self, did: &str, online: bool) {
        let known = {
            let mut devices = mlock(&self.state.devices);
            match devices.get_mut(did) {
                Some(device) => {
                    device.online = online;
                    true
                }
                None => false,
            }
        };
        if known {
            self.state.notify_dev_list_change(did);
        }
    }

    /// 直接改网关内属性状态，**不**发推送（用于测试适配器的初始 `proxy/get` 读取）。
    pub fn set_device_raw_property(&self, did: &str, siid: u32, piid: u32, value: Value) {
        let mut devices = mlock(&self.state.devices);
        if let Some(device) = devices.get_mut(did) {
            device.properties.insert((siid, piid), value);
        }
    }

    /// 读取网关内某属性的当前状态。
    pub fn device_state(&self, did: &str, siid: u32, piid: u32) -> Option<Value> {
        mlock(&self.state.devices)
            .get(did)
            .and_then(|d| d.properties.get(&(siid, piid)).cloned())
    }

    /// 已成功应用到网关状态机的 `set_properties` 指令：`(did, siid, piid, value)`（按到达顺序）。
    pub fn received_commands(&self) -> Vec<(String, u32, u32, Value)> {
        mlock(&self.state.received).clone()
    }

    /// 给某个方法（`proxy/getDevList` / `proxy/get` / `proxy/rpcReq` / ...）的回复加延迟。
    pub fn set_delay(&self, method: &str, delay: Option<Duration>) {
        let mut delays = mlock(&self.state.delays_ms);
        match delay {
            Some(d) => {
                delays.insert(
                    method.to_string(),
                    d.as_millis().min(u64::MAX as u128) as u64,
                );
            }
            None => {
                delays.remove(method);
            }
        }
    }

    /// 让某个方法直接返回 `{"error":{"code","message"}}`（在方法处理之前生效）。
    pub fn inject_error(&self, method: &str, code: i64, message: &str) {
        mlock(&self.state.errors).insert(method.to_string(), (code, message.to_string()));
    }

    /// 清除 [`MockHub::inject_error`]。
    pub fn clear_injected_error(&self, method: &str) {
        mlock(&self.state.errors).remove(method);
    }

    /// 让针对某设备的 `set_properties` 返回指定的 rpc `code`（不改变状态、不记录指令）。
    pub fn inject_rpc_code(&self, did: &str, code: i64) {
        mlock(&self.state.rpc_codes).insert(did.to_string(), code);
    }

    /// 清除 [`MockHub::inject_rpc_code`]。
    pub fn clear_rpc_code(&self, did: &str) {
        mlock(&self.state.rpc_codes).remove(did);
    }

    /// 强制断开当前所有 MQTT 连接（模拟中枢断线/重启；broker 继续接受重连）。
    pub fn drop_connections(&self) {
        let handles: Vec<ClientHandle> =
            mlock(&self.state.clients).drain().map(|(_, h)| h).collect();
        for handle in handles {
            handle.cancel.cancel();
        }
    }

    /// 停止 Mock 中枢：停止 accept、断开现有连接。
    pub async fn shutdown(mut self) {
        self.cancel.cancel();
        self.state.drop_all_clients();
        let _ = tokio::time::timeout(Duration::from_secs(1), &mut self.accept_task).await;
        if !self.accept_task.is_finished() {
            self.accept_task.abort();
        }
    }
}

impl Drop for MockHub {
    fn drop(&mut self) {
        self.cancel.cancel();
        self.state.drop_all_clients();
        self.accept_task.abort();
    }
}

// ============================================================================
// Broker 内部状态
// ============================================================================

#[derive(Debug, Clone)]
struct MockDeviceState {
    name: String,
    model: String,
    urn: String,
    online: bool,
    spec_v2_access: bool,
    push_available: bool,
    properties: HashMap<(u32, u32), Value>,
}

impl From<MockDevice> for MockDeviceState {
    fn from(d: MockDevice) -> Self {
        Self {
            name: d.name,
            model: d.model,
            urn: d.urn,
            online: d.online,
            spec_v2_access: d.spec_v2_access,
            push_available: d.push_available,
            properties: d.properties.into_iter().collect(),
        }
    }
}

#[derive(Clone)]
struct ClientHandle {
    cid: String,
    conn_id: u64,
    out_tx: mpsc::UnboundedSender<Vec<u8>>,
    subs: Arc<Mutex<Vec<String>>>,
    cancel: CancellationToken,
    next_pkid: Arc<AtomicU16>,
    inbound_qos2: Arc<Mutex<HashSet<u16>>>,
}

impl ClientHandle {
    /// 以 QoS 2 向该客户端发布一条消息（broker → client）。
    fn send_publish(&self, topic: &str, payload: &[u8]) {
        let pkid = self.next_pkid.fetch_add(1, Ordering::Relaxed);
        let pkid = if pkid == 0 {
            self.next_pkid.fetch_add(1, Ordering::Relaxed)
        } else {
            pkid
        };
        let bytes = encode_publish(topic, payload, 2, pkid);
        let _ = self.out_tx.send(bytes);
    }

    fn is_subscribed(&self, topic: &str) -> bool {
        mlock(&self.subs)
            .iter()
            .any(|filter| topic_matches(filter, topic))
    }
}

struct BrokerState {
    devices: Mutex<HashMap<String, MockDeviceState>>,
    clients: Mutex<HashMap<String, ClientHandle>>,
    next_conn_id: AtomicU64,
    delays_ms: Mutex<HashMap<String, u64>>,
    errors: Mutex<HashMap<String, (i64, String)>>,
    rpc_codes: Mutex<HashMap<String, i64>>,
    received: Mutex<Vec<(String, u32, u32, Value)>>,
}

impl BrokerState {
    fn drop_all_clients(&self) {
        let handles: Vec<ClientHandle> = mlock(&self.clients).drain().map(|(_, h)| h).collect();
        for handle in handles {
            handle.cancel.cancel();
        }
    }

    /// 推送转发规则：客户端订阅了 `master/appMsg/notify/iot/<did>/property/#`（或精确到 `<siid>.<piid>`）
    /// 才会在 `<cid>/appMsg/notify/iot/<did>/property/<siid>.<piid>` 收到推送。
    fn push_property_to_subscribers(&self, did: &str, siid: u32, piid: u32, value: &Value) {
        let switch_wildcard = format!("master/appMsg/notify/iot/{did}/property/#");
        let switch_exact = format!("master/appMsg/notify/iot/{did}/property/{siid}.{piid}");
        let payload = json!({ "did": did, "siid": siid, "piid": piid, "value": value }).to_string();
        let clients: Vec<ClientHandle> = mlock(&self.clients).values().cloned().collect();
        for client in clients {
            let enabled = {
                let subs = mlock(&client.subs);
                subs.iter()
                    .any(|f| topic_matches(f, &switch_wildcard) || topic_matches(f, &switch_exact))
            };
            if !enabled {
                continue;
            }
            let deliver_topic = format!(
                "{}/appMsg/notify/iot/{did}/property/{siid}.{piid}",
                client.cid
            );
            if !client.is_subscribed(&deliver_topic) {
                continue;
            }
            client.send_publish(&deliver_topic, payload.as_bytes());
        }
    }

    /// 设备列表变化：向订阅了 `master/appMsg/devListChange` 的客户端发送 `<cid>/appMsg/devListChange`。
    fn notify_dev_list_change(&self, did: &str) {
        let payload = json!({ "devList": [did] }).to_string();
        let clients: Vec<ClientHandle> = mlock(&self.clients).values().cloned().collect();
        for client in clients {
            let deliver_topic = format!("{}/appMsg/devListChange", client.cid);
            if client.is_subscribed("master/appMsg/devListChange")
                && client.is_subscribed(&deliver_topic)
            {
                client.send_publish(&deliver_topic, payload.as_bytes());
            }
        }
    }
}

// ============================================================================
// 自签 PKI（rcgen）
// ============================================================================

struct MockPki {
    ca_pem: String,
    ca_der: CertificateDer<'static>,
    server_cert_der: CertificateDer<'static>,
    server_key_der: PrivateKeyDer<'static>,
    client_cert_pem: String,
    client_key_pem: String,
}

fn dn(common_name: &str, organization: &str) -> DistinguishedName {
    let mut dn = DistinguishedName::new();
    dn.push(DnType::CountryName, "CN");
    dn.push(DnType::OrganizationName, organization);
    dn.push(DnType::CommonName, common_name);
    dn
}

fn generate_pki() -> Result<MockPki, AdapterError> {
    let pki_err =
        |what: &str, e: rcgen::Error| AdapterError::Other(format!("mock PKI: {what}: {e}"));

    // CA
    let ca_key = KeyPair::generate().map_err(|e| pki_err("CA key", e))?;
    let mut ca_params = CertificateParams::default();
    ca_params.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
    ca_params.key_usages = vec![
        KeyUsagePurpose::KeyCertSign,
        KeyUsagePurpose::CrlSign,
        KeyUsagePurpose::DigitalSignature,
    ];
    ca_params.distinguished_name = dn("Dwell-Hub Mock Mijia CA", "Dwell-Hub Mock");
    let ca_cert = ca_params
        .self_signed(&ca_key)
        .map_err(|e| pki_err("CA cert", e))?;
    let ca_pem = ca_cert.pem();
    let ca_der = ca_cert.der().clone();
    let issuer = Issuer::new(ca_params, ca_key);

    // 服务端证书（SAN = 127.0.0.1；客户端不校主机名，但给出合法 SAN 更接近真实）
    let server_key = KeyPair::generate().map_err(|e| pki_err("server key", e))?;
    let mut server_params = CertificateParams::default();
    server_params.subject_alt_names = vec![SanType::IpAddress(IpAddr::V4(Ipv4Addr::LOCALHOST))];
    server_params.key_usages = vec![KeyUsagePurpose::DigitalSignature];
    server_params.extended_key_usages = vec![ExtendedKeyUsagePurpose::ServerAuth];
    server_params.distinguished_name = dn("dwell-mock-hub.local", "Dwell-Hub Mock Hub");
    let server_cert = server_params
        .signed_by(&server_key, &issuer)
        .map_err(|e| pki_err("server cert", e))?;
    let server_cert_der = server_cert.der().clone();
    let server_key_der = PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(server_key.serialize_der()));

    // 客户端证书（EKU clientAuth）
    let client_key = KeyPair::generate().map_err(|e| pki_err("client key", e))?;
    let mut client_params = CertificateParams::default();
    client_params.key_usages = vec![KeyUsagePurpose::DigitalSignature];
    client_params.extended_key_usages = vec![ExtendedKeyUsagePurpose::ClientAuth];
    client_params.distinguished_name = dn(MOCK_CLIENT_CERT_CN, "Mijia Device");
    let client_cert = client_params
        .signed_by(&client_key, &issuer)
        .map_err(|e| pki_err("client cert", e))?;
    let client_cert_pem = client_cert.pem();
    let client_key_pem = client_key.serialize_pem();

    Ok(MockPki {
        ca_pem,
        ca_der,
        server_cert_der,
        server_key_der,
        client_cert_pem,
        client_key_pem,
    })
}

fn build_server_tls(pki: &MockPki) -> Result<Arc<ServerConfig>, AdapterError> {
    let provider = crate::transport::crypto_provider();
    let mut roots = RootCertStore::empty();
    roots
        .add(pki.ca_der.clone())
        .map_err(|e| AdapterError::Other(format!("mock PKI: CA certificate rejected: {e}")))?;
    // 要求客户端证书（mTLS），并由我们的 CA 校链。
    let verifier = WebPkiClientVerifier::builder_with_provider(Arc::new(roots), provider.clone())
        .build()
        .map_err(|e| AdapterError::Other(format!("mock PKI: client verifier: {e}")))?;
    let config = ServerConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .map_err(|e| AdapterError::Other(format!("mock PKI: TLS versions: {e}")))?
        .with_client_cert_verifier(verifier)
        .with_single_cert(
            vec![pki.server_cert_der.clone()],
            pki.server_key_der.clone_key(),
        )
        .map_err(|e| AdapterError::Other(format!("mock PKI: server certificate: {e}")))?;
    Ok(Arc::new(config))
}

// ============================================================================
// 连接处理（最小 MQTT 5 broker）
// ============================================================================

async fn accept_loop(
    listener: TcpListener,
    acceptor: TlsAcceptor,
    state: Arc<BrokerState>,
    cancel: CancellationToken,
) {
    loop {
        tokio::select! {
            biased;
            _ = cancel.cancelled() => break,
            accepted = listener.accept() => {
                match accepted {
                    Ok((stream, peer)) => {
                        let _ = stream.set_nodelay(true);
                        let acceptor = acceptor.clone();
                        let state = state.clone();
                        let cancel = cancel.clone();
                        tokio::spawn(async move {
                            let tls = match tokio::time::timeout(TLS_HANDSHAKE_TIMEOUT, acceptor.accept(stream)).await {
                                Ok(Ok(tls)) => tls,
                                Ok(Err(e)) => {
                                    tracing::debug!(%peer, error = %e, "mock hub: TLS handshake failed");
                                    return;
                                }
                                Err(_) => {
                                    tracing::debug!(%peer, "mock hub: TLS handshake timed out");
                                    return;
                                }
                            };
                            let conn_id = state.next_conn_id.fetch_add(1, Ordering::Relaxed);
                            if let Err(e) = serve_connection(state, tls, cancel, conn_id).await {
                                tracing::debug!(%peer, error = %e, "mock hub: connection ended with error");
                            }
                        });
                    }
                    Err(e) => {
                        tracing::warn!(error = %e, "mock hub: accept failed");
                        tokio::time::sleep(Duration::from_millis(50)).await;
                    }
                }
            }
        }
    }
}

enum Flow {
    Continue,
    Close,
}

async fn serve_connection(
    state: Arc<BrokerState>,
    tls: tokio_rustls::server::TlsStream<TcpStream>,
    cancel: CancellationToken,
    conn_id: u64,
) -> std::io::Result<()> {
    let (mut reader, mut writer) = tokio::io::split(tls);
    let conn_cancel = cancel.child_token();

    // 1) CONNECT
    let first = match tokio::time::timeout(CONNECT_WAIT, read_packet(&mut reader)).await {
        Ok(Ok(Some(pkt))) => pkt,
        Ok(Ok(None)) => return Ok(()),
        Ok(Err(e)) => return Err(e),
        Err(_) => return Ok(()),
    };
    let (ptype, _flags, body) = first;
    if ptype != 1 {
        return Ok(());
    }
    let Some(cid) = parse_connect(&body) else {
        // UNACCEPTABLE_PROTOCOL_VERSION（仅支持 MQTT 5）
        let _ = writer.write_all(&[0x20, 0x03, 0x00, 0x84, 0x00]).await;
        let _ = writer.flush().await;
        return Ok(());
    };
    if cid.is_empty() {
        let _ = writer.write_all(&[0x20, 0x03, 0x00, 0x85, 0x00]).await; // client id not valid
        let _ = writer.flush().await;
        return Ok(());
    }

    let (out_tx, mut out_rx) = mpsc::unbounded_channel::<Vec<u8>>();
    let handle = ClientHandle {
        cid: cid.clone(),
        conn_id,
        out_tx: out_tx.clone(),
        subs: Arc::new(Mutex::new(Vec::new())),
        cancel: conn_cancel.clone(),
        next_pkid: Arc::new(AtomicU16::new(1)),
        inbound_qos2: Arc::new(Mutex::new(HashSet::new())),
    };
    // 同一 client id 重连：踢掉旧连接。
    if let Some(old) = mlock(&state.clients).insert(cid.clone(), handle.clone()) {
        old.cancel.cancel();
    }
    // CONNACK: session present = 0, reason code = 0 (Success), properties = 0
    let _ = out_tx.send(vec![0x20, 0x03, 0x00, 0x00, 0x00]);

    // 2) 写任务
    let writer_cancel = conn_cancel.clone();
    let mut writer_task = tokio::spawn(async move {
        loop {
            tokio::select! {
                biased;
                _ = writer_cancel.cancelled() => break,
                msg = out_rx.recv() => {
                    let Some(bytes) = msg else { break };
                    tracing::trace!(head = ?&bytes[..bytes.len().min(8)], len = bytes.len(), "mock hub: packet out");
                    if writer.write_all(&bytes).await.is_err() {
                        break;
                    }
                    if writer.flush().await.is_err() {
                        break;
                    }
                }
            }
        }
    });

    // 3) 读循环
    loop {
        let pkt = tokio::select! {
            biased;
            _ = conn_cancel.cancelled() => break,
            result = read_packet(&mut reader) => match result {
                Ok(Some(pkt)) => pkt,
                Ok(None) => break,
                Err(e) => {
                    tracing::debug!(error = %e, "mock hub: read error");
                    break;
                }
            },
        };
        match handle_client_packet(&state, &handle, pkt).await {
            Flow::Continue => {}
            Flow::Close => break,
        }
    }

    // 4) 清理：取消本连接 token、注销（仅当注册表里仍是本连接）、收尾写任务
    conn_cancel.cancel();
    {
        let mut clients = mlock(&state.clients);
        if clients.get(&cid).is_some_and(|c| c.conn_id == conn_id) {
            clients.remove(&cid);
        }
    }
    drop(out_tx);
    let _ = tokio::time::timeout(Duration::from_millis(200), &mut writer_task).await;
    if !writer_task.is_finished() {
        writer_task.abort();
    }
    Ok(())
}

async fn handle_client_packet(
    state: &Arc<BrokerState>,
    handle: &ClientHandle,
    packet: (u8, u8, Vec<u8>),
) -> Flow {
    let (ptype, flags, body) = packet;
    tracing::trace!(ptype, flags, len = body.len(), cid = %handle.cid, "mock hub: packet in");
    match ptype {
        3 => {
            // PUBLISH
            let Some(pub_in) = parse_publish(flags, &body) else {
                tracing::warn!("mock hub: malformed PUBLISH");
                return Flow::Close;
            };
            match pub_in.qos {
                1 => {
                    let _ = handle.out_tx.send(vec![
                        0x40,
                        0x02,
                        (pub_in.pkid >> 8) as u8,
                        pub_in.pkid as u8,
                    ]);
                }
                2 => {
                    let first_time = mlock(&handle.inbound_qos2).insert(pub_in.pkid);
                    let _ = handle.out_tx.send(vec![
                        0x50,
                        0x02,
                        (pub_in.pkid >> 8) as u8,
                        pub_in.pkid as u8,
                    ]);
                    if !first_time {
                        return Flow::Continue; // 重复包：只重发 PUBREC，不重复处理
                    }
                }
                _ => {}
            }
            if let Some(method) = pub_in.topic.strip_prefix("master/") {
                if !method.starts_with("appMsg/") {
                    handle_master_request(state, handle, method, &pub_in.payload);
                }
            }
            Flow::Continue
        }
        6 => {
            // PUBREL
            if let Some(pkid) = first_u16(&body) {
                mlock(&handle.inbound_qos2).remove(&pkid);
                let _ = handle
                    .out_tx
                    .send(vec![0x70, 0x02, (pkid >> 8) as u8, pkid as u8]);
            }
            Flow::Continue
        }
        5 => {
            // PUBREC（对 broker → client 的 QoS 2 发布）
            if let Some(pkid) = first_u16(&body) {
                let _ = handle
                    .out_tx
                    .send(vec![0x62, 0x02, (pkid >> 8) as u8, pkid as u8]);
            }
            Flow::Continue
        }
        4 | 7 => Flow::Continue, // PUBACK / PUBCOMP：本 broker 不重传，无需处理
        8 => {
            // SUBSCRIBE
            let Some((pkid, filters)) = parse_subscribe(&body) else {
                tracing::warn!("mock hub: malformed SUBSCRIBE");
                return Flow::Close;
            };
            {
                let mut subs = mlock(&handle.subs);
                for f in &filters {
                    if !subs.contains(f) {
                        subs.push(f.clone());
                    }
                }
            }
            let mut body = Vec::with_capacity(4 + filters.len());
            body.extend_from_slice(&pkid.to_be_bytes());
            body.push(0x00); // properties length
            body.extend(std::iter::repeat_n(0x02u8, filters.len())); // granted QoS 2
            let mut out = vec![0x90];
            encode_varint(body.len(), &mut out);
            out.extend_from_slice(&body);
            let _ = handle.out_tx.send(out);
            Flow::Continue
        }
        10 => {
            // UNSUBSCRIBE
            let mut cursor = Cursor::new(&body);
            let Some(pkid) = cursor.u16() else {
                return Flow::Continue;
            };
            let Some(props_len) = cursor.varint() else {
                return Flow::Continue;
            };
            if cursor.skip(props_len).is_none() {
                return Flow::Continue;
            }
            let mut removed = Vec::new();
            while !cursor.is_empty() {
                let Some(filter) = cursor.utf8() else { break };
                removed.push(filter);
            }
            {
                let mut subs = mlock(&handle.subs);
                subs.retain(|f| !removed.contains(f));
            }
            let mut body = Vec::with_capacity(3 + removed.len());
            body.extend_from_slice(&pkid.to_be_bytes());
            body.push(0x00); // properties length
            body.extend(std::iter::repeat_n(0x00u8, removed.len())); // 每条退订原因码 0x00 = Success
            let mut out = vec![0xB0];
            encode_varint(body.len(), &mut out);
            out.extend_from_slice(&body);
            let _ = handle.out_tx.send(out);
            Flow::Continue
        }
        12 => {
            // PINGREQ
            let _ = handle.out_tx.send(vec![0xD0, 0x00]);
            Flow::Continue
        }
        14 => Flow::Close, // DISCONNECT
        1 => Flow::Close,  // 重复 CONNECT 视为协议错误
        other => {
            tracing::debug!(ptype = other, "mock hub: ignoring MQTT packet type");
            Flow::Continue
        }
    }
}

fn first_u16(body: &[u8]) -> Option<u16> {
    if body.len() < 2 {
        return None;
    }
    Some(u16::from_be_bytes([body[0], body[1]]))
}

// ============================================================================
// MIPS 方法实现
// ============================================================================

struct HandlerOutcome {
    reply: Value,
    /// 回复发出后要推送的属性：(did, siid, piid, value)
    pushes: Vec<(String, u32, u32, Value)>,
}

impl HandlerOutcome {
    fn reply(value: Value) -> Self {
        Self {
            reply: value,
            pushes: Vec::new(),
        }
    }
}

fn error_reply(code: i64, message: impl Into<String>) -> Value {
    json!({ "error": { "code": code, "message": message.into() } })
}

fn handle_master_request(
    state: &Arc<BrokerState>,
    handle: &ClientHandle,
    method: &str,
    payload: &[u8],
) {
    let frame = match MipsFrame::decode(payload) {
        Ok(f) => f,
        Err(e) => {
            tracing::warn!(method, error = %e, "mock hub: dropping undecodable MIPS request frame");
            return;
        }
    };
    let Some(payload_text) = frame.payload else {
        tracing::warn!(method, "mock hub: request frame has no payload");
        return;
    };
    let request: Value = match serde_json::from_str(&payload_text) {
        Ok(v) => v,
        Err(e) => {
            tracing::warn!(method, error = %e, "mock hub: request payload is not valid JSON");
            return;
        }
    };
    let reply_topic = frame
        .ret_topic
        .filter(|t| !t.is_empty())
        .unwrap_or_else(|| format!("{}/reply", handle.cid));
    let request_id = frame.id;

    let injected_error = mlock(&state.errors).get(method).cloned();
    let delay_ms = mlock(&state.delays_ms).get(method).copied().unwrap_or(0);
    let outcome = match injected_error {
        Some((code, message)) => HandlerOutcome::reply(error_reply(code, message)),
        None => handle_method(state, method, &request),
    };

    let reply_frame = MipsFrame {
        id: request_id,
        from: None,
        ret_topic: None,
        payload: Some(outcome.reply.to_string()),
    };
    let reply_bytes = reply_frame.encode();
    if !handle.is_subscribed(&reply_topic) {
        tracing::warn!(%reply_topic, "mock hub: requester is not subscribed to its reply topic");
        return;
    }

    // 回复是发到 `<cid>/reply` 的 MQTT PUBLISH（QoS 2），payload 为 MIPS 回复帧字节。
    if delay_ms == 0 {
        handle.send_publish(&reply_topic, &reply_bytes);
        for (did, siid, piid, value) in outcome.pushes {
            state.push_property_to_subscribers(&did, siid, piid, &value);
        }
    } else {
        let handle = handle.clone();
        let state = state.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(delay_ms)).await;
            handle.send_publish(&reply_topic, &reply_bytes);
            for (did, siid, piid, value) in outcome.pushes {
                state.push_property_to_subscribers(&did, siid, piid, &value);
            }
        });
    }
}

fn handle_method(state: &Arc<BrokerState>, method: &str, request: &Value) -> HandlerOutcome {
    match method {
        "proxy/getDevList" => HandlerOutcome::reply(handle_get_dev_list(state, request)),
        "proxy/get" => HandlerOutcome::reply(handle_get(state, request)),
        "proxy/rpcReq" => handle_rpc_req(state, request),
        "proxy/getMijiaActionGroupList" => HandlerOutcome::reply(json!({ "result": [] })),
        "proxy/execMijiaActionGroup" => {
            let id = request.get("id").and_then(Value::as_str).unwrap_or("");
            if id.is_empty() {
                HandlerOutcome::reply(error_reply(
                    error_code::INVALID_ARGUMENT,
                    "proxy/execMijiaActionGroup requires a non-empty `id`",
                ))
            } else {
                HandlerOutcome::reply(json!({ "result": { "id": id, "code": 0 } }))
            }
        }
        other => HandlerOutcome::reply(error_reply(
            error_code::UNSUPPORTED,
            format!("mock hub: unknown method {other}"),
        )),
    }
}

fn handle_get_dev_list(state: &BrokerState, request: &Value) -> Value {
    let filter: Option<HashSet<String>> = request
        .get("filter")
        .and_then(|f| f.get("did"))
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(Value::as_str)
                .map(str::to_string)
                .collect()
        });
    let devices = mlock(&state.devices);
    let mut list = Map::new();
    for (did, d) in devices.iter() {
        if let Some(filter) = &filter {
            if !filter.contains(did) {
                continue;
            }
        }
        list.insert(
            did.clone(),
            json!({
                "name": d.name,
                "model": d.model,
                "urn": d.urn,
                "online": d.online,
                "specV2Access": d.spec_v2_access,
                "pushAvailable": d.push_available,
            }),
        );
    }
    json!({ "devList": Value::Object(list) })
}

fn handle_get(state: &BrokerState, request: &Value) -> Value {
    let did = request.get("did").and_then(Value::as_str).unwrap_or("");
    let siid = request
        .get("siid")
        .and_then(Value::as_u64)
        .and_then(|v| u32::try_from(v).ok());
    let piid = request
        .get("piid")
        .and_then(Value::as_u64)
        .and_then(|v| u32::try_from(v).ok());
    let (Some(siid), Some(piid)) = (siid, piid) else {
        return error_reply(
            error_code::INVALID_ARGUMENT,
            "proxy/get requires `did`, `siid`, `piid`",
        );
    };
    let devices = mlock(&state.devices);
    let Some(device) = devices.get(did) else {
        return error_reply(error_code::UNSUPPORTED, format!("unknown device {did}"));
    };
    if !device.spec_v2_access {
        return error_reply(
            error_code::UNSUPPORTED,
            format!("device {did} has specV2Access=false"),
        );
    }
    if !device.online {
        return error_reply(
            error_code::DEVICE_OFFLINE,
            format!("device {did} is offline"),
        );
    }
    match device.properties.get(&(siid, piid)) {
        Some(value) => json!({ "did": did, "siid": siid, "piid": piid, "value": value }),
        None => error_reply(
            error_code::INVALID_ARGUMENT,
            format!("device {did} has no property {siid}.{piid}"),
        ),
    }
}

fn handle_rpc_req(state: &Arc<BrokerState>, request: &Value) -> HandlerOutcome {
    let top_did = request.get("did").and_then(Value::as_str).unwrap_or("");
    let Some(rpc) = request.get("rpc") else {
        return HandlerOutcome::reply(error_reply(
            error_code::INVALID_ARGUMENT,
            "proxy/rpcReq requires `rpc`",
        ));
    };
    let rpc_method = rpc.get("method").and_then(Value::as_str).unwrap_or("");
    let params = rpc.get("params");
    match rpc_method {
        "set_properties" => {
            let Some(Value::Array(items)) = params else {
                return HandlerOutcome::reply(error_reply(
                    error_code::INVALID_ARGUMENT,
                    "set_properties requires `params` array",
                ));
            };
            let rpc_codes = mlock(&state.rpc_codes).clone();
            let mut results = Vec::with_capacity(items.len());
            let mut pushes = Vec::new();
            let mut devices = mlock(&state.devices);
            for item in items {
                let target_did = item.get("did").and_then(Value::as_str).unwrap_or(top_did);
                let siid = item
                    .get("siid")
                    .and_then(Value::as_u64)
                    .and_then(|v| u32::try_from(v).ok());
                let piid = item
                    .get("piid")
                    .and_then(Value::as_u64)
                    .and_then(|v| u32::try_from(v).ok());
                let (Some(siid), Some(piid), Some(value)) = (siid, piid, item.get("value")) else {
                    results
                        .push(json!({ "did": target_did, "code": error_code::INVALID_ARGUMENT }));
                    continue;
                };
                if let Some(code) = rpc_codes.get(target_did).copied() {
                    results.push(json!({ "did": target_did, "code": code }));
                    continue;
                }
                let Some(device) = devices.get_mut(target_did) else {
                    results.push(json!({ "did": target_did, "code": error_code::UNSUPPORTED }));
                    continue;
                };
                if !device.spec_v2_access {
                    results.push(json!({ "did": target_did, "code": error_code::UNSUPPORTED }));
                    continue;
                }
                if !device.online {
                    results.push(json!({ "did": target_did, "code": error_code::DEVICE_OFFLINE }));
                    continue;
                }
                device.properties.insert((siid, piid), value.clone());
                let push_available = device.push_available;
                mlock(&state.received).push((target_did.to_string(), siid, piid, value.clone()));
                results.push(json!({ "did": target_did, "code": 0 }));
                if push_available {
                    pushes.push((target_did.to_string(), siid, piid, value.clone()));
                }
            }
            HandlerOutcome {
                reply: json!({ "result": results }),
                pushes,
            }
        }
        "action" => {
            let target_did = params
                .and_then(|p| p.get("did"))
                .and_then(Value::as_str)
                .unwrap_or(top_did);
            let devices = mlock(&state.devices);
            match devices.get(target_did) {
                None => HandlerOutcome::reply(error_reply(
                    error_code::UNSUPPORTED,
                    format!("unknown device {target_did}"),
                )),
                Some(d) if !d.online => HandlerOutcome::reply(error_reply(
                    error_code::DEVICE_OFFLINE,
                    format!("device {target_did} is offline"),
                )),
                Some(d) if !d.spec_v2_access => HandlerOutcome::reply(error_reply(
                    error_code::UNSUPPORTED,
                    format!("device {target_did} has specV2Access=false"),
                )),
                Some(_) => HandlerOutcome::reply(json!({ "result": { "code": 0, "out": [] } })),
            }
        }
        other => HandlerOutcome::reply(error_reply(
            error_code::UNSUPPORTED,
            format!("mock hub: unsupported rpc method {other}"),
        )),
    }
}

// ============================================================================
// MQTT 5 线格式（最小子集）
// ============================================================================

struct Cursor<'a> {
    buf: &'a [u8],
    pos: usize,
}

impl<'a> Cursor<'a> {
    fn new(buf: &'a [u8]) -> Self {
        Self { buf, pos: 0 }
    }

    fn remaining(&self) -> &'a [u8] {
        &self.buf[self.pos.min(self.buf.len())..]
    }

    fn is_empty(&self) -> bool {
        self.pos >= self.buf.len()
    }

    fn take(&mut self, n: usize) -> Option<&'a [u8]> {
        let end = self.pos.checked_add(n)?;
        if end > self.buf.len() {
            return None;
        }
        let slice = &self.buf[self.pos..end];
        self.pos = end;
        Some(slice)
    }

    fn u8(&mut self) -> Option<u8> {
        self.take(1).map(|b| b[0])
    }

    fn u16(&mut self) -> Option<u16> {
        let b = self.take(2)?;
        Some(u16::from_be_bytes([b[0], b[1]]))
    }

    fn varint(&mut self) -> Option<usize> {
        let mut value = 0usize;
        let mut shift = 0u32;
        for _ in 0..4 {
            let b = self.u8()?;
            value |= ((b & 0x7F) as usize) << shift;
            if b & 0x80 == 0 {
                return Some(value);
            }
            shift += 7;
        }
        None
    }

    fn utf8(&mut self) -> Option<String> {
        let len = self.u16()? as usize;
        let bytes = self.take(len)?;
        String::from_utf8(bytes.to_vec()).ok()
    }

    fn skip(&mut self, n: usize) -> Option<()> {
        self.take(n).map(|_| ())
    }
}

async fn read_packet<R: AsyncRead + Unpin>(
    reader: &mut R,
) -> std::io::Result<Option<(u8, u8, Vec<u8>)>> {
    let first = match reader.read_u8().await {
        Ok(b) => b,
        Err(e) if e.kind() == std::io::ErrorKind::UnexpectedEof => return Ok(None),
        Err(e) => return Err(e),
    };
    let mut remaining: usize = 0;
    let mut shift: u32 = 0;
    for i in 0..4 {
        let b = reader.read_u8().await?;
        remaining |= ((b & 0x7F) as usize) << shift;
        if b & 0x80 == 0 {
            break;
        }
        if i == 3 {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                "malformed MQTT remaining length",
            ));
        }
        shift += 7;
    }
    if remaining > MAX_MQTT_PACKET {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "MQTT packet exceeds mock broker limit",
        ));
    }
    let mut body = vec![0u8; remaining];
    reader.read_exact(&mut body).await?;
    Ok(Some((first >> 4, first & 0x0F, body)))
}

fn encode_varint(mut value: usize, out: &mut Vec<u8>) {
    loop {
        let mut byte = (value % 128) as u8;
        value /= 128;
        if value > 0 {
            byte |= 0x80;
        }
        out.push(byte);
        if value == 0 {
            break;
        }
    }
}

fn encode_publish(topic: &str, payload: &[u8], qos: u8, pkid: u16) -> Vec<u8> {
    let topic_bytes = topic.as_bytes();
    let mut body = Vec::with_capacity(topic_bytes.len() + payload.len() + 8);
    body.extend_from_slice(&(topic_bytes.len() as u16).to_be_bytes());
    body.extend_from_slice(topic_bytes);
    if qos > 0 {
        body.extend_from_slice(&pkid.to_be_bytes());
    }
    body.push(0x00); // properties length = 0
    body.extend_from_slice(payload);
    let mut out = Vec::with_capacity(body.len() + 5);
    out.push(0x30 | ((qos & 0x03) << 1));
    encode_varint(body.len(), &mut out);
    out.extend_from_slice(&body);
    out
}

fn parse_connect(body: &[u8]) -> Option<String> {
    let mut c = Cursor::new(body);
    let proto = c.utf8()?;
    if proto != "MQTT" {
        return None;
    }
    let level = c.u8()?;
    if level != 5 {
        return None;
    }
    let _flags = c.u8()?;
    let _keepalive = c.u16()?;
    let props_len = c.varint()?;
    c.skip(props_len)?;
    let client_id = c.utf8()?;
    Some(client_id)
}

struct PublishIn {
    topic: String,
    qos: u8,
    pkid: u16,
    payload: Vec<u8>,
}

fn parse_publish(flags: u8, body: &[u8]) -> Option<PublishIn> {
    let mut c = Cursor::new(body);
    let topic = c.utf8()?;
    let qos = (flags >> 1) & 0x03;
    let pkid = if qos > 0 { c.u16()? } else { 0 };
    let props_len = c.varint()?;
    c.skip(props_len)?;
    let payload = c.remaining().to_vec();
    Some(PublishIn {
        topic,
        qos,
        pkid,
        payload,
    })
}

fn parse_subscribe(body: &[u8]) -> Option<(u16, Vec<String>)> {
    let mut c = Cursor::new(body);
    let pkid = c.u16()?;
    let props_len = c.varint()?;
    c.skip(props_len)?;
    let mut filters = Vec::new();
    while !c.is_empty() {
        let filter = c.utf8()?;
        let _options = c.u8()?;
        filters.push(filter);
    }
    Some((pkid, filters))
}

/// MQTT 主题过滤器匹配（`+` 单层通配，`#` 末尾多层通配）。
fn topic_matches(filter: &str, topic: &str) -> bool {
    let mut f = filter.split('/');
    let mut t = topic.split('/');
    loop {
        match (f.next(), t.next()) {
            (Some("#"), _) => return true,
            (Some(fp), Some(tp)) => {
                if fp != "+" && fp != tp {
                    return false;
                }
            }
            (None, None) => return true,
            (Some(_), None) | (None, Some(_)) => return false,
        }
    }
}

/// 保证 `AsyncWrite` 约束被使用（写任务里的泛型推断）。
#[allow(dead_code)]
fn _assert_write<W: AsyncWrite + Unpin>(_: &W) {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn topic_matching_wildcards() {
        assert!(topic_matches("a/b", "a/b"));
        assert!(!topic_matches("a/b", "a/c"));
        assert!(topic_matches("a/+/c", "a/b/c"));
        assert!(!topic_matches("a/+/c", "a/b/d"));
        assert!(!topic_matches("a/+", "a/b/c"));
        assert!(topic_matches("a/#", "a/b/c"));
        assert!(topic_matches("a/#", "a"));
        assert!(topic_matches("#", "anything/at/all"));
        assert!(topic_matches(
            "9000000000000001/#",
            "9000000000000001/reply"
        ));
        assert!(topic_matches(
            "master/appMsg/notify/iot/42/property/#",
            "master/appMsg/notify/iot/42/property/2.1"
        ));
        assert!(!topic_matches(
            "master/appMsg/notify/iot/42/property/#",
            "master/appMsg/notify/iot/43/property/2.1"
        ));
        assert!(topic_matches(
            "master/appMsg/notify/iot/42/property/2.1",
            "master/appMsg/notify/iot/42/property/2.1"
        ));
    }

    #[test]
    fn varint_roundtrip_and_packet_encode() {
        for n in [
            0usize,
            1,
            127,
            128,
            16383,
            16384,
            2097151,
            2097152,
            268_435_455,
        ] {
            let mut buf = Vec::new();
            encode_varint(n, &mut buf);
            let mut c = Cursor::new(&buf);
            assert_eq!(c.varint(), Some(n), "n={n}");
            assert!(c.is_empty());
        }
        let bytes = encode_publish("t/x", b"hi", 2, 7);
        // 0x34 = PUBLISH | QoS2；remaining len = 2(topic len)+3(topic)+2(pkid)+1(props len)+2(payload) = 10
        assert_eq!(&bytes[..2], &[0x34, 10]);
        assert_eq!(&bytes[2..4], &[0x00, 0x03]);
        assert_eq!(&bytes[4..7], b"t/x");
        assert_eq!(&bytes[7..9], &[0x00, 0x07]);
        assert_eq!(bytes[9], 0x00);
        assert_eq!(&bytes[10..], b"hi");
        assert_eq!(bytes.len(), 12);
    }

    #[test]
    fn parse_connect_extracts_client_id() {
        // MQTT5 CONNECT：protocol name, level 5, flags 0x02 (clean start), keepalive 60, props len 0, client id "cid-1"
        let mut body = Vec::new();
        body.extend_from_slice(&[0x00, 0x04]);
        body.extend_from_slice(b"MQTT");
        body.push(5);
        body.push(0x02);
        body.extend_from_slice(&[0x00, 0x3C]);
        body.push(0x00);
        body.extend_from_slice(&[0x00, 0x05]);
        body.extend_from_slice(b"cid-1");
        assert_eq!(parse_connect(&body).as_deref(), Some("cid-1"));
        // 非 MQTT5 拒绝
        body[6] = 4;
        assert_eq!(parse_connect(&body), None);
        // 截断不 panic
        assert_eq!(parse_connect(&body[..5]), None);
        assert_eq!(parse_connect(&[]), None);
    }

    #[test]
    fn parse_publish_and_subscribe() {
        let pkt = encode_publish("master/proxy/get", b"{}", 2, 99);
        let ptype = pkt[0] >> 4;
        assert_eq!(ptype, 3);
        let flags = pkt[0] & 0x0F;
        // 解出 remaining length
        let mut c = Cursor::new(&pkt[1..]);
        let len = c.varint().unwrap();
        let body = &pkt[1 + (pkt.len() - 1 - len)..];
        let parsed = parse_publish(flags, body).unwrap();
        assert_eq!(parsed.topic, "master/proxy/get");
        assert_eq!(parsed.qos, 2);
        assert_eq!(parsed.pkid, 99);
        assert_eq!(parsed.payload, b"{}");

        // SUBSCRIBE: pkid 3, props 0, filter "a/#" qos2, filter "b/+" qos1
        let mut body = vec![0x00, 0x03, 0x00];
        body.extend_from_slice(&[0x00, 0x03]);
        body.extend_from_slice(b"a/#");
        body.push(0x02);
        body.extend_from_slice(&[0x00, 0x03]);
        body.extend_from_slice(b"b/+");
        body.push(0x01);
        let (pkid, filters) = parse_subscribe(&body).unwrap();
        assert_eq!(pkid, 3);
        assert_eq!(filters, vec!["a/#".to_string(), "b/+".to_string()]);
        assert!(parse_subscribe(&body[..4]).is_none());
    }

    #[test]
    fn cursor_rejects_out_of_bounds_without_panic() {
        let mut c = Cursor::new(&[0x00, 0x05, b'a']);
        assert_eq!(c.utf8(), None);
        let mut c = Cursor::new(&[0x80, 0x80, 0x80, 0x80, 0x01]);
        assert_eq!(c.varint(), None);
        let mut c = Cursor::new(&[0xFF, 0xFF, 0xFF, 0xFF]);
        assert_eq!(c.varint(), None);
    }
}
