//! 自研设备统一 JSON 协议（v1）。
//!
//! 固件通过 HTTP 暴露三个接口（`Authorization: Bearer <token>`）：
//!
//! - `GET /api/v1/info` → [`DeviceMeta`]：设备身份、类型、能力与属性声明；
//! - `GET /api/v1/state` → [`StateMsg`]：在线标志与当前属性快照；
//! - `POST /api/v1/cmd`（请求体 [`CmdMsg`]）→ [`AckMsg`]：执行能力指令。
//!
//! 字段与 `docs/接入扩展方案.md` 一致；协议带 `schema` 版本号，中枢只接受 `<= SCHEMA_VERSION`。

use std::collections::HashSet;

use dwell_core::model::{cap, prop, DeviceType};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::error::DiyError;

/// 中枢支持的最高协议版本。
pub const SCHEMA_VERSION: u32 = 1;
/// HTTP 协议标识。
pub const PROTO_HTTP: &str = "diy-http";
/// MQTT 协议标识（配置字段保留，当前适配器只做 HTTP 轮询）。
pub const PROTO_MQTT: &str = "diy-mqtt";
/// 设备信息接口路径。
pub const PATH_INFO: &str = "/api/v1/info";
/// 设备状态接口路径。
pub const PATH_STATE: &str = "/api/v1/state";
/// 命令接口路径。
pub const PATH_CMD: &str = "/api/v1/cmd";
/// 计量能力（只读声明）。
pub const CAP_METERING: &str = "metering";
/// 水/气流量计量能力（只读声明）。
pub const CAP_FLOW_METERING: &str = "flow_metering";

/// 中枢认识的指令能力键（`capability` 字段）。
pub const KNOWN_CAPABILITIES: &[&str] = &[
    cap::POWER,
    cap::BRIGHTNESS,
    cap::COLOR_TEMP,
    cap::TARGET_TEMP,
    cap::MODE,
    cap::FAN_SPEED,
    cap::SWING,
    cap::POSITION,
    CAP_METERING,
    CAP_FLOW_METERING,
];

/// 中枢认识的只读遥测属性键（不属于指令能力）。
pub const TELEMETRY_PROPERTIES: &[&str] = &[
    prop::INDOOR,
    prop::OPEN,
    prop::BATTERY,
    prop::TEMP,
    prop::HUM,
    prop::HEATING,
    prop::WATER_TEMP,
    prop::REMAIN_MIN,
    prop::POWER_W,
    "energy_total_kwh",
    "voltage_v",
    "current_a",
    "volume_total_m3",
    "flow_m3h",
];

/// 可写属性键（与指令能力同名）。
pub const WRITABLE_PROPERTIES: &[&str] = &[
    prop::ON,
    prop::BRI,
    prop::CT,
    prop::TARGET,
    prop::MODE,
    prop::FAN,
    prop::SWING,
    "position",
];

fn default_schema() -> u32 {
    SCHEMA_VERSION
}

fn default_true() -> bool {
    true
}

/// `GET /api/v1/info` 的响应。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DeviceMeta {
    /// 协议版本（缺省按 1 处理）。
    #[serde(default = "default_schema")]
    pub schema: u32,
    /// 设备唯一 ID（1–64 位小写字母/数字/`-`/`_`，建议用 MAC 或芯片 ID）。
    pub device_id: String,
    /// 设备自报名称（配对时用户填写的名称优先）。
    #[serde(default)]
    pub name: Option<String>,
    /// 型号，如 `esp32-c3-relay-1`。
    #[serde(default)]
    pub model: Option<String>,
    /// 固件版本，如 `1.0.0`。
    #[serde(default)]
    pub firmware: Option<String>,
    /// 设备品类。
    #[serde(rename = "type")]
    pub device_type: DeviceType,
    /// 传感器细分子类（`door` / `th` / `smoke` / `gas` / `leak` 等）。
    #[serde(default)]
    pub subtype: Option<String>,
    /// 能力声明（`switch`/`light`/`sensor` 等在固件侧翻译为中枢能力键：`power` / `brightness` / …）。
    #[serde(default)]
    pub capabilities: Vec<String>,
    /// 属性声明（可写属性键 + 遥测属性键）。
    #[serde(default)]
    pub props: Vec<String>,
}

/// `GET /api/v1/state` 的响应。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct StateMsg {
    /// 协议版本。
    #[serde(default = "default_schema")]
    pub schema: u32,
    /// 设备侧采样时间（Unix 毫秒；0/缺省由中枢打时间）。
    #[serde(default)]
    pub ts: i64,
    /// 设备是否在线（如传感器睡眠时可为 false）。
    #[serde(default = "default_true")]
    pub online: bool,
    /// 当前属性快照。
    #[serde(default)]
    pub props: Map<String, Value>,
    /// Wi-Fi 信号强度（dBm，可选）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rssi: Option<i64>,
}

/// `POST /api/v1/cmd` 的请求体。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CmdMsg {
    /// 协议版本。
    #[serde(default = "default_schema")]
    pub schema: u32,
    /// 中枢生成的指令 ID（设备须在 ack 中原样回传）。
    pub msg_id: String,
    /// 能力键（`power` / `brightness` / `target_temp` …）。
    pub capability: String,
    /// 目标值。
    pub value: Value,
    /// 下发时间（Unix 毫秒）。
    #[serde(default)]
    pub ts: i64,
}

/// ack 的机器可读码。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum AckCode {
    /// 执行成功。
    Ok,
    /// 不支持的能力或设备。
    Unsupported,
    /// 参数无效。
    Invalid,
    /// 设备离线 / 正在重启。
    Offline,
    /// 设备执行超时。
    Timeout,
    /// 未知。
    #[default]
    Unknown,
}

/// `POST /api/v1/cmd` 的响应。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AckMsg {
    /// 协议版本。
    #[serde(default = "default_schema")]
    pub schema: u32,
    /// 回传的指令 ID。
    #[serde(default)]
    pub msg_id: String,
    /// 是否执行成功。
    pub ok: bool,
    /// 失败原因码（`ok=true` 时忽略）。
    #[serde(default)]
    pub code: AckCode,
    /// 设备侧完成时间（可选）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ts: Option<i64>,
    /// 失败说明（可选）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
}

/// 把任意输入规范化为设备原生 ID（小写、去首尾空白）；非法字符直接拒绝。
pub fn normalize_device_id(raw: &str) -> Result<String, DiyError> {
    let id = raw.trim().to_ascii_lowercase();
    if id.is_empty() || id.len() > 64 {
        return Err(DiyError::Invalid(
            "设备 device_id 长度需为 1–64 个字符".to_string(),
        ));
    }
    if !id
        .chars()
        .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-' || c == '_')
    {
        return Err(DiyError::Invalid(format!(
            "设备 device_id「{raw}」只能包含小写字母、数字、- 和 _"
        )));
    }
    Ok(id)
}

/// 中枢影子里的设备 ID（`esp32:<device_id>`）。
pub fn model_id(device_id: &str) -> String {
    format!("esp32:{device_id}")
}

/// 从影子设备 ID 还原设备原生 ID。
pub fn native_id(model_device_id: &str) -> &str {
    model_device_id
        .strip_prefix("esp32:")
        .unwrap_or(model_device_id)
}

/// 校验并规范化设备元数据（版本、device_id、能力与属性键大小写）。
pub fn validate_meta(meta: &mut DeviceMeta) -> Result<(), DiyError> {
    if meta.schema == 0 || meta.schema > SCHEMA_VERSION {
        return Err(DiyError::Protocol(format!(
            "设备协议版本 {} 不受支持（中枢支持 1–{SCHEMA_VERSION}），请升级中枢或刷写兼容固件",
            meta.schema
        )));
    }
    meta.device_id = normalize_device_id(&meta.device_id)?;
    meta.name = meta
        .name
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    meta.model = meta
        .model
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    meta.firmware = meta
        .firmware
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    meta.subtype = meta
        .subtype
        .as_deref()
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| !s.is_empty());
    let mut caps = Vec::new();
    for c in &meta.capabilities {
        let c = c.trim().to_ascii_lowercase();
        if KNOWN_CAPABILITIES.contains(&c.as_str()) && !caps.contains(&c) {
            caps.push(c);
        }
    }
    meta.capabilities = caps;
    let mut props = Vec::new();
    for p in &meta.props {
        let p = p.trim().to_string();
        if (WRITABLE_PROPERTIES.contains(&p.as_str()) || TELEMETRY_PROPERTIES.contains(&p.as_str()))
            && !props.contains(&p)
        {
            props.push(p);
        }
    }
    meta.props = props;
    Ok(())
}

/// 解析 `GET /api/v1/info` 的响应体。
pub fn parse_meta(text: &str) -> Result<DeviceMeta, DiyError> {
    let mut meta: DeviceMeta = serde_json::from_str(text)
        .map_err(|e| DiyError::Protocol(format!("info 响应不是有效的设备描述：{e}")))?;
    validate_meta(&mut meta)?;
    Ok(meta)
}

/// 解析 `GET /api/v1/state` 的响应体，只保留中枢认识的属性。
pub fn parse_state(text: &str) -> Result<StateMsg, DiyError> {
    let mut state: StateMsg = serde_json::from_str(text)
        .map_err(|e| DiyError::Protocol(format!("state 响应不是有效的状态 JSON：{e}")))?;
    if state.schema == 0 || state.schema > SCHEMA_VERSION {
        return Err(DiyError::Protocol(format!(
            "state 协议版本 {} 不受支持（中枢支持 1–{SCHEMA_VERSION}）",
            state.schema
        )));
    }
    if state.ts < 0 {
        state.ts = 0;
    }
    state.props = filter_props(state.props);
    Ok(state)
}

/// 解析 `POST /api/v1/cmd` 的响应体。
pub fn parse_ack(text: &str) -> Result<AckMsg, DiyError> {
    serde_json::from_str(text).map_err(|e| DiyError::Protocol(format!("ack 不是有效 JSON：{e}")))
}

/// 过滤属性：只保留中枢认识的可写属性与遥测属性，丢弃未知键（前向兼容）。
pub fn filter_props(props: Map<String, Value>) -> Map<String, Value> {
    props
        .into_iter()
        .filter(|(k, _)| {
            WRITABLE_PROPERTIES.contains(&k.as_str()) || TELEMETRY_PROPERTIES.contains(&k.as_str())
        })
        .collect()
}

/// 设备类型 → 中文展示名（前端展示用，协议文档里写死的字符串）。
pub fn device_type_str(t: DeviceType) -> &'static str {
    match t {
        DeviceType::Light => "light",
        DeviceType::Ac => "ac",
        DeviceType::WaterHeater => "water_heater",
        DeviceType::Sensor => "sensor",
        DeviceType::Switch => "switch",
        DeviceType::Plug => "plug",
        DeviceType::Curtain => "curtain",
        DeviceType::Camera => "camera",
        DeviceType::Nvr => "nvr",
    }
}

/// 配对表单里用户选择的类型字符串 → `DeviceType`。
pub fn parse_device_type(raw: &str) -> Option<DeviceType> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "light" | "灯" | "灯光" => Some(DeviceType::Light),
        "switch" | "开关" => Some(DeviceType::Switch),
        "plug" | "socket" | "插座" => Some(DeviceType::Plug),
        "sensor" | "传感器" => Some(DeviceType::Sensor),
        "curtain" | "窗帘" => Some(DeviceType::Curtain),
        "ac" | "空调" => Some(DeviceType::Ac),
        "water_heater" | "waterheater" | "热水器" => Some(DeviceType::WaterHeater),
        "camera" | "摄像头" => Some(DeviceType::Camera),
        "nvr" => Some(DeviceType::Nvr),
        _ => None,
    }
}

/// 计算设备最终能力清单：
///
/// - 固件声明了 `capabilities` → 以声明为准（只保留中枢认识的键）；
/// - 固件未声明 → 按品类给默认能力（开关/插座 `power`；灯 `power,brightness,color_temp` 等）；
/// - 只要属性里出现计量相关键，就自动追加只读能力 `metering` / `flow_metering`。
pub fn derive_capabilities(meta: &DeviceMeta, effective_type: DeviceType) -> Vec<String> {
    let mut caps: Vec<String> = Vec::new();
    if !meta.capabilities.is_empty() {
        for c in &meta.capabilities {
            if KNOWN_CAPABILITIES.contains(&c.as_str()) && !caps.contains(c) {
                caps.push(c.clone());
            }
        }
    } else {
        let defaults: &[&str] = match effective_type {
            DeviceType::Light => &[cap::POWER, cap::BRIGHTNESS, cap::COLOR_TEMP],
            DeviceType::Switch | DeviceType::Plug => &[cap::POWER],
            DeviceType::Curtain => &[cap::POWER, cap::POSITION],
            DeviceType::Ac => &[
                cap::POWER,
                cap::MODE,
                cap::TARGET_TEMP,
                cap::FAN_SPEED,
                cap::SWING,
            ],
            DeviceType::WaterHeater => &[cap::POWER, cap::TARGET_TEMP, cap::MODE],
            DeviceType::Sensor | DeviceType::Camera | DeviceType::Nvr => &[],
        };
        for c in defaults {
            caps.push((*c).to_string());
        }
    }
    let props: HashSet<&str> = meta.props.iter().map(|s| s.as_str()).collect();
    if (props.contains("energy_total_kwh") || props.contains(prop::POWER_W))
        && !caps.iter().any(|c| c == CAP_METERING)
    {
        caps.push(CAP_METERING.to_string());
    }
    if (props.contains("volume_total_m3") || props.contains("flow_m3h"))
        && !caps.iter().any(|c| c == CAP_FLOW_METERING)
    {
        caps.push(CAP_FLOW_METERING.to_string());
    }
    caps
}

/// 把 ack 的失败原因映射成 [`DiyError`]。
pub fn ack_error(ack: &AckMsg) -> DiyError {
    let msg = ack
        .message
        .clone()
        .filter(|m| !m.trim().is_empty())
        .unwrap_or_else(|| "设备未说明原因".to_string());
    match ack.code {
        AckCode::Unsupported => DiyError::Unsupported(msg),
        AckCode::Invalid => DiyError::Invalid(format!("设备认为参数无效：{msg}")),
        AckCode::Offline => DiyError::Offline(msg),
        AckCode::Timeout => DiyError::Timeout(msg),
        AckCode::Ok | AckCode::Unknown => DiyError::Protocol(format!("设备执行失败：{msg}")),
    }
}

/// 默认 HTTP 端口。
pub fn default_port() -> u16 {
    80
}

/// 默认协议标识（HTTP 轮询）。
pub fn default_proto() -> String {
    PROTO_HTTP.to_string()
}
