//! `dwell-core::Adapter` 实现：每台设备一个独立 Tokio 任务，负责 v3 握手、首次全量状态、
//! 周期轮询、心跳、主动上报解析、命令确认以及指数退避重连。
//!
//! 协议细节全部来自 `wuwentao/midea_ac_lan` v2026.12.0 源码（见 README），本文件只负责
//! 会话编排与 dwell-core 事件映射。

use std::collections::HashSet;
use std::fmt;
use std::sync::atomic::{AtomicBool, AtomicI64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use async_trait::async_trait;
use dwell_core::{
    now_ms, Adapter, AdapterError, AdapterEvent, AdapterHealth, AdapterResult, Device,
    DeviceCommand, Eco, PropertyPatch,
};
use serde_json::{Map, Value};
use tokio::io::{AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::tcp::{OwnedReadHalf, OwnedWriteHalf};
use tokio::net::TcpStream;
use tokio::sync::{mpsc, oneshot};
use tokio::task::JoinSet;
use tokio::time::{sleep_until, timeout, timeout_at, Instant};
use tokio_util::sync::CancellationToken;
use tracing::{debug, info, trace, warn};

use crate::protocol::ac::AcState;
use crate::protocol::crypto::{self, LocalSecurity, SecurityError};
use crate::protocol::e2::E2State;
use crate::protocol::e3::E3State;
use crate::protocol::packet::{self, AaFrame};
use crate::protocol::{diff_properties, msg_type, PlannedCommand};

/// dwell-core `Device.proto` 取值。
pub const PROTO: &str = "msmart-v3";
/// 设备本地 key 长度（32 字节，对应源码 64 个十六进制字符）。
pub const KEY_LEN: usize = 32;
/// 设备本地 token 长度（64 字节，对应源码 128 个十六进制字符）。
pub const TOKEN_LEN: usize = 64;

/// 连接阶段上限：TCP 建连。
const CONNECT_TIMEOUT: Duration = Duration::from_secs(3);
/// 连接阶段上限：token 握手响应。
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(5);
/// 单次 socket 写上限。
const WRITE_TIMEOUT: Duration = Duration::from_secs(3);
/// A0 协议版本探测的等待上限（超时后沿用 protocol_version=0，与源码容错一致）。
const A0_TIMEOUT: Duration = Duration::from_millis(2000);
/// 首次全量状态查询的等待上限。
const STATE_TIMEOUT: Duration = Duration::from_secs(5);
/// 控制命令等待设备确认的上限（设备侧 5s 超时前完成）。
const COMMAND_TIMEOUT: Duration = Duration::from_secs(3);
/// `command()` 侧兜底等待上限，必须大于 `COMMAND_TIMEOUT`。
const COMMAND_WAIT_GUARD: Duration = Duration::from_millis(3600);
/// 心跳周期（源码 `_heartbeat_interval = SOCKET_TIMEOUT = 10s`）。
const HEARTBEAT_INTERVAL: Duration = Duration::from_secs(10);
/// 读空闲上限：超过该时长未收到任何字节则判定连接死亡并重连。
const READ_IDLE_TIMEOUT: Duration = Duration::from_secs(60);
/// 重连退避初值。
const INITIAL_BACKOFF: Duration = Duration::from_millis(500);
/// 重连退避上限。
const MAX_BACKOFF: Duration = Duration::from_secs(30);
/// 在线持续时间超过该值后视为连接稳定，重连退避复位。
const STABLE_CONNECTION: Duration = Duration::from_secs(3);
/// 短暂断线宽限：美的设备固件会周期性主动断开连接，重连成功前不立刻对外宣告离线，
/// 避免前端每分钟左右闪烁一次“离线”。
const OFFLINE_GRACE: Duration = Duration::from_secs(15);
/// 接收缓冲上限，防止异常对端无限堆积。
const MAX_RX_BUFFER: usize = 64 * 1024;
/// 单次 socket 读取的临时缓冲大小。
const READ_CHUNK: usize = 2048;

/// TLS 新固件（`udp_version >= 4`）设备的统一错误说明。
pub const TLS_UNSUPPORTED_MSG: &str =
    "该机型仅支持云端控制（检测到 5a5a/TLS 新固件通道，udp_version≥4，本适配器仅支持 M-Smart v3 8370 本地协议）";

pub use crate::protocol::MideaKind;

/// 单台美的设备的连接凭据与身份。
///
/// `token` / `key` 在 `Debug` 输出中脱敏，日志不会打印其内容。
#[derive(Clone)]
pub struct MideaDeviceConfig {
    /// 设备标识：`midea:<applianceId>`（十进制）或 `midea:0x...`，也接受裸十进制/0x 十六进制。
    pub id: String,
    /// 设备局域网 IP。
    pub ip: String,
    /// 设备 TCP 端口，M-Smart v3 默认 6444。
    pub port: u16,
    /// 64 字节本地 token（来自美居账号云登录，十六进制字符串解码后的字节）。
    pub token: Vec<u8>,
    /// 32 字节本地 key。
    pub key: Vec<u8>,
    /// 设备类型（决定报文布局）。
    pub kind: MideaKind,
    /// 展示名称；缺省时使用 `美的设备 <id>`。
    pub name: Option<String>,
    /// 型号（可选）。
    pub model: Option<String>,
}

impl fmt::Debug for MideaDeviceConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("MideaDeviceConfig")
            .field("id", &self.id)
            .field("ip", &self.ip)
            .field("port", &self.port)
            .field(
                "token",
                &format_args!("<redacted {} bytes>", self.token.len()),
            )
            .field("key", &format_args!("<redacted {} bytes>", self.key.len()))
            .field("kind", &self.kind)
            .field("name", &self.name)
            .field("model", &self.model)
            .finish()
    }
}

/// 适配器配置。
#[derive(Debug, Clone)]
pub struct MideaConfig {
    /// 设备列表。
    pub devices: Vec<MideaDeviceConfig>,
    /// 栖居家庭 ID，写入 `Device.home_id`。
    pub home_id: String,
    /// 周期状态查询间隔；默认 30s（与参考实现 `_refresh_interval` 一致）。
    pub poll_interval: Duration,
    /// 断线后对外保持“在线”的宽限时间，超时仍未重连才宣告离线；默认 15s。
    pub offline_grace: Duration,
}

impl MideaConfig {
    /// 以默认轮询间隔（30s）创建配置。
    pub fn new(home_id: impl Into<String>, devices: Vec<MideaDeviceConfig>) -> Self {
        Self {
            devices,
            home_id: home_id.into(),
            poll_interval: Duration::from_secs(30),
            offline_grace: OFFLINE_GRACE,
        }
    }
}

/// 设备任务当前的连接状态。
#[derive(Debug, Clone)]
enum DeviceStatus {
    NotConnected,
    Connecting,
    Online,
    Offline(String),
    AuthFailed(String),
    Unsupported(String),
}

impl DeviceStatus {
    fn describe(&self) -> String {
        match self {
            DeviceStatus::NotConnected => "not_connected".to_string(),
            DeviceStatus::Connecting => "connecting".to_string(),
            DeviceStatus::Online => "online".to_string(),
            DeviceStatus::Offline(r) => format!("offline({r})"),
            DeviceStatus::AuthFailed(r) => format!("auth_failed({r})"),
            DeviceStatus::Unsupported(r) => format!("unsupported({r})"),
        }
    }
}

/// 设备状态机的联合体：按配置的类型解析报文并规划命令。
enum DeviceState {
    Ac(AcState),
    E2(E2State),
    E3(E3State),
}

impl DeviceState {
    fn new(kind: MideaKind) -> Self {
        match kind {
            MideaKind::Ac => DeviceState::Ac(AcState::default()),
            MideaKind::ElectricWaterHeater => DeviceState::E2(E2State::default()),
            MideaKind::GasWaterHeater => DeviceState::E3(E3State::default()),
        }
    }

    fn properties(&self) -> Map<String, Value> {
        match self {
            DeviceState::Ac(s) => s.properties(),
            DeviceState::E2(s) => s.properties(),
            DeviceState::E3(s) => s.properties(),
        }
    }

    /// 应用一帧设备报文；返回 `None` 表示该帧不是本类型的可识别状态帧。
    /// 返回 `Some(diff)` 时 `diff` 为相对上一状态发生变化的属性集合（可能为空）。
    fn apply_frame(&mut self, frame: &AaFrame) -> Option<Vec<(String, Value)>> {
        let before = self.properties();
        let recognized = match self {
            DeviceState::Ac(s) => s.apply_frame(frame),
            DeviceState::E2(s) => s.apply_frame(frame),
            DeviceState::E3(s) => s.apply_frame(frame),
        };
        if !recognized {
            return None;
        }
        let after = self.properties();
        Some(diff_properties(&before, &after))
    }

    fn build_query(&self, protocol_version: u8) -> Vec<u8> {
        match self {
            DeviceState::Ac(_) => AcState::build_state_query_frame(protocol_version),
            DeviceState::E2(_) => E2State::build_query_frame(protocol_version),
            DeviceState::E3(_) => E3State::build_query_frame(protocol_version),
        }
    }

    fn plan_command(
        &self,
        capability: &str,
        value: &Value,
    ) -> Result<Option<PlannedCommand>, AdapterError> {
        match self {
            DeviceState::Ac(s) => s.plan_command(capability, value),
            DeviceState::E2(s) => s.plan_command(capability, value),
            DeviceState::E3(s) => s.plan_command(capability, value),
        }
    }

    fn confirms(&self, capability: &str, expected: &Value) -> bool {
        match self {
            DeviceState::Ac(s) => s.confirms(capability, expected),
            DeviceState::E2(s) => s.confirms(capability, expected),
            DeviceState::E3(s) => s.confirms(capability, expected),
        }
    }
}

/// 交给设备任务执行的命令请求。
struct DeviceRequest {
    cmd: DeviceCommand,
    reply: oneshot::Sender<AdapterResult<()>>,
}

/// 每台设备的运行时。
struct DeviceRuntime {
    cfg: MideaDeviceConfig,
    appliance_id: u64,
    device_id: String,
    state: Mutex<DeviceState>,
    status: Mutex<DeviceStatus>,
    cmd_tx: mpsc::Sender<DeviceRequest>,
    cmd_rx: Mutex<Option<mpsc::Receiver<DeviceRequest>>>,
}

impl DeviceRuntime {
    fn set_status(&self, status: DeviceStatus) {
        *lock(&self.status) = status;
    }
}

struct Inner {
    config: MideaConfig,
    devices: Vec<Arc<DeviceRuntime>>,
    started: AtomicBool,
    last_seen_at: AtomicI64,
}

/// 美的 M-Smart v3 局域网适配器。
///
/// 通过 [`MideaAdapter::connect`] 创建，之后把 `Arc<MideaAdapter>` 交给 `dwell-core` 的
/// `Adapter` trait 使用：`run()` 在内部为每台设备派生独立任务，`command()` 把命令路由到对应设备。
pub struct MideaAdapter {
    inner: Arc<Inner>,
}

impl fmt::Debug for MideaAdapter {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("MideaAdapter")
            .field("devices", &self.inner.devices.len())
            .field("home_id", &self.inner.config.home_id)
            .field("poll_interval", &self.inner.config.poll_interval)
            .finish()
    }
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    // 锁内不执行可能 panic 的逻辑；即便发生中毒也继续使用内部数据。
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// 解析 applianceId：接受 `midea:<十进制>`、`midea:0x<hex>`、裸十进制或 `0x<hex>`。
pub(crate) fn parse_appliance_id(id: &str) -> Option<u64> {
    let raw = id.strip_prefix("midea:").unwrap_or(id).trim();
    if let Some(hex) = raw.strip_prefix("0x").or_else(|| raw.strip_prefix("0X")) {
        return u64::from_str_radix(hex, 16).ok();
    }
    raw.parse::<u64>().ok()
}

impl MideaAdapter {
    /// 校验配置并构造适配器（不建立网络连接；连接在 [`Adapter::run`] 中按设备进行）。
    pub fn connect(cfg: MideaConfig) -> Result<Self, AdapterError> {
        if cfg.poll_interval.is_zero() {
            return Err(AdapterError::Invalid("poll_interval 不能为 0".to_string()));
        }
        let mut seen: HashSet<u64> = HashSet::new();
        let mut devices = Vec::with_capacity(cfg.devices.len());
        for d in &cfg.devices {
            let appliance_id = parse_appliance_id(&d.id).ok_or_else(|| {
                AdapterError::Invalid(format!(
                    "设备 id 非法（应为十进制或 0x 十六进制 applianceId）: {}",
                    d.id
                ))
            })?;
            if d.ip.trim().is_empty() {
                return Err(AdapterError::Invalid(format!("设备 {} 缺少 ip", d.id)));
            }
            if d.port == 0 {
                return Err(AdapterError::Invalid(format!(
                    "设备 {} 的 port 不能为 0",
                    d.id
                )));
            }
            if d.token.len() != TOKEN_LEN {
                return Err(AdapterError::Invalid(format!(
                    "设备 {} 的 token 长度应为 {} 字节，实际 {} 字节",
                    d.id,
                    TOKEN_LEN,
                    d.token.len()
                )));
            }
            if d.key.len() != KEY_LEN {
                return Err(AdapterError::Invalid(format!(
                    "设备 {} 的 key 长度应为 {} 字节，实际 {} 字节",
                    d.id,
                    KEY_LEN,
                    d.key.len()
                )));
            }
            if !seen.insert(appliance_id) {
                return Err(AdapterError::Invalid(format!("设备 id 重复: {}", d.id)));
            }
            let device_id = format!("midea:{appliance_id}");
            let (cmd_tx, cmd_rx) = mpsc::channel(16);
            devices.push(Arc::new(DeviceRuntime {
                cfg: d.clone(),
                appliance_id,
                device_id,
                state: Mutex::new(DeviceState::new(d.kind)),
                status: Mutex::new(DeviceStatus::NotConnected),
                cmd_tx,
                cmd_rx: Mutex::new(Some(cmd_rx)),
            }));
        }
        Ok(Self {
            inner: Arc::new(Inner {
                config: cfg,
                devices,
                started: AtomicBool::new(false),
                last_seen_at: AtomicI64::new(0),
            }),
        })
    }

    /// 聚合健康状态：任一设备在线则 `connected = true`；`detail` 给出每台设备的状态，
    /// 包括仅支持云端控制（TLS 新固件）而 `Unsupported` 的设备。
    pub fn health(&self) -> AdapterHealth {
        let mut connected = false;
        let mut parts = Vec::with_capacity(self.inner.devices.len());
        for rt in &self.inner.devices {
            let st = lock(&rt.status).clone();
            if matches!(st, DeviceStatus::Online) {
                connected = true;
            }
            parts.push(format!("{}: {}", rt.cfg.id, st.describe()));
        }
        let mut h = AdapterHealth::new(Eco::Midea, connected);
        h.detail = Some(if parts.is_empty() {
            "未配置设备".to_string()
        } else {
            parts.join("; ")
        });
        h.last_seen_at = self.inner.last_seen_at.load(Ordering::Relaxed);
        h
    }

    /// 当前已发布的设备标识列表（`midea:<applianceId>`）。
    pub fn device_ids(&self) -> Vec<String> {
        self.inner
            .devices
            .iter()
            .map(|d| d.device_id.clone())
            .collect()
    }
}

#[async_trait]
impl Adapter for MideaAdapter {
    fn eco(&self) -> Eco {
        Eco::Midea
    }

    async fn run(
        &self,
        events: mpsc::Sender<AdapterEvent>,
        shutdown: CancellationToken,
    ) -> AdapterResult<()> {
        if self.inner.started.swap(true, Ordering::SeqCst) {
            return Err(AdapterError::Other(
                "MideaAdapter::run 已在运行".to_string(),
            ));
        }
        if self.inner.devices.is_empty() {
            shutdown.cancelled().await;
            self.inner.started.store(false, Ordering::SeqCst);
            return Ok(());
        }
        let cancel = CancellationToken::new();
        let mut set: JoinSet<()> = JoinSet::new();
        for rt in &self.inner.devices {
            let rt = rt.clone();
            let events = events.clone();
            let cancel = cancel.clone();
            let inner = self.inner.clone();
            set.spawn(async move {
                device_task(rt, events, cancel, inner).await;
            });
        }
        tokio::select! {
            _ = shutdown.cancelled() => {}
            _ = async { while set.join_next().await.is_some() {} } => {}
        }
        cancel.cancel();
        // 给任务 ≤800ms 完成收尾；超时则强制中止，保证 shutdown 在 1s 内返回。
        let _ = timeout(Duration::from_millis(800), async {
            while set.join_next().await.is_some() {}
        })
        .await;
        set.abort_all();
        for rt in &self.inner.devices {
            // Unsupported/AuthFailed 属于设备级结论，保留；其余连接状态在退出后复位。
            let keep = matches!(
                *lock(&rt.status),
                DeviceStatus::Unsupported(_) | DeviceStatus::AuthFailed(_)
            );
            if !keep {
                rt.set_status(DeviceStatus::NotConnected);
            }
        }
        self.inner.started.store(false, Ordering::SeqCst);
        Ok(())
    }

    async fn command(&self, cmd: DeviceCommand) -> AdapterResult<()> {
        let rt = self
            .inner
            .devices
            .iter()
            .find(|r| r.device_id == cmd.device_id || r.cfg.id == cmd.device_id)
            .ok_or_else(|| AdapterError::NotConnected(format!("未知设备 {}", cmd.device_id)))?;
        // 能力与取值校验放在连接状态检查之前：非法能力/非法值始终得到 Unsupported/Invalid。
        let plan = {
            let state = lock(&rt.state);
            state.plan_command(&cmd.capability, &cmd.value)?
        };
        if plan.is_none() {
            return Err(AdapterError::Unsupported(format!(
                "设备 {}（{}）不支持能力 {}",
                rt.cfg.id,
                rt.cfg.kind.as_str(),
                cmd.capability
            )));
        }
        let status = lock(&rt.status).clone();
        match status {
            DeviceStatus::Online => {}
            DeviceStatus::Offline(msg) => {
                return Err(AdapterError::Offline(format!(
                    "设备 {} 离线: {}",
                    rt.cfg.id, msg
                )));
            }
            DeviceStatus::NotConnected => {
                return Err(AdapterError::NotConnected(format!(
                    "设备 {} 尚未连接（适配器未运行或正在启动）",
                    rt.cfg.id
                )));
            }
            DeviceStatus::Connecting => {
                return Err(AdapterError::NotConnected(format!(
                    "设备 {} 正在连接/握手",
                    rt.cfg.id
                )));
            }
            DeviceStatus::AuthFailed(msg) => {
                return Err(AdapterError::Auth(format!(
                    "设备 {} 鉴权失败: {}",
                    rt.cfg.id, msg
                )));
            }
            DeviceStatus::Unsupported(msg) => {
                return Err(AdapterError::Unsupported(format!(
                    "设备 {}: {}",
                    rt.cfg.id, msg
                )));
            }
        }
        let (reply_tx, reply_rx) = oneshot::channel();
        rt.cmd_tx
            .send(DeviceRequest {
                cmd,
                reply: reply_tx,
            })
            .await
            .map_err(|_| AdapterError::NotConnected(format!("设备 {} 任务未运行", rt.cfg.id)))?;
        match timeout(COMMAND_WAIT_GUARD, reply_rx).await {
            Ok(Ok(res)) => res,
            Ok(Err(_)) => Err(AdapterError::NotConnected(format!(
                "设备 {} 未返回确认（连接已断开）",
                rt.cfg.id
            ))),
            Err(_) => Err(AdapterError::Timeout(format!(
                "设备 {} 命令确认超时",
                rt.cfg.id
            ))),
        }
    }
}

async fn emit(events: &mpsc::Sender<AdapterEvent>, ev: AdapterEvent) {
    if timeout(Duration::from_millis(200), events.send(ev))
        .await
        .is_err()
    {
        debug!("事件通道拥塞或已关闭，丢弃一条事件");
    }
}

/// 连接结束原因。
enum ConnOutcome {
    Cancelled,
    Unsupported(String),
    Auth(String),
    Disconnected {
        reason: String,
        lasted: Option<Duration>,
    },
}

/// 设备任务主循环：重连退避 + 连接生命周期。
async fn device_task(
    rt: Arc<DeviceRuntime>,
    events: mpsc::Sender<AdapterEvent>,
    cancel: CancellationToken,
    inner: Arc<Inner>,
) {
    let mut cmd_rx = match lock(&rt.cmd_rx).take() {
        Some(rx) => rx,
        None => return,
    };
    let mut backoff = INITIAL_BACKOFF;
    let mut advertised_online = false;
    let mut offline_since: Option<Instant> = None;
    loop {
        if cancel.is_cancelled() {
            break;
        }
        rt.set_status(DeviceStatus::Connecting);
        let outcome = run_connection(
            &rt,
            &events,
            &cancel,
            &inner,
            &mut cmd_rx,
            &mut advertised_online,
        )
        .await;
        match outcome {
            ConnOutcome::Cancelled => break,
            ConnOutcome::Unsupported(msg) => {
                warn!(device = %rt.cfg.id, "设备仅支持云端控制（TLS 新固件），本适配器不尝试绕过: {msg}");
                if advertised_online {
                    emit(
                        &events,
                        dwell_core::online_event(rt.device_id.clone(), false, now_ms()),
                    )
                    .await;
                }
                rt.set_status(DeviceStatus::Unsupported(msg));
                cancel.cancelled().await;
                break;
            }
            ConnOutcome::Auth(msg) => {
                warn!(device = %rt.cfg.id, "鉴权失败（token/key 不匹配或设备拒绝），停止重试: {msg}");
                if advertised_online {
                    emit(
                        &events,
                        dwell_core::online_event(rt.device_id.clone(), false, now_ms()),
                    )
                    .await;
                }
                rt.set_status(DeviceStatus::AuthFailed(msg));
                cancel.cancelled().await;
                break;
            }
            ConnOutcome::Disconnected { reason, lasted } => {
                if lasted.is_some() {
                    offline_since = Some(Instant::now());
                }
                if advertised_online
                    && offline_since
                        .map(|since| since.elapsed() >= inner.config.offline_grace)
                        .unwrap_or(true)
                {
                    advertised_online = false;
                    offline_since = None;
                    emit(
                        &events,
                        dwell_core::online_event(rt.device_id.clone(), false, now_ms()),
                    )
                    .await;
                }
                rt.set_status(DeviceStatus::Offline(reason.clone()));
                if matches!(lasted, Some(d) if d >= STABLE_CONNECTION) {
                    backoff = INITIAL_BACKOFF;
                }
                info!(
                    device = %rt.cfg.id,
                    "连接断开: {reason}；{}ms 后重连",
                    backoff.as_millis()
                );
                tokio::select! {
                    _ = cancel.cancelled() => break,
                    _ = tokio::time::sleep(backoff) => {}
                }
                if advertised_online
                    && offline_since
                        .map(|since| since.elapsed() >= inner.config.offline_grace)
                        .unwrap_or(false)
                {
                    advertised_online = false;
                    offline_since = None;
                    emit(
                        &events,
                        dwell_core::online_event(rt.device_id.clone(), false, now_ms()),
                    )
                    .await;
                }
                backoff = (backoff * 2).min(MAX_BACKOFF);
            }
        }
    }
    drain_commands(&mut cmd_rx, &rt.cfg.id, "适配器已停止");
    rt.set_status(DeviceStatus::NotConnected);
    debug!(device = %rt.cfg.id, "设备任务已退出");
}

fn fail_pending(pending: &mut Option<Pending>, err: AdapterError) {
    if let Some(p) = pending.take() {
        let _ = p.reply.send(Err(err));
    }
}

fn drain_commands(cmd_rx: &mut mpsc::Receiver<DeviceRequest>, cfg_id: &str, why: &str) {
    while let Ok(req) = cmd_rx.try_recv() {
        let _ = req.reply.send(Err(AdapterError::NotConnected(format!(
            "设备 {cfg_id}: {why}"
        ))));
    }
}

/// 已下发、等待设备确认的命令。
struct Pending {
    capability: &'static str,
    expected: Value,
    reply: oneshot::Sender<AdapterResult<()>>,
    deadline: Instant,
}

/// 读取侧错误。
enum ReadErr {
    Closed,
    Io(String),
    Protocol(SecurityError),
    DeviceError,
}

impl fmt::Display for ReadErr {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ReadErr::Closed => write!(f, "设备关闭了连接"),
            ReadErr::Io(e) => write!(f, "读取失败: {e}"),
            ReadErr::Protocol(e) => write!(f, "8370 帧错误: {e}"),
            ReadErr::DeviceError => write!(f, "设备返回 ERROR（协议/鉴权错误）"),
        }
    }
}

fn disconnected_from_read(e: ReadErr, lasted: Option<Duration>) -> ConnOutcome {
    ConnOutcome::Disconnected {
        reason: e.to_string(),
        lasted,
    }
}

enum SendErr {
    Cancelled,
    Failed(String),
}

impl fmt::Display for SendErr {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            SendErr::Cancelled => write!(f, "已取消"),
            SendErr::Failed(e) => write!(f, "{e}"),
        }
    }
}

async fn write_wire(
    writer: &mut OwnedWriteHalf,
    wire: &[u8],
    cancel: &CancellationToken,
) -> Result<(), SendErr> {
    tokio::select! {
        _ = cancel.cancelled() => Err(SendErr::Cancelled),
        r = timeout(WRITE_TIMEOUT, writer.write_all(wire)) => match r {
            Ok(Ok(())) => Ok(()),
            Ok(Err(e)) => Err(SendErr::Failed(format!("写入 socket 失败: {e}"))),
            Err(_) => Err(SendErr::Failed(format!("写入 socket 超时（{}s）", WRITE_TIMEOUT.as_secs()))),
        }
    }
}

/// 用发送侧会话加密并写出一个 AA 帧（自动包成 5a5a 数据包）。
async fn send_aa(
    writer: &mut OwnedWriteHalf,
    tx_sec: &mut LocalSecurity,
    appliance_id: u64,
    aa_frame: &[u8],
    cancel: &CancellationToken,
) -> Result<(), SendErr> {
    let packet_bytes = packet::wrap_aa_frame(appliance_id, aa_frame);
    let wire = tx_sec
        .encode_8370(&packet_bytes, crypto::MSGTYPE_ENCRYPTED_REQUEST)
        .map_err(|e| SendErr::Failed(format!("8370 加密失败: {e}")))?;
    write_wire(writer, &wire, cancel).await
}

/// 发送心跳：5a5a 心跳包（56 字节）经 0x6 加密帧发送。
async fn send_heartbeat(
    writer: &mut OwnedWriteHalf,
    tx_sec: &mut LocalSecurity,
    appliance_id: u64,
    cancel: &CancellationToken,
) -> Result<(), SendErr> {
    let packet_bytes = packet::heartbeat_packet(appliance_id);
    let wire = tx_sec
        .encode_8370(&packet_bytes, crypto::MSGTYPE_ENCRYPTED_REQUEST)
        .map_err(|e| SendErr::Failed(format!("8370 加密失败: {e}")))?;
    write_wire(writer, &wire, cancel).await
}

/// 从 socket 读取一段数据并解码出其中的完整 AA 帧明文。
async fn read_aa_payloads(
    reader: &mut BufReader<OwnedReadHalf>,
    rx_buf: &mut Vec<u8>,
    rx_sec: &mut LocalSecurity,
) -> Result<Vec<Vec<u8>>, ReadErr> {
    let mut tmp = [0u8; READ_CHUNK];
    let n = reader
        .read(&mut tmp)
        .await
        .map_err(|e| ReadErr::Io(e.to_string()))?;
    if n == 0 {
        return Err(ReadErr::Closed);
    }
    rx_buf.extend_from_slice(&tmp[..n]);
    if rx_buf.len() > MAX_RX_BUFFER {
        return Err(ReadErr::Protocol(SecurityError::InvalidLength));
    }
    let (frames, rest) = rx_sec.decode_8370(rx_buf).map_err(|e| {
        let raw: String = rx_buf.iter().map(|b| format!("{b:02x}")).collect();
        debug!(raw = %raw, "8370 解码失败: {e}");
        ReadErr::Protocol(e)
    })?;
    *rx_buf = rest;
    let mut out = Vec::new();
    for f in frames {
        if f == b"ERROR" {
            return Err(ReadErr::DeviceError);
        }
        match packet::open_5a5a_packet(&f) {
            Ok(Some(aa)) => {
                trace!(
                    len = aa.len(),
                    msg_type = aa.get(9).copied().unwrap_or(0),
                    body_type = aa.get(12).copied().unwrap_or(0),
                    "收到 AA 帧"
                );
                out.push(aa)
            }
            Ok(None) => debug!("忽略心跳/非数据 5a5a 包"),
            Err(e) => {
                let raw: String = f.iter().map(|b| format!("{b:02x}")).collect();
                warn!(raw = %raw, "忽略非法 5a5a 数据包: {e}");
            }
        }
    }
    Ok(out)
}

/// 握手阶段读取到的结果。
enum HandshakeRead {
    Frame(Vec<u8>),
    Unsupported(String),
    Closed(String),
    Timeout,
    Cancelled,
}

/// 读取 8370 握手响应（msgtype 0x1 加密响应 72 字节，或 0xF 明文 ERROR 13 字节）。
/// 识别到 5a5a（TLS 新固件 8370 替代通道）或真 TLS 记录（0x16 0x03）时返回 `Unsupported`。
async fn read_handshake_frame(
    reader: &mut BufReader<OwnedReadHalf>,
    cancel: &CancellationToken,
) -> HandshakeRead {
    let deadline = Instant::now() + HANDSHAKE_TIMEOUT;
    let mut hdr = [0u8; 6];
    let mut got = 0usize;
    while got < 6 {
        let n = tokio::select! {
            _ = cancel.cancelled() => return HandshakeRead::Cancelled,
            r = timeout_at(deadline, reader.read(&mut hdr[got..])) => match r {
                Ok(Ok(n)) => n,
                Ok(Err(e)) => return HandshakeRead::Closed(format!("读取握手响应失败: {e}")),
                Err(_) => return HandshakeRead::Timeout,
            }
        };
        if n == 0 {
            break;
        }
        got += n;
        if got >= 2 {
            let magic = [hdr[0], hdr[1]];
            if magic == [0x5A, 0x5A] || magic == [0x16, 0x03] {
                return HandshakeRead::Unsupported(TLS_UNSUPPORTED_MSG.to_string());
            }
        }
    }
    if got < 6 {
        return HandshakeRead::Closed(format!("握手响应不完整（收到 {got} 字节）"));
    }
    if hdr[0..2] != crypto::HEADER_8370 || hdr[4] != crypto::HEADER_4TH {
        return HandshakeRead::Closed(format!("非法的 8370 握手响应头: {hdr:02x?}"));
    }
    if hdr[5] >> 4 != 0 {
        return HandshakeRead::Closed("8370 握手响应 padding 非 0".to_string());
    }
    let msgtype = hdr[5] & 0x0F;
    let declared = u16::from_be_bytes([hdr[2], hdr[3]]) as usize + 8;
    let expected = match msgtype {
        crypto::MSGTYPE_HANDSHAKE_RESPONSE => 72usize,
        crypto::MSGTYPE_PLAINTEXT => 13usize,
        other => return HandshakeRead::Closed(format!("意外的握手响应类型 0x{other:x}")),
    };
    if declared != expected {
        return HandshakeRead::Closed(format!("握手响应长度异常: {declared}（期望 {expected}）"));
    }
    let mut frame = hdr.to_vec();
    let mut rest = vec![0u8; declared - 6];
    let mut filled = 0usize;
    while filled < rest.len() {
        let n = tokio::select! {
            _ = cancel.cancelled() => return HandshakeRead::Cancelled,
            r = timeout_at(deadline, reader.read(&mut rest[filled..])) => match r {
                Ok(Ok(n)) => n,
                Ok(Err(e)) => return HandshakeRead::Closed(format!("读取握手响应失败: {e}")),
                Err(_) => return HandshakeRead::Timeout,
            }
        };
        if n == 0 {
            return HandshakeRead::Closed("握手响应被截断".to_string());
        }
        filled += n;
    }
    frame.extend_from_slice(&rest);
    HandshakeRead::Frame(frame)
}

/// 把一帧 AA 报文应用到共享状态，返回变化的属性列表（非本类型状态帧返回 `None`）。
fn apply_frame(state: &Mutex<DeviceState>, frame: &AaFrame) -> Option<Vec<(String, Value)>> {
    let mut st = lock(state);
    st.apply_frame(frame)
}

/// 组装 `DeviceUpsert` 的 `Device`（含当前全部属性与能力）。
fn build_device(rt: &DeviceRuntime, inner: &Inner) -> Device {
    let props = {
        let st = lock(&rt.state);
        st.properties()
    };
    let name = rt
        .cfg
        .name
        .clone()
        .unwrap_or_else(|| format!("美的设备 {}", rt.cfg.id));
    let mut dev = Device::new(
        rt.device_id.clone(),
        name,
        rt.cfg.kind.dwell_device_type(),
        Eco::Midea,
        PROTO,
    );
    dev.home_id = inner.config.home_id.clone();
    dev.model = rt.cfg.model.clone();
    dev.ip = Some(rt.cfg.ip.clone());
    dev.online = true;
    dev.capabilities = rt
        .cfg
        .kind
        .capabilities()
        .iter()
        .map(|s| s.to_string())
        .collect();
    dev.properties = props;
    dev.updated_at = now_ms();
    dev
}

/// 单次连接生命周期：TCP → token 握手 → 派生会话密钥 → A0 协议探测 → 首次状态 →
/// Upsert → 周期轮询/心跳/命令/上报循环，直到断开或取消。
async fn run_connection(
    rt: &Arc<DeviceRuntime>,
    events: &mpsc::Sender<AdapterEvent>,
    cancel: &CancellationToken,
    inner: &Arc<Inner>,
    cmd_rx: &mut mpsc::Receiver<DeviceRequest>,
    advertised_online: &mut bool,
) -> ConnOutcome {
    let addr = format!("{}:{}", rt.cfg.ip.trim(), rt.cfg.port);
    // 1. TCP 建连
    let stream = tokio::select! {
        _ = cancel.cancelled() => return ConnOutcome::Cancelled,
        r = timeout(CONNECT_TIMEOUT, TcpStream::connect(&addr)) => match r {
            Ok(Ok(s)) => s,
            Ok(Err(e)) => return ConnOutcome::Disconnected { reason: format!("TCP 连接 {addr} 失败: {e}"), lasted: None },
            Err(_) => return ConnOutcome::Disconnected { reason: format!("TCP 连接 {addr} 超时（{}s）", CONNECT_TIMEOUT.as_secs()), lasted: None },
        }
    };
    let _ = stream.set_nodelay(true);
    let (read_half, mut writer) = stream.into_split();
    let mut reader = BufReader::new(read_half);

    // 2. token 握手请求
    let mut sec = LocalSecurity::new();
    let handshake = sec.encode_handshake_request(&rt.cfg.token);
    if let Err(e) = write_wire(&mut writer, &handshake, cancel).await {
        return match e {
            SendErr::Cancelled => ConnOutcome::Cancelled,
            SendErr::Failed(msg) => ConnOutcome::Disconnected {
                reason: format!("发送握手请求失败: {msg}"),
                lasted: None,
            },
        };
    }

    // 3. 握手响应
    let frame = match read_handshake_frame(&mut reader, cancel).await {
        HandshakeRead::Frame(f) => f,
        HandshakeRead::Unsupported(msg) => return ConnOutcome::Unsupported(msg),
        HandshakeRead::Closed(reason) => {
            return ConnOutcome::Disconnected {
                reason,
                lasted: None,
            }
        }
        HandshakeRead::Timeout => {
            return ConnOutcome::Disconnected {
                reason: format!("握手响应超时（{}s）", HANDSHAKE_TIMEOUT.as_secs()),
                lasted: None,
            }
        }
        HandshakeRead::Cancelled => return ConnOutcome::Cancelled,
    };
    let msgtype = frame[5] & 0x0F;
    if msgtype == crypto::MSGTYPE_PLAINTEXT {
        if &frame[8..] == b"ERROR" {
            return ConnOutcome::Auth("设备拒绝 token（明文 ERROR 响应）".to_string());
        }
        return ConnOutcome::Disconnected {
            reason: "明文握手响应内容非法".to_string(),
            lasted: None,
        };
    }
    let response = &frame[8..];
    if let Err(e) = sec.derive_tcp_key(response, &rt.cfg.key) {
        return match e {
            SecurityError::AuthRejected => {
                ConnOutcome::Auth("设备拒绝 token/key（ERROR）".to_string())
            }
            SecurityError::SignMismatch => {
                ConnOutcome::Auth("握手响应签名校验失败：key 与设备不匹配".to_string())
            }
            SecurityError::InvalidPadding => {
                ConnOutcome::Auth("握手响应解密失败（padding 非法）：key 与设备不匹配".to_string())
            }
            other => ConnOutcome::Disconnected {
                reason: format!("握手密钥派生失败: {other}"),
                lasted: None,
            },
        };
    }
    let Some((mut tx_sec, mut rx_sec)) = sec.fork_data_session() else {
        return ConnOutcome::Disconnected {
            reason: "会话密钥未建立".to_string(),
            lasted: None,
        };
    };
    drop(sec);
    debug!(device = %rt.cfg.id, "token 握手完成，会话密钥已派生");

    // 4. A0 协议版本探测（失败/超时沿用 0，与源码一致）
    let a0 = packet::build_query_appliance(rt.cfg.kind);
    if let Err(e) = send_aa(&mut writer, &mut tx_sec, rt.appliance_id, &a0, cancel).await {
        return match e {
            SendErr::Cancelled => ConnOutcome::Cancelled,
            SendErr::Failed(msg) => ConnOutcome::Disconnected {
                reason: format!("发送 A0 查询失败: {msg}"),
                lasted: None,
            },
        };
    }
    let mut rx_buf: Vec<u8> = Vec::new();
    let mut protocol_version: u8 = 0;
    let a0_deadline = Instant::now() + A0_TIMEOUT;
    let mut got_a0 = false;
    while !got_a0 {
        tokio::select! {
            _ = cancel.cancelled() => return ConnOutcome::Cancelled,
            r = timeout_at(a0_deadline, read_aa_payloads(&mut reader, &mut rx_buf, &mut rx_sec)) => match r {
                Err(_) => {
                    debug!(device = %rt.cfg.id, "A0 协议版本探测超时，沿用 protocol_version=0");
                    break;
                }
                Ok(Err(e)) => return disconnected_from_read(e, None),
                Ok(Ok(payloads)) => {
                    inner.last_seen_at.store(now_ms(), Ordering::Relaxed);
                    for aa in payloads {
                        if let Some(f) = packet::parse_aa_frame(&aa) {
                            if f.message_type == msg_type::QUERY_APPLIANCE {
                                protocol_version = f.protocol_version;
                                got_a0 = true;
                            }
                        }
                    }
                }
            }
        }
    }
    debug!(device = %rt.cfg.id, protocol_version, "A0 探测完成");

    // 5. 首次全量状态查询
    let query = {
        let st = lock(&rt.state);
        st.build_query(protocol_version)
    };
    if let Err(e) = send_aa(&mut writer, &mut tx_sec, rt.appliance_id, &query, cancel).await {
        return match e {
            SendErr::Cancelled => ConnOutcome::Cancelled,
            SendErr::Failed(msg) => ConnOutcome::Disconnected {
                reason: format!("发送首次状态查询失败: {msg}"),
                lasted: None,
            },
        };
    }
    let state_deadline = Instant::now() + STATE_TIMEOUT;
    let mut got_state = false;
    while !got_state {
        tokio::select! {
            _ = cancel.cancelled() => return ConnOutcome::Cancelled,
            r = timeout_at(state_deadline, read_aa_payloads(&mut reader, &mut rx_buf, &mut rx_sec)) => match r {
                Err(_) => return ConnOutcome::Disconnected { reason: format!("首次状态查询超时（{}s 内未收到设备状态报文）", STATE_TIMEOUT.as_secs()), lasted: None },
                Ok(Err(e)) => return disconnected_from_read(e, None),
                Ok(Ok(payloads)) => {
                    inner.last_seen_at.store(now_ms(), Ordering::Relaxed);
                    for aa in payloads {
                        let Some(f) = packet::parse_aa_frame(&aa) else {
                            debug!(device = %rt.cfg.id, "忽略无法解析的 AA 帧（{} 字节）", aa.len());
                            continue;
                        };
                        if f.message_type == msg_type::QUERY_APPLIANCE && f.body.len() >= 2 {
                            protocol_version = f.protocol_version;
                            continue;
                        }
                        if apply_frame(&rt.state, &f).is_some() {
                            got_state = true;
                        }
                    }
                }
            }
        }
    }

    // 6. 上线：DeviceUpsert（带初始 properties）+ Online(true)
    let connected_at = Instant::now();
    let device = build_device(rt, inner);
    emit(events, AdapterEvent::DeviceUpsert { device }).await;
    // 首次连接与重连都显式发 Online(true)；断开时由 device_task 发 Online(false)。
    emit(
        events,
        dwell_core::online_event(rt.device_id.clone(), true, now_ms()),
    )
    .await;
    *advertised_online = true;
    rt.set_status(DeviceStatus::Online);
    info!(device = %rt.cfg.id, "已连接并完成首次状态同步");

    // 7. 稳态循环
    let poll_interval = inner.config.poll_interval;
    let mut poll_at = Instant::now() + poll_interval;
    let mut heartbeat_at = Instant::now() + HEARTBEAT_INTERVAL;
    let mut last_rx = Instant::now();
    let mut pending: Option<Pending> = None;
    let mut disconnect_reason: Option<String> = None;

    loop {
        if cancel.is_cancelled() {
            fail_pending(
                &mut pending,
                AdapterError::NotConnected(format!("设备 {} 适配器正在关闭", rt.cfg.id)),
            );
            drain_commands(cmd_rx, &rt.cfg.id, "适配器正在关闭");
            return ConnOutcome::Cancelled;
        }
        let pending_at = pending
            .as_ref()
            .map(|p| p.deadline)
            .unwrap_or_else(|| Instant::now() + Duration::from_secs(3600));
        tokio::select! {
            biased;
            _ = cancel.cancelled() => {
                fail_pending(&mut pending, AdapterError::NotConnected(format!("设备 {} 适配器正在关闭", rt.cfg.id)));
                drain_commands(cmd_rx, &rt.cfg.id, "适配器正在关闭");
                return ConnOutcome::Cancelled;
            }
            req = cmd_rx.recv(), if pending.is_none() => {
                match req {
                    Some(req) => {
                        let planned = {
                            let st = lock(&rt.state);
                            st.plan_command(&req.cmd.capability, &req.cmd.value)
                        };
                        match planned {
                            Err(e) => { let _ = req.reply.send(Err(e)); }
                            Ok(None) => {
                                let _ = req.reply.send(Err(AdapterError::Unsupported(format!(
                                    "设备 {} 不支持能力 {}", rt.cfg.id, req.cmd.capability
                                ))));
                            }
                            Ok(Some(plan)) => {
                                match send_aa(&mut writer, &mut tx_sec, rt.appliance_id, &plan.frame, cancel).await {
                                    Ok(()) => {
                                        debug!(device = %rt.cfg.id, capability = plan.capability, "已下发控制命令，等待设备确认");
                                        pending = Some(Pending {
                                            capability: plan.capability,
                                            expected: plan.expected,
                                            reply: req.reply,
                                            deadline: Instant::now() + COMMAND_TIMEOUT,
                                        });
                                    }
                                    Err(SendErr::Cancelled) => {
                                        let _ = req.reply.send(Err(AdapterError::NotConnected(format!("设备 {} 适配器正在关闭", rt.cfg.id))));
                                        fail_pending(&mut pending, AdapterError::NotConnected(format!("设备 {} 适配器正在关闭", rt.cfg.id)));
                                        drain_commands(cmd_rx, &rt.cfg.id, "适配器正在关闭");
                                        return ConnOutcome::Cancelled;
                                    }
                                    Err(SendErr::Failed(msg)) => {
                                        let _ = req.reply.send(Err(AdapterError::Offline(format!("设备 {} 发送命令失败: {msg}", rt.cfg.id))));
                                        disconnect_reason = Some(format!("发送命令失败: {msg}"));
                                    }
                                }
                            }
                        }
                    }
                    None => { disconnect_reason = Some("命令通道已关闭".to_string()); }
                }
            }
            _ = sleep_until(poll_at) => {
                let query = {
                    let st = lock(&rt.state);
                    st.build_query(protocol_version)
                };
                match send_aa(&mut writer, &mut tx_sec, rt.appliance_id, &query, cancel).await {
                    Ok(()) => debug!(device = %rt.cfg.id, "周期状态查询已发送"),
                    Err(SendErr::Cancelled) => {
                        fail_pending(&mut pending, AdapterError::NotConnected(format!("设备 {} 适配器正在关闭", rt.cfg.id)));
                        drain_commands(cmd_rx, &rt.cfg.id, "适配器正在关闭");
                        return ConnOutcome::Cancelled;
                    }
                    Err(SendErr::Failed(msg)) => { disconnect_reason = Some(format!("发送查询失败: {msg}")); }
                }
                poll_at = Instant::now() + poll_interval;
            }
            _ = sleep_until(heartbeat_at) => {
                match send_heartbeat(&mut writer, &mut tx_sec, rt.appliance_id, cancel).await {
                    Ok(()) => debug!(device = %rt.cfg.id, "心跳已发送"),
                    Err(SendErr::Cancelled) => {
                        fail_pending(&mut pending, AdapterError::NotConnected(format!("设备 {} 适配器正在关闭", rt.cfg.id)));
                        drain_commands(cmd_rx, &rt.cfg.id, "适配器正在关闭");
                        return ConnOutcome::Cancelled;
                    }
                    Err(SendErr::Failed(msg)) => { disconnect_reason = Some(format!("发送心跳失败: {msg}")); }
                }
                heartbeat_at = Instant::now() + HEARTBEAT_INTERVAL;
            }
            _ = sleep_until(pending_at), if pending.is_some() => {
                if let Some(p) = pending.take() {
                    warn!(device = %rt.cfg.id, capability = p.capability, "等待设备确认超时");
                    let _ = p.reply.send(Err(AdapterError::Timeout(format!(
                        "设备 {} 在 {}s 内未确认 {} 命令",
                        rt.cfg.id, COMMAND_TIMEOUT.as_secs(), p.capability
                    ))));
                }
            }
            res = read_aa_payloads(&mut reader, &mut rx_buf, &mut rx_sec) => {
                match res {
                    Err(e) => { disconnect_reason = Some(e.to_string()); }
                    Ok(payloads) => {
                        last_rx = Instant::now();
                        inner.last_seen_at.store(now_ms(), Ordering::Relaxed);
                        for aa in payloads {
                            let Some(f) = packet::parse_aa_frame(&aa) else {
                                debug!(device = %rt.cfg.id, "忽略无法解析的 AA 帧（{} 字节）", aa.len());
                                continue;
                            };
                            if f.message_type == msg_type::QUERY_APPLIANCE && f.body.len() >= 2 {
                                if f.protocol_version != protocol_version {
                                    protocol_version = f.protocol_version;
                                    debug!(device = %rt.cfg.id, protocol_version, "设备协议版本更新");
                                }
                                continue;
                            }
                            if let Some(diff) = apply_frame(&rt.state, &f) {
                                if !diff.is_empty() {
                                    let mut patch = PropertyPatch::new(rt.device_id.clone(), now_ms());
                                    for (k, v) in diff {
                                        patch.properties.insert(k, v);
                                    }
                                    emit(events, AdapterEvent::State(patch.source("midea-lan"))).await;
                                }
                                let confirmed = match pending.as_ref() {
                                    Some(p) => {
                                        let st = lock(&rt.state);
                                        st.confirms(p.capability, &p.expected)
                                    }
                                    None => false,
                                };
                                if confirmed {
                                    if let Some(p) = pending.take() {
                                        let _ = p.reply.send(Ok(()));
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
        if disconnect_reason.is_none() && last_rx.elapsed() > READ_IDLE_TIMEOUT {
            disconnect_reason = Some(format!(
                "{}s 内未收到设备任何数据（读空闲超时）",
                READ_IDLE_TIMEOUT.as_secs()
            ));
        }
        if let Some(reason) = disconnect_reason.take() {
            fail_pending(
                &mut pending,
                AdapterError::Offline(format!("设备 {} 连接断开: {reason}", rt.cfg.id)),
            );
            drain_commands(cmd_rx, &rt.cfg.id, &format!("连接断开: {reason}"));
            return ConnOutcome::Disconnected {
                reason,
                lasted: Some(connected_at.elapsed()),
            };
        }
    }
}
