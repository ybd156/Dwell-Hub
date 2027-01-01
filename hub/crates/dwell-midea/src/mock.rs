//! 假美的设备：进程内 TCP 服务器，使用与真实协议**完全相同**的帧格式、握手与加解密
//! （`crypto` / `packet` 模块），仅把设备侧的随机数与密钥换成确定性测试值。
//!
//! 用途：`dwell-midea` 的端到端测试与 `dwell-sim` 的设备模拟。**Mock 通过 ≠ 真机验证**：
//! 本模块模拟的是按 `midea_ac_lan` 源码实现的设备行为，未经真机抓包比对。
//!
//! ```no_run
//! use dwell_midea::mock::{MockMidea, MockMideaDevice};
//!
//! # async fn demo() {
//! let mock = MockMidea::start(vec![MockMideaDevice::ac("1234567890")]);
//! let cfg = mock.config();
//! // let adapter = MideaAdapter::connect(cfg).unwrap();
//! mock.push_property("midea:1234567890", "on", serde_json::json!(true)).unwrap();
//! mock.shutdown();
//! # }
//! ```

use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use rand::RngCore as _;
use serde_json::{Map, Value};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::tcp::OwnedWriteHalf;
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{mpsc, watch};
use tokio::task::JoinHandle;
use tracing::{debug, warn};

use crate::adapter::{parse_appliance_id, MideaConfig, MideaDeviceConfig, KEY_LEN, TOKEN_LEN};
use crate::protocol::ac::{self, AcState};
use crate::protocol::crypto;
use crate::protocol::e2::E2State;
use crate::protocol::e3::E3State;
use crate::protocol::packet::{self, AaFrame};
use crate::protocol::{diff_properties, msg_type, value_as_f64, MideaKind, PROP_OUTDOOR};
use dwell_core::{cap, prop};

const MOCK_PROTOCOL_VERSION: u8 = 3;
const MAX_CLIENT_BUFFER: usize = 64 * 1024;
/// 模拟设备单次握手/读循环的读块大小。
const READ_CHUNK: usize = 2048;

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// 确定性测试 token（64 字节；仅用于 Mock，不是真实凭据）。
fn mock_token_for(appliance_id: u64) -> Vec<u8> {
    (0..TOKEN_LEN as u64)
        .map(|i| {
            appliance_id
                .wrapping_mul(31)
                .wrapping_add(i.wrapping_mul(7).wrapping_add(0x11))
                .to_le_bytes()[0]
        })
        .collect()
}

/// 确定性测试 key（32 字节；仅用于 Mock）。
fn mock_key_for(appliance_id: u64) -> Vec<u8> {
    (0..KEY_LEN as u64)
        .map(|i| {
            appliance_id
                .wrapping_mul(131)
                .wrapping_add(i.wrapping_mul(13).wrapping_add(0x5A))
                .to_le_bytes()[0]
        })
        .collect()
}

/// Mock 设备描述。
#[derive(Debug, Clone)]
pub struct MockMideaDevice {
    /// 设备 ID：`midea:<applianceId>`、裸十进制或 `0x` 十六进制。
    pub id: String,
    /// 机型（决定报文布局）。
    pub kind: MideaKind,
    /// 展示名称。
    pub name: Option<String>,
    /// 型号。
    pub model: Option<String>,
    /// 初始属性（`dwell_core::prop::*` 键）；不合法的键值会被忽略并记录 warn。
    pub initial: Vec<(String, Value)>,
}

impl MockMideaDevice {
    /// 新建空调 Mock 设备。
    pub fn ac(id: impl Into<String>) -> Self {
        Self {
            id: id.into(),
            kind: MideaKind::Ac,
            name: None,
            model: None,
            initial: Vec::new(),
        }
    }

    /// 新建电热水器（E2）Mock 设备。
    pub fn electric_water_heater(id: impl Into<String>) -> Self {
        Self {
            id: id.into(),
            kind: MideaKind::ElectricWaterHeater,
            name: None,
            model: None,
            initial: Vec::new(),
        }
    }

    /// 新建燃气热水器（E3）Mock 设备。
    pub fn gas_water_heater(id: impl Into<String>) -> Self {
        Self {
            id: id.into(),
            kind: MideaKind::GasWaterHeater,
            name: None,
            model: None,
            initial: Vec::new(),
        }
    }

    /// 设置展示名称。
    pub fn with_name(mut self, name: impl Into<String>) -> Self {
        self.name = Some(name.into());
        self
    }

    /// 设置型号。
    pub fn with_model(mut self, model: impl Into<String>) -> Self {
        self.model = Some(model.into());
        self
    }

    /// 追加初始属性。
    pub fn with_initial(mut self, props: impl IntoIterator<Item = (&'static str, Value)>) -> Self {
        for (k, v) in props {
            self.initial.push((k.to_string(), v));
        }
        self
    }
}

/// 设备收到的一条控制命令（供测试断言）。
#[derive(Debug, Clone, PartialEq)]
pub struct MockCommand {
    /// dwell 设备标识 `midea:<applianceId>`。
    pub device_id: String,
    /// applianceId 数值。
    pub appliance_id: u64,
    /// AA 帧 device_type（0xAC / 0xE2 / 0xE3）。
    pub device_type: u8,
    /// AA 帧 message_type（控制命令恒为 0x02 set）。
    pub message_type: u8,
    /// body 首字节（body_type）。
    pub body_type: u8,
    /// 完整 AA body（含 body_type）。
    pub body: Vec<u8>,
    /// 该命令导致的属性变化。
    pub changed: Map<String, Value>,
}

/// 设备内部状态（设备视角的缓存）。
#[derive(Debug, Clone)]
enum MockState {
    Ac(AcState),
    E2(E2State),
    E3(E3State),
}

impl MockState {
    fn new(kind: MideaKind) -> Self {
        match kind {
            MideaKind::Ac => MockState::Ac(AcState::default()),
            MideaKind::ElectricWaterHeater => MockState::E2(E2State::default()),
            MideaKind::GasWaterHeater => MockState::E3(E3State::default()),
        }
    }

    fn device_type(&self) -> u8 {
        match self {
            MockState::Ac(_) => MideaKind::Ac.device_type(),
            MockState::E2(_) => MideaKind::ElectricWaterHeater.device_type(),
            MockState::E3(_) => MideaKind::GasWaterHeater.device_type(),
        }
    }

    fn properties(&self) -> Map<String, Value> {
        match self {
            MockState::Ac(s) => s.properties(),
            MockState::E2(s) => s.properties(),
            MockState::E3(s) => s.properties(),
        }
    }

    /// 直接修改内部状态（`set_raw_property` / 初始化用），不做任何网络通知。
    fn set_property(&mut self, key: &str, value: &Value) -> Result<(), String> {
        match self {
            MockState::Ac(s) => set_ac_property(s, key, value),
            MockState::E2(s) => set_e2_property(s, key, value),
            MockState::E3(s) => set_e3_property(s, key, value),
        }
    }

    /// 处理一条客户端 AA 帧，返回需要回给客户端的 AA 帧列表。
    fn handle_frame(&mut self, frame: &AaFrame, serial: u8) -> Vec<Vec<u8>> {
        let device_type = self.device_type();
        if frame.device_type != device_type {
            debug!(
                "mock: 忽略 device_type 不匹配的帧 0x{:02x}（本设备 0x{:02x}）",
                frame.device_type, device_type
            );
            return Vec::new();
        }
        match self {
            MockState::Ac(s) => handle_ac(s, frame, serial),
            MockState::E2(s) => handle_e2(s, frame, serial),
            MockState::E3(s) => handle_e3(s, frame, serial),
        }
    }

    /// 构造设备主动上报帧（notify）：AC 为 NOTIFY2/A0 + NOTIFY1/A1，E2/E3 为 NOTIFY1 全量状态。
    fn build_notify_frames(&self, serial: u8) -> Vec<Vec<u8>> {
        match self {
            MockState::Ac(s) => {
                let a0 = with_serial_crc(s.encode_a0_body(), serial);
                let a1 = with_serial_crc(s.encode_a1_body(), serial);
                vec![
                    packet::build_aa_frame(
                        MideaKind::Ac.device_type(),
                        MOCK_PROTOCOL_VERSION,
                        msg_type::NOTIFY2,
                        &a0,
                    ),
                    packet::build_aa_frame(
                        MideaKind::Ac.device_type(),
                        MOCK_PROTOCOL_VERSION,
                        msg_type::NOTIFY1,
                        &a1,
                    ),
                ]
            }
            MockState::E2(s) => {
                let body = s.encode_state_body();
                vec![packet::build_aa_frame(
                    MideaKind::ElectricWaterHeater.device_type(),
                    MOCK_PROTOCOL_VERSION,
                    msg_type::NOTIFY1,
                    &body,
                )]
            }
            MockState::E3(s) => {
                let body = s.encode_state_body();
                vec![packet::build_aa_frame(
                    MideaKind::GasWaterHeater.device_type(),
                    MOCK_PROTOCOL_VERSION,
                    msg_type::NOTIFY1,
                    &body,
                )]
            }
        }
    }
}

/// 在 body 末尾追加 `[serial, crc8]`。
fn with_serial_crc(mut payload: Vec<u8>, serial: u8) -> Vec<u8> {
    payload.push(serial);
    let crc = packet::crc8(&payload);
    payload.push(crc);
    payload
}

fn need_bool(key: &str, value: &Value) -> Result<bool, String> {
    value
        .as_bool()
        .ok_or_else(|| format!("属性 {key} 需要布尔值，收到 {value}"))
}

fn need_number(key: &str, value: &Value) -> Result<f64, String> {
    value_as_f64(value).ok_or_else(|| format!("属性 {key} 需要数值，收到 {value}"))
}

fn need_temp(key: &str, value: &Value, min: f64, max: f64, integer: bool) -> Result<f64, String> {
    let t = need_number(key, value)?;
    if !(min..=max).contains(&t) {
        return Err(format!("属性 {key}={t} 超出范围 {min}..={max}"));
    }
    if integer && (t - t.round()).abs() > 1e-9 {
        return Err(format!("属性 {key}={t} 必须为整数"));
    }
    Ok(if integer {
        t.round()
    } else {
        (t * 2.0).round() / 2.0
    })
}

fn set_opt_temp(key: &str, value: &Value) -> Result<Option<f64>, String> {
    if value.is_null() {
        return Ok(None);
    }
    Ok(Some(need_number(key, value)?))
}

fn set_ac_property(s: &mut AcState, key: &str, value: &Value) -> Result<(), String> {
    match key {
        prop::ON => s.power = need_bool(key, value)?,
        prop::MODE => {
            let mode = value
                .as_str()
                .ok_or_else(|| format!("属性 mode 需要字符串，收到 {value}"))?;
            s.mode = ac::mode_from_str(mode).ok_or_else(|| {
                format!("不支持的空调模式 {mode:?}（可选 auto/cool/dry/heat/fan）")
            })?;
        }
        prop::TARGET => {
            s.target_temperature =
                need_temp(key, value, ac::TEMPERATURE_MIN, ac::TEMPERATURE_MAX, false)?
        }
        prop::FAN => {
            let fan = value
                .as_str()
                .ok_or_else(|| format!("属性 fan 需要字符串，收到 {value}"))?;
            s.fan_speed =
                ac::fan_from_str(fan).ok_or_else(|| format!("不支持的空调风速 {fan:?}"))?;
        }
        prop::SWING => {
            let sw = value
                .as_str()
                .ok_or_else(|| format!("属性 swing 需要字符串，收到 {value}"))?;
            let (v, h) = ac::swing_from_str(sw).ok_or_else(|| {
                format!("不支持的摆风 {sw:?}（可选 off/vertical/horizontal/both）")
            })?;
            s.swing_vertical = v;
            s.swing_horizontal = h;
        }
        prop::INDOOR => s.indoor_temperature = set_opt_temp(key, value)?,
        PROP_OUTDOOR => s.outdoor_temperature = set_opt_temp(key, value)?,
        other => return Err(format!("空调不支持属性 {other}")),
    }
    Ok(())
}

fn set_e2_property(s: &mut E2State, key: &str, value: &Value) -> Result<(), String> {
    match key {
        prop::ON => s.power = need_bool(key, value)?,
        prop::TARGET => {
            s.target_temperature = need_temp(
                key,
                value,
                crate::protocol::e2::TEMPERATURE_MIN,
                crate::protocol::e2::TEMPERATURE_MAX,
                true,
            )?
        }
        prop::HEATING => s.heating = need_bool(key, value)?,
        prop::WATER_TEMP => s.current_temperature = set_opt_temp(key, value)?,
        prop::REMAIN_MIN => {
            let v = need_number(key, value)?;
            if v < 0.0 || v > f64::from(255u16 * 60 + 59) || (v - v.round()).abs() > 1e-9 {
                return Err(format!("属性 remain_min={v} 非法（应为 0..=15359 的整数）"));
            }
            s.heating_time_remaining = v.round() as u32;
        }
        prop::POWER_W => {
            let v = need_number(key, value)?;
            if v < 0.0 || v > 25500.0 || (v % 100.0).abs() > 1e-9 {
                return Err(format!(
                    "属性 power_w={v} 非法（应为 0..=25500 的 100 整数倍）"
                ));
            }
            s.heating_power = v.round() as u32;
        }
        other => return Err(format!("电热水器不支持属性 {other}")),
    }
    Ok(())
}

fn set_e3_property(s: &mut E3State, key: &str, value: &Value) -> Result<(), String> {
    match key {
        prop::ON => s.power = need_bool(key, value)?,
        prop::TARGET => {
            s.target_temperature = need_temp(
                key,
                value,
                crate::protocol::e3::TEMPERATURE_MIN,
                crate::protocol::e3::TEMPERATURE_MAX,
                true,
            )?
        }
        prop::HEATING => s.burning_state = need_bool(key, value)?,
        prop::WATER_TEMP => s.current_temperature = set_opt_temp(key, value)?,
        other => return Err(format!("燃气热水器不支持属性 {other}")),
    }
    Ok(())
}

fn a0_reply(device_type: u8) -> Vec<u8> {
    let mut body = vec![0u8; 19];
    body[0] = 0xA0;
    packet::build_aa_frame(
        device_type,
        MOCK_PROTOCOL_VERSION,
        msg_type::QUERY_APPLIANCE,
        &body,
    )
}

fn handle_ac(s: &mut AcState, frame: &AaFrame, serial: u8) -> Vec<Vec<u8>> {
    let dt = MideaKind::Ac.device_type();
    match (frame.message_type, frame.body.first().copied()) {
        (msg_type::QUERY_APPLIANCE, _) => vec![a0_reply(dt)],
        (msg_type::QUERY, Some(0x41)) => vec![packet::build_aa_frame(
            dt,
            MOCK_PROTOCOL_VERSION,
            msg_type::QUERY,
            &s.encode_c0_body(serial),
        )],
        (msg_type::SET, Some(0x40)) => match s.apply_state_set_body(&frame.body) {
            Ok(()) => vec![packet::build_aa_frame(
                dt,
                MOCK_PROTOCOL_VERSION,
                msg_type::SET,
                &s.encode_c0_body(serial),
            )],
            Err(e) => {
                warn!("mock AC: StateSet 解析失败: {e}");
                Vec::new()
            }
        },
        (msg_type::QUERY, Some(0xB5)) => {
            // 能力查询：本 Mock 只回最小合法结构（适配器不依赖它）。
            let body = with_serial_crc(vec![0xB5, 0x00], serial);
            vec![packet::build_aa_frame(
                dt,
                MOCK_PROTOCOL_VERSION,
                msg_type::QUERY,
                &body,
            )]
        }
        _ => {
            debug!(
                "mock AC: 未处理的帧 type=0x{:02x} bt={:?}",
                frame.message_type,
                frame.body.first()
            );
            Vec::new()
        }
    }
}

fn handle_e2(s: &mut E2State, frame: &AaFrame, _serial: u8) -> Vec<Vec<u8>> {
    let dt = MideaKind::ElectricWaterHeater.device_type();
    let reply_state = |s: &E2State, mt: u8| -> Vec<Vec<u8>> {
        let body = s.encode_state_body();
        vec![packet::build_aa_frame(dt, MOCK_PROTOCOL_VERSION, mt, &body)]
    };
    match (frame.message_type, frame.body.first().copied()) {
        (msg_type::QUERY_APPLIANCE, _) => vec![a0_reply(dt)],
        (msg_type::QUERY, Some(0x01)) => reply_state(s, msg_type::QUERY),
        (msg_type::SET, Some(0x01)) | (msg_type::SET, Some(0x02)) => {
            match s.apply_power_body(&frame.body) {
                Ok(()) => reply_state(s, msg_type::SET),
                Err(e) => {
                    warn!("mock E2: power 帧解析失败: {e}");
                    Vec::new()
                }
            }
        }
        (msg_type::SET, Some(0x14)) => match s.apply_new_protocol_body(&frame.body) {
            Ok(()) => reply_state(s, msg_type::SET),
            Err(e) => {
                warn!("mock E2: NewProtocolSet 解析失败: {e}");
                Vec::new()
            }
        },
        (msg_type::SET, Some(0x04)) => match s.apply_old_set_body(&frame.body) {
            Ok(()) => reply_state(s, msg_type::SET),
            Err(e) => {
                warn!("mock E2: MessageSet 解析失败: {e}");
                Vec::new()
            }
        },
        _ => {
            debug!(
                "mock E2: 未处理的帧 type=0x{:02x} bt={:?}",
                frame.message_type,
                frame.body.first()
            );
            Vec::new()
        }
    }
}

fn handle_e3(s: &mut E3State, frame: &AaFrame, _serial: u8) -> Vec<Vec<u8>> {
    let dt = MideaKind::GasWaterHeater.device_type();
    let reply_state = |s: &E3State, mt: u8| -> Vec<Vec<u8>> {
        let body = s.encode_state_body();
        vec![packet::build_aa_frame(dt, MOCK_PROTOCOL_VERSION, mt, &body)]
    };
    match (frame.message_type, frame.body.first().copied()) {
        (msg_type::QUERY_APPLIANCE, _) => vec![a0_reply(dt)],
        (msg_type::QUERY, Some(0x01)) => reply_state(s, msg_type::QUERY),
        (msg_type::SET, Some(0x01)) | (msg_type::SET, Some(0x02)) => {
            match s.apply_power_body(&frame.body) {
                Ok(()) => reply_state(s, msg_type::SET),
                Err(e) => {
                    warn!("mock E3: power 帧解析失败: {e}");
                    Vec::new()
                }
            }
        }
        (msg_type::SET, Some(0x14)) => match s.apply_new_protocol_body(&frame.body) {
            Ok(()) => reply_state(s, msg_type::SET),
            Err(e) => {
                warn!("mock E3: NewProtocolSet 解析失败: {e}");
                Vec::new()
            }
        },
        (msg_type::SET, Some(0x04)) => match s.apply_old_set_body(&frame.body) {
            Ok(()) => reply_state(s, msg_type::SET),
            Err(e) => {
                warn!("mock E3: MessageSet 解析失败: {e}");
                Vec::new()
            }
        },
        _ => {
            debug!(
                "mock E3: 未处理的帧 type=0x{:02x} bt={:?}",
                frame.message_type,
                frame.body.first()
            );
            Vec::new()
        }
    }
}

/// 一台 Mock 设备的共享状态。
struct MockDevice {
    appliance_id: u64,
    device_id: String,
    kind: MideaKind,
    name: Option<String>,
    model: Option<String>,
    token: Vec<u8>,
    key: Vec<u8>,
    state: Mutex<MockState>,
    /// 已连接客户端的上报发送端；连接任务退出时自行清理。
    conns: Mutex<Vec<mpsc::UnboundedSender<Vec<u8>>>>,
    commands: Mutex<Vec<MockCommand>>,
    serial: AtomicU8,
}

impl MockDevice {
    fn next_serial(&self) -> u8 {
        let v = self.serial.fetch_add(1, Ordering::Relaxed);
        (v % 250) + 1
    }

    fn push_notify(&self, frames: &[Vec<u8>]) {
        let conns = lock(&self.conns);
        for tx in conns.iter() {
            for f in frames {
                let _ = tx.send(f.clone());
            }
        }
    }
}

struct ServerShared {
    by_token: HashMap<Vec<u8>, Arc<MockDevice>>,
    devices: Vec<Arc<MockDevice>>,
    offline: AtomicBool,
    mute_commands: AtomicBool,
    port: u16,
    home_id: String,
    poll_interval: Duration,
}

/// Mock 服务器句柄。
pub struct MockMidea {
    shared: Arc<ServerShared>,
    shutdown_tx: watch::Sender<bool>,
    accept_task: Mutex<Option<JoinHandle<()>>>,
}

impl std::fmt::Debug for MockMidea {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MockMidea")
            .field("addr", &format_args!("127.0.0.1:{}", self.shared.port))
            .field("devices", &self.shared.devices.len())
            .finish()
    }
}

impl MockMidea {
    /// 启动 Mock 服务器（绑定 `127.0.0.1:0`），必须在 Tokio runtime 内调用。
    ///
    /// 无法解析 `id` 的设备会被跳过并记录 warn；`initial` 中非法的属性同样被跳过并记录 warn。
    pub fn start(devices: Vec<MockMideaDevice>) -> Self {
        let std_listener =
            std::net::TcpListener::bind("127.0.0.1:0").expect("MockMidea 绑定 127.0.0.1:0 失败");
        let addr: SocketAddr = std_listener
            .local_addr()
            .expect("MockMidea 读取本地监听地址失败");
        std_listener
            .set_nonblocking(true)
            .expect("MockMidea 设置非阻塞失败");
        let listener = TcpListener::from_std(std_listener)
            .expect("MockMidea::start 必须在 Tokio runtime 内调用");
        let port = addr.port();

        let mut built: Vec<Arc<MockDevice>> = Vec::new();
        let mut by_token: HashMap<Vec<u8>, Arc<MockDevice>> = HashMap::new();
        for d in devices {
            let Some(appliance_id) = parse_appliance_id(&d.id) else {
                warn!("mock: 跳过 id 非法的设备 {}", d.id);
                continue;
            };
            if built.iter().any(|b| b.appliance_id == appliance_id) {
                warn!("mock: 跳过重复 id 的设备 {}", d.id);
                continue;
            }
            let mut state = MockState::new(d.kind);
            for (k, v) in &d.initial {
                if let Err(e) = state.set_property(k, v) {
                    warn!("mock: 设备 {appliance_id} 初始属性 {k} 非法，已忽略: {e}");
                }
            }
            let token = mock_token_for(appliance_id);
            let key = mock_key_for(appliance_id);
            let dev = Arc::new(MockDevice {
                appliance_id,
                device_id: format!("midea:{appliance_id}"),
                kind: d.kind,
                name: d.name.clone(),
                model: d.model.clone(),
                token: token.clone(),
                key,
                state: Mutex::new(state),
                conns: Mutex::new(Vec::new()),
                commands: Mutex::new(Vec::new()),
                serial: AtomicU8::new(1),
            });
            by_token.insert(token, dev.clone());
            built.push(dev);
        }

        let shared = Arc::new(ServerShared {
            by_token,
            devices: built,
            offline: AtomicBool::new(false),
            mute_commands: AtomicBool::new(false),
            port,
            home_id: "mock-home".to_string(),
            poll_interval: Duration::from_secs(5),
        });
        let (shutdown_tx, mut shutdown_rx) = watch::channel(false);
        let shared_accept = shared.clone();
        let handle = tokio::runtime::Handle::current();
        let accept_task = handle.spawn(async move {
            loop {
                tokio::select! {
                    res = shutdown_rx.changed() => {
                        if res.is_err() || *shutdown_rx.borrow() {
                            break;
                        }
                    }
                    r = listener.accept() => match r {
                        Ok((stream, _peer)) => {
                            if shared_accept.offline.load(Ordering::Relaxed) {
                                // 模拟设备离线：直接关闭新连接。
                                drop(stream);
                                continue;
                            }
                            let shared = shared_accept.clone();
                            tokio::spawn(async move {
                                if let Err(e) = serve_connection(stream, shared).await {
                                    debug!("mock 连接结束: {e}");
                                }
                            });
                        }
                        Err(e) => {
                            warn!("mock accept 失败: {e}");
                            tokio::time::sleep(Duration::from_millis(50)).await;
                        }
                    }
                }
            }
        });
        Self {
            shared,
            shutdown_tx,
            accept_task: Mutex::new(Some(accept_task)),
        }
    }

    /// 生成指向本 Mock 服务器的 `MideaConfig`（每台设备独立 token/key，共享监听端口）。
    pub fn config(&self) -> MideaConfig {
        let devices = self
            .shared
            .devices
            .iter()
            .map(|d| MideaDeviceConfig {
                id: d.device_id.clone(),
                ip: "127.0.0.1".to_string(),
                port: self.shared.port,
                token: d.token.clone(),
                key: d.key.clone(),
                kind: d.kind,
                name: d.name.clone(),
                model: d.model.clone(),
            })
            .collect();
        MideaConfig {
            devices,
            home_id: self.shared.home_id.clone(),
            poll_interval: self.shared.poll_interval,
            offline_grace: Duration::from_millis(300),
        }
    }

    /// 监听端口。
    pub fn port(&self) -> u16 {
        self.shared.port
    }

    fn device(&self, appliance_id: &str) -> Option<Arc<MockDevice>> {
        let id = parse_appliance_id(appliance_id)?;
        self.shared
            .devices
            .iter()
            .find(|d| d.appliance_id == id)
            .cloned()
    }

    /// 读取设备当前内部状态（属性表）。`appliance_id` 可为 `midea:<dec>`、十进制或 `0x` 十六进制。
    pub fn state(&self, appliance_id: &str) -> Option<Map<String, Value>> {
        let dev = self.device(appliance_id)?;
        let st = lock(&dev.state);
        Some(st.properties())
    }

    /// 静默修改设备内部状态：不主动上报，客户端只能在下一次轮询（query 响应）时看到变化。
    pub fn set_raw_property(
        &self,
        appliance_id: &str,
        key: &str,
        value: Value,
    ) -> Result<(), String> {
        let dev = self
            .device(appliance_id)
            .ok_or_else(|| format!("mock: 未知设备 {appliance_id}"))?;
        let mut st = lock(&dev.state);
        st.set_property(key, &value)
    }

    /// 修改设备内部状态并立即向所有已连接客户端主动上报（notify）。
    /// 无客户端连接时仅更新状态。
    pub fn push_property(&self, appliance_id: &str, key: &str, value: Value) -> Result<(), String> {
        let dev = self
            .device(appliance_id)
            .ok_or_else(|| format!("mock: 未知设备 {appliance_id}"))?;
        let frames = {
            let mut st = lock(&dev.state);
            st.set_property(key, &value)?;
            st.build_notify_frames(dev.next_serial())
        };
        dev.push_notify(&frames);
        Ok(())
    }

    /// 不改状态，直接把当前完整状态作为主动上报发给所有已连接客户端。
    pub fn push_report(&self, appliance_id: &str) -> Result<(), String> {
        let dev = self
            .device(appliance_id)
            .ok_or_else(|| format!("mock: 未知设备 {appliance_id}"))?;
        let frames = {
            let st = lock(&dev.state);
            st.build_notify_frames(dev.next_serial())
        };
        dev.push_notify(&frames);
        Ok(())
    }

    /// 已收到的控制命令记录（按到达顺序）。
    pub fn received_commands(&self) -> Vec<MockCommand> {
        let mut out = Vec::new();
        for dev in &self.shared.devices {
            out.extend(lock(&dev.commands).iter().cloned());
        }
        out
    }

    /// 清空控制命令记录。
    pub fn clear_commands(&self) {
        for dev in &self.shared.devices {
            lock(&dev.commands).clear();
        }
    }

    /// 静默控制命令：`true` 时设备仍响应查询/心跳，但收到 SET 帧后既不执行也不回复
    /// （用于测试“命令等待设备确认超时” → `AdapterError::Timeout`）。
    pub fn set_mute_commands(&self, mute: bool) {
        self.shared.mute_commands.store(mute, Ordering::Relaxed);
    }

    /// 模拟设备离线：`true` 时断开所有现有连接并拒绝新连接；`false` 时恢复接受连接。
    pub fn set_offline(&self, offline: bool) {
        self.shared.offline.store(offline, Ordering::Relaxed);
        if offline {
            self.disconnect_all();
        }
    }

    /// 断开所有已建立的客户端连接（设备仍接受新连接）。
    pub fn disconnect_all(&self) {
        for dev in &self.shared.devices {
            lock(&dev.conns).clear();
        }
    }

    /// 停止服务器：关闭监听、断开连接。幂等；`Drop` 时也会调用。
    pub fn shutdown(&self) {
        let _ = self.shutdown_tx.send(true);
        if let Some(h) = lock(&self.accept_task).take() {
            h.abort();
        }
        self.disconnect_all();
    }
}

impl Drop for MockMidea {
    fn drop(&mut self) {
        self.shutdown();
    }
}

async fn write_frame(writer: &mut OwnedWriteHalf, bytes: &[u8]) -> Result<(), String> {
    writer
        .write_all(bytes)
        .await
        .map_err(|e| format!("mock 写 socket 失败: {e}"))
}

/// 单个客户端连接：token 握手 → 派生会话密钥 → 循环处理加密请求（数据/心跳）与主动上报。
async fn serve_connection(stream: TcpStream, shared: Arc<ServerShared>) -> Result<(), String> {
    let (mut reader, mut writer) = stream.into_split();
    let mut buf: Vec<u8> = Vec::new();
    let mut tmp = [0u8; READ_CHUNK];
    let mut session_key: Option<Vec<u8>> = None;
    let mut dev: Option<Arc<MockDevice>> = None;
    let mut counter: u16 = 0;
    let (notify_tx, mut notify_rx) = mpsc::unbounded_channel::<Vec<u8>>();
    let mut notify_tx = Some(notify_tx);

    loop {
        tokio::select! {
            msg = notify_rx.recv() => {
                match msg {
                    Some(aa) => {
                        let (Some(d), Some(key)) = (dev.as_ref(), session_key.as_ref()) else {
                            continue;
                        };
                        let packet_bytes = packet::wrap_aa_frame(d.appliance_id, &aa);
                        let frame = crypto::encode_server_response(&packet_bytes, counter, key)
                            .map_err(|e| e.to_string())?;
                        counter = counter.wrapping_add(1);
                        write_frame(&mut writer, &frame).await?;
                    }
                    // 所有发送端已释放：连接被主动断开（disconnect_all / shutdown）。
                    None => break,
                }
            }
            r = reader.read(&mut tmp) => {
                let n = r.map_err(|e| format!("mock 读 socket 失败: {e}"))?;
                if n == 0 {
                    break;
                }
                buf.extend_from_slice(&tmp[..n]);
                if buf.len() > MAX_CLIENT_BUFFER {
                    return Err("客户端数据超过缓冲上限".to_string());
                }
                let (frames, rest) = crypto::decode_client_stream(&buf, session_key.as_deref())
                    .map_err(|e| format!("mock 解码客户端帧失败: {e}"))?;
                buf = rest;
                for (mt, payload) in frames {
                    match mt {
                        crypto::MSGTYPE_HANDSHAKE_REQUEST => {
                            if session_key.is_some() {
                                continue;
                            }
                            if payload.len() < 2 {
                                return Err("握手帧过短".to_string());
                            }
                            let token = &payload[2..];
                            let Some(d) = shared.by_token.get(token).cloned() else {
                                // token 不匹配：按源码返回明文 ERROR 并断开。
                                write_frame(&mut writer, &crypto::encode_error_response()).await?;
                                return Ok(());
                            };
                            let mut plain = [0u8; 32];
                            rand::rngs::OsRng.fill_bytes(&mut plain);
                            let resp = crypto::encode_handshake_response(&plain, &d.key)
                                .map_err(|e| e.to_string())?;
                            let key: Vec<u8> = plain
                                .iter()
                                .zip(d.key.iter())
                                .map(|(a, b)| a ^ b)
                                .collect();
                            write_frame(&mut writer, &resp).await?;
                            session_key = Some(key);
                            if let Some(tx) = notify_tx.take() {
                                lock(&d.conns).push(tx);
                            }
                            dev = Some(d);
                        }
                        crypto::MSGTYPE_ENCRYPTED_REQUEST => {
                            let (Some(d), Some(key)) = (dev.as_ref(), session_key.as_ref()) else {
                                return Err("握手完成前收到加密数据".to_string());
                            };
                            if payload.len() < 2 {
                                continue;
                            }
                            let data = &payload[2..];
                            if data.len() < 56 || data[0..2] != [0x5A, 0x5A] {
                                debug!("mock: 忽略非 5a5a 数据");
                                continue;
                            }
                            if packet::packet_device_id(data) != Some(d.appliance_id) {
                                debug!("mock: 忽略 applianceId 不匹配的数据包");
                                continue;
                            }
                            match packet::open_5a5a_packet(data) {
                                Ok(Some(aa)) => {
                                    let Some(frame) = packet::parse_aa_frame(&aa) else {
                                        debug!("mock: 忽略无法解析的 AA 帧");
                                        continue;
                                    };
                                    if frame.message_type == msg_type::SET
                                        && shared.mute_commands.load(Ordering::Relaxed)
                                    {
                                        debug!("mock: 已静默控制命令（set_mute_commands）");
                                        continue;
                                    }
                                    let serial = d.next_serial();
                                    let (responses, changed) = {
                                        let mut st = lock(&d.state);
                                        let before = st.properties();
                                        let responses = st.handle_frame(&frame, serial);
                                        let after = st.properties();
                                        (responses, diff_properties(&before, &after))
                                    };
                                    if frame.message_type == msg_type::SET {
                                        let mut changed_map = Map::new();
                                        for (k, v) in changed {
                                            changed_map.insert(k, v);
                                        }
                                        lock(&d.commands).push(MockCommand {
                                            device_id: d.device_id.clone(),
                                            appliance_id: d.appliance_id,
                                            device_type: frame.device_type,
                                            message_type: frame.message_type,
                                            body_type: frame.body.first().copied().unwrap_or(0),
                                            body: frame.body.clone(),
                                            changed: changed_map,
                                        });
                                    }
                                    for resp in responses {
                                        let packet_bytes = packet::wrap_aa_frame(d.appliance_id, &resp);
                                        let bytes = crypto::encode_server_response(&packet_bytes, counter, key)
                                            .map_err(|e| e.to_string())?;
                                        counter = counter.wrapping_add(1);
                                        write_frame(&mut writer, &bytes).await?;
                                    }
                                }
                                Ok(None) => {
                                    // 心跳包（type 0x7B）：原样回显，签名与设备 ID 保持有效。
                                    let bytes = crypto::encode_server_response(data, counter, key)
                                        .map_err(|e| e.to_string())?;
                                    counter = counter.wrapping_add(1);
                                    write_frame(&mut writer, &bytes).await?;
                                }
                                Err(e) => {
                                    debug!("mock: 忽略非法 5a5a 数据包: {e}");
                                }
                            }
                        }
                        other => {
                            debug!("mock: 忽略未知 8370 消息类型 0x{other:x}");
                        }
                    }
                }
            }
        }
    }

    // 清理：释放本连接的发送端，并移除已关闭的连接。
    notify_tx.take();
    drop(notify_rx);
    if let Some(d) = dev.as_ref() {
        lock(&d.conns).retain(|tx| !tx.is_closed());
    }
    Ok(())
}

/// 供 mock 与测试使用：当前设备声明可写的全部能力（与 `MideaKind::capabilities` 一致）。
#[doc(hidden)]
pub fn mock_capabilities(kind: MideaKind) -> &'static [&'static str] {
    match kind {
        MideaKind::Ac => &[
            cap::POWER,
            cap::MODE,
            cap::TARGET_TEMP,
            cap::FAN_SPEED,
            cap::SWING,
        ],
        MideaKind::ElectricWaterHeater | MideaKind::GasWaterHeater => {
            &[cap::POWER, cap::TARGET_TEMP]
        }
    }
}
