//! 美的空调（device_type 0xAC）报文与状态映射。
//!
//! 对照 `midealan/devices/ac/message.py`：
//! - 查询：`StateQuery`（type=query 0x03, body_type=0x41，19 字节 `[0x81,0,0xFF,0..]`）。
//! - 控制：`StateSet`（type=set 0x02, body_type=0x40，22 字节全量状态）。
//! - 响应/上报：C0（query/set 响应，全量）、A0（notify2，电源/模式/温度/风速/扫风等）、
//!   A1（notify1，室内外温度）。

use serde_json::{Map, Value};

use super::packet::{build_aa_frame, crc8, msg_type, AaFrame};
use super::{
    diff_properties, f64_value, next_serial, opt_f64, value_as_f64, PlannedCommand, PROP_OUTDOOR,
};
use crate::protocol::MideaKind;
use dwell_core::{cap, prop, AdapterError};

/// 空调模式：设备整数码（1 auto, 2 cool, 3 dry, 4 heat, 5 fan_only）。
pub const MODE_AUTO: u8 = 1;
/// 制冷。
pub const MODE_COOL: u8 = 2;
/// 除湿。
pub const MODE_DRY: u8 = 3;
/// 制热。
pub const MODE_HEAT: u8 = 4;
/// 送风。
pub const MODE_FAN: u8 = 5;

/// 风速：自动（HA `auto`）。
pub const FAN_AUTO: u8 = 102;
/// 风速：静音（HA `silent`）。
pub const FAN_SILENT: u8 = 20;
/// 风速：低。
pub const FAN_LOW: u8 = 40;
/// 风速：中。
pub const FAN_MEDIUM: u8 = 60;
/// 风速：高。
pub const FAN_HIGH: u8 = 80;
/// 风速：强劲（HA `full`）。
pub const FAN_FULL: u8 = 100;

/// 目标温度下限（℃）。
pub const TEMPERATURE_MIN: f64 = 16.0;
/// 目标温度上限（℃）。
pub const TEMPERATURE_MAX: f64 = 30.0;

/// 扫风枚举字符串（HA `swing_modes`）。
pub const SWING_MODES: [&str; 4] = ["off", "vertical", "horizontal", "both"];

/// 把设备模式码映射为字符串（与前端 `QJ.AC_MODES` 一致：auto/cool/dry/fan/heat）。
pub fn mode_to_str(mode: u8) -> &'static str {
    match mode {
        MODE_COOL => "cool",
        MODE_DRY => "dry",
        MODE_HEAT => "heat",
        MODE_FAN => "fan",
        _ => "auto",
    }
}

/// 解析模式字符串（大小写不敏感）。
pub fn mode_from_str(s: &str) -> Option<u8> {
    match s.trim().to_ascii_lowercase().as_str() {
        "auto" => Some(MODE_AUTO),
        "cool" => Some(MODE_COOL),
        "dry" => Some(MODE_DRY),
        "heat" => Some(MODE_HEAT),
        "fan" | "fan_only" => Some(MODE_FAN),
        _ => None,
    }
}

/// 把设备风速码映射为字符串（HA `fan_modes`：auto/silent/low/medium/high/full）。
pub fn fan_to_str(fan: u8) -> &'static str {
    let f = fan & 0x7F;
    if f > 100 {
        "auto"
    } else if f > 80 {
        "full"
    } else if f > 60 {
        "high"
    } else if f > 40 {
        "medium"
    } else if f > 20 {
        "low"
    } else {
        "silent"
    }
}

/// 解析风速字符串。
pub fn fan_from_str(s: &str) -> Option<u8> {
    match s.trim().to_ascii_lowercase().as_str() {
        "auto" => Some(FAN_AUTO),
        "silent" => Some(FAN_SILENT),
        "low" => Some(FAN_LOW),
        "medium" => Some(FAN_MEDIUM),
        "high" => Some(FAN_HIGH),
        "full" => Some(FAN_FULL),
        _ => None,
    }
}

/// 扫风组合 → 字符串。
pub fn swing_to_str(vertical: bool, horizontal: bool) -> &'static str {
    match (vertical, horizontal) {
        (true, true) => "both",
        (true, false) => "vertical",
        (false, true) => "horizontal",
        (false, false) => "off",
    }
}

/// 字符串 → 扫风组合。
pub fn swing_from_str(s: &str) -> Option<(bool, bool)> {
    match s.trim().to_ascii_lowercase().as_str() {
        "off" => Some((false, false)),
        "vertical" => Some((true, false)),
        "horizontal" => Some((false, true)),
        "both" => Some((true, true)),
        _ => None,
    }
}

/// 空调状态缓存（对应源码 `DeviceAttributes` 的子集）。
#[derive(Debug, Clone, PartialEq)]
pub struct AcState {
    /// 开关。
    pub power: bool,
    /// 模式码（1..=5）。
    pub mode: u8,
    /// 目标温度（℃）。
    pub target_temperature: f64,
    /// 风速码（20/40/60/80/100/102）。
    pub fan_speed: u8,
    /// 上下扫风。
    pub swing_vertical: bool,
    /// 左右扫风。
    pub swing_horizontal: bool,
    /// 室内温度（只读，A1/C0 上报）。
    pub indoor_temperature: Option<f64>,
    /// 室外温度（只读，A1/C0 上报）。
    pub outdoor_temperature: Option<f64>,
    /// 提示音（StateSet 字节 1 bit 0x40）。
    pub prompt_tone: bool,
    /// 强劲。
    pub boost_mode: bool,
    /// 节能（8℃ 保温）。
    pub power_saving: bool,
    /// 智慧眼（A0 上报）。
    pub smart_eye: bool,
    /// 干燥（C0/A0 上报；StateSet 中 dry 是字节 8 的 0x04）。
    pub dry: bool,
    /// 电辅热（PTC）。
    pub aux_heating: bool,
    /// 独立电辅热。
    pub independent_ptc: bool,
    /// 随身感（follow me）。
    pub follow_me: bool,
    /// ECO。
    pub eco_mode: bool,
    /// 华氏度。
    pub temp_fahrenheit: bool,
    /// 睡眠。
    pub sleep_mode: bool,
    /// 自然风。
    pub natural_wind: bool,
    /// 防冻保护。
    pub frost_protect: bool,
    /// 舒适模式。
    pub comfort_mode: bool,
    /// 负离子。
    pub anion: bool,
}

impl Default for AcState {
    fn default() -> Self {
        Self {
            power: false,
            mode: MODE_AUTO,
            target_temperature: 20.0,
            fan_speed: FAN_AUTO,
            swing_vertical: false,
            swing_horizontal: false,
            indoor_temperature: None,
            outdoor_temperature: None,
            prompt_tone: true,
            boost_mode: false,
            power_saving: false,
            smart_eye: false,
            dry: false,
            aux_heating: false,
            independent_ptc: false,
            follow_me: false,
            eco_mode: false,
            temp_fahrenheit: false,
            sleep_mode: false,
            natural_wind: false,
            frost_protect: false,
            comfort_mode: false,
            anion: false,
        }
    }
}

/// 解析 C0/A1 温度对（源码 `XMessageBody.parse_temperature`）。
pub fn parse_temperature(integer: u8, decimal: u8) -> Option<f64> {
    if integer == 0xFF {
        return None;
    }
    let temp_integer = (f64::from(integer) - 50.0) / 2.0;
    if decimal == 0 {
        return Some(temp_integer);
    }
    if temp_integer < 0.0 {
        Some(temp_integer.trunc() - f64::from(decimal) * 0.1)
    } else {
        Some(temp_integer.trunc() + f64::from(decimal) * 0.1)
    }
}

/// 温度编码为 (integer, decimal)（源码 `parse_temperature` 的逆）。
pub fn encode_temperature(temp: Option<f64>) -> (u8, u8) {
    match temp {
        None => (0xFF, 0),
        Some(t) => {
            let floor = t.floor();
            let integer = 50.0 + 2.0 * floor;
            let decimal = ((t - floor) * 10.0).round();
            (
                integer.clamp(0.0, 254.0) as u8,
                decimal.clamp(0.0, 9.0) as u8,
            )
        }
    }
}

fn round_half(t: f64) -> f64 {
    (t * 2.0).round() / 2.0
}

impl AcState {
    /// 对外属性表（`dwell_core::prop::*`）。
    pub fn properties(&self) -> Map<String, Value> {
        let mut m = Map::new();
        m.insert(prop::ON.to_string(), Value::Bool(self.power));
        m.insert(
            prop::MODE.to_string(),
            Value::String(mode_to_str(self.mode).to_string()),
        );
        m.insert(prop::TARGET.to_string(), f64_value(self.target_temperature));
        m.insert(
            prop::FAN.to_string(),
            Value::String(fan_to_str(self.fan_speed).to_string()),
        );
        m.insert(
            prop::SWING.to_string(),
            Value::String(swing_to_str(self.swing_vertical, self.swing_horizontal).to_string()),
        );
        m.insert(prop::INDOOR.to_string(), opt_f64(self.indoor_temperature));
        m.insert(PROP_OUTDOOR.to_string(), opt_f64(self.outdoor_temperature));
        m
    }

    /// 解析一条 AA 帧并更新状态；返回是否为可识别的状态报文。
    pub fn apply_frame(&mut self, frame: &AaFrame) -> bool {
        let body = &frame.body;
        if body.len() < 18 {
            return false;
        }
        let bt = body[0];
        match (frame.message_type, bt) {
            (msg_type::NOTIFY2, 0xA0) => {
                self.apply_a0(body);
                true
            }
            (msg_type::NOTIFY1, 0xA1) => {
                self.apply_a1(body);
                true
            }
            (msg_type::QUERY | msg_type::SET, 0xC0) => {
                self.apply_c0(body);
                true
            }
            _ => false,
        }
    }

    fn apply_c0(&mut self, body: &[u8]) {
        if body.len() < 18 {
            return;
        }
        self.power = (body[1] & 0x01) > 0;
        self.mode = (body[2] & 0xE0) >> 5;
        let mut target =
            f64::from(body[2] & 0x0F) + 16.0 + if body[2] & 0x10 > 0 { 0.5 } else { 0.0 };
        let low = body[13] & 0x1F;
        if low == 4 && (17.0..=17.5).contains(&target) {
            target = f64::from(low) + 12.0 + (target - 17.0);
        }
        self.target_temperature = target;
        self.fan_speed = body[3] & 0x7F;
        self.swing_vertical = (body[7] & 0x0C) > 0;
        self.swing_horizontal = (body[7] & 0x03) > 0;
        self.boost_mode = (body[8] & 0x20) > 0 || (body[10] & 0x02) > 0;
        self.power_saving = (body[8] & 0x08) > 0;
        self.independent_ptc = (body[8] & 0x40) > 0;
        self.follow_me = (body[8] & 0x80) > 0;
        self.natural_wind = (body[9] & 0x02) > 0;
        self.dry = (body[9] & 0x04) > 0;
        self.eco_mode = (body[9] & 0x10) > 0;
        self.aux_heating = (body[9] & 0x08) > 0;
        self.anion = (body[9] & 0x20) > 0;
        self.temp_fahrenheit = (body[10] & 0x04) > 0;
        self.sleep_mode = (body[10] & 0x01) > 0;
        let decimal = if body.len() > 20 { body[15] } else { 0 };
        self.indoor_temperature = parse_temperature(body[11], decimal & 0x0F);
        self.outdoor_temperature = parse_temperature(body[12], decimal >> 4);
        if body.len() >= 24 {
            self.frost_protect = (body[21] & 0x80) > 0;
        }
        if body.len() >= 25 {
            self.comfort_mode = (body[22] & 0x01) > 0;
        }
    }

    fn apply_a0(&mut self, body: &[u8]) {
        if body.len() < 18 {
            return;
        }
        self.power = (body[1] & 0x01) > 0;
        let field = f64::from((body[1] & 0x3E) >> 1);
        self.target_temperature = field - 4.0 + 16.0 + if body[1] & 0x40 > 0 { 0.5 } else { 0.0 };
        self.mode = (body[2] & 0xE0) >> 5;
        self.fan_speed = body[3] & 0x7F;
        self.swing_vertical = (body[7] & 0x0C) > 0;
        self.swing_horizontal = (body[7] & 0x03) > 0;
        self.boost_mode = (body[8] & 0x20) > 0 || (body[10] & 0x02) > 0;
        self.power_saving = (body[8] & 0x08) > 0;
        self.smart_eye = (body[9] & 0x01) > 0;
        self.dry = (body[9] & 0x04) > 0;
        self.aux_heating = (body[9] & 0x08) > 0;
        self.eco_mode = (body[9] & 0x10) > 0;
        self.anion = (body[9] & 0x20) > 0;
        self.sleep_mode = (body[10] & 0x01) > 0;
        self.natural_wind = (body[10] & 0x40) > 0;
        self.independent_ptc = (body[11] & 0x08) > 0;
        self.comfort_mode = (body[14] & 0x01) > 0;
        if body.len() >= 24 {
            self.frost_protect = (body[21] & 0x80) > 0;
        }
    }

    fn apply_a1(&mut self, body: &[u8]) {
        if body.len() < 18 {
            return;
        }
        let decimal = if body.len() > 20 { body[18] } else { 0 };
        self.indoor_temperature = parse_temperature(body[13], decimal & 0x0F);
        self.outdoor_temperature = parse_temperature(body[14], decimal >> 4);
    }

    /// 构造全量控制帧 `StateSet`（type=set, body_type=0x40）。
    pub fn build_state_set_frame(&self) -> Vec<u8> {
        let t = round_half(self.target_temperature);
        let twice = (t * 2.0).round() as i64;
        let half = twice % 2 != 0;
        let ti = t.trunc() as i64;

        let mut b = [0u8; 22];
        b[0] = (if self.power { 0x01 } else { 0 }) | (if self.prompt_tone { 0x40 } else { 0 });
        b[1] = ((self.mode & 0x07) << 5) | ((ti & 0x0F) as u8) | if half { 0x10 } else { 0 };
        b[2] = self.fan_speed & 0x7F; // 定时器恒为 None：flag/slot/minutes 均为 0
        b[3] = 0;
        b[4] = 0;
        b[5] = 0;
        b[6] = 0x30
            | (if self.swing_vertical { 0x0C } else { 0 })
            | (if self.swing_horizontal { 0x03 } else { 0 });
        b[7] = (if self.boost_mode { 0x20 } else { 0 })
            | (if self.power_saving { 0x08 } else { 0 })
            | (if self.follow_me { 0x80 } else { 0 });
        b[8] = (if self.smart_eye { 0x01 } else { 0 })
            | (if self.dry { 0x04 } else { 0 })
            | (if self.aux_heating { 0x08 } else { 0 })
            | (if self.eco_mode { 0x10 } else { 0 })
            | (if self.anion { 0x20 } else { 0 });
        b[9] = (if self.temp_fahrenheit { 0x04 } else { 0 })
            | (if self.sleep_mode { 0x01 } else { 0 })
            | (if self.boost_mode { 0x02 } else { 0 });
        b[15] = if self.natural_wind { 0x40 } else { 0 };
        b[16] = if t < 17.0 {
            (((ti - 12) & 0x1F) as u8) & 0x1F
        } else {
            0
        };
        b[19] = if self.frost_protect { 0x80 } else { 0 };
        b[20] = (if self.comfort_mode { 0x01 } else { 0 })
            | (if self.independent_ptc { 0x08 } else { 0 });

        let mut body = Vec::with_capacity(25);
        body.push(0x40);
        body.extend_from_slice(&b);
        let serial = next_serial();
        body.push(serial);
        let crc = crc8(&body);
        body.push(crc);
        build_aa_frame(MideaKind::Ac.device_type(), 3, msg_type::SET, &body)
    }

    /// 构造状态查询帧 `StateQuery`（type=query, body_type=0x41）。
    pub fn build_state_query_frame(protocol_version: u8) -> Vec<u8> {
        let mut body = Vec::with_capacity(22);
        body.push(0x41);
        body.push(0x81);
        body.push(0x00);
        body.push(0xFF);
        body.extend_from_slice(&[0u8; 16]);
        body.push(next_serial());
        let crc = crc8(&body);
        body.push(crc);
        build_aa_frame(
            MideaKind::Ac.device_type(),
            protocol_version,
            msg_type::QUERY,
            &body,
        )
    }

    /// 构造能力查询帧 `CapabilitiesQuery`（type=query, body_type=0xB5）。
    /// 适配器不依赖能力查询（能力按机型固定声明），保留供排障使用。
    pub fn build_capabilities_query_frame(protocol_version: u8) -> Vec<u8> {
        let body = vec![0xB5, 0x01, 0x00, next_serial()];
        let mut body = body;
        let crc = crc8(&body);
        body.push(crc);
        build_aa_frame(
            MideaKind::Ac.device_type(),
            protocol_version,
            msg_type::QUERY,
            &body,
        )
    }

    /// 校验并规划一条控制命令（返回 `Ok(None)` 表示不支持的能力）。
    pub fn plan_command(
        &self,
        capability: &str,
        value: &Value,
    ) -> Result<Option<PlannedCommand>, AdapterError> {
        match capability {
            cap::POWER => {
                let on = value.as_bool().ok_or_else(|| {
                    AdapterError::Invalid(format!("power 需要布尔值，收到 {value}"))
                })?;
                let mut next = self.clone();
                next.power = on;
                Ok(Some(PlannedCommand {
                    frame: next.build_state_set_frame(),
                    capability: cap::POWER,
                    expected: Value::Bool(on),
                }))
            }
            cap::MODE => {
                let s = value.as_str().ok_or_else(|| {
                    AdapterError::Invalid(format!("mode 需要字符串，收到 {value}"))
                })?;
                let mode = mode_from_str(s).ok_or_else(|| {
                    AdapterError::Invalid(format!(
                        "不支持的空调模式 {s:?}（可选 auto/cool/dry/heat/fan）"
                    ))
                })?;
                let mut next = self.clone();
                next.power = true;
                next.dry = false;
                next.mode = mode;
                if self.mode == MODE_DRY {
                    // 源码 set_attribute("mode")：从除湿切出时风速复位为自动
                    next.fan_speed = FAN_AUTO;
                }
                Ok(Some(PlannedCommand {
                    frame: next.build_state_set_frame(),
                    capability: cap::MODE,
                    expected: Value::String(mode_to_str(mode).to_string()),
                }))
            }
            cap::TARGET_TEMP => {
                let t = value_as_f64(value).ok_or_else(|| {
                    AdapterError::Invalid(format!("target_temp 需要数值，收到 {value}"))
                })?;
                if !(TEMPERATURE_MIN..=TEMPERATURE_MAX).contains(&t) {
                    return Err(AdapterError::Invalid(format!(
                        "目标温度 {t} 超出设备允许范围 {TEMPERATURE_MIN}..={TEMPERATURE_MAX} ℃"
                    )));
                }
                if ((t * 2.0) - (t * 2.0).round()).abs() > 1e-9 {
                    return Err(AdapterError::Invalid(format!(
                        "目标温度 {t} 不是 0.5 ℃ 的整数倍"
                    )));
                }
                let t = round_half(t);
                let mut next = self.clone();
                next.target_temperature = t;
                Ok(Some(PlannedCommand {
                    frame: next.build_state_set_frame(),
                    capability: cap::TARGET_TEMP,
                    expected: f64_value(t),
                }))
            }
            cap::FAN_SPEED => {
                let s = value.as_str().ok_or_else(|| {
                    AdapterError::Invalid(format!("fan_speed 需要字符串，收到 {value}"))
                })?;
                let fan = fan_from_str(s).ok_or_else(|| {
                    AdapterError::Invalid(format!(
                        "不支持的风速 {s:?}（可选 auto/silent/low/medium/high/full）"
                    ))
                })?;
                let mut next = self.clone();
                next.fan_speed = fan;
                Ok(Some(PlannedCommand {
                    frame: next.build_state_set_frame(),
                    capability: cap::FAN_SPEED,
                    expected: Value::String(fan_to_str(fan).to_string()),
                }))
            }
            cap::SWING => {
                let s = value.as_str().ok_or_else(|| {
                    AdapterError::Invalid(format!("swing 需要字符串，收到 {value}"))
                })?;
                let (v, h) = swing_from_str(s).ok_or_else(|| {
                    AdapterError::Invalid(format!(
                        "不支持的扫风模式 {s:?}（可选 off/vertical/horizontal/both）"
                    ))
                })?;
                let mut next = self.clone();
                next.swing_vertical = v;
                next.swing_horizontal = h;
                Ok(Some(PlannedCommand {
                    frame: next.build_state_set_frame(),
                    capability: cap::SWING,
                    expected: Value::String(swing_to_str(v, h).to_string()),
                }))
            }
            _ => Ok(None),
        }
    }

    /// 设备状态是否已确认该命令生效。
    pub fn confirms(&self, capability: &str, expected: &Value) -> bool {
        match capability {
            cap::POWER => expected.as_bool() == Some(self.power),
            cap::MODE => {
                self.power
                    && expected
                        .as_str()
                        .map(|s| s == mode_to_str(self.mode))
                        .unwrap_or(false)
            }
            cap::TARGET_TEMP => expected
                .as_f64()
                .map(|t| (t - self.target_temperature).abs() < 0.01)
                .unwrap_or(false),
            cap::FAN_SPEED => expected
                .as_str()
                .map(|s| s == fan_to_str(self.fan_speed))
                .unwrap_or(false),
            cap::SWING => expected
                .as_str()
                .map(|s| s == swing_to_str(self.swing_vertical, self.swing_horizontal))
                .unwrap_or(false),
            _ => false,
        }
    }

    // ------------------------------------------------------------------
    // 设备侧编码（mock 使用）：把状态编码为 C0 / A0 / A1 响应体
    // ------------------------------------------------------------------

    /// 编码 C0 全量状态体（含 bt、serial、crc，共 25 字节）。
    pub fn encode_c0_body(&self, serial: u8) -> Vec<u8> {
        let t = round_half(self.target_temperature);
        let twice = (t * 2.0).round() as i64;
        let half = twice % 2 != 0;
        let ti = t.trunc() as i64;
        let (in_int, in_dec) = encode_temperature(self.indoor_temperature);
        let (out_int, out_dec) = encode_temperature(self.outdoor_temperature);

        let mut b = vec![0u8; 25];
        b[0] = 0xC0;
        b[1] = if self.power { 0x01 } else { 0 };
        b[2] = ((self.mode & 0x07) << 5) | (((ti - 16) & 0x0F) as u8) | if half { 0x10 } else { 0 };
        b[3] = self.fan_speed & 0x7F;
        b[7] = 0x30
            | (if self.swing_vertical { 0x0C } else { 0 })
            | (if self.swing_horizontal { 0x03 } else { 0 });
        b[8] = (if self.boost_mode { 0x20 } else { 0 })
            | (if self.power_saving { 0x08 } else { 0 })
            | (if self.independent_ptc { 0x40 } else { 0 })
            | (if self.follow_me { 0x80 } else { 0 });
        b[9] = (if self.natural_wind { 0x02 } else { 0 })
            | (if self.dry { 0x04 } else { 0 })
            | (if self.aux_heating { 0x08 } else { 0 })
            | (if self.eco_mode { 0x10 } else { 0 })
            | (if self.anion { 0x20 } else { 0 });
        b[10] = (if self.sleep_mode { 0x01 } else { 0 })
            | (if self.boost_mode { 0x02 } else { 0 })
            | (if self.temp_fahrenheit { 0x04 } else { 0 });
        b[11] = in_int;
        b[12] = out_int;
        b[13] = 0;
        b[14] = 0;
        b[15] = (out_dec << 4) | (in_dec & 0x0F);
        b[21] = if self.frost_protect { 0x80 } else { 0 };
        b[22] = if self.comfort_mode { 0x01 } else { 0 };
        b[23] = serial;
        b[24] = crc8(&b[..24]);
        b
    }

    /// 编码 A0 上报体（notify2，含 bt，共 25 字节）。
    pub fn encode_a0_body(&self) -> Vec<u8> {
        let t = round_half(self.target_temperature);
        let twice = (t * 2.0).round() as i64;
        let half = twice % 2 != 0;
        let ti = t.trunc() as i64;
        let field = ((ti - 12) & 0x1F) as u8;
        let mut b = vec![0u8; 25];
        b[0] = 0xA0;
        b[1] = (if self.power { 0x01 } else { 0 }) | (field << 1) | if half { 0x40 } else { 0 };
        b[2] = (self.mode & 0x07) << 5;
        b[3] = self.fan_speed & 0x7F;
        b[7] = 0x30
            | (if self.swing_vertical { 0x0C } else { 0 })
            | (if self.swing_horizontal { 0x03 } else { 0 });
        b[8] = (if self.boost_mode { 0x20 } else { 0 })
            | (if self.power_saving { 0x08 } else { 0 })
            | (if self.independent_ptc { 0x08 } else { 0 });
        b[9] = (if self.smart_eye { 0x01 } else { 0 })
            | (if self.dry { 0x04 } else { 0 })
            | (if self.aux_heating { 0x08 } else { 0 })
            | (if self.eco_mode { 0x10 } else { 0 })
            | (if self.anion { 0x20 } else { 0 });
        b[10] = (if self.sleep_mode { 0x01 } else { 0 })
            | (if self.boost_mode { 0x02 } else { 0 })
            | (if self.natural_wind { 0x40 } else { 0 });
        b[11] = if self.independent_ptc { 0x08 } else { 0 };
        b[14] = if self.comfort_mode { 0x01 } else { 0 };
        b[21] = if self.frost_protect { 0x80 } else { 0 };
        b
    }

    /// 编码 A1 上报体（notify1，含 bt，共 21 字节；室内外温度）。
    pub fn encode_a1_body(&self) -> Vec<u8> {
        let (in_int, in_dec) = encode_temperature(self.indoor_temperature);
        let (out_int, out_dec) = encode_temperature(self.outdoor_temperature);
        let mut b = vec![0u8; 21];
        b[0] = 0xA1;
        b[13] = in_int;
        b[14] = out_int;
        b[18] = (out_dec << 4) | (in_dec & 0x0F);
        b
    }

    /// 解析设备收到的一条 StateSet 控制帧并更新状态（mock 使用）。
    pub fn apply_state_set_body(&mut self, body: &[u8]) -> Result<(), String> {
        if body.len() < 22 {
            return Err(format!("StateSet body 过短: {} 字节", body.len()));
        }
        if body[0] != 0x40 {
            return Err(format!("StateSet body_type 非 0x40: 0x{:02x}", body[0]));
        }
        self.power = (body[1] & 0x01) > 0;
        self.prompt_tone = (body[1] & 0x40) > 0;
        self.mode = (body[2] & 0xE0) >> 5;
        let mut target =
            f64::from(body[2] & 0x0F) + 16.0 + if body[2] & 0x10 > 0 { 0.5 } else { 0.0 };
        let low = body[17] & 0x1F;
        if low == 4 && (17.0..=17.5).contains(&target) {
            target = f64::from(low) + 12.0 + (target - 17.0);
        }
        self.target_temperature = target;
        self.fan_speed = body[3] & 0x7F;
        self.swing_vertical = (body[7] & 0x0C) > 0;
        self.swing_horizontal = (body[7] & 0x03) > 0;
        self.boost_mode = (body[8] & 0x20) > 0 || (body[10] & 0x02) > 0;
        self.power_saving = (body[8] & 0x08) > 0;
        self.follow_me = (body[8] & 0x80) > 0;
        self.smart_eye = (body[9] & 0x01) > 0;
        self.dry = (body[9] & 0x04) > 0;
        self.aux_heating = (body[9] & 0x08) > 0;
        self.eco_mode = (body[9] & 0x10) > 0;
        self.anion = (body[9] & 0x20) > 0;
        self.temp_fahrenheit = (body[10] & 0x04) > 0;
        self.sleep_mode = (body[10] & 0x01) > 0;
        self.natural_wind = (body[16] & 0x40) > 0;
        self.frost_protect = (body[20] & 0x80) > 0;
        self.comfort_mode = (body[21] & 0x01) > 0;
        self.independent_ptc = (body[21] & 0x08) > 0;
        Ok(())
    }

    /// 与另一状态比较属性表差异。
    pub fn property_diff(&self, old: &Map<String, Value>) -> Vec<(String, Value)> {
        diff_properties(old, &self.properties())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn frame_of(kind_type: u8, mt: u8, body: Vec<u8>) -> AaFrame {
        AaFrame {
            device_type: kind_type,
            protocol_version: 3,
            message_type: mt,
            body,
            checksum_ok: true,
        }
    }

    #[test]
    fn state_set_body_bytes_match_source_layout() {
        let st = AcState {
            power: true,
            mode: MODE_COOL,
            target_temperature: 24.5,
            fan_speed: FAN_HIGH,
            swing_vertical: true,
            prompt_tone: true,
            ..Default::default()
        };
        let frame = st.build_state_set_frame();
        let parsed = super::super::packet::parse_aa_frame(&frame).unwrap();
        assert!(parsed.checksum_ok);
        assert_eq!(parsed.message_type, msg_type::SET);
        assert_eq!(parsed.body[0], 0x40);
        // body: [0]=0x40, [1]=power|prompt, [2]=mode|temp, [3]=fan, [8]=swing
        assert_eq!(parsed.body[1], 0x41);
        assert_eq!(parsed.body[2], (2 << 5) | 8 | 0x10); // mode cool, 24.5
        assert_eq!(parsed.body[3], 80);
        assert_eq!(parsed.body[7], 0x30 | 0x0C);
        assert_eq!(parsed.body[22], 0);
        assert_eq!(parsed.body[23], parsed.body[23]); // serial
        let crc = crc8(&parsed.body[..parsed.body.len() - 1]);
        assert_eq!(parsed.body[parsed.body.len() - 1], crc);
        // mock 侧解析回去
        let mut dev = AcState::default();
        dev.apply_state_set_body(&parsed.body).unwrap();
        assert_eq!(dev, st);
        // 序列号位于 _body 之后、crc8 之前（body[23] 为 serial，body[24] 为 crc8）
        assert!((1..=253).contains(&parsed.body[23]));
        assert_eq!(parsed.body.len(), 1 + 22 + 1 + 1);
    }

    #[test]
    fn low_temperature_extension() {
        for &t in &[16.0, 16.5, 17.0, 17.5, 24.0, 29.5, 30.0] {
            let st = AcState {
                target_temperature: t,
                power: true,
                mode: MODE_HEAT,
                ..Default::default()
            };
            let frame = st.build_state_set_frame();
            let parsed = super::super::packet::parse_aa_frame(&frame).unwrap();
            let mut dev = AcState::default();
            dev.apply_state_set_body(&parsed.body).unwrap();
            assert!(
                (dev.target_temperature - t).abs() < 1e-9,
                "t={t} got {}",
                dev.target_temperature
            );
            let c0 = st.encode_c0_body(1);
            let mut back = AcState::default();
            assert!(back.apply_frame(&frame_of(0xAC, msg_type::QUERY, c0)));
            assert!(
                (back.target_temperature - t).abs() < 1e-9,
                "C0 t={t} got {}",
                back.target_temperature
            );
        }
    }

    #[test]
    fn c0_decode_full_state() {
        let st = AcState {
            power: true,
            mode: MODE_HEAT,
            target_temperature: 22.5,
            fan_speed: FAN_MEDIUM,
            swing_horizontal: true,
            indoor_temperature: Some(25.5),
            outdoor_temperature: Some(31.0),
            eco_mode: true,
            frost_protect: true,
            ..Default::default()
        };
        let body = st.encode_c0_body(7);
        let mut back = AcState::default();
        assert!(back.apply_frame(&frame_of(0xAC, msg_type::QUERY, body.clone())));
        assert!(back.power);
        assert_eq!(back.mode, MODE_HEAT);
        assert_eq!(back.target_temperature, 22.5);
        assert_eq!(back.fan_speed, FAN_MEDIUM);
        assert!(back.swing_horizontal && !back.swing_vertical);
        assert_eq!(back.indoor_temperature, Some(25.5));
        assert_eq!(back.outdoor_temperature, Some(31.0));
        assert!(back.eco_mode && back.frost_protect);
        // set 响应也走 C0
        let mut back2 = AcState::default();
        assert!(back2.apply_frame(&frame_of(0xAC, msg_type::SET, body)));
        assert_eq!(back2.mode, MODE_HEAT);
        // 过短 body 忽略
        let mut b3 = AcState::default();
        assert!(!b3.apply_frame(&frame_of(0xAC, msg_type::QUERY, vec![0xC0, 1, 2])));
    }

    #[test]
    fn a0_a1_unsolicited_updates_properties() {
        let st = AcState {
            power: true,
            mode: MODE_DRY,
            target_temperature: 26.0,
            fan_speed: FAN_LOW,
            indoor_temperature: Some(28.5),
            outdoor_temperature: Some(33.5),
            ..Default::default()
        };
        let mut target = AcState::default();
        assert!(target.apply_frame(&frame_of(0xAC, msg_type::NOTIFY2, st.encode_a0_body())));
        assert!(target.power);
        assert_eq!(target.mode, MODE_DRY);
        assert_eq!(target.target_temperature, 26.0);
        assert_eq!(target.fan_speed, FAN_LOW);
        assert_eq!(target.properties()["on"], json!(true));
        assert_eq!(target.properties()["mode"], json!("dry"));
        assert!(target.apply_frame(&frame_of(0xAC, msg_type::NOTIFY1, st.encode_a1_body())));
        assert_eq!(target.indoor_temperature, Some(28.5));
        assert_eq!(target.outdoor_temperature, Some(33.5));
        assert_eq!(target.properties()["indoor"], json!(28.5));
        // 温度 None → 0xFF → None
        let mut empty = AcState::default();
        assert!(empty.apply_frame(&frame_of(0xAC, msg_type::NOTIFY1, empty.encode_a1_body())));
        assert_eq!(empty.indoor_temperature, None);
    }

    #[test]
    fn command_validation_and_confirmation() {
        let st = AcState {
            power: true,
            mode: MODE_DRY,
            fan_speed: FAN_HIGH,
            ..Default::default()
        };
        // power
        let p = st.plan_command(cap::POWER, &json!(false)).unwrap().unwrap();
        let f = super::super::packet::parse_aa_frame(&p.frame).unwrap();
        let mut dev = st.clone();
        dev.apply_state_set_body(&f.body).unwrap();
        assert!(!dev.power);
        assert!(dev.confirms(cap::POWER, &json!(false)));
        // mode：dry → cool 时风速复位 auto，且 power=true
        let off = AcState::default();
        let p = off
            .plan_command(cap::MODE, &json!("cool"))
            .unwrap()
            .unwrap();
        let f = super::super::packet::parse_aa_frame(&p.frame).unwrap();
        let mut dev = off.clone();
        dev.apply_state_set_body(&f.body).unwrap();
        assert!(dev.power);
        assert_eq!(dev.mode, MODE_COOL);
        assert!(dev.confirms(cap::MODE, &json!("cool")));
        let p = st.plan_command(cap::MODE, &json!("cool")).unwrap().unwrap();
        let f = super::super::packet::parse_aa_frame(&p.frame).unwrap();
        let mut dev = st.clone();
        dev.apply_state_set_body(&f.body).unwrap();
        assert_eq!(dev.fan_speed, FAN_AUTO);
        // target_temp
        let p = st
            .plan_command(cap::TARGET_TEMP, &json!(26.5))
            .unwrap()
            .unwrap();
        let f = super::super::packet::parse_aa_frame(&p.frame).unwrap();
        let mut dev = st.clone();
        dev.apply_state_set_body(&f.body).unwrap();
        assert_eq!(dev.target_temperature, 26.5);
        assert!(dev.confirms(cap::TARGET_TEMP, &json!(26.5)));
        // fan / swing
        let p = st
            .plan_command(cap::FAN_SPEED, &json!("high"))
            .unwrap()
            .unwrap();
        assert!(p.frame.len() > 10);
        let p = st
            .plan_command(cap::SWING, &json!("both"))
            .unwrap()
            .unwrap();
        let f = super::super::packet::parse_aa_frame(&p.frame).unwrap();
        let mut dev = st.clone();
        dev.apply_state_set_body(&f.body).unwrap();
        assert!(dev.swing_vertical && dev.swing_horizontal);
        assert_eq!(dev.properties()["swing"], json!("both"));
        // 非法值
        assert!(matches!(
            st.plan_command(cap::POWER, &json!("on")),
            Err(AdapterError::Invalid(_))
        ));
        assert!(matches!(
            st.plan_command(cap::MODE, &json!("turbo")),
            Err(AdapterError::Invalid(_))
        ));
        assert!(matches!(
            st.plan_command(cap::TARGET_TEMP, &json!(15.0)),
            Err(AdapterError::Invalid(_))
        ));
        assert!(matches!(
            st.plan_command(cap::TARGET_TEMP, &json!(31.0)),
            Err(AdapterError::Invalid(_))
        ));
        assert!(matches!(
            st.plan_command(cap::TARGET_TEMP, &json!(26.3)),
            Err(AdapterError::Invalid(_))
        ));
        assert!(matches!(
            st.plan_command(cap::TARGET_TEMP, &json!("26")),
            Err(AdapterError::Invalid(_))
        ));
        assert!(matches!(
            st.plan_command(cap::FAN_SPEED, &json!("turbo")),
            Err(AdapterError::Invalid(_))
        ));
        assert!(matches!(
            st.plan_command(cap::SWING, &json!(true)),
            Err(AdapterError::Invalid(_))
        ));
        assert!(st.plan_command("nonexistent", &json!(1)).unwrap().is_none());
        assert_eq!(super::super::crypto::LOCAL_AES_KEY.len(), 16);
    }

    #[test]
    fn fan_and_mode_mappings() {
        assert_eq!(mode_to_str(1), "auto");
        assert_eq!(mode_to_str(2), "cool");
        assert_eq!(mode_to_str(3), "dry");
        assert_eq!(mode_to_str(4), "heat");
        assert_eq!(mode_to_str(5), "fan");
        assert_eq!(mode_from_str("FAN"), Some(5));
        assert_eq!(fan_to_str(102), "auto");
        assert_eq!(fan_to_str(100), "full");
        assert_eq!(fan_to_str(80), "high");
        assert_eq!(fan_to_str(60), "medium");
        assert_eq!(fan_to_str(40), "low");
        assert_eq!(fan_to_str(20), "silent");
        assert_eq!(fan_from_str("auto"), Some(102));
        assert_eq!(swing_to_str(true, false), "vertical");
        assert_eq!(swing_from_str("both"), Some((true, true)));
        assert_eq!(parse_temperature(0xFF, 0), None);
        assert_eq!(parse_temperature(100, 5), Some(25.5));
        assert_eq!(parse_temperature(40, 3), Some(-5.3));
    }
}
