//! 后端契约：由 `dwelld` 实现，`dwell-api` 只依赖这个 trait。
//!
//! 这样 REST / WebSocket 层可以脱离真实适配器与守护进程独立测试（见 `tests/` 中的 `FakeBackend`）。

use async_trait::async_trait;
use dwell_core::app::{AppError, AppState, Automation, RunReport, Scene, SecurityMode};
use dwell_core::model::{Ack, Device, DeviceCommand};
use dwell_core::homes::HomesState;
use dwell_core::registry::{HomeInfo, HomeSnapshot, RegistryEvent};
use dwell_camera::{
    CameraConfig, CameraError, CameraEvent, CameraEventRecord, CameraInfo, DiscoveredCamera, EventFilter,
    GbPlatformInfo, LiveSubscription, NvrOverview, PtzCommand, PtzPreset, RecordingFilter, RecordingSegment,
    TalkSession,
};
use dwell_core::AdapterHealth;
use serde::{Deserialize, Serialize};
use tokio::sync::broadcast;

/// 云端账号下保存的一台设备（只读视图）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CloudDeviceView {
    pub device_id: String,
    pub name: String,
    #[serde(default)]
    pub model: Option<String>,
    pub kind: String,
    #[serde(default)]
    pub room_name: Option<String>,
    pub has_key: bool,
    pub connected: bool,
}

/// 已绑定生态账号的对外视图。**绝不包含**密码、token、设备 key。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AccountBindingView {
    /// `gree` / `midea` / `xiaomi`。
    pub ecosystem: String,
    /// 登录账号（手机号/邮箱；可按实现做部分脱敏）。
    pub account: String,
    /// 云区域（格力：cn/us/eu/...；美的：cn）。
    pub region: String,
    /// 绑定时间（Unix 毫秒）。
    pub bound_at: i64,
    /// 云端返回的设备总数。
    pub devices: usize,
    /// 当前已接入本地适配器的设备数。
    pub connected_devices: usize,
    /// `active`（已生效）或 `needs_setup`（已取到云端密钥，等待补全局域网信息）。
    pub status: String,
    /// 给用户的下一步说明。
    #[serde(default)]
    pub note: Option<String>,
    /// 是否支持自动续期（小米 OAuth 刷新令牌，或已开启「加密保存密码」的格力/美的）。
    #[serde(default)]
    pub renewable: bool,
    /// 是否已开启自动续期。
    #[serde(default)]
    pub auto_renew: bool,
    /// 当前访问令牌 / 证书到期时间（Unix 毫秒）；本地长期密钥为空。
    #[serde(default)]
    pub expires_at: Option<i64>,
    /// 最近一次成功续期时间（Unix 毫秒）。
    #[serde(default)]
    pub last_renewed_at: Option<i64>,
    /// 最近一次自动续期失败原因；成功后清空。
    #[serde(default)]
    pub renew_error: Option<String>,
    /// 绑定时从云端拉取并保存在本地的设备清单（含未接入本地适配器的设备）。
    #[serde(default)]
    pub cloud_devices: Vec<CloudDeviceView>,
}

/// 云端设备清单同步结果。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AccountSyncResult {
    /// 同步后的绑定视图（含最新 `cloud_devices`）。
    pub binding: AccountBindingView,
    /// 本次新增到绑定清单的云端设备数。
    pub added: usize,
    /// 同步后云端清单总设备数。
    pub total: usize,
    /// 给用户看的简短说明。
    pub message: String,
}

/// 启动 OAuth 授权请求。
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct OAuthStartRequest {
    /// 云区域，小米仅 `cn` 支持中枢本地控制；缺省 `cn`。
    #[serde(default)]
    pub region: Option<String>,
}

/// 小米 OAuth 授权启动结果。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OAuthStartView {
    pub flow_id: String,
    pub auth_url: String,
    pub state: String,
    /// 授权流程有效期（秒）。
    pub expires_in_secs: i64,
    /// 中枢是否已就绪局域网自动回调（监听 8123 并通过 mDNS 广播 homeassistant.local）。
    #[serde(default)]
    pub auto_callback: bool,
}

/// 小米 OAuth 回调完成请求。`code` 可直接填授权码，也可粘贴完整回调 URL；`state` 可选（回调路由会带）。
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct OAuthCompleteRequest {
    #[serde(default)]
    pub flow_id: Option<String>,
    #[serde(default)]
    pub code: Option<String>,
    #[serde(default)]
    pub state: Option<String>,
    /// 多家庭账号可选指定要接入的家庭 ID；缺省取第一个家庭。
    #[serde(default)]
    pub home_id: Option<String>,
    /// 小米中枢网关局域网 IP（可选；缺省用 mDNS 自动发现）。
    #[serde(default)]
    pub hub_ip: Option<String>,
}

/// 某台尚未接入的云端设备（等待用户补充 IP 或暂不支持）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PendingDevice {
    /// 生态内设备标识（格力为 MAC，美的为 applianceId）。
    pub device_id: String,
    pub name: String,
    /// `ac` / `water_heater` / `gas_water_heater` / `unknown`。
    pub kind: String,
    #[serde(default)]
    pub model: Option<String>,
    /// 为什么还没接入（例如“需要局域网 IP”）。
    pub reason: String,
}

/// 用户为某台设备手工指定的局域网地址。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeviceAddress {
    pub device_id: String,
    pub ip: String,
    #[serde(default)]
    pub port: Option<u16>,
}

/// 绑定请求。密码只用于本次云登录，不落盘、不回显。
#[derive(Debug, Clone, Deserialize)]
pub struct BindAccountRequest {
    pub ecosystem: String,
    pub account: String,
    pub password: String,
    #[serde(default)]
    pub region: Option<String>,
    /// 可选的局域网地址：美的设备必须提供；格力设备在 UDP 发现失败时可手工补。
    #[serde(default)]
    pub addresses: Vec<DeviceAddress>,
    /// 是否用本机加密 vault 保存密码以便自动续期（默认否；小米 OAuth 的刷新令牌总会加密保存）。
    #[serde(default)]
    pub auto_renew: bool,
}

/// 绑定结果。
#[derive(Debug, Clone, Serialize)]
pub struct BindAccountResult {
    pub binding: AccountBindingView,
    /// 本次新接入（已开始连接）的设备数。
    pub added_devices: usize,
    /// 还需要用户处理的设备（例如缺 IP）。
    #[serde(default)]
    pub pending_devices: Vec<PendingDevice>,
    #[serde(default)]
    pub warnings: Vec<String>,
}

/// 为已绑定账号下某台待接入设备补全局域网地址并立即接入（无需重新输入云账号密码）。
#[derive(Debug, Clone, Deserialize)]
pub struct AttachDeviceRequest {
    pub device_id: String,
    pub ip: String,
    #[serde(default)]
    pub port: Option<u16>,
}

/// 账号生态局域网发现请求。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AccountDiscoverRequest {
    /// 可选：额外扫描的 CIDR 或单 IP（如 `192.168.1.0/24`、`192.168.1.50`），逗号分隔多个；
    /// 留空时只扫描本机各网卡网段（WSL 下沿用 Windows 宿主网卡）。
    #[serde(default)]
    pub subnet: Option<String>,
    /// 扫描总超时（毫秒）；服务端默认 5000，上限 8000。
    #[serde(default)]
    pub timeout_ms: Option<u64>,
}

/// 局域网发现到的一台可绑定设备（格力/美的）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiscoveredAccountDevice {
    pub ip: String,
    pub port: u16,
    /// 格力为 12 位小写十六进制 MAC（无冒号）；美的为 12 位小写十六进制（有则返回）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mac: Option<String>,
    /// 与云端设备标识对应的 ID：格力为 MAC，美的为 applianceId / device_id。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub device_id: Option<String>,
    /// 设备广播名或可读名称。
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// `ac` / `water_heater` / `gas_water_heater` / `unknown`。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kind: Option<String>,
    /// 美的设备序列号。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sn: Option<String>,
    /// 美的设备类型字节（如 `0xac` 空调）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub device_type: Option<u8>,
    /// 美的 UDP 协议版本。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub udp_version: Option<u32>,
    /// 美的 udp_version >= 4：走证书/ECDH 新传输层，当前经典适配器无法直连。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub secure_transport: Option<bool>,
    /// 格力加密版本提示（`V1`/`V2`）；仅作绑定参考。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub encryption_hint: Option<String>,
}

/// 账号生态局域网发现结果。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AccountDiscoverResult {
    /// 扫描流程是否正常完成（没有发现设备时仍为 `true`）。
    pub ok: bool,
    #[serde(default)]
    pub list: Vec<DiscoveredAccountDevice>,
    /// 本次实际扫描的本机网段（CIDR）与用户指定目标（单 IP 记为 `/32`）。
    #[serde(default)]
    pub scanned: Vec<String>,
    /// 非致命提示（如未发现设备、WSL 宿主扫描回退等）。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub warnings: Vec<String>,
}

/// Hub 后端抽象。
///
/// 实现者需保证：
/// - `snapshot()` 与 `subscribe()` 来自同一份影子状态；
/// - `command()` 提交到适配器并等待真实回执，任何失败都映射为 `Ack`，**永不 panic**；
/// - `subscribe()` 的广播容量有限，消费过慢的订阅者会收到 `Lagged`（API 层会转成 `resync` 帧）。
#[async_trait]
pub trait HubBackend: Send + Sync + 'static {
    /// 当前全量快照（家庭信息、设备、序号、服务器时间）。
    fn snapshot(&self) -> HomeSnapshot;

    /// 订阅影子事件广播；每个 WebSocket 连接持有一个独立的接收端。
    fn subscribe(&self) -> broadcast::Receiver<RegistryEvent>;

    /// 各生态适配器的健康状态，供“生态接入”页展示。默认无适配器。
    fn adapters(&self) -> Vec<AdapterHealth> {
        Vec::new()
    }

    /// 提交指令并等待回执。失败以 `Ack { ok: false, code, .. }` 表达，不返回 `Err`、不 panic。
    async fn command(&self, cmd: DeviceCommand) -> Ack;

    /// 后端是否健康（供 `/health` 的 `backend_ok` 字段）。默认健康。
    fn ping(&self) -> bool {
        true
    }

    /// 是否为模拟后端（供 `/health` 的 `simulated` 字段）。默认是真实后端；
    /// 只有明确以 `--sim` 启动的实现才应返回 `true`，前端据此标注“模拟设备”。
    fn simulated(&self) -> bool {
        false
    }

    // ------------------------------------------------------------------
    // 多家庭：家庭列表、当前家庭与设备归属。
    // 默认实现按快照里的单个家庭工作，测试替身无需关心。
    // ------------------------------------------------------------------

    /// 家庭列表与当前家庭。
    async fn homes(&self) -> Result<HomesState, AppError> {
        let home = self.snapshot().home;
        Ok(HomesState::from_info(&home))
    }

    /// 创建家庭并返回新的家庭状态（不自动切换）。
    async fn create_home(&self, _name: String) -> Result<HomesState, AppError> {
        Err(AppError::Unsupported("backend does not support multiple homes".into()))
    }

    /// 家庭改名。
    async fn rename_home(&self, _id: &str, _name: String) -> Result<HomesState, AppError> {
        Err(AppError::Unsupported("backend does not support multiple homes".into()))
    }

    /// 删除家庭（禁止删除最后一个），同时清理其应用状态。
    async fn delete_home(&self, _id: &str) -> Result<HomesState, AppError> {
        Err(AppError::Unsupported("backend does not support multiple homes".into()))
    }

    /// 切换当前家庭。
    async fn select_home(&self, _id: &str) -> Result<HomesState, AppError> {
        Err(AppError::Unsupported("backend does not support multiple homes".into()))
    }

    /// 把设备分配到某家庭并持久化归属。
    async fn set_device_home(&self, _device_id: &str, _home_id: &str) -> Result<Device, AppError> {
        Err(AppError::Unsupported("backend does not support multiple homes".into()))
    }

    /// 当前家庭的 HomeInfo（供兼容/展示）。
    async fn current_home(&self) -> Result<HomeInfo, AppError> {
        Ok(self.snapshot().home)
    }

    // ------------------------------------------------------------------
    // 家居应用层：场景 / 自动化 / 安防 / 消息。
    // 默认实现返回空状态或“不支持”，这样只关心设备影子的后端无需实现它们。
    // ------------------------------------------------------------------

    /// 读取当前应用状态全量。
    async fn app_state(&self) -> Result<AppState, AppError> {
        Ok(AppState::empty())
    }

    /// 新建或覆盖一个场景（按 `scene.id`）。
    async fn save_scene(&self, _scene: Scene) -> Result<AppState, AppError> {
        Err(AppError::Unsupported(
            "backend does not support scenes".into(),
        ))
    }

    /// 删除场景。
    async fn delete_scene(&self, _id: &str) -> Result<AppState, AppError> {
        Err(AppError::Unsupported(
            "backend does not support scenes".into(),
        ))
    }

    /// 本地执行场景，返回逐设备结果。
    async fn run_scene(&self, _id: &str) -> Result<RunReport, AppError> {
        Err(AppError::Unsupported(
            "backend does not support scenes".into(),
        ))
    }

    /// 新建或覆盖一条自动化规则（按 `auto.id`）。
    async fn save_automation(&self, _auto: Automation) -> Result<AppState, AppError> {
        Err(AppError::Unsupported(
            "backend does not support automations".into(),
        ))
    }

    /// 删除自动化规则。
    async fn delete_automation(&self, _id: &str) -> Result<AppState, AppError> {
        Err(AppError::Unsupported(
            "backend does not support automations".into(),
        ))
    }

    /// 启用或停用自动化规则。
    async fn set_automation_enabled(
        &self,
        _id: &str,
        _enabled: bool,
    ) -> Result<AppState, AppError> {
        Err(AppError::Unsupported(
            "backend does not support automations".into(),
        ))
    }

    /// 切换安防模式。
    async fn set_security(&self, _mode: SecurityMode) -> Result<AppState, AppError> {
        Err(AppError::Unsupported(
            "backend does not support security".into(),
        ))
    }

    /// 标记消息已读：`id == None` 表示全部已读。
    async fn mark_messages_read(&self, _id: Option<String>) -> Result<AppState, AppError> {
        Err(AppError::Unsupported(
            "backend does not support messages".into(),
        ))
    }

    /// 清空消息。
    async fn clear_messages(&self) -> Result<AppState, AppError> {
        Err(AppError::Unsupported(
            "backend does not support messages".into(),
        ))
    }

    // ------------------------------------------------------------------
    // 账号绑定：把云账号下的设备凭据接入本地中枢。
    // 默认不支持；真实中枢（dwelld）覆盖实现，测试替身无需关心。
    // ------------------------------------------------------------------

    /// 列出已绑定账号（不含任何密钥）。
    async fn account_bindings(&self) -> Result<Vec<AccountBindingView>, AppError> {
        Ok(Vec::new())
    }

    /// 云登录并接入设备。密码不落盘；设备本地密钥加密保存在 vault。
    async fn bind_account(&self, _req: BindAccountRequest) -> Result<BindAccountResult, AppError> {
        Err(AppError::Unsupported(
            "backend does not support account binding".into(),
        ))
    }

    // ------------------------------------------------------------------
    // 首次配置引导 / 在线更新：默认已初始化、不支持更新，测试替身无需关心。
    // ------------------------------------------------------------------

    /// 首次配置引导状态。
    async fn setup_status(&self) -> Result<crate::SetupStatus, AppError> {
        Ok(crate::SetupStatus::default())
    }

    /// 完成首次配置引导（保存家庭信息、自动更新开关并写入完成标记）。
    async fn complete_setup(
        &self,
        _req: crate::SetupCompleteRequest,
    ) -> Result<crate::SetupStatus, AppError> {
        Err(AppError::Unsupported(
            "backend does not support setup wizard".into(),
        ))
    }

    /// 读取缓存的更新状态（不联网）。
    async fn update_status(&self) -> Result<crate::UpdateStatus, AppError> {
        Err(AppError::Unsupported("backend does not support updates".into()))
    }

    /// 立即联网检查新版本。
    async fn check_update(&self) -> Result<crate::UpdateStatus, AppError> {
        Err(AppError::Unsupported("backend does not support updates".into()))
    }

    /// 下载并应用已发现的新版本。
    async fn apply_update(&self) -> Result<crate::UpdateStatus, AppError> {
        Err(AppError::Unsupported("backend does not support updates".into()))
    }

    /// 开启/关闭自动更新，并可切换更新线路。
    async fn save_update_settings(
        &self,
        _auto_update: bool,
        _source: Option<String>,
    ) -> Result<crate::UpdateStatus, AppError> {
        Err(AppError::Unsupported("backend does not support updates".into()))
    }

    // ------------------------------------------------------------------
    // 成员访问策略（飞牛统一网关接入后的普通成员权限）。
    // ------------------------------------------------------------------

    /// 普通飞牛成员的访问策略；默认只读。
    fn member_policy(&self) -> crate::auth::MemberPolicy {
        crate::auth::MemberPolicy::Readonly
    }

    /// 保存普通成员访问策略（仅管理员可调用，由 API 层保证）。
    fn set_member_policy(&self, _policy: crate::auth::MemberPolicy) -> Result<(), AppError> {
        Err(AppError::Unsupported(
            "backend does not support member access policy".into(),
        ))
    }

    /// 启动生态 OAuth 授权（当前仅小米米家）。
    async fn start_account_oauth(&self, _req: OAuthStartRequest) -> Result<OAuthStartView, AppError> {
        Err(AppError::Unsupported(
            "backend does not support account oauth".into(),
        ))
    }

    /// 完成 OAuth 授权并接入设备。
    async fn complete_account_oauth(
        &self,
        _eco: &str,
        _req: OAuthCompleteRequest,
    ) -> Result<BindAccountResult, AppError> {
        Err(AppError::Unsupported(
            "backend does not support account oauth".into(),
        ))
    }

    /// 立即续期指定生态的绑定凭证。
    async fn renew_account(&self, _eco: &str) -> Result<AccountBindingView, AppError> {
        Err(AppError::Unsupported(
            "backend does not support account renewal".into(),
        ))
    }

    /// 重新从云端拉取设备清单并合并进本地绑定（新增设备、更新名称/型号/房间）。
    async fn sync_account(&self, _eco: &str) -> Result<AccountSyncResult, AppError> {
        Err(AppError::Unsupported(
            "backend does not support cloud sync".into(),
        ))
    }

    /// 为绑定下的待接入设备补全局域网 IP 并立即接入。
    async fn attach_account_device(
        &self,
        _eco: &str,
        _req: AttachDeviceRequest,
    ) -> Result<BindAccountResult, AppError> {
        Err(AppError::Unsupported(
            "backend does not support attaching account devices".into(),
        ))
    }

    /// 局域网发现可绑定的格力/美的设备（不依赖云登录）。
    ///
    /// 自动枚举本机接口网段；`req.subnet` 可追加 CIDR 或单 IP。总超时由实现限制（≤8s）。
    async fn discover_account_devices(
        &self,
        _eco: &str,
        _req: AccountDiscoverRequest,
    ) -> Result<AccountDiscoverResult, AppError> {
        Err(AppError::Unsupported(
            "backend does not support account device discovery".into(),
        ))
    }

    /// 手动指定设备所属房间（本地持久化，覆盖云端房间）。`room_name` 为空表示撤销手动指定。
    async fn set_device_room(
        &self,
        _id: &str,
        _room_id: Option<String>,
        _room_name: String,
    ) -> Result<Device, AppError> {
        Err(AppError::Unsupported(
            "backend does not support assigning device rooms".into(),
        ))
    }

    /// 设置设备的显示方式：`merged`（多路开关合并为一个设备）或 `split`（每路拆成独立设备）。
    /// 返回更新后的完整偏好表（设备 id → 模式）。
    async fn set_device_display(
        &self,
        _id: &str,
        _mode: &str,
    ) -> Result<std::collections::HashMap<String, String>, AppError> {
        Err(AppError::Unsupported(
            "backend does not support display preferences".into(),
        ))
    }

    // ------------------------------------------------------------------
    // IPC 摄像头（ONVIF / RTSP / GB/T 28181）。
    // 默认不支持；真实中枢（dwelld）覆盖实现，测试替身无需关心。
    // ------------------------------------------------------------------

    /// 已接入的摄像头列表（不含密码）。
    async fn cameras(&self) -> Result<Vec<CameraInfo>, CameraError> {
        Ok(Vec::new())
    }

    /// 新增或更新一台摄像头并立即探测。探测失败不报错，原因写入 `CameraInfo.last_error`。
    async fn add_camera(&self, _cfg: CameraConfig) -> Result<CameraInfo, CameraError> {
        Err(CameraError::Unsupported("backend does not support cameras".into()))
    }

    /// 删除摄像头；不存在时返回 `NotFound`。
    async fn remove_camera(&self, _id: &str) -> Result<(), CameraError> {
        Err(CameraError::Unsupported("backend does not support cameras".into()))
    }

    /// 重新探测一台摄像头。
    async fn refresh_camera(&self, _id: &str) -> Result<CameraInfo, CameraError> {
        Err(CameraError::Unsupported("backend does not support cameras".into()))
    }

    /// ONVIF WS-Discovery 局域网发现。
    async fn discover_cameras(&self, _timeout_ms: u64) -> Result<Vec<DiscoveredCamera>, CameraError> {
        Err(CameraError::Unsupported("backend does not support cameras".into()))
    }

    /// 抓一张图（JPEG/PNG 原始字节 + 内容类型）。
    async fn camera_snapshot(&self, _id: &str) -> Result<(String, Vec<u8>), CameraError> {
        Err(CameraError::Unsupported("backend does not support cameras".into()))
    }

    /// 云台控制（仅 ONVIF）。
    async fn camera_ptz(&self, _id: &str, _cmd: PtzCommand) -> Result<(), CameraError> {
        Err(CameraError::Unsupported("backend does not support cameras".into()))
    }

    /// 订阅实时预览（H.264 → fMP4）。`channel` 指定多通道设备（NVR / 三目摄像头）或国标通道，`None` 用主码流。
    async fn camera_live(&self, _id: &str, _channel: Option<&str>) -> Result<LiveSubscription, CameraError> {
        Err(CameraError::Unsupported("backend does not support cameras".into()))
    }

    /// 内置国标 SIP 平台信息（未配置国标摄像头时为 `None`）。
    async fn camera_gb_info(&self) -> Result<Option<GbPlatformInfo>, CameraError> {
        Ok(None)
    }

    /// 云台预置位列表（仅 ONVIF PTZ 摄像头）。
    async fn camera_presets(&self, _id: &str) -> Result<Vec<PtzPreset>, CameraError> {
        Err(CameraError::Unsupported("backend does not support cameras".into()))
    }

    /// 把摄像头当前朝向存为预置位。
    async fn camera_save_preset(&self, _id: &str, _name: &str) -> Result<PtzPreset, CameraError> {
        Err(CameraError::Unsupported("backend does not support cameras".into()))
    }

    /// 转到指定预置位。
    async fn camera_goto_preset(&self, _id: &str, _token: &str) -> Result<(), CameraError> {
        Err(CameraError::Unsupported("backend does not support cameras".into()))
    }

    /// 删除预置位。
    async fn camera_delete_preset(&self, _id: &str, _token: &str) -> Result<(), CameraError> {
        Err(CameraError::Unsupported("backend does not support cameras".into()))
    }

    /// 开始 / 停止本地录像（H.264 直存 fMP4，其它编码在装有 ffmpeg 时转码）。
    async fn camera_set_recording(
        &self,
        _id: &str,
        _on: bool,
        _channel: Option<&str>,
    ) -> Result<CameraInfo, CameraError> {
        Err(CameraError::Unsupported("backend does not support cameras".into()))
    }

    /// 某台摄像头的录像片段（新→旧）。
    /// 增量更新摄像头设置（录像计划、保留策略、码流）。
    async fn update_camera_settings(
        &self,
        _id: &str,
        _patch: dwell_camera::CameraSettingsPatch,
    ) -> Result<CameraInfo, CameraError> {
        Err(CameraError::Unsupported(
            "backend does not support updating camera settings".into(),
        ))
    }

    async fn camera_recordings(&self, _id: &str) -> Result<Vec<RecordingSegment>, CameraError> {
        Err(CameraError::Unsupported("backend does not support cameras".into()))
    }

    /// 读取一个录像片段的完整字节。
    async fn camera_recording_file(&self, _id: &str, _segment_id: &str) -> Result<Vec<u8>, CameraError> {
        Err(CameraError::Unsupported("backend does not support cameras".into()))
    }

    /// 开始一路语音对讲（ONVIF backchannel，G.711 μ-law 8kHz）。
    async fn camera_start_talk(&self, _id: &str) -> Result<TalkSession, CameraError> {
        Err(CameraError::Unsupported("backend does not support cameras".into()))
    }

    /// 摄像头主动事件（移动侦测等）。不支持事件的后端返回 `None`。
    fn camera_subscribe_events(&self) -> Option<broadcast::Receiver<CameraEvent>> {
        None
    }

    /// 事件中心：移动侦测 / 报警事件列表（含快照文件名与关联录像片段）。
    async fn camera_events(&self, _filter: EventFilter) -> Result<Vec<CameraEventRecord>, CameraError> {
        Err(CameraError::Unsupported("backend does not support cameras".into()))
    }

    /// 读取事件快照图片字节。
    async fn camera_event_thumbnail(&self, _event_id: &str) -> Result<Vec<u8>, CameraError> {
        Err(CameraError::Unsupported("backend does not support cameras".into()))
    }

    /// NVR 统一时间轴：跨摄像头录像段（可按摄像头 / 通道 / 时间筛选）。
    async fn nvr_recordings(&self, _filter: RecordingFilter) -> Result<Vec<RecordingSegment>, CameraError> {
        Err(CameraError::Unsupported("backend does not support cameras".into()))
    }

    /// NVR 总览：摄像头、存储用量、事件统计与最近事件。
    async fn nvr_overview(&self) -> Result<NvrOverview, CameraError> {
        Err(CameraError::Unsupported("backend does not support cameras".into()))
    }

    /// 立即执行一次录像保留清理，返回被清理的片段。
    async fn camera_cleanup(&self) -> Result<Vec<RecordingSegment>, CameraError> {
        Err(CameraError::Unsupported("backend does not support cameras".into()))
    }
    // ------------------------------------------------------------------
    // ESP32 / ESP8266 自研设备（dwell-diy）。默认不支持；真实中枢（dwelld）覆盖实现。
    // ------------------------------------------------------------------

    /// 已配对的自研设备列表（不含 token）。
    async fn diy_devices(&self) -> Result<Vec<dwell_diy::DiyDeviceView>, dwell_diy::DiyError> {
        Ok(Vec::new())
    }

    /// 探测并配对一台自研设备：`GET /api/v1/info` 校验通过后保存配置与 token，并立即轮询状态。
    async fn diy_pair(
        &self,
        _req: dwell_diy::DiyPairRequest,
    ) -> Result<dwell_diy::DiyDeviceView, dwell_diy::DiyError> {
        Err(dwell_diy::DiyError::Unsupported(
            "backend does not support diy devices".into(),
        ))
    }

    /// 删除一台已配对的自研设备（同时删除设备影子与保存的 token）。
    async fn diy_remove(&self, _id: &str) -> Result<(), dwell_diy::DiyError> {
        Err(dwell_diy::DiyError::Unsupported(
            "backend does not support diy devices".into(),
        ))
    }

    /// 测试连接：立即轮询一次 `/api/v1/info` + `/api/v1/state`。
    async fn diy_test(&self, _id: &str) -> Result<dwell_diy::DiyDeviceView, dwell_diy::DiyError> {
        Err(dwell_diy::DiyError::Unsupported(
            "backend does not support diy devices".into(),
        ))
    }

    // ------------------------------------------------------------------
    // 能源模块（dwell-energy）：手工导入 / 本地计量读数，不做任何实时估算。
    // ------------------------------------------------------------------

    /// 能源汇总（日 / 月序列、分种类合计、数据来源说明）；无数据时 `has_data=false`。
    async fn energy_summary(&self) -> Result<dwell_energy::EnergySummary, AppError> {
        Ok(dwell_energy::empty_summary())
    }

    /// 批量导入读数（JSON 数组或 CSV 文本），返回新增/跳过条数与最新汇总。
    async fn energy_import(&self, _body: &str) -> Result<EnergyImportResult, AppError> {
        Err(AppError::Unsupported(
            "backend does not support energy import".into(),
        ))
    }

    /// 清空全部能源读数。
    async fn energy_clear(&self) -> Result<(), AppError> {
        Err(AppError::Unsupported(
            "backend does not support energy import".into(),
        ))
    }

    // ------------------------------------------------------------------
    // 远程访问（自托管反向中继）。
    // 默认不支持；真实中枢（dwelld）覆盖实现，测试替身无需关心。
    // ------------------------------------------------------------------

    /// 查询远程访问配置与连接状态。**绝不包含 token**。
    async fn remote_access(&self) -> Result<RemoteAccessView, AppError> {
        Err(AppError::Unsupported(
            "backend does not support remote access".into(),
        ))
    }

    /// 保存远程访问配置并热启动/停止出站长轮询；返回最新状态（不含 token）。
    async fn set_remote_access(&self, _req: RemoteAccessUpdate) -> Result<RemoteAccessView, AppError> {
        Err(AppError::Unsupported(
            "backend does not support remote access".into(),
        ))
    }
}

/// 远程访问（自托管反向中继）状态视图。**绝不包含 token 明文**。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RemoteAccessView {
    /// 用户是否希望启用远程访问。
    pub enabled: bool,
    /// relay_url / hub_id / token 是否都已具备。
    pub configured: bool,
    /// relay 地址（已去掉末尾 `/`）；未配置时为 `null`。
    #[serde(default)]
    pub relay_url: Option<String>,
    /// 本中枢在 relay 上的 hub_id；未配置时为 `null`。
    #[serde(default)]
    pub hub_id: Option<String>,
    /// 是否已与 relay 建立有效长轮询（最近一次心跳/轮询成功）。
    pub connected: bool,
    /// 最近一次成功心跳/轮询的时间（Unix 毫秒）。
    #[serde(default)]
    pub last_heartbeat: Option<i64>,
    /// 最近一次失败原因；恢复正常后清空。
    #[serde(default)]
    pub last_error: Option<String>,
    /// 远程访问基地址（如 `https://relay.example.com/<hub_id>`）；未启用/未配置时为 `null`。
    #[serde(default)]
    pub remote_base_url: Option<String>,
    /// 是否已保存 token（只返回布尔值，不返回 token 本身）。
    pub token_set: bool,
    /// 中枢版本号（上报给 relay）。
    #[serde(default)]
    pub version: Option<String>,
    /// 最近一次到 relay 的往返延迟（毫秒）。
    #[serde(default)]
    pub latency_ms: Option<i64>,
    /// 已通过 relay 转发的请求数。
    pub requests_forwarded: u64,
    /// relay 是否转发 WebSocket；当前为 `false`，远程模式下前端实时推送降级为轮询。
    pub websocket_forwarding: bool,
}

/// `PUT /api/v1/remote-access` 请求体。字段缺省表示保持原值。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RemoteAccessUpdate {
    /// 是否启用；缺省保持原值。
    #[serde(default)]
    pub enabled: Option<bool>,
    /// relay 基地址，如 `https://relay.example.com`；空字符串表示清空。
    #[serde(default)]
    pub relay_url: Option<String>,
    /// 本中枢在 relay 上的 hub_id（字母/数字/-/_，1-64 位）；空字符串表示清空。
    #[serde(default)]
    pub hub_id: Option<String>,
    /// relay token；缺省或空字符串表示保留已保存的 token。
    #[serde(default)]
    pub token: Option<String>,
    /// 为 `true` 时清除已保存的 token。
    #[serde(default)]
    pub clear_token: Option<bool>,
}

/// `POST /api/v1/energy/readings` 的响应。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EnergyImportResult {
    /// 本次新增的读数条数。
    pub added: usize,
    /// 因与已有读数重复而跳过的条数。
    pub skipped: usize,
    /// 导入后的读数总数。
    pub total: usize,
    /// 导入后的最新汇总。
    pub summary: dwell_energy::EnergySummary,
}
