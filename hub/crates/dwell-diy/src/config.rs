//! 自研设备的配对配置、校验与对外视图。

use dwell_core::model::DeviceType;
use serde::{Deserialize, Serialize};

use crate::error::DiyError;
use crate::protocol::{default_port, default_proto, PROTO_HTTP, PROTO_MQTT};

/// 配对 token 在 store secrets 里的键名。
pub fn token_secret_name(device_id: &str) -> String {
    format!("diy.token.{device_id}")
}

/// 一台已配对自研设备的持久化配置（token 单独存 secrets，不写进 settings）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DiyDeviceConfig {
    /// 设备原生 ID（来自 `GET /api/v1/info` 的 `device_id`）。
    pub device_id: String,
    /// 局域网 IP 或主机名（不带 scheme / 端口）。
    pub host: String,
    /// HTTP 端口。
    #[serde(default = "default_port")]
    pub port: u16,
    /// 用户填写的名称（空则用设备自报名称）。
    #[serde(default)]
    pub name: String,
    /// 配对表单选择的品类（覆盖设备自报 `type`；空则用设备自报）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kind: Option<String>,
    /// 房间名（由 Hub 解析/创建对应房间后回填 `room_id`）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub room_name: Option<String>,
    /// 房间 ID（中枢内部房间）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub room_id: Option<String>,
    /// 芯片型号备注（`esp32` / `esp8266` / `esp32-c3` …）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub chip: Option<String>,
    /// 协议标识（`diy-http` 或 `diy-mqtt`）；当前适配器一律通过 HTTP 轮询，MQTT 字段仅作配置保留。
    #[serde(default = "default_proto")]
    pub proto: String,
    /// 可选 MQTT 主题配置（保留字段，当前不参与通信）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mqtt_topic: Option<String>,
    /// 配对时间（Unix 毫秒）。
    #[serde(default)]
    pub added_at: i64,
}

impl DiyDeviceConfig {
    /// 校验并规范化 endpoint 字段（host / port / name / kind / proto）。
    pub fn normalize(&mut self) -> Result<(), DiyError> {
        self.host = normalize_host(&self.host)?;
        validate_port(self.port)?;
        self.name = self.name.trim().to_string();
        if self.name.chars().count() > 48 {
            return Err(DiyError::Invalid("设备名称最多 48 个字符".to_string()));
        }
        self.kind = self
            .kind
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        if let Some(k) = &self.kind {
            if crate::protocol::parse_device_type(k).is_none() {
                return Err(DiyError::Invalid(format!(
                    "不支持的类型「{k}」，可选：switch / plug / light / sensor / curtain / ac / water_heater"
                )));
            }
        }
        self.room_name = self
            .room_name
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        if let Some(r) = &self.room_name {
            if r.chars().count() > 40 {
                return Err(DiyError::Invalid("房间名称最多 40 个字符".to_string()));
            }
        }
        self.chip = self
            .chip
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        let proto = self.proto.trim().to_ascii_lowercase();
        self.proto = match proto.as_str() {
            "" | PROTO_HTTP | "http" => PROTO_HTTP.to_string(),
            PROTO_MQTT | "mqtt" => PROTO_MQTT.to_string(),
            other => {
                return Err(DiyError::Invalid(format!(
                    "不支持的协议「{other}」，仅支持 diy-http / diy-mqtt"
                )))
            }
        };
        self.mqtt_topic = self
            .mqtt_topic
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        Ok(())
    }
}

/// 校验并规范化设备地址：允许用户粘贴 `http://ip` 或带尾部 `/`；拒绝 scheme 以外的路径/空白。
pub fn normalize_host(raw: &str) -> Result<String, DiyError> {
    let mut h = raw.trim();
    if let Some(rest) = h.strip_prefix("https://") {
        let _ = rest;
        return Err(DiyError::Invalid(
            "自研设备只支持 HTTP 局域网直连，请填写设备 IP（如 192.168.1.50）".to_string(),
        ));
    }
    if let Some(rest) = h.strip_prefix("http://") {
        h = rest;
    }
    let h = h.trim().trim_end_matches('/');
    if h.is_empty() {
        return Err(DiyError::Invalid("设备 IP / 主机名不能为空".to_string()));
    }
    if h.len() > 253 {
        return Err(DiyError::Invalid("设备 IP / 主机名过长".to_string()));
    }
    if h.chars().any(|c| c.is_whitespace() || c.is_control()) || h.contains(['/', '?', '#', '@']) {
        return Err(DiyError::Invalid(format!(
            "设备地址「{raw}」无效：只填写 IP 或主机名，端口填在端口栏"
        )));
    }
    // 单个冒号且后缀是纯数字：用户把端口写进了地址栏（IPv6 有多个冒号，不受影响）
    if h.matches(':').count() == 1 {
        let (_, suffix) = h.split_once(':').unwrap_or((h, ""));
        if !suffix.is_empty() && suffix.chars().all(|c| c.is_ascii_digit()) {
            return Err(DiyError::Invalid(
                "请不要把端口写在 IP 里，端口请填在端口栏".to_string(),
            ));
        }
    }
    Ok(h.to_string())
}

/// 校验端口。
pub fn validate_port(port: u16) -> Result<(), DiyError> {
    if port == 0 {
        return Err(DiyError::Invalid(
            "端口必须在 1–65535 之间（默认 80）".to_string(),
        ));
    }
    Ok(())
}

/// 校验并规范化配对 token：1–128 个可见 ASCII 字符（不含空格）。
pub fn normalize_token(raw: &str) -> Result<String, DiyError> {
    let token = raw.trim();
    if token.is_empty() {
        return Err(DiyError::Invalid("配对 token 不能为空".to_string()));
    }
    if token.len() > 128 {
        return Err(DiyError::Invalid("配对 token 最多 128 个字符".to_string()));
    }
    if !token.chars().all(|c| ('!'..='~').contains(&c)) {
        return Err(DiyError::Invalid(
            "配对 token 只能包含可见 ASCII 字符（不能有空格或中文）".to_string(),
        ));
    }
    Ok(token.to_string())
}

/// 设备对外视图（REST 响应与前端列表使用，不含 token）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DiyDeviceView {
    /// 中枢影子设备 ID（`esp32:<device_id>`）。
    pub id: String,
    /// 设备原生 ID。
    pub device_id: String,
    /// 展示名。
    pub name: String,
    /// 设备 IP / 主机名。
    pub host: String,
    /// HTTP 端口。
    pub port: u16,
    /// 中枢设备品类。
    #[serde(rename = "type")]
    pub device_type: DeviceType,
    /// 品类字符串（switch / light / sensor …）。
    pub kind: String,
    /// 设备型号。
    pub model: Option<String>,
    /// 固件版本。
    pub firmware: Option<String>,
    /// 芯片备注。
    pub chip: Option<String>,
    /// 协议标识。
    pub proto: String,
    /// MQTT 主题配置（保留）。
    pub mqtt_topic: Option<String>,
    /// 房间 ID。
    pub room_id: Option<String>,
    /// 房间名。
    pub room_name: Option<String>,
    /// 能力清单（`power` / `brightness` / `metering` …）。
    pub capabilities: Vec<String>,
    /// 属性声明。
    pub props: Vec<String>,
    /// 最近一次轮询是否在线。
    pub online: bool,
    /// 最近一次成功轮询时间。
    pub last_seen_at: Option<i64>,
    /// 最近一次失败原因（成功轮询后清空）。
    pub last_error: Option<String>,
    /// 配对时间。
    pub added_at: i64,
    /// 是否已保存 token。
    pub has_token: bool,
}

/// 配对请求体（`POST /api/v1/diy/devices`）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct DiyPairRequest {
    /// 设备名称（空则用设备自报名称）。
    #[serde(default)]
    pub name: String,
    /// 设备 IP / 主机名。
    pub host: String,
    /// HTTP 端口（缺省 80）。
    #[serde(default = "default_port")]
    pub port: u16,
    /// 配对 token（固件里配置的 Bearer token）。
    pub token: String,
    /// 房间名（空则不分配房间）。
    #[serde(default)]
    pub room_name: Option<String>,
    /// 品类（switch / plug / light / sensor / curtain / ac / water_heater；空则用设备自报类型）。
    #[serde(default)]
    pub kind: Option<String>,
    /// 芯片备注（esp32 / esp8266 …）。
    #[serde(default)]
    pub chip: Option<String>,
    /// 协议（diy-http 默认 / diy-mqtt 仅保留配置）。
    #[serde(default)]
    pub proto: Option<String>,
    /// MQTT 主题（保留配置）。
    #[serde(default)]
    pub mqtt_topic: Option<String>,
}
