//! 美的燃气热水器（device_type 0xE3）报文与状态映射。
//!
//! 对照 `midealan/devices/e3/message.py`：
//! - 查询：`MessageQuery`（type=query 0x03, body_type=0x01, body `[0x01, 0x00]`）。
//! - 电源：`MessagePower`（type=set 0x02, body_type=0x01 开 / 0x02 关, body `[bt, 0x00]`）。
//! - 目标温度：`NewProtocolSet`（type=set, body_type=0x14, body `[0x14, 0x08, int(t), 0 x16]`）。
//! - 状态体 `E3GeneralMessageBody`：body[2] 位标志、body[5] 当前水温、body[6] 目标温度、
//!   body[8] 保护位、body[20] 零冷水/增压位（仅当 body 足够长时读取）。

use serde_json::{Map, Value};

use super::packet::{build_aa_frame, msg_type, AaFrame};
use super::{f64_value, opt_f64, value_as_f64, PlannedCommand};
use crate::protocol::MideaKind;
use dwell_core::{cap, prop, AdapterError};

/// 目标温度下限（℃）。
pub const TEMPERATURE_MIN: f64 = 35.0;
/// 目标温度上限（℃）。
pub const TEMPERATURE_MAX: f64 = 65.0;

/// 燃气热水器状态缓存。
#[derive(Debug, Clone, PartialEq)]
pub struct E3State {
    /// 电源。
    pub power: bool,
    /// 目标温度（℃）。
    pub target_temperature: f64,
    /// 燃烧/加热中（`burning_state`，只读）。
    pub burning_state: bool,
    /// 当前水温（℃，只读）。
    pub current_temperature: Option<f64>,
    /// 零冷水（`zero_cold_water`）。
    pub zero_cold_water: bool,
    /// 保护功能（`protection`，只读）。
    pub protection: bool,
    /// 零冷水脉冲（`zero_cold_pulse`，body 足够长时有效）。
    pub zero_cold_pulse: bool,
    /// 增压（`smart_volume`，body 足够长时有效）。
    pub smart_volume: bool,
}

impl Default for E3State {
    fn default() -> Self {
        Self {
            power: false,
            target_temperature: 40.0,
            burning_state: false,
            current_temperature: None,
            zero_cold_water: false,
            protection: false,
            zero_cold_pulse: false,
            smart_volume: false,
        }
    }
}

impl E3State {
    /// 对外属性表（`dwell_core::prop::*`）。
    pub fn properties(&self) -> Map<String, Value> {
        let mut m = Map::new();
        m.insert(prop::ON.to_string(), Value::Bool(self.power));
        m.insert(prop::TARGET.to_string(), f64_value(self.target_temperature));
        m.insert(prop::HEATING.to_string(), Value::Bool(self.burning_state));
        m.insert(
            prop::WATER_TEMP.to_string(),
            opt_f64(self.current_temperature),
        );
        m
    }

    /// 是否为 E3 状态报文（源码 `MessageE3Response` 的分派条件）。
    pub fn is_state_frame(frame: &AaFrame) -> bool {
        let Some(&bt) = frame.body.first() else {
            return false;
        };
        match frame.message_type {
            msg_type::QUERY => bt == 0x01,
            msg_type::SET => matches!(bt, 0x01 | 0x02 | 0x04 | 0x14),
            msg_type::NOTIFY1 => matches!(bt, 0x00 | 0x01),
            _ => false,
        }
    }

    /// 解析状态报文并整体替换缓存；返回是否识别为状态报文。
    pub fn apply_frame(&mut self, frame: &AaFrame) -> bool {
        if !Self::is_state_frame(frame) {
            return false;
        }
        let body = &frame.body;
        if body.len() < 7 {
            return false;
        }
        self.power = (body[2] & 0x01) > 0;
        self.burning_state = (body[2] & 0x02) > 0;
        self.zero_cold_water = (body[2] & 0x04) > 0;
        self.current_temperature = Some(f64::from(body[5]));
        self.target_temperature = f64::from(body[6]);
        self.protection = body.len() > 8 && (body[8] & 0x08) > 0;
        if body.len() > 20 {
            self.zero_cold_pulse = (body[20] & 0x01) > 0;
            self.smart_volume = (body[20] & 0x02) > 0;
        }
        true
    }

    /// 构造状态查询帧。
    pub fn build_query_frame(protocol_version: u8) -> Vec<u8> {
        build_aa_frame(
            MideaKind::GasWaterHeater.device_type(),
            protocol_version,
            msg_type::QUERY,
            &[0x01, 0x01],
        )
    }

    /// 构造电源控制帧（`MessagePower`）。
    pub fn build_power_frame(power: bool) -> Vec<u8> {
        let bt = if power { 0x01 } else { 0x02 };
        build_aa_frame(
            MideaKind::GasWaterHeater.device_type(),
            3,
            msg_type::SET,
            &[bt, 0x01],
        )
    }

    /// 构造目标温度控制帧（`NewProtocolSet`，key 0x08）。
    pub fn build_target_frame(target: u8) -> Vec<u8> {
        // 源码 NewProtocolSet：body = [body_type 0x14] + _body [key 0x08, int(target), 0×17]。
        let mut body = vec![0u8; 20];
        body[0] = 0x14;
        body[1] = 0x08;
        body[2] = target;
        build_aa_frame(
            MideaKind::GasWaterHeater.device_type(),
            3,
            msg_type::SET,
            &body,
        )
    }

    /// 校验并规划控制命令。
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
                Ok(Some(PlannedCommand {
                    frame: Self::build_power_frame(on),
                    capability: cap::POWER,
                    expected: Value::Bool(on),
                }))
            }
            cap::TARGET_TEMP => {
                let t = value_as_f64(value).ok_or_else(|| {
                    AdapterError::Invalid(format!("target_temp 需要数值，收到 {value}"))
                })?;
                if !(TEMPERATURE_MIN..=TEMPERATURE_MAX).contains(&t) {
                    return Err(AdapterError::Invalid(format!(
                        "目标温度 {t} 超出燃气热水器允许范围 {TEMPERATURE_MIN}..={TEMPERATURE_MAX} ℃"
                    )));
                }
                let t_int = t.trunc();
                Ok(Some(PlannedCommand {
                    frame: Self::build_target_frame(t_int as u8),
                    capability: cap::TARGET_TEMP,
                    expected: f64_value(t_int),
                }))
            }
            _ => Ok(None),
        }
    }

    /// 设备状态是否已确认该命令生效。
    pub fn confirms(&self, capability: &str, expected: &Value) -> bool {
        match capability {
            cap::POWER => expected.as_bool() == Some(self.power),
            cap::TARGET_TEMP => expected
                .as_f64()
                .map(|t| (t - self.target_temperature).abs() < 0.01)
                .unwrap_or(false),
            _ => false,
        }
    }

    // ------------------------------------------------------------------
    // 设备侧编码 / 控制帧解析（mock 使用）
    // ------------------------------------------------------------------

    /// 编码完整状态体（含 bt，共 24 字节）。
    pub fn encode_state_body(&self) -> Vec<u8> {
        let mut b = vec![0u8; 24];
        b[0] = 0x01;
        b[2] = (if self.power { 0x01 } else { 0 })
            | (if self.burning_state { 0x02 } else { 0 })
            | (if self.zero_cold_water { 0x04 } else { 0 });
        b[5] = self
            .current_temperature
            .map(|t| t.round().clamp(0.0, 254.0) as u8)
            .unwrap_or(0);
        b[6] = self.target_temperature.round().clamp(0.0, 255.0) as u8;
        b[8] = if self.protection { 0x08 } else { 0 };
        b[20] = (if self.zero_cold_pulse { 0x01 } else { 0 })
            | (if self.smart_volume { 0x02 } else { 0 });
        b
    }

    /// 解析电源控制帧 body（`[0x01|0x02, 0x01]`）。
    pub fn apply_power_body(&mut self, body: &[u8]) -> Result<(), String> {
        match body.first() {
            Some(0x01) => {
                self.power = true;
                Ok(())
            }
            Some(0x02) => {
                self.power = false;
                Ok(())
            }
            other => Err(format!("E3 power body_type 非法: {other:?}")),
        }
    }

    /// 解析 `NewProtocolSet` 控制帧 body（`[0x14, key, value, ...]`）。
    pub fn apply_new_protocol_body(&mut self, body: &[u8]) -> Result<(), String> {
        if body.len() < 3 || body[0] != 0x14 {
            return Err(format!("E3 NewProtocolSet body 非法: {} 字节", body.len()));
        }
        let v = body[2] != 0;
        match body[1] {
            0x08 => self.target_temperature = f64::from(body[2]),
            0x03 => self.zero_cold_water = v,
            0x04 => self.zero_cold_pulse = v,
            0x07 => self.smart_volume = v,
            _ => {}
        }
        Ok(())
    }

    /// 解析旧协议 `MessageSet` 控制帧 body（15 字节：bt + 14 字节 _body）。
    pub fn apply_old_set_body(&mut self, body: &[u8]) -> Result<(), String> {
        if body.len() < 15 || body[0] != 0x04 {
            return Err(format!("E3 MessageSet body 非法: {} 字节", body.len()));
        }
        self.zero_cold_water = (body[2] & 0x01) > 0;
        self.protection = (body[3] & 0x08) > 0;
        self.zero_cold_pulse = (body[3] & 0x10) > 0;
        self.smart_volume = (body[3] & 0x20) > 0;
        self.target_temperature = f64::from(body[5]);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn state_frame(mt: u8, body: Vec<u8>) -> AaFrame {
        AaFrame {
            device_type: 0xE3,
            protocol_version: 3,
            message_type: mt,
            body,
            checksum_ok: true,
        }
    }

    #[test]
    fn e3_state_roundtrip() {
        let st = E3State {
            power: true,
            target_temperature: 48.0,
            burning_state: true,
            current_temperature: Some(31.0),
            zero_cold_water: true,
            protection: true,
            zero_cold_pulse: true,
            smart_volume: true,
        };
        let body = st.encode_state_body();
        assert_eq!(body.len(), 24);
        assert_eq!(body[2], 0x01 | 0x02 | 0x04);
        assert_eq!(body[5], 31);
        assert_eq!(body[6], 48);
        for mt in [msg_type::QUERY, msg_type::SET, msg_type::NOTIFY1] {
            let mut back = E3State::default();
            assert!(back.apply_frame(&state_frame(mt, body.clone())));
            assert_eq!(back, st);
        }
        let props = st.properties();
        assert_eq!(props[prop::ON], json!(true));
        assert_eq!(props[prop::TARGET], json!(48));
        assert_eq!(props[prop::HEATING], json!(true));
        assert_eq!(props[prop::WATER_TEMP], json!(31));
        // notify1 bt=0x00 也被接受
        let mut b0 = body.clone();
        b0[0] = 0x00;
        let mut s0 = E3State::default();
        assert!(s0.apply_frame(&state_frame(msg_type::NOTIFY1, b0)));
        assert!(s0.power);
        // 非状态报文 / 过短报文忽略
        let mut s2 = E3State::default();
        assert!(!s2.apply_frame(&state_frame(msg_type::NOTIFY2, body.clone())));
        assert!(!s2.apply_frame(&state_frame(msg_type::QUERY, vec![0x01, 0x00])));
        assert!(!s2.apply_frame(&state_frame(msg_type::QUERY, vec![0x01, 0, 0, 0, 0, 0])));
    }

    #[test]
    fn e3_commands() {
        let st = E3State::default();
        let p = st.plan_command(cap::POWER, &json!(true)).unwrap().unwrap();
        let f = super::super::packet::parse_aa_frame(&p.frame).unwrap();
        assert_eq!(f.device_type, 0xE3);
        assert_eq!(f.message_type, msg_type::SET);
        assert_eq!(f.body, vec![0x01, 0x01]);
        let mut dev = E3State::default();
        dev.apply_power_body(&f.body).unwrap();
        assert!(dev.confirms(cap::POWER, &json!(true)));
        let p = st.plan_command(cap::POWER, &json!(false)).unwrap().unwrap();
        let f = super::super::packet::parse_aa_frame(&p.frame).unwrap();
        assert_eq!(f.body, vec![0x02, 0x01]);
        dev.apply_power_body(&f.body).unwrap();
        assert!(!dev.power);

        let p = st
            .plan_command(cap::TARGET_TEMP, &json!(42.0))
            .unwrap()
            .unwrap();
        let f = super::super::packet::parse_aa_frame(&p.frame).unwrap();
        assert_eq!(f.body[0], 0x14);
        assert_eq!(f.body[1], 0x08);
        assert_eq!(f.body[2], 42);
        dev.apply_new_protocol_body(&f.body).unwrap();
        assert_eq!(dev.target_temperature, 42.0);
        assert!(dev.confirms(cap::TARGET_TEMP, &json!(42)));

        // 其他 NewProtocolSet 键
        dev.apply_new_protocol_body(&[0x14, 0x03, 0x01]).unwrap();
        assert!(dev.zero_cold_water);
        dev.apply_new_protocol_body(&[0x14, 0x07, 0x01]).unwrap();
        assert!(dev.smart_volume);

        // 旧协议 MessageSet
        let mut old = vec![0u8; 15];
        old[0] = 0x04;
        old[1] = 0x01;
        old[2] = 0x01;
        old[3] = 0x08 | 0x10;
        old[5] = 50;
        dev.apply_old_set_body(&old).unwrap();
        assert_eq!(dev.target_temperature, 50.0);
        assert!(dev.zero_cold_water && dev.protection && dev.zero_cold_pulse && !dev.smart_volume);

        // 校验
        assert!(matches!(
            st.plan_command(cap::POWER, &json!("on")),
            Err(AdapterError::Invalid(_))
        ));
        assert!(matches!(
            st.plan_command(cap::TARGET_TEMP, &json!(34.5)),
            Err(AdapterError::Invalid(_))
        ));
        assert!(matches!(
            st.plan_command(cap::TARGET_TEMP, &json!(66.0)),
            Err(AdapterError::Invalid(_))
        ));
        assert!(st
            .plan_command(cap::MODE, &json!("cool"))
            .unwrap()
            .is_none());
        assert!(st
            .plan_command(cap::SWING, &json!("off"))
            .unwrap()
            .is_none());
        assert!(dev.apply_power_body(&[]).is_err());
        assert!(dev.apply_new_protocol_body(&[0x14]).is_err());
        assert!(dev.apply_old_set_body(&[0x04]).is_err());
    }
}
