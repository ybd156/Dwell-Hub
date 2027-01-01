//! 统一物模型：设备、属性、指令与回执。

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

/// 设备全局唯一 ID。约定格式 `<eco>:<适配器原生 ID>`，例如 `mijia:1234567890`、
/// `midea:000000P0000000...`、`gree:<mac>`。适配器负责生成并在自身生命周期内保持稳定。
pub type DeviceId = String;

/// 属性键（与前端原型 `data.js` 的属性名一致）。
pub mod prop {
    pub const ON: &str = "on";
    pub const BRI: &str = "bri";
    pub const CT: &str = "ct";
    pub const TARGET: &str = "target";
    pub const MODE: &str = "mode";
    pub const FAN: &str = "fan";
    pub const SWING: &str = "swing";
    pub const INDOOR: &str = "indoor";
    pub const OPEN: &str = "open";
    pub const BATTERY: &str = "battery";
    pub const TEMP: &str = "temp";
    pub const HUM: &str = "hum";
    /// 热水器：是否正在加热。
    pub const HEATING: &str = "heating";
    /// 热水器：当前水温（℃）。
    pub const WATER_TEMP: &str = "water_temp";
    /// 热水器：剩余加热分钟数（0 表示未在加热）。
    pub const REMAIN_MIN: &str = "remain_min";
    /// 空调：当前运行功率（W），设备不支持时缺省。
    pub const POWER_W: &str = "power_w";
}

/// 指令能力键。大部分与属性键同名；`power` 对应属性 `on`。
pub mod cap {
    pub const POWER: &str = "power";
    pub const BRIGHTNESS: &str = "brightness";
    pub const COLOR_TEMP: &str = "color_temp";
    pub const TARGET_TEMP: &str = "target_temp";
    pub const MODE: &str = "mode";
    pub const FAN_SPEED: &str = "fan_speed";
    pub const SWING: &str = "swing";
    pub const POSITION: &str = "position";
}

/// 生态标识。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Eco {
    Mijia,
    Midea,
    Gree,
    Tuya,
    Mercury,
    Esp32,
}

impl Eco {
    pub fn as_str(&self) -> &'static str {
        match self {
            Eco::Mijia => "mijia",
            Eco::Midea => "midea",
            Eco::Gree => "gree",
            Eco::Tuya => "tuya",
            Eco::Mercury => "mercury",
            Eco::Esp32 => "esp32",
        }
    }

    /// 中文展示名。
    pub fn label(&self) -> &'static str {
        match self {
            Eco::Mijia => "米家",
            Eco::Midea => "美的美居",
            Eco::Gree => "格力",
            Eco::Tuya => "涂鸦智能",
            Eco::Mercury => "水星安防",
            Eco::Esp32 => "ESP32 自研",
        }
    }
}

/// 设备品类，决定默认 UI 面板。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DeviceType {
    Light,
    Ac,
    WaterHeater,
    Sensor,
    Switch,
    Plug,
    Curtain,
    Camera,
    Nvr,
}

/// 统一设备对象（影子条目）。`capabilities` 是能力键列表，`properties` 是当前属性快照。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Device {
    pub id: DeviceId,
    #[serde(default)]
    pub home_id: String,
    #[serde(default)]
    pub room_id: Option<String>,
    /// 房间名称（云端返回，供前端按真实房间分组展示）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub room_name: Option<String>,
    pub name: String,
    #[serde(rename = "type")]
    pub device_type: DeviceType,
    /// 传感器等品类的细分子类：`door` / `th` / `smoke` / `gas` / `leak`。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subtype: Option<String>,
    pub eco: Eco,
    /// 接入协议标识：`mips` / `m-smart` / `gree-udp` / `mqtt`。
    #[serde(default)]
    pub proto: String,
    #[serde(default)]
    pub model: Option<String>,
    #[serde(default)]
    pub firmware: Option<String>,
    /// 设备自身的局域网 IP（仅直连设备，如美的、格力）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ip: Option<String>,
    /// 代理接入的网关地址（如米家中枢网关）：设备没有可直连 IP 时给出，由网关代为收发。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gateway_ip: Option<String>,
    #[serde(default)]
    pub online: bool,
    #[serde(default)]
    pub capabilities: Vec<String>,
    #[serde(default)]
    pub properties: Map<String, Value>,
    /// 最近一次状态更新时间（Unix 毫秒）。
    #[serde(default)]
    pub updated_at: i64,
}

impl Device {
    /// 构造一台在线设备的最小骨架；适配器按需补充 capabilities / properties / model。
    pub fn new(
        id: impl Into<String>,
        name: impl Into<String>,
        device_type: DeviceType,
        eco: Eco,
        proto: impl Into<String>,
    ) -> Self {
        Self {
            id: id.into(),
            home_id: String::new(),
            room_id: None,
            room_name: None,
            name: name.into(),
            device_type,
            subtype: None,
            eco,
            proto: proto.into(),
            model: None,
            firmware: None,
            ip: None,
            gateway_ip: None,
            online: true,
            capabilities: Vec::new(),
            properties: Map::new(),
            updated_at: 0,
        }
    }

    pub fn with_properties(
        mut self,
        props: impl IntoIterator<Item = (&'static str, Value)>,
    ) -> Self {
        for (k, v) in props {
            self.properties.insert(k.to_string(), v);
        }
        self
    }

    pub fn with_capabilities(mut self, caps: impl IntoIterator<Item = &'static str>) -> Self {
        self.capabilities = caps.into_iter().map(str::to_string).collect();
        self
    }
}

/// 设备状态增量。`properties` 只包含发生变化的键。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PropertyPatch {
    pub device_id: DeviceId,
    pub properties: Map<String, Value>,
    /// 设备上报或 Hub 观察到的 Unix 毫秒时间。
    pub ts: i64,
    /// 来源标记：`mips` / `m-smart` / `gree-udp` / `mqtt` / `optimistic`，用于去重与防循环。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
}

impl PropertyPatch {
    pub fn new(device_id: impl Into<String>, ts: i64) -> Self {
        Self {
            device_id: device_id.into(),
            properties: Map::new(),
            ts,
            source: None,
        }
    }

    pub fn set(mut self, key: &str, value: Value) -> Self {
        self.properties.insert(key.to_string(), value);
        self
    }

    pub fn source(mut self, source: impl Into<String>) -> Self {
        self.source = Some(source.into());
        self
    }
}

/// 统一控制指令（App → Hub → 适配器）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DeviceCommand {
    pub msg_id: String,
    pub device_id: DeviceId,
    /// 能力键，见 [`cap`]。
    pub capability: String,
    pub value: Value,
    pub ts: i64,
}

/// 指令结果码。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AckCode {
    Ok,
    Offline,
    Unsupported,
    Invalid,
    Timeout,
    NotConnected,
    AdapterError,
}

/// 指令回执。`ok=false` 时前端回滚乐观更新。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Ack {
    pub msg_id: String,
    pub device_id: DeviceId,
    pub ok: bool,
    pub code: AckCode,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
    pub ts: i64,
}

impl Ack {
    pub fn ok(cmd: &DeviceCommand, ts: i64) -> Self {
        Self {
            msg_id: cmd.msg_id.clone(),
            device_id: cmd.device_id.clone(),
            ok: true,
            code: AckCode::Ok,
            message: None,
            ts,
        }
    }

    pub fn err(cmd: &DeviceCommand, code: AckCode, message: impl Into<String>, ts: i64) -> Self {
        Self {
            msg_id: cmd.msg_id.clone(),
            device_id: cmd.device_id.clone(),
            ok: false,
            code,
            message: Some(message.into()),
            ts,
        }
    }
}

/// 适配器向 Hub 上报的事件。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum AdapterEvent {
    /// 发现或更新一台设备（元数据、能力清单；可携带初始属性）。
    DeviceUpsert { device: Device },
    /// 设备已从网关移除/解绑。
    DeviceRemoved { device_id: DeviceId },
    /// 属性变化（增量）。
    State(PropertyPatch),
    /// 在线状态变化。
    Online {
        device_id: DeviceId,
        online: bool,
        ts: i64,
    },
}

/// 判断属性键是否可写（只读传感属性不允许下发）。
pub fn is_writable_property(key: &str) -> bool {
    !matches!(
        key,
        prop::INDOOR
            | prop::OPEN
            | prop::BATTERY
            | prop::TEMP
            | prop::HUM
            | prop::HEATING
            | prop::WATER_TEMP
            | prop::REMAIN_MIN
            | prop::POWER_W
    )
}
