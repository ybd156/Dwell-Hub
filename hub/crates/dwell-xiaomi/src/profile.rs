//! 设备 profile：把统一能力/属性映射到 MIoT 的 `(siid, piid)` 及值变换。
//!
//! 一个 [`DeviceProfile`] 对应一个 MIoT `model`（例如 `yeelink.light.lamp1`）。
//! 每条 [`CapabilityBinding`] 声明：
//! - 统一属性键 `property`（`on` / `bri` / `ct` / `open` / `battery` …，与 dwell-core 约定一致）；
//! - 可选统一能力键 `capability`（`power` / `brightness` / `color_temp` …），仅 `writable = true`
//!   的绑定会进入 `Device.capabilities` 并可被 `command` 调用；
//! - 设备侧 `(siid, piid)`；
//! - 值变换 [`ValueTransform`]（bool 取反、数值范围校验、线性缩放、枚举映射）。
//!
//! 内置 profile 的 model 名、urn、siid/piid 来自公开 MIoT spec（home.miot-spec.com / miot-spec.org），
//! 但**未在真实中枢与真机上核对**，统一标记 `UNVERIFIED`。使用前请对照自己的设备 spec 复核。

use dwell_core::DeviceType;
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// 一个型号的绑定表。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DeviceProfile {
    /// MIoT 型号，例如 `yeelink.light.lamp1`。
    pub model: String,
    /// 设备 urn（可选，仅作记录/核对，不参与匹配）。
    #[serde(default)]
    pub urn: Option<String>,
    /// 统一设备类型。
    #[serde(default, rename = "type")]
    pub device_type: Option<DeviceType>,
    /// 统一子类型（例如 `lamp` / `plug` / `wall_switch` / `door`）。
    #[serde(default)]
    pub subtype: Option<String>,
    /// 名称提示（仅作展示/文档用途，不覆盖设备上报的 name）。
    #[serde(default)]
    pub name_hint: Option<String>,
    /// 属性/能力绑定表。
    #[serde(default)]
    pub bindings: Vec<CapabilityBinding>,
}

/// 一条绑定。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CapabilityBinding {
    /// 统一能力键；`None` 表示只读属性、不暴露为可控能力。
    #[serde(default)]
    pub capability: Option<String>,
    /// 统一属性键（dwell-core `properties` 的 key）。
    pub property: String,
    /// MIoT service id。
    pub siid: u32,
    /// MIoT property id。
    pub piid: u32,
    /// 是否可写（可经 `proxy/rpcReq set_properties` 控制）。
    #[serde(default)]
    pub writable: bool,
    /// 值变换；缺省为恒等。
    #[serde(default)]
    pub transform: ValueTransform,
}

/// 值变换：app 侧 JSON 值 ↔ 设备侧 MIoT 值。
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ValueTransform {
    /// 原样传递。
    #[default]
    Identity,
    /// 布尔；`invert = true` 时取反（例如门窗传感器 `contact-state: true = 关闭` → `open = !contact`）。
    Bool {
        #[serde(default)]
        invert: bool,
    },
    /// 数值校验：可限定 `[min, max]`，`integer = true` 时要求整数值并输出整数。
    Number {
        #[serde(default)]
        min: Option<f64>,
        #[serde(default)]
        max: Option<f64>,
        #[serde(default)]
        integer: bool,
    },
    /// 线性缩放：app 侧 `[app_min, app_max]` ↔ 设备侧 `[device_min, device_max]`。
    ///
    /// 例：灯亮度百分比 `0..100` ↔ 设备亮度 `1..100`；色温 `2700..6500` K ↔ 设备 `2700..6500`。
    /// `round = true`（默认）时输出四舍五入后的整数。
    Scale {
        device_min: f64,
        device_max: f64,
        app_min: f64,
        app_max: f64,
        #[serde(default = "default_true")]
        round: bool,
    },
    /// 枚举映射：app 值 ↔ 设备值按相等匹配（数值按 `f64` 比较）。
    Enum { map: Vec<EnumPair> },
}

fn default_true() -> bool {
    true
}

/// 枚举映射的一对值。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EnumPair {
    /// app 侧值。
    pub app: Value,
    /// 设备侧值。
    pub device: Value,
}

impl DeviceProfile {
    /// 该 profile 暴露的可写能力（按绑定表顺序、去重）。
    pub fn capabilities(&self) -> Vec<String> {
        let mut caps = Vec::new();
        for b in &self.bindings {
            if b.writable {
                if let Some(cap) = &b.capability {
                    if !caps.contains(cap) {
                        caps.push(cap.clone());
                    }
                }
            }
        }
        caps
    }

    /// 按统一能力键查找可写绑定。
    pub fn binding_for_capability(&self, capability: &str) -> Option<&CapabilityBinding> {
        self.bindings
            .iter()
            .find(|b| b.writable && b.capability.as_deref() == Some(capability))
    }

    /// 按设备 `(siid, piid)` 查找绑定（含只读属性）。
    pub fn binding_for_device_property(&self, siid: u32, piid: u32) -> Option<&CapabilityBinding> {
        self.bindings
            .iter()
            .find(|b| b.siid == siid && b.piid == piid)
    }

    /// 按统一属性键查找绑定。
    pub fn binding_for_property(&self, property: &str) -> Option<&CapabilityBinding> {
        self.bindings.iter().find(|b| b.property == property)
    }
}

fn is_number(v: &Value) -> Option<f64> {
    v.as_f64().filter(|f| f.is_finite())
}

fn value_eq(a: &Value, b: &Value) -> bool {
    match (a, b) {
        (Value::Number(_), Value::Number(_)) => match (a.as_f64(), b.as_f64()) {
            (Some(x), Some(y)) => x == y,
            _ => false,
        },
        _ => a == b,
    }
}

fn number_to_value(x: f64, integer: bool) -> Result<Value, String> {
    if !x.is_finite() {
        return Err("value is not finite".to_string());
    }
    if integer {
        let rounded = x.round();
        if rounded.abs() > 9.0e15 {
            return Err(format!("value {x} out of safe integer range"));
        }
        Ok(Value::from(rounded as i64))
    } else {
        serde_json::Number::from_f64(x)
            .map(Value::Number)
            .ok_or_else(|| format!("value {x} cannot be represented as JSON number"))
    }
}

impl ValueTransform {
    /// app 侧值 → 设备侧值（用于写属性）。非法类型/越界返回可读错误字符串。
    pub fn to_device(&self, app: &Value) -> Result<Value, String> {
        match self {
            ValueTransform::Identity => Ok(app.clone()),
            ValueTransform::Bool { invert } => match app {
                Value::Bool(b) => Ok(Value::Bool(*b ^ *invert)),
                other => Err(format!("expected bool, got {}", json_kind(other))),
            },
            ValueTransform::Number { min, max, integer } => {
                let x = is_number(app)
                    .ok_or_else(|| format!("expected number, got {}", json_kind(app)))?;
                check_range(x, *min, *max)?;
                if *integer && (x.fract()).abs() > 1e-9 {
                    return Err(format!("expected integer, got {x}"));
                }
                number_to_value(x, *integer)
            }
            ValueTransform::Scale {
                device_min,
                device_max,
                app_min,
                app_max,
                round,
            } => {
                let x = is_number(app)
                    .ok_or_else(|| format!("expected number, got {}", json_kind(app)))?;
                let span = app_max - app_min;
                if !(span.is_finite()) || span <= 0.0 {
                    return Err("invalid scale: app range must be increasing".to_string());
                }
                let device_span = device_max - device_min;
                if !(device_span.is_finite()) || device_span <= 0.0 {
                    return Err("invalid scale: device range must be increasing".to_string());
                }
                check_range(x, Some(*app_min), Some(*app_max))?;
                let ratio = (x - app_min) / span;
                let y = device_min + ratio * device_span;
                number_to_value(y, *round)
            }
            ValueTransform::Enum { map } => {
                if map.is_empty() {
                    return Err("invalid enum transform: empty map".to_string());
                }
                map.iter()
                    .find(|p| value_eq(&p.app, app))
                    .map(|p| p.device.clone())
                    .ok_or_else(|| format!("value {app} is not one of the allowed enum values"))
            }
        }
    }

    /// 设备侧值 → app 侧值（用于读属性/推送）。非法类型/越界返回错误字符串。
    pub fn to_app(&self, device: &Value) -> Result<Value, String> {
        match self {
            ValueTransform::Identity => Ok(device.clone()),
            ValueTransform::Bool { invert } => match device {
                Value::Bool(b) => Ok(Value::Bool(*b ^ *invert)),
                // UNVERIFIED: 个别固件可能用 0/1 表示 bool 属性，这里宽松接受。
                Value::Number(n) => match n.as_i64() {
                    Some(0) => Ok(Value::Bool(false ^ *invert)),
                    Some(1) => Ok(Value::Bool(true ^ *invert)),
                    _ => Err(format!("expected bool, got number {n}")),
                },
                other => Err(format!("expected bool, got {}", json_kind(other))),
            },
            ValueTransform::Number { min, max, integer } => {
                let x = is_number(device)
                    .ok_or_else(|| format!("expected number, got {}", json_kind(device)))?;
                check_range(x, *min, *max)?;
                number_to_value(x, *integer)
            }
            ValueTransform::Scale {
                device_min,
                device_max,
                app_min,
                app_max,
                round,
            } => {
                let y = is_number(device)
                    .ok_or_else(|| format!("expected number, got {}", json_kind(device)))?;
                let span = device_max - device_min;
                if !(span.is_finite()) || span <= 0.0 {
                    return Err("invalid scale: device range must be increasing".to_string());
                }
                check_range(y, Some(*device_min), Some(*device_max))?;
                let ratio = (y - device_min) / span;
                let x = app_min + ratio * (app_max - app_min);
                number_to_value(x, *round)
            }
            ValueTransform::Enum { map } => {
                if map.is_empty() {
                    return Err("invalid enum transform: empty map".to_string());
                }
                map.iter()
                    .find(|p| value_eq(&p.device, device))
                    .map(|p| p.app.clone())
                    .ok_or_else(|| format!("device value {device} is not in the enum map"))
            }
        }
    }
}

fn check_range(x: f64, min: Option<f64>, max: Option<f64>) -> Result<(), String> {
    const EPS: f64 = 1e-9;
    if let Some(min) = min {
        if x < min - EPS {
            return Err(format!("value {x} is below minimum {min}"));
        }
    }
    if let Some(max) = max {
        if x > max + EPS {
            return Err(format!("value {x} is above maximum {max}"));
        }
    }
    Ok(())
}

fn json_kind(v: &Value) -> &'static str {
    match v {
        Value::Null => "null",
        Value::Bool(_) => "bool",
        Value::Number(_) => "number",
        Value::String(_) => "string",
        Value::Array(_) => "array",
        Value::Object(_) => "object",
    }
}

/// 内置 profile 列表。
///
/// 所有条目的 model / urn / siid / piid 来自公开 MIoT spec（见各条注释与 README），
/// 但**未在真实中枢/真机上验证**（`UNVERIFIED`）；遇到固件差异请以 `cargo` 外部的
fn b_bool(
    capability: &str,
    property: &str,
    siid: u32,
    piid: u32,
    writable: bool,
    invert: bool,
) -> CapabilityBinding {
    CapabilityBinding {
        capability: (!capability.is_empty()).then(|| capability.to_string()),
        property: property.to_string(),
        siid,
        piid,
        writable,
        transform: ValueTransform::Bool { invert },
    }
}

#[allow(clippy::too_many_arguments)]
fn b_scale(
    capability: &str,
    property: &str,
    siid: u32,
    piid: u32,
    device_min: f64,
    device_max: f64,
    app_min: f64,
    app_max: f64,
) -> CapabilityBinding {
    CapabilityBinding {
        capability: Some(capability.to_string()),
        property: property.to_string(),
        siid,
        piid,
        writable: true,
        transform: ValueTransform::Scale {
            device_min,
            device_max,
            app_min,
            app_max,
            round: true,
        },
    }
}

fn b_enum(
    capability: &str,
    property: &str,
    siid: u32,
    piid: u32,
    pairs: &[(&str, u64)],
) -> CapabilityBinding {
    CapabilityBinding {
        capability: Some(capability.to_string()),
        property: property.to_string(),
        siid,
        piid,
        writable: true,
        transform: ValueTransform::Enum {
            map: pairs
                .iter()
                .map(|(app, device)| EnumPair {
                    app: Value::String((*app).to_string()),
                    device: Value::Number((*device).into()),
                })
                .collect(),
        },
    }
}

fn b_percent_ro(property: &str, siid: u32, piid: u32) -> CapabilityBinding {
    CapabilityBinding {
        capability: None,
        property: property.to_string(),
        siid,
        piid,
        writable: false,
        transform: ValueTransform::Number {
            min: Some(0.0),
            max: Some(100.0),
            integer: true,
        },
    }
}

/// JSON/TOML 配置覆盖或向 `XiaomiConfig.profiles` 追加自己的 `DeviceProfile`。
pub fn builtin_profiles() -> Vec<DeviceProfile> {
    vec![
        // UNVERIFIED: 米家台灯（yeelink.light.lamp1）。spec 来源 home.miot-spec.com/spec/yeelink.light.lamp1：
        // service 2 (light): piid 1 on(bool RW), piid 2 brightness(uint8 1..100 RW),
        // piid 3 color-temperature(uint32 2700..6500 RW)。
        DeviceProfile {
            model: "yeelink.light.lamp1".to_string(),
            urn: Some("urn:miot-spec-v2:device:light:0000A001:yeelight-lamp1:1".to_string()),
            device_type: Some(DeviceType::Light),
            subtype: Some("lamp".to_string()),
            name_hint: Some("米家台灯".to_string()),
            bindings: vec![
                CapabilityBinding {
                    capability: Some("power".to_string()),
                    property: "on".to_string(),
                    siid: 2,
                    piid: 1,
                    writable: true,
                    transform: ValueTransform::Bool { invert: false },
                },
                CapabilityBinding {
                    capability: Some("brightness".to_string()),
                    property: "bri".to_string(),
                    siid: 2,
                    piid: 2,
                    writable: true,
                    // UNVERIFIED: 统一亮度 0..100 线性映射到设备 1..100（设备最小 1）。
                    transform: ValueTransform::Scale {
                        device_min: 1.0,
                        device_max: 100.0,
                        app_min: 0.0,
                        app_max: 100.0,
                        round: true,
                    },
                },
                CapabilityBinding {
                    capability: Some("color_temp".to_string()),
                    property: "ct".to_string(),
                    siid: 2,
                    piid: 3,
                    writable: true,
                    // UNVERIFIED: 色温单位按 spec 为开尔文（2700..6500 K），与统一 ct 一致。
                    transform: ValueTransform::Scale {
                        device_min: 2700.0,
                        device_max: 6500.0,
                        app_min: 2700.0,
                        app_max: 6500.0,
                        round: true,
                    },
                },
            ],
        },
        // UNVERIFIED: 米家台灯 Pro（yeelink.light.lamp2）。spec 来源 home.miot-spec.com/spec/yeelink.light.lamp2：
        // service 2 (light): piid 1 on, piid 2 brightness(1..100), piid 3 color-temperature(2500..4800)。
        DeviceProfile {
            model: "yeelink.light.lamp2".to_string(),
            urn: Some("urn:miot-spec-v2:device:light:0000A001:yeelight-lamp2:2".to_string()),
            device_type: Some(DeviceType::Light),
            subtype: Some("lamp".to_string()),
            name_hint: Some("米家台灯 Pro".to_string()),
            bindings: vec![
                CapabilityBinding {
                    capability: Some("power".to_string()),
                    property: "on".to_string(),
                    siid: 2,
                    piid: 1,
                    writable: true,
                    transform: ValueTransform::Bool { invert: false },
                },
                CapabilityBinding {
                    capability: Some("brightness".to_string()),
                    property: "bri".to_string(),
                    siid: 2,
                    piid: 2,
                    writable: true,
                    transform: ValueTransform::Scale {
                        device_min: 1.0,
                        device_max: 100.0,
                        app_min: 0.0,
                        app_max: 100.0,
                        round: true,
                    },
                },
                CapabilityBinding {
                    capability: Some("color_temp".to_string()),
                    property: "ct".to_string(),
                    siid: 2,
                    piid: 3,
                    writable: true,
                    transform: ValueTransform::Scale {
                        device_min: 2500.0,
                        device_max: 4800.0,
                        app_min: 2500.0,
                        app_max: 4800.0,
                        round: true,
                    },
                },
            ],
        },
        // UNVERIFIED: 米家智能插座 3（cuco.plug.v3）。spec 来源 home.miot-spec.com/spec/cuco.plug.v3：
        // service 2 (switch): piid 1 on(bool RW)。
        DeviceProfile {
            model: "cuco.plug.v3".to_string(),
            urn: Some("urn:miot-spec-v2:device:outlet:0000A002:cuco-v3:2".to_string()),
            device_type: Some(DeviceType::Plug),
            subtype: Some("plug".to_string()),
            name_hint: Some("米家智能插座 3".to_string()),
            bindings: vec![CapabilityBinding {
                capability: Some("power".to_string()),
                property: "on".to_string(),
                siid: 2,
                piid: 1,
                writable: true,
                transform: ValueTransform::Bool { invert: false },
            }],
        },
        // UNVERIFIED: Aqara D1 单键开关（lumi.switch.b1nacn02）。spec 来源 home.miot-spec.com/spec/lumi.switch.b1nacn02：
        // service 2 (switch): piid 1 on(bool RW)。
        DeviceProfile {
            model: "lumi.switch.b1nacn02".to_string(),
            urn: Some("urn:miot-spec-v2:device:switch:0000A003:lumi-b1nacn02:1".to_string()),
            device_type: Some(DeviceType::Switch),
            subtype: Some("wall_switch".to_string()),
            name_hint: Some("Aqara D1 单键开关".to_string()),
            bindings: vec![CapabilityBinding {
                capability: Some("power".to_string()),
                property: "on".to_string(),
                siid: 2,
                piid: 1,
                writable: true,
                transform: ValueTransform::Bool { invert: false },
            }],
        },
        // UNVERIFIED: 门窗传感器（bull.magnet.yf01）。spec 来源 home.miot-spec.com/spec/bull.magnet.yf01：
        // service 2 (magnet-sensor): piid 1012 contact-state(bool, notify/read)；
        // service 3 (battery): piid 1003 battery-level(uint8 0..100 percentage, notify/read)。
        // UNVERIFIED: 约定 contact-state=true 表示“接触/关闭”，故 open = !contact-state。
        DeviceProfile {
            model: "bull.magnet.yf01".to_string(),
            urn: Some("urn:miot-spec-v2:device:magnet-sensor:0000A016:bull-yf01:1".to_string()),
            device_type: Some(DeviceType::Sensor),
            subtype: Some("door".to_string()),
            name_hint: Some("门窗传感器".to_string()),
            bindings: vec![
                CapabilityBinding {
                    capability: None,
                    property: "open".to_string(),
                    siid: 2,
                    piid: 1012,
                    writable: false,
                    transform: ValueTransform::Bool { invert: true },
                },
                CapabilityBinding {
                    capability: None,
                    property: "battery".to_string(),
                    siid: 3,
                    piid: 1003,
                    writable: false,
                    transform: ValueTransform::Number {
                        min: Some(0.0),
                        max: Some(100.0),
                        integer: true,
                    },
                },
            ],
        },
        // UNVERIFIED: 小米门窗传感器（lumi.sensor_magnet.v2）。spec 来源 home.miot-spec.com/spec/lumi.sensor_magnet.v2：
        // service 2 (magnet-sensor): piid 1 contact-state(bool, notify/read)；无电量百分比属性。
        DeviceProfile {
            model: "lumi.sensor_magnet.v2".to_string(),
            urn: Some("urn:miot-spec-v2:device:magnet-sensor:0000A016:lumi-v2:1".to_string()),
            device_type: Some(DeviceType::Sensor),
            subtype: Some("door".to_string()),
            name_hint: Some("小米门窗传感器".to_string()),
            bindings: vec![CapabilityBinding {
                capability: None,
                property: "open".to_string(),
                siid: 2,
                piid: 1,
                writable: false,
                transform: ValueTransform::Bool { invert: true },
            }],
        },
        // 以下 profile 依据 home.miot-spec.com/spec/<model> 的公开 MIoT spec 编写。
        // 情景Mesh色温灯V1S系列：service 2 light (on / brightness 1..100 / color-temperature 2700..6500K)。
        DeviceProfile {
            model: "lemesh.light.wy0c14".to_string(),
            urn: Some("urn:miot-spec-v2:device:light:0000A001:lemesh-wy0c14:1:0000C802".to_string()),
            device_type: Some(DeviceType::Light),
            subtype: Some("lamp".to_string()),
            name_hint: Some("情景Mesh色温灯V1S系列".to_string()),
            bindings: vec![
                b_bool("power", "on", 2, 1, true, false),
                b_scale("brightness", "bri", 2, 2, 1.0, 100.0, 0.0, 100.0),
                b_scale("color_temp", "ct", 2, 3, 2700.0, 6500.0, 2700.0, 6500.0),
            ],
        },
        // 米家智能插座（CO3D 功耗版）：service 2 switch.on；service 8 电功率（只读，W）。
        DeviceProfile {
            model: "cuco.plug.co3d".to_string(),
            urn: Some("urn:miot-spec-v2:device:outlet:0000A002:cuco-co3d:1".to_string()),
            device_type: Some(DeviceType::Plug),
            subtype: Some("plug".to_string()),
            name_hint: Some("米家智能插座".to_string()),
            bindings: vec![
                b_bool("power", "on", 2, 1, true, false),
                CapabilityBinding {
                    capability: None,
                    property: "power_w".to_string(),
                    siid: 8,
                    piid: 4,
                    writable: false,
                    transform: ValueTransform::Identity,
                },
            ],
        },
        // V6 智能三路开关（Mesh）：三路 switch 服务 2/3/4 各自独立控制（on/on2/on3 ↔ power/power2/power3）。
        DeviceProfile {
            model: "giot.switch.v63ksm".to_string(),
            urn: Some("urn:miot-spec-v2:device:switch:0000A003:giot-v63ksm:1:0000C810".to_string()),
            device_type: Some(DeviceType::Switch),
            subtype: Some("wall_switch".to_string()),
            name_hint: Some("V6 智能三路开关（Mesh）".to_string()),
            bindings: vec![
                b_bool("power", "on", 2, 1, true, false),
                b_bool("power2", "on2", 3, 1, true, false),
                b_bool("power3", "on3", 4, 1, true, false),
            ],
        },
        // Ai 智能三键 WiFi 开关：三路 switch 服务 2/3/4 各自独立控制（on/on2/on3 ↔ power/power2/power3）。
        DeviceProfile {
            model: "babai.switch.bb103s".to_string(),
            urn: Some("urn:miot-spec-v2:device:switch:0000A003:babai-bb103s:1:0000C810".to_string()),
            device_type: Some(DeviceType::Switch),
            subtype: Some("wall_switch".to_string()),
            name_hint: Some("Ai 智能三键 WiFi 开关".to_string()),
            bindings: vec![
                b_bool("power", "on", 2, 1, true, false),
                b_bool("power2", "on2", 3, 1, true, false),
                b_bool("power3", "on3", 4, 1, true, false),
            ],
        },
        // 单键墙壁开关（TH01A）：service 2 switch.on。
        DeviceProfile {
            model: "babai.switch.th01a".to_string(),
            urn: Some("urn:miot-spec-v2:device:switch:0000A003:babai-th01a:1:0000C808".to_string()),
            device_type: Some(DeviceType::Switch),
            subtype: Some("wall_switch".to_string()),
            name_hint: Some("智能墙壁开关".to_string()),
            bindings: vec![b_bool("power", "on", 2, 1, true, false)],
        },
        // LeMesh 单路开关（SW0C01）：service 2 switch.on。
        DeviceProfile {
            model: "lemesh.switch.sw0c01".to_string(),
            urn: Some("urn:miot-spec-v2:device:switch:0000A003:lemesh-sw0c01:1".to_string()),
            device_type: Some(DeviceType::Switch),
            subtype: Some("wall_switch".to_string()),
            name_hint: Some("LeMesh 墙壁开关".to_string()),
            bindings: vec![b_bool("power", "on", 2, 1, true, false)],
        },
        // 空调伴侣（lumi.acpartner.mcn02）：service 2 air-conditioner（on / mode 0..4 / target 16..30），
        // service 3 fan-control（fan-level 0..3 / vertical-swing bool）。
        DeviceProfile {
            model: "lumi.acpartner.mcn02".to_string(),
            urn: Some("urn:miot-spec-v2:device:air-conditioner:0000A004:lumi-mcn02:1".to_string()),
            device_type: Some(DeviceType::Ac),
            subtype: Some("ac".to_string()),
            name_hint: Some("空调伴侣".to_string()),
            bindings: vec![
                b_bool("power", "on", 2, 1, true, false),
                b_enum("mode", "mode", 2, 2, &[("auto", 0), ("cool", 1), ("dry", 2), ("heat", 3), ("fan", 4)]),
                b_scale("target_temp", "target", 2, 3, 16.0, 30.0, 16.0, 30.0),
                b_enum("fan_speed", "fan", 3, 1, &[("auto", 0), ("low", 1), ("mid", 2), ("high", 3)]),
                b_bool("swing", "swing", 3, 2, true, false),
            ],
        },
        // 门窗传感器（ISA DW2HL）：service 2 contact-state（true=接触/关闭 → open 取反）；
        // service 3 battery-level 0..100。
        DeviceProfile {
            model: "isa.magnet.dw2hl".to_string(),
            urn: Some("urn:miot-spec-v2:device:magnet-sensor:0000A016:isa-dw2hl:1".to_string()),
            device_type: Some(DeviceType::Sensor),
            subtype: Some("door".to_string()),
            name_hint: Some("门窗传感器".to_string()),
            bindings: vec![
                b_bool("", "open", 2, 2, false, true),
                b_percent_ro("battery", 3, 1),
            ],
        },
    ]
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn lamp() -> DeviceProfile {
        builtin_profiles()
            .into_iter()
            .find(|p| p.model == "yeelink.light.lamp1")
            .expect("builtin lamp profile")
    }

    #[test]
    fn builtin_profiles_have_expected_capabilities() {
        let profiles = builtin_profiles();
        let lamp = profiles
            .iter()
            .find(|p| p.model == "yeelink.light.lamp1")
            .unwrap();
        assert_eq!(
            lamp.capabilities(),
            vec![
                "power".to_string(),
                "brightness".to_string(),
                "color_temp".to_string()
            ]
        );
        assert_eq!(lamp.device_type, Some(DeviceType::Light));
        assert_eq!(lamp.subtype.as_deref(), Some("lamp"));

        let plug = profiles.iter().find(|p| p.model == "cuco.plug.v3").unwrap();
        assert_eq!(plug.capabilities(), vec!["power".to_string()]);
        assert_eq!(plug.device_type, Some(DeviceType::Plug));

        // 三路开关：三路独立可写，且分别落在 siid 2/3/4 的 switch.on 上。
        for model in ["giot.switch.v63ksm", "babai.switch.bb103s"] {
            let gang = profiles.iter().find(|p| p.model == model).unwrap();
            assert_eq!(
                gang.capabilities(),
                vec![
                    "power".to_string(),
                    "power2".to_string(),
                    "power3".to_string()
                ],
                "{model}"
            );
            for (cap, siid) in [("power", 2), ("power2", 3), ("power3", 4)] {
                let b = gang.binding_for_capability(cap).unwrap();
                assert_eq!((b.siid, b.piid, b.property.as_str()), (siid, 1, match siid {
                    2 => "on",
                    3 => "on2",
                    _ => "on3",
                }), "{model} {cap}");
            }
        }

        let door = profiles
            .iter()
            .find(|p| p.model == "bull.magnet.yf01")
            .unwrap();
        assert!(door.capabilities().is_empty());
        assert_eq!(door.device_type, Some(DeviceType::Sensor));
        assert!(door.binding_for_device_property(2, 1012).is_some());
        assert!(door.binding_for_device_property(3, 1003).is_some());

        // 所有 profile 的 (siid, piid) 与 property 唯一
        for p in &profiles {
            let mut props: Vec<&str> = p.bindings.iter().map(|b| b.property.as_str()).collect();
            let n = props.len();
            props.sort();
            props.dedup();
            assert_eq!(props.len(), n, "duplicate property in {}", p.model);
            let mut dev: Vec<(u32, u32)> = p.bindings.iter().map(|b| (b.siid, b.piid)).collect();
            let n = dev.len();
            dev.sort();
            dev.dedup();
            assert_eq!(dev.len(), n, "duplicate siid/piid in {}", p.model);
            for b in &p.bindings {
                if b.capability.is_some() {
                    assert!(
                        b.writable,
                        "capability binding must be writable: {}",
                        p.model
                    );
                }
            }
        }
    }

    #[test]
    fn profile_json_roundtrip_with_defaults() {
        // 省略可选字段：type/subtype/name_hint/urn/transform 用默认值
        let json_text = r#"{
            "model": "example.device.v1",
            "bindings": [
                {"property": "on", "capability": "power", "siid": 2, "piid": 1, "writable": true},
                {"property": "battery", "siid": 3, "piid": 1, "transform": {"kind": "number", "min": 0, "max": 100, "integer": true}}
            ]
        }"#;
        let profile: DeviceProfile = serde_json::from_str(json_text).unwrap();
        assert_eq!(profile.model, "example.device.v1");
        assert_eq!(profile.urn, None);
        assert_eq!(profile.device_type, None);
        assert_eq!(profile.subtype, None);
        assert_eq!(profile.name_hint, None);
        assert_eq!(profile.bindings.len(), 2);
        assert_eq!(profile.bindings[0].transform, ValueTransform::Identity);
        assert_eq!(profile.capabilities(), vec!["power".to_string()]);
        assert_eq!(
            profile.bindings[1].transform,
            ValueTransform::Number {
                min: Some(0.0),
                max: Some(100.0),
                integer: true
            }
        );
        // 序列化再反序列化保持一致
        let text = serde_json::to_string(&profile).unwrap();
        let back: DeviceProfile = serde_json::from_str(&text).unwrap();
        assert_eq!(back, profile);
    }

    #[test]
    fn profile_json_parses_all_transform_kinds() {
        let text = r#"{
            "model": "t",
            "urn": "urn:miot-spec-v2:device:light:0000A001:t:1",
            "type": "light",
            "subtype": "bulb",
            "name_hint": "测试灯",
            "bindings": [
                {"capability":"power","property":"on","siid":2,"piid":1,"writable":true,"transform":{"kind":"bool","invert":true}},
                {"capability":"mode","property":"mode","siid":2,"piid":2,"writable":true,"transform":{"kind":"enum","map":[{"app":"white","device":0},{"app":"color","device":1}]}},
                {"capability":"brightness","property":"bri","siid":2,"piid":3,"writable":true,"transform":{"kind":"scale","device_min":1,"device_max":100,"app_min":0,"app_max":100}},
                {"property":"raw","siid":2,"piid":4}
            ]
        }"#;
        let profile: DeviceProfile = serde_json::from_str(text).unwrap();
        assert_eq!(profile.device_type, Some(DeviceType::Light));
        assert_eq!(
            profile.bindings[0].transform,
            ValueTransform::Bool { invert: true }
        );
        assert!(matches!(
            profile.bindings[1].transform,
            ValueTransform::Enum { .. }
        ));
        assert_eq!(
            profile.bindings[2].transform,
            ValueTransform::Scale {
                device_min: 1.0,
                device_max: 100.0,
                app_min: 0.0,
                app_max: 100.0,
                round: true,
            }
        );
        assert_eq!(profile.bindings[3].transform, ValueTransform::Identity);
    }

    #[test]
    fn profile_json_rejects_missing_required_fields() {
        assert!(serde_json::from_str::<DeviceProfile>(r#"{"bindings":[]}"#).is_err());
        // bindings 可省略（默认空），但 model 必填
        let minimal: DeviceProfile = serde_json::from_str(r#"{"model":"x"}"#).unwrap();
        assert_eq!(minimal.model, "x");
        assert!(minimal.bindings.is_empty());
        assert!(minimal.capabilities().is_empty());
        // 绑定缺 siid
        assert!(serde_json::from_str::<DeviceProfile>(
            r#"{"model":"x","bindings":[{"property":"on","piid":1}]}"#
        )
        .is_err());
    }

    #[test]
    fn bool_transform_and_invert() {
        let t = ValueTransform::Bool { invert: false };
        assert_eq!(t.to_device(&json!(true)).unwrap(), json!(true));
        assert_eq!(t.to_app(&json!(false)).unwrap(), json!(false));
        assert!(t.to_device(&json!(1)).is_err());
        assert!(t.to_device(&json!("true")).is_err());

        let inv = ValueTransform::Bool { invert: true };
        assert_eq!(inv.to_app(&json!(true)).unwrap(), json!(false)); // 接触 → 未开
        assert_eq!(inv.to_app(&json!(false)).unwrap(), json!(true)); // 分离 → 打开
        assert_eq!(inv.to_device(&json!(true)).unwrap(), json!(false));
        // 宽松接受 0/1
        assert_eq!(inv.to_app(&json!(0)).unwrap(), json!(true));
        assert!(inv.to_app(&json!(2)).is_err());
    }

    #[test]
    fn number_transform_range_and_integer() {
        let t = ValueTransform::Number {
            min: Some(0.0),
            max: Some(100.0),
            integer: true,
        };
        assert_eq!(t.to_device(&json!(42)).unwrap(), json!(42));
        assert_eq!(t.to_app(&json!(100.0)).unwrap(), json!(100));
        assert!(t.to_device(&json!(101)).is_err());
        assert!(t.to_device(&json!(-1)).is_err());
        assert!(t.to_device(&json!(1.5)).is_err());
        assert!(t.to_device(&json!("50")).is_err());
        assert!(t.to_device(&json!(null)).is_err());
        let open = ValueTransform::Number {
            min: None,
            max: None,
            integer: false,
        };
        assert_eq!(open.to_app(&json!(23.5)).unwrap(), json!(23.5));
    }

    #[test]
    fn scale_lamp_brightness_percent() {
        let t = ValueTransform::Scale {
            device_min: 1.0,
            device_max: 100.0,
            app_min: 0.0,
            app_max: 100.0,
            round: true,
        };
        assert_eq!(t.to_device(&json!(0)).unwrap(), json!(1));
        assert_eq!(t.to_device(&json!(100)).unwrap(), json!(100));
        assert_eq!(t.to_device(&json!(50)).unwrap(), json!(51)); // 1 + 0.5*99 = 50.5 → 51
        assert_eq!(t.to_device(&json!(99)).unwrap(), json!(99)); // 1 + 0.99*99 = 99.01 → 99
        assert!(t.to_device(&json!(101)).is_err());
        assert!(t.to_device(&json!(-1)).is_err());
        assert!(t.to_device(&json!("50")).is_err());

        // 反向：设备值 → 百分比
        assert_eq!(t.to_app(&json!(1)).unwrap(), json!(0));
        assert_eq!(t.to_app(&json!(100)).unwrap(), json!(100));
        assert_eq!(t.to_app(&json!(51)).unwrap(), json!(51)); // 50/99*100 = 50.505 → 51
        assert!(t.to_app(&json!(0)).is_err());
        assert!(t.to_app(&json!(101)).is_err());
    }

    #[test]
    fn scale_color_temp_identity_kelvin() {
        let t = ValueTransform::Scale {
            device_min: 2700.0,
            device_max: 6500.0,
            app_min: 2700.0,
            app_max: 6500.0,
            round: true,
        };
        assert_eq!(t.to_device(&json!(4000)).unwrap(), json!(4000));
        assert_eq!(t.to_app(&json!(2700)).unwrap(), json!(2700));
        assert_eq!(t.to_app(&json!(6500)).unwrap(), json!(6500));
        assert!(t.to_device(&json!(2000)).is_err());
        assert!(t.to_device(&json!(7000)).is_err());
    }

    #[test]
    fn scale_non_identity_and_fractional() {
        // app 0..10 → device 0..100
        let t = ValueTransform::Scale {
            device_min: 0.0,
            device_max: 100.0,
            app_min: 0.0,
            app_max: 10.0,
            round: true,
        };
        assert_eq!(t.to_device(&json!(3)).unwrap(), json!(30));
        assert_eq!(t.to_app(&json!(30)).unwrap(), json!(3));
        let frac = ValueTransform::Scale {
            device_min: 0.0,
            device_max: 1.0,
            app_min: 0.0,
            app_max: 10.0,
            round: false,
        };
        assert_eq!(frac.to_device(&json!(3)).unwrap(), json!(0.3));
        // 退化区间报错而不是除零
        let bad = ValueTransform::Scale {
            device_min: 1.0,
            device_max: 1.0,
            app_min: 0.0,
            app_max: 1.0,
            round: true,
        };
        assert!(bad.to_device(&json!(0.5)).is_err());
        assert!(bad.to_app(&json!(1.0)).is_err());
    }

    #[test]
    fn enum_transform_maps_both_ways() {
        let t = ValueTransform::Enum {
            map: vec![
                EnumPair {
                    app: json!("white"),
                    device: json!(0),
                },
                EnumPair {
                    app: json!("color"),
                    device: json!(1),
                },
            ],
        };
        assert_eq!(t.to_device(&json!("white")).unwrap(), json!(0));
        assert_eq!(t.to_app(&json!(1)).unwrap(), json!("color"));
        assert!(t.to_device(&json!("scene")).is_err());
        assert!(t.to_app(&json!(2)).is_err());
        assert!(ValueTransform::Enum { map: vec![] }
            .to_device(&json!(0))
            .is_err());
    }

    #[test]
    fn lamp_profile_bindings_match_spec() {
        let p = lamp();
        let power = p.binding_for_capability("power").unwrap();
        assert_eq!(
            (power.siid, power.piid, power.property.as_str()),
            (2, 1, "on")
        );
        let bri = p.binding_for_capability("brightness").unwrap();
        assert_eq!((bri.siid, bri.piid, bri.property.as_str()), (2, 2, "bri"));
        let ct = p.binding_for_capability("color_temp").unwrap();
        assert_eq!((ct.siid, ct.piid, ct.property.as_str()), (2, 3, "ct"));
        assert!(p.binding_for_capability("mode").is_none());
        assert!(p.binding_for_device_property(2, 3).is_some());
        assert!(p.binding_for_device_property(9, 9).is_none());
        assert_eq!(p.binding_for_property("ct").unwrap().piid, 3);
    }

    #[test]
    fn door_profile_transforms() {
        let profiles = builtin_profiles();
        let door = profiles
            .iter()
            .find(|p| p.model == "bull.magnet.yf01")
            .unwrap();
        let open = door.binding_for_property("open").unwrap();
        assert_eq!(open.transform.to_app(&json!(true)).unwrap(), json!(false));
        assert_eq!(open.transform.to_app(&json!(false)).unwrap(), json!(true));
        let battery = door.binding_for_property("battery").unwrap();
        assert_eq!(battery.transform.to_app(&json!(87)).unwrap(), json!(87));
        assert!(battery.transform.to_app(&json!(120)).is_err());
        // 只读属性不是能力
        assert!(door.binding_for_capability("open").is_none());
    }

    #[test]
    fn json_number_vs_float_enum_equality() {
        let t = ValueTransform::Enum {
            map: vec![EnumPair {
                app: json!(1),
                device: json!("one"),
            }],
        };
        assert_eq!(t.to_device(&json!(1.0)).unwrap(), json!("one"));
    }
}
