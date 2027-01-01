//! 美的电热水器（device_type 0xE2）报文与状态映射。
//!
//! 对照 `midealan/devices/e2/message.py`：
//! - 查询：`MessageQuery`（type=query 0x03, body_type=0x01, body `[0x01, 0x01]`）。
//! - 电源：`MessagePower`（type=set 0x02, body_type=0x01 开 / 0x02 关, body `[bt, 0x01]`）。
//! - 目标温度：`NewProtocolSet`（type=set, body_type=0x14, body `[0x14, 0x07, int(t), 0 x16]`）。
//! - 响应/上报：`E2GeneralMessageBody`（body 含 bt 在 [0]）。

use serde_json::{Map, Value};

use super::packet::{build_aa_frame, msg_type, AaFrame};
use super::{f64_value, opt_f64, value_as_f64, PlannedCommand};
use crate::protocol::MideaKind;
use dwell_core::{cap, prop, AdapterError};

/// 目标温度下限（℃）。
pub const TEMPERATURE_MIN: f64 = 30.0;
/// 目标温度上限（℃）。
pub const TEMPERATURE_MAX: f64 = 75.0;

/// 电热水器状态缓存（只包含源码 `E2GeneralMessageBody` 有明确字节位置的字段）。
#[derive(Debug, Clone, PartialEq)]
pub struct E2State {
    /// 电源。
    pub power: bool,
    /// 目标温度（℃）。
    pub target_temperature: f64,
    /// 正在加热（`hot_power`，只读）。
    pub heating: bool,
    /// 保温（`keep_warm`，只读）。
    pub keep_warm: bool,
    /// 当前水温（℃，只读）。
    pub current_temperature: Option<f64>,
    /// 剩余加热时间（分钟，只读；源码 `heating_time_remaining = body[9]*60 + body[10]`）。
    pub heating_time_remaining: u32,
    /// 加热功率（瓦，只读；源码 `heating_power = body[34] * 100`）。
    pub heating_power: u32,
}

impl Default for E2State {
    fn default() -> Self {
        Self {
            power: false,
            target_temperature: 40.0,
            heating: false,
            keep_warm: false,
            current_temperature: None,
            heating_time_remaining: 0,
            heating_power: 0,
        }
    }
}

impl E2State {
    /// 对外属性表（`dwell_core::prop::*`）。
    pub fn properties(&self) -> Map<String, Value> {
        let mut m = Map::new();
        m.insert(prop::ON.to_string(), Value::Bool(self.power));
        m.insert(prop::TARGET.to_string(), f64_value(self.target_temperature));
        m.insert(prop::HEATING.to_string(), Value::Bool(self.heating));
        m.insert(
            prop::WATER_TEMP.to_string(),
            opt_f64(self.current_temperature),
        );
        m.insert(
            prop::REMAIN_MIN.to_string(),
            serde_json::json!(self.heating_time_remaining),
        );
        m.insert(
            prop::POWER_W.to_string(),
            serde_json::json!(self.heating_power),
        );
        m
    }

    /// 是否为 E2 状态报文（源码 `MessageE2Response` 的分派条件）。
    pub fn is_state_frame(frame: &AaFrame) -> bool {
        let Some(&bt) = frame.body.first() else {
            return false;
        };
        match frame.message_type {
            msg_type::QUERY | msg_type::NOTIFY1 => bt == 0x01,
            msg_type::SET => matches!(bt, 0x01 | 0x02 | 0x04 | 0x14),
            _ => false,
        }
    }

    /// 解析状态报文并整体替换缓存；返回是否识别为状态报文。
    pub fn apply_frame(&mut self, frame: &AaFrame) -> bool {
        if !Self::is_state_frame(frame) {
            return false;
        }
        let body = &frame.body;
        // 源码 E2GeneralMessageBody 直接索引到 body[28]，更短的报文视为不可解析。
        if body.len() < 29 {
            return false;
        }
        self.power = (body[2] & 0x01) > 0;
        self.heating = (body[2] & 0x04) > 0;
        self.keep_warm = (body[2] & 0x08) > 0;
        self.current_temperature = Some(f64::from(body[4]));
        self.heating_time_remaining = u32::from(body[9]) * 60 + u32::from(body[10]);
        self.target_temperature = f64::from(body[11]);
        self.heating_power = if body.len() > 34 {
            u32::from(body[34]) * 100
        } else {
            0
        };
        true
    }

    /// 构造状态查询帧。
    pub fn build_query_frame(protocol_version: u8) -> Vec<u8> {
        build_aa_frame(
            MideaKind::ElectricWaterHeater.device_type(),
            protocol_version,
            msg_type::QUERY,
            &[0x01, 0x01],
        )
    }

    /// 构造电源控制帧（`MessagePower`）。
    pub fn build_power_frame(power: bool) -> Vec<u8> {
        let bt = if power { 0x01 } else { 0x02 };
        build_aa_frame(
            MideaKind::ElectricWaterHeater.device_type(),
            3,
            msg_type::SET,
            &[bt, 0x01],
        )
    }

    /// 构造目标温度控制帧（`NewProtocolSet`，key 0x07）。
    pub fn build_target_frame(target: u8) -> Vec<u8> {
        // 源码 NewProtocolSet：body = [body_type 0x14] + _body [0x07, int(target)]。
        let body = [0x14, 0x07, target];
        build_aa_frame(
            MideaKind::ElectricWaterHeater.device_type(),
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
                        "目标温度 {t} 超出电热水器允许范围 {TEMPERATURE_MIN}..={TEMPERATURE_MAX} ℃"
                    )));
                }
                // 源码 int(self.target_temperature)：向零取整后按整度下发。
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

    /// 编码完整状态体（含 bt，共 40 字节），用于 query/set 响应与 notify1 上报。
    pub fn encode_state_body(&self) -> Vec<u8> {
        let mut b = vec![0u8; 40];
        b[0] = 0x01;
        b[2] = (if self.power { 0x01 } else { 0 })
            | (if self.heating { 0x04 } else { 0 })
            | (if self.keep_warm { 0x08 } else { 0 });
        b[4] = self
            .current_temperature
            .map(|t| t.round().clamp(0.0, 254.0) as u8)
            .unwrap_or(0);
        let remain = self.heating_time_remaining.min(255 * 60 + 59);
        b[9] = (remain / 60) as u8;
        b[10] = (remain % 60) as u8;
        b[11] = self.target_temperature.round().clamp(0.0, 255.0) as u8;
        b[34] = (self.heating_power / 100).min(255) as u8;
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
            other => Err(format!("E2 power body_type 非法: {other:?}")),
        }
    }

    /// 解析 `NewProtocolSet` 控制帧 body（`[0x14, key, value, ...]`）。
    pub fn apply_new_protocol_body(&mut self, body: &[u8]) -> Result<(), String> {
        if body.len() < 3 || body[0] != 0x14 {
            return Err(format!("E2 NewProtocolSet body 非法: {} 字节", body.len()));
        }
        if body[1] == 0x07 {
            self.target_temperature = f64::from(body[2]);
        }
        Ok(())
    }

    /// 解析旧协议 `MessageSet` 控制帧 body（20 字节：bt + 19 字节 _body）。
    pub fn apply_old_set_body(&mut self, body: &[u8]) -> Result<(), String> {
        if body.len() < 20 || body[0] != 0x04 {
            return Err(format!("E2 MessageSet body 非法: {} 字节", body.len()));
        }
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
            device_type: 0xE2,
            protocol_version: 3,
            message_type: mt,
            body,
            checksum_ok: true,
        }
    }

    #[test]
    fn e2_state_roundtrip() {
        let st = E2State {
            power: true,
            target_temperature: 55.0,
            heating: true,
            current_temperature: Some(42.0),
            heating_time_remaining: 95,
            heating_power: 2000,
            ..Default::default()
        };
        let body = st.encode_state_body();
        assert_eq!(body.len(), 40);
        assert_eq!(body[2], 0x01 | 0x04);
        assert_eq!(body[4], 42);
        assert_eq!(body[9], 1);
        assert_eq!(body[10], 35);
        assert_eq!(body[11], 55);
        assert_eq!(body[34], 20);
        for mt in [msg_type::QUERY, msg_type::NOTIFY1, msg_type::SET] {
            let mut back = E2State::default();
            assert!(back.apply_frame(&state_frame(mt, body.clone())));
            assert_eq!(back, st);
        }
        let props = st.properties();
        assert_eq!(props[prop::ON], json!(true));
        assert_eq!(props[prop::TARGET], json!(55));
        assert_eq!(props[prop::HEATING], json!(true));
        assert_eq!(props[prop::WATER_TEMP], json!(42));
        assert_eq!(props[prop::REMAIN_MIN], json!(95));
        assert_eq!(props[prop::POWER_W], json!(2000));
        // 不相关报文忽略
        let mut s2 = E2State::default();
        assert!(!s2.apply_frame(&state_frame(msg_type::NOTIFY2, body.clone())));
        assert!(!s2.apply_frame(&state_frame(msg_type::QUERY, vec![0x01, 0x01])));
        assert!(!s2.apply_frame(&state_frame(msg_type::SET, vec![0x14, 0x07, 50])));
    }

    #[test]
    fn e2_commands() {
        let st = E2State::default();
        let p = st.plan_command(cap::POWER, &json!(true)).unwrap().unwrap();
        let f = super::super::packet::parse_aa_frame(&p.frame).unwrap();
        assert_eq!(f.device_type, 0xE2);
        assert_eq!(f.message_type, msg_type::SET);
        assert_eq!(f.body, vec![0x01, 0x01]);
        let mut dev = E2State::default();
        dev.apply_power_body(&f.body).unwrap();
        assert!(dev.power);
        assert!(dev.confirms(cap::POWER, &json!(true)));

        let p = st.plan_command(cap::POWER, &json!(false)).unwrap().unwrap();
        let f = super::super::packet::parse_aa_frame(&p.frame).unwrap();
        assert_eq!(f.body, vec![0x02, 0x01]);
        dev.apply_power_body(&f.body).unwrap();
        assert!(!dev.power);

        let p = st
            .plan_command(cap::TARGET_TEMP, &json!(48.0))
            .unwrap()
            .unwrap();
        let f = super::super::packet::parse_aa_frame(&p.frame).unwrap();
        assert_eq!(f.message_type, msg_type::SET);
        assert_eq!(f.body[0], 0x14);
        assert_eq!(f.body[1], 0x07);
        assert_eq!(f.body[2], 48);
        assert_eq!(f.body.len(), 3);
        dev.apply_new_protocol_body(&f.body).unwrap();
        assert_eq!(dev.target_temperature, 48.0);
        assert!(dev.confirms(cap::TARGET_TEMP, &json!(48)));

        // 旧协议帧
        let mut old_body = vec![0u8; 20];
        old_body[0] = 0x04;
        old_body[1] = 0x01;
        old_body[2] = 0x00;
        old_body[3] = 0x80;
        old_body[4] = 0x01;
        old_body[5] = 60;
        dev.apply_old_set_body(&old_body).unwrap();
        assert_eq!(dev.target_temperature, 60.0);

        // 校验
        assert!(matches!(
            st.plan_command(cap::POWER, &json!(1)),
            Err(AdapterError::Invalid(_))
        ));
        assert!(matches!(
            st.plan_command(cap::TARGET_TEMP, &json!(29.0)),
            Err(AdapterError::Invalid(_))
        ));
        assert!(matches!(
            st.plan_command(cap::TARGET_TEMP, &json!(76.0)),
            Err(AdapterError::Invalid(_))
        ));
        assert!(matches!(
            st.plan_command(cap::TARGET_TEMP, &json!("50")),
            Err(AdapterError::Invalid(_))
        ));
        assert!(st
            .plan_command(cap::MODE, &json!("cool"))
            .unwrap()
            .is_none());
        assert!(st
            .plan_command(cap::FAN_SPEED, &json!("high"))
            .unwrap()
            .is_none());
        // 非法控制体
        assert!(dev.apply_power_body(&[0x14]).is_err());
        assert!(dev.apply_new_protocol_body(&[0x14]).is_err());
        assert!(dev.apply_old_set_body(&[0x04]).is_err());
    }

    #[test]
    fn e2_float_target_truncates() {
        let st = E2State::default();
        let p = st
            .plan_command(cap::TARGET_TEMP, &json!(45.9))
            .unwrap()
            .unwrap();
        assert_eq!(p.expected, json!(45));
    }
}
