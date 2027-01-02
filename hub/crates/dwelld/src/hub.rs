//! 中枢装配：把各生态适配器的事件汇入设备影子，把命令路由到对应适配器，
//! 并把需要留存的状态写入 SQLite。`Hub` 实现 `dwell_api::HubBackend`，由 HTTP/WS 层调用。

use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, RwLock};
use std::time::Duration;

use async_trait::async_trait;
use tokio::sync::{broadcast, mpsc, Mutex};
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;
use tracing::{debug, error, info, warn};

use dwell_api::{
    AccountBindingView, AccountDiscoverRequest, AccountDiscoverResult, BindAccountRequest,
    BindAccountResult, CameraConfig, CameraError,
    CameraEvent, CameraEventKind, CameraInfo, DiscoveredCamera, GbPlatformInfo, HubBackend,
    LiveSubscription, OAuthCompleteRequest, OAuthStartRequest, OAuthStartView, PtzCommand,
    PtzPreset, RecordingSegment, TalkSession,
};
use dwell_camera::CameraManager;
use dwell_core::adapter::{Adapter, AdapterHealth};
use dwell_core::app::{
    self, AppError, AppState, AutoAction, Automation, Message, MessageKind, RunReport, Scene,
    SecurityMode, SkippedAction, Trigger, APP_STATE_KEY,
};
use dwell_core::model::{cap, Ack, AckCode, AdapterEvent, Device, DeviceCommand, DeviceType, Eco};
use dwell_core::now_ms;
use dwell_core::homes::{app_state_key, Home, HomesState, HOMES_STATE_KEY};
use dwell_core::registry::{DeviceRegistry, HomeInfo, HomeSnapshot, RegistryEvent};
use dwell_diy::{DiyAdapter, DiyDeviceConfig, DiyDeviceView, DiyError, DiyPairRequest};
use dwell_energy::{EnergySummary, Reading as EnergyReading};
use dwell_store::Store;

/// 每个适配器的事件缓冲；适配器在缓冲满时等待，形成背压而不是丢状态。
const EVENT_BUFFER: usize = 1024;

/// 摄像头配置在 SQLite settings 表中的键（JSON 数组，含设备密码，接口永不回显）。
pub const CAMERAS_SETTING_KEY: &str = "cameras.config";

/// 飞牛普通成员的访问策略（`denied` / `readonly` / `control`），存于 settings 表。
pub const ACCESS_SETTING_KEY: &str = "access.members";
/// 自研（ESP32 / ESP8266）设备配对配置在 settings 表中的键；token 单独加密存 vault，不写在这里。
pub const DIY_SETTING_KEY: &str = "diy.devices";
/// 能源读数数组（JSON）在 settings 表中的键。
pub const ENERGY_SETTING_KEY: &str = "energy.readings";
/// 本地保存的能源读数上限（按时间保留最新的）。
const MAX_STORED_ENERGY_READINGS: usize = 100_000;

/// 适配器句柄 + 健康状态读取闭包。
///
/// `Adapter` 契约（dwell-core，冻结）不含 `health()`：健康状态是各具体适配器的固有方法。
/// 装配层在把具体类型擦除为 `Arc<dyn Adapter>` 之前先捕获它的 `health()`，避免为健康检查改动契约。
pub struct ManagedAdapter {
    adapter: Arc<dyn Adapter>,
    health: Box<dyn Fn() -> AdapterHealth + Send + Sync>,
}

impl ManagedAdapter {
    pub fn new<A: Adapter>(
        adapter: Arc<A>,
        health: impl Fn(&A) -> AdapterHealth + Send + Sync + 'static,
    ) -> Self {
        let inner = adapter.clone();
        Self {
            adapter,
            health: Box::new(move || health(&inner)),
        }
    }

    pub fn health(&self) -> AdapterHealth {
        (self.health)()
    }

    pub fn update_cloud_token(&self, access_token: String, refresh_token: Option<String>) {
        self.adapter.update_cloud_token(access_token, refresh_token);
    }
}

pub struct Hub {
    registry: Arc<DeviceRegistry>,
    /// 适配器列表可在运行时追加（账号绑定成功后无需重启）。用 `Arc` 以便命令路由克隆后不持锁。
    adapters: RwLock<Vec<Arc<ManagedAdapter>>>,
    routes: RwLock<HashMap<Eco, usize>>,
    /// 运行时追加的适配器任务句柄；随进程退出自然收敛。
    dynamic_handles: std::sync::Mutex<Vec<JoinHandle<()>>>,
    /// 根取消令牌，供账号绑定后追加适配器时派生任务使用。
    shutdown: RwLock<Option<CancellationToken>>,
    /// 每个生态当前适配器任务的取消令牌；替换适配器时只停掉旧任务。
    adapter_tokens: std::sync::Mutex<HashMap<Eco, CancellationToken>>,
    /// 自身弱引用（`spawn_adapters` 时注入），供 `&self` 的 trait 方法追加适配器。
    self_ref: RwLock<Option<std::sync::Weak<Hub>>>,
    store: Option<Arc<Store>>,
    /// 各家庭的应用状态（home_id → 场景 / 自动化 / 安防 / 消息）。写操作串行化并落 SQLite。
    apps: Mutex<HashMap<String, AppState>>,
    /// 多家庭状态：家庭列表与当前家庭，落 SQLite `homes.state`。
    homes: RwLock<HomesState>,
    /// 用户手动指定的设备房间（覆盖云端房间），落 SQLite `device_rooms`。
    room_overrides: RwLock<HashMap<String, (Option<String>, String)>>,
    /// 设备显示方式偏好（设备 id → `split` / `merged`），落 SQLite settings 的 `display.<id>` 键。
    display_prefs: RwLock<HashMap<String, String>>,
    /// 传感器型自动化的边沿检测状态（rule id → 条件上次是否为真），只在内存中。
    trigger_state: std::sync::Mutex<HashMap<String, bool>>,
    /// 定时自动化在同一分钟内只触发一次（rule id → 已触发的本地分钟）。
    time_fired: std::sync::Mutex<HashMap<String, (i64, u32)>>,
    /// 曾经离线过的设备；只有它们重新上线时才生成“恢复在线”消息。
    went_offline: std::sync::Mutex<HashSet<String>>,
    msg_seq: AtomicU64,
    /// 普通飞牛成员的访问策略（同时落 SQLite settings；`--sim` 无存储时仅内存生效）。
    member_policy: RwLock<dwell_api::MemberPolicy>,
    /// 仅 `--sim` 启动的模拟家居为 true；对外通过 `/health.simulated` 暴露，避免模拟设备被当成真机。
    simulated: bool,
    /// IPC 摄像头子系统（ONVIF / RTSP / GB28181）；模拟模式为 `None`。
    cameras: Option<Arc<CameraManager>>,
    /// 每台摄像头最近一次“移动侦测”消息的时间戳，用于节流（同一摄像头 10 秒内只记一条）。
    camera_motion_last: std::sync::Mutex<HashMap<String, i64>>,
    /// 在线更新管理器；模拟模式为 `None`。
    update: Option<Arc<crate::update::UpdateManager>>,
    /// 数据目录（首次配置页展示用）。
    data_dir: Option<std::path::PathBuf>,
    /// ESP32 / ESP8266 自研设备适配器；模拟模式为 `None`。
    diy: Option<Arc<DiyAdapter>>,
    /// 能源读数（手工导入 / 本地计量）；落 SQLite settings `energy.readings`。
    energy: RwLock<Vec<EnergyReading>>,
    /// 远程访问（自托管反向中继）管理器；由 `dwelld` 启动流程在 `Arc<Hub>` 之后挂载。
    remote: std::sync::OnceLock<Arc<crate::relay_client::RelayManager>>,
}

impl Hub {
    /// 构造中枢。`adapters` 顺序即 `health()` 返回顺序；同一生态只取第一个适配器做命令路由。
    pub fn new(
        registry: Arc<DeviceRegistry>,
        adapters: Vec<ManagedAdapter>,
        store: Option<Arc<Store>>,
    ) -> Self {
        let adapters: Vec<Arc<ManagedAdapter>> = adapters.into_iter().map(Arc::new).collect();
        let mut routes = HashMap::new();
        for (idx, ad) in adapters.iter().enumerate() {
            routes.entry(ad.adapter.eco()).or_insert(idx);
        }
        // 多家庭状态：优先读取 homes.state；首次启动 / 旧版本升级时由现有 HomeInfo 初始化。
        let mut homes_state = match &store {
            Some(s) => match s.get_setting(HOMES_STATE_KEY) {
                Ok(Some(json)) => match serde_json::from_str::<HomesState>(&json) {
                    Ok(st) => st,
                    Err(e) => {
                        warn!(error = %e, "persisted homes state is unreadable; initializing from home profile");
                        HomesState::from_info(&registry.home())
                    }
                },
                Ok(None) => HomesState::from_info(&registry.home()),
                Err(e) => {
                    warn!(error = %e, "loading homes state failed; initializing from home profile");
                    HomesState::from_info(&registry.home())
                }
            },
            None => HomesState::from_info(&registry.home()),
        };
        homes_state.normalize();
        // 当前家庭的名称/ID 以 homes.state 为准，回写注册表，保持 snapshot.home 一致。
        registry.set_home(homes_state.current_info(&registry.home().timezone));
        let mut apps: HashMap<String, AppState> = HashMap::new();
        if let Some(s) = &store {
            for h in &homes_state.homes {
                if let Ok(Some(json)) = s.get_setting(&app_state_key(&h.id)) {
                    match serde_json::from_str::<AppState>(&json) {
                        Ok(state) => {
                            apps.insert(h.id.clone(), state);
                        }
                        Err(e) => {
                            warn!(home_id = %h.id, error = %e, "persisted app state is unreadable; starting from empty state");
                        }
                    }
                }
            }
            // 兼容旧版单家庭数据：当前家庭还没有独立键时沿用 `app.state.v1`。
            if !apps.contains_key(&homes_state.current_home_id) {
                match s.get_setting(APP_STATE_KEY) {
                    Ok(Some(json)) => match serde_json::from_str::<AppState>(&json) {
                        Ok(state) => {
                            apps.insert(homes_state.current_home_id.clone(), state);
                        }
                        Err(e) => {
                            warn!(error = %e, "persisted app state is unreadable; starting from empty state");
                        }
                    },
                    Ok(None) => {}
                    Err(e) => {
                        warn!(error = %e, "loading app state failed; starting from empty state");
                    }
                }
            }
        }
        let room_overrides = match &store {
            Some(s) => match s.load_device_rooms() {
                Ok(map) => map.into_iter().collect(),
                Err(e) => {
                    warn!(error = %e, "loading device room overrides failed; using cloud rooms only");
                    HashMap::new()
                }
            },
            None => HashMap::new(),
        };
        let display_prefs = match &store {
            Some(s) => match s.list_settings() {
                Ok(map) => map
                    .into_iter()
                    .filter_map(|(k, v)| k.strip_prefix("display.").map(|id| (id.to_string(), v)))
                    .filter(|(_, v)| v == "split" || v == "merged")
                    .collect(),
                Err(e) => {
                    warn!(error = %e, "loading device display preferences failed; using merged display");
                    HashMap::new()
                }
            },
            None => HashMap::new(),
        };
        let member_policy = store
            .as_ref()
            .and_then(|s| s.get_setting(ACCESS_SETTING_KEY).ok().flatten())
            .and_then(|v| dwell_api::MemberPolicy::parse(&v))
            .unwrap_or_default();
        let energy_readings: Vec<EnergyReading> = store
            .as_ref()
            .and_then(|s| s.get_setting(ENERGY_SETTING_KEY).ok().flatten())
            .and_then(|raw| match serde_json::from_str::<Vec<EnergyReading>>(&raw) {
                Ok(v) => Some(v),
                Err(e) => {
                    warn!(error = %e, "persisted energy readings are unreadable; starting empty");
                    None
                }
            })
            .unwrap_or_default();
        Self {
            registry,
            adapters: RwLock::new(adapters),
            routes: RwLock::new(routes),
            dynamic_handles: std::sync::Mutex::new(Vec::new()),
            shutdown: RwLock::new(None),
            adapter_tokens: std::sync::Mutex::new(HashMap::new()),
            self_ref: RwLock::new(None),
            store,
            apps: Mutex::new(apps),
            homes: RwLock::new(homes_state),
            room_overrides: RwLock::new(room_overrides),
            display_prefs: RwLock::new(display_prefs),
            trigger_state: std::sync::Mutex::new(HashMap::new()),
            time_fired: std::sync::Mutex::new(HashMap::new()),
            went_offline: std::sync::Mutex::new(HashSet::new()),
            msg_seq: AtomicU64::new(0),
            member_policy: RwLock::new(member_policy),
            simulated: false,
            cameras: None,
            camera_motion_last: std::sync::Mutex::new(HashMap::new()),
            update: None,
            data_dir: None,
            diy: None,
            energy: RwLock::new(energy_readings),
            remote: std::sync::OnceLock::new(),
        }
    }

    /// 挂载远程访问（自托管反向中继）管理器。仅应在共享 `Arc` 之后、服务启动前调用一次。
    pub fn attach_remote(&self, remote: Arc<crate::relay_client::RelayManager>) {
        let _ = self.remote.set(remote);
    }

    /// 已挂载的远程访问管理器（测试或启动流程使用）。
    #[allow(dead_code)]
    pub fn remote_manager(&self) -> Option<&Arc<crate::relay_client::RelayManager>> {
        self.remote.get()
    }

    /// 挂载摄像头子系统（`dwelld` 真实模式使用）。
    pub fn with_cameras(mut self, cameras: Arc<CameraManager>) -> Self {
        self.cameras = Some(cameras);
        self
    }

    /// 挂载在线更新管理器（`dwelld` 真实模式使用）。
    pub fn with_update(mut self, update: Arc<crate::update::UpdateManager>) -> Self {
        self.update = Some(update);
        self
    }

    /// 记录数据目录，供首次配置状态展示。
    pub fn with_data_dir(mut self, dir: std::path::PathBuf) -> Self {
        self.data_dir = Some(dir);
        self
    }

    fn camera_manager(&self) -> Result<&Arc<CameraManager>, CameraError> {
        self.cameras
            .as_ref()
            .ok_or_else(|| CameraError::Unsupported("当前中枢未启用摄像头子系统（模拟模式不支持）".into()))
    }

    /// 把当前摄像头配置写入 SQLite（新增/删除后调用）。
    async fn persist_cameras(&self) {
        let (Some(store), Some(cams)) = (&self.store, &self.cameras) else { return };
        let cfgs = cams.configs().await;
        match serde_json::to_string(&cfgs) {
            Ok(json) => {
                if let Err(e) = store.set_setting(CAMERAS_SETTING_KEY, &json) {
                    warn!(error = %e, "保存摄像头配置失败");
                }
            }
            Err(e) => warn!(error = %e, "序列化摄像头配置失败"),
        }
    }

    /// 挂载 ESP32 / ESP8266 自研设备适配器，并把它登记到 `Eco::Esp32` 路由。
    /// 仅应在共享 `Arc` 之前调用；适配器的 `run()` 仍由 `spawn_adapters` 统一启动。
    pub fn with_diy(mut self, diy: Arc<DiyAdapter>) -> Self {
        let needs_route = {
            let mut routes = self.routes.get_mut().unwrap();
            match routes.get(&Eco::Esp32) {
                Some(_) => false,
                None => {
                    let idx = self.adapters.get_mut().unwrap().len();
                    routes.insert(Eco::Esp32, idx);
                    true
                }
            }
        };
        if needs_route {
            let managed = ManagedAdapter::new(diy.clone(), |a: &DiyAdapter| a.health());
            self.adapters.get_mut().unwrap().push(Arc::new(managed));
        }
        self.diy = Some(diy);
        self
    }

    /// 当前挂载的自研设备适配器（未挂载时返回 `None`）。
    pub fn diy_adapter(&self) -> Option<&Arc<DiyAdapter>> {
        self.diy.as_ref()
    }

    /// 从存储读取已配对的自研设备配置与 token（token 来自 vault；缺失的条目跳过）。
    /// `dwelld` 启动时调用，把结果逐个 `set_device` 到适配器上。
    pub fn load_diy_devices(store: &Store) -> Vec<(DiyDeviceConfig, String)> {
        let raw = match store.get_setting(DIY_SETTING_KEY) {
            Ok(Some(v)) => v,
            Ok(None) => return Vec::new(),
            Err(e) => {
                warn!(error = %e, "读取自研设备配置失败");
                return Vec::new();
            }
        };
        let cfgs: Vec<DiyDeviceConfig> = match serde_json::from_str(&raw) {
            Ok(v) => v,
            Err(e) => {
                warn!(error = %e, "自研设备配置无法解析");
                return Vec::new();
            }
        };
        let mut out = Vec::with_capacity(cfgs.len());
        for mut cfg in cfgs {
            let Ok(Some(bytes)) = store.get_secret(&dwell_diy::token_secret_name(&cfg.device_id)) else {
                warn!(device_id = %cfg.device_id, "自研设备缺少配对 token，已跳过");
                continue;
            };
            let Ok(token) = String::from_utf8(bytes) else {
                warn!(device_id = %cfg.device_id, "自研设备 token 不是 UTF-8，已跳过");
                continue;
            };
            if cfg.normalize().is_err() {
                warn!(device_id = %cfg.device_id, "自研设备配置无效，已跳过");
                continue;
            }
            out.push((cfg, token));
        }
        out
    }

    fn diy(&self) -> Result<Arc<DiyAdapter>, DiyError> {
        self.diy
            .clone()
            .ok_or_else(|| DiyError::Unsupported("当前中枢未启用 ESP32 / ESP8266 自研设备接入（模拟模式不支持）".into()))
    }

    /// 把已配对的自研设备配置写入 settings（token 由调用方单独写 vault）。
    async fn persist_diy(&self) {
        let (Some(diy), Some(store)) = (self.diy.clone(), self.store.clone()) else {
            return;
        };
        let cfgs = diy.configs();
        let res = tokio::task::spawn_blocking(move || -> Result<(), String> {
            let json = serde_json::to_string(&cfgs).map_err(|e| e.to_string())?;
            store.set_setting(DIY_SETTING_KEY, &json).map_err(|e| e.to_string())
        })
        .await;
        match res {
            Ok(Ok(())) => {}
            Ok(Err(e)) => warn!(error = %e, "保存自研设备配置失败"),
            Err(e) => warn!(error = %e, "保存自研设备配置任务失败"),
        }
    }

    /// 把当前能源读数写入 settings（空数组时删除该键）。
    fn persist_energy(&self, readings: &[EnergyReading]) -> Result<(), AppError> {
        let Some(store) = self.store() else {
            return Ok(());
        };
        if readings.is_empty() {
            store.delete_setting(ENERGY_SETTING_KEY).map_err(|e| AppError::Persist(format!("清空能源读数失败：{e}")))?;
            return Ok(());
        }
        let json = serde_json::to_string(readings).map_err(|e| AppError::Persist(format!("序列化能源读数失败：{e}")))?;
        store.set_setting(ENERGY_SETTING_KEY, &json).map_err(|e| AppError::Persist(format!("保存能源读数失败：{e}")))
    }

    /// 标记本中枢连接的是进程内模拟家居（仅 `dwelld --sim` 使用）。
    pub fn with_simulated(mut self, simulated: bool) -> Self {
        self.simulated = simulated;
        self
    }

    /// 指定初始应用状态（模拟家居用 [`AppState::demo`]）。仅应在共享 `Arc` 之前调用。
    pub fn with_initial_app(mut self, app: AppState) -> Self {
        let cur = self.homes.read().unwrap().current_home_id.clone();
        self.apps.get_mut().insert(cur, app);
        self
    }

    /// 把持久化的设备（上次运行的最后状态）预载入设备影子，供适配器连上之前的只读展示。
    pub fn preload_from_store(&self) -> usize {
        let Some(store) = &self.store else { return 0 };
        match store.load_devices() {
            Ok(devices) => {
                let n = devices.len();
                for d in devices {
                    self.registry.upsert_device(d);
                }
                n
            }
            Err(e) => {
                warn!(error = %e, "load persisted devices failed; starting with empty shadow");
                0
            }
        }
    }

    /// 为单个适配器启动 `run` 任务与事件泵。
    fn spawn_one(
        self: &Arc<Self>,
        adapter: Arc<ManagedAdapter>,
        shutdown: CancellationToken,
    ) -> Vec<JoinHandle<()>> {
        let (tx, mut rx) = mpsc::channel::<AdapterEvent>(EVENT_BUFFER);
        let inner = adapter.adapter.clone();
        let eco = inner.eco();
        // 每个适配器独立子令牌：账号补全 IP 后替换适配器时只取消旧的，不影响其它生态。
        let sd = shutdown.child_token();
        self.adapter_tokens.lock().unwrap().insert(eco, sd.clone());
        let run_handle = tokio::spawn(async move {
            if let Err(e) = inner.run(tx, sd.clone()).await {
                if sd.is_cancelled() {
                    debug!(eco = eco.as_str(), "adapter stopped during shutdown");
                } else {
                    error!(eco = eco.as_str(), error = %e, "adapter run loop exited with error");
                }
            }
        });
        let hub = self.clone();
        let pump_handle = tokio::spawn(async move {
            info!(eco = eco.as_str(), "event pump started");
            while let Some(ev) = rx.recv().await {
                hub.apply_event(ev).await;
            }
            debug!(eco = eco.as_str(), "event pump finished");
        });
        vec![run_handle, pump_handle]
    }

    /// 为每个适配器启动 `run` 任务与事件泵。返回的任务句柄用于优雅退出时等待。
    pub fn spawn_adapters(self: &Arc<Self>, shutdown: CancellationToken) -> Vec<JoinHandle<()>> {
        *self.shutdown.write().unwrap() = Some(shutdown.clone());
        *self.self_ref.write().unwrap() = Some(Arc::downgrade(self));
        let adapters: Vec<Arc<ManagedAdapter>> = self.adapters.read().unwrap().clone();
        let mut handles = Vec::with_capacity(adapters.len() * 2);
        for adapter in adapters {
            handles.extend(self.spawn_one(adapter, shutdown.clone()));
        }
        handles
    }

    /// 该生态是否已有适配器（账号绑定前检查，避免同一生态重复接入）。
    pub fn has_eco(&self, eco: Eco) -> bool {
        self.routes.read().unwrap().contains_key(&eco)
    }

    /// 本地存储句柄；模拟模式为 `None`。
    pub fn store(&self) -> Option<&Arc<Store>> {
        self.store.as_ref()
    }

    /// 家庭 ID（写入适配器事件的 home_id）。
    pub fn home_id(&self) -> String {
        self.current_home_id()
    }

    fn current_home_id(&self) -> String {
        self.homes.read().unwrap().current_home_id.clone()
    }

    fn homes_snapshot(&self) -> HomesState {
        self.homes.read().unwrap().clone()
    }

    fn home_info(&self) -> HomeInfo {
        let hs = self.homes.read().unwrap();
        hs.current_info(&self.registry.home().timezone)
    }

    async fn app_for_current(&self) -> AppState {
        let id = self.current_home_id();
        self.apps.lock().await.get(&id).cloned().unwrap_or_default()
    }

    async fn persist_homes(&self, state: &HomesState) -> Result<(), AppError> {
        let Some(store) = self.store.clone() else {
            return Ok(());
        };
        let json = serde_json::to_string(state)
            .map_err(|e| AppError::Persist(format!("serialize homes state failed: {e}")))?;
        let res = tokio::task::spawn_blocking(move || store.set_setting(HOMES_STATE_KEY, &json)).await;
        match res {
            Ok(Ok(())) => Ok(()),
            Ok(Err(e)) => Err(AppError::Persist(format!("persist homes state failed: {e}"))),
            Err(e) => Err(AppError::Persist(format!("persist task failed: {e}"))),
        }
    }

    /// 根取消令牌；`spawn_adapters` 之前为 `None`。
    pub fn shutdown_token(&self) -> Option<CancellationToken> {
        self.shutdown.read().unwrap().clone()
    }

    /// 取回 `Arc<Self>`（仅 `spawn_adapters` 之后可用）。
    pub fn arc(&self) -> Option<Arc<Hub>> {
        self.self_ref
            .read()
            .unwrap()
            .as_ref()
            .and_then(std::sync::Weak::upgrade)
    }

    /// 读取指定生态当前适配器的健康快照（尚未挂载时为 `None`）。
    pub fn eco_health(&self, eco: Eco) -> Option<AdapterHealth> {
        let routes = self.routes.read().unwrap();
        let idx = *routes.get(&eco)?;
        let adapters = self.adapters.read().unwrap();
        adapters.get(idx).map(|a| a.health())
    }

    /// 账号令牌刷新后通知对应生态适配器热更新（目前仅小米云兜底使用）。
    pub fn update_cloud_token(&self, eco: Eco, access_token: String, refresh_token: Option<String>) {
        let idx = match self.routes.read().unwrap().get(&eco).copied() {
            Some(i) => i,
            None => return,
        };
        let adapters = self.adapters.read().unwrap();
        if let Some(a) = adapters.get(idx) {
            a.update_cloud_token(access_token, refresh_token);
        }
    }

    /// 运行时追加一个适配器并立即启动其任务。同一生态只允许一个适配器。
    pub fn add_adapter(
        self: &Arc<Self>,
        adapter: ManagedAdapter,
        shutdown: CancellationToken,
    ) -> Result<(), String> {
        let eco = adapter.adapter.eco();
        let adapter = Arc::new(adapter);
        {
            let mut routes = self.routes.write().unwrap();
            if routes.contains_key(&eco) {
                return Err(format!(
                    "生态 {} 已有适配器，如需更换请先解绑",
                    eco.as_str()
                ));
            }
            let mut adapters = self.adapters.write().unwrap();
            routes.insert(eco, adapters.len());
            adapters.push(adapter.clone());
        }
        let handles = self.spawn_one(adapter, shutdown);
        self.dynamic_handles.lock().unwrap().extend(handles);
        Ok(())
    }

    /// 用新配置替换同一生态的适配器：取消旧任务、把路由指向新适配器并启动它。
    /// 账号绑定补全 IP 后调用，无需重启中枢。
    pub fn replace_adapter(
        self: &Arc<Self>,
        adapter: ManagedAdapter,
    ) -> Result<(), String> {
        let Some(shutdown) = self.shutdown_token() else {
            return Err("hub not started".into());
        };
        let eco = adapter.adapter.eco();
        let adapter = Arc::new(adapter);
        if let Some(old) = self.adapter_tokens.lock().unwrap().remove(&eco) {
            old.cancel();
            // 给旧任务一点时间退出并释放到设备的连接。
            std::thread::sleep(std::time::Duration::from_millis(150));
        }
        {
            let mut routes = self.routes.write().unwrap();
            let mut adapters = self.adapters.write().unwrap();
            routes.insert(eco, adapters.len());
            adapters.push(adapter.clone());
        }
        let handles = self.spawn_one(adapter, shutdown);
        self.dynamic_handles.lock().unwrap().extend(handles);
        Ok(())
    }

    async fn apply_event(&self, ev: AdapterEvent) {
        match ev {
            AdapterEvent::DeviceUpsert { device } => {
                if self.registry.upsert_device(device.clone()) {
                    self.persist_device(device).await;
                }
            }
            AdapterEvent::DeviceRemoved { device_id } => {
                if self.registry.remove_device(&device_id).is_some() {
                    self.delete_device(device_id).await;
                }
            }
            AdapterEvent::State(patch) => {
                let device_id = patch.device_id.clone();
                // 只把真正发生变化的字段交给联动逻辑：米家 MIPS 等适配器会无条件重推
                // 当前属性，若把相同值也当成变化，会在布防期间重复生成告警消息。
                let Some(before) = self.registry.get(&device_id) else {
                    return;
                };
                let changed: serde_json::Map<String, serde_json::Value> = patch
                    .properties
                    .iter()
                    .filter(|(k, v)| before.properties.get(*k) != Some(*v))
                    .map(|(k, v)| (k.clone(), v.clone()))
                    .collect();
                // 时段判断使用事件自身的时间戳（0 表示由中枢打当前时间），
                // 这样迟到/补报的事件按发生时刻判断，测试也可确定性复现。
                let now = if patch.ts > 0 { patch.ts } else { now_ms() };
                if self.registry.apply_patch(patch).is_some() {
                    // 影子仍照常更新序号并广播（网关会重推当前值，WS 客户端依赖这条回显）；
                    // 但联动、消息与落盘只针对真正变化的字段执行。
                    if changed.is_empty() {
                        return;
                    }
                    if let Some(dev) = self.registry.get(&device_id) {
                        self.persist_device(dev.clone()).await;
                        self.on_state_changed(&dev, &changed, now).await;
                    }
                }
            }
            AdapterEvent::Online {
                device_id,
                online,
                ts,
            } => {
                if self.registry.set_online(&device_id, online, ts) {
                    if let Some(dev) = self.registry.get(&device_id) {
                        self.persist_device(dev.clone()).await;
                        self.on_online_changed(&dev, online, ts).await;
                    }
                }
            }
        }
    }

    async fn persist_device(&self, device: Device) {
        let Some(store) = self.store.clone() else {
            return;
        };
        let id = device.id.clone();
        let res = tokio::task::spawn_blocking(move || store.save_device(&device)).await;
        match res {
            Ok(Ok(())) => {}
            Ok(Err(e)) => warn!(device_id = %id, error = %e, "persist device failed"),
            Err(e) => warn!(device_id = %id, error = %e, "persist task failed"),
        }
    }

    async fn delete_device(&self, device_id: String) {
        let Some(store) = self.store.clone() else {
            return;
        };
        let id = device_id.clone();
        let res = tokio::task::spawn_blocking(move || store.delete_device(&device_id)).await;
        match res {
            Ok(Ok(_)) => {}
            Ok(Err(e)) => warn!(device_id = %id, error = %e, "delete persisted device failed"),
            Err(e) => warn!(device_id = %id, error = %e, "delete task failed"),
        }
    }

    // ------------------------------------------------------------------
    // 应用状态持久化
    // ------------------------------------------------------------------

    fn next_msg_id(&self, prefix: &str) -> String {
        let seq = self.msg_seq.fetch_add(1, Ordering::SeqCst);
        format!("{prefix}-{}-{seq}", now_ms())
    }

    /// 把某家庭的应用状态写入 SQLite `settings` 表 `app.state:{home_id}`（没有存储时仅保存在内存）。
    async fn persist_app(&self, home_id: &str, state: &AppState) -> Result<(), AppError> {
        let Some(store) = self.store.clone() else {
            return Ok(());
        };
        let key = app_state_key(home_id);
        let json = serde_json::to_string(state)
            .map_err(|e| AppError::Persist(format!("serialize app state failed: {e}")))?;
        let res =
            tokio::task::spawn_blocking(move || store.set_setting(&key, &json)).await;
        match res {
            Ok(Ok(())) => Ok(()),
            Ok(Err(e)) => Err(AppError::Persist(format!("persist app state failed: {e}"))),
            Err(e) => Err(AppError::Persist(format!("persist task failed: {e}"))),
        }
    }

    /// 串行修改当前家庭的应用状态：闭包失败则不改内存；落盘失败则回滚内存。
    async fn mutate_app<R, F>(&self, f: F) -> Result<(R, AppState), AppError>
    where
        F: FnOnce(&mut AppState) -> Result<R, AppError> + Send,
        R: Send,
    {
        let home_id = self.current_home_id();
        let mut guard = self.apps.lock().await;
        let entry = guard.entry(home_id.clone()).or_default();
        let backup = entry.clone();
        let out = f(entry)?;
        if let Err(e) = self.persist_app(&home_id, entry).await {
            *entry = backup;
            return Err(e);
        }
        let snapshot = entry.clone();
        Ok((out, snapshot))
    }

    fn lock_trigger_state(&self) -> std::sync::MutexGuard<'_, HashMap<String, bool>> {
        self.trigger_state.lock().unwrap_or_else(|p| p.into_inner())
    }

    fn forget_rule_memory(&self, id: &str) {
        self.lock_trigger_state().remove(id);
        self.time_fired
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .remove(id);
    }

    /// 规则条件或启用状态变化后，传感器条件需要重新出现“假 → 真”的上升沿。
    /// 定时触发记录（time_fired）不清除：否则在同一分钟内保存/重新启用会重复执行。
    fn reset_sensor_edge(&self, id: &str) {
        self.lock_trigger_state().remove(id);
    }

    // ------------------------------------------------------------------
    // 场景 / 自动化本地执行
    // ------------------------------------------------------------------

    async fn execute_scene_definition(&self, scene: &Scene) -> RunReport {
        let mut report = RunReport {
            scene_id: scene.id.clone(),
            name: scene.name.clone(),
            total: 0,
            succeeded: 0,
            failed: 0,
            skipped: Vec::new(),
            errors: Vec::new(),
        };
        for action in &scene.actions {
            report.total += 1;
            match self.execute_device_action(&action.id, &action.fields).await {
                ActionOutcome::Done => report.succeeded += 1,
                ActionOutcome::Skipped(reason) => report.skipped.push(SkippedAction {
                    device_id: action.id.clone(),
                    reason,
                }),
                ActionOutcome::Failed(reason) => {
                    report.failed += 1;
                    report.errors.push(reason);
                }
            }
        }
        if let Some(mode) = scene.security {
            if let Err(e) = self.change_security(mode).await {
                warn!(error = %e, "scene security switch failed to persist");
            }
        }
        report
    }

    fn merge_report(into: &mut RunReport, from: RunReport) {
        into.total += from.total;
        into.succeeded += from.succeeded;
        into.failed += from.failed;
        into.skipped.extend(from.skipped);
        into.errors.extend(from.errors);
    }

    /// 执行单台设备的动作字段，返回 Done / Skipped / Failed。
    async fn execute_device_action(
        &self,
        device_id: &str,
        fields: &serde_json::Map<String, serde_json::Value>,
    ) -> ActionOutcome {
        let Some(device) = self.registry.get(device_id) else {
            return ActionOutcome::Skipped("设备未接入当前中枢".into());
        };
        if !device.online {
            return ActionOutcome::Skipped(format!("{} 离线", device.name));
        }
        let commands = match commands_for_action(&device, fields) {
            Ok(cmds) => cmds,
            Err(reason) => return ActionOutcome::Skipped(reason),
        };
        for (capability, value) in commands {
            let cmd = DeviceCommand {
                msg_id: format!("act-{}", self.next_msg_id("c")),
                device_id: device.id.clone(),
                capability: capability.clone(),
                value,
                ts: now_ms(),
            };
            let ack = self.command(cmd).await;
            if !ack.ok {
                let detail = ack.message.unwrap_or_else(|| format!("{:?}", ack.code));
                return ActionOutcome::Failed(format!("{}（{capability}）：{detail}", device.name));
            }
        }
        ActionOutcome::Done
    }

    /// 在事件泵里执行一条匹配到的自动化规则。
    async fn run_automation(&self, rule: &Automation) {
        let mut report = RunReport {
            scene_id: rule.id.clone(),
            name: rule.name.clone(),
            total: 0,
            succeeded: 0,
            failed: 0,
            skipped: Vec::new(),
            errors: Vec::new(),
        };
        for action in &rule.actions {
            match action {
                AutoAction::Scene { scene_id } => {
                    let scene = {
                        let state = self.app_for_current().await;
                        state.scenes.iter().find(|s| &s.id == scene_id).cloned()
                    };
                    match scene {
                        Some(scene) => {
                            let sub = self.execute_scene_definition(&scene).await;
                            Self::merge_report(&mut report, sub);
                        }
                        None => report.skipped.push(SkippedAction {
                            device_id: scene_id.clone(),
                            reason: "场景不存在".into(),
                        }),
                    }
                }
                AutoAction::Device { id, fields } => {
                    report.total += 1;
                    match self.execute_device_action(id, fields).await {
                        ActionOutcome::Done => report.succeeded += 1,
                        ActionOutcome::Skipped(reason) => report.skipped.push(SkippedAction {
                            device_id: id.clone(),
                            reason,
                        }),
                        ActionOutcome::Failed(reason) => {
                            report.failed += 1;
                            report.errors.push(reason);
                        }
                    }
                }
            }
        }

        let ts = now_ms();
        let msg_id = self.next_msg_id("msg");
        let mut body = format!(
            "{} → {} · {} 台设备响应",
            rule.when, rule.then, report.succeeded
        );
        if !report.skipped.is_empty() {
            body.push_str(&format!(" · {} 项跳过", report.skipped.len()));
        }
        if report.failed > 0 {
            body.push_str(&format!(" · {} 项失败", report.failed));
        }
        if report.failed > 0 {
            warn!(rule = %rule.id, errors = ?report.errors, "automation actions failed");
        }
        let title = format!("「{}」已执行", rule.name);
        let icon = rule.icon.clone();
        let color = rule.color.clone();
        let bg = rule.bg.clone();
        let rule_id = rule.id.clone();
        if let Err(e) = self
            .mutate_app(move |state| {
                if let Some(r) = state.automations.iter_mut().find(|a| a.id == rule_id) {
                    r.runs += 1;
                    r.last_ts = Some(ts);
                }
                state.push_message(Message::new(
                    msg_id,
                    MessageKind::Automation,
                    title,
                    body,
                    ts,
                    icon,
                    color,
                    bg,
                ));
                Ok(())
            })
            .await
        {
            warn!(rule = %rule.id, error = %e, "persist automation run failed");
        }
    }

    /// 设备属性变化后的本地联动：安防/报警消息 + 传感器型自动化（上升沿触发）。
    async fn on_state_changed(
        &self,
        device: &Device,
        changed: &serde_json::Map<String, serde_json::Value>,
        now: i64,
    ) {
        if device.device_type == DeviceType::Sensor {
            let alarm = ["alarm", "smoke", "gas", "leak"]
                .iter()
                .any(|k| changed.get(*k).map(is_truthy).unwrap_or(false));
            let opened = matches!(changed.get("open"), Some(serde_json::Value::Bool(true)));
            if alarm || opened {
                let ts = now_ms();
                let msg_id = self.next_msg_id("msg");
                let name = device.name.clone();
                let eco = device.eco.label().to_string();
                let res = self
                    .mutate_app(move |state| {
                        let msg = if alarm {
                            Message::new(
                                msg_id,
                                MessageKind::Security,
                                format!("{name} 检测到异常"),
                                format!("{eco} · 请立即查看并处理"),
                                ts,
                                "alert-triangle",
                                "#C9403F",
                                "#FBE7E7",
                            )
                        } else {
                            let mode = state.security;
                            if mode.is_armed() {
                                Message::new(
                                    msg_id,
                                    MessageKind::Security,
                                    format!("布防期间{name}已打开"),
                                    format!("{} · 请确认是否本人操作", mode.label()),
                                    ts,
                                    "door",
                                    "#C9403F",
                                    "#FBE7E7",
                                )
                            } else {
                                Message::new(
                                    msg_id,
                                    MessageKind::Security,
                                    format!("{name}已打开"),
                                    "已撤防 · 仅记录事件".to_string(),
                                    ts,
                                    "door",
                                    "#1F5A43",
                                    "#E4EFE8",
                                )
                            }
                        };
                        state.push_message(msg);
                        Ok(())
                    })
                    .await;
                if let Err(e) = res {
                    warn!(device_id = %device.id, error = %e, "persist security message failed");
                }
            }
        }

        let rules = self.app_for_current().await.automations;
        let tz = self.registry.home().timezone.clone();
        for rule in rules {
            if !rule.enabled {
                continue;
            }
            let Trigger::Sensor {
                device_id,
                field,
                op,
                value,
            } = &rule.trigger
            else {
                continue;
            };
            if device_id != &device.id || !changed.contains_key(field) {
                continue;
            }
            let actual = device
                .properties
                .get(field)
                .cloned()
                .unwrap_or(serde_json::Value::Null);
            let matched = op.eval(&actual, value);
            if let Some(window) = &rule.window {
                let (Some(start), Some(end)) =
                    (app::parse_hhmm(&window.start), app::parse_hhmm(&window.end))
                else {
                    continue;
                };
                let (_, minute) = app::local_day_minute(now, &tz);
                if !app::in_window(minute, start, end) {
                    // 窗外不记录上升沿，并清掉旧边沿，避免窗内第一次满足条件被吞掉。
                    self.lock_trigger_state().remove(&rule.id);
                    continue;
                }
            }
            let previous = self
                .lock_trigger_state()
                .insert(rule.id.clone(), matched)
                .unwrap_or(false);
            if !(matched && !previous) {
                continue;
            }
            self.run_automation(&rule).await;
        }
    }

    /// 设备上线/离线时生成真实消息（仅状态真正变化时由事件泵调用）。
    async fn on_online_changed(&self, device: &Device, online: bool, ts: i64) {
        let notify = if online {
            self.went_offline
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .remove(&device.id)
        } else {
            self.went_offline
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .insert(device.id.clone());
            true
        };
        if !notify {
            return;
        }
        let msg_id = self.next_msg_id("msg");
        let name = device.name.clone();
        let eco = device.eco.label().to_string();
        let msg = if online {
            Message::new(
                msg_id,
                MessageKind::Device,
                format!("{name}已恢复在线"),
                format!("{eco} · 已重新连接"),
                ts,
                "wifi",
                "#1F5A43",
                "#E4EFE8",
            )
        } else {
            Message::new(
                msg_id,
                MessageKind::Device,
                format!("{name}已离线"),
                format!("{eco} · 请检查 Wi-Fi 或网关"),
                ts,
                "wifi",
                "#C2683A",
                "#FBEBDF",
            )
        };
        if let Err(e) = self
            .mutate_app(move |state| {
                state.push_message(msg);
                Ok(())
            })
            .await
        {
            warn!(device_id = %device.id, error = %e, "persist online message failed");
        }
    }

    /// 切换安防模式并在变化时生成一条真实消息。
    async fn change_security(&self, mode: SecurityMode) -> Result<AppState, AppError> {
        let ts = now_ms();
        let msg_id = self.next_msg_id("msg");
        let (_, state) = self
            .mutate_app(move |state| {
                if state.security != mode {
                    state.security = mode;
                    let (title, body, icon, color, bg) = match mode {
                        SecurityMode::Home => (
                            "已开启在家布防",
                            "布防期间门窗传感器触发会生成告警消息",
                            "shield-check",
                            "#1F5A43",
                            "#E4EFE8",
                        ),
                        SecurityMode::Away => (
                            "已开启离家布防",
                            "布防期间门窗传感器触发会生成告警消息",
                            "shield-lock",
                            "#C2683A",
                            "#FBEBDF",
                        ),
                        SecurityMode::Disarm => (
                            "已撤防",
                            "传感器事件仅记录，不生成告警",
                            "shield",
                            "#5B6472",
                            "#EEF0F3",
                        ),
                    };
                    state.push_message(Message::new(
                        msg_id,
                        MessageKind::Security,
                        title,
                        body,
                        ts,
                        icon,
                        color,
                        bg,
                    ));
                }
                Ok(())
            })
            .await?;
        Ok(state)
    }

    /// 检查并触发到点的定时自动化。由后台任务周期调用，也可在测试里直接调用。
    pub async fn tick_time_triggers(&self, now: i64) {
        let tz = self.registry.home().timezone.clone();
        let (day, minute) = app::local_day_minute(now, &tz);
        let rules = self.app_for_current().await.automations;
        for rule in rules {
            if !rule.enabled {
                continue;
            }
            let Trigger::Time { at } = &rule.trigger else {
                continue;
            };
            let Some(target) = app::parse_hhmm(at) else {
                continue;
            };
            // 到点即触发；调度任务被系统休眠/暂停而错过目标分钟后，在宽限期内补触发一次。
            // 超过宽限期（例如中午才启动进程）不补早晨的规则，避免开机瞬间集中执行。
            const CATCH_UP_MINUTES: u32 = 5;
            if minute < target || minute - target > CATCH_UP_MINUTES {
                continue;
            }
            if let Some(window) = &rule.window {
                let (Some(start), Some(end)) =
                    (app::parse_hhmm(&window.start), app::parse_hhmm(&window.end))
                else {
                    continue;
                };
                if !app::in_window(minute, start, end) {
                    continue;
                }
            }
            {
                let mut fired = self.time_fired.lock().unwrap_or_else(|p| p.into_inner());
                if fired.get(&rule.id).map(|(d, _)| *d) == Some(day) {
                    continue;
                }
                fired.insert(rule.id.clone(), (day, minute));
            }
            self.run_automation(&rule).await;
        }
    }

    /// 启动定时自动化调度任务（每 10 秒检查一次），随 `shutdown` 退出。
    /// 把摄像头主动事件（移动侦测）写入消息中心，并通过实时通道通知前端重新拉取 `/app`。
    /// 模拟模式（无摄像头子系统）返回 `None`。
    pub fn spawn_camera_events(self: &Arc<Self>, shutdown: CancellationToken) -> Option<JoinHandle<()>> {
        let mut rx = self.cameras.as_ref()?.subscribe_events();
        let hub = self.clone();
        Some(tokio::spawn(async move {
            loop {
                tokio::select! {
                    _ = shutdown.cancelled() => break,
                    ev = rx.recv() => match ev {
                        Ok(ev) => hub.on_camera_event(ev).await,
                        Err(broadcast::error::RecvError::Lagged(_)) => continue,
                        Err(broadcast::error::RecvError::Closed) => break,
                    }
                }
            }
            debug!("camera event forwarder finished");
        }))
    }

    async fn on_camera_event(&self, ev: CameraEvent) {
        let CameraEventKind::Motion = ev.kind;
        if !ev.active {
            return;
        }
        {
            let mut last = self.camera_motion_last.lock().unwrap_or_else(|p| p.into_inner());
            let prev = last.get(&ev.camera_id).copied().unwrap_or(0);
            if ev.ts.saturating_sub(prev) < 10_000 {
                return;
            }
            last.insert(ev.camera_id.clone(), ev.ts);
        }
        let msg_id = self.next_msg_id("msg");
        let channel = ev.channel.as_ref().map(|c| format!(" · 通道 {c}")).unwrap_or_default();
        let room = ev.room_name.clone().unwrap_or_else(|| "未分配房间".to_string());
        let msg = Message::new(
            msg_id,
            MessageKind::Security,
            format!("{} 检测到移动", ev.camera_name),
            format!("{room}{channel} · 移动侦测 · 请打开摄像头查看"),
            ev.ts,
            "video",
            "#C2683A",
            "#FBEBDF",
        );
        if let Err(e) = self
            .mutate_app(move |state| {
                state.push_message(msg);
                Ok(())
            })
            .await
        {
            warn!(camera_id = %ev.camera_id, error = %e, "persist camera motion message failed");
            return;
        }
        self.registry.publish_app_changed();
    }

    pub fn spawn_automation_engine(
        self: &Arc<Self>,
        shutdown: CancellationToken,
    ) -> JoinHandle<()> {
        let hub = self.clone();
        tokio::spawn(async move {
            let mut interval = tokio::time::interval(Duration::from_secs(10));
            interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            loop {
                tokio::select! {
                    _ = shutdown.cancelled() => break,
                    _ = interval.tick() => hub.tick_time_triggers(now_ms()).await,
                }
            }
            debug!("automation scheduler finished");
        })
    }
}

/// 单设备动作的执行结局。
enum ActionOutcome {
    Done,
    Skipped(String),
    Failed(String),
}

fn is_truthy(v: &serde_json::Value) -> bool {
    match v {
        serde_json::Value::Bool(b) => *b,
        serde_json::Value::Number(n) => n.as_f64().map(|x| x != 0.0).unwrap_or(false),
        serde_json::Value::String(s) => !s.is_empty() && s != "false" && s != "0",
        _ => false,
    }
}

/// 把前端物模型字段（`on` / `bri` / `ct` / `target` / `mode` / `fan` / `swing` / `pos`）
/// 翻译为该设备可执行的 `(capability, value)` 列表；不支持的字段/能力返回跳过原因。
fn commands_for_action(
    device: &Device,
    fields: &serde_json::Map<String, serde_json::Value>,
) -> Result<Vec<(String, serde_json::Value)>, String> {
    use serde_json::Value;
    if fields.is_empty() {
        return Err(format!("{} 的动作没有任何字段", device.name));
    }
    let has_cap =
        |c: &str| device.capabilities.is_empty() || device.capabilities.iter().any(|x| x == c);
    let mut cmds: Vec<(String, Value)> = Vec::new();
    let mut push = |c: &str, v: Value| -> Result<(), String> {
        if !has_cap(c) {
            return Err(format!("{} 不支持 {c}", device.name));
        }
        cmds.push((c.to_string(), v));
        Ok(())
    };

    if let Some(on) = fields.get("on") {
        let b = on
            .as_bool()
            .ok_or_else(|| format!("{} 的 on 必须是布尔值", device.name))?;
        push(cap::POWER, Value::Bool(b))?;
        // 关闭动作只下发断电，不再下发亮度/温度等（否则可能把设备重新唤醒）。
        if !b {
            return Ok(cmds);
        }
    }
    if let Some(mode) = fields.get("mode") {
        let s = mode
            .as_str()
            .ok_or_else(|| format!("{} 的 mode 必须是字符串", device.name))?;
        push(cap::MODE, Value::String(s.to_string()))?;
    }
    if let Some(target) = fields.get("target") {
        if !target.is_number() {
            return Err(format!("{} 的 target 必须是数字", device.name));
        }
        push(cap::TARGET_TEMP, target.clone())?;
    }
    if let Some(fan) = fields.get("fan") {
        let mut s = fan
            .as_str()
            .ok_or_else(|| format!("{} 的 fan 必须是字符串", device.name))?
            .to_string();
        // 前端用 mid，美居协议用 medium。
        if device.eco == Eco::Midea && s == "mid" {
            s = "medium".into();
        }
        push(cap::FAN_SPEED, Value::String(s))?;
    }
    if let Some(swing) = fields.get("swing") {
        let s = swing
            .as_str()
            .ok_or_else(|| format!("{} 的 swing 必须是字符串", device.name))?;
        push(cap::SWING, Value::String(s.to_string()))?;
    }
    if let Some(bri) = fields.get("bri") {
        if !bri.is_number() {
            return Err(format!("{} 的 bri 必须是数字", device.name));
        }
        push(cap::BRIGHTNESS, bri.clone())?;
    }
    if let Some(ct) = fields.get("ct") {
        if !ct.is_number() {
            return Err(format!("{} 的 ct 必须是数字", device.name));
        }
        push(cap::COLOR_TEMP, ct.clone())?;
    }
    if let Some(pos) = fields.get("pos") {
        if !pos.is_number() {
            return Err(format!("{} 的 pos 必须是数字", device.name));
        }
        push(cap::POSITION, pos.clone())?;
    }
    Ok(cmds)
}

/// 校验家庭名称（1–40 个字符，不含控制字符）。
fn validate_home_name(name: &str) -> Result<String, AppError> {
    let name = name.trim();
    if name.is_empty() || name.chars().count() > 40 {
        return Err(AppError::Invalid("家庭名称需为 1–40 个字符".into()));
    }
    if name.chars().any(|c| c.is_control()) {
        return Err(AppError::Invalid("家庭名称不能包含控制字符".into()));
    }
    Ok(name.to_string())
}

#[async_trait]
impl HubBackend for Hub {
    fn snapshot(&self) -> HomeSnapshot {
        let mut snap = self.registry.snapshot();
        let hs = self.homes.read().unwrap().clone();
        let current = hs.current_home_id.clone();
        snap.home = hs.current_info(&snap.home.timezone);
        let overrides = self.room_overrides.read().unwrap();
        for device in &mut snap.devices {
            // 设备归属按 home 过滤：空归属或已删除家庭归默认家庭。
            device.home_id = hs.effective_home_id(&device.home_id);
            if let Some((room_id, room_name)) = overrides.get(&device.id) {
                device.room_id = room_id.clone();
                device.room_name = Some(room_name.clone());
            }
        }
        drop(overrides);
        snap.devices.retain(|d| d.home_id == current);
        snap.display_prefs = self.display_prefs.read().unwrap().clone();
        snap
    }

    fn subscribe(&self) -> broadcast::Receiver<RegistryEvent> {
        self.registry.subscribe()
    }

    fn adapters(&self) -> Vec<AdapterHealth> {
        self.adapters
            .read()
            .unwrap()
            .iter()
            .map(|a| a.health())
            .collect()
    }

    fn ping(&self) -> bool {
        true
    }

    fn simulated(&self) -> bool {
        self.simulated
    }

    // ------------------------------------------------------------------
    // 多家庭
    // ------------------------------------------------------------------

    async fn homes(&self) -> Result<HomesState, AppError> {
        Ok(self.homes_snapshot())
    }

    async fn current_home(&self) -> Result<HomeInfo, AppError> {
        Ok(self.home_info())
    }

    async fn create_home(&self, name: String) -> Result<HomesState, AppError> {
        let name = validate_home_name(&name)?;
        let mut hs = self.homes_snapshot();
        let base = format!("home-{}", now_ms());
        let mut id = base.clone();
        let mut n = 2u32;
        while hs.homes.iter().any(|h| h.id == id) {
            id = format!("{base}-{n}");
            n += 1;
        }
        hs.homes.push(Home {
            id: id.clone(),
            name,
            created_at: now_ms(),
        });
        self.persist_homes(&hs).await?;
        *self.homes.write().unwrap() = hs.clone();
        self.apps.lock().await.entry(id).or_default();
        self.registry.publish_homes_changed();
        Ok(hs)
    }

    async fn rename_home(&self, id: &str, name: String) -> Result<HomesState, AppError> {
        let name = validate_home_name(&name)?;
        let mut hs = self.homes_snapshot();
        let Some(home) = hs.homes.iter_mut().find(|h| h.id == id) else {
            return Err(AppError::NotFound(format!("家庭 {id} 不存在")));
        };
        if home.name == name {
            return Ok(hs);
        }
        home.name = name;
        self.persist_homes(&hs).await?;
        let is_current = hs.current_home_id == id;
        *self.homes.write().unwrap() = hs.clone();
        if is_current {
            self.registry.set_home(hs.current_info(&self.registry.home().timezone));
        }
        self.registry.publish_homes_changed();
        Ok(hs)
    }

    async fn delete_home(&self, id: &str) -> Result<HomesState, AppError> {
        let mut hs = self.homes_snapshot();
        if !hs.homes.iter().any(|h| h.id == id) {
            return Err(AppError::NotFound(format!("家庭 {id} 不存在")));
        }
        if hs.homes.len() <= 1 {
            return Err(AppError::Invalid("至少保留一个家庭".into()));
        }
        hs.homes.retain(|h| h.id != id);
        if hs.current_home_id == id {
            hs.current_home_id = hs.homes[0].id.clone();
        }
        let default_id = hs.homes[0].id.clone();
        self.persist_homes(&hs).await?;
        *self.homes.write().unwrap() = hs.clone();
        // 清理被删家庭的应用状态（内存 + SQLite）。
        self.apps.lock().await.remove(id);
        if let Some(store) = self.store.clone() {
            let key = app_state_key(id);
            let _ = tokio::task::spawn_blocking(move || store.delete_setting(&key)).await;
        }
        // 被删家庭的设备回归默认家庭并持久化归属。
        let orphans: Vec<Device> = self
            .registry
            .devices()
            .into_iter()
            .filter(|d| d.home_id == id)
            .collect();
        for mut dev in orphans {
            dev.home_id = default_id.clone();
            self.registry.upsert_device(dev.clone());
            self.persist_device(dev).await;
        }
        self.registry.set_home(hs.current_info(&self.registry.home().timezone));
        self.registry.publish_homes_changed();
        Ok(hs)
    }

    async fn select_home(&self, id: &str) -> Result<HomesState, AppError> {
        let mut hs = self.homes_snapshot();
        if !hs.homes.iter().any(|h| h.id == id) {
            return Err(AppError::NotFound(format!("家庭 {id} 不存在")));
        }
        if hs.current_home_id == id {
            return Ok(hs);
        }
        hs.current_home_id = id.to_string();
        self.persist_homes(&hs).await?;
        *self.homes.write().unwrap() = hs.clone();
        self.registry.set_home(hs.current_info(&self.registry.home().timezone));
        self.registry.publish_homes_changed();
        Ok(hs)
    }

    async fn set_device_home(&self, device_id: &str, home_id: &str) -> Result<Device, AppError> {
        if !self.homes.read().unwrap().homes.iter().any(|h| h.id == home_id) {
            return Err(AppError::NotFound(format!("家庭 {home_id} 不存在")));
        }
        let Some(mut device) = self.registry.get(device_id) else {
            return Err(AppError::NotFound(format!("设备 {device_id} 不存在")));
        };
        if device.home_id == home_id {
            return Ok(device);
        }
        device.home_id = home_id.to_string();
        self.registry.upsert_device(device.clone());
        self.persist_device(device.clone()).await;
        self.registry.publish_homes_changed();
        Ok(device)
    }

    async fn app_state(&self) -> Result<AppState, AppError> {
        // 等待正在进行的写操作完成，而不是把“正忙”当成 500 返回给读接口。
        Ok(self.app_for_current().await)
    }

    async fn save_scene(&self, scene: Scene) -> Result<AppState, AppError> {
        let scene = app::validate_scene(scene)?;
        let (_, state) = self
            .mutate_app(move |state| {
                match state.scenes.iter_mut().find(|s| s.id == scene.id) {
                    Some(existing) => *existing = scene,
                    None => {
                        if state.scenes.len() >= MAX_SCENES {
                            return Err(AppError::Invalid(format!(
                                "场景数量已达上限（{MAX_SCENES} 个）"
                            )));
                        }
                        state.scenes.push(scene);
                    }
                }
                Ok(())
            })
            .await?;
        Ok(state)
    }

    async fn delete_scene(&self, id: &str) -> Result<AppState, AppError> {
        let id = id.to_string();
        let (_, state) = self
            .mutate_app(move |state| {
                let before = state.scenes.len();
                state.scenes.retain(|s| s.id != id);
                if state.scenes.len() == before {
                    return Err(AppError::NotFound(format!("场景 {id} 不存在")));
                }
                Ok(())
            })
            .await?;
        Ok(state)
    }

    async fn run_scene(&self, id: &str) -> Result<RunReport, AppError> {
        let scene = {
            let state = self.app_for_current().await;
            state
                .scenes
                .iter()
                .find(|s| s.id == id)
                .cloned()
                .ok_or_else(|| AppError::NotFound(format!("场景 {id} 不存在")))?
        };
        Ok(self.execute_scene_definition(&scene).await)
    }

    async fn save_automation(&self, automation: Automation) -> Result<AppState, AppError> {
        let automation = app::validate_automation(automation)?;
        let id = automation.id.clone();
        let (_, state) = self
            .mutate_app(move |state| {
                match state.automations.iter_mut().find(|a| a.id == automation.id) {
                    Some(existing) => {
                        // 运行统计由中枢维护，客户端提交的值不覆盖。
                        let runs = existing.runs;
                        let last_ts = existing.last_ts;
                        *existing = automation;
                        existing.runs = runs;
                        existing.last_ts = last_ts;
                    }
                    None => {
                        if state.automations.len() >= MAX_AUTOMATIONS {
                            return Err(AppError::Invalid(format!(
                                "自动化数量已达上限（{MAX_AUTOMATIONS} 条）"
                            )));
                        }
                        let mut fresh = automation;
                        fresh.runs = 0;
                        fresh.last_ts = None;
                        state.automations.push(fresh);
                    }
                }
                Ok(())
            })
            .await?;
        // 规则条件可能已变化，边沿检测重新开始。
        self.reset_sensor_edge(&id);
        Ok(state)
    }

    async fn delete_automation(&self, id: &str) -> Result<AppState, AppError> {
        let id = id.to_string();
        let (_, state) = self
            .mutate_app({
                let id = id.clone();
                move |state| {
                    let before = state.automations.len();
                    state.automations.retain(|a| a.id != id);
                    if state.automations.len() == before {
                        return Err(AppError::NotFound(format!("自动化 {id} 不存在")));
                    }
                    Ok(())
                }
            })
            .await?;
        self.forget_rule_memory(&id);
        Ok(state)
    }

    async fn set_automation_enabled(&self, id: &str, enabled: bool) -> Result<AppState, AppError> {
        let id = id.to_string();
        let rule_id = id.clone();
        let (_, state) = self
            .mutate_app(move |state| {
                let target = id.clone();
                let rule = state
                    .automations
                    .iter_mut()
                    .find(|a| a.id == target)
                    .ok_or_else(|| AppError::NotFound(format!("自动化 {target} 不存在")))?;
                rule.enabled = enabled;
                Ok(())
            })
            .await?;
        // 重新启用后，条件需要重新从“假”变为“真”才会再次触发。
        self.reset_sensor_edge(&rule_id);
        Ok(state)
    }

    async fn set_security(&self, mode: SecurityMode) -> Result<AppState, AppError> {
        self.change_security(mode).await
    }

    async fn mark_messages_read(&self, id: Option<String>) -> Result<AppState, AppError> {
        let (_, state) = self
            .mutate_app(move |state| {
                if let Some(target) = id.as_deref() {
                    if !state.messages.iter().any(|m| m.id == target) {
                        return Err(AppError::NotFound(format!("消息 {target} 不存在")));
                    }
                }
                for msg in state.messages.iter_mut() {
                    if id.as_deref().map(|x| x == msg.id).unwrap_or(true) {
                        msg.read = true;
                    }
                }
                Ok(())
            })
            .await?;
        Ok(state)
    }

    async fn clear_messages(&self) -> Result<AppState, AppError> {
        let (_, state) = self
            .mutate_app(|state| {
                state.messages.clear();
                Ok(())
            })
            .await?;
        Ok(state)
    }

    async fn account_bindings(&self) -> Result<Vec<AccountBindingView>, AppError> {
        match self.store() {
            Some(store) => {
                let xiaomi_connected = self.eco_health(Eco::Mijia).map(|h| h.connected).unwrap_or(false);
                crate::account::reconcile_xiaomi_binding(store, xiaomi_connected);
                // 账号页每次刷新顺带触发一轮节流的自动发现：之前绑定过但当时不在局域网的设备，
                // 只要后来上线就会被自动接入，不再需要用户手点“填写 IP”。
                crate::account::heal_pending_accounts(self, store);
                let mut bindings = crate::account::list_bindings(store);
                // 账号页展示的“已接入设备数”以本地注册表为准：适配器真正连上并拉到
                // 设备后才会体现在这里，而不是只信绑定当时云端返回的总数。
                let devices = self.registry.devices();
                for binding in &mut bindings {
                    let eco = match binding.ecosystem.as_str() {
                        "xiaomi" | "mijia" => Eco::Mijia,
                        "midea" => Eco::Midea,
                        "gree" => Eco::Gree,
                        _ => continue,
                    };
                    let connected = devices.iter().filter(|d| d.eco == eco).count();
                    binding.connected_devices = connected;
                    for cd in &mut binding.cloud_devices {
                        // 米家多路开关在云端会以 `557975889.s2` / `.s3` 形式列出其余几路，
                        // 本地注册表里它们是同一台设备的不同 service，这里按主设备 ID 判定已接入。
                        let base_id = cd.device_id.split(".s").next().unwrap_or(&cd.device_id);
                        cd.connected = devices
                            .iter()
                            .any(|d| {
                                d.id == cd.device_id
                                    || d.id.ends_with(&cd.device_id)
                                    || (base_id != cd.device_id && d.id.ends_with(base_id))
                            });
                    }
                    // 云端总数（曾为 19）包含网关自身、未挂到中枢/仅蓝牙/未对本地暴露的设备；
                    // 页面统一展示本地实际纳管数，避免“我的”写 12、账号页写 12/19 的对不上。
                    // 米家云端清单含网关、仅蓝牙与子设备，总数统一按本地实际纳管数展示；
                    // 格力/美的云端清单就是真实设备总数，保留原值，避免「2/2 已连接」却列出 3 台的矛盾。
                    if connected > 0 && matches!(binding.ecosystem.as_str(), "xiaomi" | "mijia") {
                        binding.devices = connected;
                    }
                }
                Ok(bindings)
            }
            None => Ok(Vec::new()),
        }
    }

    async fn bind_account(&self, req: BindAccountRequest) -> Result<BindAccountResult, AppError> {
        crate::account::bind_account(self, req).await
    }

    async fn start_account_oauth(&self, req: OAuthStartRequest) -> Result<OAuthStartView, AppError> {
        let store = self
            .store()
            .ok_or_else(|| AppError::Unsupported("模拟模式不支持账号绑定".into()))?;
        let mut view = crate::account::start_xiaomi_oauth(store, req).await?;
        view.auto_callback = crate::xiaomi_callback::is_active();
        Ok(view)
    }

    async fn complete_account_oauth(
        &self,
        eco: &str,
        req: OAuthCompleteRequest,
    ) -> Result<BindAccountResult, AppError> {
        let store = self
            .store()
            .ok_or_else(|| AppError::Unsupported("模拟模式不支持账号绑定".into()))?;
        match eco.trim().to_ascii_lowercase().as_str() {
            "xiaomi" | "mijia" => crate::account::complete_xiaomi_oauth(self, store, req).await,
            other => Err(AppError::Invalid(format!("{other} 不使用 OAuth 授权流程"))),
        }
    }

    async fn renew_account(&self, eco: &str) -> Result<AccountBindingView, AppError> {
        let store = self
            .store()
            .ok_or_else(|| AppError::Unsupported("模拟模式不支持账号续期".into()))?;
        crate::account::renew_binding(store, eco, true).await
    }

    async fn sync_account(&self, eco: &str) -> Result<dwell_api::AccountSyncResult, AppError> {
        let store = self
            .store()
            .ok_or_else(|| AppError::Unsupported("模拟模式不支持云端同步".into()))?;
        let mut result = crate::account::sync_binding(store, eco).await?;
        // 同步后按本地注册表校正“已接入”标记，和列表接口保持一致。
        if let Ok(mut bindings) = self.account_bindings().await {
            if let Some(v) = bindings.drain(..).find(|b| b.ecosystem == result.binding.ecosystem) {
                result.binding = v;
            }
        }
        Ok(result)
    }

    async fn attach_account_device(
        &self,
        eco: &str,
        req: dwell_api::AttachDeviceRequest,
    ) -> Result<BindAccountResult, AppError> {
        let store = self
            .store()
            .ok_or_else(|| AppError::Unsupported("模拟模式不支持账号设备接入".into()))?;
        let mut result = crate::account::attach_account_device(self, store, eco, req).await?;
        if let Ok(mut bindings) = self.account_bindings().await {
            if let Some(v) = bindings.drain(..).find(|b| b.ecosystem == result.binding.ecosystem) {
                result.binding = v;
            }
        }
        Ok(result)
    }

    async fn discover_account_devices(
        &self,
        eco: &str,
        req: AccountDiscoverRequest,
    ) -> Result<AccountDiscoverResult, AppError> {
        crate::account::discover_account_devices(eco, req).await
    }

    async fn set_device_room(
        &self,
        id: &str,
        room_id: Option<String>,
        room_name: String,
    ) -> Result<Device, AppError> {
        let mut device = self
            .registry
            .get(id)
            .ok_or_else(|| AppError::NotFound(format!("设备 {id} 不存在")))?;
        if room_name.is_empty() {
            if let Some(store) = self.store() {
                store
                    .save_device_room(id, None, "")
                    .map_err(|e| AppError::Persist(format!("保存房间失败：{e}")))?;
            }
            self.room_overrides.write().unwrap().remove(id);
            return Ok(self.registry.get(id).unwrap_or(device));
        }
        if room_name.chars().count() > 24 {
            return Err(AppError::Invalid("房间名称不能超过 24 个字".into()));
        }
        if let Some(store) = self.store() {
            store
                .save_device_room(id, room_id.as_deref(), &room_name)
                .map_err(|e| AppError::Persist(format!("保存房间失败：{e}")))?;
        }
        self.room_overrides
            .write()
            .unwrap()
            .insert(id.to_string(), (room_id.clone(), room_name.clone()));
        device.room_id = room_id;
        device.room_name = Some(room_name);
        Ok(device)
    }

    async fn set_device_display(
        &self,
        id: &str,
        mode: &str,
    ) -> Result<HashMap<String, String>, AppError> {
        if mode != "split" && mode != "merged" {
            return Err(AppError::Invalid(format!(
                "不支持的显示方式 `{mode}`，只能是 split 或 merged"
            )));
        }
        let device = self
            .registry
            .get(id)
            .ok_or_else(|| AppError::NotFound(format!("设备 {id} 不存在")))?;
        let multi_gang = device
            .capabilities
            .iter()
            .any(|c| c == "power2" || c == "power3");
        if mode == "split" && !multi_gang {
            return Err(AppError::Invalid(format!(
                "{} 不是多路开关，不能拆分显示",
                device.name
            )));
        }
        let key = format!("display.{id}");
        if let Some(store) = self.store() {
            let r = if mode == "merged" {
                store.delete_setting(&key).map(|_| ())
            } else {
                store.set_setting(&key, mode)
            };
            r.map_err(|e| AppError::Persist(format!("保存显示方式失败：{e}")))?;
        }
        let mut prefs = self.display_prefs.write().unwrap();
        if mode == "merged" {
            prefs.remove(id);
        } else {
            prefs.insert(id.to_string(), mode.to_string());
        }
        Ok(prefs.clone())
    }

    async fn cameras(&self) -> Result<Vec<CameraInfo>, CameraError> {
        Ok(self.camera_manager()?.infos().await)
    }

    async fn add_camera(&self, cfg: CameraConfig) -> Result<CameraInfo, CameraError> {
        let cams = self.camera_manager()?;
        let info = cams.add(cfg).await?;
        self.persist_cameras().await;
        Ok(info)
    }

    async fn remove_camera(&self, id: &str) -> Result<(), CameraError> {
        let cams = self.camera_manager()?;
        if cams.remove(id).await {
            self.persist_cameras().await;
            Ok(())
        } else {
            Err(CameraError::NotFound(id.to_string()))
        }
    }

    async fn refresh_camera(&self, id: &str) -> Result<CameraInfo, CameraError> {
        self.camera_manager()?.refresh(id).await
    }

    async fn update_camera_settings(
        &self,
        id: &str,
        patch: dwell_camera::CameraSettingsPatch,
    ) -> Result<CameraInfo, CameraError> {
        let info = self.camera_manager()?.update_settings(id, patch).await?;
        self.persist_cameras().await;
        Ok(info)
    }

    async fn discover_cameras(&self, timeout_ms: u64) -> Result<Vec<DiscoveredCamera>, CameraError> {
        Ok(self.camera_manager()?.discover(timeout_ms).await)
    }

    async fn camera_snapshot(&self, id: &str) -> Result<(String, Vec<u8>), CameraError> {
        // 内容类型留空，由 API 层按魔数嗅探（JPEG / PNG / WebP）
        Ok((String::new(), self.camera_manager()?.snapshot(id).await?))
    }

    async fn camera_ptz(&self, id: &str, cmd: PtzCommand) -> Result<(), CameraError> {
        self.camera_manager()?.ptz(id, cmd).await
    }

    async fn camera_live(&self, id: &str, channel: Option<&str>) -> Result<LiveSubscription, CameraError> {
        self.camera_manager()?.subscribe_live(id, channel).await
    }

    async fn camera_gb_info(&self) -> Result<Option<GbPlatformInfo>, CameraError> {
        match &self.cameras {
            Some(c) => Ok(c.gb_platform_info().await),
            None => Ok(None),
        }
    }

    async fn camera_presets(&self, id: &str) -> Result<Vec<PtzPreset>, CameraError> {
        self.camera_manager()?.presets(id).await
    }

    async fn camera_save_preset(&self, id: &str, name: &str) -> Result<PtzPreset, CameraError> {
        self.camera_manager()?.save_preset(id, name).await
    }

    async fn camera_goto_preset(&self, id: &str, token: &str) -> Result<(), CameraError> {
        self.camera_manager()?.goto_preset(id, token).await
    }

    async fn camera_delete_preset(&self, id: &str, token: &str) -> Result<(), CameraError> {
        self.camera_manager()?.delete_preset(id, token).await
    }

    async fn camera_set_recording(
        &self,
        id: &str,
        on: bool,
        channel: Option<&str>,
    ) -> Result<CameraInfo, CameraError> {
        self.camera_manager()?
            .set_recording(id, on, channel.map(str::to_string))
            .await
    }

    async fn camera_recordings(&self, id: &str) -> Result<Vec<RecordingSegment>, CameraError> {
        // 先确认摄像头存在（不存在返回 NotFound，而不是空列表）
        if self.camera_manager()?.info(id).await.is_none() {
            return Err(CameraError::NotFound(id.to_string()));
        }
        Ok(self.camera_manager()?.recordings(id).await)
    }

    async fn camera_recording_file(&self, id: &str, segment_id: &str) -> Result<Vec<u8>, CameraError> {
        self.camera_manager()?.recording_file(id, segment_id).await
    }

    async fn camera_start_talk(&self, id: &str) -> Result<TalkSession, CameraError> {
        self.camera_manager()?.start_talk(id).await
    }

    fn camera_subscribe_events(&self) -> Option<broadcast::Receiver<CameraEvent>> {
        self.cameras.as_ref().map(|c| c.subscribe_events())
    }

    async fn camera_events(
        &self,
        filter: dwell_camera::EventFilter,
    ) -> Result<Vec<dwell_camera::CameraEventRecord>, CameraError> {
        match &self.cameras {
            Some(c) => Ok(c.events(&filter).await),
            None => Ok(Vec::new()),
        }
    }

    async fn camera_event_thumbnail(&self, event_id: &str) -> Result<Vec<u8>, CameraError> {
        match &self.cameras {
            Some(c) => c.event_thumbnail(event_id).await,
            None => Err(CameraError::NotFound(format!("事件 {event_id}"))),
        }
    }

    async fn nvr_recordings(
        &self,
        filter: dwell_camera::RecordingFilter,
    ) -> Result<Vec<dwell_camera::RecordingSegment>, CameraError> {
        match &self.cameras {
            Some(c) => Ok(c.timeline(&filter).await),
            None => Ok(Vec::new()),
        }
    }

    async fn nvr_overview(&self) -> Result<dwell_camera::NvrOverview, CameraError> {
        match &self.cameras {
            Some(c) => Ok(c.overview().await),
            None => Ok(dwell_camera::NvrOverview { generated_at: dwell_core::now_ms(), ..Default::default() }),
        }
    }

    async fn camera_cleanup(&self) -> Result<Vec<dwell_camera::RecordingSegment>, CameraError> {
        match &self.cameras {
            Some(c) => Ok(c.enforce_retention().await),
            None => Ok(Vec::new()),
        }
    }

    async fn setup_status(&self) -> Result<dwell_api::SetupStatus, AppError> {
        let completed = self
            .store
            .as_ref()
            .and_then(|s| s.get_setting("setup.completed").ok().flatten())
            .map(|v| v == "1")
            .unwrap_or(false);
        let auto_update = self
            .update
            .as_ref()
            .map(|u| u.auto_update())
            .unwrap_or(false);
        let platform = std::env::var("DWELL_PLATFORM")
            .ok()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| {
                if std::env::var("DWELL_SUPERVISED").ok().as_deref() == Some("1") {
                    "fnos".to_string()
                } else {
                    "standalone".to_string()
                }
            });
        let devices = self.registry.devices().len();
        let accounts = self.account_bindings().await.map(|v| v.len()).unwrap_or(0);
        let cameras = self.cameras().await.map(|v| v.len()).unwrap_or(0);
        // 只有全新安装（未完成引导、且没有任何设备 / 账号 / 摄像头）才进入首次配置引导；
        // 从旧版本升级上来、已经有数据的家庭不会再被打扰。
        let fresh = devices == 0 && accounts == 0 && cameras == 0;
        Ok(dwell_api::SetupStatus {
            needs_setup: !completed && !self.simulated && fresh,
            completed,
            simulated: self.simulated,
            version: dwell_api::current_version(),
            home: self.registry.home(),
            devices,
            accounts,
            cameras,
            auto_update,
            platform,
            data_dir: self.data_dir.as_ref().map(|d| d.display().to_string()),
        })
    }

    async fn complete_setup(
        &self,
        req: dwell_api::SetupCompleteRequest,
    ) -> Result<dwell_api::SetupStatus, AppError> {
        let Some(store) = &self.store else {
            return Err(AppError::Unsupported(
                "backend does not support setup wizard".into(),
            ));
        };
        let mut home = self.registry.home();
        if let Some(name) = req.home_name.as_deref() {
            let name = name.trim();
            if name.is_empty() || name.chars().count() > 32 {
                return Err(AppError::Invalid("家庭名称需为 1–32 个字符".into()));
            }
            if name.chars().any(|c| c.is_control()) {
                return Err(AppError::Invalid("家庭名称不能包含控制字符".into()));
            }
            home.name = name.to_string();
        }
        if let Some(tz) = req.timezone.as_deref() {
            let tz = tz.trim();
            if tz.is_empty()
                || tz.len() > 64
                || !tz
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, '/' | '_' | '-' | '+'))
            {
                return Err(AppError::Invalid("时区格式无效（例如 Asia/Shanghai）".into()));
            }
            home.timezone = tz.to_string();
        }
        self.registry.set_home(home.clone());
        {
            let mut hs = self.homes.write().unwrap();
            let cur = hs.current_home_id.clone();
            if let Some(h) = hs.homes.iter_mut().find(|h| h.id == cur) {
                h.name = home.name.clone();
            }
            let json = serde_json::to_string(&*hs).map_err(|e| AppError::Persist(e.to_string()))?;
            store
                .set_setting(HOMES_STATE_KEY, &json)
                .map_err(|e| AppError::Persist(e.to_string()))?;
        }
        let profile = serde_json::to_string(&home).map_err(|e| AppError::Persist(e.to_string()))?;
        store
            .set_setting("home.profile", &profile)
            .map_err(|e| AppError::Persist(e.to_string()))?;
        if let Some(enabled) = req.auto_update {
            let source = self
                .update
                .as_ref()
                .map(|u| u.source())
                .unwrap_or_else(|| "auto".to_string());
            if let Some(update) = &self.update {
                update.set_auto_update(enabled);
            }
            let cfg = serde_json::json!({ "auto_update": enabled, "source": source }).to_string();
            store
                .set_setting("update.config", &cfg)
                .map_err(|e| AppError::Persist(e.to_string()))?;
        }
        store
            .set_setting("setup.completed", "1")
            .map_err(|e| AppError::Persist(e.to_string()))?;
        self.registry.publish_app_changed();
        self.setup_status().await
    }

    async fn update_status(&self) -> Result<dwell_api::UpdateStatus, AppError> {
        self.update
            .as_ref()
            .map(|u| u.status())
            .ok_or_else(|| AppError::Unsupported("backend does not support updates".into()))
    }

    async fn check_update(&self) -> Result<dwell_api::UpdateStatus, AppError> {
        let update = self
            .update
            .as_ref()
            .ok_or_else(|| AppError::Unsupported("backend does not support updates".into()))?;
        Ok(update.check().await)
    }

    async fn apply_update(&self) -> Result<dwell_api::UpdateStatus, AppError> {
        let update = self
            .update
            .as_ref()
            .ok_or_else(|| AppError::Unsupported("backend does not support updates".into()))?;
        update.apply().await.map_err(AppError::Invalid)
    }

    async fn save_update_settings(
        &self,
        auto_update: bool,
        source: Option<String>,
    ) -> Result<dwell_api::UpdateStatus, AppError> {
        let update = self
            .update
            .as_ref()
            .ok_or_else(|| AppError::Unsupported("backend does not support updates".into()))?;
        if let Some(src) = source.as_deref() {
            update.set_source(src).map_err(AppError::Invalid)?;
        }
        update.set_auto_update(auto_update);
        if let Some(store) = &self.store {
            let cfg = serde_json::json!({
                "auto_update": auto_update,
                "source": update.source(),
            })
            .to_string();
            store
                .set_setting("update.config", &cfg)
                .map_err(|e| AppError::Persist(e.to_string()))?;
        }
        Ok(update.status())
    }

    fn member_policy(&self) -> dwell_api::MemberPolicy {
        *self.member_policy.read().unwrap()
    }

    fn set_member_policy(&self, policy: dwell_api::MemberPolicy) -> Result<(), AppError> {
        if let Some(store) = &self.store {
            store
                .set_setting(ACCESS_SETTING_KEY, policy.as_str())
                .map_err(|e| AppError::Persist(e.to_string()))?;
        }
        *self.member_policy.write().unwrap() = policy;
        Ok(())
    }

    async fn command(&self, cmd: DeviceCommand) -> Ack {
        let device = self.registry.get(&cmd.device_id);
        let ack = match device {
            None => Ack::err(&cmd, AckCode::Invalid, "device not found", now_ms()),
            Some(dev) if self.homes.read().unwrap().effective_home_id(&dev.home_id) != self.current_home_id() => {
                Ack::err(&cmd, AckCode::Invalid, "device does not belong to current home", now_ms())
            }
            Some(dev) => {
                let managed = {
                    let routes = self.routes.read().unwrap();
                    routes
                        .get(&dev.eco)
                        .and_then(|i| self.adapters.read().unwrap().get(*i).cloned())
                };
                match managed {
                    None => Ack::err(
                        &cmd,
                        AckCode::Unsupported,
                        format!("no adapter for eco {}", dev.eco.as_str()),
                        now_ms(),
                    ),
                    Some(managed) => match managed.adapter.command(cmd.clone()).await {
                        Ok(()) => Ack::ok(&cmd, now_ms()),
                        Err(e) => {
                            let code = e.ack_code();
                            debug!(device_id = %cmd.device_id, capability = %cmd.capability, code = ?code, error = %e, "command rejected");
                            Ack::err(&cmd, code, e.to_string(), now_ms())
                        }
                    },
                }
            }
        };
        self.registry.publish_ack(ack.clone());
        ack
    }

    // ------------------------------------------------------------------
    // ESP32 / ESP8266 自研设备（dwell-diy）
    // ------------------------------------------------------------------

    async fn diy_devices(&self) -> Result<Vec<DiyDeviceView>, DiyError> {
        match &self.diy {
            Some(diy) => Ok(diy.views()),
            None => Ok(Vec::new()),
        }
    }

    async fn diy_pair(&self, req: DiyPairRequest) -> Result<DiyDeviceView, DiyError> {
        let diy = self.diy()?;
        // 1) 先用请求字段构造配置并校验（host / port / token / kind / room_name）。
        let mut cfg = DiyDeviceConfig {
            device_id: String::new(),
            host: req.host,
            port: req.port,
            name: req.name,
            kind: req.kind,
            room_name: req.room_name,
            room_id: None,
            chip: req.chip,
            proto: req.proto.unwrap_or_else(|| dwell_diy::PROTO_HTTP.to_string()),
            mqtt_topic: req.mqtt_topic,
            added_at: 0,
        };
        cfg.normalize()?;
        let token = dwell_diy::normalize_token(&req.token)?;
        // 2) 探测 `GET /api/v1/info`：失败则不保存任何配置。
        let meta = DiyAdapter::probe(&cfg.host, cfg.port, &token).await?;
        cfg.device_id = meta.device_id.clone();
        if cfg.name.is_empty() {
            cfg.name = meta
                .name
                .clone()
                .filter(|n| !n.trim().is_empty())
                .unwrap_or_else(|| cfg.device_id.clone());
        }
        if cfg.chip.is_none() {
            cfg.chip = Some(infer_diy_chip(None, meta.model.as_deref()));
        }
        if let Some(room) = cfg.room_name.clone() {
            cfg.room_id = Some(diy_room_id(&room));
        }
        let existing = diy.configs().into_iter().find(|c| c.device_id == cfg.device_id);
        cfg.added_at = existing
            .as_ref()
            .map(|c| c.added_at)
            .filter(|t| *t > 0)
            .unwrap_or_else(now_ms);
        if cfg.room_name.is_none() {
            if let Some(old) = &existing {
                cfg.room_name = old.room_name.clone();
                cfg.room_id = old.room_id.clone();
            }
        }
        cfg.normalize()?;
        // 3) 保存 token（vault）与配置（settings）。
        if let Some(store) = self.store() {
            store
                .put_secret(&dwell_diy::token_secret_name(&cfg.device_id), token.as_bytes())
                .map_err(|e| DiyError::Internal(format!("保存配对 token 失败：{e}")))?;
        }
        diy.set_device(cfg.clone(), token);
        self.persist_diy().await;
        // 4) 立即轮询一次并写入设备影子；轮询失败不算配对失败（设备已保存，错误显示在视图里）。
        let _ = diy.poll_now(&cfg.device_id).await;
        if let Some(dev) = diy.current_device(&cfg.device_id) {
            self.registry.upsert_device(dev.clone());
            self.persist_device(dev).await;
        }
        diy.view(&cfg.device_id)
            .ok_or_else(|| DiyError::Internal("配对后无法读取设备视图".to_string()))
    }

    async fn diy_remove(&self, id: &str) -> Result<(), DiyError> {
        let diy = self.diy()?;
        let native = dwell_diy::native_id(id).to_string();
        if !diy.remove_device(&native) {
            return Err(DiyError::NotFound(id.to_string()));
        }
        if let Some(store) = self.store() {
            if let Err(e) = store.delete_secret(&dwell_diy::token_secret_name(&native)) {
                warn!(device_id = %native, error = %e, "删除自研设备 token 失败");
            }
        }
        self.persist_diy().await;
        let shadow_id = dwell_diy::model_id(&native);
        self.registry.remove_device(&shadow_id);
        self.delete_device(shadow_id).await;
        Ok(())
    }

    async fn diy_test(&self, id: &str) -> Result<DiyDeviceView, DiyError> {
        let diy = self.diy()?;
        let native = dwell_diy::native_id(id).to_string();
        let view = diy.test_device(&native).await?;
        if let Some(dev) = diy.current_device(&native) {
            self.registry.upsert_device(dev.clone());
            self.persist_device(dev).await;
        }
        Ok(view)
    }

    // ------------------------------------------------------------------
    // 能源模块（dwell-energy）：手工导入 / 本地计量读数，不做任何实时估算
    // ------------------------------------------------------------------

    async fn energy_summary(&self) -> Result<EnergySummary, AppError> {
        let readings = self.energy.read().unwrap().clone();
        Ok(dwell_energy::summarize(&readings))
    }

    async fn energy_import(&self, body: &str) -> Result<dwell_api::EnergyImportResult, AppError> {
        let parsed = dwell_energy::parse_import(body).map_err(|e| AppError::Invalid(e.to_string()))?;
        let mut guard = self.energy.write().unwrap();
        let mut seen: HashSet<(i64, &'static str, u64, Option<u64>)> = guard
            .iter()
            .map(|r| (r.ts, r.kind.as_str(), r.value.to_bits(), r.cost.map(f64::to_bits)))
            .collect();
        let mut added = 0usize;
        let mut skipped = 0usize;
        for r in parsed {
            let key = (r.ts, r.kind.as_str(), r.value.to_bits(), r.cost.map(f64::to_bits));
            if !seen.insert(key) {
                skipped += 1;
                continue;
            }
            guard.push(r);
            added += 1;
        }
        guard.sort_by_key(|r| r.ts);
        if guard.len() > MAX_STORED_ENERGY_READINGS {
            let drop_n = guard.len() - MAX_STORED_ENERGY_READINGS;
            guard.drain(0..drop_n);
        }
        let total = guard.len();
        let summary = dwell_energy::summarize(&guard);
        let snapshot = guard.clone();
        drop(guard);
        self.persist_energy(&snapshot)?;
        Ok(dwell_api::EnergyImportResult { added, skipped, total, summary })
    }

    async fn energy_clear(&self) -> Result<(), AppError> {
        self.energy.write().unwrap().clear();
        self.persist_energy(&[])
    }

    async fn remote_access(&self) -> Result<dwell_api::RemoteAccessView, AppError> {
        match self.remote.get() {
            Some(m) => Ok(m.view()),
            None => Ok(dwell_api::RemoteAccessView::default()),
        }
    }

    async fn set_remote_access(&self, req: dwell_api::RemoteAccessUpdate) -> Result<dwell_api::RemoteAccessView, AppError> {
        match self.remote.get() {
            Some(m) => m.update(req),
            None => Err(AppError::Unsupported("当前中枢未启用远程访问子系统".into())),
        }
    }
}

/// 由设备 `/info` 的 chip / model 字段推断芯片型号（仅作展示）。
fn infer_diy_chip(chip: Option<&str>, model: Option<&str>) -> String {
    let hay = format!("{} {}", chip.unwrap_or(""), model.unwrap_or("")).to_ascii_lowercase();
    if hay.contains("esp8266") || hay.contains("nodemcu") {
        "esp8266".to_string()
    } else if hay.contains("esp32") || hay.is_empty() {
        "esp32".to_string()
    } else {
        "esp32".to_string()
    }
}

/// 由房间名派生稳定的房间 ID（同一房间名始终映射到同一 ID，便于设备按房间分组）。
fn diy_room_id(room_name: &str) -> String {
    let mut hash: u32 = 0x811c_9dc5;
    for b in room_name.trim().as_bytes() {
        hash ^= u32::from(*b);
        hash = hash.wrapping_mul(0x0100_0193);
    }
    format!("diy-room-{hash:08x}")
}

/// 场景数量上限。
const MAX_SCENES: usize = 64;
/// 自动化规则数量上限。
const MAX_AUTOMATIONS: usize = 64;

#[cfg(test)]
mod tests {
    use super::*;
    use dwell_core::model::DeviceType;
    use dwell_store::Store;

    #[test]
    fn preload_restores_persisted_devices_into_shadow() {
        let store = Arc::new(Store::open_in_memory().expect("open in-memory store"));
        let mut lamp = Device::new(
            "mijia:100000000001",
            "米家台灯",
            DeviceType::Light,
            Eco::Mijia,
            "mips",
        );
        lamp.home_id = "home-1".to_string();
        lamp.properties
            .insert("on".to_string(), serde_json::json!(true));
        lamp.properties
            .insert("bri".to_string(), serde_json::json!(60));
        store.save_device(&lamp).expect("save device");

        let registry = DeviceRegistry::new(dwell_core::registry::HomeInfo::default());
        let hub = Hub::new(registry, Vec::new(), Some(store));
        assert_eq!(
            hub.preload_from_store(),
            1,
            "one persisted device preloaded"
        );
        let snap = hub.snapshot();
        let d = snap
            .devices
            .iter()
            .find(|d| d.id == "mijia:100000000001")
            .expect("preloaded device visible in snapshot");
        assert_eq!(d.name, "米家台灯");
        assert_eq!(d.properties["bri"], serde_json::json!(60));
        assert_eq!(d.eco, Eco::Mijia);
    }

    #[test]
    fn preload_without_store_is_noop() {
        let registry = DeviceRegistry::new(dwell_core::registry::HomeInfo::default());
        let hub = Hub::new(registry, Vec::new(), None);
        assert_eq!(hub.preload_from_store(), 0);
        assert!(hub.snapshot().devices.is_empty());
    }

    // ------------------------------------------------------------------
    // 应用层：持久化、场景执行、自动化、安防与消息
    // ------------------------------------------------------------------

    use dwell_core::adapter::AdapterResult;
    use dwell_core::app::{CompareOp, SceneAction};
    use dwell_core::model::PropertyPatch;

    const LAMP_ID: &str = "mijia:100000000001";
    const DOOR_ID: &str = "mijia:100000000003";
    /// 2026-12-31 23:30 Asia/Shanghai。
    const T_2330: i64 = 1_798_731_000_000;

    /// 记录收到的指令、一律确认成功的适配器替身。
    struct RecordingAdapter {
        eco: Eco,
        commands: Arc<std::sync::Mutex<Vec<DeviceCommand>>>,
    }

    #[async_trait]
    impl Adapter for RecordingAdapter {
        fn eco(&self) -> Eco {
            self.eco
        }

        async fn run(
            &self,
            _events: mpsc::Sender<AdapterEvent>,
            shutdown: CancellationToken,
        ) -> AdapterResult<()> {
            shutdown.cancelled().await;
            Ok(())
        }

        async fn command(&self, cmd: DeviceCommand) -> AdapterResult<()> {
            self.commands
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .push(cmd);
            Ok(())
        }
    }

    fn lamp() -> Device {
        Device::new(LAMP_ID, "米家台灯", DeviceType::Light, Eco::Mijia, "mips")
            .with_capabilities([cap::POWER, cap::BRIGHTNESS, cap::COLOR_TEMP])
            .with_properties([("on", serde_json::json!(false))])
    }

    fn door_sensor() -> Device {
        Device::new(DOOR_ID, "入户门磁", DeviceType::Sensor, Eco::Mijia, "mips")
            .with_properties([("open", serde_json::json!(false))])
    }

    fn fields(v: serde_json::Value) -> serde_json::Map<String, serde_json::Value> {
        v.as_object().cloned().unwrap_or_default()
    }

    fn scene(id: &str, name: &str, actions: Vec<SceneAction>) -> Scene {
        Scene {
            id: id.into(),
            name: name.into(),
            desc: String::new(),
            icon: "sparkles".into(),
            color: "#1F5A43".into(),
            bg: "#E4EFE8".into(),
            actions,
            security: None,
        }
    }

    fn action(device_id: &str, v: serde_json::Value) -> SceneAction {
        SceneAction {
            id: device_id.into(),
            fields: fields(v),
        }
    }

    fn rule(id: &str, trigger: Trigger, actions: Vec<AutoAction>) -> Automation {
        Automation {
            id: id.into(),
            name: "测试规则".into(),
            icon: "clock".into(),
            color: "#1F5A43".into(),
            bg: "#E4EFE8".into(),
            enabled: true,
            trigger,
            actions,
            window: None,
            when_icon: "clock".into(),
            when: "每天 23:30".into(),
            cond: String::new(),
            then_icon: "sparkles".into(),
            then: "执行场景".into(),
            last_ts: None,
            runs: 0,
        }
    }

    type RecordedCommands = Arc<std::sync::Mutex<Vec<DeviceCommand>>>;
    type RecordingHub = (Arc<Hub>, Arc<DeviceRegistry>, Arc<Store>, RecordedCommands);

    /// 组装带内存存储与指令记录器的中枢。
    fn recording_hub(devices: Vec<Device>, app: AppState) -> RecordingHub {
        let registry = DeviceRegistry::new(dwell_core::registry::HomeInfo::default());
        for d in devices {
            registry.upsert_device(d);
        }
        let commands = Arc::new(std::sync::Mutex::new(Vec::new()));
        let adapter = Arc::new(RecordingAdapter {
            eco: Eco::Mijia,
            commands: commands.clone(),
        });
        let managed = ManagedAdapter::new(adapter, |_| AdapterHealth::new(Eco::Mijia, true));
        let store = Arc::new(Store::open_in_memory().expect("open in-memory store"));
        let hub = Arc::new(
            Hub::new(registry.clone(), vec![managed], Some(store.clone())).with_initial_app(app),
        );
        (hub, registry, store, commands)
    }

    fn recorded(
        commands: &Arc<std::sync::Mutex<Vec<DeviceCommand>>>,
    ) -> Vec<(String, serde_json::Value)> {
        commands
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .iter()
            .map(|c| (c.capability.clone(), c.value.clone()))
            .collect()
    }

    #[tokio::test]
    async fn scene_crud_validates_and_survives_restart() {
        let registry = DeviceRegistry::new(dwell_core::registry::HomeInfo::default());
        registry.upsert_device(lamp());
        let store = Arc::new(Store::open_in_memory().expect("open in-memory store"));
        let hub = Hub::new(registry.clone(), Vec::new(), Some(store.clone()));
        assert!(hub.app_state().await.unwrap().scenes.is_empty());

        let saved = hub
            .save_scene(scene(
                "reading",
                "阅读",
                vec![action(LAMP_ID, serde_json::json!({"on": true, "bri": 70}))],
            ))
            .await
            .expect("valid scene saved");
        assert_eq!(saved.scenes.len(), 1);
        assert_eq!(saved.scenes[0].name, "阅读");

        // 落盘：重新打开同一存储能读回。
        let reloaded = Hub::new(registry.clone(), Vec::new(), Some(store.clone()));
        let state = reloaded.app_state().await.unwrap();
        assert_eq!(state.scenes.len(), 1);
        assert_eq!(state.scenes[0].id, "reading");
        assert_eq!(
            state.scenes[0].actions[0].fields["bri"],
            serde_json::json!(70)
        );

        // 更新同名场景是覆盖而不是追加。
        let updated = hub
            .save_scene(scene(
                "reading",
                "夜读",
                vec![action(LAMP_ID, serde_json::json!({"on": true}))],
            ))
            .await
            .unwrap();
        assert_eq!(updated.scenes.len(), 1);
        assert_eq!(updated.scenes[0].name, "夜读");

        // 校验失败不落库、不改内存。
        let bad = hub
            .save_scene(scene(
                "bad",
                "坏场景",
                vec![action(LAMP_ID, serde_json::json!({"on": "yes"}))],
            ))
            .await;
        assert!(matches!(bad, Err(AppError::Invalid(_))));
        let empty = hub.save_scene(scene("empty", "空场景", vec![])).await;
        assert!(matches!(empty, Err(AppError::Invalid(_))));
        assert_eq!(hub.app_state().await.unwrap().scenes.len(), 1);

        let after_delete = hub.delete_scene("reading").await.unwrap();
        assert!(after_delete.scenes.is_empty());
        assert!(matches!(
            hub.delete_scene("reading").await,
            Err(AppError::NotFound(_))
        ));
        // 删除也已落盘。
        let reloaded = Hub::new(registry, Vec::new(), Some(store));
        assert!(reloaded.app_state().await.unwrap().scenes.is_empty());
    }

    #[tokio::test]
    async fn run_scene_dispatches_real_commands_and_reports_skips() {
        let (hub, _registry, _store, commands) = recording_hub(vec![lamp()], AppState::default());
        hub.save_scene(scene(
            "reading",
            "阅读",
            vec![
                action(
                    LAMP_ID,
                    serde_json::json!({"on": true, "bri": 70, "ct": 3500}),
                ),
                action("mijia:999", serde_json::json!({"on": true})),
            ],
        ))
        .await
        .unwrap();

        let report = hub.run_scene("reading").await.unwrap();
        assert_eq!(report.scene_id, "reading");
        assert_eq!(report.name, "阅读");
        assert_eq!(report.total, 2);
        assert_eq!(report.succeeded, 1);
        assert_eq!(report.failed, 0);
        assert_eq!(report.skipped.len(), 1);
        assert_eq!(report.skipped[0].device_id, "mijia:999");
        assert!(report.skipped[0].reason.contains("未接入"));
        assert_eq!(
            recorded(&commands),
            vec![
                (cap::POWER.to_string(), serde_json::json!(true)),
                (cap::BRIGHTNESS.to_string(), serde_json::json!(70)),
                (cap::COLOR_TEMP.to_string(), serde_json::json!(3500)),
            ]
        );

        // 只关灯：不再下发亮度/色温，避免把设备重新唤醒。
        commands.lock().unwrap().clear();
        hub.save_scene(scene(
            "off",
            "关灯",
            vec![action(LAMP_ID, serde_json::json!({"on": false, "bri": 10}))],
        ))
        .await
        .unwrap();
        let report = hub.run_scene("off").await.unwrap();
        assert_eq!(report.succeeded, 1);
        assert_eq!(
            recorded(&commands),
            vec![(cap::POWER.to_string(), serde_json::json!(false))]
        );

        assert!(matches!(
            hub.run_scene("missing").await,
            Err(AppError::NotFound(_))
        ));
    }

    #[tokio::test]
    async fn time_automation_fires_once_per_minute_and_persists_stats() {
        let app = AppState {
            version: app::APP_STATE_VERSION,
            scenes: vec![scene(
                "night",
                "晚安",
                vec![action(LAMP_ID, serde_json::json!({"on": false}))],
            )],
            automations: vec![rule(
                "a-night",
                Trigger::Time { at: "23:30".into() },
                vec![AutoAction::Scene {
                    scene_id: "night".into(),
                }],
            )],
            security: SecurityMode::Disarm,
            messages: Vec::new(),
        };
        let (hub, _registry, store, commands) = recording_hub(vec![lamp()], app);

        hub.tick_time_triggers(T_2330 - 60_000).await;
        assert!(commands.lock().unwrap().is_empty());
        assert_eq!(hub.app_state().await.unwrap().automations[0].runs, 0);

        hub.tick_time_triggers(T_2330).await;
        assert_eq!(
            recorded(&commands),
            vec![(cap::POWER.to_string(), serde_json::json!(false))]
        );
        let state = hub.app_state().await.unwrap();
        assert_eq!(state.automations[0].runs, 1);
        assert!(state.automations[0].last_ts.is_some());
        assert_eq!(state.messages.len(), 1);
        assert_eq!(state.messages[0].kind, MessageKind::Automation);
        assert!(state.messages[0].title.contains("测试规则"));
        assert!(state.messages[0].body.contains("1 台设备响应"));
        assert!(!state.messages[0].read);

        // 同一分钟重复调度不重复执行。
        hub.tick_time_triggers(T_2330 + 5_000).await;
        assert_eq!(hub.app_state().await.unwrap().automations[0].runs, 1);
        assert_eq!(commands.lock().unwrap().len(), 1);

        // 次日同一时刻再次触发。
        hub.tick_time_triggers(T_2330 + 86_400_000).await;
        assert_eq!(hub.app_state().await.unwrap().automations[0].runs, 2);
        assert_eq!(commands.lock().unwrap().len(), 2);

        // 重启后运行统计与消息仍在。
        let reloaded = Hub::new(
            DeviceRegistry::new(dwell_core::registry::HomeInfo::default()),
            Vec::new(),
            Some(store),
        );
        let state = reloaded.app_state().await.unwrap();
        assert_eq!(state.automations[0].runs, 2);
        assert_eq!(state.messages.len(), 2);
    }

    #[tokio::test]
    async fn sensor_automation_is_edge_triggered_and_messages_are_real() {
        let app = AppState {
            version: app::APP_STATE_VERSION,
            scenes: vec![scene(
                "home-test",
                "回家测试",
                vec![action(LAMP_ID, serde_json::json!({"on": true}))],
            )],
            automations: vec![rule(
                "a-door",
                Trigger::Sensor {
                    device_id: DOOR_ID.into(),
                    field: "open".into(),
                    op: CompareOp::Eq,
                    value: serde_json::json!(true),
                },
                vec![AutoAction::Scene {
                    scene_id: "home-test".into(),
                }],
            )],
            security: SecurityMode::Home,
            messages: Vec::new(),
        };
        let (hub, _registry, _store, commands) = recording_hub(vec![lamp(), door_sensor()], app);

        let patch = |open: bool| {
            AdapterEvent::State(
                PropertyPatch::new(DOOR_ID, T_2330).set("open", serde_json::json!(open)),
            )
        };

        // 开门：安防消息 + 自动化执行 + 自动化消息。
        hub.apply_event(patch(true)).await;
        assert_eq!(commands.lock().unwrap().len(), 1);
        let state = hub.app_state().await.unwrap();
        assert_eq!(state.automations[0].runs, 1);
        assert_eq!(state.messages.len(), 2);
        assert!(state
            .messages
            .iter()
            .any(|m| m.kind == MessageKind::Security
                && m.title.contains("布防期间")
                && m.title.contains("入户门磁")));
        assert!(state
            .messages
            .iter()
            .any(|m| m.kind == MessageKind::Automation));

        // 适配器重复推送相同值：不再生成重复告警，也不重复执行自动化。
        hub.apply_event(patch(true)).await;
        assert_eq!(commands.lock().unwrap().len(), 1);
        assert_eq!(hub.app_state().await.unwrap().messages.len(), 2);
        assert_eq!(hub.app_state().await.unwrap().automations[0].runs, 1);

        // 关门：不告警、不执行。
        hub.apply_event(patch(false)).await;
        assert_eq!(hub.app_state().await.unwrap().messages.len(), 2);
        assert_eq!(hub.app_state().await.unwrap().automations[0].runs, 1);

        // 再次开门：重新触发。
        hub.apply_event(patch(true)).await;
        assert_eq!(hub.app_state().await.unwrap().automations[0].runs, 2);
        assert_eq!(hub.app_state().await.unwrap().messages.len(), 4);

        // 安防切换：模式变化才生成消息。
        let state = hub.set_security(SecurityMode::Away).await.unwrap();
        assert_eq!(state.security, SecurityMode::Away);
        assert_eq!(state.messages.len(), 5);
        assert_eq!(state.messages[0].title, "已开启离家布防");
        let state = hub.set_security(SecurityMode::Away).await.unwrap();
        assert_eq!(state.messages.len(), 5);

        // 停用规则后门磁事件只产生安防消息，不再执行动作。
        hub.set_automation_enabled("a-door", false).await.unwrap();
        hub.apply_event(patch(false)).await;
        hub.apply_event(patch(true)).await;
        let state = hub.app_state().await.unwrap();
        assert!(!state.automations[0].enabled);
        assert_eq!(state.automations[0].runs, 2);
        assert_eq!(state.messages.len(), 6);
        assert_eq!(commands.lock().unwrap().len(), 2);

        // 已读 / 全部已读 / 清空。
        let first = state.messages[0].id.clone();
        let state = hub.mark_messages_read(Some(first.clone())).await.unwrap();
        assert_eq!(state.messages.iter().filter(|m| m.read).count(), 1);
        assert!(state.messages[0].read);
        let state = hub.mark_messages_read(None).await.unwrap();
        assert!(state.messages.iter().all(|m| m.read));
        let state = hub.clear_messages().await.unwrap();
        assert!(state.messages.is_empty());
    }

    #[tokio::test]
    async fn automation_crud_preserves_runtime_stats_and_rejects_bad_rules() {
        let (hub, _registry, _store, _commands) = recording_hub(vec![lamp()], AppState::default());
        let mut a = rule(
            "a-1",
            Trigger::Time { at: "07:30".into() },
            vec![AutoAction::Device {
                id: LAMP_ID.into(),
                fields: fields(serde_json::json!({"on": true, "bri": 80})),
            }],
        );
        let saved = hub.save_automation(a.clone()).await.unwrap();
        assert_eq!(saved.automations.len(), 1);
        assert_eq!(saved.automations[0].runs, 0);

        // 伪造的运行统计被忽略；更新后保留中枢自己的计数。
        a.name = "早起".into();
        a.runs = 99;
        a.last_ts = Some(123);
        let updated = hub.save_automation(a.clone()).await.unwrap();
        assert_eq!(updated.automations[0].name, "早起");
        assert_eq!(updated.automations[0].runs, 0);
        assert_eq!(updated.automations[0].last_ts, None);

        let mut bad = a.clone();
        bad.id = "a-bad".into();
        bad.trigger = Trigger::Time { at: "25:99".into() };
        assert!(matches!(
            hub.save_automation(bad).await,
            Err(AppError::Invalid(_))
        ));
        let mut bad = a.clone();
        bad.id = "a-bad".into();
        bad.actions = vec![];
        assert!(matches!(
            hub.save_automation(bad).await,
            Err(AppError::Invalid(_))
        ));
        let mut bad = a.clone();
        bad.id = "a-bad".into();
        bad.when_icon = "NOT AN ICON".into();
        assert!(matches!(
            hub.save_automation(bad).await,
            Err(AppError::Invalid(_))
        ));
        let mut bad = a.clone();
        bad.id = "a-bad".into();
        bad.then_icon = "x".repeat(64);
        assert!(matches!(
            hub.save_automation(bad).await,
            Err(AppError::Invalid(_))
        ));
        let mut bad = a.clone();
        bad.id = "a-bad".into();
        bad.bg = "#12".into();
        assert!(matches!(
            hub.save_automation(bad).await,
            Err(AppError::Invalid(_))
        ));
        assert_eq!(hub.app_state().await.unwrap().automations.len(), 1);

        let state = hub.set_automation_enabled("a-1", false).await.unwrap();
        assert!(!state.automations[0].enabled);
        assert!(matches!(
            hub.set_automation_enabled("missing", true).await,
            Err(AppError::NotFound(_))
        ));
        let state = hub.delete_automation("a-1").await.unwrap();
        assert!(state.automations.is_empty());
        assert!(matches!(
            hub.delete_automation("a-1").await,
            Err(AppError::NotFound(_))
        ));
    }

    #[tokio::test]
    async fn online_changes_generate_device_messages_only_on_transition() {
        let (hub, _registry, _store, _commands) = recording_hub(vec![lamp()], AppState::default());
        let online = |online: bool| AdapterEvent::Online {
            device_id: LAMP_ID.into(),
            online,
            ts: T_2330,
        };
        hub.apply_event(online(false)).await;
        hub.apply_event(online(false)).await;
        let state = hub.app_state().await.unwrap();
        assert_eq!(state.messages.len(), 1);
        assert_eq!(state.messages[0].kind, MessageKind::Device);
        assert!(state.messages[0].title.contains("已离线"));

        hub.apply_event(online(true)).await;
        hub.apply_event(online(true)).await;
        let state = hub.app_state().await.unwrap();
        assert_eq!(state.messages.len(), 2);
        assert!(state.messages[0].title.contains("已恢复在线"));
        assert!(hub.snapshot().devices[0].online);
        assert_eq!(hub.snapshot().devices.len(), 1);
    }

    #[tokio::test]
    async fn sensor_window_does_not_consume_rising_edge_and_duplicate_pushes_are_ignored() {
        let temp_id = "mijia:100000000009";
        let sensor = Device::new(temp_id, "客厅温度", DeviceType::Sensor, Eco::Mijia, "mips")
            .with_properties([("temperature", serde_json::json!(20))]);
        let mut r = rule(
            "a-temp",
            Trigger::Sensor {
                device_id: temp_id.into(),
                field: "temperature".into(),
                op: CompareOp::Gt,
                value: serde_json::json!(28),
            },
            vec![AutoAction::Scene {
                scene_id: "home-test".into(),
            }],
        );
        r.window = Some(app::TimeWindow {
            start: "08:00".into(),
            end: "18:00".into(),
        });
        let app = AppState {
            version: app::APP_STATE_VERSION,
            scenes: vec![scene(
                "home-test",
                "回家测试",
                vec![action(LAMP_ID, serde_json::json!({"on": true}))],
            )],
            automations: vec![r],
            security: SecurityMode::Home,
            messages: Vec::new(),
        };
        let (hub, _registry, _store, commands) = recording_hub(vec![lamp(), sensor], app);
        let temp = |ts: i64, value: i32| {
            AdapterEvent::State(
                PropertyPatch::new(temp_id, ts).set("temperature", serde_json::json!(value)),
            )
        };
        let at_0700 = T_2330 - (16 * 60 + 30) * 60_000;
        let at_0900 = T_2330 - (14 * 60 + 30) * 60_000;

        // 07:00 窗外升到 29：不执行，也不能把上升沿记成已消费。
        hub.apply_event(temp(at_0700, 29)).await;
        assert_eq!(commands.lock().unwrap().len(), 0);
        // 09:00 窗内 29 → 30（真实“值变化”）：应触发一次。
        hub.apply_event(temp(at_0900, 30)).await;
        assert_eq!(commands.lock().unwrap().len(), 1);
        let state = hub.app_state().await.unwrap();
        assert_eq!(state.automations[0].runs, 1);
        assert_eq!(state.messages.len(), 1);
        // 同一温度重复推送不再触发。
        hub.apply_event(temp(at_0900 + 1_000, 30)).await;
        assert_eq!(commands.lock().unwrap().len(), 1);
        assert_eq!(hub.app_state().await.unwrap().messages.len(), 1);
    }

    #[tokio::test]
    async fn time_trigger_catches_up_once_and_edit_does_not_refire() {
        let app = AppState {
            version: app::APP_STATE_VERSION,
            scenes: vec![scene(
                "home-test",
                "回家测试",
                vec![action(LAMP_ID, serde_json::json!({"on": true}))],
            )],
            automations: vec![rule(
                "a-night",
                Trigger::Time { at: "23:30".into() },
                vec![AutoAction::Scene {
                    scene_id: "home-test".into(),
                }],
            )],
            security: SecurityMode::Disarm,
            messages: Vec::new(),
        };
        let (hub, _registry, _store, commands) = recording_hub(vec![lamp()], app);

        // 超过宽限期（23:36）不补触发。
        hub.tick_time_triggers(T_2330 + 6 * 60_000).await;
        assert_eq!(commands.lock().unwrap().len(), 0);

        // 次日 23:32 才被调度：在 5 分钟宽限期内补触发一次。
        let day2 = T_2330 + 86_400_000;
        hub.tick_time_triggers(day2 + 2 * 60_000).await;
        assert_eq!(commands.lock().unwrap().len(), 1);
        assert_eq!(hub.app_state().await.unwrap().automations[0].runs, 1);

        // 同一分钟内保存改名、停用再启用，都不能重复执行。
        let mut edited = hub.app_state().await.unwrap().automations[0].clone();
        edited.name = "夜间关灯".into();
        hub.save_automation(edited).await.unwrap();
        hub.tick_time_triggers(day2 + 3 * 60_000).await;
        hub.set_automation_enabled("a-night", false).await.unwrap();
        hub.set_automation_enabled("a-night", true).await.unwrap();
        hub.tick_time_triggers(day2 + 4 * 60_000).await;
        assert_eq!(commands.lock().unwrap().len(), 1);
        assert_eq!(hub.app_state().await.unwrap().automations[0].runs, 1);
    }

    #[tokio::test]
    async fn reading_missing_message_is_not_found() {
        let (hub, _registry, _store, _commands) = recording_hub(vec![lamp()], AppState::default());
        assert!(matches!(
            hub.mark_messages_read(Some("msg-missing".into())).await,
            Err(AppError::NotFound(_))
        ));
    }
    fn msg(id: &str) -> Message {
        Message::new(id, MessageKind::System, "通知", "正文", 1_700_000_000_000, "bell", "#000", "#fff")
    }

    #[tokio::test]
    async fn homes_crud_select_delete_protection_and_restart() {
        let registry = DeviceRegistry::new(HomeInfo::default());
        let store = Arc::new(Store::open_in_memory().expect("store"));
        let hub = Hub::new(registry.clone(), Vec::new(), Some(store.clone()));
        let initial = hub.homes().await.unwrap();
        assert_eq!(initial.homes.len(), 1);
        assert_eq!(initial.current_home_id, initial.homes[0].id);
        assert_eq!(hub.snapshot().home.id, initial.current_home_id);

        // 名称校验
        assert!(matches!(hub.create_home("   ".into()).await, Err(AppError::Invalid(_))));
        assert!(matches!(
            hub.create_home("x".repeat(41)).await,
            Err(AppError::Invalid(_))
        ));

        // 创建
        let hs = hub.create_home("爸妈家".into()).await.unwrap();
        assert_eq!(hs.homes.len(), 2);
        let second_id = hs.homes.iter().find(|h| h.id != initial.current_home_id).unwrap().id.clone();
        // 默认仍是第一个家庭
        assert_eq!(hs.current_home_id, initial.current_home_id);

        // 改名
        let hs = hub.rename_home(&second_id, "老家".into()).await.unwrap();
        assert_eq!(hs.homes.iter().find(|h| h.id == second_id).unwrap().name, "老家");
        assert!(matches!(hub.rename_home("nope", "x".into()).await, Err(AppError::NotFound(_))));

        // 切换
        let hs = hub.select_home(&second_id).await.unwrap();
        assert_eq!(hs.current_home_id, second_id);
        assert_eq!(hub.snapshot().home.id, second_id);
        assert_eq!(hub.snapshot().home.name, "老家");
        assert!(matches!(hub.select_home("nope").await, Err(AppError::NotFound(_))));

        // 在二号家写入应用状态，删除时应清理
        hub.save_scene(scene("s-b", "二号家场景", vec![action(LAMP_ID, serde_json::json!({"on": true}))]))
            .await
            .unwrap();
        assert!(store.get_setting(&app_state_key(&second_id)).unwrap().is_some());

        // 删除初始家庭：允许（不是最后一个），当前家庭自动落到剩余家庭
        let hs = hub.delete_home(&initial.current_home_id).await.unwrap();
        assert_eq!(hs.homes.len(), 1);
        assert_eq!(hs.current_home_id, second_id);
        assert_eq!(hub.snapshot().home.id, second_id);
        assert!(matches!(hub.delete_home(&second_id).await, Err(AppError::Invalid(_))));
        assert!(matches!(hub.delete_home("nope").await, Err(AppError::NotFound(_))));

        // 重启恢复
        drop(hub);
        let registry2 = DeviceRegistry::new(HomeInfo::default());
        let hub2 = Hub::new(registry2.clone(), Vec::new(), Some(store));
        let hs2 = hub2.homes().await.unwrap();
        assert_eq!(hs2.homes.len(), 1);
        assert_eq!(hs2.current_home_id, second_id);
        assert_eq!(hs2.homes[0].name, "老家");
        assert_eq!(hub2.snapshot().home.id, second_id);
        assert_eq!(hub2.app_state().await.unwrap().scenes.len(), 1);
    }

    #[tokio::test]
    async fn home_switching_isolates_scenes_automations_security_messages() {
        let (hub, registry, store, _commands) = recording_hub(vec![lamp()], AppState::default());
        let home_a = hub.homes().await.unwrap().current_home_id;
        let hs = hub.create_home("二号家".into()).await.unwrap();
        let home_b = hs.homes.iter().find(|h| h.id != home_a).unwrap().id.clone();

        // 家庭 A：场景 / 自动化 / 安防 / 消息
        hub.save_scene(scene("s-a", "A 场景", vec![action(LAMP_ID, serde_json::json!({"on": true}))]))
            .await
            .unwrap();
        hub.save_automation(rule(
            "a-a",
            Trigger::Time { at: "07:00".into() },
            vec![AutoAction::Scene { scene_id: "s-a".into() }],
        ))
        .await
        .unwrap();
        hub.set_security(SecurityMode::Away).await.unwrap();
        hub.clear_messages().await.unwrap();
        hub.mutate_app(|st| {
            st.push_message(msg("m-a"));
            Ok(())
        })
        .await
        .unwrap();

        // 切到 B：初始为空，不受 A 影响
        hub.select_home(&home_b).await.unwrap();
        let b0 = hub.app_state().await.unwrap();
        assert!(b0.scenes.is_empty());
        assert!(b0.automations.is_empty());
        assert!(b0.messages.is_empty());
        assert_eq!(b0.security, SecurityMode::Disarm);

        // B 独立写入
        hub.save_scene(scene("s-b", "B 场景", vec![action(LAMP_ID, serde_json::json!({"on": false}))]))
            .await
            .unwrap();
        hub.save_automation(rule(
            "a-b",
            Trigger::Time { at: "08:00".into() },
            vec![AutoAction::Scene { scene_id: "s-b".into() }],
        ))
        .await
        .unwrap();
        hub.set_security(SecurityMode::Home).await.unwrap();
        hub.clear_messages().await.unwrap();
        hub.mutate_app(|st| {
            st.push_message(msg("m-b"));
            Ok(())
        })
        .await
        .unwrap();

        // 切回 A：A 的数据保持不变
        hub.select_home(&home_a).await.unwrap();
        let a = hub.app_state().await.unwrap();
        assert_eq!(a.scenes.len(), 1);
        assert_eq!(a.scenes[0].id, "s-a");
        assert_eq!(a.automations.len(), 1);
        assert_eq!(a.automations[0].id, "a-a");
        assert_eq!(a.messages.len(), 1);
        assert_eq!(a.messages[0].id, "m-a");
        assert_eq!(a.security, SecurityMode::Away);

        // A 中按 id 运行 B 的场景：不存在
        assert!(matches!(hub.run_scene("s-b").await, Err(AppError::NotFound(_))));

        // 重启恢复两个家庭的独立状态
        drop(hub);
        let registry2 = DeviceRegistry::new(HomeInfo::default());
        let hub2 = Hub::new(registry2, Vec::new(), Some(store));
        assert_eq!(hub2.homes().await.unwrap().current_home_id, home_a);
        assert_eq!(hub2.app_state().await.unwrap().scenes[0].id, "s-a");
        hub2.select_home(&home_b).await.unwrap();
        let b = hub2.app_state().await.unwrap();
        assert_eq!(b.scenes[0].id, "s-b");
        assert_eq!(b.automations[0].id, "a-b");
        assert_eq!(b.messages[0].id, "m-b");
        assert_eq!(b.security, SecurityMode::Home);
        drop(registry);
    }

    #[tokio::test]
    async fn home_isolation_filters_devices_rejects_cross_home_commands_and_persists_owner() {
        let (hub, _registry, store, commands) = recording_hub(vec![lamp()], AppState::default());
        let home_a = hub.homes().await.unwrap().current_home_id;
        let hs = hub.create_home("二号家".into()).await.unwrap();
        let home_b = hs.homes.iter().find(|h| h.id != home_a).unwrap().id.clone();

        // 旧设备（home_id 为空）归默认家庭 A
        let snap_a = hub.snapshot();
        assert_eq!(snap_a.devices.len(), 1);
        assert_eq!(snap_a.devices[0].home_id, home_a);

        // 切到 B：看不到 A 的设备
        hub.select_home(&home_b).await.unwrap();
        assert!(hub.snapshot().devices.is_empty());

        // 在 B 里控制 A 的设备：拒绝且不下发
        let cmd = DeviceCommand {
            msg_id: "cmd-1".into(),
            device_id: LAMP_ID.into(),
            capability: cap::POWER.into(),
            value: serde_json::json!(true),
            ts: now_ms(),
        };
        let ack = hub.command(cmd.clone()).await;
        assert_eq!(ack.code, AckCode::Invalid);
        assert!(commands.lock().unwrap().is_empty());

        // 把设备移动到 B
        let moved = hub.set_device_home(LAMP_ID, &home_b).await.unwrap();
        assert_eq!(moved.home_id, home_b);
        assert_eq!(hub.snapshot().devices.len(), 1);
        assert_eq!(hub.snapshot().devices[0].id, LAMP_ID);

        // 现在在 B 里控制成功
        let ack = hub.command(cmd.clone()).await;
        assert_eq!(ack.code, AckCode::Ok);
        assert_eq!(commands.lock().unwrap().len(), 1);

        // 切回 A：设备不可见，命令再次被拒绝
        hub.select_home(&home_a).await.unwrap();
        assert!(hub.snapshot().devices.is_empty());
        let ack = hub.command(cmd).await;
        assert_eq!(ack.code, AckCode::Invalid);
        assert_eq!(commands.lock().unwrap().len(), 1);

        // 参数错误
        assert!(matches!(hub.set_device_home(LAMP_ID, "nope").await, Err(AppError::NotFound(_))));
        assert!(matches!(hub.set_device_home("nope", &home_b).await, Err(AppError::NotFound(_))));

        // 重启：当前家庭（A）与设备归属（B）都恢复
        drop(hub);
        let registry2 = DeviceRegistry::new(HomeInfo::default());
        let hub2 = Hub::new(registry2.clone(), Vec::new(), Some(store));
        hub2.preload_from_store();
        assert_eq!(hub2.homes().await.unwrap().current_home_id, home_a);
        assert!(hub2.snapshot().devices.is_empty());
        hub2.select_home(&home_b).await.unwrap();
        let snap_b = hub2.snapshot();
        assert_eq!(snap_b.devices.len(), 1);
        assert_eq!(snap_b.devices[0].id, LAMP_ID);
        assert_eq!(snap_b.devices[0].home_id, home_b);
    }

}
