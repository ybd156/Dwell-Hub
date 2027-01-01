//! 小米中枢网关（MIPS 本地协议）适配器：实现 [`dwell_core::Adapter`]。
//!
//! 架构（详见 README）：
//! - `run()` 维持一条到中枢的 mTLS MQTT 5 长连接：连接 → 订阅 `<cid>/#` 与
//!   `master/appMsg/devListChange` → `proxy/getDevList` → 为 `pushAvailable` 设备订阅属性推送 →
//!   进入泵循环（回复路由到 oneshot，推送转成 [`AdapterEvent`]）。断线后按 0s、6s 起倍增封顶 60s 重连。
//! - `command()` 按 [`DeviceProfile`] 把统一能力映射为 `(siid, piid)` 并做值变换，再经 `proxy/rpcReq`
//!   的 `set_properties` 下发；校验连接状态、在线状态、`specV2Access`、值域与类型。
//! - 所有请求以随机 u32 帧 id 关联到 `oneshot`，统一受 `request_timeout` 约束。

use std::collections::{HashMap, HashSet};
use std::fmt;
use std::net::Ipv4Addr;
use std::sync::atomic::{AtomicI64, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, RwLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use async_trait::async_trait;
use dwell_core::{
    Adapter, AdapterError, AdapterEvent, AdapterHealth, Device, DeviceCommand, DeviceId,
    DeviceType, Eco, PropertyPatch,
};
use serde_json::{json, Map, Value};
use tokio::sync::{mpsc, oneshot};
use tokio::task::{JoinHandle, JoinSet};
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;

use crate::discovery::{discover_hubs, DiscoveredHub};
use crate::cloud::{CloudClient, XiaomiCloudConfig};
use crate::frame::{MipsFrame, RequestIdGen, MAX_FRAME_LEN};
use crate::profile::{builtin_profiles, DeviceProfile, ValueTransform};
use crate::transport::{Connection, ConnectionFactory, MqttSink, MtlsFactory};

/// `Device.proto` 标识。
pub const PROTO: &str = "mips";
/// 统一 DeviceId 前缀：`mijia:<did>`。
pub const DEVICE_ID_PREFIX: &str = "mijia:";
/// 中枢 MQTT 默认端口（SRV 通常为 8883）。
pub const DEFAULT_HUB_PORT: u16 = 8883;

/// 单设备属性读取的最小间隔（同一设备的 `proxy/get` 串行，≥0.1s）。
const MIN_READ_INTERVAL: Duration = Duration::from_millis(100);
/// 重连后延迟约 3s 再做全量 `getDevList`。
const RECONNECT_REREAD_DELAY: Duration = Duration::from_secs(3);
/// 首次重连延迟为 0s，之后从 6s 起倍增，封顶 60s。
const BACKOFF_BASE_SECS: u64 = 6;
const BACKOFF_CAP_SECS: u64 = 60;
/// 重连退避的指数上限（6 << 4 = 96 → 封顶 60）。
const BACKOFF_MAX_DOUBLINGS: u32 = 4;

/// 关闭时等待 DISCONNECT 与泵任务退出的上限（保证 `run` 在 1s 内返回）。
const SHUTDOWN_DISCONNECT_WAIT: Duration = Duration::from_millis(300);
const SHUTDOWN_PUMP_WAIT: Duration = Duration::from_millis(200);

/// 中枢/设备返回的错误码约定。
///
/// `// UNVERIFIED:` 这些数值是公开集成资料里常见的 MIoT 错误码约定，尚未在真实中枢上核对；
/// 若真机返回的 code 不同，只会落入 `AdapterError::Other`（消息里保留原始 code），不会误判。
pub mod error_code {
    /// 参数不合法 / 值越界。
    pub const INVALID_ARGUMENT: i64 = -7041;
    /// 设备离线。
    pub const DEVICE_OFFLINE: i64 = -7043;
    /// 设备不支持该操作。
    pub const UNSUPPORTED: i64 = -7044;
    /// 设备响应超时。
    pub const DEVICE_TIMEOUT: i64 = -7045;
    /// 无权限。
    pub const FORBIDDEN: i64 = -7046;
    /// 参考客户端对“请求无回复”使用的错误码。
    pub const REQUEST_TIMEOUT: i64 = -10006;
}

/// 小米中枢凭据。`Debug` 输出对证书/私钥脱敏。
///
/// - `uid`：小米账号 uid；
/// - `virtual_did`：持久化的随机 64 位客户端 id（十进制字符串），同时用作 MQTT client id 与证书 CN 的
///   `sha1(virtual_did)` 部分；
/// - `group_id`：云端 home 的 group_id（十六进制字符串），用于在 mDNS 发现结果中匹配中枢；
/// - `client_cert_pem` / `client_key_pem`：由小米云 `get_central_cert` 签发的客户端证书与私钥 PEM；
/// - `ca_pem`：Mijia CA PEM（信任根）；
/// - `hub_ip`：为 `None` 时 `connect` 会先用 mDNS 发现匹配 `group_id` 的 primary 中枢；
/// - `hub_port`：为 `0` 时使用发现到的 SRV 端口，若直接给了 `hub_ip` 则用 8883。
#[derive(Clone)]
pub struct XiaomiCredentials {
    pub uid: String,
    pub virtual_did: String,
    pub group_id: String,
    pub client_cert_pem: String,
    pub client_key_pem: String,
    pub ca_pem: String,
    pub hub_ip: Option<Ipv4Addr>,
    pub hub_port: u16,
}

impl fmt::Debug for XiaomiCredentials {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("XiaomiCredentials")
            .field("uid", &self.uid)
            .field("virtual_did", &self.virtual_did)
            .field("group_id", &self.group_id)
            .field(
                "client_cert_pem",
                &format_args!("<redacted: {} bytes>", self.client_cert_pem.len()),
            )
            .field(
                "client_key_pem",
                &format_args!("<redacted: {} bytes>", self.client_key_pem.len()),
            )
            .field(
                "ca_pem",
                &format_args!("<redacted: {} bytes>", self.ca_pem.len()),
            )
            .field("hub_ip", &self.hub_ip)
            .field("hub_port", &self.hub_port)
            .finish()
    }
}

/// 云端模式下的设备种子：没有本地中枢时，用米家云返回的设备清单建立统一设备。
#[derive(Debug, Clone)]
pub struct XiaomiCloudDevice {
    pub did: String,
    pub name: String,
    pub model: Option<String>,
    /// 云端下发的局域网 IP（部分 Wi-Fi 设备有值）。
    pub ip: Option<String>,
    /// 云端下发的 miIO token（仅 Wi-Fi 设备有值，Mesh/蓝牙为空）。
    pub token: Option<String>,
}

/// 适配器配置。
#[derive(Debug, Clone)]
pub struct XiaomiConfig {
    pub credentials: XiaomiCredentials,
    pub profiles: Vec<DeviceProfile>,
    pub home_id: String,
    pub request_timeout: Duration,
    /// 云端兜底（可选）：未配置时 `specV2Access=false` 的设备保持只读。
    pub cloud: Option<XiaomiCloudConfig>,
    /// did → (房间 id, 房间名)，来自小米 gethome 的 roomlist。
    pub rooms: HashMap<String, (String, String)>,
    /// 未找到本地中枢时用于云端模式的设备清单；为空则仍要求本地中枢。
    pub cloud_devices: Vec<XiaomiCloudDevice>,
}

impl XiaomiConfig {
    /// 使用内置 profiles，`home_id = "default"`，`request_timeout = 10s`。
    pub fn new(credentials: XiaomiCredentials) -> Self {
        Self {
            credentials,
            profiles: builtin_profiles(),
            home_id: "default".to_string(),
            request_timeout: Duration::from_secs(10),
            cloud: None,
            rooms: HashMap::new(),
            cloud_devices: Vec::new(),
        }
    }

    /// 按 MIoT model 查找 profile。
    pub fn profile_for(&self, model: &str) -> Option<&DeviceProfile> {
        self.profiles.iter().find(|p| p.model == model)
    }
}

/// 缓存的一台设备：统一设备对象 + 中枢元数据。
#[derive(Debug, Clone)]
struct CachedDevice {
    device: Device,
    spec_v2_access: bool,
    push_available: bool,
}

/// 当前会话的连接句柄（仅当 MQTT 会话建立并完成订阅后存在）。
struct Link {
    sink: Arc<dyn MqttSink>,
    #[allow(dead_code)]
    session: u64,
}

/// 适配器与后台任务共享的状态。
struct Shared {
    creds: XiaomiCredentials,
    profiles: Vec<DeviceProfile>,
    home_id: String,
    request_timeout: Duration,
    cloud: Option<CloudClient>,
    cloud_only: bool,
    cloud_devices: Vec<XiaomiCloudDevice>,
    /// 可局域网直连的 Wi-Fi 设备：did → miIO 客户端。
    miio: HashMap<String, Arc<crate::miio::MiioClient>>,
    rooms: HashMap<String, (String, String)>,
    hub_ip: Ipv4Addr,
    hub_port: u16,
    gateway_id: Option<String>,
    factory: Option<Arc<dyn ConnectionFactory>>,
    reply_topic: String,
    ids: Mutex<RequestIdGen>,
    pending: Mutex<HashMap<u32, oneshot::Sender<Result<Value, AdapterError>>>>,
    link: RwLock<Option<Arc<Link>>>,
    health: Mutex<AdapterHealth>,
    devices: Mutex<HashMap<String, CachedDevice>>,
    /// 当前会话已成功订阅属性推送的设备 did 集合（clean start，每次会话清空）。
    push_subs: Mutex<HashSet<String>>,
    /// 每台设备上一次 `proxy/get` 的完成时刻（串行 + 间隔控制）。
    read_gates: Mutex<HashMap<String, Arc<tokio::sync::Mutex<Option<Instant>>>>>,
    rpc_seq: AtomicU64,
    session_seq: AtomicU64,
    last_seen_ms: AtomicI64,
}

/// 判断设备信息服务返回值是否像真实固件版本号：非空、短、可打印、且至少含一位数字。
/// 用于过滤中枢对不支持该服务的型号返回的占位串（如 `"hello"`）。
fn valid_firmware(v: &Value) -> Option<String> {
    let s = v.as_str()?.trim();
    if s.is_empty() || s.len() > 64 || !s.chars().any(|c| c.is_ascii_digit()) {
        return None;
    }
    if !s.chars().all(|c| c.is_ascii_graphic()) {
        return None;
    }
    Some(s.to_string())
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn read_lock<T>(m: &RwLock<T>) -> std::sync::RwLockReadGuard<'_, T> {
    m.read().unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

/// `did` → 统一 DeviceId `mijia:<did>`。
pub fn device_id_for(did: &str) -> String {
    format!("{DEVICE_ID_PREFIX}{did}")
}

/// `mijia:<did>` → `did`；非 mijia 设备返回 `None`。
pub fn did_from_device_id(device_id: &str) -> Option<&str> {
    device_id
        .strip_prefix(DEVICE_ID_PREFIX)
        .filter(|s| !s.is_empty())
}

fn raw_property_key(siid: u32, piid: u32) -> String {
    format!("mip.{siid}.{piid}")
}

pub(crate) fn parse_code(v: &Value) -> Option<i64> {
    match v {
        Value::Number(n) => n.as_i64(),
        Value::String(s) => s.trim().parse::<i64>().ok(),
        _ => None,
    }
}

/// 中枢 MIPS 的 `proxy/rpcReq` 结果码：0 与 1 都表示成功。
/// 参考 xiaomi_home `set_prop_async`：`rc in [0, 1]` 即成功。
/// 真机实测写台灯亮度返回 `{"code":1,"did":...}`，若按 `!= 0` 判失败会误报 AdapterError。
fn rpc_success_code(code: i64) -> bool {
    code == 0 || code == 1
}

/// 把错误码映射为 [`AdapterError`]（`// UNVERIFIED:` 见 [`error_code`]）。
pub(crate) fn map_error_code(code: Option<i64>, context: &str) -> AdapterError {
    match code {
        Some(error_code::INVALID_ARGUMENT) => AdapterError::Invalid(context.to_string()),
        Some(error_code::DEVICE_OFFLINE) => AdapterError::Offline(context.to_string()),
        Some(error_code::UNSUPPORTED) => AdapterError::Unsupported(context.to_string()),
        Some(error_code::DEVICE_TIMEOUT) | Some(error_code::REQUEST_TIMEOUT) => {
            AdapterError::Timeout(context.to_string())
        }
        Some(error_code::FORBIDDEN) => AdapterError::Auth(context.to_string()),
        other => AdapterError::Other(format!("{context} (code {other:?})")),
    }
}

/// 解析 `{"error":{"code","message"}}`。
fn map_hub_error(method: &str, error: &Value) -> AdapterError {
    let code = error.get("code").and_then(parse_code);
    let message = error
        .get("message")
        .and_then(Value::as_str)
        .unwrap_or("(no message)");
    map_error_code(code, &format!("hub rejected {method}: {message}"))
}

/// 重连退避：第一次 0s，之后 6s、12s、24s、48s、60s、60s…
struct Backoff {
    attempt: u32,
}

impl Backoff {
    fn new() -> Self {
        Self { attempt: 0 }
    }

    fn reset(&mut self) {
        self.attempt = 0;
    }

    fn next_delay(&mut self) -> Duration {
        let secs = match self.attempt {
            0 => 0,
            n => {
                let doublings = (n - 1).min(BACKOFF_MAX_DOUBLINGS);
                (BACKOFF_BASE_SECS << doublings).min(BACKOFF_CAP_SECS)
            }
        };
        self.attempt = self.attempt.saturating_add(1);
        Duration::from_secs(secs)
    }
}

/// 小米中枢适配器。实现 [`dwell_core::Adapter`]。
pub struct XiaomiAdapter {
    shared: Arc<Shared>,
}

impl fmt::Debug for XiaomiAdapter {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("XiaomiAdapter")
            .field("hub_ip", &self.shared.hub_ip)
            .field("hub_port", &self.shared.hub_port)
            .field("client_id", &self.shared.creds.virtual_did)
            .finish_non_exhaustive()
    }
}

impl XiaomiAdapter {
    /// 建立适配器（不立即打开网络连接；网络连接由 [`Adapter::run`] 建立并维持重连）。
    ///
    /// - `hub_ip` 为 `None` 时先做 mDNS 发现（约 3s 超时），选择 `group_id` 匹配、`role == 1` 且
    ///   `suite_mqtt == true` 的中枢；
    /// - 证书/私钥/CA PEM 在这里解析校验，非法时返回 [`AdapterError::Auth`]。
    pub async fn connect(cfg: XiaomiConfig) -> Result<Self, AdapterError> {
        let creds = cfg.credentials.clone();
        if creds.virtual_did.trim().is_empty() {
            return Err(AdapterError::Auth("virtual_did is empty".to_string()));
        }
        match resolve_hub(&creds).await {
            Ok((ip, port, gateway_id)) => {
                // 网关可能由 mDNS/缓存发现但当前网络不可达：快速探测一下，不可达且有云端设备时退回云端模式。
                let reachable = tokio::time::timeout(
                    Duration::from_millis(1500),
                    tokio::net::TcpStream::connect((ip, port)),
                )
                .await
                .map(|r| r.is_ok())
                .unwrap_or(false);
                if !reachable && cfg.cloud.is_some() && !cfg.cloud_devices.is_empty() {
                    tracing::info!(%ip, port, devices = cfg.cloud_devices.len(), "小米中枢网关不可达，改用米家云端模式");
                    return Ok(Self::with_factory(cfg, Ipv4Addr::UNSPECIFIED, 0, None, None));
                }
                let factory = MtlsFactory::new(
                    &ip.to_string(),
                    port,
                    &creds.virtual_did,
                    &creds.ca_pem,
                    &creds.client_cert_pem,
                    &creds.client_key_pem,
                )
                .map_err(AdapterError::from)?;
                Ok(Self::with_factory(
                    cfg,
                    ip,
                    port,
                    gateway_id,
                    Some(Arc::new(factory)),
                ))
            }
            Err(e) => {
                // 没找到本地中枢时不强求：只要配置了米家云兜底，就以纯云端模式运行。
                if cfg.cloud.is_some() && !cfg.cloud_devices.is_empty() {
                    tracing::info!(error = %e, devices = cfg.cloud_devices.len(), "未发现小米中枢网关，改用米家云端模式");
                    Ok(Self::with_factory(cfg, Ipv4Addr::UNSPECIFIED, 0, None, None))
                } else {
                    Err(e)
                }
            }
        }
    }

    fn with_factory(
        cfg: XiaomiConfig,
        hub_ip: Ipv4Addr,
        hub_port: u16,
        gateway_id: Option<String>,
        factory: Option<Arc<dyn ConnectionFactory>>,
    ) -> Self {
        let reply_topic = format!("{}/reply", cfg.credentials.virtual_did);
        let mut health = AdapterHealth::new(Eco::Mijia, false);
        health.detail = Some("not started".to_string());
        health.gateway_id = gateway_id.clone();
        let request_timeout = if cfg.request_timeout.is_zero() {
            Duration::from_secs(10)
        } else {
            cfg.request_timeout
        };
        let cloud = match &cfg.cloud {
            Some(c) => match CloudClient::new(c, request_timeout) {
                Ok(c) => Some(c),
                Err(e) => {
                    tracing::warn!(error = %e, "xiaomi cloud fallback disabled: cannot build client");
                    None
                }
            },
            None => None,
        };
        let cloud_only = factory.is_none();
        let miio = {
            let mut seeds = HashMap::new();
            for d in &cfg.cloud_devices {
                let model = d.model.as_deref().unwrap_or("");
                // 中枢网关、电视走各自协议，不尝试 miIO UDP；其余有 IPv4 + token 的 Wi-Fi 设备直连。
                if model.starts_with("xiaomi.gateway") || model.starts_with("lumi.gateway") || model.starts_with("xiaomi.tv") {
                    continue;
                }
                if d.ip.is_some() && d.token.is_some() {
                    seeds.insert(
                        d.did.clone(),
                        crate::miio::MiioSeed { ip: d.ip.clone(), token: d.token.clone() },
                    );
                }
            }
            crate::miio::build_clients(&seeds)
        };
        let shared = Shared {
            creds: cfg.credentials,
            profiles: cfg.profiles,
            home_id: cfg.home_id,
            request_timeout,
            cloud,
            cloud_only,
            cloud_devices: cfg.cloud_devices,
            miio,
            rooms: cfg.rooms,
            hub_ip,
            hub_port,
            gateway_id,
            factory,
            reply_topic,
            ids: Mutex::new(RequestIdGen::random()),
            pending: Mutex::new(HashMap::new()),
            link: RwLock::new(None),
            health: Mutex::new(health),
            devices: Mutex::new(HashMap::new()),
            push_subs: Mutex::new(HashSet::new()),
            read_gates: Mutex::new(HashMap::new()),
            rpc_seq: AtomicU64::new(1),
            session_seq: AtomicU64::new(0),
            last_seen_ms: AtomicI64::new(0),
        };
        Self {
            shared: Arc::new(shared),
        }
    }

    /// 当前健康状态快照。
    pub fn health(&self) -> AdapterHealth {
        self.shared.health_snapshot()
    }

    /// 实际使用的 `(hub_ip, hub_port)`。
    pub fn hub_endpoint(&self) -> (Ipv4Addr, u16) {
        (self.shared.hub_ip, self.shared.hub_port)
    }

    /// 读取中枢本地场景列表（`proxy/getMijiaActionGroupList`）。
    pub async fn scenes(&self) -> Result<Vec<Value>, AdapterError> {
        let reply = self
            .shared
            .request("proxy/getMijiaActionGroupList", json!({}))
            .await?;
        match reply.get("result") {
            Some(Value::Array(list)) => Ok(list.clone()),
            Some(other) => Ok(vec![other.clone()]),
            None => Err(AdapterError::Protocol(
                "getMijiaActionGroupList reply missing result".to_string(),
            )),
        }
    }

    /// 执行中枢本地场景（`proxy/execMijiaActionGroup`）。
    pub async fn exec_scene(&self, scene_id: &str) -> Result<Value, AdapterError> {
        if scene_id.is_empty() {
            return Err(AdapterError::Invalid("scene id is empty".to_string()));
        }
        self.shared
            .request("proxy/execMijiaActionGroup", json!({ "id": scene_id }))
            .await
    }
}

/// 解析中枢地址：优先 `hub_ip`，否则 mDNS 发现。
async fn resolve_hub(
    creds: &XiaomiCredentials,
) -> Result<(Ipv4Addr, u16, Option<String>), AdapterError> {
    if let Some(ip) = creds.hub_ip {
        let port = if creds.hub_port == 0 {
            DEFAULT_HUB_PORT
        } else {
            creds.hub_port
        };
        return Ok((ip, port, None));
    }
    let hubs = discover_hubs(Duration::from_secs(3))
        .await
        .map_err(|e| AdapterError::NotConnected(format!("mDNS discovery failed: {e}")))?;
    let hub = pick_hub(&hubs, &creds.group_id).ok_or_else(|| {
        AdapterError::NotConnected(format!(
            "no primary hub with the MQTT suite found for group_id {}",
            creds.group_id
        ))
    })?;
    let ip = *hub.addrs.first().ok_or_else(|| {
        AdapterError::NotConnected("discovered hub has no IPv4 address".to_string())
    })?;
    let port = if creds.hub_port != 0 {
        creds.hub_port
    } else {
        hub.port
    };
    Ok((ip, port, Some(hub.hub_did.clone())))
}

/// 从发现结果中选择可连接且 `group_id` 匹配的中枢（`is_connectable` 已要求 role==1 且 suite_mqtt）。
pub(crate) fn pick_hub<'a>(hubs: &'a [DiscoveredHub], group_id: &str) -> Option<&'a DiscoveredHub> {
    hubs.iter()
        .find(|h| h.is_connectable() && h.group_id == group_id)
}

#[async_trait]
impl Adapter for XiaomiAdapter {
    fn eco(&self) -> Eco {
        Eco::Mijia
    }

    async fn run(
        &self,
        events: mpsc::Sender<AdapterEvent>,
        shutdown: CancellationToken,
    ) -> Result<(), AdapterError> {
        self.shared.clone().run_loop(events, shutdown).await
    }

    async fn command(&self, cmd: DeviceCommand) -> Result<(), AdapterError> {
        self.shared.command(cmd).await
    }

    fn update_cloud_token(&self, access_token: String, refresh_token: Option<String>) {
        if let Some(cloud) = &self.shared.cloud {
            cloud.update_token(access_token, refresh_token);
        }
    }
}

impl Shared {
    fn touch(&self) {
        self.last_seen_ms.store(now_ms(), Ordering::Relaxed);
    }

    fn health_snapshot(&self) -> AdapterHealth {
        let mut h = lock(&self.health).clone();
        h.last_seen_at = self.last_seen_ms.load(Ordering::Relaxed);
        h
    }

    fn set_health(&self, connected: bool, detail: Option<String>) {
        let mut h = lock(&self.health);
        h.connected = connected;
        h.detail = detail;
        h.gateway_id = self.gateway_id.clone();
        if connected {
            let ts = now_ms();
            h.last_seen_at = ts;
            self.last_seen_ms.store(ts, Ordering::Relaxed);
        }
    }

    fn current_link(&self) -> Option<Arc<Link>> {
        read_lock(&self.link).clone()
    }

    fn set_link(&self, link: Option<Arc<Link>>) {
        *self.link.write().unwrap_or_else(|p| p.into_inner()) = link;
    }

    fn clear_link_if_session(&self, session: u64) {
        let mut guard = self.link.write().unwrap_or_else(|p| p.into_inner());
        if guard.as_ref().is_some_and(|l| l.session == session) {
            *guard = None;
        }
    }

    fn fail_all_pending(&self, reason: impl Fn() -> AdapterError) {
        let pending: Vec<oneshot::Sender<Result<Value, AdapterError>>> = {
            let mut map = lock(&self.pending);
            map.drain().map(|(_, tx)| tx).collect()
        };
        for tx in pending {
            let _ = tx.send(Err(reason()));
        }
    }

    fn profile_for(&self, model: &str) -> Option<&DeviceProfile> {
        self.profiles.iter().find(|p| p.model == model)
    }

    fn read_gate(&self, did: &str) -> Arc<tokio::sync::Mutex<Option<Instant>>> {
        lock(&self.read_gates)
            .entry(did.to_string())
            .or_insert_with(|| Arc::new(tokio::sync::Mutex::new(None)))
            .clone()
    }

    // ------------------------------------------------------------------
    // 请求/回复
    // ------------------------------------------------------------------

    /// 发送 `master/<method>` 请求并等待同一帧 id 的回复（受 `request_timeout` 约束）。
    async fn request(&self, method: &str, payload: Value) -> Result<Value, AdapterError> {
        let link = self
            .current_link()
            .ok_or_else(|| AdapterError::NotConnected("not connected to the hub".to_string()))?;
        let id = lock(&self.ids).next_id();
        let payload_text = serde_json::to_string(&payload).map_err(|e| {
            AdapterError::Invalid(format!("cannot serialize {method} payload: {e}"))
        })?;
        let bytes = MipsFrame::request(id, self.reply_topic.clone(), payload_text).encode();
        if bytes.len() > MAX_FRAME_LEN {
            return Err(AdapterError::Invalid(format!(
                "{method} request exceeds the maximum frame size of {MAX_FRAME_LEN} bytes"
            )));
        }

        let (tx, rx) = oneshot::channel();
        lock(&self.pending).insert(id, tx);
        // 无论正常返回、超时还是被取消，离开作用域时都清理 pending 条目。
        let _guard = PendingGuard { shared: self, id };

        let deadline = Instant::now() + self.request_timeout;
        let topic = format!("master/{method}");
        match tokio::time::timeout_at(deadline, link.sink.publish(&topic, bytes)).await {
            Ok(Ok(())) => {}
            Ok(Err(e)) => {
                return Err(AdapterError::NotConnected(format!(
                    "publishing {method} failed: {e}"
                )));
            }
            Err(_) => {
                return Err(AdapterError::Timeout(format!(
                    "{method}: publish timed out after {:?}",
                    self.request_timeout
                )));
            }
        }

        match tokio::time::timeout_at(deadline, rx).await {
            Ok(Ok(result)) => result,
            Ok(Err(_)) => Err(AdapterError::NotConnected(format!(
                "{method}: connection closed while waiting for reply"
            ))),
            Err(_) => Err(AdapterError::Timeout(format!(
                "{method}: no reply within {:?}",
                self.request_timeout
            ))),
        }
    }

    fn handle_reply(&self, frame: MipsFrame) {
        let id = frame.id;
        let result = match frame.payload {
            Some(text) => match serde_json::from_str::<Value>(&text) {
                Ok(Value::Object(map)) => match map.get("error") {
                    Some(err) => Err(map_hub_error("request", err)),
                    None => Ok(Value::Object(map)),
                },
                Ok(other) => Ok(other),
                Err(e) => Err(AdapterError::Protocol(format!(
                    "reply payload for id {id} is not valid JSON: {e}"
                ))),
            },
            None => Err(AdapterError::Protocol(format!(
                "reply frame id {id} carries no payload"
            ))),
        };
        match lock(&self.pending).remove(&id) {
            Some(tx) => {
                let _ = tx.send(result);
            }
            None => tracing::debug!(id, "reply for unknown or expired request id"),
        }
    }

    async fn subscribe_with_timeout(
        &self,
        sink: &Arc<dyn MqttSink>,
        topic: &str,
    ) -> Result<(), AdapterError> {
        match tokio::time::timeout(self.request_timeout, sink.subscribe(topic)).await {
            Ok(Ok(())) => Ok(()),
            Ok(Err(e)) => Err(AdapterError::NotConnected(format!(
                "subscribe {topic} failed: {e}"
            ))),
            Err(_) => Err(AdapterError::Timeout(format!(
                "subscribe {topic} timed out after {:?}",
                self.request_timeout
            ))),
        }
    }

    // ------------------------------------------------------------------
    // 运行循环
    // ------------------------------------------------------------------

    async fn run_loop(
        self: Arc<Self>,
        events: mpsc::Sender<AdapterEvent>,
        shutdown: CancellationToken,
    ) -> Result<(), AdapterError> {
        if self.cloud_only {
            return self.clone().run_cloud_only(events, shutdown).await;
        }
        let factory = self
            .factory
            .as_ref()
            .ok_or_else(|| AdapterError::NotConnected("xiaomi hub connection factory missing".to_string()))?;
        let mut backoff = Backoff::new();
        loop {
            if shutdown.is_cancelled() || events.is_closed() {
                break;
            }

            // 1) 建立 MQTT 5 mTLS 连接（含 CONNECT/CONNACK 超时）。
            let conn = tokio::select! {
                biased;
                _ = shutdown.cancelled() => break,
                _ = events.closed() => break,
                result = factory.connect() => result,
            };
            let conn = match conn {
                Ok(c) => c,
                Err(e) => {
                    tracing::warn!(error = %e, "connecting to the hub failed");
                    self.set_health(false, Some(format!("connect failed: {e}")));
                    let delay = backoff.next_delay();
                    if !wait_or_stop(delay, &shutdown, &events).await {
                        break;
                    }
                    continue;
                }
            };

            let session = self.session_seq.fetch_add(1, Ordering::SeqCst) + 1;
            let reconnect = session > 1;
            let sink = conn.sink.clone();
            let session_cancel = shutdown.child_token();
            self.set_link(Some(Arc::new(Link {
                sink: sink.clone(),
                session,
            })));
            lock(&self.push_subs).clear();

            // 2) 启动入站泵（回复 → oneshot；推送 → 事件）。
            let mut pump_handle = tokio::spawn(pump(
                self.clone(),
                conn,
                events.clone(),
                session_cancel.clone(),
            ));

            // 3) 会话建立：订阅、devList、推送订阅、初始读取。
            let setup = tokio::select! {
                biased;
                _ = shutdown.cancelled() => Err(AdapterError::NotConnected("shutdown during session setup".to_string())),
                result = self.setup_session(&sink, &session_cancel, &events, reconnect) => result,
            };
            let mut read_tasks: Vec<JoinHandle<()>> = Vec::new();
            let session_ok = match setup {
                Ok(tasks) => {
                    read_tasks = tasks;
                    backoff.reset();
                    true
                }
                Err(e) => {
                    tracing::warn!(session, error = %e, "hub session setup failed");
                    false
                }
            };

            // 4) 会话保持：等待 shutdown、事件接收端关闭或链路断开。
            if session_ok {
                tokio::select! {
                    biased;
                    _ = shutdown.cancelled() => tracing::debug!("shutdown requested; closing hub session"),
                    _ = events.closed() => tracing::debug!("event receiver closed; closing hub session"),
                    _ = &mut pump_handle => tracing::warn!("hub connection lost; will reconnect"),
                }
            }

            // 5) 拆除会话：DISCONNECT、取消任务、失败所有 pending。
            let _ = tokio::time::timeout(SHUTDOWN_DISCONNECT_WAIT, sink.disconnect()).await;
            session_cancel.cancel();
            for handle in &read_tasks {
                handle.abort();
            }
            if !pump_handle.is_finished() {
                let _ = tokio::time::timeout(SHUTDOWN_PUMP_WAIT, &mut pump_handle).await;
            }
            if !pump_handle.is_finished() {
                pump_handle.abort();
            }
            self.clear_link_if_session(session);
            self.fail_all_pending(|| {
                AdapterError::NotConnected("connection to the hub was closed".to_string())
            });
            let stopping = shutdown.is_cancelled() || events.is_closed();
            self.set_health(
                false,
                Some(if stopping { "stopped" } else { "disconnected" }.to_string()),
            );
            if stopping {
                break;
            }

            // 会话正常过 → 退避已 reset → 立即重试（0s）；否则按失败次数退避。
            let delay = backoff.next_delay();
            if !wait_or_stop(delay, &shutdown, &events).await {
                break;
            }
        }
        self.set_link(None);
        Ok(())
    }

    /// 纯云端模式：不连接本地中枢，用云端的设备清单与属性接口维持设备状态。
    async fn run_cloud_only(
        self: Arc<Self>,
        events: mpsc::Sender<AdapterEvent>,
        shutdown: CancellationToken,
    ) -> Result<(), AdapterError> {
        if self.cloud.is_none() {
            return Err(AdapterError::Auth("小米云端模式缺少访问令牌".to_string()));
        }
        let ts = now_ms();
        let mut upserts = Vec::new();
        {
            let mut devices = lock(&self.devices);
            for seed in &self.cloud_devices {
                if seed.did.is_empty() || seed.did == "xiaomi:hub" {
                    continue;
                }
                let has_miio = self.miio.contains_key(&seed.did);
                let model = seed.model.clone();
                let profile = model.as_deref().and_then(|m| self.profile_for(m));
                let device_type = profile.and_then(|p| p.device_type).unwrap_or(DeviceType::Sensor);
                let capabilities = profile.map(|p| p.capabilities()).unwrap_or_default();
                let subtype = profile.and_then(|p| p.subtype.clone());
                let mut device = Device::new(
                    device_id_for(&seed.did),
                    seed.name.clone(),
                    device_type,
                    Eco::Mijia,
                    if has_miio { "miio" } else { "miot-cloud" },
                );
                device.home_id = self.home_id.clone();
                if let Some((rid, rname)) = self.rooms.get(&seed.did) {
                    device.room_id = Some(rid.clone());
                    device.room_name = Some(rname.clone());
                }
                device.model = model;
                device.online = true;
                device.capabilities = capabilities;
                device.subtype = subtype;
                device.updated_at = ts;
                devices.insert(
                    seed.did.clone(),
                    CachedDevice {
                        device: device.clone(),
                        spec_v2_access: false,
                        push_available: false,
                    },
                );
                upserts.push(device);
            }
        }
        for device in upserts {
            let _ = events.send(AdapterEvent::DeviceUpsert { device }).await;
        }
        let local_count = self.miio.len();
        let detail = if local_count > 0 {
            format!("云端模式（未连接家庭中枢网关，{local_count} 台 Wi-Fi 设备启用局域网直连）")
        } else {
            "云端模式（未连接家庭中枢网关）".to_string()
        };
        self.set_health(true, Some(detail));
        let targets: Vec<(String, Vec<(u32, u32, String, ValueTransform)>)> = {
            let devices = lock(&self.devices);
            devices
                .iter()
                .filter_map(|(did, c)| {
                    let model = c.device.model.as_deref()?;
                    let profile = self.profile_for(model)?;
                    if profile.bindings.is_empty() {
                        return None;
                    }
                    Some((
                        did.clone(),
                        profile.bindings.iter().map(|b| (b.siid, b.piid, b.property.clone(), b.transform.clone())).collect(),
                    ))
                })
                .collect()
        };
        let reader = self.clone();
        let read_events = events.clone();
        let read_cancel = shutdown.child_token();
        let read_handle = tokio::spawn(async move {
            reader.initial_reads(targets, read_events, read_cancel).await;
        });
        let poll_self = self.clone();
        let poll_events = events.clone();
        let poll_cancel = shutdown.child_token();
        let poll_handle = tokio::spawn(async move {
            poll_self.cloud_poll_loop(poll_events, poll_cancel).await;
        });
        tokio::select! {
            biased;
            _ = shutdown.cancelled() => {}
            _ = events.closed() => {}
        }
        read_handle.abort();
        poll_handle.abort();
        self.set_health(false, Some("stopped".to_string()));
        Ok(())
    }

    /// 会话建立流程。返回初始读取任务句柄（由 run_loop 在拆除时 abort）。
    async fn setup_session(
        self: &Arc<Self>,
        sink: &Arc<dyn MqttSink>,
        cancel: &CancellationToken,
        events: &mpsc::Sender<AdapterEvent>,
        reconnect: bool,
    ) -> Result<Vec<JoinHandle<()>>, AdapterError> {
        let cid = self.creds.virtual_did.clone();
        for topic in [
            format!("{cid}/#"),
            "master/appMsg/devListChange".to_string(),
        ] {
            self.subscribe_with_timeout(sink, &topic).await?;
        }
        self.set_health(
            true,
            Some(format!(
                "connected to hub {}:{}",
                self.hub_ip, self.hub_port
            )),
        );

        if reconnect {
            // UNVERIFIED: 重连后延迟约 3s 再做全量 getDevList（参考客户端行为）。
            tokio::select! {
                biased;
                _ = cancel.cancelled() => return Err(AdapterError::NotConnected("cancelled during reconnect delay".to_string())),
                _ = tokio::time::sleep(RECONNECT_REREAD_DELAY) => {}
            }
        }

        let list = self.fetch_dev_list(None).await?;
        self.apply_dev_list(&list, None, events).await;
        self.subscribe_pushes_for(sink, &list).await;

        // 收集需要初始读取的属性（在线 && specV2Access && 有 profile 绑定）。
        let targets: InitialReadTargets = {
            let devices = lock(&self.devices);
            devices
                .iter()
                .filter(|(_, c)| (c.spec_v2_access || self.cloud.is_some()) && c.device.online)
                .filter_map(|(did, c)| {
                    let model = c.device.model.as_deref()?;
                    let profile = self.profile_for(model)?;
                    if profile.bindings.is_empty() {
                        return None;
                    }
                    let reads = profile
                        .bindings
                        .iter()
                        .map(|b| (b.siid, b.piid, b.property.clone(), b.transform.clone()))
                        .collect();
                    Some((did.clone(), reads))
                })
                .collect()
        };
        let mut handles = Vec::new();
        if !targets.is_empty() {
            let shared = self.clone();
            let events = events.clone();
            let cancel = cancel.clone();
            handles.push(tokio::spawn(async move {
                shared.initial_reads(targets, events, cancel).await;
            }));
        }
        if self.cloud.is_some() {
            let shared = self.clone();
            let events = events.clone();
            let cancel = cancel.clone();
            handles.push(tokio::spawn(async move {
                shared.cloud_poll_loop(events, cancel).await;
            }));
        }
        {
            let shared = self.clone();
            let events = events.clone();
            let cancel = cancel.clone();
            handles.push(tokio::spawn(async move {
                shared.read_device_info(events, cancel).await;
            }));
        }
        Ok(handles)
    }

    /// 读取 MIoT 设备信息服务（siid=1）里的固件版本（piid=4），补齐 `Device::firmware`。
    ///
    /// - 本地中枢只在 `specV2Access=true` 且设备在线时可读；部分型号本地返回 -10001 或占位串 "hello"。
    /// - 本地拿不到有效值时退回小米云 `miotspec/prop/get`（云端缓存有真实固件）。
    /// - 读不到的设备保持 `None`，界面显示「未上报」，不猜测。
    /// 每个会话对尚无固件的设备执行一次；结果写回缓存并发 `DeviceUpsert`。
    async fn read_device_info(
        self: Arc<Self>,
        events: mpsc::Sender<AdapterEvent>,
        cancel: CancellationToken,
    ) {
        const SIID_DEVICE_INFORMATION: u32 = 1;
        const PIID_FIRMWARE: u32 = 4;

        let targets: Vec<String> = {
            let devices = lock(&self.devices);
            devices
                .iter()
                .filter(|(_, c)| c.device.firmware.is_none())
                .map(|(did, _)| did.clone())
                .collect()
        };
        for did in targets {
            if cancel.is_cancelled() {
                return;
            }
            let local_eligible = lock(&self.devices)
                .get(&did)
                .is_some_and(|c| c.spec_v2_access && c.device.online);
            let mut firmware: Option<String> = None;
            if local_eligible {
                let reply = tokio::select! {
                    biased;
                    _ = cancel.cancelled() => return,
                    r = self.read_property(&did, SIID_DEVICE_INFORMATION, PIID_FIRMWARE) => r,
                };
                match reply {
                    Ok(reply) => {
                        let v = reply.get("value").cloned().unwrap_or(Value::Null);
                        firmware = valid_firmware(&v);
                        if firmware.is_none() && !v.is_null() {
                            tracing::debug!(did, value = %v, "hub returned non-firmware placeholder for device-information");
                        }
                    }
                    Err(e) => tracing::debug!(did, error = %e, "reading firmware via hub failed; trying cloud"),
                }
            }
            if firmware.is_none() {
                if let Some(cloud) = &self.cloud {
                    let r = tokio::select! {
                        biased;
                        _ = cancel.cancelled() => return,
                        r = cloud.get_prop(&did, SIID_DEVICE_INFORMATION, PIID_FIRMWARE) => r,
                    };
                    match r {
                        Ok(Some(v)) => firmware = valid_firmware(&v),
                        Ok(None) => tracing::debug!(did, "xiaomi cloud has no device-information value"),
                        Err(e) => tracing::debug!(did, error = %e, "reading firmware via cloud failed"),
                    }
                }
            }
            let Some(fw) = firmware else { continue };
            let updated = {
                let mut devices = lock(&self.devices);
                match devices.get_mut(&did) {
                    Some(c) if c.device.firmware.as_deref() != Some(fw.as_str()) => {
                        c.device.firmware = Some(fw);
                        Some(c.device.clone())
                    }
                    _ => None,
                }
            };
            if let Some(device) = updated {
                tracing::info!(did, firmware = ?device.firmware, "device firmware resolved");
                if events
                    .send(AdapterEvent::DeviceUpsert { device })
                    .await
                    .is_err()
                {
                    tracing::debug!("event receiver closed while sending DeviceUpsert");
                    return;
                }
            }
        }
    }

    async fn fetch_dev_list(
        &self,
        filter: Option<Vec<String>>,
    ) -> Result<Map<String, Value>, AdapterError> {
        let mut req = json!({
            "info": ["name", "model", "urn", "online", "specV2Access", "pushAvailable"]
        });
        if let Some(dids) = filter {
            req["filter"] = json!({ "did": dids });
        }
        let reply = self.request("proxy/getDevList", req).await?;
        match reply.get("devList") {
            Some(Value::Object(map)) => Ok(map.clone()),
            _ => Err(AdapterError::Protocol(
                "proxy/getDevList reply missing `devList` object".to_string(),
            )),
        }
    }

    /// 应用一份 devList：Upsert 合法条目；`requested` 中缺席的 did 视为已离开中枢并发出 `DeviceRemoved`。
    /// 返回合法 did 列表。
    async fn apply_dev_list(
        &self,
        list: &Map<String, Value>,
        requested: Option<&[String]>,
        events: &mpsc::Sender<AdapterEvent>,
    ) -> Vec<String> {
        let ts = now_ms();
        let mut valid: Vec<String> = Vec::with_capacity(list.len());
        let mut upserts: Vec<Device> = Vec::with_capacity(list.len());
        // 在线状态发生翻转的设备（did, 新状态），在 DeviceUpsert 之后补发 Online 事件。
        let mut online_flips: Vec<(String, bool)> = Vec::new();

        for (did, entry) in list {
            if did.is_empty() {
                continue;
            }
            let Some(obj) = entry.as_object() else {
                tracing::warn!(did, "devList entry is not an object; skipped");
                continue;
            };
            let name = obj
                .get("name")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty());
            let model = obj
                .get("model")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty());
            let urn = obj
                .get("urn")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty());
            let (Some(name), Some(model), Some(urn)) = (name, model, urn) else {
                tracing::warn!(did, "devList entry missing name/model/urn; skipped");
                continue;
            };
            let online = obj.get("online").and_then(Value::as_bool).unwrap_or(false);
            let spec_v2 = obj
                .get("specV2Access")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let push = obj
                .get("pushAvailable")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            tracing::debug!(did, model, online, spec_v2, push, "device listed by hub");

            // 中枢网关自身（xiaomi.gateway.hub1）是桥接器而不是家电：不 Upsert，
            // 并对其发 DeviceRemoved，清理注册表里可能残留的旧条目。
            if model == "xiaomi.gateway.hub1" {
                tracing::debug!(did, model, "hub gateway itself listed; not an appliance");
                lock(&self.devices).remove(did);
                let device_id = device_id_for(did);
                if events
                    .send(AdapterEvent::DeviceRemoved { device_id })
                    .await
                    .is_err()
                {
                    return valid;
                }
                continue;
            }

            let profile = self.profile_for(model);
            if profile.is_none() {
                tracing::warn!(
                    did,
                    model,
                    urn,
                    "unknown MIoT model: upserting as Sensor with empty capabilities; raw properties use mip.<siid>.<piid>"
                );
            }
            let device_type = profile
                .and_then(|p| p.device_type)
                .unwrap_or(DeviceType::Sensor);
            let capabilities = profile.map(|p| p.capabilities()).unwrap_or_default();
            let subtype = profile.and_then(|p| p.subtype.clone());

            let mut devices = lock(&self.devices);
            let prev_online = devices.get(did).map(|cached| cached.device.online);
            if matches!(prev_online, Some(prev) if prev != online) {
                online_flips.push((did.clone(), online));
            }
            let mut device = match devices.get(did) {
                Some(cached) => cached.device.clone(),
                None => Device::new(device_id_for(did), name, device_type, Eco::Mijia, PROTO),
            };
            device.name = name.to_string();
            device.home_id = self.home_id.clone();
            if let Some((rid, rname)) = self.rooms.get(did) {
                device.room_id = Some(rid.clone());
                device.room_name = Some(rname.clone());
            }
            device.device_type = device_type;
            device.subtype = subtype;
            device.model = Some(model.to_string());
            // 米家设备不向局域网暴露自身 IP：状态由中枢网关代理收发，记录网关地址供详情页展示。
            device.ip = None;
            device.gateway_ip = Some(self.hub_ip.to_string());
            device.online = online;
            device.capabilities = capabilities;
            device.updated_at = ts;
            devices.insert(
                did.clone(),
                CachedDevice {
                    device: device.clone(),
                    spec_v2_access: spec_v2,
                    push_available: push,
                },
            );
            drop(devices);

            valid.push(did.clone());
            upserts.push(device);
        }

        for device in upserts {
            if events
                .send(AdapterEvent::DeviceUpsert { device })
                .await
                .is_err()
            {
                tracing::debug!("event receiver closed while sending DeviceUpsert");
                return valid;
            }
        }
        for (did, online) in online_flips {
            tracing::info!(did, online, "device online state changed");
            let event = AdapterEvent::Online {
                device_id: device_id_for(&did),
                online,
                ts,
            };
            if events.send(event).await.is_err() {
                tracing::debug!("event receiver closed while sending Online");
                return valid;
            }
        }

        if let Some(req) = requested {
            let mut removed: Vec<DeviceId> = Vec::new();
            {
                let mut devices = lock(&self.devices);
                for did in req {
                    if !valid.iter().any(|v| v == did) && devices.remove(did).is_some() {
                        removed.push(device_id_for(did));
                    }
                }
            }
            if !removed.is_empty() {
                lock(&self.push_subs).retain(|did| valid.iter().any(|v| v == did));
            }
            for device_id in removed {
                tracing::info!(device_id, "device left the hub; emitting DeviceRemoved");
                if events
                    .send(AdapterEvent::DeviceRemoved { device_id })
                    .await
                    .is_err()
                {
                    return valid;
                }
            }
        }
        valid
    }

    /// 为 `pushAvailable` 的设备订阅属性推送开关 `master/appMsg/notify/iot/<did>/property/#`。
    async fn subscribe_pushes_for(&self, sink: &Arc<dyn MqttSink>, list: &Map<String, Value>) {
        let to_subscribe: Vec<String> = {
            let subs = lock(&self.push_subs);
            let devices = lock(&self.devices);
            list.keys()
                .filter(|did| {
                    !subs.contains(*did) && devices.get(*did).is_some_and(|c| c.push_available)
                })
                .cloned()
                .collect()
        };
        for did in to_subscribe {
            let topic = format!("master/appMsg/notify/iot/{did}/property/#");
            match self.subscribe_with_timeout(sink, &topic).await {
                Ok(()) => {
                    tracing::debug!(did, "subscribed to property push");
                    lock(&self.push_subs).insert(did);
                }
                Err(e) => tracing::warn!(did, error = %e, "subscribing to property push failed"),
            }
        }
    }

    /// `devListChange` 之后用 filter 重取列出的 did。
    async fn refresh_devices(
        self: &Arc<Self>,
        dids: Vec<String>,
        events: &mpsc::Sender<AdapterEvent>,
    ) {
        match self.fetch_dev_list(Some(dids.clone())).await {
            Ok(list) => {
                self.apply_dev_list(&list, Some(&dids), events).await;
                if let Some(link) = self.current_link() {
                    self.subscribe_pushes_for(&link.sink, &list).await;
                }
                let shared = self.clone();
                let events = events.clone();
                tokio::spawn(async move {
                    shared.read_device_info(events, CancellationToken::new()).await;
                });
            }
            Err(e) => {
                tracing::warn!(error = %e, "refetching device list after devListChange failed")
            }
        }
    }

    /// 单设备读取门：同一设备串行且两次 `proxy/get` 起始间隔 ≥0.1s；不同设备互不阻塞。
    async fn read_property(&self, did: &str, siid: u32, piid: u32) -> Result<Value, AdapterError> {
        let spec_v2 = lock(&self.devices)
            .get(did)
            .map(|c| c.spec_v2_access)
            .unwrap_or(true);
        if !spec_v2 {
            if let Some(client) = self.miio.get(did) {
                match client.get_property(siid, piid).await {
                    Ok(v) => {
                        tracing::debug!(did, siid, piid, "miio local get_properties ok");
                        return Ok(json!({ "value": v }));
                    }
                    Err(e) => {
                        tracing::debug!(did, siid, piid, error = %e, "miio local read failed, falling back to cloud");
                    }
                }
            }
            let cloud = self
                .cloud
                .as_ref()
                .ok_or_else(|| AdapterError::Unsupported(format!("device {did} has specV2Access=false and cloud fallback is not configured")))?;
            return match cloud.get_prop(did, siid, piid).await? {
                Some(v) => Ok(json!({ "value": v })),
                None => Err(AdapterError::Other(format!("xiaomi cloud returned no value for {did} {siid}.{piid}"))),
            };
        }
        let gate = self.read_gate(did);
        let mut last = gate.lock().await;
        if let Some(prev) = *last {
            let next = prev + MIN_READ_INTERVAL;
            let now = Instant::now();
            if next > now {
                tokio::time::sleep_until(next).await;
            }
        }
        let result = self
            .request(
                "proxy/get",
                json!({ "did": did, "siid": siid, "piid": piid }),
            )
            .await;
        *last = Some(Instant::now());
        result
    }

    async fn initial_reads(
        self: Arc<Self>,
        targets: InitialReadTargets,
        events: mpsc::Sender<AdapterEvent>,
        cancel: CancellationToken,
    ) {
        for (did, bindings) in targets {
            for (siid, piid, property, transform) in bindings {
                if cancel.is_cancelled() {
                    return;
                }
                let result = tokio::select! {
                    biased;
                    _ = cancel.cancelled() => return,
                    r = self.read_property(&did, siid, piid) => r,
                };
                match result {
                    Ok(reply) => {
                        let Some(raw) = reply.get("value") else {
                            tracing::warn!(did, siid, piid, "proxy/get reply missing `value`");
                            continue;
                        };
                        match transform.to_app(raw) {
                            Ok(app) => self.apply_local_update(&did, &property, app, &events).await,
                            Err(e) => {
                                tracing::debug!(did, siid, piid, error = %e, "initial read value failed transform; skipped")
                            }
                        }
                    }
                    Err(AdapterError::Offline(_)) => {
                        tracing::debug!(
                            did,
                            "device offline during initial read; skipping remaining properties"
                        );
                        break;
                    }
                    Err(e @ (AdapterError::Timeout(_) | AdapterError::NotConnected(_))) => {
                        tracing::debug!(did, siid, piid, error = %e, "initial read aborted");
                        let _ = e;
                        break;
                    }
                    Err(e) => {
                        tracing::debug!(did, siid, piid, error = %e, "initial read failed; continuing");
                    }
                }
            }
        }
    }

    /// 云端兜底设备没有中枢推送：会话期间周期性拉取 profile 绑定的属性。
    async fn cloud_poll_loop(
        self: Arc<Self>,
        events: mpsc::Sender<AdapterEvent>,
        cancel: CancellationToken,
    ) {
        let secs = std::env::var("DWELL_XIAOMI_CLOUD_POLL_SECS")
            .ok()
            .and_then(|s| s.parse::<u64>().ok())
            .unwrap_or(20)
            .max(5);
        let mut ticker = tokio::time::interval(Duration::from_secs(secs));
        ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        ticker.tick().await;
        loop {
            tokio::select! {
                biased;
                _ = cancel.cancelled() => return,
                _ = ticker.tick() => {}
            }
            let targets: Vec<(String, Vec<(u32, u32, String, ValueTransform)>)> = {
                let devices = lock(&self.devices);
                devices
                    .iter()
                    .filter(|(_, c)| !c.spec_v2_access && c.device.online)
                    .filter_map(|(did, c)| {
                        let model = c.device.model.as_deref()?;
                        let profile = self.profile_for(model)?;
                        if profile.bindings.is_empty() {
                            return None;
                        }
                        Some((
                            did.clone(),
                            profile
                                .bindings
                                .iter()
                                .map(|b| (b.siid, b.piid, b.property.clone(), b.transform.clone()))
                                .collect(),
                        ))
                    })
                    .collect()
            };
            for (did, bindings) in targets {
                for (siid, piid, property, transform) in bindings {
                    if cancel.is_cancelled() {
                        return;
                    }
                    let result = tokio::select! {
                        biased;
                        _ = cancel.cancelled() => return,
                        r = self.read_property(&did, siid, piid) => r,
                    };
                    match result {
                        Ok(reply) => {
                            let Some(raw) = reply.get("value") else { continue };
                            if let Ok(app) = transform.to_app(raw) {
                                self.apply_local_update(&did, &property, app, &events).await;
                            }
                        }
                        Err(AdapterError::Auth(e)) => {
                            tracing::warn!(error = %e, "xiaomi cloud auth failed during poll; will retry after token refresh");
                            break;
                        }
                        Err(e) => {
                            tracing::debug!(did, siid, piid, error = %e, "xiaomi cloud poll failed");
                        }
                    }
                }
            }
        }
    }

    /// 本地读取得到的值：与缓存比较，变化时更新缓存并发 `State`（source = `mips.get`）。
    async fn apply_local_update(
        &self,
        did: &str,
        property: &str,
        app_value: Value,
        events: &mpsc::Sender<AdapterEvent>,
    ) {
        let ts = now_ms();
        let changed = {
            let mut devices = lock(&self.devices);
            match devices.get_mut(did) {
                Some(cached) => {
                    if cached.device.properties.get(property) == Some(&app_value) {
                        false
                    } else {
                        cached
                            .device
                            .properties
                            .insert(property.to_string(), app_value.clone());
                        cached.device.updated_at = ts;
                        true
                    }
                }
                None => false,
            }
        };
        if changed {
            let patch = PropertyPatch::new(device_id_for(did), ts)
                .set(property, app_value)
                .source("mips.get");
            let _ = events.send(AdapterEvent::State(patch)).await;
        }
    }

    // ------------------------------------------------------------------
    // 指令
    // ------------------------------------------------------------------

    async fn command(&self, cmd: DeviceCommand) -> Result<(), AdapterError> {
        let Some(did) = did_from_device_id(&cmd.device_id) else {
            return Err(AdapterError::Unsupported(format!(
                "device {} is not a Mijia (mijia:<did>) device",
                cmd.device_id
            )));
        };
        if !self.cloud_only && self.current_link().is_none() {
            return Err(AdapterError::NotConnected(
                "not connected to the hub".to_string(),
            ));
        }
        let cached = lock(&self.devices).get(did).cloned().ok_or_else(|| {
            AdapterError::Unsupported(format!(
                "device {} is not known to the hub device list",
                cmd.device_id
            ))
        })?;
        let model = cached.device.model.clone().unwrap_or_default();
        let profile = self.profile_for(&model).ok_or_else(|| {
            AdapterError::Unsupported(format!(
                "no device profile for model {model}; device {} is read-only",
                cmd.device_id
            ))
        })?;
        let binding = profile
            .binding_for_capability(&cmd.capability)
            .ok_or_else(|| {
                AdapterError::Unsupported(format!(
                    "capability {} is not supported by model {model}",
                    cmd.capability
                ))
            })?;
        let device_value = binding.transform.to_device(&cmd.value).map_err(|e| {
            AdapterError::Invalid(format!(
                "capability {} on {}: {e}",
                cmd.capability, cmd.device_id
            ))
        })?;
        if !cached.device.online {
            return Err(AdapterError::Offline(format!(
                "device {} is offline",
                cmd.device_id
            )));
        }
        if self.cloud_only || !cached.spec_v2_access {
            if let Some(client) = self.miio.get(did) {
                match client.set_property(binding.siid, binding.piid, &device_value).await {
                    Ok(()) => {
                        tracing::debug!(
                            device_id = %cmd.device_id,
                            siid = binding.siid,
                            piid = binding.piid,
                            "miio local set_properties ok"
                        );
                        return Ok(());
                    }
                    Err(e) => {
                        tracing::debug!(device_id = %cmd.device_id, error = %e, "miio local write failed, falling back to cloud");
                    }
                }
            }
            let cloud = self.cloud.as_ref().ok_or_else(|| {
                AdapterError::Unsupported(format!(
                    "device {} has specV2Access=false and cloud fallback is not configured",
                    cmd.device_id
                ))
            })?;
            cloud.set_prop(did, binding.siid, binding.piid, device_value).await?;
            tracing::debug!(
                device_id = %cmd.device_id,
                siid = binding.siid,
                piid = binding.piid,
                "xiaomi cloud prop/set ok (fallback for specV2Access=false)"
            );
            return Ok(());
        }

        let rpc_id = self.rpc_seq.fetch_add(1, Ordering::Relaxed);
        let payload = json!({
            "did": did,
            "rpc": {
                "id": rpc_id,
                "method": "set_properties",
                "params": [{ "did": did, "siid": binding.siid, "piid": binding.piid, "value": device_value }]
            }
        });
        let reply = self.request("proxy/rpcReq", payload).await?;
        tracing::debug!(device_id = %cmd.device_id, reply = %reply, "proxy/rpcReq reply");
        let results = reply
            .get("result")
            .and_then(Value::as_array)
            .ok_or_else(|| {
                AdapterError::Protocol("proxy/rpcReq reply missing `result` array".to_string())
            })?;
        let first = results.first().ok_or_else(|| {
            AdapterError::Protocol("proxy/rpcReq reply has an empty `result` array".to_string())
        })?;
        let reply_did = first.get("did").and_then(Value::as_str).ok_or_else(|| {
            AdapterError::Protocol("proxy/rpcReq result entry missing `did`".to_string())
        })?;
        if reply_did != did {
            return Err(AdapterError::Protocol(format!(
                "proxy/rpcReq reply did mismatch: expected {did}, got {reply_did}"
            )));
        }
        let code = first.get("code").and_then(parse_code).ok_or_else(|| {
            AdapterError::Protocol("proxy/rpcReq result entry missing `code`".to_string())
        })?;
        // 中枢 MIPS 的 proxy/rpcReq：0 与 1 都表示成功（参考 xiaomi_home：rc in [0, 1]）。
        // 真机实测写台灯亮度返回 code=1，若按 !=0 判失败会误报 AdapterError。
        if !rpc_success_code(code) {
            return Err(map_error_code(
                Some(code),
                &format!(
                    "device {} rejected set {} (siid {}, piid {}) with rpc code {code}",
                    cmd.device_id, cmd.capability, binding.siid, binding.piid
                ),
            ));
        }
        Ok(())
    }

    // ------------------------------------------------------------------
    // 入站消息
    // ------------------------------------------------------------------

    async fn handle_inbound(
        self: &Arc<Self>,
        topic: &str,
        payload: &[u8],
        events: &mpsc::Sender<AdapterEvent>,
        tasks: &mut JoinSet<()>,
    ) {
        self.touch();
        let cid = self.creds.virtual_did.as_str();
        if topic == self.reply_topic {
            // 只有 `<cid>/reply` 承载 MIPS TLV 帧（回复帧 id = 请求 id）。
            match MipsFrame::decode(payload) {
                Ok(frame) => self.handle_reply(frame),
                Err(e) => {
                    let hex: String = payload.iter().take(768).map(|b| format!("{b:02x}")).collect();
                    tracing::warn!(topic, error = %e, len = payload.len(), hex = %hex, "dropping undecodable MIPS reply frame")
                }
            }
            return;
        }
        let Some(rest) = topic.strip_prefix(cid).and_then(|r| r.strip_prefix('/')) else {
            tracing::debug!(topic, "ignoring message outside <cid>/#");
            return;
        };
        // UNVERIFIED: 推送（property/event）与 devListChange 的 MQTT payload 按协议文档是裸 JSON 文本，
        // 不是 MIPS TLV 帧；这里直接按 JSON 解析（若对方包了 MIPS 帧则回退解帧，见 `payload_json`）。
        if rest == "appMsg/devListChange" {
            match payload_json(payload) {
                Ok(value) => {
                    let dids: Vec<String> = value
                        .get("devList")
                        .and_then(Value::as_array)
                        .map(|arr| {
                            arr.iter()
                                .filter_map(Value::as_str)
                                .filter(|s| !s.is_empty())
                                .map(str::to_string)
                                .collect()
                        })
                        .unwrap_or_default();
                    if dids.is_empty() {
                        tracing::debug!("devListChange with no device ids; ignored");
                        return;
                    }
                    let shared = self.clone();
                    let events = events.clone();
                    tasks.spawn(async move {
                        shared.refresh_devices(dids, &events).await;
                    });
                }
                Err(e) => tracing::warn!(error = %e, "devListChange payload is not valid JSON"),
            }
            return;
        }
        let Some(notify) = rest.strip_prefix("appMsg/notify/iot/") else {
            tracing::debug!(topic, "ignoring unrecognized <cid>/# message");
            return;
        };
        let value: Value = match payload_json(payload) {
            Ok(v) => v,
            Err(e) => {
                tracing::warn!(topic, error = %e, "push payload is not valid JSON");
                return;
            }
        };
        // `<did>/property/<siid>.<piid>` 或 `<did>/event/<siid>.<eiid>`（did 本身不含 '/'）。
        let mut parts = notify.splitn(3, '/');
        let (Some(did), Some(kind), Some(ids)) = (parts.next(), parts.next(), parts.next()) else {
            tracing::debug!(topic, "ignoring notify topic with unexpected shape");
            return;
        };
        if did.is_empty() {
            return;
        }
        match kind {
            "property" => self.handle_property_push(did, ids, &value, events).await,
            "event" => {
                let did = value.get("did").and_then(Value::as_str).unwrap_or(did);
                let siid = value.get("siid").and_then(Value::as_u64);
                let eiid = value.get("eiid").and_then(Value::as_u64);
                tracing::debug!(
                    did,
                    siid,
                    eiid,
                    ids,
                    "device event push received (not mapped to unified model)"
                );
            }
            other => tracing::debug!(topic, kind = other, "ignoring unknown notify kind"),
        }
    }

    async fn handle_property_push(
        &self,
        did_hint: &str,
        ids: &str,
        payload: &Value,
        events: &mpsc::Sender<AdapterEvent>,
    ) {
        let (topic_siid, topic_piid) = match ids.split_once('.') {
            Some((a, b)) => match (a.parse::<u32>(), b.parse::<u32>()) {
                (Ok(siid), Ok(piid)) => (Some(siid), Some(piid)),
                _ => (None, None),
            },
            None => (None, None),
        };
        let did = payload
            .get("did")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .unwrap_or(did_hint);
        let siid = payload
            .get("siid")
            .and_then(Value::as_u64)
            .and_then(|v| u32::try_from(v).ok())
            .or(topic_siid);
        let piid = payload
            .get("piid")
            .and_then(Value::as_u64)
            .and_then(|v| u32::try_from(v).ok())
            .or(topic_piid);
        let (Some(siid), Some(piid)) = (siid, piid) else {
            tracing::warn!(did, ids, "property push without usable siid/piid; dropped");
            return;
        };
        let Some(raw) = payload.get("value") else {
            tracing::warn!(did, siid, piid, "property push without `value`; dropped");
            return;
        };

        // 映射：profile 绑定 → 统一属性键 + 值变换；否则保留原始 mip.<siid>.<piid>。
        let mapped: Option<(String, ValueTransform)> = {
            let devices = lock(&self.devices);
            devices.get(did).and_then(|c| {
                let model = c.device.model.as_deref()?;
                let profile = self.profile_for(model)?;
                let binding = profile.binding_for_device_property(siid, piid)?;
                Some((binding.property.clone(), binding.transform.clone()))
            })
        };
        let (key, app_value) = match mapped {
            Some((property, transform)) => match transform.to_app(raw) {
                Ok(v) => (property, v),
                Err(e) => {
                    tracing::warn!(did, siid, piid, error = %e, "push value failed transform; keeping raw value");
                    (raw_property_key(siid, piid), raw.clone())
                }
            },
            None => (raw_property_key(siid, piid), raw.clone()),
        };

        let ts = now_ms();
        {
            let mut devices = lock(&self.devices);
            if let Some(cached) = devices.get_mut(did) {
                cached
                    .device
                    .properties
                    .insert(key.clone(), app_value.clone());
                cached.device.updated_at = ts;
            } else {
                tracing::debug!(
                    did,
                    "property push for device not in cache; emitting raw state anyway"
                );
            }
        }
        let patch = PropertyPatch::new(device_id_for(did), ts)
            .set(&key, app_value)
            .source("mips.push");
        let _ = events.send(AdapterEvent::State(patch)).await;
    }
}

/// 解析推送类消息的 payload：按协议文档是裸 JSON 文本（`{"did",..}` / `{"devList":[..]}`）；
/// 为稳妥起见，若直接解析失败则尝试当作 MIPS 帧解出 payload 再解析（`// UNVERIFIED:` 真机行为待核对）。
fn payload_json(payload: &[u8]) -> Result<Value, String> {
    match serde_json::from_slice::<Value>(payload) {
        Ok(v) => Ok(v),
        Err(direct) => match MipsFrame::decode(payload) {
            Ok(frame) => {
                let text = frame
                    .payload
                    .ok_or_else(|| format!("not JSON ({direct}); MIPS frame has no payload"))?;
                serde_json::from_str::<Value>(&text)
                    .map_err(|e| format!("MIPS frame payload is not JSON: {e}"))
            }
            Err(_) => Err(format!("not JSON: {direct}")),
        },
    }
}

/// 初始读取目标：`(did, [(siid, piid, 统一属性名, 设备→app 变换)])`。
type InitialReadTargets = Vec<(String, Vec<(u32, u32, String, ValueTransform)>)>;

/// pending 表清理守卫。
struct PendingGuard<'a> {
    shared: &'a Shared,
    id: u32,
}

impl Drop for PendingGuard<'_> {
    fn drop(&mut self) {
        lock(&self.shared.pending).remove(&self.id);
    }
}

/// 等待 `delay`；期间若收到 shutdown 或事件接收端关闭则返回 `false`。
async fn wait_or_stop(
    delay: Duration,
    shutdown: &CancellationToken,
    events: &mpsc::Sender<AdapterEvent>,
) -> bool {
    if delay.is_zero() {
        return !(shutdown.is_cancelled() || events.is_closed());
    }
    tokio::select! {
        biased;
        _ = shutdown.cancelled() => false,
        _ = events.closed() => false,
        _ = tokio::time::sleep(delay) => true,
    }
}

/// 入站泵：独占连接，把消息分发给 [`Shared::handle_inbound`]，并管理 devListChange 触发的异步刷新任务。
async fn pump(
    shared: Arc<Shared>,
    mut conn: Connection,
    events: mpsc::Sender<AdapterEvent>,
    cancel: CancellationToken,
) {
    let mut push_tasks: JoinSet<()> = JoinSet::new();
    loop {
        tokio::select! {
            biased;
            _ = cancel.cancelled() => break,
            joined = push_tasks.join_next(), if !push_tasks.is_empty() => {
                if let Some(Err(e)) = joined {
                    if !e.is_cancelled() {
                        tracing::warn!(error = %e, "background hub task failed");
                    }
                }
            }
            msg = conn.inbound.recv() => {
                let Some((topic, payload)) = msg else { break; };
                shared.handle_inbound(&topic, &payload, &events, &mut push_tasks).await;
            }
        }
    }
    push_tasks.abort_all();
    shared.fail_all_pending(|| {
        AdapterError::NotConnected("connection to the hub was closed".to_string())
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn backoff_sequence_is_zero_then_six_doubling_capped_at_60() {
        let mut b = Backoff::new();
        let delays: Vec<u64> = (0..8).map(|_| b.next_delay().as_secs()).collect();
        assert_eq!(delays, vec![0, 6, 12, 24, 48, 60, 60, 60]);
        b.reset();
        assert_eq!(b.next_delay(), Duration::ZERO);
        assert_eq!(b.next_delay(), Duration::from_secs(6));
    }

    #[test]
    fn rpc_result_code_one_is_success() {
        assert!(rpc_success_code(0));
        assert!(rpc_success_code(1));
        assert!(!rpc_success_code(-7042));
        assert!(!rpc_success_code(2));
    }

    #[test]
    fn error_code_mapping() {
        assert!(matches!(
            map_error_code(Some(error_code::INVALID_ARGUMENT), "x"),
            AdapterError::Invalid(_)
        ));
        assert!(matches!(
            map_error_code(Some(error_code::DEVICE_OFFLINE), "x"),
            AdapterError::Offline(_)
        ));
        assert!(matches!(
            map_error_code(Some(error_code::UNSUPPORTED), "x"),
            AdapterError::Unsupported(_)
        ));
        assert!(matches!(
            map_error_code(Some(error_code::DEVICE_TIMEOUT), "x"),
            AdapterError::Timeout(_)
        ));
        assert!(matches!(
            map_error_code(Some(error_code::REQUEST_TIMEOUT), "x"),
            AdapterError::Timeout(_)
        ));
        assert!(matches!(
            map_error_code(Some(error_code::FORBIDDEN), "x"),
            AdapterError::Auth(_)
        ));
        let other = map_error_code(Some(12345), "weird");
        assert!(matches!(other, AdapterError::Other(_)));
        assert!(other.to_string().contains("12345"));
        assert!(matches!(
            map_error_code(None, "none"),
            AdapterError::Other(_)
        ));

        let err = map_hub_error("proxy/get", &json!({"code": -7043, "message": "offline"}));
        assert!(matches!(err, AdapterError::Offline(_)));
        assert!(err.to_string().contains("offline"));
        // 字符串形式的 code 也接受
        let err = map_hub_error("proxy/get", &json!({"code": "-7041", "message": "bad"}));
        assert!(matches!(err, AdapterError::Invalid(_)));
    }

    #[test]
    fn credentials_debug_is_redacted() {
        let creds = XiaomiCredentials {
            uid: "u1".into(),
            virtual_did: "1234567890".into(),
            group_id: "0102030405060708".into(),
            client_cert_pem: "-----BEGIN CERTIFICATE-----\nCERTDATA\n-----END CERTIFICATE-----"
                .into(),
            client_key_pem:
                "-----BEGIN PRIVATE KEY-----\nSUPERSECRETKEY\n-----END PRIVATE KEY-----".into(),
            ca_pem: "-----BEGIN CERTIFICATE-----\nCADATA\n-----END CERTIFICATE-----".into(),
            hub_ip: Some(Ipv4Addr::new(127, 0, 0, 1)),
            hub_port: 8883,
        };
        let text = format!("{creds:?}");
        assert!(!text.contains("SUPERSECRETKEY"), "{text}");
        assert!(!text.contains("CERTDATA"), "{text}");
        assert!(!text.contains("CADATA"), "{text}");
        assert!(text.contains("redacted"), "{text}");
        assert!(text.contains("1234567890"), "{text}");
        // XiaomiConfig 的 Debug 也经过脱敏的 XiaomiCredentials
        let cfg_text = format!("{:?}", XiaomiConfig::new(creds));
        assert!(!cfg_text.contains("SUPERSECRETKEY"));
        assert!(cfg_text.contains("yeelink.light.lamp1"));
    }

    #[test]
    fn device_id_helpers() {
        assert_eq!(device_id_for("42"), "mijia:42");
        assert_eq!(did_from_device_id("mijia:42"), Some("42"));
        assert_eq!(did_from_device_id("midee:42"), None);
        assert_eq!(did_from_device_id("mijia:"), None);
        assert_eq!(raw_property_key(2, 1), "mip.2.1");
    }

    #[test]
    fn config_new_uses_builtin_profiles_and_defaults() {
        let creds = XiaomiCredentials {
            uid: "u".into(),
            virtual_did: "v".into(),
            group_id: "g".into(),
            client_cert_pem: String::new(),
            client_key_pem: String::new(),
            ca_pem: String::new(),
            hub_ip: None,
            hub_port: 0,
        };
        let cfg = XiaomiConfig::new(creds);
        assert_eq!(cfg.home_id, "default");
        assert_eq!(cfg.request_timeout, Duration::from_secs(10));
        assert_eq!(cfg.profiles.len(), builtin_profiles().len());
        assert!(cfg.profile_for("yeelink.light.lamp1").is_some());
        assert!(cfg.profile_for("nope").is_none());
    }
}
