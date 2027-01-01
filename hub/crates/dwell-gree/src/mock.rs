//! 假格力空调 UDP 服务器（[`MockGree`]），供适配器测试与 dwell-sim 端到端使用。
//!
//! 设计与真实设备一致的部分：
//! - 绑定 `127.0.0.1:0`（端口由系统分配，[`MockGree::config`] 给出）；
//! - **复用同一套** [`crate::encryption`] / [`crate::pack`] / [`crate::wire`] 实现：
//!   - `{"t":"scan"}` 明文 → 用该设备的 **通用密钥** 加密回 `t:"pack"` 信封（V2 带 `tag`）；
//!   - 通用密钥加密的 `{"t":"bind",...}` → `bindok {t, mac, key: "<16 字符>", r: 200}`（通用密钥加密）；
//!   - 设备密钥加密的 `{"t":"status","cols":[...]}` → `{t:"dat", mac, r:200, cols, dat}`（仅返回请求且存在的列）；
//!   - 设备密钥加密的 `{"t":"cmd","opt":[...],"p":[...]}` → 应用合法列并记录，回 `{t:"res", r:200, opt, p, val}`；
//!   - 无法解密 / 版本不符 / 畸形 JSON 的报文一律静默丢弃（真实设备不回应错误密钥）。
//! - V1 设备用 AES-128-ECB + PKCS7，V2 设备用 AES-128-GCM（固定 IV + 16 字节 tag）。
//!
//! 与真实设备的差异（务必知晓）：
//! - 真实格力空调**没有**主动推送；[`MockGree::push_state`] 只是把当前状态加密发往最近一次请求的源地址，
//!   适配器每次请求用新的临时 UDP socket，因此该推送通常无人接收——状态变化应由适配器下一次轮询发现。
//! - 单实例内所有 mock 设备共用同一个 UDP 套接字（按信封 `tcid` 区分设备），因此 `config()` 里各设备的
//!   `ip:port` 相同、MAC 不同。
//! - 默认模拟“TemSen 带 +40 偏移”的固件（`TemSen = 室内温度 + 40`，分辨率 0.5℃）。

use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex as StdMutex, MutexGuard};
use std::time::Duration;

use serde_json::{json, Map, Value};
use tokio::net::UdpSocket;
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;

use crate::adapter::{GreeConfig, GreeDeviceConfig};
use crate::crypto::{key_from_bytes, GreeError};
use crate::discovery::normalize_mac;
use crate::encryption::{CipherVersion, EncryptedPack, GreeCipher, GreeEncryption};
use crate::pack::{GreeFanSpeed, GreeMode, GreePack, TEMSEN_OFFSET};
use crate::wire;

/// 只读/传感器列（允许 [`MockGree::set_property`] 直接改，用于模拟环境变化；不接受 `t:"cmd"`）。
const READONLY_COLS: &[&str] = &[
    "TemSen",
    "TemsSenOut",
    "TemUn",
    "Blo",
    "Health",
    "Air",
    "StHt",
    "SvSt",
];

/// mock 设备的初始/当前状态（用于 [`MockGreeDevice::initial`] 与 [`MockGree::state`] 的字段对照）。
#[derive(Debug, Clone, PartialEq)]
pub struct MockState {
    pub power: bool,
    pub mode: GreeMode,
    /// 目标温度 16–30℃（整数）。
    pub target_temp: u8,
    pub fan_speed: GreeFanSpeed,
    /// 垂直扫风开/关（开 → `SwUpDn = 1`，关 → `SwUpDn = 0`）。
    pub swing: bool,
    /// 水平扫风开/关（开 → `SwingLfRig = 1`，关 → `SwingLfRig = 0`）。
    pub horizontal_swing: bool,
    /// 室内温度（℃，0.5 分辨率；固件按 +40 偏移上报）。
    pub indoor_temp: f32,
    /// 室外温度（℃，0.5 分辨率；`None` → `TemsSenOut = 0` 表示无读数）。
    pub outdoor_temp: Option<f32>,
    pub light: bool,
    pub sleep: bool,
    pub turbo: bool,
    pub quiet: bool,
}

impl Default for MockState {
    fn default() -> Self {
        Self {
            power: false,
            mode: GreeMode::Cool,
            target_temp: 26,
            fan_speed: GreeFanSpeed::Auto,
            swing: false,
            horizontal_swing: false,
            indoor_temp: 26.5,
            outdoor_temp: Some(31.0),
            light: true,
            sleep: false,
            turbo: false,
            quiet: false,
        }
    }
}

fn temp_number(v: f64) -> Value {
    let rounded = (v * 2.0).round() / 2.0;
    if rounded.fract() == 0.0 {
        json!(rounded as i64)
    } else {
        json!(rounded)
    }
}

impl MockState {
    /// 按协议列生成设备的完整状态 pack（列顺序见 [`crate::pack::STATUS_COLUMNS`]）。
    pub fn to_pack(&self, mac: &str, firmware: &str) -> Result<GreePack, GreeError> {
        if !(16..=30).contains(&self.target_temp) {
            return Err(GreeError::Invalid(format!(
                "mock initial target_temp {} out of range 16..=30",
                self.target_temp
            )));
        }
        let indoor_raw = f64::from(self.indoor_temp) + TEMSEN_OFFSET;
        let outdoor_raw = match self.outdoor_temp {
            Some(v) => f64::from(v) + TEMSEN_OFFSET,
            None => 0.0,
        };
        let cols: Vec<&str> = crate::pack::STATUS_COLUMNS.to_vec();
        let dat = vec![
            json!(i64::from(self.power)),
            json!(self.mode.code()),
            json!(self.target_temp),
            json!(0), // TemRec
            json!(0), // TemUn
            json!(self.fan_speed.code()),
            json!(if self.swing { 1 } else { 0 }),
            json!(if self.horizontal_swing { 1 } else { 0 }),
            json!(i64::from(self.light)),
            json!(i64::from(self.sleep)),
            json!(i64::from(self.turbo)),
            json!(i64::from(self.quiet)),
            json!(0), // Blo
            json!(0), // Health
            json!(0), // Air
            json!(0), // StHt
            json!(0), // SvSt
            temp_number(indoor_raw),
            temp_number(outdoor_raw),
            json!(firmware),
        ];
        GreePack::from_cols_dat(Some(mac), &cols, dat)
    }
}

/// 一台 mock 格力设备的描述。
#[derive(Debug, Clone, PartialEq)]
pub struct MockGreeDevice {
    /// MAC（12 位十六进制，可带分隔符；内部规范化）。
    pub mac: String,
    /// 广播名（空串时回退为 `Mock Gree <MAC 后 4 位>`）。
    pub name: String,
    /// 型号（仅用于 `Device.model` 与 scan 回包）。
    pub model: String,
    /// 设备固件使用的加密版本：`V1`、`V2` 或 `Auto`（按 `V1` 处理）。
    pub encryption: GreeEncryption,
    /// 设备密钥（16 字节 ASCII）；`None` 时自动生成 `<mac>M0CK`。
    pub key: Option<Vec<u8>>,
    /// 初始状态。
    pub initial: MockState,
}

impl MockGreeDevice {
    /// 默认状态、自动 key、型号 `Mock-Gree-V1`。
    pub fn new(mac: impl Into<String>, encryption: GreeEncryption) -> Self {
        Self {
            mac: mac.into(),
            name: String::new(),
            model: "Mock-Gree-V1".into(),
            encryption,
            key: None,
            initial: MockState::default(),
        }
    }

    pub fn with_name(mut self, name: impl Into<String>) -> Self {
        self.name = name.into();
        self
    }

    pub fn with_model(mut self, model: impl Into<String>) -> Self {
        self.model = model.into();
        self
    }

    pub fn with_key(mut self, key: impl AsRef<[u8]>) -> Self {
        self.key = Some(key.as_ref().to_vec());
        self
    }

    pub fn with_initial(mut self, initial: MockState) -> Self {
        self.initial = initial;
        self
    }
}

/// mock 设备收到的一条 `t:"cmd"` 指令（原始 `opt`/`p`）。
#[derive(Debug, Clone, PartialEq)]
pub struct MockCommand {
    pub mac: String,
    pub opt: Vec<String>,
    pub p: Vec<Value>,
}

struct MockDevice {
    mac: String,
    name: String,
    model: String,
    version: CipherVersion,
    key: [u8; 16],
    cipher: GreeCipher,
    generic: GreeCipher,
    pack: GreePack,
    last_peer: Option<SocketAddr>,
}

impl MockDevice {
    fn key_string(&self) -> String {
        String::from_utf8_lossy(&self.key).into_owned()
    }

    /// 用给定加密器包装为 `t:"pack"` 信封 JSON 文本。
    fn seal(cipher: &GreeCipher, mac: &str, plaintext: &[u8]) -> Option<Vec<u8>> {
        let enc: EncryptedPack = cipher.encrypt(plaintext).ok()?;
        let mut obj = Map::new();
        obj.insert("t".into(), json!("pack"));
        obj.insert("cid".into(), json!(mac));
        obj.insert("pack".into(), json!(enc.pack));
        if let Some(tag) = enc.tag {
            obj.insert("tag".into(), json!(tag));
        }
        Some(Value::Object(obj).to_string().into_bytes())
    }

    fn scan_reply(&self) -> Option<Vec<u8>> {
        let inner = json!({
            "t": "dev",
            "cid": self.mac,
            "mac": self.mac,
            "name": self.name,
            "model": self.model,
            "brand": "gree",
            "ver": "V1.0.0",
        });
        Self::seal(&self.generic, &self.mac, inner.to_string().as_bytes())
    }

    fn bind_reply(&self) -> Option<Vec<u8>> {
        let inner = json!({ "t": "bindok", "mac": self.mac, "key": self.key_string(), "r": 200 });
        Self::seal(&self.generic, &self.mac, inner.to_string().as_bytes())
    }

    fn dat_reply(&self) -> Option<Vec<u8>> {
        Self::seal(&self.cipher, &self.mac, &self.pack.to_bytes())
    }

    fn status_reply(&self, inner: &Value) -> Option<Vec<u8>> {
        let requested: Vec<String> = inner
            .get("cols")
            .and_then(Value::as_array)
            .map(|a| {
                a.iter()
                    .filter_map(|v| v.as_str().map(str::to_string))
                    .collect()
            })
            .unwrap_or_default();
        let mut cols: Vec<&str> = Vec::new();
        let mut dat: Vec<Value> = Vec::new();
        for c in &requested {
            if let Some(v) = self.pack.raw(c) {
                cols.push(c.as_str());
                dat.push(v.clone());
            }
        }
        let mut pack = GreePack::from_cols_dat(Some(&self.mac), &cols, dat).ok()?;
        pack.set_extra("r", json!(200));
        Self::seal(&self.cipher, &self.mac, &pack.to_bytes())
    }

    /// 应用 `t:"cmd"`：返回 (r, 已应用 opt, 已应用 p, 设备当前值)。
    fn apply_command(&mut self, inner: &Value) -> (i64, Vec<String>, Vec<Value>, Vec<Value>) {
        let opt = inner
            .get("opt")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        let p = inner
            .get("p")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        let mut applied_opt = Vec::new();
        let mut applied_p = Vec::new();
        let mut actual = Vec::new();
        let mut all_ok = opt.len() == p.len() && !opt.is_empty();
        for (o, v) in opt.iter().zip(p.iter()) {
            let col = o.as_str().unwrap_or("");
            match sanitize_cmd_value(self.pack.raw(col), col, v) {
                Some(new_value) => {
                    if self.pack.set_raw(col, new_value.clone()).is_err() {
                        all_ok = false;
                        continue;
                    }
                    applied_opt.push(col.to_string());
                    applied_p.push(new_value);
                    actual.push(self.pack.raw(col).cloned().unwrap_or(Value::Null));
                }
                None => all_ok = false,
            }
        }
        let r = if all_ok { 200 } else { 400 };
        (r, applied_opt, applied_p, actual)
    }
}

fn lock_dev(dev: &StdMutex<MockDevice>) -> MutexGuard<'_, MockDevice> {
    dev.lock().unwrap_or_else(|p| p.into_inner())
}

fn as_bool(v: &Value) -> Option<bool> {
    match v {
        Value::Bool(b) => Some(*b),
        Value::Number(n) => match n.as_i64() {
            Some(0) => Some(false),
            Some(1) => Some(true),
            _ => None,
        },
        Value::String(s) => match s.trim().to_ascii_lowercase().as_str() {
            "true" | "on" | "1" => Some(true),
            "false" | "off" | "0" => Some(false),
            _ => None,
        },
        _ => None,
    }
}

fn as_int(v: &Value) -> Option<i64> {
    match v {
        Value::Number(n) => n
            .as_i64()
            .or_else(|| n.as_f64().filter(|f| f.fract() == 0.0).map(|f| f as i64)),
        Value::String(s) => s.trim().parse::<i64>().ok(),
        _ => None,
    }
}

/// 校验并规范化一条 `t:"cmd"` 的值（只接受可写列与其合法范围）。
fn sanitize_cmd_value(current: Option<&Value>, col: &str, v: &Value) -> Option<Value> {
    current?; // 设备未上报的列不接受写入
    match col {
        "Pow" | "Lig" | "SwhSlp" | "Tur" | "Quiet" => as_bool(v).map(|b| json!(i64::from(b))),
        "Mod" => {
            let code = match v {
                Value::String(s) => GreeMode::parse(s).map(GreeMode::code),
                _ => as_int(v).filter(|c| (0..=4).contains(c)),
            }?;
            Some(json!(code))
        }
        "SetTem" => {
            let t = as_int(v).filter(|t| (16..=30).contains(t))?;
            Some(json!(t))
        }
        "TemRec" => as_int(v).filter(|t| (0..=1).contains(t)).map(|t| json!(t)),
        "WdSpd" => {
            let code = match v {
                Value::String(s) => GreeFanSpeed::parse(s).map(GreeFanSpeed::code),
                _ => as_int(v).filter(|c| (0..=5).contains(c)),
            }?;
            Some(json!(code))
        }
        "SwUpDn" => {
            let code = match v {
                Value::Bool(b) => Some(if *b { 1 } else { 0 }),
                _ => as_int(v).filter(|c| (0..=11).contains(c)),
            }?;
            Some(json!(code))
        }
        "SwingLfRig" => {
            let code = match v {
                Value::Bool(b) => Some(if *b { 1 } else { 0 }),
                _ => as_int(v).filter(|c| (0..=6).contains(c)),
            }?;
            Some(json!(code))
        }
        _ => None,
    }
}

/// 处理一个 UDP 报文，返回要发回给 `peer` 的响应（0..n 条；scan 会对每台设备各回一条）。
fn handle_datagram(
    devices: &HashMap<String, Arc<StdMutex<MockDevice>>>,
    commands: &StdMutex<Vec<MockCommand>>,
    data: &[u8],
    peer: SocketAddr,
) -> Vec<Vec<u8>> {
    let Ok(value) = wire::parse_json_prefix(data) else {
        return Vec::new();
    };
    let t = value.get("t").and_then(Value::as_str).unwrap_or("");
    if t == "scan" {
        let mut out = Vec::new();
        let mut macs: Vec<&String> = devices.keys().collect();
        macs.sort();
        for mac in macs {
            if let Some(dev) = devices.get(mac) {
                let d = lock_dev(dev);
                if let Some(reply) = d.scan_reply() {
                    out.push(reply);
                }
            }
        }
        return out;
    }
    if t != "pack" {
        return Vec::new();
    }
    let Ok(env) = wire::envelope_pack(&value) else {
        return Vec::new();
    };
    let tcid = value
        .get("tcid")
        .and_then(Value::as_str)
        .map(normalize_mac)
        .unwrap_or_default();
    let Some(dev) = devices.get(&tcid) else {
        return Vec::new();
    };
    let mut d = lock_dev(dev);
    d.last_peer = Some(peer);

    // 1) 通用密钥：只用于 bind（或 key 恰好等于通用密钥时的常规请求）。
    if let Ok(plain) = d.generic.decrypt(&env) {
        if let Ok(inner) = crate::pack::json_from_pack_bytes(&plain) {
            if inner.get("t").and_then(Value::as_str) == Some("bind") {
                return d.bind_reply().into_iter().collect();
            }
        }
    }

    // 2) 设备密钥：status / cmd。
    let Ok(plain) = d.cipher.decrypt(&env) else {
        return Vec::new();
    };
    let Ok(inner) = crate::pack::json_from_pack_bytes(&plain) else {
        return Vec::new();
    };
    match inner.get("t").and_then(Value::as_str) {
        Some("status") => d.status_reply(&inner).into_iter().collect(),
        Some("cmd") => {
            let opt: Vec<String> = inner
                .get("opt")
                .and_then(Value::as_array)
                .map(|a| {
                    a.iter()
                        .filter_map(|v| v.as_str().map(str::to_string))
                        .collect()
                })
                .unwrap_or_default();
            let p: Vec<Value> = inner
                .get("p")
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default();
            {
                let mut log = commands.lock().unwrap_or_else(|e| e.into_inner());
                log.push(MockCommand {
                    mac: d.mac.clone(),
                    opt,
                    p,
                });
            }
            let (r, applied_opt, applied_p, actual) = d.apply_command(&inner);
            let res =
                json!({ "t": "res", "r": r, "opt": applied_opt, "p": applied_p, "val": actual });
            MockDevice::seal(&d.cipher, &d.mac, res.to_string().as_bytes())
                .into_iter()
                .collect()
        }
        _ => Vec::new(),
    }
}

async fn server_loop(
    socket: Arc<UdpSocket>,
    devices: Arc<HashMap<String, Arc<StdMutex<MockDevice>>>>,
    commands: Arc<StdMutex<Vec<MockCommand>>>,
    cancel: CancellationToken,
    silent: Arc<AtomicBool>,
) {
    let mut buf = vec![0u8; 4096];
    loop {
        let (n, peer) = tokio::select! {
            biased;
            _ = cancel.cancelled() => break,
            r = socket.recv_from(&mut buf) => match r {
                Ok(x) => x,
                Err(e) => {
                    tracing::debug!(error = %e, "dwell-gree mock: recv error");
                    continue;
                }
            },
        };
        if silent.load(Ordering::SeqCst) {
            continue;
        }
        for reply in handle_datagram(&devices, &commands, &buf[..n], peer) {
            if let Err(e) = socket.send_to(&reply, peer).await {
                tracing::debug!(error = %e, "dwell-gree mock: send error");
            }
        }
    }
}

/// 假格力空调服务器（一个 UDP 套接字承载 1..n 台 mock 设备）。
pub struct MockGree {
    addr: SocketAddr,
    devices: Arc<HashMap<String, Arc<StdMutex<MockDevice>>>>,
    commands: Arc<StdMutex<Vec<MockCommand>>>,
    socket: Arc<UdpSocket>,
    cancel: CancellationToken,
    task: StdMutex<Option<JoinHandle<()>>>,
    silent: Arc<AtomicBool>,
}

impl MockGree {
    /// 启动 mock 服务器（绑定 `127.0.0.1:0`）。
    ///
    /// 错误：设备列表为空、MAC 非 12 位十六进制、MAC 重复、key 非 16 字节 ASCII、初始状态非法 → `Invalid`。
    pub async fn start(devices: Vec<MockGreeDevice>) -> Result<Self, GreeError> {
        if devices.is_empty() {
            return Err(GreeError::Invalid(
                "MockGree::start requires at least one device".into(),
            ));
        }
        let socket = Arc::new(UdpSocket::bind("127.0.0.1:0").await?);
        let addr = socket.local_addr()?;
        let mut map: HashMap<String, Arc<StdMutex<MockDevice>>> = HashMap::new();
        for d in devices {
            let mac = normalize_mac(&d.mac);
            if mac.len() != 12 {
                return Err(GreeError::Invalid(format!(
                    "mock device has invalid MAC `{}`",
                    d.mac
                )));
            }
            if map.contains_key(&mac) {
                return Err(GreeError::Invalid(format!(
                    "duplicate mock device MAC {mac}"
                )));
            }
            let version = match d.encryption {
                GreeEncryption::V2 => CipherVersion::V2,
                GreeEncryption::Auto | GreeEncryption::V1 => CipherVersion::V1,
            };
            let key = match &d.key {
                Some(k) => {
                    let arr = key_from_bytes(k)?;
                    if !arr.iter().all(|b| b.is_ascii()) {
                        return Err(GreeError::Invalid(format!(
                            "mock device {mac}: key must be 16 ASCII bytes (bindok carries it as a JSON string)"
                        )));
                    }
                    arr
                }
                None => {
                    let generated = format!("{mac}M0CK");
                    key_from_bytes(generated.as_bytes())?
                }
            };
            let tail = &mac[mac.len() - 4..];
            let name = if d.name.trim().is_empty() {
                format!("Mock Gree {tail}")
            } else {
                d.name.clone()
            };
            let firmware = format!("MOCK-{}-1.0.0", version.as_str().to_ascii_uppercase());
            let pack = d.initial.to_pack(&mac, &firmware)?;
            let md = MockDevice {
                mac: mac.clone(),
                name,
                model: if d.model.trim().is_empty() {
                    "Mock-Gree-V1".into()
                } else {
                    d.model.clone()
                },
                version,
                key,
                cipher: GreeCipher::new(version, key),
                generic: GreeCipher::generic(version),
                pack,
                last_peer: None,
            };
            map.insert(mac, Arc::new(StdMutex::new(md)));
        }
        let devices = Arc::new(map);
        let commands: Arc<StdMutex<Vec<MockCommand>>> = Arc::new(StdMutex::new(Vec::new()));
        let cancel = CancellationToken::new();
        let silent = Arc::new(AtomicBool::new(false));
        let task = tokio::spawn(server_loop(
            socket.clone(),
            devices.clone(),
            commands.clone(),
            cancel.clone(),
            silent.clone(),
        ));
        Ok(Self {
            addr,
            devices,
            commands,
            socket,
            cancel,
            task: StdMutex::new(Some(task)),
            silent,
        })
    }

    /// mock 服务器监听的本地地址（`127.0.0.1:<临时端口>`）。
    pub fn addr(&self) -> SocketAddr {
        self.addr
    }

    /// mock 服务器监听的端口。
    pub fn port(&self) -> u16 {
        self.addr.port()
    }

    /// 生成指向本 mock 的适配器配置：`key: None`（让适配器走 `bind` 流程）、加密版本固定为设备实际版本。
    pub fn config(&self) -> GreeConfig {
        let mut macs: Vec<&String> = self.devices.keys().collect();
        macs.sort();
        let devices = macs
            .into_iter()
            .filter_map(|mac| self.devices.get(mac))
            .map(|dev| {
                let d = lock_dev(dev);
                GreeDeviceConfig {
                    mac: d.mac.clone(),
                    ip: self.addr.ip().to_string(),
                    port: self.addr.port(),
                    name: Some(d.name.clone()),
                    key: None,
                    encryption: match d.version {
                        CipherVersion::V1 => GreeEncryption::V1,
                        CipherVersion::V2 => GreeEncryption::V2,
                    },
                    model: Some(d.model.clone()),
                }
            })
            .collect();
        GreeConfig {
            devices,
            home_id: "mock-home".into(),
            poll_interval: crate::adapter::DEFAULT_POLL_INTERVAL,
        }
    }

    /// 设备当前使用的 16 字节设备 key（测试辅助；请勿写入日志）。
    pub fn device_key(&self, mac: &str) -> Option<Vec<u8>> {
        let mac = normalize_mac(mac);
        self.devices.get(&mac).map(|d| lock_dev(d).key.to_vec())
    }

    /// 静默修改设备状态（不推送、不产生任何报文）：下一次轮询/查询即可读到。
    ///
    /// `key` 接受 dwell 属性名（`on`/`power`、`mode`、`target`/`target_temp`、`fan`/`fan_speed`、`swing`、
    /// `horizontal_swing`、`indoor`、`outdoor`、`light`、`sleep`、`turbo`、`quiet`）或协议列名
    /// （`Pow`、`Mod`、`SetTem`、`TemRec`、`WdSpd`、`SwUpDn`、`SwingLfRig`、`TemSen`、`TemsSenOut`、
    /// `Lig`、`SwhSlp`、`Tur`、`Quiet`、`TemUn`、`Blo`、`Health`、`Air`、`StHt`、`SvSt`）。
    pub fn set_property(&self, mac: &str, key: &str, value: Value) -> Result<(), GreeError> {
        let mac = normalize_mac(mac);
        let dev = self
            .devices
            .get(&mac)
            .ok_or_else(|| GreeError::Unsupported(format!("mock gree device {mac} not found")))?;
        let mut d = lock_dev(dev);
        let invalid = |msg: String| GreeError::Invalid(msg);
        match key.trim() {
            "power" | "on" | "Pow" => {
                let on = as_bool(&value)
                    .ok_or_else(|| invalid(format!("power expects bool, got {value}")))?;
                d.pack.set_raw("Pow", json!(i64::from(on)))?;
            }
            "mode" | "Mod" => {
                let code = match &value {
                    Value::String(s) => GreeMode::parse(s).map(GreeMode::code),
                    _ => as_int(&value).filter(|c| (0..=4).contains(c)),
                }
                .ok_or_else(|| {
                    invalid(format!(
                        "mode expects auto/cool/dry/fan/heat or 0..=4, got {value}"
                    ))
                })?;
                d.pack.set_raw("Mod", json!(code))?;
            }
            "target" | "target_temp" | "SetTem" => {
                // 接受整数 16..=30，或 x.5（同时设置 TemRec 半度位）。
                let f = match &value {
                    Value::Number(n) => n.as_f64(),
                    Value::String(s) => s.trim().parse::<f64>().ok(),
                    _ => None,
                }
                .ok_or_else(|| {
                    invalid(format!("target_temp expects a number 16..=30, got {value}"))
                })?;
                if !(16.0..=30.0).contains(&f) || (f * 2.0).fract().abs() > 1e-9 {
                    return Err(invalid(format!(
                        "target_temp must be 16..=30 in 0.5 steps, got {value}"
                    )));
                }
                let base = f.floor() as i64;
                let half = ((f - f.floor()) * 2.0).round() as i64;
                d.pack.set_raw("SetTem", json!(base))?;
                if d.pack.has_col("TemRec") {
                    d.pack.set_raw("TemRec", json!(half))?;
                }
            }
            "fan" | "fan_speed" | "WdSpd" => {
                let code = match &value {
                    Value::String(s) => GreeFanSpeed::parse(s).map(GreeFanSpeed::code),
                    _ => as_int(&value).filter(|c| (0..=5).contains(c)),
                }
                .ok_or_else(|| {
                    invalid(format!(
                        "fan_speed expects auto/low/mid/high or 0..=5, got {value}"
                    ))
                })?;
                d.pack.set_raw("WdSpd", json!(code))?;
            }
            "swing" | "SwUpDn" => {
                let code = match &value {
                    Value::Bool(b) => {
                        if *b {
                            1
                        } else {
                            0
                        }
                    }
                    _ => as_int(&value)
                        .filter(|c| (0..=11).contains(c))
                        .ok_or_else(|| {
                            invalid(format!(
                                "swing expects bool or SwUpDn code 0..=11, got {value}"
                            ))
                        })?,
                };
                d.pack.set_raw("SwUpDn", json!(code))?;
            }
            "horizontal_swing" | "SwingLfRig" => {
                let code = match &value {
                    Value::Bool(b) => {
                        if *b {
                            1
                        } else {
                            0
                        }
                    }
                    _ => as_int(&value).filter(|c| (0..=6).contains(c)).ok_or_else(|| {
                        invalid(format!("horizontal_swing expects bool or SwingLfRig code 0..=6, got {value}"))
                    })?,
                };
                d.pack.set_raw("SwingLfRig", json!(code))?;
            }
            "indoor" | "indoor_temp" => {
                let f = value
                    .as_f64()
                    .or_else(|| value.as_str().and_then(|s| s.trim().parse::<f64>().ok()))
                    .ok_or_else(|| invalid(format!("indoor_temp expects a number, got {value}")))?;
                d.pack.set_raw("TemSen", temp_number(f + TEMSEN_OFFSET))?;
            }
            "outdoor" | "outdoor_temp" => {
                let raw = if value.is_null() {
                    json!(0)
                } else {
                    let f = value
                        .as_f64()
                        .or_else(|| value.as_str().and_then(|s| s.trim().parse::<f64>().ok()))
                        .ok_or_else(|| {
                            invalid(format!(
                                "outdoor_temp expects a number or null, got {value}"
                            ))
                        })?;
                    temp_number(f + TEMSEN_OFFSET)
                };
                d.pack.set_raw("TemsSenOut", raw)?;
            }
            "light" | "Lig" | "sleep" | "SwhSlp" | "turbo" | "Tur" | "quiet" | "Quiet" => {
                let col = match key.trim() {
                    "light" | "Lig" => "Lig",
                    "sleep" | "SwhSlp" => "SwhSlp",
                    "turbo" | "Tur" => "Tur",
                    _ => "Quiet",
                };
                let on = as_bool(&value)
                    .ok_or_else(|| invalid(format!("{col} expects bool, got {value}")))?;
                d.pack.set_raw(col, json!(i64::from(on)))?;
            }
            other => {
                let col = READONLY_COLS
                    .iter()
                    .find(|c| **c == other)
                    .copied()
                    .ok_or_else(|| {
                        GreeError::Invalid(format!("mock gree: unknown property `{other}`"))
                    })?;
                let n = as_int(&value)
                    .ok_or_else(|| invalid(format!("{col} expects an integer, got {value}")))?;
                d.pack.set_raw(col, json!(n))?;
            }
        }
        Ok(())
    }

    /// 设备当前完整状态 pack（克隆）。
    pub fn state(&self, mac: &str) -> Option<GreePack> {
        let mac = normalize_mac(mac);
        self.devices.get(&mac).map(|d| lock_dev(d).pack.clone())
    }

    /// 已收到的全部 `t:"cmd"` 指令（按到达顺序，原始 `opt`/`p`）。
    pub fn received_commands(&self) -> Vec<MockCommand> {
        self.commands
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    /// 清空已记录的指令。
    pub fn clear_commands(&self) {
        self.commands
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clear();
    }

    /// 把设备当前状态作为一条“设备回包”加密发往最近一次请求的源地址（尽力而为）。
    ///
    /// 真实格力空调不会主动推送；适配器每次请求使用新的临时 UDP 套接字，所以此包通常无人接收。
    /// 返回实际发送的字节数；`0` 表示尚未收到过该设备的请求或发送缓冲不可用。
    pub fn push_state(&self, mac: &str) -> Result<usize, GreeError> {
        let mac = normalize_mac(mac);
        let dev = self
            .devices
            .get(&mac)
            .ok_or_else(|| GreeError::Unsupported(format!("mock gree device {mac} not found")))?;
        let d = lock_dev(dev);
        let Some(peer) = d.last_peer else {
            return Ok(0);
        };
        let Some(reply) = d.dat_reply() else {
            return Ok(0);
        };
        match self.socket.try_send_to(&reply, peer) {
            Ok(n) => Ok(n),
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => Ok(0),
            Err(e) => Err(GreeError::Io(e)),
        }
    }

    /// 静默模式：`true` 时丢弃所有收到的报文（模拟设备掉线/无响应，用于测试超时映射）。
    pub fn set_silent(&self, silent: bool) {
        self.silent.store(silent, Ordering::SeqCst);
    }

    /// 停止服务器并等待后台任务退出（≤500ms）。
    pub async fn shutdown(self) {
        self.cancel.cancel();
        let task = { self.task.lock().unwrap_or_else(|e| e.into_inner()).take() };
        if let Some(task) = task {
            let _ = tokio::time::timeout(Duration::from_millis(500), task).await;
        }
    }
}

impl std::fmt::Debug for MockGree {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MockGree")
            .field("addr", &self.addr)
            .field("devices", &self.devices.len())
            .finish()
    }
}
