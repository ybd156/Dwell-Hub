//! 栖居 IPC 摄像头接入子系统：ONVIF / RTSP / GB/T 28181（国标）。
//!
//! 能力：
//! - 设备发现：ONVIF WS-Discovery（UDP 组播 239.255.255.250:3702）；
//! - 探测：ONVIF GetDeviceInformation / GetProfiles / GetStreamUri / GetSnapshotUri / PTZ；
//! - 抓图：ONVIF 快照地址（HTTP Basic / Digest 鉴权）；
//! - 实时预览：RTSP（TCP 交织，H.264 → fMP4）与 GB28181（SIP 注册 + INVITE + PS/RTP → fMP4）；
//! - 云台：ONVIF PTZ ContinuousMove / Stop / GotoHomePosition；
//! - GB28181 平台侧：内置 SIP 服务（UDP），负责 REGISTER 鉴权、Keepalive、Catalog 目录、INVITE/BYE。
//!
//! 暂不支持：H.265 的浏览器实时预览（会正常探测出编码与分辨率，但 `live=false`）、录像回放、
//! 云台预置位管理、对讲、移动侦测事件订阅。

pub mod auth;
pub mod gb28181;
pub mod h264;
pub mod manager;
pub mod mp4;
pub mod onvif;
pub mod ps;
pub mod rtsp;

use serde::{Deserialize, Serialize};

pub use manager::{CameraManager, GbPlatformInfo, TalkSession};

#[derive(Debug, thiserror::Error)]
pub enum CameraError {
    #[error("未找到摄像头 {0}")]
    NotFound(String),
    #[error("配置无效：{0}")]
    Invalid(String),
    #[error("连接失败：{0}")]
    Connect(String),
    #[error("鉴权失败：{0}")]
    Auth(String),
    #[error("协议错误：{0}")]
    Protocol(String),
    #[error("不支持：{0}")]
    Unsupported(String),
    #[error("IO 错误：{0}")]
    Io(#[from] std::io::Error),
    #[error("IO 错误：{0}")]
    IoStr(String),
}

pub type Result<T> = std::result::Result<T, CameraError>;

/// 接入协议。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Protocol {
    /// ONVIF：自动探测设备信息、取流地址与抓图地址（底层仍是 RTSP）。
    Onvif,
    /// 直接填写 RTSP 地址。
    Rtsp,
    /// GB/T 28181：设备主动注册到本中枢内置的 SIP 服务。
    Gb28181,
}

impl Protocol {
    pub fn as_str(&self) -> &'static str {
        match self {
            Protocol::Onvif => "onvif",
            Protocol::Rtsp => "rtsp",
            Protocol::Gb28181 => "gb28181",
        }
    }
    pub fn parse(s: &str) -> Result<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "onvif" => Ok(Protocol::Onvif),
            "rtsp" => Ok(Protocol::Rtsp),
            "gb28181" | "gb" | "gb/t28181" | "国标" => Ok(Protocol::Gb28181),
            other => Err(CameraError::Invalid(format!(
                "不支持的协议 `{other}`（可选 onvif / rtsp / gb28181）"
            ))),
        }
    }
}

impl<'de> Deserialize<'de> for Protocol {
    /// 反序列化时接受别名：`GB/T28181`、`gb`、`国标` 等都归一为 `Gb28181`。
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> std::result::Result<Self, D::Error> {
        let s = String::deserialize(d)?;
        Protocol::parse(&s).map_err(serde::de::Error::custom)
    }
}

/// GB/T 28181 设备参数。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GbConfig {
    /// 设备（IPC / NVR）国标编码，也是 SIP REGISTER 的用户名，20 位数字。
    pub device_id: String,
    /// 设备注册密码（与设备本地配置的 SIP 密码一致）。
    pub password: String,
    /// 10 位域编码；缺省取 `device_id` 前 10 位。
    #[serde(default)]
    pub domain: Option<String>,
    /// 视频通道编码；缺省等于 `device_id`（IPC 单通道）；NVR 填通道国标编码。
    #[serde(default)]
    pub channel_id: Option<String>,
    /// 本机（中枢）对设备可达的 IP；缺省按路由自动探测。
    #[serde(default)]
    pub local_ip: Option<String>,
    /// 内置 SIP 服务监听端口，缺省 5060。
    #[serde(default)]
    pub local_sip_port: Option<u16>,
    /// 收流 RTP 端口（偶数），缺省自动分配。
    #[serde(default)]
    pub local_rtp_port: Option<u16>,
}

impl GbConfig {
    pub fn effective_domain(&self) -> String {
        match &self.domain {
            Some(d) if !d.trim().is_empty() => d.trim().to_string(),
            _ => self.device_id.chars().take(10).collect(),
        }
    }
    pub fn effective_channel(&self) -> String {
        match &self.channel_id {
            Some(c) if !c.trim().is_empty() => c.trim().to_string(),
            _ => self.device_id.clone(),
        }
    }
}

/// 一台摄像头的配置（持久化单元）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CameraConfig {
    /// 留空则由中枢自动生成（`cam-xxxxxxxx`）
    #[serde(default)]
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub room_name: Option<String>,
    pub protocol: Protocol,
    /// ONVIF 主机（IP 或域名）。
    #[serde(default)]
    pub host: Option<String>,
    /// ONVIF 端口，缺省 80。
    #[serde(default)]
    pub port: Option<u16>,
    #[serde(default)]
    pub username: Option<String>,
    #[serde(default)]
    pub password: Option<String>,
    /// ONVIF 设备服务路径，缺省 `/onvif/device_service`。
    #[serde(default)]
    pub onvif_path: Option<String>,
    /// RTSP 地址（`rtsp://[user:pass@]host:554/...`）。ONVIF 模式下可留空由设备返回。
    #[serde(default)]
    pub rtsp_url: Option<String>,
    /// 抓图地址，缺省由 ONVIF GetSnapshotUri 获取。
    #[serde(default)]
    pub snapshot_url: Option<String>,
    /// 指定 ONVIF 媒体配置（profile token），缺省自动选择分辨率最低的 H.264 子码流。
    #[serde(default)]
    pub profile_token: Option<String>,
    #[serde(default)]
    pub gb: Option<GbConfig>,
    /// 接入后自动录像（分段 fMP4 存中枢本地磁盘）。默认关闭。
    #[serde(default)]
    pub record: bool,
}

impl CameraConfig {
    pub fn validate(&self) -> Result<()> {
        if self.name.trim().is_empty() {
            return Err(CameraError::Invalid("摄像头名称不能为空".into()));
        }
        if self.port == Some(0) {
            return Err(CameraError::Invalid("端口必须在 1-65535 之间".into()));
        }
        if let Some(u) = self.snapshot_url.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            let lower = u.to_ascii_lowercase();
            if !lower.starts_with("http://") && !lower.starts_with("https://") {
                return Err(CameraError::Invalid(
                    "抓图地址需要以 http:// 或 https:// 开头".into(),
                ));
            }
        }
        match self.protocol {
            Protocol::Onvif => {
                if self.host.as_deref().map(|h| h.trim().is_empty()).unwrap_or(true) {
                    return Err(CameraError::Invalid("ONVIF 需要填写主机地址".into()));
                }
            }
            Protocol::Rtsp => {
                let url = self.rtsp_url.as_deref().unwrap_or("");
                if !url.to_ascii_lowercase().starts_with("rtsp://") {
                    return Err(CameraError::Invalid(
                        "RTSP 需要填写 rtsp:// 开头的取流地址".into(),
                    ));
                }
            }
            Protocol::Gb28181 => {
                let gb = self
                    .gb
                    .as_ref()
                    .ok_or_else(|| CameraError::Invalid("GB28181 缺少国标参数".into()))?;
                if gb.device_id.len() != 20 || !gb.device_id.chars().all(|c| c.is_ascii_digit()) {
                    return Err(CameraError::Invalid(
                        "国标设备编码必须是 20 位数字".into(),
                    ));
                }
                if gb.password.is_empty() {
                    return Err(CameraError::Invalid("国标注册密码不能为空".into()));
                }
                if let Some(ch) = &gb.channel_id {
                    if !ch.trim().is_empty()
                        && (ch.trim().len() != 20 || !ch.trim().chars().all(|c| c.is_ascii_digit()))
                    {
                        return Err(CameraError::Invalid(
                            "通道编码必须是 20 位数字".into(),
                        ));
                    }
                }
            }
        }
        Ok(())
    }
}

/// GB28181 目录下的一个视频通道。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct GbChannel {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub online: bool,
    #[serde(default)]
    pub manufacturer: Option<String>,
    #[serde(default)]
    pub model: Option<String>,
}

/// 一路可选码流（ONVIF 媒体配置）的对外视图。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct CameraProfileView {
    /// 媒体配置令牌（profile token），保存配置时作为 `profile_token` 回传
    pub token: String,
    #[serde(default)]
    pub name: String,
    /// `H.264` / `H.265` / `MJPEG` 等
    #[serde(default)]
    pub encoding: String,
    #[serde(default)]
    pub width: u32,
    #[serde(default)]
    pub height: u32,
    /// 形如 `1920×1080`
    #[serde(default)]
    pub resolution: Option<String>,
    #[serde(default)]
    pub fps: Option<f64>,
    #[serde(default)]
    pub bitrate_kbps: Option<u32>,
    /// 所属视频源（NVR 上每个通道一个视频源）
    #[serde(default)]
    pub source_token: Option<String>,
    /// 是否为该视频源的主码流（分辨率最高）
    #[serde(default)]
    pub main: bool,
    /// 是否为当前正在使用的码流
    #[serde(default)]
    pub current: bool,
}

/// 国标参数回显视图（不含注册密码）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct GbConfigView {
    pub device_id: String,
    #[serde(default)]
    pub domain: Option<String>,
    #[serde(default)]
    pub channel_id: Option<String>,
    #[serde(default)]
    pub local_ip: Option<String>,
    #[serde(default)]
    pub local_sip_port: Option<u16>,
    #[serde(default)]
    pub local_rtp_port: Option<u16>,
}

/// 摄像头对外视图（不含密码）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct CameraInfo {
    pub id: String,
    pub name: String,
    pub protocol: String,
    /// `online` / `offline` / `error`
    pub status: String,
    pub online: bool,
    #[serde(default)]
    pub host: Option<String>,
    #[serde(default)]
    pub port: Option<u16>,
    #[serde(default)]
    pub room_name: Option<String>,
    #[serde(default)]
    pub manufacturer: Option<String>,
    #[serde(default)]
    pub model: Option<String>,
    #[serde(default)]
    pub firmware: Option<String>,
    /// `H.264` / `H.265` 等
    #[serde(default)]
    pub codec: Option<String>,
    /// 形如 `1920×1080`
    #[serde(default)]
    pub resolution: Option<String>,
    #[serde(default)]
    pub fps: Option<f64>,
    #[serde(default)]
    pub bitrate_kbps: Option<u32>,
    /// 是否支持云台控制
    pub ptz: bool,
    /// 是否支持浏览器实时预览（H.264 + fMP4）
    pub live: bool,
    /// 是否有可用的 HTTP 抓图地址
    pub snapshot: bool,
    #[serde(default)]
    pub last_error: Option<String>,
    /// 最近一次成功通信的 Unix 时间戳（秒）
    #[serde(default)]
    pub last_seen: Option<i64>,
    /// GB28181 设备编码
    #[serde(default)]
    pub gb_device_id: Option<String>,
    /// 多路通道：国标目录通道（NVR 多路）或 ONVIF 按视频源分组后的通道（NVR 多路）
    #[serde(default)]
    pub channels: Vec<GbChannel>,
    /// 是否支持云台预置位（ONVIF）
    #[serde(default)]
    pub presets: bool,
    /// 是否支持语音对讲（SDP 带音频回传通道 backchannel）
    #[serde(default)]
    pub talk: bool,
    /// 实时预览是否经 ffmpeg 转码（H.265 → H.264）
    #[serde(default)]
    pub transcoding: bool,
    /// 是否正在录像
    #[serde(default)]
    pub recording: bool,
    /// 可用码流列表（ONVIF 媒体配置；主码流/子码流由 `main` 标出）
    #[serde(default)]
    pub profiles: Vec<CameraProfileView>,
    /// 当前使用的码流 token（ONVIF；离线时可能是配置里的 `main`/`sub`/`auto` 或指定 token）
    #[serde(default)]
    pub profile_token: Option<String>,
    /// 接入后自动录像（配置项回显）
    #[serde(default)]
    pub record: bool,
    /// 抓图地址（配置项或设备返回，密码已脱敏）
    #[serde(default)]
    pub snapshot_url: Option<String>,
    /// RTSP 取流地址（配置项，密码已脱敏）
    #[serde(default)]
    pub rtsp_url: Option<String>,
    /// ONVIF 设备服务路径（配置项回显）
    #[serde(default)]
    pub onvif_path: Option<String>,
    /// ONVIF 用户名（配置项回显，用于编辑表单预填；密码永不出现在视图中）
    #[serde(default)]
    pub username: Option<String>,
    /// 国标参数回显（不含注册密码）
    #[serde(default)]
    pub gb: Option<GbConfigView>,
}

impl CameraInfo {
    /// 把配置里用于回显的字段写入视图（密码不出现在视图中；URL 中的密码脱敏为 `***`）。
    pub fn apply_config_view(&mut self, cfg: &CameraConfig) {
        self.record = cfg.record;
        self.username = cfg
            .username
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        self.gb = cfg.gb.as_ref().map(|g| GbConfigView {
            device_id: g.device_id.clone(),
            domain: g.domain.clone().filter(|s| !s.trim().is_empty()),
            channel_id: g.channel_id.clone().filter(|s| !s.trim().is_empty()),
            local_ip: g.local_ip.clone().filter(|s| !s.trim().is_empty()),
            local_sip_port: g.local_sip_port,
            local_rtp_port: g.local_rtp_port,
        });
        self.onvif_path = cfg
            .onvif_path
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        self.snapshot_url = cfg
            .snapshot_url
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(redact_url_password);
        self.rtsp_url = cfg
            .rtsp_url
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(redact_url_password);
        if self.profile_token.as_deref().map(str::trim).unwrap_or("").is_empty() {
            self.profile_token = cfg
                .profile_token
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string);
        }
    }
}

/// 把 URL 里的密码替换为 `***`，避免对外视图泄露凭据。
/// 例：`rtsp://admin:secret@192.168.1.10:554/live` → `rtsp://admin:***@192.168.1.10:554/live`。
pub fn redact_url_password(raw: &str) -> String {
    let Some(scheme_end) = raw.find("://") else {
        return raw.to_string();
    };
    let auth_start = scheme_end + 3;
    let rest = &raw[auth_start..];
    let auth_end_rel = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let authority = &rest[..auth_end_rel];
    let Some(at) = authority.rfind('@') else {
        return raw.to_string();
    };
    let userinfo = &authority[..at];
    let Some(colon) = userinfo.find(':') else {
        return raw.to_string();
    };
    let user = &userinfo[..colon];
    format!("{}{}:{}@{}", &raw[..auth_start], user, "***", &rest[at + 1..])
}

/// 云台预置位。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PtzPreset {
    pub token: String,
    pub name: String,
}

/// 一段录像（fMP4 文件：`ftyp+moov` 初始化段后接若干 `moof+mdat`）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RecordingSegment {
    /// 文件名（不含扩展名），同时作为下载/回放的路径参数
    pub id: String,
    pub camera_id: String,
    pub camera_name: String,
    #[serde(default)]
    pub channel: Option<String>,
    /// 开始时间（Unix 毫秒）
    pub started_at: i64,
    /// 结束时间（Unix 毫秒）
    pub ended_at: i64,
    pub duration_ms: u64,
    pub size_bytes: u64,
    #[serde(default)]
    pub codec: Option<String>,
    #[serde(default)]
    pub width: u32,
    #[serde(default)]
    pub height: u32,
}

/// 摄像头事件类型。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum CameraEventKind {
    Motion,
}

/// 摄像头主动上报的事件（ONVIF PullPoint 移动侦测 / 国标报警通知）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CameraEvent {
    pub camera_id: String,
    pub camera_name: String,
    #[serde(default)]
    pub room_name: Option<String>,
    pub kind: CameraEventKind,
    /// 事件当前是“发生”还是“结束”
    pub active: bool,
    #[serde(default)]
    pub channel: Option<String>,
    /// Unix 毫秒
    pub ts: i64,
}

/// 云台指令。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PtzCommand {
    Up,
    Down,
    Left,
    Right,
    ZoomIn,
    ZoomOut,
    Stop,
    Home,
}

impl PtzCommand {
    pub fn parse(s: &str) -> Result<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "up" => Ok(PtzCommand::Up),
            "down" => Ok(PtzCommand::Down),
            "left" => Ok(PtzCommand::Left),
            "right" => Ok(PtzCommand::Right),
            "zoomin" | "zoom_in" | "zoom-in" => Ok(PtzCommand::ZoomIn),
            "zoomout" | "zoom_out" | "zoom-out" => Ok(PtzCommand::ZoomOut),
            "stop" => Ok(PtzCommand::Stop),
            "home" => Ok(PtzCommand::Home),
            other => Err(CameraError::Invalid(format!("未知的云台指令 `{other}`"))),
        }
    }
}

/// WS-Discovery 发现的设备。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct DiscoveredCamera {
    pub ip: String,
    pub xaddr: String,
    #[serde(default)]
    pub types: String,
    #[serde(default)]
    pub scopes: String,
}

/// 实时预览消息。
#[derive(Debug, Clone)]
pub enum LiveMsg {
    /// 初始化段：codec 字符串 + `ftyp+moov`。
    Init {
        codec: String,
        width: u32,
        height: u32,
        data: Vec<u8>,
    },
    /// 媒体分片：`moof+mdat`，每个分片都以关键帧开始。
    Fragment { data: Vec<u8>, keyframe: bool },
    /// 已封装好的 fMP4 字节块（ffmpeg 转码输出的原始 `ftyp+moov` / `moof+mdat`）。
    Bytes(Vec<u8>),
}

/// 实时预览订阅句柄。
pub struct LiveSubscription {
    /// 订阅时已经可用的初始化段（若流已就绪）。
    pub init: Option<LiveMsg>,
    pub rx: tokio::sync::broadcast::Receiver<LiveMsg>,
}

/// 当前 Unix 毫秒时间戳。
pub fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}
