//! 美的 M-Smart 局域网协议（v3，TCP 6444）移植。
//!
//! 出处：`wuwentao/midea_ac_lan` v2026.12.0（`midealan/` 包）：
//! `security.py`、`packet_builder.py`、`message.py`、`device.py`、
//! `devices/ac/message.py`、`devices/e2/message.py`、`devices/e3/message.py`。
//!
//! 模块划分：
//! - [`crypto`]：8370 帧加解密 / 会话密钥派生 / 计数器。
//! - [`packet`]：AA 应用帧、5a5a 数据包、CRC-8、心跳包。
//! - [`ac`] / [`e2`] / [`e3`]：各机型报文与状态映射。

pub mod ac;
pub mod crypto;
pub mod e2;
pub mod e3;
pub mod packet;
pub use packet::msg_type;

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

/// 支持的美的设备类型（按 AA 帧 device_type 字节区分）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MideaKind {
    /// 空调（device_type 0xAC）。
    Ac,
    /// 电热水器（device_type 0xE2）。
    ElectricWaterHeater,
    /// 燃气热水器（device_type 0xE3）。
    GasWaterHeater,
}

impl MideaKind {
    /// 所有支持的机型。
    pub const ALL: [MideaKind; 3] = [
        MideaKind::Ac,
        MideaKind::ElectricWaterHeater,
        MideaKind::GasWaterHeater,
    ];

    /// AA 帧中的 device_type 字节（`const.py: DeviceType`）。
    pub fn device_type(self) -> u8 {
        match self {
            MideaKind::Ac => 0xAC,
            MideaKind::ElectricWaterHeater => 0xE2,
            MideaKind::GasWaterHeater => 0xE3,
        }
    }

    /// 由 device_type 字节反推机型。
    pub fn from_device_type(t: u8) -> Option<Self> {
        match t {
            0xAC => Some(MideaKind::Ac),
            0xE2 => Some(MideaKind::ElectricWaterHeater),
            0xE3 => Some(MideaKind::GasWaterHeater),
            _ => None,
        }
    }

    /// 配置/日志用的短名：`ac` / `e2` / `e3`。
    pub fn as_str(self) -> &'static str {
        match self {
            MideaKind::Ac => "ac",
            MideaKind::ElectricWaterHeater => "e2",
            MideaKind::GasWaterHeater => "e3",
        }
    }

    /// 解析机型：接受 `ac` / `e2` / `e3`（不区分大小写），以及 `electric_water_heater`、
    /// `gas_water_heater`、`water_heater`（默认按电热水器 E2 处理）。
    pub fn parse(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "ac" | "0xac" | "air_conditioner" => Some(MideaKind::Ac),
            "e2" | "0xe2" | "electric_water_heater" | "water_heater" => {
                Some(MideaKind::ElectricWaterHeater)
            }
            "e3" | "0xe3" | "gas_water_heater" => Some(MideaKind::GasWaterHeater),
            _ => None,
        }
    }

    /// dwell-core 设备类型。
    pub fn dwell_device_type(self) -> dwell_core::DeviceType {
        match self {
            MideaKind::Ac => dwell_core::DeviceType::Ac,
            MideaKind::ElectricWaterHeater | MideaKind::GasWaterHeater => {
                dwell_core::DeviceType::WaterHeater
            }
        }
    }

    /// 对外声明的能力键（`dwell_core::cap::*`）。
    pub fn capabilities(self) -> &'static [&'static str] {
        match self {
            MideaKind::Ac => &[
                dwell_core::cap::POWER,
                dwell_core::cap::MODE,
                dwell_core::cap::TARGET_TEMP,
                dwell_core::cap::FAN_SPEED,
                dwell_core::cap::SWING,
            ],
            MideaKind::ElectricWaterHeater | MideaKind::GasWaterHeater => {
                &[dwell_core::cap::POWER, dwell_core::cap::TARGET_TEMP]
            }
        }
    }

    /// 协议 subtype 字符串（仅用于 Device.subtype 展示）。
    pub fn subtype(self) -> &'static str {
        match self {
            MideaKind::Ac => "ac",
            MideaKind::ElectricWaterHeater => "e2",
            MideaKind::GasWaterHeater => "e3",
        }
    }
}

/// 把可选温度写入属性表：`Some(t)` → 数值，`None` → `null`。
pub(crate) fn opt_f64(v: Option<f64>) -> Value {
    match v {
        // 与 f64_value 保持一致：整数值统一输出为整数，避免同一设备内 42 与 42.0 混用。
        Some(t) => f64_value(t),
        None => Value::Null,
    }
}

/// 从 JSON 值取有限数值（只接受 number，不接受字符串/布尔）。
pub(crate) fn value_as_f64(v: &Value) -> Option<f64> {
    let f = v.as_f64()?;
    if f.is_finite() {
        Some(f)
    } else {
        None
    }
}

/// 把数值规范为 JSON number（整数值输出为整数形态，便于展示一致）。
pub(crate) fn f64_value(v: f64) -> Value {
    if (v - v.round()).abs() < 1e-9 {
        serde_json::json!(v.round() as i64)
    } else {
        serde_json::json!(v)
    }
}

/// 比较两个属性表，产出发生变化的键值对（仅用于生成增量 patch）。
pub fn diff_properties(old: &Map<String, Value>, new: &Map<String, Value>) -> Vec<(String, Value)> {
    let mut out = Vec::new();
    for (k, v) in new {
        match old.get(k) {
            Some(prev) if prev == v => {}
            _ => out.push((k.clone(), v.clone())),
        }
    }
    out
}

/// 空调室外温度属性键（dwell-core 没有 `prop::OUTDOOR`，本 crate 约定为 `outdoor`）。
pub const PROP_OUTDOOR: &str = "outdoor";

/// 一条已通过校验、等待设备确认的控制命令。
#[derive(Debug, Clone)]
pub struct PlannedCommand {
    /// 待发送的 AA 帧明文。
    pub frame: Vec<u8>,
    /// 能力键（`dwell_core::cap::*`）。
    pub capability: &'static str,
    /// 期望设备确认后的规范化属性值。
    pub expected: Value,
}

use std::sync::atomic::{AtomicU8, Ordering};

static MESSAGE_SERIAL: AtomicU8 = AtomicU8::new(0);

/// AA 消息序列号（源码 `MessageACBase._message_serial`：1..=253 循环，254 归 1）。
pub(crate) fn next_serial() -> u8 {
    let v = MESSAGE_SERIAL.fetch_add(1, Ordering::Relaxed);
    (v % 253) + 1
}
