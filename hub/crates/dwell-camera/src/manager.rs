//! 摄像头管理器：配置 → 探测 → 状态 → 抓图 / 云台 / 预置位 / 实时预览 / 录像回放 / 对讲 / 事件。
//!
//! - 实时预览：每台摄像头一条后台任务，把 RTSP（ONVIF/RTSP）或 GB28181 的访问单元封成 fMP4，
//!   通过 broadcast 广播给订阅者；没有订阅者时任务自动结束。H.265 在主机装有 ffmpeg 时自动转码为 H.264。
//! - 录像：独立的后台任务把同一路流按 60 秒分段写成 fMP4 文件（`<录像目录>/<摄像头>/<开始毫秒>-<随机>.mp4`），
//!   索引存 `<录像目录>/index.json`。
//! - 事件：ONVIF PullPoint 订阅（或国标 Alarm 通知）把移动侦测状态变化通过 broadcast 发出。
//! - 对讲：ONVIF 音频回传通道（RTSP backchannel），浏览器送来 G.711 μ-law 8kHz 帧，这里打成 RTP 发给设备。

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Duration;

use tokio::io::AsyncWriteExt;
use tokio::sync::{broadcast, mpsc, oneshot, Mutex, RwLock};
use tokio::task::JoinHandle;
use tokio::time::timeout;

use crate::gb28181::{GbPlatform, PlatformConfig};
use crate::h264::{parse_sps, AccessUnit};
use crate::mp4::{Fmp4Muxer, MuxOut};
use crate::onvif::{self, OnvifClient, OnvifProfile};
use crate::ps::annexb_keyframe;
use crate::rtsp::{self, RtspBackchannel, RtspClient, VideoCodec};
use crate::{
    now_ms, CameraConfig, CameraError, CameraEvent, CameraEventKind, CameraEventRecord, CameraInfo, CameraProfileView,
    CameraStorage, DiscoveredCamera, EventClip, EventFilter, GbChannel, LiveMsg, LiveSubscription, NvrOverview,
    NvrStorage, Protocol, PtzCommand, PtzPreset, RecordMode, RecordingFilter, RecordingSegment, Result,
};

/// 录像分段时长：到点后在下一个关键帧处切段。
const SEGMENT_MS: u64 = 60_000;
/// 索引里最多保留的录像段数。
const INDEX_CAP: usize = 2000;
/// 事件索引里最多保留的事件数。
const EVENT_CAP: usize = 1000;
/// NVR 总览里返回的最近事件条数。
const RECENT_EVENT_CAP: usize = 10;

#[derive(Debug, Clone, Default)]
struct Resolved {
    stream_uri: Option<String>,
    snapshot_uri: Option<String>,
    ptz_url: Option<String>,
    profile_token: Option<String>,
    /// ONVIF 媒体服务地址（按通道取流时再调 GetStreamUri）
    media_url: Option<String>,
    /// ONVIF Events 服务地址（PullPoint 订阅）
    events_url: Option<String>,
    /// ONVIF 全部媒体配置（NVR 多通道按视频源分组）
    profiles: Vec<OnvifProfile>,
}

struct LiveSession {
    tx: broadcast::Sender<LiveMsg>,
    init: Option<LiveMsg>,
    task: JoinHandle<()>,
    /// 当前这条会话对应的通道（国标通道编码 / ONVIF 视频源令牌）
    channel: Option<String>,
}

struct RecTask {
    stop: Option<oneshot::Sender<()>>,
    task: JoinHandle<()>,
    source: RecSource,
}

/// 录像任务的触发来源：决定事件结束后是否要停掉录像。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RecSource {
    /// 手动开始（`POST /cameras/{id}/recording`）
    Manual,
    /// 录像计划（`record_mode = always`）
    Plan,
    /// 移动侦测事件联动（`record_mode = motion`）
    Event,
}

struct CamRuntime {
    cfg: CameraConfig,
    info: Mutex<CameraInfo>,
    resolved: Mutex<Resolved>,
    live: Mutex<Option<LiveSession>>,
    rec: Mutex<Option<RecTask>>,
    rec_gen: AtomicU64,
    events_task: Mutex<Option<JoinHandle<()>>>,
    ptz_gen: AtomicU64,
}

impl CamRuntime {
    fn new(cfg: CameraConfig) -> Self {
        let mut info = CameraInfo {
            id: cfg.id.clone(),
            name: cfg.name.clone(),
            protocol: cfg.protocol.as_str().to_string(),
            status: "offline".to_string(),
            host: cfg.host.clone(),
            port: cfg.port,
            room_name: cfg.room_name.clone(),
            gb_device_id: cfg.gb.as_ref().map(|g| g.device_id.clone()),
            ..Default::default()
        };
        info.apply_config_view(&cfg);
        Self {
            cfg,
            info: Mutex::new(info),
            resolved: Mutex::new(Resolved::default()),
            live: Mutex::new(None),
            rec: Mutex::new(None),
            rec_gen: AtomicU64::new(0),
            events_task: Mutex::new(None),
            ptz_gen: AtomicU64::new(0),
        }
    }

    async fn stop_live(&self) {
        if let Some(s) = self.live.lock().await.take() {
            s.task.abort();
        }
    }

    async fn existing_live(&self, channel: &Option<String>) -> Option<LiveSubscription> {
        let g = self.live.lock().await;
        let s = g.as_ref()?;
        if s.task.is_finished() || &s.channel != channel {
            return None;
        }
        Some(LiveSubscription { init: s.init.clone(), rx: s.tx.subscribe() })
    }

    /// 停止录像：通知任务自行收尾（写完当前分段并记入索引）。
    async fn signal_stop_rec(&self) {
        self.rec_gen.fetch_add(1, Ordering::SeqCst);
        if let Some(mut s) = self.rec.lock().await.take() {
            if let Some(stop) = s.stop.take() {
                let _ = stop.send(());
            }
        }
    }

    /// 停止录像并立即中止任务（删除摄像头时用）。
    async fn abort_rec(&self) {
        self.rec_gen.fetch_add(1, Ordering::SeqCst);
        if let Some(mut s) = self.rec.lock().await.take() {
            if let Some(stop) = s.stop.take() {
                let _ = stop.send(());
            }
            s.task.abort();
        }
    }

    async fn stop_events(&self) {
        if let Some(t) = self.events_task.lock().await.take() {
            t.abort();
        }
    }
}

struct Inner {
    http: reqwest::Client,
    cameras: RwLock<HashMap<String, Arc<CamRuntime>>>,
    platform: Mutex<Option<Arc<GbPlatform>>>,
    /// 缓存的 ffmpeg 路径探测结果：None=还没探测，Some(None)=没有 ffmpeg
    ffmpeg: Mutex<Option<Option<String>>>,
    rec_dir: RwLock<Option<PathBuf>>,
    index: Mutex<Vec<RecordingSegment>>,
    /// 事件索引（按 started_at 升序追加），持久化到 `<录像目录>/events.json`
    event_index: Mutex<Vec<CameraEventRecord>>,
    events: broadcast::Sender<CameraEvent>,
}

/// 国标平台运行状态（供前端展示设备该填的 SIP 参数）。
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct GbPlatformInfo {
    pub local_ip: String,
    pub port: u16,
    pub platform_id: String,
    pub domain: String,
    pub registered: Vec<String>,
}

/// 一次对讲会话：把 G.711 μ-law 8kHz 字节帧（每帧 20ms=160 字节）发给摄像头。
pub struct TalkSession {
    tx: mpsc::Sender<Vec<u8>>,
    err: Arc<std::sync::Mutex<Option<String>>>,
    task: JoinHandle<()>,
}

impl TalkSession {
    /// 发送一帧音频（160 字节 μ-law）。摄像头侧回传通道断开时返回错误。
    pub async fn send(&self, payload: Vec<u8>) -> Result<()> {
        if let Some(e) = self.err.lock().unwrap().clone() {
            return Err(CameraError::Connect(e));
        }
        self.tx.send(payload).await.map_err(|_| {
            CameraError::Connect(self.err.lock().unwrap().clone().unwrap_or_else(|| "对讲已结束".into()))
        })
    }

    /// 对讲任务失败的原因（若有）。
    pub fn error(&self) -> Option<String> {
        self.err.lock().unwrap().clone()
    }

    /// 供测试替身或其它后端构造：返回会话句柄与接收端；接收端每收到一段字节即一段待发的 G.711 μ-law 负载。
    pub fn channel(capacity: usize) -> (Self, mpsc::Receiver<Vec<u8>>) {
        let (tx, rx) = mpsc::channel(capacity);
        let err = Arc::new(std::sync::Mutex::new(None));
        // 任务在接收端被释放前一直存活（与真实对讲“连接期间会话有效”的语义一致）
        let watch = tx.clone();
        let task = tokio::spawn(async move {
            watch.closed().await;
        });
        (Self { tx, err, task }, rx)
    }

    pub fn is_finished(&self) -> bool {
        self.task.is_finished()
    }
}

impl Drop for TalkSession {
    fn drop(&mut self) {
        self.task.abort();
    }
}

#[derive(Clone)]
pub struct CameraManager {
    inner: Arc<Inner>,
}

impl Default for CameraManager {
    fn default() -> Self {
        Self::new()
    }
}

impl CameraManager {
    pub fn new() -> Self {
        let http = reqwest::Client::builder()
            .timeout(Duration::from_secs(8))
            .danger_accept_invalid_certs(true)
            .build()
            .unwrap_or_else(|_| reqwest::Client::new());
        let (events, _) = broadcast::channel(64);
        Self {
            inner: Arc::new(Inner {
                http,
                cameras: RwLock::new(HashMap::new()),
                platform: Mutex::new(None),
                ffmpeg: Mutex::new(None),
                rec_dir: RwLock::new(None),
                index: Mutex::new(Vec::new()),
                event_index: Mutex::new(Vec::new()),
                events,
            }),
        }
    }

    /// 指定录像存放目录（并加载已有索引）。不设置则不能录像/回放。
    pub async fn set_recordings_dir(&self, dir: PathBuf) {
        let _ = tokio::fs::create_dir_all(&dir).await;
        let mut list: Vec<RecordingSegment> = Vec::new();
        if let Ok(text) = tokio::fs::read_to_string(dir.join("index.json")).await {
            match serde_json::from_str::<Vec<RecordingSegment>>(&text) {
                Ok(v) => list = v,
                Err(e) => tracing::warn!(error = %e, "录像索引 index.json 无法解析，已忽略"),
            }
        }
        list.sort_by(|a, b| b.started_at.cmp(&a.started_at));
        *self.inner.index.lock().await = list;
        let mut events: Vec<CameraEventRecord> = Vec::new();
        if let Ok(text) = tokio::fs::read_to_string(dir.join("events.json")).await {
            match serde_json::from_str::<Vec<CameraEventRecord>>(&text) {
                Ok(v) => events = v,
                Err(e) => tracing::warn!(error = %e, "事件索引 events.json 无法解析，已忽略"),
            }
        }
        events.sort_by(|a, b| a.started_at.cmp(&b.started_at));
        *self.inner.event_index.lock().await = events;
        *self.inner.rec_dir.write().await = Some(dir);
    }

    /// 订阅摄像头事件（移动侦测等）。
    pub fn subscribe_events(&self) -> broadcast::Receiver<CameraEvent> {
        self.inner.events.subscribe()
    }

    /// 清掉 ffmpeg 探测缓存（测试或安装 ffmpeg 后无需重启即可重新识别）。
    pub async fn reset_ffmpeg_probe(&self) {
        *self.inner.ffmpeg.lock().await = None;
    }

    async fn runtime(&self, id: &str) -> Result<Arc<CamRuntime>> {
        self.inner
            .cameras
            .read()
            .await
            .get(id)
            .cloned()
            .ok_or_else(|| CameraError::NotFound(id.to_string()))
    }

    /// 新增或更新一台摄像头（校验 → 保存 → 探测）。探测失败不会丢配置，错误写在 `last_error`。
    ///
    /// 更新已有摄像头时：若本次未填用户名/密码（或密码为空），保留原凭据；
    /// 回显的 RTSP/抓图地址里脱敏的 `***` 密码也会还原为原值。
    pub async fn add(&self, mut cfg: CameraConfig) -> Result<CameraInfo> {
        cfg.profile_token = cfg
            .profile_token
            .take()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());
        cfg.onvif_path = cfg
            .onvif_path
            .take()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());
        cfg.normalize_plan();
        cfg.validate()?;
        if cfg.id.trim().is_empty() {
            return Err(CameraError::Invalid("摄像头 id 不能为空".into()));
        }
        if let Some(old_cfg) = self.inner.cameras.read().await.get(&cfg.id).map(|r| r.cfg.clone()) {
            merge_secrets(&mut cfg, &old_cfg);
        }
        let rt = Arc::new(CamRuntime::new(cfg.clone()));
        let old = self.inner.cameras.write().await.insert(cfg.id.clone(), rt.clone());
        if let Some(old) = old {
            old.stop_live().await;
            old.abort_rec().await;
            old.stop_events().await;
        }
        self.refresh_credentials().await;
        let (mut info, res) = probe_config(&self.inner, &cfg).await;
        info.apply_config_view(&cfg);
        *rt.info.lock().await = info;
        *rt.resolved.lock().await = res;
        if cfg.record_mode == RecordMode::Always {
            let _ = start_recorder_src(&self.inner, &rt, None, RecSource::Plan).await;
        }
        self.ensure_event_monitor(&rt).await;
        let mut info = rt.info.lock().await.clone();
        self.fill_storage(&mut info).await;
        Ok(info)
    }

    pub async fn remove(&self, id: &str) -> bool {
        let old = self.inner.cameras.write().await.remove(id);
        match old {
            Some(old) => {
                old.stop_live().await;
                old.abort_rec().await;
                old.stop_events().await;
                self.refresh_credentials().await;
                true
            }
            None => false,
        }
    }

    pub async fn config(&self, id: &str) -> Option<CameraConfig> {
        self.inner.cameras.read().await.get(id).map(|r| r.cfg.clone())
    }

    pub async fn configs(&self) -> Vec<CameraConfig> {
        let mut v: Vec<CameraConfig> = self.inner.cameras.read().await.values().map(|r| r.cfg.clone()).collect();
        v.sort_by(|a, b| a.id.cmp(&b.id));
        v
    }

    /// 增量更新摄像头设置：录像计划、保留天数、容量上限与码流选择。
    /// 复用 `add` 的凭据合并与探测流程，不需要前端回传密码。
    pub async fn update_settings(
        &self,
        id: &str,
        patch: crate::CameraSettingsPatch,
    ) -> Result<CameraInfo> {
        let mut cfg = self
            .config(id)
            .await
            .ok_or_else(|| CameraError::NotFound(id.to_string()))?;
        if let Some(mode) = patch.record_mode {
            cfg.record_mode = mode;
            cfg.record = mode.is_on();
        }
        if let Some(days) = patch.retention_days {
            cfg.retention_days = if days == 0 { None } else { Some(days.min(3650)) };
        }
        if let Some(mb) = patch.max_storage_mb {
            cfg.max_storage_mb = if mb == 0 { None } else { Some(mb.min(1_048_576)) };
        }
        if let Some(token) = patch.profile_token {
            let token = token.trim().to_string();
            cfg.profile_token = if token.is_empty() { None } else { Some(token) };
        }
        self.add(cfg).await
    }

    pub async fn info(&self, id: &str) -> Option<CameraInfo> {
        let rt = self.inner.cameras.read().await.get(id).cloned()?;
        let mut info = rt.info.lock().await.clone();
        self.fill_storage(&mut info).await;
        Some(info)
    }

    pub async fn infos(&self) -> Vec<CameraInfo> {
        let rts: Vec<Arc<CamRuntime>> = self.inner.cameras.read().await.values().cloned().collect();
        let mut out = Vec::with_capacity(rts.len());
        for rt in rts {
            out.push(rt.info.lock().await.clone());
        }
        out.sort_by(|a, b| a.id.cmp(&b.id));
        self.fill_all_storage(&mut out).await;
        out
    }

    /// 重新探测一台摄像头。
    pub async fn refresh(&self, id: &str) -> Result<CameraInfo> {
        let rt = self.runtime(id).await?;
        self.refresh_credentials().await;
        let (mut info, res) = probe_config(&self.inner, &rt.cfg).await;
        info.apply_config_view(&rt.cfg);
        *rt.info.lock().await = info;
        *rt.resolved.lock().await = res;
        if rt.cfg.record_mode == RecordMode::Always {
            let running = rt.rec.lock().await.is_some();
            if !running {
                let _ = start_recorder_src(&self.inner, &rt, None, RecSource::Plan).await;
            }
        }
        self.ensure_event_monitor(&rt).await;
        let mut info = rt.info.lock().await.clone();
        self.fill_storage(&mut info).await;
        Ok(info)
    }

    /// 重新探测全部摄像头，返回最新信息。
    pub async fn refresh_all(&self) -> Vec<CameraInfo> {
        self.refresh_credentials().await;
        let rts: Vec<Arc<CamRuntime>> = self.inner.cameras.read().await.values().cloned().collect();
        for rt in &rts {
            let (mut info, res) = probe_config(&self.inner, &rt.cfg).await;
            info.apply_config_view(&rt.cfg);
            *rt.info.lock().await = info;
            *rt.resolved.lock().await = res;
            if rt.cfg.record_mode == RecordMode::Always && rt.rec.lock().await.is_none() {
                let _ = start_recorder_src(&self.inner, rt, None, RecSource::Plan).await;
            }
            self.ensure_event_monitor(rt).await;
        }
        self.infos().await
    }

    /// 把录像索引里某台摄像头的存储用量写进视图。
    async fn fill_storage(&self, info: &mut CameraInfo) {
        let configured = self.inner.rec_dir.read().await.is_some();
        let idx = self.inner.index.lock().await;
        info.storage = storage_for(&idx, &info.id, configured);
    }

    async fn fill_all_storage(&self, infos: &mut [CameraInfo]) {
        let configured = self.inner.rec_dir.read().await.is_some();
        let idx = self.inner.index.lock().await;
        for info in infos.iter_mut() {
            info.storage = storage_for(&idx, &info.id, configured);
        }
    }

    async fn refresh_credentials(&self) {
        let cams: Vec<Arc<CamRuntime>> = self.inner.cameras.read().await.values().cloned().collect();
        let mut creds = Vec::new();
        let mut first_gb: Option<crate::GbConfig> = None;
        for rt in &cams {
            if let Some(gb) = &rt.cfg.gb {
                if rt.cfg.protocol == Protocol::Gb28181 {
                    creds.push((gb.device_id.clone(), gb.password.clone()));
                    if first_gb.is_none() {
                        first_gb = Some(gb.clone());
                    }
                }
            }
        }
        let Some(gb) = first_gb else { return };
        if let Ok(p) = ensure_platform(&self.inner, &gb).await {
            p.set_credentials(&creds);
        }
    }

    // ------------------------------------------------------------------ 抓图 / 云台 / 预置位

    /// 抓一张图（JPEG/PNG 原始字节）。
    pub async fn snapshot(&self, id: &str) -> Result<Vec<u8>> {
        let rt = self.runtime(id).await?;
        capture_snapshot(&self.inner, &rt, true).await
    }

    /// 云台控制（仅 ONVIF）。方向类指令带 800ms 自动停止兜底。
    pub async fn ptz(&self, id: &str, cmd: PtzCommand) -> Result<()> {
        let rt = self.runtime(id).await?;
        if rt.cfg.protocol != Protocol::Onvif {
            return Err(CameraError::Unsupported("云台控制仅支持 ONVIF 协议摄像头".into()));
        }
        let res = rt.resolved.lock().await.clone();
        let (Some(ptz_url), Some(token)) = (res.ptz_url.clone(), res.profile_token.clone()) else {
            return Err(CameraError::Unsupported(
                "该摄像头没有云台能力（未发现 ONVIF PTZ 服务或未选中媒体配置）".into(),
            ));
        };
        let client = onvif_client(&rt.cfg)?;
        let gen = rt.ptz_gen.fetch_add(1, Ordering::SeqCst) + 1;
        client.ptz(&ptz_url, &token, cmd).await?;
        if matches!(
            cmd,
            PtzCommand::Up | PtzCommand::Down | PtzCommand::Left | PtzCommand::Right | PtzCommand::ZoomIn | PtzCommand::ZoomOut
        ) {
            let rt2 = rt.clone();
            tokio::spawn(async move {
                tokio::time::sleep(Duration::from_millis(800)).await;
                // 期间没有新指令才停，避免长按被提前打断
                if rt2.ptz_gen.load(Ordering::SeqCst) == gen {
                    let _ = client.ptz(&ptz_url, &token, PtzCommand::Stop).await;
                }
            });
        }
        Ok(())
    }

    async fn ptz_parts(rt: &CamRuntime) -> Result<(OnvifClient, String, String)> {
        if rt.cfg.protocol != Protocol::Onvif {
            return Err(CameraError::Unsupported("云台预置位仅支持 ONVIF 协议摄像头".into()));
        }
        let res = rt.resolved.lock().await.clone();
        let (Some(ptz), Some(tok)) = (res.ptz_url, res.profile_token) else {
            return Err(CameraError::Unsupported("该摄像头没有云台能力（未发现 ONVIF PTZ 服务）".into()));
        };
        Ok((onvif_client(&rt.cfg)?, ptz, tok))
    }

    /// 云台预置位列表。
    pub async fn presets(&self, id: &str) -> Result<Vec<PtzPreset>> {
        let rt = self.runtime(id).await?;
        let (client, ptz_url, token) = Self::ptz_parts(&rt).await?;
        client.get_presets(&ptz_url, &token).await
    }

    /// 把当前位置存为预置位。
    pub async fn save_preset(&self, id: &str, name: &str) -> Result<PtzPreset> {
        let name = name.trim();
        if name.is_empty() {
            return Err(CameraError::Invalid("预置位名称不能为空".into()));
        }
        if name.chars().count() > 32 {
            return Err(CameraError::Invalid("预置位名称不能超过 32 个字符".into()));
        }
        let rt = self.runtime(id).await?;
        let (client, ptz_url, token) = Self::ptz_parts(&rt).await?;
        let preset_token = client.set_preset(&ptz_url, &token, name).await?;
        Ok(PtzPreset { token: preset_token, name: name.to_string() })
    }

    /// 转到预置位。
    pub async fn goto_preset(&self, id: &str, preset_token: &str) -> Result<()> {
        if preset_token.trim().is_empty() {
            return Err(CameraError::Invalid("预置位令牌不能为空".into()));
        }
        let rt = self.runtime(id).await?;
        let (client, ptz_url, token) = Self::ptz_parts(&rt).await?;
        client.goto_preset(&ptz_url, &token, preset_token.trim()).await
    }

    /// 删除预置位。
    pub async fn delete_preset(&self, id: &str, preset_token: &str) -> Result<()> {
        if preset_token.trim().is_empty() {
            return Err(CameraError::Invalid("预置位令牌不能为空".into()));
        }
        let rt = self.runtime(id).await?;
        let (client, ptz_url, token) = Self::ptz_parts(&rt).await?;
        client.remove_preset(&ptz_url, &token, preset_token.trim()).await
    }

    /// ONVIF WS-Discovery 局域网发现。
    pub async fn discover(&self, timeout_ms: u64) -> Vec<DiscoveredCamera> {
        onvif::ws_discover(Duration::from_millis(timeout_ms.clamp(300, 8000))).await
    }

    // ------------------------------------------------------------------ 实时预览

    /// 订阅实时预览（fMP4）。同一台摄像头、同一通道的多个观看者共享一条上游连接。
    /// `channel`：国标通道编码或 ONVIF 视频源令牌；`None` 用默认通道。
    pub async fn subscribe_live(&self, id: &str, channel: Option<&str>) -> Result<LiveSubscription> {
        let rt = self.runtime(id).await?;
        let ch = channel.map(|c| c.trim().to_string()).filter(|c| !c.is_empty());
        {
            // 已知离线：快速失败并带上原因，不再等一次连接超时
            let info = rt.info.lock().await;
            if !info.online {
                return Err(CameraError::Connect(
                    info.last_error.clone().unwrap_or_else(|| "摄像头离线".to_string()),
                ));
            }
        }
        if let Some(sub) = rt.existing_live(&ch).await {
            return Ok(sub);
        }
        // ONVIF/RTSP 还没解析出取流地址（例如刚启动时探测失败）→ 现场再探测一次
        if rt.cfg.protocol != Protocol::Gb28181 && rt.resolved.lock().await.stream_uri.is_none() {
            let (info, res) = probe_config(&self.inner, &rt.cfg).await;
            *rt.info.lock().await = info;
            *rt.resolved.lock().await = res;
            self.ensure_event_monitor(&rt).await;
        }
        if rt.cfg.protocol == Protocol::Onvif {
            if let Some(c) = &ch {
                let res = rt.resolved.lock().await;
                if !res.profiles.is_empty() && pick_channel_profile(&res.profiles, c).is_none() {
                    return Err(CameraError::Invalid(format!("摄像头没有通道 {c}")));
                }
            }
        }
        let mut guard = rt.live.lock().await;
        if let Some(s) = guard.as_ref() {
            if !s.task.is_finished() && s.channel == ch {
                return Ok(LiveSubscription { init: s.init.clone(), rx: s.tx.subscribe() });
            }
        }
        if let Some(s) = guard.take() {
            s.task.abort();
        }
        let source = resolve_live_source(&self.inner, &rt, ch.as_deref()).await?;
        let (tx, _) = broadcast::channel(512);
        let rx = tx.subscribe();
        let inner = self.inner.clone();
        let rt2 = rt.clone();
        let tx2 = tx.clone();
        let task = tokio::spawn(async move {
            live_task(inner, rt2, tx2, source).await;
        });
        *guard = Some(LiveSession { tx: tx.clone(), init: None, task, channel: ch });
        drop(guard);
        // 给上游一点时间：要么拿到首个关键帧（Init），要么任务已失败。失败就如实报错，
        // 而不是先回 200 再给浏览器一个空流。
        for _ in 0..100 {
            tokio::time::sleep(Duration::from_millis(50)).await;
            let mut g = rt.live.lock().await;
            let Some(s) = g.as_ref() else { break };
            if s.init.is_some() {
                break;
            }
            if s.task.is_finished() {
                let reason = rt
                    .info
                    .lock()
                    .await
                    .last_error
                    .clone()
                    .unwrap_or_else(|| "无法打开实时流".to_string());
                g.take();
                return Err(CameraError::Connect(reason));
            }
        }
        let init = rt.live.lock().await.as_ref().and_then(|s| s.init.clone());
        Ok(LiveSubscription { init, rx })
    }

    // ------------------------------------------------------------------ 国标平台信息 / 通道

    /// 国标平台信息（未配置国标摄像头时为 None）。
    pub async fn gb_platform_info(&self) -> Option<GbPlatformInfo> {
        let p = self.inner.platform.lock().await.clone()?;
        let mut registered: Vec<String> = p.registered_devices().into_iter().map(|(k, _)| k).collect();
        registered.sort();
        Some(GbPlatformInfo {
            local_ip: p.local_ip.clone(),
            port: p.port,
            platform_id: p.platform_id.clone(),
            domain: p.domain.clone(),
            registered,
        })
    }

    /// 重新查询某台国标摄像头的通道目录。
    pub async fn gb_channels(&self, id: &str) -> Result<Vec<GbChannel>> {
        let rt = self.runtime(id).await?;
        let gb = rt.cfg.gb.as_ref().ok_or_else(|| CameraError::Invalid("缺少国标参数".into()))?;
        let platform = ensure_platform(&self.inner, gb).await?;
        let probe = platform.probe(&gb.device_id, Duration::from_secs(1)).await?;
        let channels = probe.channels_without_device();
        rt.info.lock().await.channels = channels.clone();
        Ok(channels)
    }

    // ------------------------------------------------------------------ 录像

    /// 开始/停止录像。`channel` 仅开始时有意义：指定录哪个通道（缺省默认通道）。
    pub async fn set_recording(&self, id: &str, on: bool, channel: Option<String>) -> Result<CameraInfo> {
        let rt = self.runtime(id).await?;
        if on {
            let info = rt.info.lock().await.clone();
            if !info.online {
                return Err(CameraError::Connect("摄像头离线，无法开始录像".into()));
            }
            if !info.live {
                return Err(CameraError::Unsupported(
                    info.last_error.clone().unwrap_or_else(|| "该摄像头当前无法取流，无法录像".into()),
                ));
            }
            start_recorder_src(&self.inner, &rt, channel, RecSource::Manual).await?;
        } else {
            rt.signal_stop_rec().await;
            let mut info = rt.info.lock().await;
            info.recording = false;
        }
        let mut info = rt.info.lock().await.clone();
        self.fill_storage(&mut info).await;
        Ok(info)
    }

    /// 某台摄像头的录像列表（最新在前）。
    pub async fn recordings(&self, id: &str) -> Vec<RecordingSegment> {
        let idx = self.inner.index.lock().await;
        let mut v: Vec<RecordingSegment> = idx.iter().filter(|s| s.camera_id == id).cloned().collect();
        v.sort_by(|a, b| b.started_at.cmp(&a.started_at));
        v
    }

    /// 读取一段录像的 fMP4 字节（用于回放/下载）。
    pub async fn recording_file(&self, id: &str, seg_id: &str) -> Result<Vec<u8>> {
        if seg_id.is_empty() || !seg_id.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_') {
            return Err(CameraError::Invalid("录像标识无效".into()));
        }
        let dir = self
            .inner
            .rec_dir
            .read()
            .await
            .clone()
            .ok_or_else(|| CameraError::Unsupported("未配置录像目录".into()))?;
        let exists = self.inner.index.lock().await.iter().any(|s| s.camera_id == id && s.id == seg_id);
        if !exists {
            return Err(CameraError::NotFound(format!("录像 {seg_id}")));
        }
        let path = dir.join(sanitize_name(id)).join(format!("{seg_id}.mp4"));
        tokio::fs::read(&path)
            .await
            .map_err(|e| CameraError::IoStr(format!("读取录像文件失败：{e}")))
    }

    // ------------------------------------------------------------------ 对讲

    /// 开始一次对讲（ONVIF 音频回传通道）。返回的会话可反复 `send()` μ-law 帧。
    pub async fn start_talk(&self, id: &str) -> Result<TalkSession> {
        let rt = self.runtime(id).await?;
        if rt.cfg.protocol == Protocol::Gb28181 {
            return Err(CameraError::Unsupported("国标设备的语音对讲（SIP 语音广播）暂未接入".into()));
        }
        let info = rt.info.lock().await.clone();
        if !info.online {
            return Err(CameraError::Connect("摄像头离线，无法对讲".into()));
        }
        if !info.talk {
            return Err(CameraError::Unsupported(
                "该摄像头没有音频回传通道（需要支持 ONVIF backchannel 的摄像头）".into(),
            ));
        }
        let url = rt
            .resolved
            .lock()
            .await
            .stream_uri
            .clone()
            .ok_or_else(|| CameraError::Unsupported("没有可用的取流地址，无法对讲".into()))?;
        let (tx, mut rx) = mpsc::channel::<Vec<u8>>(64);
        let err = Arc::new(std::sync::Mutex::new(None));
        let err2 = err.clone();
        let task = tokio::spawn(async move {
            let mut bc = match RtspBackchannel::connect(&url, Duration::from_secs(8)).await {
                Ok(b) => b,
                Err(e) => {
                    *err2.lock().unwrap() = Some(e.to_string());
                    return;
                }
            };
            let mut tick = tokio::time::interval(Duration::from_secs(3));
            tick.tick().await;
            loop {
                tokio::select! {
                    msg = rx.recv() => match msg {
                        Some(p) => {
                            if let Err(e) = bc.send_pcmu(&p).await {
                                *err2.lock().unwrap() = Some(e.to_string());
                                break;
                            }
                        }
                        None => break,
                    },
                    _ = tick.tick() => {
                        if let Err(e) = bc.keepalive().await {
                            *err2.lock().unwrap() = Some(e.to_string());
                            break;
                        }
                    }
                }
            }
            bc.close().await;
        });
        Ok(TalkSession { tx, err, task })
    }

    // ------------------------------------------------------------------ 事件监控

    async fn ensure_event_monitor(&self, rt: &Arc<CamRuntime>) {
        let mut g = rt.events_task.lock().await;
        if let Some(t) = g.take() {
            t.abort();
        }
        let online = rt.info.lock().await.online;
        if !online {
            return;
        }
        let inner = self.inner.clone();
        let rt2 = rt.clone();
        match rt.cfg.protocol {
            Protocol::Onvif => {
                if rt.resolved.lock().await.events_url.is_some() {
                    *g = Some(tokio::spawn(async move { onvif_event_loop(inner, rt2).await }));
                }
            }
            Protocol::Gb28181 => {
                if rt.cfg.gb.is_some() {
                    *g = Some(tokio::spawn(async move { gb_event_loop(inner, rt2).await }));
                }
            }
            Protocol::Rtsp => {}
        }
    }

    // ------------------------------------------------------------------ 事件中心 / NVR

    /// 事件列表（最新在前），每条附带与事件时间区间重叠的录像片段。
    pub async fn events(&self, filter: &EventFilter) -> Vec<CameraEventRecord> {
        let idx = self.inner.index.lock().await;
        let now = now_ms();
        let mut list: Vec<CameraEventRecord> = self
            .inner
            .event_index
            .lock()
            .await
            .iter()
            .filter(|e| filter.camera_id.as_deref().map_or(true, |c| e.camera_id == c))
            .filter(|e| filter.kind.map_or(true, |k| e.kind == k))
            .filter(|e| filter.from.map_or(true, |f| e.ended_at.unwrap_or(now) >= f))
            .filter(|e| filter.to.map_or(true, |t| e.started_at <= t))
            .cloned()
            .collect();
        for e in list.iter_mut() {
            e.clips = clips_for(&idx, &e.camera_id, e.started_at, e.ended_at.unwrap_or(now));
        }
        list.sort_by(|a, b| b.started_at.cmp(&a.started_at).then_with(|| b.id.cmp(&a.id)));
        if let Some(n) = filter.limit {
            list.truncate(n);
        }
        list
    }

    /// 读取事件快照图片字节。
    pub async fn event_thumbnail(&self, event_id: &str) -> Result<Vec<u8>> {
        if event_id.is_empty() || !event_id.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_') {
            return Err(CameraError::Invalid("事件标识无效".into()));
        }
        let name = {
            let idx = self.inner.event_index.lock().await;
            let ev = idx
                .iter()
                .find(|e| e.id == event_id)
                .ok_or_else(|| CameraError::NotFound(format!("事件 {event_id}")))?;
            ev.thumbnail.clone().ok_or_else(|| CameraError::NotFound(format!("事件 {event_id} 的快照")))?
        };
        if name.is_empty() || !name.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_' || c == '.') {
            return Err(CameraError::NotFound("事件快照".into()));
        }
        let dir = self
            .inner
            .rec_dir
            .read()
            .await
            .clone()
            .ok_or_else(|| CameraError::Unsupported("未配置录像目录".into()))?;
        tokio::fs::read(dir.join("thumbnails").join(name))
            .await
            .map_err(|_| CameraError::NotFound("事件快照".into()))
    }

    /// NVR 统一时间轴：跨摄像头录像段按开始时间倒序排列，可按摄像头 / 通道 / 时间范围筛选。
    pub async fn timeline(&self, filter: &RecordingFilter) -> Vec<RecordingSegment> {
        let idx = self.inner.index.lock().await;
        let mut v: Vec<RecordingSegment> = idx
            .iter()
            .filter(|s| filter.camera_id.as_deref().map_or(true, |c| s.camera_id == c))
            .filter(|s| filter.channel.as_deref().map_or(true, |c| s.channel.as_deref() == Some(c)))
            .filter(|s| filter.from.map_or(true, |f| s.ended_at >= f))
            .filter(|s| filter.to.map_or(true, |t| s.started_at <= t))
            .cloned()
            .collect();
        v.sort_by(|a, b| b.started_at.cmp(&a.started_at).then_with(|| a.camera_id.cmp(&b.camera_id)));
        if let Some(n) = filter.limit {
            v.truncate(n);
        }
        v
    }

    /// NVR 总览：摄像头（含计划 / 通道 / 存储用量）、汇总存储、最近事件。
    pub async fn overview(&self) -> NvrOverview {
        let cameras = self.infos().await;
        let configured = self.inner.rec_dir.read().await.is_some();
        let now = now_ms();
        let idx = self.inner.index.lock().await;
        let storage = nvr_storage(&idx, configured);
        let mut recent: Vec<CameraEventRecord> = self.inner.event_index.lock().await.clone();
        let event_count = recent.len();
        for e in recent.iter_mut() {
            e.clips = clips_for(&idx, &e.camera_id, e.started_at, e.ended_at.unwrap_or(now));
        }
        recent.sort_by(|a, b| b.started_at.cmp(&a.started_at).then_with(|| b.id.cmp(&a.id)));
        recent.truncate(RECENT_EVENT_CAP);
        NvrOverview {
            online_count: cameras.iter().filter(|c| c.online).count(),
            recording_count: cameras.iter().filter(|c| c.recording).count(),
            cameras,
            storage,
            event_count,
            recent_events: recent,
            generated_at: now,
        }
    }

    /// 按录像计划清理最旧录像（保留天数 / 单摄像头容量上限）。返回被清理的片段。
    pub async fn enforce_retention(&self) -> Vec<RecordingSegment> {
        self.enforce_retention_at(now_ms()).await
    }

    /// 以给定时间为基准执行清理（便于测试注入时间）。
    pub async fn enforce_retention_at(&self, now: i64) -> Vec<RecordingSegment> {
        let Some(dir) = self.inner.rec_dir.read().await.clone() else { return Vec::new() };
        let plans: HashMap<String, (Option<u32>, Option<u64>)> = {
            let cams = self.inner.cameras.read().await;
            cams.values().map(|rt| (rt.cfg.id.clone(), (rt.cfg.retention_days, rt.cfg.max_storage_mb))).collect()
        };
        let mut idx = self.inner.index.lock().await;
        let mut remove: Vec<RecordingSegment> = Vec::new();
        // 1) 保留天数：结束时间早于 now - N 天
        let mut keep: Vec<RecordingSegment> = Vec::with_capacity(idx.len());
        for seg in idx.drain(..) {
            let expired = match plans.get(&seg.camera_id) {
                Some((Some(days), _)) => seg.ended_at < now - (*days as i64) * 86_400_000,
                _ => false,
            };
            if expired {
                remove.push(seg);
            } else {
                keep.push(seg);
            }
        }
        // 2) 容量上限：按开始时间从旧到新删除，至少保留最新一段
        let mut by_cam: HashMap<String, Vec<RecordingSegment>> = HashMap::new();
        for seg in keep {
            by_cam.entry(seg.camera_id.clone()).or_default().push(seg);
        }
        let mut next: Vec<RecordingSegment> = Vec::new();
        for (cam, mut segs) in by_cam {
            let cap = plans.get(&cam).and_then(|(_, mb)| *mb).map(|mb| mb.saturating_mul(1024 * 1024));
            if let Some(cap) = cap {
                segs.sort_by(|a, b| a.started_at.cmp(&b.started_at).then_with(|| a.id.cmp(&b.id)));
                let mut total: u64 = segs.iter().map(|s| s.size_bytes).sum();
                let mut drop_n = 0usize;
                while total > cap && segs.len() - drop_n > 1 {
                    total = total.saturating_sub(segs[drop_n].size_bytes);
                    drop_n += 1;
                }
                for seg in segs.drain(..drop_n) {
                    remove.push(seg);
                }
            }
            next.extend(segs);
        }
        next.sort_by(|a, b| b.started_at.cmp(&a.started_at));
        *idx = next;
        if !remove.is_empty() {
            save_index(&self.inner, &idx).await;
        }
        drop(idx);
        for seg in &remove {
            let path = dir.join(sanitize_name(&seg.camera_id)).join(format!("{}.mp4", seg.id));
            let _ = tokio::fs::remove_file(&path).await;
            tracing::info!(camera = %seg.camera_id, segment = %seg.id, bytes = seg.size_bytes, "已清理录像片段");
        }
        remove.sort_by(|a, b| a.started_at.cmp(&b.started_at));
        remove
    }

    /// 启动后台定时维护任务（每 `interval` 清理一次过期/超额录像）。返回任务句柄，可 abort。
    pub fn spawn_maintenance(self: &Arc<Self>, interval: Duration) -> JoinHandle<()> {
        let mgr = self.clone();
        tokio::spawn(async move {
            let mut tick = tokio::time::interval(interval);
            tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            loop {
                tick.tick().await;
                let removed = mgr.enforce_retention().await;
                if !removed.is_empty() {
                    tracing::info!(count = removed.len(), "定时清理录像完成");
                }
            }
        })
    }

    /// 外部注入一条事件（测试 / 其它事件源）；移动侦测结束时自动结束对应事件。
    pub async fn report_event(&self, camera_id: &str, kind: CameraEventKind, active: bool, channel: Option<String>) {
        let Some(rt) = self.inner.cameras.read().await.get(camera_id).cloned() else { return };
        self.on_camera_event(&rt, kind, active, channel).await;
    }
}

// ====================================================================== 辅助函数

fn onvif_client(cfg: &CameraConfig) -> Result<OnvifClient> {
    OnvifClient::new(
        cfg.host.as_deref().unwrap_or(""),
        cfg.port.unwrap_or(80),
        cfg.username.as_deref().unwrap_or(""),
        cfg.password.as_deref().unwrap_or(""),
        cfg.onvif_path.as_deref(),
    )
}

fn sanitize_name(s: &str) -> String {
    let out: String = s.chars().map(|c| if c.is_ascii_alphanumeric() || c == '-' || c == '_' { c } else { '_' }).collect();
    if out.is_empty() { "cam".to_string() } else { out }
}

/// 在 ONVIF 媒体配置里按通道挑一路：通道标识是视频源令牌（也接受 profile token）。
/// 优先 H.264，其次分辨率最低（子码流）。
fn pick_channel_profile<'a>(profiles: &'a [OnvifProfile], ch: &str) -> Option<&'a OnvifProfile> {
    let mut v: Vec<&OnvifProfile> = profiles
        .iter()
        .filter(|p| p.source_token.as_deref() == Some(ch) || p.token == ch)
        .collect();
    if v.is_empty() {
        return None;
    }
    v.sort_by_key(|p| (!p.is_h264(), (p.width as u64) * (p.height as u64)));
    v.into_iter().next()
}

/// 解析 RTSP 取流地址（ONVIF 指定通道时按该通道的媒体配置现取 GetStreamUri）。
async fn resolve_rtsp_url(inner: &Arc<Inner>, rt: &Arc<CamRuntime>, channel: Option<&str>) -> Result<String> {
    let _ = inner;
    let res = rt.resolved.lock().await.clone();
    match rt.cfg.protocol {
        Protocol::Rtsp => res.stream_uri.ok_or_else(|| CameraError::Unsupported("没有可用的 RTSP 取流地址".into())),
        Protocol::Onvif => {
            if let Some(ch) = channel.filter(|c| !c.trim().is_empty()) {
                if let Some(p) = pick_channel_profile(&res.profiles, ch) {
                    if Some(&p.token) == res.profile_token.as_ref() {
                        if let Some(u) = res.stream_uri.clone() {
                            return Ok(u);
                        }
                    }
                    let media = res
                        .media_url
                        .clone()
                        .ok_or_else(|| CameraError::Unsupported("缺少 ONVIF 媒体服务地址".into()))?;
                    let client = onvif_client(&rt.cfg)?;
                    let uri = client.stream_uri(&media, &p.token).await?;
                    return Ok(rtsp::inject_userinfo(&uri, rt.cfg.username.as_deref(), rt.cfg.password.as_deref()));
                }
            }
            res.stream_uri.ok_or_else(|| CameraError::Unsupported("没有可用的 RTSP 取流地址".into()))
        }
        Protocol::Gb28181 => Err(CameraError::Invalid("国标摄像头不使用 RTSP 地址".into())),
    }
}

enum LiveSource {
    Rtsp(String),
    Gb { device_id: String, channel: String, rtp_port: u16 },
}

async fn resolve_live_source(inner: &Arc<Inner>, rt: &Arc<CamRuntime>, channel: Option<&str>) -> Result<LiveSource> {
    match rt.cfg.protocol {
        Protocol::Onvif | Protocol::Rtsp => Ok(LiveSource::Rtsp(resolve_rtsp_url(inner, rt, channel).await?)),
        Protocol::Gb28181 => {
            let gb = rt.cfg.gb.as_ref().ok_or_else(|| CameraError::Invalid("缺少国标参数".into()))?;
            ensure_platform(inner, gb).await?;
            Ok(LiveSource::Gb {
                device_id: gb.device_id.clone(),
                channel: channel.map(|s| s.to_string()).unwrap_or_else(|| gb.effective_channel()),
                rtp_port: gb.local_rtp_port.unwrap_or(0),
            })
        }
    }
}

async fn ensure_platform(inner: &Arc<Inner>, gb: &crate::GbConfig) -> Result<Arc<GbPlatform>> {
    let mut g = inner.platform.lock().await;
    if let Some(p) = g.as_ref() {
        return Ok(p.clone());
    }
    let cfg = PlatformConfig::for_domain(&gb.effective_domain(), gb.local_ip.clone(), gb.local_sip_port.unwrap_or(5060));
    let p = GbPlatform::start(cfg).await?;
    *g = Some(p.clone());
    Ok(p)
}

fn offline_info(cfg: &CameraConfig, err: &CameraError) -> CameraInfo {
    let mut info = CameraInfo {
        id: cfg.id.clone(),
        name: cfg.name.clone(),
        protocol: cfg.protocol.as_str().to_string(),
        status: "offline".to_string(),
        online: false,
        host: cfg.host.clone(),
        port: cfg.port,
        room_name: cfg.room_name.clone(),
        last_error: Some(err.to_string()),
        gb_device_id: cfg.gb.as_ref().map(|g| g.device_id.clone()),
        ..Default::default()
    };
    info.apply_config_view(cfg);
    info
}

/// 把码流列表转成对外视图：每个视频源内分辨率最高者标为主码流，`current` 标出当前使用的码流。
fn profile_views(profiles: &[OnvifProfile], current: Option<&str>) -> Vec<CameraProfileView> {
    let key_of = |p: &OnvifProfile| p.source_token.clone().unwrap_or_else(|| p.token.clone());
    let px_of = |p: &OnvifProfile| (p.width as u64) * (p.height as u64);
    let mut max_px: HashMap<String, u64> = HashMap::new();
    for p in profiles {
        let e = max_px.entry(key_of(p)).or_insert(0);
        if px_of(p) > *e {
            *e = px_of(p);
        }
    }
    let mut main_taken: HashSet<String> = HashSet::new();
    profiles
        .iter()
        .map(|p| {
            let key = key_of(p);
            let max = max_px.get(&key).copied().unwrap_or(0);
            let main = if max == 0 {
                // 设备没报分辨率：每个视频源的第一路当主码流
                main_taken.insert(key)
            } else {
                px_of(p) == max && main_taken.insert(key)
            };
            CameraProfileView {
                token: p.token.clone(),
                name: p.name.clone(),
                encoding: p.codec_label(),
                width: p.width,
                height: p.height,
                resolution: if p.width > 0 && p.height > 0 {
                    Some(format!("{}×{}", p.width, p.height))
                } else {
                    None
                },
                fps: p.fps,
                bitrate_kbps: p.bitrate_kbps,
                source_token: p.source_token.clone(),
                main,
                current: current == Some(p.token.as_str()),
            }
        })
        .collect()
}

/// 解析用户选择的码流：支持具体 token、`main`（主码流：优先 H.264、分辨率最高）、`sub`/`auto`（最低分辨率 H.264）。
fn choose_requested_profile<'a>(profiles: &'a [OnvifProfile], want: Option<&str>) -> Option<&'a OnvifProfile> {
    match want.map(str::trim).filter(|s| !s.is_empty()) {
        Some("main") | Some("主码流") => {
            let mut best: Option<&OnvifProfile> = None;
            for p in profiles {
                let score = |q: &OnvifProfile| (q.is_h264(), (q.width as u64) * (q.height as u64), q.bitrate_kbps.unwrap_or(0));
                if best.map(|b| score(p) > score(b)).unwrap_or(true) {
                    best = Some(p);
                }
            }
            best
        }
        Some("sub") | Some("子码流") | Some("auto") | Some("自动") => OnvifClient::choose_profile(profiles, None),
        other => OnvifClient::choose_profile(profiles, other),
    }
}

/// 更新已有摄像头时合并敏感/易失字段：本次留空的凭据沿用原配置。
fn merge_secrets(cfg: &mut CameraConfig, old: &CameraConfig) {
    fn fill(dst: &mut Option<String>, src: &Option<String>) {
        let empty = dst.as_deref().map(|s| s.trim().is_empty()).unwrap_or(true);
        if empty {
            if let Some(v) = src.as_ref().filter(|s| !s.trim().is_empty()) {
                *dst = Some(v.clone());
            }
        }
    }
    fill(&mut cfg.username, &old.username);
    fill(&mut cfg.password, &old.password);
    // 编辑回显时 URL 中的密码已脱敏为 ***：把旧密码填回占位符（其余部分以用户本次编辑为准）
    if let Some(u) = cfg.rtsp_url.clone() {
        cfg.rtsp_url = Some(restore_url_password(&u, old.rtsp_url.as_deref()));
    }
    if let Some(u) = cfg.snapshot_url.clone() {
        cfg.snapshot_url = Some(restore_url_password(&u, old.snapshot_url.as_deref()));
    }
    if let (Some(new_gb), Some(old_gb)) = (cfg.gb.as_mut(), old.gb.as_ref()) {
        if new_gb.password.trim().is_empty() && new_gb.device_id == old_gb.device_id {
            new_gb.password = old_gb.password.clone();
        }
    }
}

/// 把 URL 中 `user:***@` 的占位符换回旧密码；旧地址里没有可复用密码时，若用户未改动则保留旧地址。
fn restore_url_password(new_url: &str, old_url: Option<&str>) -> String {
    let Some(old) = old_url.filter(|s| !s.trim().is_empty()) else {
        return new_url.to_string();
    };
    if !new_url.contains(":***@") {
        return new_url.to_string();
    }
    let old_pass = old.find("://").and_then(|i| {
        let rest = &old[i + 3..];
        let end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
        let authority = &rest[..end];
        let at = authority.rfind('@')?;
        let userinfo = &authority[..at];
        let colon = userinfo.find(':')?;
        Some(&userinfo[colon + 1..])
    });
    match old_pass {
        Some(pass) if !pass.is_empty() && pass != "***" => new_url.replacen(":***@", &format!(":{}@", pass), 1),
        _ if new_url == crate::redact_url_password(old) => old.to_string(),
        _ => new_url.to_string(),
    }
}

/// 抓一张图（JPEG/PNG 原始字节）。`refresh_info` 为真时把重新探测到的信息写回摄像头视图。
async fn capture_snapshot(inner: &Arc<Inner>, rt: &Arc<CamRuntime>, refresh_info: bool) -> Result<Vec<u8>> {
    let mut res = rt.resolved.lock().await.clone();
    // 探测时可能没连上设备，但用户在配置里手填了抓图地址：直接用它
    if res.snapshot_uri.is_none() {
        res.snapshot_uri = rt.cfg.snapshot_url.clone().filter(|s| !s.trim().is_empty());
    }
    if res.snapshot_uri.is_none() {
        match rt.cfg.protocol {
            Protocol::Gb28181 => return Err(CameraError::Unsupported("国标（GB28181）摄像头暂不支持抓图".into())),
            Protocol::Rtsp => {
                return Err(CameraError::Unsupported(
                    "该 RTSP 摄像头没有抓图地址：请在配置里填写「抓图地址」（http://…/snapshot.jpg）".into(),
                ))
            }
            Protocol::Onvif => {
                let (info, r) = probe_config(inner, &rt.cfg).await;
                if refresh_info {
                    *rt.info.lock().await = info;
                }
                *rt.resolved.lock().await = r.clone();
                res = r;
            }
        }
    }
    let uri = res
        .snapshot_uri
        .ok_or_else(|| CameraError::Unsupported("该摄像头没有提供抓图地址（ONVIF GetSnapshotUri 为空）".into()))?;
    let user = rt.cfg.username.clone().unwrap_or_default();
    let pass = rt.cfg.password.clone().unwrap_or_default();
    onvif::fetch_snapshot(&inner.http, &uri, &user, &pass).await
}

/// 启动一路录像任务（先停掉该摄像头已有的录像任务）。`source` 决定事件结束后是否自动停止。
async fn start_recorder_src(
    inner: &Arc<Inner>,
    rt: &Arc<CamRuntime>,
    channel: Option<String>,
    source: RecSource,
) -> Result<()> {
    if inner.rec_dir.read().await.is_none() {
        return Err(CameraError::Unsupported("未配置录像目录，无法录像".into()));
    }
    let dir = inner.rec_dir.read().await.clone().unwrap_or_default();
    let _ = tokio::fs::create_dir_all(dir.join(sanitize_name(&rt.cfg.id))).await;
    let mut g = rt.rec.lock().await;
    if let Some(mut s) = g.take() {
        if let Some(stop) = s.stop.take() {
            let _ = stop.send(());
        }
        s.task.abort();
    }
    let gen = rt.rec_gen.fetch_add(1, Ordering::SeqCst) + 1;
    let (stop_tx, stop_rx) = oneshot::channel::<()>();
    let inner2 = inner.clone();
    let rt2 = rt.clone();
    let task = tokio::spawn(async move {
        rec_task(inner2, rt2, channel, stop_rx, gen).await;
    });
    *g = Some(RecTask { stop: Some(stop_tx), task, source });
    drop(g);
    rt.info.lock().await.recording = true;
    Ok(())
}

async fn probe_config(inner: &Arc<Inner>, cfg: &CameraConfig) -> (CameraInfo, Resolved) {
    let res = match cfg.protocol {
        Protocol::Onvif => probe_onvif(inner, cfg).await,
        Protocol::Rtsp => probe_rtsp(inner, cfg).await,
        Protocol::Gb28181 => probe_gb(inner, cfg).await,
    };
    match res {
        Ok(v) => v,
        Err(e) => (offline_info(cfg, &e), Resolved::default()),
    }
}

/// 探测 SDP 是否带音频回传通道（对讲）。
async fn probe_talk(url: &str) -> bool {
    match timeout(Duration::from_secs(6), RtspClient::connect(url, Duration::from_secs(5))).await {
        Ok(Ok(mut c)) => {
            let talk = rtsp::sdp_has_backchannel(&c.sdp);
            c.teardown().await;
            talk
        }
        _ => false,
    }
}

async fn probe_onvif(inner: &Arc<Inner>, cfg: &CameraConfig) -> Result<(CameraInfo, Resolved)> {
    let host = cfg.host.clone().unwrap_or_default();
    let port = cfg.port.unwrap_or(80);
    let user = cfg.username.clone().unwrap_or_default();
    let pass = cfg.password.clone().unwrap_or_default();
    let client = OnvifClient::new(&host, port, &user, &pass, cfg.onvif_path.as_deref())?;
    let probe = client.probe().await?;
    let chosen = choose_requested_profile(&probe.profiles, cfg.profile_token.as_deref()).cloned();
    let media_url = probe.media_url.clone().unwrap_or_else(|| client.device_url.clone());

    let mut stream_uri = cfg.rtsp_url.clone().filter(|s| !s.trim().is_empty());
    if stream_uri.is_none() {
        if let Some(p) = &chosen {
            stream_uri = client.stream_uri(&media_url, &p.token).await.ok();
        }
    }
    let stream_uri = stream_uri.map(|u| rtsp::inject_userinfo(&u, cfg.username.as_deref(), cfg.password.as_deref()));

    let mut snapshot_uri = cfg.snapshot_url.clone().filter(|s| !s.trim().is_empty());
    if snapshot_uri.is_none() {
        if let Some(p) = &chosen {
            snapshot_uri = client.snapshot_uri(&media_url, &p.token).await.ok();
        }
    }

    // NVR 多通道：按视频源令牌分组（没有 SourceToken 的设备按 profile 各自成组）
    let mut channels: Vec<GbChannel> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();
    for p in &probe.profiles {
        let cid = p.source_token.clone().unwrap_or_else(|| p.token.clone());
        if seen.insert(cid.clone()) {
            let label = if p.name.trim().is_empty() { format!("通道 {}", channels.len() + 1) } else { p.name.clone() };
            channels.push(GbChannel { id: cid, name: label, online: true, manufacturer: None, model: None });
        }
    }

    let mut info = CameraInfo {
        id: cfg.id.clone(),
        name: cfg.name.clone(),
        protocol: "onvif".to_string(),
        status: "online".to_string(),
        online: true,
        host: Some(host),
        port: Some(port),
        room_name: cfg.room_name.clone(),
        manufacturer: probe.device.manufacturer.clone(),
        model: probe.device.model.clone(),
        firmware: probe.device.firmware.clone(),
        channels,
        last_seen: Some(now_ms() / 1000),
        ..Default::default()
    };
    info.profiles = profile_views(&probe.profiles, chosen.as_ref().map(|p| p.token.as_str()));
    info.profile_token = chosen.as_ref().map(|p| p.token.clone());
    if let Some(p) = &chosen {
        info.codec = Some(p.codec_label());
        if p.width > 0 && p.height > 0 {
            info.resolution = Some(format!("{}x{}", p.width, p.height));
        }
        info.fps = p.fps;
        info.bitrate_kbps = p.bitrate_kbps;
        info.ptz = probe.ptz_url.is_some();
        info.presets = probe.ptz_url.is_some();
        if p.is_h264() {
            if stream_uri.is_some() {
                info.live = true;
            } else {
                info.last_error = Some("已连上设备，但没取到实时流地址（GetStreamUri 失败）".into());
            }
        } else if stream_uri.is_some() {
            // H.265 等：主机有 ffmpeg 就转码成 H.264 给浏览器
            if ffmpeg_path(inner).await.is_some() {
                info.live = true;
                info.transcoding = true;
            } else {
                info.last_error = Some(format!(
                    "当前媒体配置编码为 {}，浏览器实时预览需要 H.264；主机未安装 ffmpeg，无法转码（抓图可用；可安装 ffmpeg、在设备上启用 H.264 或指定 profile_token）",
                    p.codec_label()
                ));
            }
        } else {
            info.last_error = Some(format!("当前媒体配置编码为 {}，且没取到实时流地址（GetStreamUri 失败）", p.codec_label()));
        }
    }
    info.snapshot = snapshot_uri.is_some();
    if let Some(u) = stream_uri.as_deref() {
        info.talk = probe_talk(u).await;
    }
    let resolved = Resolved {
        stream_uri,
        snapshot_uri,
        ptz_url: probe.ptz_url.clone(),
        profile_token: chosen.as_ref().map(|p| p.token.clone()),
        media_url: Some(media_url),
        events_url: probe.events_url.clone(),
        profiles: probe.profiles.clone(),
    };
    Ok((info, resolved))
}

async fn probe_rtsp(inner: &Arc<Inner>, cfg: &CameraConfig) -> Result<(CameraInfo, Resolved)> {
    let raw = cfg.rtsp_url.clone().unwrap_or_default();
    let (_, host, port, _) = rtsp::split_rtsp_url(&raw)?;
    let url = rtsp::inject_userinfo(&raw, cfg.username.as_deref(), cfg.password.as_deref());
    let mut client = RtspClient::connect(&url, Duration::from_secs(6)).await?;
    let codec = client.track.codec.clone();
    let sps = client.track.sps.clone();
    let talk = rtsp::sdp_has_backchannel(&client.sdp);
    client.teardown().await;

    let mut info = CameraInfo {
        id: cfg.id.clone(),
        name: cfg.name.clone(),
        protocol: "rtsp".to_string(),
        status: "online".to_string(),
        online: true,
        host: Some(host),
        port: Some(port),
        room_name: cfg.room_name.clone(),
        last_seen: Some(now_ms() / 1000),
        ..Default::default()
    };
    info.talk = talk;
    match &codec {
        VideoCodec::H264 => {
            info.codec = Some("H.264".into());
            info.live = true;
        }
        VideoCodec::H265 => {
            info.codec = Some("H.265".into());
            if ffmpeg_path(inner).await.is_some() {
                info.live = true;
                info.transcoding = true;
            } else {
                info.last_error = Some(
                    "该 RTSP 流为 H.265，浏览器实时预览需要 H.264；主机未安装 ffmpeg，无法转码（抓图不受影响）".into(),
                );
            }
        }
        VideoCodec::Other(o) => {
            info.codec = Some(o.clone());
            info.last_error = Some(format!("暂不支持的视频编码 {o}，实时预览不可用"));
        }
    }
    if let Some(s) = sps.as_deref().and_then(parse_sps) {
        info.resolution = Some(format!("{}x{}", s.width, s.height));
    }
    let snapshot_uri = cfg.snapshot_url.clone().filter(|s| !s.trim().is_empty());
    info.snapshot = snapshot_uri.is_some();
    let resolved = Resolved { stream_uri: Some(url), snapshot_uri, ..Default::default() };
    Ok((info, resolved))
}

async fn probe_gb(inner: &Arc<Inner>, cfg: &CameraConfig) -> Result<(CameraInfo, Resolved)> {
    let gb = cfg.gb.as_ref().ok_or_else(|| CameraError::Invalid("缺少国标参数".into()))?;
    let platform = ensure_platform(inner, gb).await?;
    let probe = platform.probe(&gb.device_id, Duration::from_secs(2)).await?;
    let channels = probe.channels_without_device();
    let info = CameraInfo {
        id: cfg.id.clone(),
        name: cfg.name.clone(),
        protocol: "gb28181".to_string(),
        status: "online".to_string(),
        online: true,
        room_name: cfg.room_name.clone(),
        manufacturer: probe.manufacturer.clone(),
        model: probe.model.clone(),
        firmware: probe.firmware.clone(),
        codec: Some("H.264".into()),
        live: true,
        snapshot: false,
        ptz: false,
        gb_device_id: Some(gb.device_id.clone()),
        channels,
        last_seen: Some(now_ms() / 1000),
        ..Default::default()
    };
    Ok((info, Resolved::default()))
}

// ====================================================================== 实时预览任务

async fn live_task(inner: Arc<Inner>, rt: Arc<CamRuntime>, tx: broadcast::Sender<LiveMsg>, source: LiveSource) {
    let err = live_loop(&inner, &rt, &tx, source).await.err();
    let mut info = rt.info.lock().await;
    info.live = false;
    if let Some(e) = err {
        // 设备本来就离线时，保留探测阶段更有用的错误（如连接被拒）
        if info.online {
            info.last_error = Some(format!("实时预览中断：{e}"));
        }
    }
}

async fn publish(rt: &Arc<CamRuntime>, tx: &broadcast::Sender<LiveMsg>, mux: &mut Fmp4Muxer, au: &AccessUnit) -> Result<bool> {
    for out in mux.push(au) {
        let msg = match out {
            MuxOut::Init { codec, width, height, data } => LiveMsg::Init { codec, width, height, data },
            MuxOut::Fragment { data, keyframe } => LiveMsg::Fragment { data, keyframe },
        };
        if matches!(msg, LiveMsg::Init { .. }) {
            if let Some(s) = rt.live.lock().await.as_mut() {
                s.init = Some(msg.clone());
            }
        }
        if tx.send(msg).is_err() {
            // 没有观看者了
            return Ok(false);
        }
    }
    Ok(true)
}

async fn live_loop(inner: &Arc<Inner>, rt: &Arc<CamRuntime>, tx: &broadcast::Sender<LiveMsg>, source: LiveSource) -> Result<()> {
    let mut mux = Fmp4Muxer::new();
    match source {
        LiveSource::Rtsp(url) => {
            let mut client = RtspClient::connect(&url, Duration::from_secs(8)).await?;
            if !matches!(client.track.codec, VideoCodec::H264) {
                client.teardown().await;
                return transcode_loop(inner, rt, tx, &url).await;
            }
            let mut idle = 0;
            loop {
                let au = match timeout(Duration::from_secs(15), client.next_au()).await {
                    Ok(r) => r?,
                    Err(_) => {
                        idle += 1;
                        if idle >= 3 {
                            return Err(CameraError::Connect("RTSP 流长时间没有数据".into()));
                        }
                        client.keepalive().await?;
                        continue;
                    }
                };
                idle = 0;
                if !publish(rt, tx, &mut mux, &au).await? {
                    client.teardown().await;
                    return Ok(());
                }
            }
        }
        LiveSource::Gb { device_id, channel, rtp_port } => {
            let gb = rt.cfg.gb.as_ref().ok_or_else(|| CameraError::Invalid("缺少国标参数".into()))?;
            let platform = ensure_platform(inner, gb).await?;
            let mut stream = platform.open_stream(&device_id, &channel, rtp_port).await?;
            let start = tokio::time::Instant::now();
            loop {
                let data = match stream.next_au(Duration::from_secs(10)).await {
                    Ok(d) => d,
                    Err(e) => {
                        stream.teardown().await;
                        return Err(e);
                    }
                };
                let au = AccessUnit {
                    keyframe: annexb_keyframe(&data),
                    data,
                    pts_ms: start.elapsed().as_millis() as u64,
                };
                if !publish(rt, tx, &mut mux, &au).await? {
                    stream.teardown().await;
                    return Ok(());
                }
            }
        }
    }
}

// ====================================================================== ffmpeg 转码（H.265 → H.264）

/// 找 ffmpeg：优先环境变量 `DWELL_FFMPEG`，否则 PATH 里的 `ffmpeg`。结果缓存。
async fn ffmpeg_path(inner: &Arc<Inner>) -> Option<String> {
    {
        let g = inner.ffmpeg.lock().await;
        if let Some(v) = g.as_ref() {
            return v.clone();
        }
    }
    let candidate = std::env::var("DWELL_FFMPEG")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| "ffmpeg".to_string());
    let c2 = candidate.clone();
    let ok = tokio::task::spawn_blocking(move || {
        std::process::Command::new(&c2)
            .arg("-version")
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()
            .map(|s| s.success())
            .unwrap_or(false)
    })
    .await
    .unwrap_or(false);
    let v = if ok { Some(candidate) } else { None };
    *inner.ffmpeg.lock().await = Some(v.clone());
    v
}

/// 启动 ffmpeg 把 RTSP 流（H.265 等）转成 H.264 fMP4 写到 stdout；返回字节块接收端与子进程句柄。
fn spawn_ffmpeg(path: &str, url: &str) -> Result<(mpsc::Receiver<Vec<u8>>, Arc<std::sync::Mutex<std::process::Child>>)> {
    use std::process::Stdio;
    let mut child = std::process::Command::new(path)
        .args([
            "-hide_banner",
            "-loglevel",
            "error",
            "-nostdin",
            "-rtsp_transport",
            "tcp",
            "-i",
            url,
            "-an",
            "-c:v",
            "libx264",
            "-preset",
            "ultrafast",
            "-tune",
            "zerolatency",
            "-pix_fmt",
            "yuv420p",
            "-g",
            "30",
            "-f",
            "mp4",
            "-movflags",
            "+frag_keyframe+empty_moov+default_base_moof",
            "pipe:1",
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| CameraError::Connect(format!("启动 ffmpeg 失败：{e}")))?;
    let mut stdout = child.stdout.take().ok_or_else(|| CameraError::Connect("ffmpeg 没有输出管道".into()))?;
    let child = Arc::new(std::sync::Mutex::new(child));
    let (tx, rx) = mpsc::channel::<Vec<u8>>(64);
    std::thread::spawn(move || {
        use std::io::Read;
        let mut buf = vec![0u8; 64 * 1024];
        loop {
            match stdout.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => {
                    if tx.blocking_send(buf[..n].to_vec()).is_err() {
                        break;
                    }
                }
                Err(_) => break,
            }
        }
    });
    Ok((rx, child))
}

fn kill_ffmpeg(child: &Arc<std::sync::Mutex<std::process::Child>>) {
    if let Ok(mut c) = child.lock() {
        let _ = c.kill();
        let _ = c.wait();
    }
}

/// fMP4 初始化段长度：从头解析顶层 box，直到 `moov` 结束；还没收全返回 None。
fn fmp4_init_len(buf: &[u8]) -> Option<usize> {
    let mut pos = 0usize;
    loop {
        if buf.len() < pos + 8 {
            return None;
        }
        let size = u32::from_be_bytes([buf[pos], buf[pos + 1], buf[pos + 2], buf[pos + 3]]) as usize;
        if size < 8 || size > 16 * 1024 * 1024 {
            return None;
        }
        let typ = &buf[pos + 4..pos + 8];
        if buf.len() < pos + size {
            return None;
        }
        if typ == b"moov" {
            return Some(pos + size);
        }
        pos += size;
        if pos > 16 * 1024 * 1024 {
            return None;
        }
    }
}

async fn transcode_loop(inner: &Arc<Inner>, rt: &Arc<CamRuntime>, tx: &broadcast::Sender<LiveMsg>, url: &str) -> Result<()> {
    let ff = ffmpeg_path(inner).await.ok_or_else(|| {
        CameraError::Unsupported("实时预览需要 H.264；该流不是 H.264，且主机未安装 ffmpeg，无法转码".into())
    })?;
    let (mut rx, child) = spawn_ffmpeg(&ff, url)?;
    let mut pending: Vec<u8> = Vec::new();
    let mut init_done = false;
    let mut any = false;
    loop {
        let Some(chunk) = rx.recv().await else { break };
        if chunk.is_empty() {
            continue;
        }
        any = true;
        if !init_done {
            pending.extend_from_slice(&chunk);
            if let Some(end) = fmp4_init_len(&pending) {
                init_done = true;
                let init = pending[..end].to_vec();
                let rest = pending[end..].to_vec();
                pending.clear();
                let msg = LiveMsg::Bytes(init);
                if let Some(s) = rt.live.lock().await.as_mut() {
                    s.init = Some(msg.clone());
                }
                if tx.send(msg).is_err() {
                    break;
                }
                if !rest.is_empty() && tx.send(LiveMsg::Bytes(rest)).is_err() {
                    break;
                }
            }
            continue;
        }
        if tx.send(LiveMsg::Bytes(chunk)).is_err() {
            break;
        }
    }
    kill_ffmpeg(&child);
    if !any {
        return Err(CameraError::Connect(
            "ffmpeg 转码进程没有输出（请确认已安装带 libx264 的 ffmpeg，且摄像头 H.265 流可被 ffmpeg 读取）".into(),
        ));
    }
    Ok(())
}

// ====================================================================== 录像任务

struct SegWriter {
    id: String,
    file: tokio::fs::File,
    started_ms: i64,
    started: tokio::time::Instant,
    size: u64,
    channel: Option<String>,
    codec: Option<String>,
    width: u32,
    height: u32,
}

impl SegWriter {
    async fn create(
        inner: &Arc<Inner>,
        rt: &CamRuntime,
        channel: &Option<String>,
        codec: &str,
        width: u32,
        height: u32,
        init: &[u8],
    ) -> Result<Self> {
        let dir = inner.rec_dir.read().await.clone().ok_or_else(|| CameraError::Unsupported("未配置录像目录".into()))?;
        let cam_dir = dir.join(sanitize_name(&rt.cfg.id));
        tokio::fs::create_dir_all(&cam_dir).await?;
        let started_ms = now_ms();
        let id = format!("{started_ms}-{}", &uuid::Uuid::new_v4().simple().to_string()[..6]);
        let path = cam_dir.join(format!("{id}.mp4"));
        let mut file = tokio::fs::File::create(&path).await?;
        if !init.is_empty() {
            file.write_all(init).await?;
        }
        Ok(Self {
            id,
            file,
            started_ms,
            started: tokio::time::Instant::now(),
            size: init.len() as u64,
            channel: channel.clone(),
            codec: Some(codec.to_string()),
            width,
            height,
        })
    }

    async fn write(&mut self, data: &[u8]) -> Result<()> {
        self.file.write_all(data).await?;
        self.size += data.len() as u64;
        Ok(())
    }

    fn elapsed_ms(&self) -> u64 {
        self.started.elapsed().as_millis() as u64
    }
}

async fn save_index(inner: &Arc<Inner>, idx: &[RecordingSegment]) {
    let Some(dir) = inner.rec_dir.read().await.clone() else { return };
    let tmp = dir.join("index.json.tmp");
    if let Ok(text) = serde_json::to_string(idx) {
        if tokio::fs::write(&tmp, text).await.is_ok() {
            let _ = tokio::fs::rename(&tmp, dir.join("index.json")).await;
        }
    }
}

async fn finalize_segment(inner: &Arc<Inner>, rt: &CamRuntime, mut seg: SegWriter) {
    let _ = seg.file.flush().await;
    let duration_ms = seg.elapsed_ms();
    drop(seg.file);
    let ended = now_ms().max(seg.started_ms);
    let entry = RecordingSegment {
        id: seg.id.clone(),
        camera_id: rt.cfg.id.clone(),
        camera_name: rt.cfg.name.clone(),
        channel: seg.channel.clone(),
        started_at: seg.started_ms,
        ended_at: ended,
        duration_ms,
        size_bytes: seg.size,
        codec: seg.codec.clone(),
        width: seg.width,
        height: seg.height,
    };
    let mut idx = inner.index.lock().await;
    idx.push(entry);
    idx.sort_by(|a, b| b.started_at.cmp(&a.started_at));
    idx.truncate(INDEX_CAP);
    save_index(inner, &idx).await;
}

/// 把一个访问单元的封装输出写进当前分段；到时长后在关键帧处分段。
struct Segmenter {
    channel: Option<String>,
    mux: Fmp4Muxer,
    init: Option<(String, u32, u32, Vec<u8>)>,
    seg: Option<SegWriter>,
}

impl Segmenter {
    fn new(channel: Option<String>) -> Self {
        Self { channel, mux: Fmp4Muxer::new(), init: None, seg: None }
    }

    async fn push(&mut self, inner: &Arc<Inner>, rt: &CamRuntime, au: &AccessUnit) -> Result<()> {
        let outs = self.mux.push(au);
        for out in outs {
            match out {
                MuxOut::Init { codec, width, height, data } => {
                    self.init = Some((codec, width, height, data));
                }
                MuxOut::Fragment { data, keyframe } => {
                    if self.seg.is_none() {
                        if let Some((c, w, h, d)) = self.init.clone() {
                            self.seg = Some(SegWriter::create(inner, rt, &self.channel, &c, w, h, &d).await?);
                        }
                    }
                    let rotate = self.seg.as_ref().map(|s| s.elapsed_ms() >= SEGMENT_MS && keyframe).unwrap_or(false);
                    if rotate {
                        if let Some(s) = self.seg.take() {
                            finalize_segment(inner, rt, s).await;
                        }
                        if let Some((c, w, h, d)) = self.init.clone() {
                            self.seg = Some(SegWriter::create(inner, rt, &self.channel, &c, w, h, &d).await?);
                        }
                    }
                    if let Some(s) = self.seg.as_mut() {
                        s.write(&data).await?;
                    }
                }
            }
        }
        Ok(())
    }

    async fn finish(&mut self, inner: &Arc<Inner>, rt: &CamRuntime) {
        if let Some(s) = self.seg.take() {
            finalize_segment(inner, rt, s).await;
        }
    }
}

async fn rec_task(inner: Arc<Inner>, rt: Arc<CamRuntime>, channel: Option<String>, stop: oneshot::Receiver<()>, gen: u64) {
    let err = rec_loop(&inner, &rt, channel, stop).await.err();
    if rt.rec_gen.load(Ordering::SeqCst) == gen {
        let mut info = rt.info.lock().await;
        info.recording = false;
        if let Some(e) = err {
            if info.online {
                info.last_error = Some(format!("录像中断：{e}"));
            }
        }
    }
}

async fn rec_loop(inner: &Arc<Inner>, rt: &Arc<CamRuntime>, channel: Option<String>, mut stop: oneshot::Receiver<()>) -> Result<()> {
    match rt.cfg.protocol {
        Protocol::Onvif | Protocol::Rtsp => {
            let url = resolve_rtsp_url(inner, rt, channel.as_deref()).await?;
            let mut client = RtspClient::connect(&url, Duration::from_secs(8)).await?;
            if !matches!(client.track.codec, VideoCodec::H264) {
                client.teardown().await;
                return rec_transcode(inner, rt, &channel, &url, &mut stop).await;
            }
            let mut seg = Segmenter::new(channel);
            let mut idle = 0;
            loop {
                let au = tokio::select! {
                    _ = &mut stop => break,
                    r = timeout(Duration::from_secs(15), client.next_au()) => match r {
                        Ok(r) => match r { Ok(au) => au, Err(e) => { client.teardown().await; seg.finish(inner, rt).await; return Err(e); } },
                        Err(_) => {
                            idle += 1;
                            if idle >= 3 {
                                client.teardown().await;
                                seg.finish(inner, rt).await;
                                return Err(CameraError::Connect("RTSP 流长时间没有数据".into()));
                            }
                            if let Err(e) = client.keepalive().await { client.teardown().await; seg.finish(inner, rt).await; return Err(e); }
                            continue;
                        }
                    }
                };
                idle = 0;
                if let Err(e) = seg.push(inner, rt, &au).await {
                    client.teardown().await;
                    seg.finish(inner, rt).await;
                    return Err(e);
                }
            }
            client.teardown().await;
            seg.finish(inner, rt).await;
            Ok(())
        }
        Protocol::Gb28181 => {
            let gb = rt.cfg.gb.as_ref().ok_or_else(|| CameraError::Invalid("缺少国标参数".into()))?;
            let platform = ensure_platform(inner, gb).await?;
            let ch = channel.clone().unwrap_or_else(|| gb.effective_channel());
            let mut stream = platform.open_stream(&gb.device_id, &ch, gb.local_rtp_port.unwrap_or(0)).await?;
            let start = tokio::time::Instant::now();
            let mut seg = Segmenter::new(Some(ch.clone()));
            loop {
                let data = tokio::select! {
                    _ = &mut stop => { stream.teardown().await; break; }
                    r = stream.next_au(Duration::from_secs(10)) => match r {
                        Ok(d) => d,
                        Err(e) => { stream.teardown().await; seg.finish(inner, rt).await; return Err(e); }
                    }
                };
                let au = AccessUnit { keyframe: annexb_keyframe(&data), data, pts_ms: start.elapsed().as_millis() as u64 };
                if let Err(e) = seg.push(inner, rt, &au).await {
                    stream.teardown().await;
                    seg.finish(inner, rt).await;
                    return Err(e);
                }
            }
            seg.finish(inner, rt).await;
            Ok(())
        }
    }
}

/// H.265 等非 H.264 流的录像：直接把 ffmpeg 转码输出的 fMP4 字节落盘（一次录像一个文件）。
async fn rec_transcode(
    inner: &Arc<Inner>,
    rt: &Arc<CamRuntime>,
    channel: &Option<String>,
    url: &str,
    stop: &mut oneshot::Receiver<()>,
) -> Result<()> {
    let ff = ffmpeg_path(inner)
        .await
        .ok_or_else(|| CameraError::Unsupported("该流不是 H.264，录像需要 ffmpeg 转码，但主机没有安装 ffmpeg".into()))?;
    let (mut rx, child) = spawn_ffmpeg(&ff, url)?;
    let mut seg: Option<SegWriter> = None;
    loop {
        tokio::select! {
            _ = &mut *stop => break,
            chunk = rx.recv() => match chunk {
                Some(c) if !c.is_empty() => {
                    if seg.is_none() {
                        match SegWriter::create(inner, rt, channel, "H.264（转码）", 0, 0, &[]).await {
                            Ok(s) => seg = Some(s),
                            Err(e) => { kill_ffmpeg(&child); return Err(e); }
                        }
                    }
                    if let Some(s) = seg.as_mut() {
                        if let Err(e) = s.write(&c).await { kill_ffmpeg(&child); if let Some(s) = seg.take() { finalize_segment(inner, rt, s).await; } return Err(e); }
                    }
                }
                Some(_) => {}
                None => break,
            }
        }
    }
    kill_ffmpeg(&child);
    if let Some(s) = seg.take() {
        finalize_segment(inner, rt, s).await;
    }
    Ok(())
}

// ====================================================================== 事件监控任务

/// 事件分发（同步入口）：广播给订阅者，并在后台完成事件入库 / 抓图 / 联动录像。
fn emit_event(inner: &Arc<Inner>, rt: &Arc<CamRuntime>, kind: CameraEventKind, active: bool, channel: Option<String>) {
    let mgr = CameraManager { inner: inner.clone() };
    let rt = rt.clone();
    tokio::spawn(async move {
        mgr.on_camera_event(&rt, kind, active, channel).await;
    });
}

fn thumb_name(event_id: &str) -> String {
    format!("{event_id}.jpg")
}

fn random_suffix() -> String {
    uuid::Uuid::new_v4().simple().to_string()[..6].to_string()
}

async fn save_events(inner: &Arc<Inner>, bytes: &[u8]) {
    let Some(dir) = inner.rec_dir.read().await.clone() else { return };
    let tmp = dir.join("events.json.tmp");
    if tokio::fs::write(&tmp, bytes).await.is_ok() {
        let _ = tokio::fs::rename(&tmp, dir.join("events.json")).await;
    }
}

fn storage_for(idx: &[RecordingSegment], camera_id: &str, configured: bool) -> CameraStorage {
    let mut out = CameraStorage { configured, ..Default::default() };
    for s in idx.iter().filter(|s| s.camera_id == camera_id) {
        out.used_bytes = out.used_bytes.saturating_add(s.size_bytes);
        out.segment_count += 1;
        out.oldest_ms = Some(out.oldest_ms.map_or(s.started_at, |v| v.min(s.started_at)));
        out.newest_ms = Some(out.newest_ms.map_or(s.ended_at, |v| v.max(s.ended_at)));
    }
    out
}

fn nvr_storage(idx: &[RecordingSegment], configured: bool) -> NvrStorage {
    let mut out = NvrStorage { configured, ..Default::default() };
    for s in idx {
        out.used_bytes = out.used_bytes.saturating_add(s.size_bytes);
        out.segment_count += 1;
        out.oldest_ms = Some(out.oldest_ms.map_or(s.started_at, |v| v.min(s.started_at)));
        out.newest_ms = Some(out.newest_ms.map_or(s.ended_at, |v| v.max(s.ended_at)));
    }
    out
}

/// 与事件时间区间 `[start, end]` 重叠的录像片段（按开始时间升序）。
fn clips_for(idx: &[RecordingSegment], camera_id: &str, start: i64, end: i64) -> Vec<EventClip> {
    let end = end.max(start);
    let mut v: Vec<EventClip> = idx
        .iter()
        .filter(|s| s.camera_id == camera_id && s.ended_at >= start && s.started_at <= end)
        .map(|s| EventClip {
            segment_id: s.id.clone(),
            camera_id: s.camera_id.clone(),
            started_at: s.started_at,
            ended_at: s.ended_at,
        })
        .collect();
    v.sort_by(|a, b| a.started_at.cmp(&b.started_at));
    v
}

impl CameraManager {
    /// 处理一条摄像头事件：广播 → 事件索引（合并重复触发）→ 抓拍快照 → 按录像计划联动录像。
    async fn on_camera_event(&self, rt: &Arc<CamRuntime>, kind: CameraEventKind, active: bool, channel: Option<String>) {
        let ts = now_ms();
        let ev = CameraEvent {
            camera_id: rt.cfg.id.clone(),
            camera_name: rt.cfg.name.clone(),
            room_name: rt.cfg.room_name.clone(),
            kind,
            active,
            channel: channel.clone(),
            ts,
        };
        let _ = self.inner.events.send(ev.clone());
        let rec_dir = self.inner.rec_dir.read().await.clone();
        let mode = rt.cfg.record_mode;
        let running = rt.rec.lock().await.as_ref().map(|t| t.source);
        if active {
            // 1) 事件索引：同摄像头同类型且仍在进行的事件合并为一条，否则新建
            let mut idx = self.inner.event_index.lock().await;
            let existing = idx.iter_mut().rev().find(|e| e.camera_id == ev.camera_id && e.kind == kind && e.active);
            let (id, is_new) = match existing {
                Some(e) => {
                    e.last_at = ts;
                    if e.thumbnail.is_none() && rec_dir.is_some() {
                        e.thumbnail = Some(thumb_name(&e.id));
                    }
                    (e.id.clone(), false)
                }
                None => {
                    let id = format!("evt-{}-{}", ts, random_suffix());
                    idx.push(CameraEventRecord {
                        id: id.clone(),
                        camera_id: ev.camera_id.clone(),
                        camera_name: ev.camera_name.clone(),
                        room_name: ev.room_name.clone(),
                        kind,
                        channel: channel.clone(),
                        started_at: ts,
                        ended_at: None,
                        last_at: ts,
                        thumbnail: if rec_dir.is_some() { Some(thumb_name(&id)) } else { None },
                        clips: Vec::new(),
                        active: true,
                    });
                    if idx.len() > EVENT_CAP {
                        let drop_n = idx.len() - EVENT_CAP;
                        idx.drain(..drop_n);
                    }
                    (id, true)
                }
            };
            let snapshot = if is_new { serde_json::to_vec(&*idx).ok() } else { None };
            drop(idx);
            if let Some(bytes) = snapshot {
                save_events(&self.inner, &bytes).await;
            }
            // 2) 事件快照（新建事件时抓一张图存到 thumbnails/）
            if is_new {
                if let Some(dir) = rec_dir {
                    let inner = self.inner.clone();
                    let rt2 = rt.clone();
                    let file = thumb_name(&id);
                    tokio::spawn(async move {
                        match capture_snapshot(&inner, &rt2, false).await {
                            Ok(img) => {
                                let tdir = dir.join("thumbnails");
                                if tokio::fs::create_dir_all(&tdir).await.is_ok() {
                                    if let Err(e) = tokio::fs::write(tdir.join(&file), &img).await {
                                        tracing::warn!(error = %e, "写入事件快照失败");
                                    }
                                }
                            }
                            Err(e) => tracing::debug!(error = %e, "事件快照抓图失败"),
                        }
                    });
                }
            }
            // 3) 事件联动录像：仅 record_mode = motion，且当前没有录像任务在跑
            if mode == RecordMode::Motion && running.is_none() {
                if let Err(e) = start_recorder_src(&self.inner, rt, channel.clone(), RecSource::Event).await {
                    tracing::debug!(error = %e, "事件联动录像未启动");
                }
            }
        } else {
            // 结束：关闭进行中的事件；若当前录像是事件触发的，则停止并写完当前分段
            let mut idx = self.inner.event_index.lock().await;
            let mut changed = false;
            for e in idx.iter_mut().rev() {
                if e.camera_id == ev.camera_id && e.kind == kind && e.active {
                    e.active = false;
                    e.ended_at = Some(ts);
                    e.last_at = ts;
                    changed = true;
                    break;
                }
            }
            let snapshot = if changed { serde_json::to_vec(&*idx).ok() } else { None };
            drop(idx);
            if let Some(bytes) = snapshot {
                save_events(&self.inner, &bytes).await;
            }
            if running == Some(RecSource::Event) {
                rt.signal_stop_rec().await;
                rt.info.lock().await.recording = false;
            }
        }
    }
}

/// ONVIF PullPoint 订阅：移动侦测状态只在“变化”时发事件。
async fn onvif_event_loop(inner: Arc<Inner>, rt: Arc<CamRuntime>) {
    let mut last = false;
    loop {
        let events_url = rt.resolved.lock().await.events_url.clone();
        let Some(events_url) = events_url else {
            tokio::time::sleep(Duration::from_secs(10)).await;
            continue;
        };
        let Ok(client) = onvif_client(&rt.cfg) else {
            tokio::time::sleep(Duration::from_secs(30)).await;
            continue;
        };
        let sub = match client.create_pullpoint(&events_url, 120).await {
            Ok(s) => s,
            Err(_) => {
                tokio::time::sleep(Duration::from_secs(15)).await;
                continue;
            }
        };
        loop {
            match client.pull_messages(&sub, 4).await {
                Ok(evs) => {
                    for ev in evs {
                        if let Some(active) = onvif::motion_state(&ev) {
                            if active != last {
                                last = active;
                                emit_event(&inner, &rt, CameraEventKind::Motion, active, None);
                            }
                        }
                    }
                }
                Err(_) => {
                    tokio::time::sleep(Duration::from_secs(3)).await;
                    break;
                }
            }
        }
        client.unsubscribe(&sub).await;
        tokio::time::sleep(Duration::from_secs(2)).await;
    }
}

/// 国标：轮询内置 SIP 平台收到的 Alarm 通知。
async fn gb_event_loop(inner: Arc<Inner>, rt: Arc<CamRuntime>) {
    loop {
        tokio::time::sleep(Duration::from_millis(400)).await;
        let Some(gb) = rt.cfg.gb.as_ref() else { return };
        let Ok(platform) = ensure_platform(&inner, gb).await else { continue };
        for a in platform.take_alarms(&gb.device_id) {
            let channel = a.channel.or_else(|| Some(gb.effective_channel()));
            emit_event(&inner, &rt, CameraEventKind::Motion, a.active, channel);
        }
    }
}

#[cfg(test)]
mod view_tests {
    use super::*;

    fn prof(token: &str, w: u32, h: u32, enc: &str, src: Option<&str>) -> OnvifProfile {
        OnvifProfile {
            token: token.into(),
            name: token.into(),
            encoding: enc.into(),
            width: w,
            height: h,
            fps: Some(25.0),
            bitrate_kbps: Some(1024),
            source_token: src.map(str::to_string),
        }
    }

    #[test]
    fn profile_views_marks_main_sub_and_current() {
        let profiles = vec![
            prof("sub", 640, 360, "H264", Some("src1")),
            prof("main", 1920, 1080, "H264", Some("src1")),
            prof("main2", 1280, 720, "H265", Some("src2")),
            prof("sub2", 352, 288, "H264", Some("src2")),
        ];
        let views = profile_views(&profiles, Some("sub"));
        let by = |t: &str| views.iter().find(|v| v.token == t).unwrap().clone();
        assert!(by("main").main, "最高分辨率应为该视频源主码流");
        assert!(!by("sub").main);
        assert!(by("main2").main, "每个视频源各自有主码流");
        assert!(!by("sub2").main);
        assert!(by("sub").current);
        assert!(!by("main").current);
        assert_eq!(by("main").resolution.as_deref(), Some("1920×1080"));
        assert_eq!(by("main").encoding, "H.264");
        assert_eq!(by("main2").encoding, "H.265");
        assert_eq!(by("main").fps, Some(25.0));
        assert_eq!(by("main").bitrate_kbps, Some(1024));
    }

    #[test]
    fn requested_profile_supports_main_sub_auto_and_token() {
        let profiles = vec![
            prof("sub", 640, 360, "H264", None),
            prof("main", 1920, 1080, "H264", None),
            prof("h265", 3840, 2160, "H265", None),
        ];
        assert_eq!(choose_requested_profile(&profiles, Some("main")).unwrap().token, "main");
        assert_eq!(choose_requested_profile(&profiles, Some("sub")).unwrap().token, "sub");
        assert_eq!(choose_requested_profile(&profiles, Some("auto")).unwrap().token, "sub");
        assert_eq!(choose_requested_profile(&profiles, None).unwrap().token, "sub");
        assert_eq!(choose_requested_profile(&profiles, Some("")).unwrap().token, "sub");
        assert_eq!(choose_requested_profile(&profiles, Some("h265")).unwrap().token, "h265");
        // 未知 token 回退到自动（最低分辨率 H.264）
        assert_eq!(choose_requested_profile(&profiles, Some("gone")).unwrap().token, "sub");
    }

    #[test]
    fn merge_secrets_keeps_old_credentials_and_redacted_urls() {
        let old = CameraConfig {
            id: "c1".into(),
            name: "旧".into(),
            room_name: None,
            protocol: Protocol::Rtsp,
            host: None,
            port: None,
            username: Some("admin".into()),
            password: Some("secret".into()),
            onvif_path: None,
            rtsp_url: Some("rtsp://admin:secret@192.0.2.1/live".into()),
            snapshot_url: Some("http://admin:secret@192.0.2.1/snap.jpg".into()),
            profile_token: None,
            gb: Some(crate::GbConfig {
                device_id: "34020000001320000001".into(),
                password: "gbpass".into(),
                domain: None,
                channel_id: None,
                local_ip: None,
                local_sip_port: None,
                local_rtp_port: None,
            }),
            record: false,
            record_mode: RecordMode::Always,
            retention_days: None,
            max_storage_mb: None,
        };
        let mut new = old.clone();
        new.username = Some("".into());
        new.password = None;
        new.rtsp_url = Some(crate::redact_url_password(old.rtsp_url.as_deref().unwrap()));
        new.snapshot_url = Some(crate::redact_url_password(old.snapshot_url.as_deref().unwrap()));
        new.gb.as_mut().unwrap().password = String::new();
        merge_secrets(&mut new, &old);
        assert_eq!(new.username.as_deref(), Some("admin"));
        assert_eq!(new.password.as_deref(), Some("secret"));
        assert_eq!(new.rtsp_url, old.rtsp_url);
        assert_eq!(new.snapshot_url, old.snapshot_url);
        assert_eq!(new.gb.as_ref().unwrap().password, "gbpass");

        // 只改主机、保留 *** 占位符：新主机生效且旧密码被填回
        let mut moved = old.clone();
        moved.rtsp_url = Some("rtsp://admin:***@192.0.2.99:554/live".into());
        merge_secrets(&mut moved, &old);
        assert_eq!(moved.rtsp_url.as_deref(), Some("rtsp://admin:secret@192.0.2.99:554/live"));

        // 用户输入了全新密码：以新密码为准
        let mut fresh = old.clone();
        fresh.rtsp_url = Some("rtsp://admin:newpass@192.0.2.99:554/live".into());
        merge_secrets(&mut fresh, &old);
        assert_eq!(fresh.rtsp_url.as_deref(), Some("rtsp://admin:newpass@192.0.2.99:554/live"));
    }

    #[test]
    fn config_view_echoes_fields_and_redacts_password() {
        let cfg = CameraConfig {
            id: "c2".into(),
            name: "门口".into(),
            room_name: Some("玄关".into()),
            protocol: Protocol::Onvif,
            host: Some("192.0.2.10".into()),
            port: Some(8080),
            username: Some("admin".into()),
            password: Some("secret".into()),
            onvif_path: Some("/onvif/device_service".into()),
            rtsp_url: Some("rtsp://admin:secret@192.0.2.10:554/stream".into()),
            snapshot_url: Some("http://192.0.2.10/snap.jpg".into()),
            profile_token: Some("main".into()),
            gb: None,
            record: true,
            record_mode: RecordMode::Always,
            retention_days: Some(7),
            max_storage_mb: Some(512),
        };
        let mut info = CameraInfo::default();
        info.apply_config_view(&cfg);
        assert_eq!(info.record, true);
        assert_eq!(info.record_mode, RecordMode::Always);
        assert_eq!(info.retention_days, Some(7));
        assert_eq!(info.max_storage_mb, Some(512));
        assert_eq!(info.onvif_path.as_deref(), Some("/onvif/device_service"));
        assert_eq!(info.rtsp_url.as_deref(), Some("rtsp://admin:***@192.0.2.10:554/stream"));
        assert_eq!(info.snapshot_url.as_deref(), Some("http://192.0.2.10/snap.jpg"));
        assert_eq!(info.profile_token.as_deref(), Some("main"));
        let json = serde_json::to_string(&info).unwrap();
        assert!(!json.contains("secret"), "对外视图不应包含密码: {json}");
        assert!(json.contains("profiles"));
    }

    // ------------------------------------------------------------------ 录像计划 / 存储 / 事件 / NVR

    fn base_cfg(id: &str) -> CameraConfig {
        CameraConfig {
            id: id.into(),
            name: format!("摄像头{id}"),
            room_name: Some("客厅".into()),
            protocol: Protocol::Rtsp,
            host: None,
            port: None,
            username: None,
            password: None,
            onvif_path: None,
            rtsp_url: Some(format!("rtsp://192.0.2.10/{id}")),
            snapshot_url: None,
            profile_token: None,
            gb: None,
            record: false,
            record_mode: RecordMode::Off,
            retention_days: None,
            max_storage_mb: None,
        }
    }

    fn seg(id: &str, cam: &str, start: i64, end: i64, size: u64) -> RecordingSegment {
        RecordingSegment {
            id: id.into(),
            camera_id: cam.into(),
            camera_name: format!("摄像头{cam}"),
            channel: Some("main".into()),
            started_at: start,
            ended_at: end,
            duration_ms: (end - start).max(0) as u64,
            size_bytes: size,
            codec: Some("H.264".into()),
            width: 1280,
            height: 720,
        }
    }

    fn tmp_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("dwell-nvr-{tag}-{}", uuid::Uuid::new_v4().simple()));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn record_plan_normalizes_legacy_record_flag_and_validates() {
        let mut c = base_cfg("c1");
        c.record = true; // 旧配置：只有 record=true
        c.normalize_plan();
        assert_eq!(c.record_mode, RecordMode::Always);
        assert!(c.record);
        assert!(c.validate().is_ok());

        let mut c = base_cfg("c2");
        c.record_mode = RecordMode::Motion;
        c.normalize_plan();
        assert_eq!(c.record_mode, RecordMode::Motion);
        assert!(c.record, "motion 模式也应回显 record=true");
        assert!(c.validate().is_ok());

        let mut c = base_cfg("c3");
        c.record = true;
        c.record_mode = RecordMode::Off;
        c.normalize_plan();
        assert_eq!(c.record_mode, RecordMode::Always);

        let mut c = base_cfg("c4");
        c.record = false;
        c.record_mode = RecordMode::Off;
        c.normalize_plan();
        assert_eq!(c.record_mode, RecordMode::Off);
        assert!(!c.record);

        let mut c = base_cfg("c5");
        c.retention_days = Some(0);
        assert!(matches!(c.validate(), Err(CameraError::Invalid(_))));
        c.retention_days = Some(3651);
        assert!(matches!(c.validate(), Err(CameraError::Invalid(_))));
        c.retention_days = Some(30);
        c.max_storage_mb = Some(0);
        assert!(matches!(c.validate(), Err(CameraError::Invalid(_))));
        c.max_storage_mb = Some(1024);
        assert!(c.validate().is_ok());

        // 反序列化旧 JSON（没有新字段）默认 off，normalize 后沿用 record
        let mut legacy: CameraConfig =
            serde_json::from_str(r#"{"id":"c6","name":"旧","protocol":"rtsp","rtsp_url":"rtsp://h/s","record":true}"#)
                .unwrap();
        assert_eq!(legacy.record_mode, RecordMode::Off);
        assert_eq!(legacy.retention_days, None);
        legacy.normalize_plan();
        assert_eq!(legacy.record_mode, RecordMode::Always);
        assert_eq!(serde_json::to_value(legacy.record_mode).unwrap(), serde_json::json!("always"));
    }

    #[test]
    fn storage_and_event_clip_helpers() {
        let idx = vec![
            seg("s1", "a", 1_000, 61_000, 100),
            seg("s2", "a", 61_000, 121_000, 200),
            seg("s3", "b", 30_000, 90_000, 50),
        ];
        let a = storage_for(&idx, "a", true);
        assert_eq!(a.used_bytes, 300);
        assert_eq!(a.segment_count, 2);
        assert_eq!(a.oldest_ms, Some(1_000));
        assert_eq!(a.newest_ms, Some(121_000));
        assert!(a.configured);
        let none = storage_for(&idx, "zz", false);
        assert_eq!(none.segment_count, 0);
        assert_eq!(none.oldest_ms, None);
        assert!(!none.configured);

        let all = nvr_storage(&idx, true);
        assert_eq!(all.used_bytes, 350);
        assert_eq!(all.segment_count, 3);
        assert_eq!(all.oldest_ms, Some(1_000));
        assert_eq!(all.newest_ms, Some(121_000));

        // 事件 [40_000, 70_000] 与 a 的两段、b 的一段都重叠；[130_000, 140_000] 不与任何段重叠
        let clips = clips_for(&idx, "a", 40_000, 70_000);
        assert_eq!(clips.iter().map(|c| c.segment_id.as_str()).collect::<Vec<_>>(), vec!["s1", "s2"]);
        assert!(clips_for(&idx, "b", 130_000, 140_000).is_empty());
        assert_eq!(clips_for(&idx, "b", 30_000, 30_000).len(), 1);
    }

    #[tokio::test]
    async fn retention_removes_expired_and_oldest_over_quota() {
        let dir = tmp_dir("retention");
        let now = 1_800_000_000_000i64;
        let day = 86_400_000i64;
        let mb = 1024 * 1024u64;
        // cam a：按天保留 1 天；cam b：容量上限 1MB；cam c：无限制
        let idx = vec![
            seg("a-old", "a", now - 3 * day, now - 3 * day + 60_000, 1000),
            seg("a-new", "a", now - 3_600_000, now - 3_540_000, 1000),
            seg("b-1", "b", now - 300_000, now - 240_000, 700 * mb),
            seg("b-2", "b", now - 180_000, now - 120_000, 700 * mb),
            seg("c-1", "c", now - 10 * day, now - 10 * day + 60_000, 10),
        ];
        for s in &idx {
            let cam_dir = dir.join(sanitize_name(&s.camera_id));
            std::fs::create_dir_all(&cam_dir).unwrap();
            std::fs::write(cam_dir.join(format!("{}.mp4", s.id)), b"mp4").unwrap();
        }
        std::fs::write(dir.join("index.json"), serde_json::to_string(&idx).unwrap()).unwrap();

        let mgr = CameraManager::new();
        mgr.set_recordings_dir(dir.clone()).await;
        {
            let mut cams = mgr.inner.cameras.write().await;
            let mut a = base_cfg("a");
            a.retention_days = Some(1);
            let mut b = base_cfg("b");
            b.max_storage_mb = Some(1);
            cams.insert("a".into(), Arc::new(CamRuntime::new(a)));
            cams.insert("b".into(), Arc::new(CamRuntime::new(b)));
            cams.insert("c".into(), Arc::new(CamRuntime::new(base_cfg("c"))));
        }

        let removed = mgr.enforce_retention_at(now).await;
        let mut removed_ids: Vec<&str> = removed.iter().map(|s| s.id.as_str()).collect();
        removed_ids.sort();
        assert_eq!(removed_ids, vec!["a-old", "b-1"], "应清理过期段与超额的最旧段，保留最新一段");

        let left: Vec<String> = mgr.timeline(&RecordingFilter::default()).await.into_iter().map(|s| s.id).collect();
        let mut left_sorted = left.clone();
        left_sorted.sort();
        assert_eq!(left_sorted, vec!["a-new", "b-2", "c-1"]);
        // 时间轴按开始时间倒序
        assert_eq!(left[0], "b-2");
        assert_eq!(left[1], "a-new");

        // 文件与索引同步落盘
        assert!(!dir.join("a").join("a-old.mp4").exists());
        assert!(!dir.join("b").join("b-1.mp4").exists());
        assert!(dir.join("b").join("b-2.mp4").exists());
        let persisted: Vec<RecordingSegment> =
            serde_json::from_str(&std::fs::read_to_string(dir.join("index.json")).unwrap()).unwrap();
        assert_eq!(persisted.len(), 3);

        // 再次清理不应再删除任何段
        assert!(mgr.enforce_retention_at(now).await.is_empty());
        // CameraInfo 暴露存储用量与计划
        let info = mgr.info("b").await.unwrap();
        assert_eq!(info.storage.segment_count, 1);
        assert_eq!(info.storage.used_bytes, 700 * mb);
        assert_eq!(info.max_storage_mb, Some(1));
        assert!(info.storage.configured);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn events_are_merged_persisted_and_queryable() {
        let dir = tmp_dir("events");
        let mgr = CameraManager::new();
        mgr.set_recordings_dir(dir.clone()).await;
        {
            let mut cams = mgr.inner.cameras.write().await;
            cams.insert("a".into(), Arc::new(CamRuntime::new(base_cfg("a"))));
            cams.insert("b".into(), Arc::new(CamRuntime::new(base_cfg("b"))));
        }
        // 放入几段录像，用于事件片段标记
        {
            let mut idx = mgr.inner.index.lock().await;
            let now = now_ms();
            idx.push(seg("s-now", "a", now - 10_000, now + 50_000, 100));
            idx.push(seg("s-old", "a", now - 3_600_000, now - 3_540_000, 100));
        }

        mgr.report_event("a", CameraEventKind::Motion, true, None).await;
        mgr.report_event("a", CameraEventKind::Motion, true, None).await; // 重复触发合并
        let list = mgr.events(&EventFilter { camera_id: Some("a".into()), ..Default::default() }).await;
        assert_eq!(list.len(), 1, "进行中的同类型事件应合并");
        let ev = list[0].clone();
        assert!(ev.active);
        assert!(ev.ended_at.is_none());
        assert!(ev.id.starts_with("evt-"));
        assert!(ev.thumbnail.is_some());
        assert!(ev.clips.iter().any(|c| c.segment_id == "s-now"), "事件应标记重叠的录像段: {:?}", ev.clips);
        assert!(!ev.clips.iter().any(|c| c.segment_id == "s-old"));
        // 事件索引已落盘
        let raw = std::fs::read_to_string(dir.join("events.json")).unwrap();
        assert!(raw.contains(&ev.id));

        // 快照文件就绪后可按事件 id 读取
        let tdir = dir.join("thumbnails");
        std::fs::create_dir_all(&tdir).unwrap();
        std::fs::write(tdir.join(format!("{}.jpg", ev.id)), b"jpeg-bytes").unwrap();
        assert_eq!(mgr.event_thumbnail(&ev.id).await.unwrap(), b"jpeg-bytes");
        assert!(matches!(mgr.event_thumbnail("evt-missing").await, Err(CameraError::NotFound(_))));
        assert!(matches!(mgr.event_thumbnail("../x").await, Err(CameraError::Invalid(_))));

        // 结束事件
        mgr.report_event("a", CameraEventKind::Motion, false, None).await;
        let list = mgr.events(&EventFilter::default()).await;
        assert_eq!(list.len(), 1);
        assert!(!list[0].active);
        assert!(list[0].ended_at.is_some());
        assert_eq!(list[0].id, ev.id);

        // 另一台摄像头的新事件 + 筛选
        mgr.report_event("b", CameraEventKind::Motion, true, Some("ch2".into())).await;
        assert_eq!(mgr.events(&EventFilter::default()).await.len(), 2);
        assert_eq!(mgr.events(&EventFilter { camera_id: Some("b".into()), ..Default::default() }).await.len(), 1);
        assert_eq!(mgr.events(&EventFilter { limit: Some(1), ..Default::default() }).await.len(), 1);
        let future = now_ms() + 60_000;
        assert!(mgr.events(&EventFilter { from: Some(future), ..Default::default() }).await.is_empty());
        let past = now_ms() - 60_000;
        assert!(mgr.events(&EventFilter { to: Some(past), ..Default::default() }).await.is_empty());

        // NVR 总览
        let ov = mgr.overview().await;
        assert_eq!(ov.cameras.len(), 2);
        assert_eq!(ov.event_count, 2);
        assert_eq!(ov.recent_events.len(), 2);
        assert_eq!(ov.storage.segment_count, 2);
        assert_eq!(ov.storage.used_bytes, 200);
        assert_eq!(ov.online_count, 0);
        assert_eq!(ov.recording_count, 0);
        assert!(ov.generated_at > 0);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn timeline_filters_by_camera_channel_and_time() {
        let dir = tmp_dir("timeline");
        let now = 1_800_000_000_000i64;
        let mut s1 = seg("t1", "a", now - 300_000, now - 240_000, 10);
        let mut s2 = seg("t2", "b", now - 200_000, now - 140_000, 10);
        let mut s3 = seg("t3", "a", now - 100_000, now - 40_000, 10);
        s1.channel = Some("main".into());
        s2.channel = Some("sub".into());
        s3.channel = Some("sub".into());
        let idx = vec![s1, s2, s3];
        std::fs::write(dir.join("index.json"), serde_json::to_string(&idx).unwrap()).unwrap();
        let mgr = CameraManager::new();
        mgr.set_recordings_dir(dir.clone()).await;
        {
            let mut cams = mgr.inner.cameras.write().await;
            cams.insert("a".into(), Arc::new(CamRuntime::new(base_cfg("a"))));
            cams.insert("b".into(), Arc::new(CamRuntime::new(base_cfg("b"))));
        }
        let all = mgr.timeline(&RecordingFilter::default()).await;
        assert_eq!(all.iter().map(|s| s.id.as_str()).collect::<Vec<_>>(), vec!["t3", "t2", "t1"]);
        let by_cam = mgr.timeline(&RecordingFilter { camera_id: Some("a".into()), ..Default::default() }).await;
        assert_eq!(by_cam.iter().map(|s| s.id.as_str()).collect::<Vec<_>>(), vec!["t3", "t1"]);
        let by_ch = mgr.timeline(&RecordingFilter { channel: Some("sub".into()), ..Default::default() }).await;
        assert_eq!(by_ch.iter().map(|s| s.id.as_str()).collect::<Vec<_>>(), vec!["t3", "t2"]);
        // 日期范围 [now-250s, now-150s] 只命中 t2 与（部分重叠的）t1
        let ranged = mgr
            .timeline(&RecordingFilter { from: Some(now - 250_000), to: Some(now - 150_000), ..Default::default() })
            .await;
        assert_eq!(ranged.iter().map(|s| s.id.as_str()).collect::<Vec<_>>(), vec!["t2", "t1"]);
        let limited = mgr.timeline(&RecordingFilter { limit: Some(2), ..Default::default() }).await;
        assert_eq!(limited.len(), 2);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
