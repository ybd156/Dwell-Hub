//! [`GreeAdapter`]：把格力空调局域网 UDP 7000 协议接入 dwell-core 的 [`Adapter`] 契约。
//!
//! 每台设备一个 tokio 任务：
//! 1. 若配置未提供设备 key（`key: None`），先用通用密钥向设备 `bind`，从 `bindok` 取回 16 字节设备 key；
//! 2. 用设备 key 查询状态（`t:"status"`，返回 `t:"dat"` pack），首次成功上报 [`AdapterEvent::DeviceUpsert`]；
//! 3. 按 `poll_interval` 周期轮询，仅把变化的属性作为 [`AdapterEvent::State`] 增量上报；
//! 4. 请求超时自动重试（默认 2 次）；连续失败标记离线并上报 `Online{online:false}`，恢复后上报
//!    `Online{online:true}` 与一次完整 `DeviceUpsert`；
//! 5. `shutdown` 取消后 ≤1s 退出。
//!
//! `command()` 在已缓存的 pack 上做读-改-写，发送 `t:"cmd"`（`opt`/`p`），等待设备 `t:"res"` 且
//! `r == 200` 视为确认；成功后立即以确认后的属性发一次 `State` 增量，并以下一次轮询校正设备侧实际状态。
//!
//! 日志与错误信息不包含设备 key（`GreeCipher` 的 `Debug` 已脱敏，本模块也不格式化密钥）。

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex as StdMutex, MutexGuard};
use std::time::Duration;

use async_trait::async_trait;
use dwell_core::adapter::{online_event, Adapter, AdapterError, AdapterHealth, AdapterResult};
use dwell_core::model::{
    cap, AdapterEvent, Device, DeviceCommand, DeviceId, DeviceType, Eco, PropertyPatch,
};
use dwell_core::now_ms;
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use tokio::net::UdpSocket;
use tokio::sync::{mpsc, Mutex as AsyncMutex};
use tokio_util::sync::CancellationToken;

use crate::crypto::{key_from_bytes, key_from_str, GreeError};
use crate::discovery::normalize_mac;
use crate::encryption::{candidate_versions, CipherVersion, GreeCipher, GreeEncryption};
use crate::pack::{GreeFanSpeed, GreeMode, GreePack, STATUS_COLUMNS};
use crate::wire;

/// 协议标识（写入 `Device.proto` 与 `PropertyPatch.source`）。
pub const PROTO: &str = "gree-udp";

/// 默认轮询间隔。真机建议 15–30s 以降低空调主板负载（见 README）。
pub const DEFAULT_POLL_INTERVAL: Duration = Duration::from_secs(10);

/// 单次 UDP 请求等待回包的超时。
pub const DEFAULT_REQUEST_TIMEOUT: Duration = Duration::from_millis(1000);

/// 超时后的额外重试次数（总尝试次数 = 1 + 重试次数）。
pub const DEFAULT_RETRIES: usize = 2;

/// 单台格力设备的配置。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GreeDeviceConfig {
    /// 设备 MAC（12 位十六进制，可带 `:`/`-` 分隔；内部规范化为小写无分隔）。
    pub mac: String,
    /// 设备 IP（IPv4 字符串）。
    pub ip: String,
    /// 设备 UDP 端口（通常 7000；mock 为临时端口）。
    pub port: u16,
    /// 显示名；`None` 时回退为 `格力空调 <MAC 后 4 位>`。
    pub name: Option<String>,
    /// 设备 key（16 字节，通常为 16 个 ASCII 字符）；`None` 表示运行时通过 `bind` 获取。
    pub key: Option<Vec<u8>>,
    /// 加密版本选择；`Auto` 依次尝试 V1（ECB）、V2（GCM）。
    pub encryption: GreeEncryption,
    /// 型号（可选，仅用于展示；UDP 状态包通常不上报型号）。
    pub model: Option<String>,
}

impl GreeDeviceConfig {
    /// 最小配置：`Auto` 加密、无预置 key、无名字/型号。
    pub fn new(mac: impl Into<String>, ip: impl Into<String>, port: u16) -> Self {
        Self {
            mac: mac.into(),
            ip: ip.into(),
            port,
            name: None,
            key: None,
            encryption: GreeEncryption::Auto,
            model: None,
        }
    }

    /// 统一设备 ID：`gree:<mac 小写无冒号>`。
    pub fn device_id(&self) -> DeviceId {
        format!("gree:{}", normalize_mac(&self.mac))
    }
}

/// 格力适配器配置。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GreeConfig {
    pub devices: Vec<GreeDeviceConfig>,
    pub home_id: String,
    /// 轮询间隔（默认 10s；真机建议 15–30s）。
    pub poll_interval: Duration,
}

impl GreeConfig {
    /// 以给定设备构造配置，`home_id` 为空串、`poll_interval` 为默认 10s。
    pub fn new(devices: Vec<GreeDeviceConfig>) -> Self {
        Self {
            devices,
            home_id: String::new(),
            poll_interval: DEFAULT_POLL_INTERVAL,
        }
    }

    /// 设置 `home_id`。
    pub fn with_home_id(mut self, home_id: impl Into<String>) -> Self {
        self.home_id = home_id.into();
        self
    }

    /// 设置轮询间隔（必须 > 0；`connect` 会校验）。
    pub fn with_poll_interval(mut self, poll_interval: Duration) -> Self {
        self.poll_interval = poll_interval;
        self
    }
}

impl Default for GreeConfig {
    fn default() -> Self {
        Self {
            devices: Vec::new(),
            home_id: String::new(),
            poll_interval: DEFAULT_POLL_INTERVAL,
        }
    }
}

impl From<GreeError> for AdapterError {
    fn from(e: GreeError) -> Self {
        match e {
            GreeError::Crypto(m) => AdapterError::Auth(m),
            GreeError::Invalid(m) => AdapterError::Invalid(m),
            GreeError::Protocol(m) => AdapterError::Protocol(m),
            GreeError::Timeout(m) => AdapterError::Timeout(m),
            GreeError::Unsupported(m) => AdapterError::Unsupported(m),
            GreeError::Io(e) => AdapterError::Io(e),
        }
    }
}

/// 已建立的加密链路。
#[derive(Clone)]
struct Link {
    cipher: GreeCipher,
    /// 是否由运行时 `bind` 得到（`true` 时失败后可丢弃并重新绑定）。
    from_bind: bool,
}

#[derive(Default)]
struct DeviceState {
    /// 最近一次从设备读到的 pack（命令在它之上做读-改-写）。
    last_pack: Option<GreePack>,
    /// 最近一次上报/确认的属性快照。
    props: Map<String, Value>,
    online: bool,
    last_seen_at: i64,
    /// 展示名。
    name: String,
    /// 上一次上报的 Device 元数据（用于判断是否需要再次 Upsert）。
    last_device: Option<Device>,
}

struct DeviceRuntime {
    cfg: GreeDeviceConfig,
    mac: String,
    home_id: String,
    device_id: DeviceId,
    addr: String,
    link: AsyncMutex<Option<Link>>,
    state: StdMutex<DeviceState>,
    cancel: CancellationToken,
    /// `run` 注入的事件发送端；`command` 用它非阻塞地补发确认后的 State。
    events: StdMutex<Option<mpsc::Sender<AdapterEvent>>>,
    seq: AtomicU64,
}

struct RefreshOutcome {
    device: Device,
    patch: Option<PropertyPatch>,
    upsert: bool,
}

fn lock_state(state: &StdMutex<DeviceState>) -> MutexGuard<'_, DeviceState> {
    state
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn json_temp(v: f32) -> Value {
    let rounded = ((f64::from(v)) * 2.0).round() / 2.0;
    if rounded.fract() == 0.0 {
        json!(rounded as i64)
    } else {
        json!(rounded)
    }
}

fn default_name(mac: &str) -> String {
    let tail = mac.get(mac.len().saturating_sub(4)..).unwrap_or(mac);
    format!("格力空调 {tail}")
}

fn capabilities_for(pack: &GreePack) -> Vec<&'static str> {
    let mut caps = Vec::new();
    if pack.has_col("Pow") {
        caps.push(cap::POWER);
    }
    if pack.has_col("Mod") {
        caps.push(cap::MODE);
    }
    if pack.has_col("SetTem") {
        caps.push(cap::TARGET_TEMP);
    }
    if pack.has_col("WdSpd") {
        caps.push(cap::FAN_SPEED);
    }
    if pack.has_col("SwUpDn") {
        caps.push(cap::SWING);
    }
    caps
}

/// 由 pack 推导 dwell 属性；未上报的字段沿用 `prev` 中已有的值（不主动删除）。
fn props_from_pack(pack: &GreePack, prev: &Map<String, Value>) -> Map<String, Value> {
    let mut props = prev.clone();
    if let Some(on) = pack.power() {
        props.insert("on".into(), json!(on));
    }
    if let Some(mode) = pack.mode() {
        props.insert("mode".into(), json!(mode.as_str()));
    }
    if let Some(target) = pack.target_temp() {
        props.insert("target".into(), json_temp(target));
    }
    if let Some(fan) = pack.fan_speed() {
        props.insert("fan".into(), json!(fan.property_str()));
    }
    if let Some(swing) = pack.swing() {
        props.insert("swing".into(), json!(swing));
    }
    if let Some(indoor) = pack.indoor_temp() {
        props.insert("indoor".into(), json_temp(indoor));
    }
    props
}

fn diff_patch(
    device_id: &DeviceId,
    prev: &Map<String, Value>,
    next: &Map<String, Value>,
    ts: i64,
) -> Option<PropertyPatch> {
    let mut patch = PropertyPatch::new(device_id.clone(), ts).source(PROTO);
    let mut changed = false;
    for (k, v) in next {
        if prev.get(k) != Some(v) {
            patch = patch.set(k, v.clone());
            changed = true;
        }
    }
    if changed {
        Some(patch)
    } else {
        None
    }
}

fn device_meta_changed(prev: &Device, next: &Device) -> bool {
    prev.name != next.name
        || prev.home_id != next.home_id
        || prev.room_id != next.room_id
        || prev.device_type != next.device_type
        || prev.subtype != next.subtype
        || prev.eco != next.eco
        || prev.proto != next.proto
        || prev.model != next.model
        || prev.firmware != next.firmware
        || prev.capabilities != next.capabilities
}

fn value_as_str(v: &Value) -> Option<&str> {
    match v {
        Value::String(s) => Some(s.as_str()),
        _ => None,
    }
}

fn parse_bool_value(v: &Value) -> Option<bool> {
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

/// 目标温度：必须是 16–30 的整数（数字或数字字符串）。小数/越界/其它类型 → `None`。
fn parse_target_temp(v: &Value) -> Option<u8> {
    match v {
        Value::Number(n) => {
            if let Some(i) = n.as_i64() {
                u8::try_from(i).ok()
            } else {
                let f = n.as_f64()?;
                if f.fract() != 0.0 || f < 0.0 || f > 255.0 {
                    return None;
                }
                Some(f as u8)
            }
        }
        Value::String(s) => s.trim().parse::<u8>().ok(),
        _ => None,
    }
}

/// 发送一个事件；等待最多 500ms，避免事件通道背压阻塞设备任务。
async fn emit(events: &mpsc::Sender<AdapterEvent>, event: AdapterEvent) {
    match tokio::time::timeout(Duration::from_millis(500), events.send(event)).await {
        Ok(Ok(())) => {}
        Ok(Err(e)) => tracing::debug!(error = %e, "dwell-gree: event channel closed"),
        Err(_) => tracing::warn!("dwell-gree: event channel full for 500ms, dropped event"),
    }
}

impl DeviceRuntime {
    fn is_online(&self) -> bool {
        lock_state(&self.state).online
    }

    fn emit_nonblocking(&self, event: AdapterEvent) {
        let guard = self
            .events
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(tx) = guard.as_ref() {
            if let Err(e) = tx.try_send(event) {
                tracing::debug!(device = %self.device_id, error = %e, "dwell-gree: could not deliver state event");
            }
        }
    }

    /// 一次 UDP 请求/响应往返：重试 `retries` 次，只接受能解密为 JSON pack 的 `t:"pack"` 回包。
    async fn roundtrip(
        &self,
        cipher: &GreeCipher,
        plaintext: &[u8],
        timeout: Duration,
        retries: usize,
    ) -> Result<Value, GreeError> {
        let seq = self.seq.fetch_add(1, Ordering::Relaxed) + 1;
        let payload = wire::encode_request(&self.mac, seq, cipher, plaintext)?;
        let attempts = retries.saturating_add(1);
        let mut last_err: Option<GreeError> = None;
        for attempt in 0..attempts {
            if self.cancel.is_cancelled() {
                return Err(GreeError::Timeout("adapter is shutting down".into()));
            }
            match self.roundtrip_once(cipher, &payload, timeout).await {
                Ok(v) => return Ok(v),
                Err(e) => {
                    let retryable = matches!(e, GreeError::Timeout(_) | GreeError::Io(_));
                    tracing::debug!(
                        device = %self.device_id,
                        attempt = attempt + 1,
                        attempts,
                        error = %e,
                        "dwell-gree: udp request attempt failed"
                    );
                    last_err = Some(e);
                    if !retryable {
                        break;
                    }
                }
            }
        }
        Err(last_err.unwrap_or_else(|| GreeError::Timeout("request failed".into())))
    }

    async fn roundtrip_once(
        &self,
        cipher: &GreeCipher,
        payload: &[u8],
        timeout: Duration,
    ) -> Result<Value, GreeError> {
        let sock = UdpSocket::bind(("0.0.0.0", 0)).await?;
        sock.connect(&self.addr).await?;
        sock.send(payload).await?;
        let deadline = tokio::time::Instant::now() + timeout;
        let mut buf = vec![0u8; 4096];
        loop {
            let now = tokio::time::Instant::now();
            if now >= deadline {
                return Err(GreeError::Timeout(format!(
                    "no valid reply from {} within {:?}",
                    self.addr, timeout
                )));
            }
            let n = match tokio::time::timeout_at(deadline, sock.recv(&mut buf)).await {
                Err(_) => {
                    return Err(GreeError::Timeout(format!(
                        "no valid reply from {} within {:?}",
                        self.addr, timeout
                    )))
                }
                Ok(Err(e)) if e.kind() == std::io::ErrorKind::ConnectionRefused => {
                    // ICMP 端口不可达：对端可能正在重启，等到 deadline。
                    tracing::debug!(device = %self.device_id, "dwell-gree: udp port unreachable, still waiting");
                    continue;
                }
                Ok(Err(e)) => return Err(GreeError::Io(e)),
                Ok(Ok(n)) => n,
            };
            let value = match wire::parse_json_prefix(&buf[..n]) {
                Ok(v) => v,
                Err(e) => {
                    tracing::debug!(device = %self.device_id, error = %e, "dwell-gree: ignoring malformed datagram");
                    continue;
                }
            };
            let t = value.get("t").and_then(Value::as_str).unwrap_or("");
            if t != "pack" {
                tracing::debug!(device = %self.device_id, t, "dwell-gree: ignoring non-pack datagram");
                continue;
            }
            match wire::decode_pack_value(&value, cipher) {
                Ok(pack_value) => return Ok(pack_value),
                Err(e) => {
                    tracing::debug!(device = %self.device_id, error = %e, "dwell-gree: ignoring undecodable pack datagram");
                    continue;
                }
            }
        }
    }

    /// 按指定版本建立链路：有预置 key 直接使用；否则用通用密钥 `bind` 并解析 `bindok.key`。
    async fn establish(
        &self,
        version: CipherVersion,
        timeout: Duration,
        retries: usize,
    ) -> Result<Link, GreeError> {
        if let Some(key_bytes) = &self.cfg.key {
            let key = key_from_bytes(key_bytes)?;
            return Ok(Link {
                cipher: GreeCipher::new(version, key),
                from_bind: false,
            });
        }
        let generic = GreeCipher::generic(version);
        let plain = wire::bind_plaintext(&self.mac, version);
        let pack_value = self.roundtrip(&generic, &plain, timeout, retries).await?;
        let t = pack_value.get("t").and_then(Value::as_str).unwrap_or("");
        // 参考实现 `gree.py` 用 `bind_resp["t"].lower() == "bindok"`，这里同样大小写不敏感。
        if !t.eq_ignore_ascii_case("bindok") {
            return Err(GreeError::Protocol(format!(
                "expected bindok reply, got t={t:?}"
            )));
        }
        if let Some(r) = pack_value.get("r").and_then(Value::as_i64) {
            if r != 200 {
                return Err(GreeError::Protocol(format!(
                    "device rejected bind with r={r}"
                )));
            }
        }
        let key_str = pack_value
            .get("key")
            .and_then(Value::as_str)
            .ok_or_else(|| GreeError::Protocol("bindok reply missing `key` string".into()))?;
        let key = key_from_str(key_str)?;
        Ok(Link {
            cipher: GreeCipher::new(version, key),
            from_bind: true,
        })
    }

    async fn status_with(
        &self,
        cipher: &GreeCipher,
        timeout: Duration,
        retries: usize,
    ) -> Result<GreePack, AdapterError> {
        let plain = wire::status_plaintext(&self.mac, STATUS_COLUMNS);
        let pack_value = self.roundtrip(cipher, &plain, timeout, retries).await?;
        if let Some(r) = pack_value.get("r").and_then(Value::as_i64) {
            if r != 200 {
                return Err(AdapterError::Protocol(format!("status reply r={r}")));
            }
        }
        Ok(GreePack::from_value(pack_value)?)
    }

    /// 无链路时按候选版本（`Auto` → V1、V2）依次尝试：建立链路并立刻用一次状态查询验证。
    async fn query_status(
        &self,
        link: &mut Option<Link>,
        timeout: Duration,
        retries: usize,
    ) -> Result<GreePack, AdapterError> {
        if let Some(l) = link.as_ref() {
            return self.status_with(&l.cipher, timeout, retries).await;
        }
        let mut last_err: Option<AdapterError> = None;
        for &version in candidate_versions(self.cfg.encryption) {
            match self.establish(version, timeout, retries).await {
                Ok(l) => match self.status_with(&l.cipher, timeout, retries).await {
                    Ok(pack) => {
                        tracing::info!(device = %self.device_id, version = version.as_str(), "dwell-gree: link established");
                        *link = Some(l);
                        return Ok(pack);
                    }
                    Err(e) => {
                        tracing::debug!(device = %self.device_id, version = version.as_str(), error = %e, "dwell-gree: status after link setup failed");
                        last_err = Some(e);
                    }
                },
                Err(e) => {
                    let e: AdapterError = e.into();
                    tracing::debug!(device = %self.device_id, version = version.as_str(), error = %e, "dwell-gree: link setup failed");
                    last_err = Some(e);
                }
            }
        }
        Err(last_err
            .unwrap_or_else(|| AdapterError::Other("no encryption candidate configured".into())))
    }

    fn build_device(
        &self,
        pack: &GreePack,
        props: &Map<String, Value>,
        name: &str,
        now: i64,
    ) -> Device {
        let mut dev = Device::new(
            self.device_id.clone(),
            name,
            DeviceType::Ac,
            Eco::Gree,
            PROTO,
        );
        dev.home_id = self.home_id.clone();
        dev.model = self.cfg.model.clone().or_else(|| {
            pack.raw("model")
                .and_then(Value::as_str)
                .map(str::to_string)
        });
        dev.firmware = pack.firmware().map(str::to_string);
        dev.ip = Some(self.cfg.ip.clone());
        dev.online = true;
        dev.capabilities = capabilities_for(pack)
            .into_iter()
            .map(str::to_string)
            .collect();
        dev.properties = props.clone();
        dev.updated_at = now;
        dev
    }

    /// 轮询一次：必要时绑定/重建链路、查询状态、更新缓存并给出待上报事件。
    /// 失败时把设备标记为离线（锁等待超时除外）。
    async fn refresh(
        &self,
        timeout: Duration,
        retries: usize,
    ) -> Result<RefreshOutcome, AdapterError> {
        let was_online = self.is_online();
        let mut link = tokio::time::timeout(timeout, self.link.lock())
            .await
            .map_err(|_| AdapterError::Timeout("timed out waiting for device link lock".into()))?;
        let mut result = self.query_status(&mut link, timeout, retries).await;
        if result.is_err()
            && self.cfg.key.is_none()
            && link.as_ref().map(|l| l.from_bind).unwrap_or(false)
        {
            // 运行时绑定的 key 可能已因设备重启/重新配网失效：丢弃后重新 bind。
            tracing::debug!(device = %self.device_id, "dwell-gree: runtime key no longer accepted, re-binding");
            *link = None;
            result = self.query_status(&mut link, timeout, retries).await;
        }
        let pack = match result {
            Ok(p) => p,
            Err(e) => {
                let mut st = lock_state(&self.state);
                st.online = false;
                return Err(e);
            }
        };
        let now = now_ms();
        let mut st = lock_state(&self.state);
        let prev_props = st.props.clone();
        let new_props = props_from_pack(&pack, &prev_props);
        let device = self.build_device(&pack, &new_props, &st.name, now);
        let meta_changed = match &st.last_device {
            None => true,
            Some(prev) => device_meta_changed(prev, &device),
        };
        let patch = diff_patch(&self.device_id, &prev_props, &new_props, now);
        if capabilities_for(&pack).is_empty() {
            tracing::warn!(device = %self.device_id, "dwell-gree: status pack contains none of the known control columns");
        }
        st.props = new_props;
        st.last_pack = Some(pack);
        st.online = true;
        st.last_seen_at = now;
        st.last_device = Some(device.clone());
        Ok(RefreshOutcome {
            device,
            patch,
            upsert: meta_changed || !was_online,
        })
    }

    /// 下发一条指令：校验 → 读-改-写 pack → 发送 `t:"cmd"` → 校验 `t:"res"` 且 `r == 200`。
    async fn command(
        &self,
        cmd: &DeviceCommand,
        timeout: Duration,
        retries: usize,
    ) -> AdapterResult<()> {
        if !self.is_online() {
            return Err(AdapterError::Offline(format!(
                "device {} is offline",
                self.device_id
            )));
        }
        let link_guard = tokio::time::timeout(timeout, self.link.lock())
            .await
            .map_err(|_| AdapterError::Timeout("timed out waiting for device link lock".into()))?;
        let link = link_guard.as_ref().ok_or_else(|| {
            AdapterError::Offline(format!("device {} has no active link", self.device_id))
        })?;
        let base = {
            let st = lock_state(&self.state);
            st.last_pack.clone().ok_or_else(|| {
                AdapterError::Offline(format!("device {} has no known state yet", self.device_id))
            })?
        };
        let mut pack = base.clone();
        let capability = cmd.capability.as_str();
        match capability {
            cap::POWER => {
                let on = parse_bool_value(&cmd.value).ok_or_else(|| {
                    AdapterError::Invalid(format!("power expects bool, got {}", cmd.value))
                })?;
                pack.set_power(on)?;
            }
            cap::MODE => {
                let raw = value_as_str(&cmd.value).ok_or_else(|| {
                    AdapterError::Invalid(format!("mode expects a string, got {}", cmd.value))
                })?;
                let mode = GreeMode::parse(raw).ok_or_else(|| {
                    AdapterError::Invalid(format!(
                        "unknown gree mode `{raw}` (expected auto/cool/dry/fan/heat)"
                    ))
                })?;
                pack.set_mode(mode)?;
            }
            cap::TARGET_TEMP => {
                let temp = parse_target_temp(&cmd.value).ok_or_else(|| {
                    AdapterError::Invalid(format!(
                        "target_temp expects an integer 16..=30, got {}",
                        cmd.value
                    ))
                })?;
                pack.set_target_temp(temp)?;
            }
            cap::FAN_SPEED => {
                let raw = value_as_str(&cmd.value).ok_or_else(|| {
                    AdapterError::Invalid(format!("fan_speed expects a string, got {}", cmd.value))
                })?;
                let fan = GreeFanSpeed::parse(raw).ok_or_else(|| {
                    AdapterError::Invalid(format!(
                        "unknown gree fan speed `{raw}` (expected auto/low/mid/high)"
                    ))
                })?;
                pack.set_fan_speed(fan)?;
            }
            cap::SWING => {
                let on = parse_bool_value(&cmd.value).ok_or_else(|| {
                    AdapterError::Invalid(format!("swing expects bool, got {}", cmd.value))
                })?;
                pack.set_swing(on)?;
            }
            other => {
                return Err(AdapterError::Unsupported(format!(
                    "capability `{other}` is not supported by the gree-udp adapter"
                )));
            }
        }
        let changed = pack.changed_cols(&base);
        if changed.is_empty() {
            // 设备已处于目标状态：无需发送，视为成功（幂等）。
            return Ok(());
        }
        let values = pack.values_of(&changed);
        let plain = wire::command_plaintext(&changed, &values);
        let reply = self
            .roundtrip(&link.cipher, &plain, timeout, retries)
            .await?;
        let t = reply.get("t").and_then(Value::as_str).unwrap_or("");
        if t != "res" {
            return Err(AdapterError::Protocol(format!(
                "unexpected command reply type t={t:?} (expected \"res\")"
            )));
        }
        let r = reply.get("r").and_then(Value::as_i64);
        if r != Some(200) {
            return Err(AdapterError::Protocol(format!(
                "device did not confirm command (r={r:?})"
            )));
        }
        let now = now_ms();
        let mut st = lock_state(&self.state);
        let prev_props = st.props.clone();
        let new_props = props_from_pack(&pack, &prev_props);
        st.last_pack = Some(pack);
        st.props = new_props;
        let patch = diff_patch(&self.device_id, &prev_props, &st.props, now);
        st.last_seen_at = now;
        drop(st);
        if let Some(patch) = patch {
            self.emit_nonblocking(AdapterEvent::State(patch));
        }
        Ok(())
    }
}

async fn device_task(
    rt: Arc<DeviceRuntime>,
    events: mpsc::Sender<AdapterEvent>,
    cancel: CancellationToken,
    poll_interval: Duration,
    timeout: Duration,
    retries: usize,
) {
    let mut offline_reported = false;
    loop {
        if cancel.is_cancelled() {
            break;
        }
        let was_online = rt.is_online();
        let outcome = tokio::select! {
            biased;
            _ = cancel.cancelled() => break,
            r = rt.refresh(timeout, retries) => r,
        };
        match outcome {
            Ok(refresh) => {
                offline_reported = false;
                if refresh.upsert {
                    emit(
                        &events,
                        AdapterEvent::DeviceUpsert {
                            device: refresh.device,
                        },
                    )
                    .await;
                }
                if let Some(patch) = refresh.patch {
                    emit(&events, AdapterEvent::State(patch)).await;
                }
                if !was_online {
                    emit(&events, online_event(rt.device_id.clone(), true, now_ms())).await;
                }
            }
            Err(e) => {
                tracing::warn!(device = %rt.device_id, error = %e, "dwell-gree: poll failed");
                // 只有真正失败（refresh 已把设备标记为离线）才上报离线；等锁超时等内部错误不算设备离线。
                if !rt.is_online() {
                    if was_online || !offline_reported {
                        emit(&events, online_event(rt.device_id.clone(), false, now_ms())).await;
                    }
                    offline_reported = true;
                }
            }
        }
        tokio::select! {
            biased;
            _ = cancel.cancelled() => break,
            _ = tokio::time::sleep(poll_interval) => {}
        }
    }
}

/// 格力空调适配器（每台设备一个后台任务；共享同一份配置快照）。
pub struct GreeAdapter {
    poll_interval: Duration,
    request_timeout: Duration,
    retries: usize,
    devices: Vec<Arc<DeviceRuntime>>,
    by_id: HashMap<DeviceId, Arc<DeviceRuntime>>,
    connected: Arc<AtomicBool>,
    shutdown: CancellationToken,
}

impl GreeAdapter {
    /// 校验配置并构造适配器（不发起网络 IO；绑定/首次查询在 [`Adapter::run`] 中进行）。
    ///
    /// 错误：MAC 不是 12 位十六进制、IP 为空、key 长度非 16 字节、设备重复、`poll_interval` 为 0 → `Invalid`。
    pub async fn connect(cfg: GreeConfig) -> Result<Self, AdapterError> {
        if cfg.poll_interval.is_zero() {
            return Err(AdapterError::Invalid(
                "poll_interval must be greater than zero".into(),
            ));
        }
        if cfg.devices.is_empty() {
            tracing::warn!(
                "dwell-gree: GreeConfig contains no devices; adapter will idle until shutdown"
            );
        }
        let mut devices = Vec::with_capacity(cfg.devices.len());
        let mut by_id: HashMap<DeviceId, Arc<DeviceRuntime>> = HashMap::new();
        let cfg_home_id = cfg.home_id.clone();
        for dc in cfg.devices {
            let mac = normalize_mac(&dc.mac);
            if mac.len() != 12 || !mac.bytes().all(|b| b.is_ascii_hexdigit()) {
                return Err(AdapterError::Invalid(format!(
                    "invalid Gree MAC address `{}` (expected 12 hex digits, e.g. a1b2c3d4e5f6)",
                    dc.mac
                )));
            }
            let ip = dc.ip.trim().to_string();
            if ip.is_empty() {
                return Err(AdapterError::Invalid(format!(
                    "device {mac}: empty ip address"
                )));
            }
            if let Some(k) = &dc.key {
                key_from_bytes(k)
                    .map_err(|e| AdapterError::Invalid(format!("device {mac}: {e}")))?;
            }
            let port = if dc.port == 0 {
                wire::DEFAULT_PORT
            } else {
                dc.port
            };
            let device_id: DeviceId = format!("gree:{mac}");
            if by_id.contains_key(&device_id) {
                return Err(AdapterError::Invalid(format!(
                    "duplicate Gree device {device_id}"
                )));
            }
            let name = dc
                .name
                .clone()
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| default_name(&mac));
            let addr = if ip.contains(':') && !ip.starts_with('[') {
                format!("[{ip}]:{port}")
            } else {
                format!("{ip}:{port}")
            };
            let cfg = GreeDeviceConfig {
                mac: mac.clone(),
                ip,
                port,
                name: Some(name.clone()),
                ..dc
            };
            let rt = Arc::new(DeviceRuntime {
                cfg,
                mac,
                home_id: cfg_home_id.clone(),
                device_id: device_id.clone(),
                addr,
                link: AsyncMutex::new(None),
                state: StdMutex::new(DeviceState {
                    name,
                    ..DeviceState::default()
                }),
                cancel: CancellationToken::new(),
                events: StdMutex::new(None),
                seq: AtomicU64::new(0),
            });
            by_id.insert(device_id, rt.clone());
            devices.push(rt);
        }
        Ok(Self {
            poll_interval: cfg.poll_interval,
            request_timeout: DEFAULT_REQUEST_TIMEOUT,
            retries: DEFAULT_RETRIES,
            devices,
            by_id,
            connected: Arc::new(AtomicBool::new(false)),
            shutdown: CancellationToken::new(),
        })
    }

    /// 覆盖单次请求超时（默认 1s）与重试次数（默认 2）。
    pub fn with_request_policy(mut self, request_timeout: Duration, retries: usize) -> Self {
        if !request_timeout.is_zero() {
            self.request_timeout = request_timeout;
        }
        self.retries = retries;
        self
    }

    /// 已配置的设备 ID 列表（`gree:<mac>`）。
    pub fn device_ids(&self) -> Vec<DeviceId> {
        self.devices.iter().map(|d| d.device_id.clone()).collect()
    }

    /// 健康状态：`connected` 表示适配器已启动且尚未停止（UDP 无长连接，单台设备离线不影响整体）。
    pub fn health(&self) -> AdapterHealth {
        let mut h = AdapterHealth::new(
            Eco::Gree,
            self.connected.load(Ordering::SeqCst) && !self.shutdown.is_cancelled(),
        );
        h.detail = Some(format!("gree-udp: {} device(s)", self.devices.len()));
        h.last_seen_at = self
            .devices
            .iter()
            .map(|d| lock_state(&d.state).last_seen_at)
            .max()
            .unwrap_or(0);
        h
    }
}

#[async_trait]
impl Adapter for GreeAdapter {
    fn eco(&self) -> Eco {
        Eco::Gree
    }

    async fn run(
        &self,
        events: mpsc::Sender<AdapterEvent>,
        shutdown: CancellationToken,
    ) -> AdapterResult<()> {
        self.connected.store(true, Ordering::SeqCst);
        if shutdown.is_cancelled() || self.shutdown.is_cancelled() {
            self.connected.store(false, Ordering::SeqCst);
            return Ok(());
        }
        let child = shutdown.child_token();
        let mut handles = Vec::with_capacity(self.devices.len());
        for rt in &self.devices {
            // 外部 shutdown 取消时同步取消该设备的 token（供请求循环中途退出）。
            let device_cancel = rt.cancel.clone();
            let outer = shutdown.clone();
            tokio::spawn(async move {
                outer.cancelled().await;
                device_cancel.cancel();
            });
            {
                let mut slot = rt.events.lock().unwrap_or_else(|p| p.into_inner());
                *slot = Some(events.clone());
            }
            let rt = rt.clone();
            let ev = events.clone();
            let cancel = child.clone();
            let poll = self.poll_interval;
            let timeout = self.request_timeout;
            let retries = self.retries;
            handles.push(tokio::spawn(async move {
                device_task(rt, ev, cancel, poll, timeout, retries).await;
            }));
        }
        shutdown.cancelled().await;
        child.cancel();
        self.shutdown.cancel();
        let join_deadline = tokio::time::Instant::now() + Duration::from_millis(900);
        for h in handles {
            let now = tokio::time::Instant::now();
            if now >= join_deadline {
                h.abort();
                continue;
            }
            if tokio::time::timeout_at(join_deadline, h).await.is_err() {
                tracing::warn!(
                    "dwell-gree: device task did not stop within shutdown budget; aborted"
                );
            }
        }
        for rt in &self.devices {
            let mut slot = rt.events.lock().unwrap_or_else(|p| p.into_inner());
            *slot = None;
        }
        self.connected.store(false, Ordering::SeqCst);
        Ok(())
    }

    async fn command(&self, cmd: DeviceCommand) -> AdapterResult<()> {
        if self.shutdown.is_cancelled() || !self.connected.load(Ordering::SeqCst) {
            return Err(AdapterError::NotConnected(
                "gree adapter is not running".into(),
            ));
        }
        let rt = self.by_id.get(&cmd.device_id).ok_or_else(|| {
            AdapterError::Unsupported(format!("unknown Gree device {}", cmd.device_id))
        })?;
        rt.command(&cmd, self.request_timeout, self.retries).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn config_defaults_and_device_id() {
        let cfg = GreeConfig::default();
        assert_eq!(cfg.poll_interval, Duration::from_secs(10));
        assert!(cfg.devices.is_empty());
        let d = GreeDeviceConfig::new("A1:B2:C3:D4:E5:F6", "192.168.1.20", 7000);
        assert_eq!(d.encryption, GreeEncryption::Auto);
        assert_eq!(d.key, None);
        assert_eq!(d.device_id(), "gree:a1b2c3d4e5f6");
    }

    #[tokio::test]
    async fn connect_validates_configuration() {
        let mut cfg = GreeConfig::new(vec![GreeDeviceConfig::new(
            "a1b2c3d4e5f6",
            "127.0.0.1",
            7000,
        )]);
        cfg.poll_interval = Duration::ZERO;
        assert!(matches!(
            GreeAdapter::connect(cfg).await,
            Err(AdapterError::Invalid(_))
        ));

        let bad_mac = GreeConfig::new(vec![GreeDeviceConfig::new("zz-bad", "127.0.0.1", 7000)]);
        assert!(matches!(
            GreeAdapter::connect(bad_mac).await,
            Err(AdapterError::Invalid(_))
        ));

        let empty_ip = GreeConfig::new(vec![GreeDeviceConfig::new("a1b2c3d4e5f6", "  ", 7000)]);
        assert!(matches!(
            GreeAdapter::connect(empty_ip).await,
            Err(AdapterError::Invalid(_))
        ));

        let mut short_key = GreeDeviceConfig::new("a1b2c3d4e5f6", "127.0.0.1", 7000);
        short_key.key = Some(b"short".to_vec());
        assert!(matches!(
            GreeAdapter::connect(GreeConfig::new(vec![short_key])).await,
            Err(AdapterError::Invalid(_))
        ));

        let dup = GreeConfig::new(vec![
            GreeDeviceConfig::new("a1b2c3d4e5f6", "127.0.0.1", 7000),
            GreeDeviceConfig::new("A1:B2:C3:D4:E5:F6", "127.0.0.2", 7000),
        ]);
        assert!(matches!(
            GreeAdapter::connect(dup).await,
            Err(AdapterError::Invalid(_))
        ));

        // 合法配置：规范化 MAC、port 0 → 7000、自动命名
        let mut ok = GreeDeviceConfig::new("A1:B2:C3:D4:E5:F6", "127.0.0.1", 0);
        ok.key = Some(b"0123456789abcdef".to_vec());
        let adapter = GreeAdapter::connect(GreeConfig::new(vec![ok]))
            .await
            .unwrap();
        assert_eq!(adapter.eco(), Eco::Gree);
        assert_eq!(adapter.device_ids(), vec!["gree:a1b2c3d4e5f6".to_string()]);
        let rt = &adapter.devices[0];
        assert_eq!(rt.addr, "127.0.0.1:7000");
        assert_eq!(rt.cfg.port, 7000);
        assert_eq!(rt.state.lock().unwrap().name, "格力空调 e5f6");
        let h = adapter.health();
        assert!(!h.connected, "not connected until run() starts");
        assert_eq!(h.eco, Eco::Gree);
    }

    #[tokio::test]
    async fn command_before_run_is_not_connected() {
        let cfg = GreeConfig::new(vec![GreeDeviceConfig::new("a1b2c3d4e5f6", "127.0.0.1", 9)]);
        let adapter = GreeAdapter::connect(cfg).await.unwrap();
        let cmd = DeviceCommand {
            msg_id: "m1".into(),
            device_id: "gree:a1b2c3d4e5f6".to_string(),
            capability: "power".into(),
            value: json!(true),
            ts: 0,
        };
        assert!(matches!(
            adapter.command(cmd).await,
            Err(AdapterError::NotConnected(_))
        ));
    }

    #[test]
    fn value_parsers() {
        assert_eq!(parse_bool_value(&json!(true)), Some(true));
        assert_eq!(parse_bool_value(&json!(0)), Some(false));
        assert_eq!(parse_bool_value(&json!("off")), Some(false));
        assert_eq!(parse_bool_value(&json!("maybe")), None);
        assert_eq!(parse_bool_value(&json!(2)), None);
        assert_eq!(parse_target_temp(&json!(24)), Some(24));
        assert_eq!(parse_target_temp(&json!("30")), Some(30));
        assert_eq!(parse_target_temp(&json!(24.5)), None);
        assert_eq!(parse_target_temp(&json!(24.0)), Some(24));
        assert_eq!(parse_target_temp(&json!(-1)), None);
        assert_eq!(parse_target_temp(&json!(300)), None);
        assert_eq!(parse_target_temp(&json!("abc")), None);
        assert_eq!(parse_target_temp(&json!(null)), None);
        assert_eq!(json_temp(24.0), json!(24));
        assert_eq!(json_temp(24.5), json!(24.5));
        assert_eq!(json_temp(24.4), json!(24.5));
    }
}
