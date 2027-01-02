//! 自托管反向中继客户端（中枢侧，出站长轮询）。
//!
//! 家庭中枢位于内网、没有公网 IP：本模块主动出站连接公网 `dwell-relay`，
//! 长轮询 `/relay/{hub_id}/poll` 取出外部请求，转发到本机 `http://127.0.0.1:{api_port}`，
//! 再把响应通过 `/relay/{hub_id}/respond/{req_id}` 回传。relay 只做转发，不存业务数据。
//!
//! 配置来源（后者覆盖前者）：
//! 1. SQLite settings `remote_access.config`（通过 `PUT /api/v1/remote-access` 保存）
//! 2. hub.json 的 `remote_access` 段
//! 3. 环境变量 `DWELL_RELAY_URL` / `DWELL_RELAY_TOKEN` / `DWELL_RELAY_HUB_ID` / `DWELL_RELAY_ENABLED`
//!
//! 安全：token 只保存在本机存储与内存中，`GET /api/v1/remote-access` 只返回 `token_set`。

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use base64::Engine as _;
use dwell_api::{RemoteAccessUpdate, RemoteAccessView};
use dwell_core::app::AppError;
use dwell_core::now_ms;
use dwell_store::Store;
use serde::{Deserialize, Serialize};
use tokio::sync::Notify;
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;
use tracing::{debug, info, warn};

/// SQLite settings 表中保存远程访问配置的键（JSON，含 token，接口永不回显）。
pub const REMOTE_ACCESS_SETTING_KEY: &str = "remote_access.config";

pub const ENV_RELAY_URL: &str = "DWELL_RELAY_URL";
pub const ENV_RELAY_TOKEN: &str = "DWELL_RELAY_TOKEN";
pub const ENV_RELAY_HUB_ID: &str = "DWELL_RELAY_HUB_ID";
pub const ENV_RELAY_ENABLED: &str = "DWELL_RELAY_ENABLED";

/// 环境变量缺省 hub_id（仅设置 URL+TOKEN 时使用）。
const DEFAULT_ENV_HUB_ID: &str = "dwell-home";
/// relay 端长轮询挂起时长上限（客户端请求超时 = 该值 + 余量）。
const POLL_TIMEOUT_S: u64 = 25;
/// 转发到本机 API 的超时。
const LOCAL_TIMEOUT_S: u64 = 30;

/// 持久化的远程访问配置（含 token，禁止直接序列化给前端）。
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct RemoteAccessConfig {
    #[serde(default)]
    pub enabled: bool,
    #[serde(default)]
    pub relay_url: String,
    #[serde(default)]
    pub hub_id: String,
    #[serde(default)]
    pub token: String,
}

impl RemoteAccessConfig {
    /// relay_url / hub_id / token 是否都已具备。
    pub fn configured(&self) -> bool {
        !self.relay_url.trim().is_empty() && !self.hub_id.trim().is_empty() && !self.token.trim().is_empty()
    }
    /// 是否应当运行出站轮询。
    pub fn should_run(&self) -> bool {
        self.enabled && self.configured()
    }
    /// 规整：去首尾空白、relay_url 去末尾 `/`。
    fn normalized(mut self) -> Self {
        self.relay_url = self.relay_url.trim().trim_end_matches('/').to_string();
        self.hub_id = self.hub_id.trim().to_string();
        self.token = self.token.trim().to_string();
        self
    }
}

/// hub.json 的 `remote_access` 段（字段缺省表示不覆盖）。
#[derive(Debug, Clone, Default, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct RemoteAccessFileConfig {
    #[serde(default)]
    pub enabled: Option<bool>,
    #[serde(default)]
    pub relay_url: Option<String>,
    #[serde(default)]
    pub hub_id: Option<String>,
    #[serde(default)]
    pub token: Option<String>,
}

/// 环境变量来源的覆盖项。
#[derive(Debug, Clone, Default)]
pub struct RemoteAccessEnv {
    pub enabled: Option<bool>,
    pub relay_url: Option<String>,
    pub hub_id: Option<String>,
    pub token: Option<String>,
}

impl RemoteAccessEnv {
    pub fn from_process() -> Self {
        fn nonempty(key: &str) -> Option<String> {
            std::env::var(key)
                .ok()
                .map(|v| v.trim().to_string())
                .filter(|v| !v.is_empty())
        }
        let enabled = nonempty(ENV_RELAY_ENABLED).map(|v| !matches!(v.to_ascii_lowercase().as_str(), "0" | "false" | "off" | "no"));
        let relay_url = nonempty(ENV_RELAY_URL);
        let token = nonempty(ENV_RELAY_TOKEN);
        let hub_id = nonempty(ENV_RELAY_HUB_ID);
        let any = enabled.is_some() || relay_url.is_some() || token.is_some() || hub_id.is_some();
        if !any {
            return Self::default();
        }
        // 只要通过环境变量提供了 relay 地址或 token，就视为希望启用（除非显式禁用）。
        let enabled = Some(enabled.unwrap_or(relay_url.is_some() || token.is_some()));
        Self {
            enabled,
            relay_url,
            hub_id,
            token,
        }
    }
}

/// 合并配置来源：store 保存值 → hub.json → 环境变量（后者覆盖前者）。
pub fn merge_sources(
    stored: Option<RemoteAccessConfig>,
    file: Option<&RemoteAccessFileConfig>,
    env: &RemoteAccessEnv,
) -> RemoteAccessConfig {
    let mut cfg = stored.unwrap_or_default();
    if let Some(f) = file {
        if let Some(v) = f.enabled {
            cfg.enabled = v;
        }
        if let Some(v) = &f.relay_url {
            cfg.relay_url = v.clone();
        }
        if let Some(v) = &f.hub_id {
            cfg.hub_id = v.clone();
        }
        if let Some(v) = &f.token {
            cfg.token = v.clone();
        }
    }
    // 环境变量显式给出开关则以其为准；否则只要提供了 relay 地址或 token 就视为希望启用。
    if let Some(v) = env.enabled.or_else(|| (env.relay_url.is_some() || env.token.is_some()).then_some(true)) {
        cfg.enabled = v;
    }
    if let Some(v) = &env.relay_url {
        cfg.relay_url = v.clone();
    }
    if let Some(v) = &env.token {
        cfg.token = v.clone();
    }
    if let Some(v) = &env.hub_id {
        cfg.hub_id = v.clone();
    } else if env.relay_url.is_some() || env.token.is_some() {
        if cfg.hub_id.trim().is_empty() {
            cfg.hub_id = DEFAULT_ENV_HUB_ID.to_string();
        }
    }
    cfg.normalized()
}

/// 读取初始配置（store → hub.json → 环境变量）。
pub fn resolve_initial(store: Option<&Store>, file: Option<&RemoteAccessFileConfig>) -> RemoteAccessConfig {
    let stored = store
        .and_then(|s| s.get_setting(REMOTE_ACCESS_SETTING_KEY).ok().flatten())
        .and_then(|json| match serde_json::from_str::<RemoteAccessConfig>(&json) {
            Ok(c) => Some(c),
            Err(e) => {
                warn!(error = %e, "解析已保存的远程访问配置失败，已忽略");
                None
            }
        });
    merge_sources(stored, file, &RemoteAccessEnv::from_process())
}

/// 校验并规整 relay_url：必须是 http(s) 绝对地址，不含用户名/密码/查询串。
pub fn validate_relay_url(raw: &str) -> Result<String, AppError> {
    let text = raw.trim().trim_end_matches('/');
    if text.is_empty() {
        return Err(AppError::Invalid("relay_url 不能为空".into()));
    }
    let url = reqwest::Url::parse(text).map_err(|_| AppError::Invalid("relay_url 不是合法地址（示例 https://relay.example.com）".into()))?;
    if !matches!(url.scheme(), "http" | "https") {
        return Err(AppError::Invalid("relay_url 只支持 http:// 或 https://".into()));
    }
    if url.host_str().map(|h| h.is_empty()).unwrap_or(true) {
        return Err(AppError::Invalid("relay_url 缺少主机名".into()));
    }
    if !url.username().is_empty() || url.password().is_some() {
        return Err(AppError::Invalid("relay_url 不应包含用户名或密码".into()));
    }
    if url.query().is_some() || url.fragment().is_some() {
        return Err(AppError::Invalid("relay_url 不应包含查询串或片段".into()));
    }
    Ok(text.to_string())
}

/// 校验 hub_id：字母/数字/-/_，1-64 位。
pub fn validate_hub_id(raw: &str) -> Result<String, AppError> {
    let text = raw.trim();
    if text.is_empty() || text.len() > 64 || !text.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_') {
        return Err(AppError::Invalid("hub_id 只能包含字母、数字、-、_，长度 1-64".into()));
    }
    Ok(text.to_string())
}

#[derive(Debug, Clone, Deserialize)]
struct PendingRequest {
    req_id: String,
    method: String,
    path: String,
    #[serde(default)]
    headers: Vec<(String, String)>,
    #[serde(default)]
    body_base64: String,
}

#[derive(Debug, Clone, Serialize)]
struct RelayResponse {
    status: u16,
    headers: Vec<(String, String)>,
    body_base64: String,
}

fn is_hop_by_hop(name: &str) -> bool {
    matches!(
        name,
        "connection"
            | "keep-alive"
            | "proxy-authenticate"
            | "proxy-authorization"
            | "proxy-connection"
            | "te"
            | "trailer"
            | "transfer-encoding"
            | "upgrade"
            | "host"
            | "content-length"
    )
}

struct Shared {
    config: Option<RemoteAccessConfig>,
    local_port: Option<u16>,
    connected: bool,
    running: bool,
    last_heartbeat: Option<i64>,
    last_error: Option<String>,
    remote_base_url: Option<String>,
    latency_ms: Option<i64>,
    requests_forwarded: u64,
    generation: u64,
}

/// 远程访问管理器：保存配置、热启动/停止出站长轮询、对外暴露状态视图。
pub struct RelayManager {
    shared: Mutex<Shared>,
    notify: Notify,
    client: reqwest::Client,
    shutdown: CancellationToken,
    version: String,
    store: Option<Arc<Store>>,
    handle: Mutex<Option<JoinHandle<()>>>,
}

impl RelayManager {
    /// `local_port` 为本机 dwell-api 实际监听端口（网关模式或端口为 0 时传 `None`）。
    pub fn new(local_port: Option<u16>, shutdown: CancellationToken, store: Option<Arc<Store>>, version: impl Into<String>) -> Arc<Self> {
        let client = reqwest::Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .connect_timeout(Duration::from_secs(10))
            .build()
            .unwrap_or_else(|_| reqwest::Client::new());
        Arc::new(Self {
            shared: Mutex::new(Shared {
                config: None,
                local_port,
                connected: false,
                running: false,
                last_heartbeat: None,
                last_error: None,
                remote_base_url: None,
                latency_ms: None,
                requests_forwarded: 0,
                generation: 0,
            }),
            notify: Notify::new(),
            client,
            shutdown,
            version: version.into(),
            store,
            handle: Mutex::new(None),
        })
    }

    /// 设置启动时的初始配置（不写存储）。
    pub fn set_initial(&self, cfg: RemoteAccessConfig) {
        let mut s = self.shared.lock().unwrap();
        s.config = Some(cfg.normalized());
    }

    /// 按当前配置启动/停止出站轮询（可重复调用，热生效）。
    pub fn start(self: &Arc<Self>) {
        self.restart();
    }

    /// 停止出站轮询并释放后台任务。
    #[allow(dead_code)]
    pub fn stop(&self) {
        let mut s = self.shared.lock().unwrap();
        s.generation += 1;
        s.running = false;
        s.connected = false;
        drop(s);
        if let Some(h) = self.handle.lock().unwrap().take() {
            h.abort();
        }
    }

    /// 当前状态视图（绝不包含 token）。
    pub fn view(&self) -> RemoteAccessView {
        let s = self.shared.lock().unwrap();
        let cfg = s.config.clone().unwrap_or_default();
        let configured = cfg.configured();
        let connected = s.connected && s.running;
        let expected = if cfg.enabled && !cfg.relay_url.is_empty() && !cfg.hub_id.is_empty() {
            Some(format!("{}/{}", cfg.relay_url, cfg.hub_id))
        } else {
            None
        };
        let remote_base_url = if connected {
            s.remote_base_url.clone().or(expected)
        } else {
            expected
        };
        RemoteAccessView {
            enabled: cfg.enabled,
            configured,
            relay_url: (!cfg.relay_url.is_empty()).then(|| cfg.relay_url.clone()),
            hub_id: (!cfg.hub_id.is_empty()).then(|| cfg.hub_id.clone()),
            connected,
            last_heartbeat: s.last_heartbeat,
            last_error: s.last_error.clone(),
            remote_base_url,
            token_set: !cfg.token.is_empty(),
            version: Some(self.version.clone()),
            latency_ms: s.latency_ms,
            requests_forwarded: s.requests_forwarded,
            websocket_forwarding: false,
        }
    }

    /// 保存配置并热启动/停止轮询。`token` 留空表示保留已保存的 token；`clear_token` 清空。
    pub fn update(self: &Arc<Self>, req: RemoteAccessUpdate) -> Result<RemoteAccessView, AppError> {
        let mut next = {
            let s = self.shared.lock().unwrap();
            s.config.clone().unwrap_or_default()
        };
        if let Some(enabled) = req.enabled {
            next.enabled = enabled;
        }
        if let Some(url) = &req.relay_url {
            if url.trim().is_empty() {
                next.relay_url.clear();
            } else {
                next.relay_url = validate_relay_url(url)?;
            }
        }
        if let Some(hub_id) = &req.hub_id {
            if hub_id.trim().is_empty() {
                next.hub_id.clear();
            } else {
                next.hub_id = validate_hub_id(hub_id)?;
            }
        }
        if req.clear_token == Some(true) {
            next.token.clear();
        }
        if let Some(token) = &req.token {
            let t = token.trim();
            if !t.is_empty() {
                if t.chars().any(|c| c.is_whitespace() || c.is_control()) {
                    return Err(AppError::Invalid("token 不能包含空白或控制字符".into()));
                }
                next.token = t.to_string();
            }
        }
        next = next.normalized();
        if next.enabled && !next.configured() {
            return Err(AppError::Invalid(
                "启用远程访问需要填写 relay_url、hub_id 与 token".into(),
            ));
        }
        if let Some(store) = &self.store {
            let json = serde_json::to_string(&next).map_err(|e| AppError::Persist(format!("序列化远程访问配置失败：{e}")))?;
            store
                .set_setting(REMOTE_ACCESS_SETTING_KEY, &json)
                .map_err(|e| AppError::Persist(format!("保存远程访问配置失败：{e}")))?;
        }
        {
            let mut s = self.shared.lock().unwrap();
            s.config = Some(next);
        }
        self.restart();
        Ok(self.view())
    }

    fn restart(self: &Arc<Self>) {
        let (gen, cfg, port) = {
            let mut s = self.shared.lock().unwrap();
            s.generation += 1;
            s.connected = false;
            s.running = false;
            s.last_error = None;
            s.remote_base_url = None;
            (s.generation, s.config.clone(), s.local_port)
        };
        if let Some(h) = self.handle.lock().unwrap().take() {
            h.abort();
        }
        let Some(cfg) = cfg else { return };
        if !cfg.enabled {
            return;
        }
        if !cfg.should_run() {
            self.record_err(gen, "远程访问配置不完整：需要 relay_url、hub_id 与 token".into());
            return;
        }
        let Some(port) = port else {
            self.record_err(gen, "无法确定本机 API 端口（网关模式或端口为 0），远程访问未启动".into());
            return;
        };
        {
            let mut s = self.shared.lock().unwrap();
            s.running = true;
        }
        let me = self.clone();
        let handle = tokio::spawn(async move { me.worker(gen, cfg, port).await });
        *self.handle.lock().unwrap() = Some(handle);
    }

    fn is_current(&self, gen: u64) -> bool {
        self.shared.lock().unwrap().generation == gen
    }

    fn record_ok(&self, gen: u64, remote_base_url: Option<String>, latency_ms: Option<i64>) {
        let mut s = self.shared.lock().unwrap();
        if s.generation != gen {
            return;
        }
        s.connected = true;
        s.last_heartbeat = Some(now_ms());
        s.last_error = None;
        if let Some(u) = remote_base_url {
            if !u.is_empty() {
                s.remote_base_url = Some(u);
            }
        }
        if let Some(l) = latency_ms {
            s.latency_ms = Some(l);
        }
    }

    fn record_err(&self, gen: u64, message: String) {
        let mut s = self.shared.lock().unwrap();
        if s.generation != gen {
            return;
        }
        let changed = s.last_error.as_deref() != Some(message.as_str());
        s.last_error = Some(message.clone());
        s.connected = false;
        drop(s);
        if changed {
            warn!(error = %message, "远程访问中继异常");
        }
    }

    fn bump_forwarded(&self, gen: u64) {
        let mut s = self.shared.lock().unwrap();
        if s.generation == gen {
            s.requests_forwarded += 1;
        }
    }

    async fn sleep_or_stop(&self, gen: u64, ms: u64) -> bool {
        let deadline = tokio::time::Instant::now() + Duration::from_millis(ms);
        loop {
            if !self.is_current(gen) || self.shutdown.is_cancelled() {
                return false;
            }
            tokio::select! {
                _ = tokio::time::sleep_until(deadline) => return true,
                _ = self.notify.notified() => {}
                _ = self.shutdown.cancelled() => return false,
            }
        }
    }

    async fn worker(self: Arc<Self>, gen: u64, cfg: RemoteAccessConfig, port: u16) {
        let base = cfg.relay_url.trim_end_matches('/').to_string();
        let mut backoff_ms: u64 = 500;
        let mut last_latency: i64 = 0;
        info!(relay = %base, hub_id = %cfg.hub_id, "远程访问中继客户端已启动（出站长轮询）");
        loop {
            if !self.is_current(gen) || self.shutdown.is_cancelled() {
                break;
            }
            // 1) 心跳：上报在线/版本/延迟，并拿到 relay 视角的远程访问基地址。
            let started = Instant::now();
            let hb = self
                .client
                .post(format!("{base}/relay/{}/heartbeat", cfg.hub_id))
                .query(&[("token", cfg.token.as_str())])
                .json(&serde_json::json!({ "version": self.version, "latency_ms": last_latency }))
                .timeout(Duration::from_secs(10))
                .send()
                .await;
            let latency = started.elapsed().as_millis() as i64;
            match hb {
                Ok(resp) if resp.status().is_success() => {
                    let body: serde_json::Value = resp.json().await.unwrap_or_default();
                    let remote = body.get("remote_base_url").and_then(|v| v.as_str()).map(|s| s.to_string());
                    self.record_ok(gen, remote, Some(latency));
                    last_latency = latency;
                    backoff_ms = 500;
                }
                Ok(resp) => {
                    let status = resp.status().as_u16();
                    let text = resp.text().await.unwrap_or_default();
                    self.record_err(gen, relay_http_error(status, &text));
                    if !self.sleep_or_stop(gen, backoff_ms).await {
                        break;
                    }
                    backoff_ms = next_backoff(backoff_ms, status);
                    continue;
                }
                Err(e) => {
                    self.record_err(gen, format!("无法连接 relay：{}", friendly(&e)));
                    if !self.sleep_or_stop(gen, backoff_ms).await {
                        break;
                    }
                    backoff_ms = next_backoff(backoff_ms, 0);
                    continue;
                }
            }

            // 2) 长轮询：取一条外部请求（relay 挂起最多 ~25s；期间可被配置变更/关停打断）。
            let poll = self
                .client
                .get(format!("{base}/relay/{}/poll", cfg.hub_id))
                .query(&[
                    ("token", cfg.token.as_str()),
                    ("version", self.version.as_str()),
                    ("latency_ms", &last_latency.to_string()),
                ])
                .timeout(Duration::from_secs(POLL_TIMEOUT_S + 15))
                .send();
            let notified = self.notify.notified();
            tokio::pin!(notified);
            let polled = tokio::select! {
                r = poll => Some(r),
                _ = &mut notified => None,
                _ = self.shutdown.cancelled() => None,
            };
            let resp = match polled {
                None => continue,
                Some(Ok(r)) => r,
                Some(Err(e)) => {
                    self.record_err(gen, format!("轮询 relay 失败：{}", friendly(&e)));
                    if !self.sleep_or_stop(gen, backoff_ms).await {
                        break;
                    }
                    backoff_ms = next_backoff(backoff_ms, 0);
                    continue;
                }
            };
            match resp.status().as_u16() {
                204 => {
                    // 长轮询窗口内没有外部请求，属正常。
                    self.record_ok(gen, None, None);
                    backoff_ms = 500;
                }
                200 => {
                    let pending: PendingRequest = match resp.json().await {
                        Ok(p) => p,
                        Err(e) => {
                            self.record_err(gen, format!("解析 relay 下发的请求失败：{e}"));
                            continue;
                        }
                    };
                    let relay_resp = self.forward(port, &pending).await;
                    let ok_status = relay_resp.status;
                    match self
                        .client
                        .post(format!("{base}/relay/{}/respond/{}", cfg.hub_id, pending.req_id))
                        .query(&[("token", cfg.token.as_str())])
                        .json(&relay_resp)
                        .timeout(Duration::from_secs(10))
                        .send()
                        .await
                    {
                        Ok(r) if r.status().is_success() => {
                            self.record_ok(gen, None, None);
                            self.bump_forwarded(gen);
                            debug!(method = %pending.method, path = %pending.path, status = ok_status, "已转发远程请求");
                        }
                        Ok(r) => {
                            let s = r.status().as_u16();
                            self.record_err(gen, format!("回传响应失败（HTTP {s}），该请求可能已超时"));
                        }
                        Err(e) => {
                            self.record_err(gen, format!("回传响应失败：{}", friendly(&e)));
                        }
                    }
                    backoff_ms = 500;
                }
                status => {
                    let text = resp.text().await.unwrap_or_default();
                    self.record_err(gen, relay_http_error(status, &text));
                    if !self.sleep_or_stop(gen, backoff_ms).await {
                        break;
                    }
                    backoff_ms = next_backoff(backoff_ms, status);
                }
            }
        }
        let mut s = self.shared.lock().unwrap();
        if s.generation == gen {
            s.running = false;
            s.connected = false;
        }
    }

    /// 把 relay 下发的请求转发到本机 dwell-api，返回可回传的响应（失败时回传 502 JSON）。
    async fn forward(&self, port: u16, pending: &PendingRequest) -> RelayResponse {
        let path = if pending.path.starts_with('/') {
            pending.path.clone()
        } else {
            format!("/{}", pending.path)
        };
        let url = format!("http://127.0.0.1:{port}{path}");
        let method = reqwest::Method::from_bytes(pending.method.as_bytes()).unwrap_or(reqwest::Method::GET);
        let mut rb = self
            .client
            .request(method, &url)
            .timeout(Duration::from_secs(LOCAL_TIMEOUT_S));
        for (k, v) in &pending.headers {
            let lower = k.to_ascii_lowercase();
            // accept-encoding 也跳过：本客户端不做解压，避免把压缩后的字节原样回传。
            if is_hop_by_hop(&lower) || lower == "accept-encoding" {
                continue;
            }
            if let (Ok(name), Ok(val)) = (
                reqwest::header::HeaderName::from_bytes(lower.as_bytes()),
                reqwest::header::HeaderValue::from_str(v),
            ) {
                rb = rb.header(name, val);
            }
        }
        let body = base64::engine::general_purpose::STANDARD
            .decode(pending.body_base64.as_bytes())
            .unwrap_or_default();
        if !body.is_empty() {
            rb = rb.body(body);
        }
        match rb.send().await {
            Ok(resp) => {
                let status = resp.status().as_u16();
                let mut headers = Vec::new();
                for (k, v) in resp.headers() {
                    let lower = k.as_str().to_ascii_lowercase();
                    if is_hop_by_hop(&lower) {
                        continue;
                    }
                    if let Ok(v) = v.to_str() {
                        headers.push((lower, v.to_string()));
                    }
                }
                let bytes = resp.bytes().await.unwrap_or_default();
                RelayResponse {
                    status,
                    headers,
                    body_base64: base64::engine::general_purpose::STANDARD.encode(&bytes),
                }
            }
            Err(e) => {
                let body = serde_json::json!({
                    "error": "hub_unreachable",
                    "message": format!("中枢本机接口不可达：{}", friendly(&e)),
                })
                .to_string();
                RelayResponse {
                    status: 502,
                    headers: vec![("content-type".into(), "application/json".into())],
                    body_base64: base64::engine::general_purpose::STANDARD.encode(body.as_bytes()),
                }
            }
        }
    }
}

fn next_backoff(current: u64, http_status: u16) -> u64 {
    // 鉴权/路由类错误不会因快速重试而恢复，放慢到 10s 起。
    let floor = if matches!(http_status, 401 | 403 | 404) { 10_000 } else { 0 };
    (current.saturating_mul(2)).max(floor).min(if floor > 0 { 30_000 } else { 8_000 })
}

fn relay_http_error(status: u16, body: &str) -> String {
    let snippet: String = body.chars().take(160).collect();
    match status {
        401 | 403 => "relay 鉴权失败：请检查 token 是否与 dwell-relay 的 --token 一致".to_string(),
        404 => "relay 找不到该 hub_id：请检查 hub_id 是否与 dwell-relay 的 --hub-id 配置一致".to_string(),
        429 => "relay 限流（HTTP 429），稍后重试".to_string(),
        _ if status >= 500 => format!("relay 服务端错误（HTTP {status}），稍后重试"),
        _ => format!("relay 返回异常状态（HTTP {status}）：{snippet}"),
    }
}

/// 只给出错误类别，不回显可能含 token 的 URL。
fn friendly(e: &reqwest::Error) -> String {
    if e.is_timeout() {
        "请求超时".to_string()
    } else if e.is_connect() {
        "无法建立连接（网络不可达或服务未启动）".to_string()
    } else if e.is_decode() {
        "响应解析失败".to_string()
    } else {
        "网络错误".to_string()
    }
}

/// 启动流程调用：解析初始配置、挂载到 `Hub` 并在启用时启动出站长轮询。
///
/// `store` 为 `None`（`--sim`）时配置只保存在内存；`file` 为 hub.json 的 `remote_access` 段。
pub fn bootstrap(
    hub: &Arc<crate::hub::Hub>,
    store: Option<Arc<Store>>,
    file: Option<&RemoteAccessFileConfig>,
    api_cfg: &dwell_api::ApiConfig,
    shutdown: CancellationToken,
) {
    let initial = resolve_initial(store.as_deref(), file);
    let manager = RelayManager::new(
        local_api_port(api_cfg),
        shutdown,
        store,
        env!("CARGO_PKG_VERSION"),
    );
    manager.set_initial(initial);
    hub.attach_remote(manager.clone());
    manager.start();
}

/// 从 ApiConfig 解析本机转发目标端口：网关模式（Unix Socket）或端口为 0 时返回 `None`。
pub fn local_api_port(cfg: &dwell_api::ApiConfig) -> Option<u16> {
    if cfg.gateway.is_some() {
        return None;
    }
    let port = cfg.bind.port();
    (port != 0).then_some(port)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validate_urls_and_hub_ids() {
        assert_eq!(validate_relay_url("https://relay.example.com/").unwrap(), "https://relay.example.com");
        assert_eq!(validate_relay_url(" http://127.0.0.1:8790 ").unwrap(), "http://127.0.0.1:8790");
        assert_eq!(validate_relay_url("https://relay.example.com/dwell").unwrap(), "https://relay.example.com/dwell");
        assert!(validate_relay_url("").is_err());
        assert!(validate_relay_url("ftp://x").is_err());
        assert!(validate_relay_url("relay.example.com").is_err());
        assert!(validate_relay_url("https://user:pass@relay.example.com").is_err());
        assert!(validate_relay_url("https://relay.example.com/?a=1").is_err());
        assert!(validate_relay_url("not a url").is_err());

        assert_eq!(validate_hub_id(" home-1_A ").unwrap(), "home-1_A");
        assert!(validate_hub_id("").is_err());
        assert!(validate_hub_id("a/b").is_err());
        assert!(validate_hub_id("家庭").is_err());
        assert!(validate_hub_id(&"a".repeat(65)).is_err());
        assert!(validate_hub_id(&"a".repeat(64)).is_ok());
    }

    #[test]
    fn merge_sources_precedence() {
        let stored = RemoteAccessConfig {
            enabled: false,
            relay_url: "https://old.example.com/".into(),
            hub_id: "home".into(),
            token: "old-token".into(),
        };
        let file = RemoteAccessFileConfig {
            enabled: Some(true),
            relay_url: Some("https://file.example.com".into()),
            hub_id: None,
            token: None,
        };
        // 仅 store + file
        let cfg = merge_sources(Some(stored.clone()), Some(&file), &RemoteAccessEnv::default());
        assert!(cfg.enabled);
        assert_eq!(cfg.relay_url, "https://file.example.com");
        assert_eq!(cfg.hub_id, "home");
        assert_eq!(cfg.token, "old-token");
        assert!(cfg.configured() && cfg.should_run());

        // 环境变量覆盖 file/store；缺省 hub_id 自动补 dwell-home
        let env = RemoteAccessEnv {
            enabled: None,
            relay_url: Some("https://env.example.com/".into()),
            hub_id: None,
            token: Some("env-token".into()),
        };
        let cfg = merge_sources(None, None, &env);
        assert!(cfg.enabled);
        assert_eq!(cfg.relay_url, "https://env.example.com");
        assert_eq!(cfg.hub_id, DEFAULT_ENV_HUB_ID);
        assert_eq!(cfg.token, "env-token");
        assert_eq!(cfg.relay_url, "https://env.example.com");

        // 显式禁用
        let env = RemoteAccessEnv {
            enabled: Some(false),
            relay_url: Some("https://env.example.com".into()),
            hub_id: Some("h2".into()),
            token: Some("t".into()),
        };
        let cfg = merge_sources(None, None, &env);
        assert!(!cfg.enabled);
        assert!(!cfg.should_run());
        assert!(cfg.configured());

        // 空环境不覆盖
        let cfg = merge_sources(Some(stored.clone()), None, &RemoteAccessEnv::default());
        assert_eq!(cfg.relay_url, "https://old.example.com");
        assert!(!cfg.enabled);
    }

    #[test]
    fn config_redaction_and_errors() {
        let mgr = RelayManager::new(None, CancellationToken::new(), None, "test-version");
        let err = mgr
            .update(RemoteAccessUpdate {
                enabled: Some(true),
                relay_url: Some("https://relay.example.com".into()),
                hub_id: Some("home".into()),
                token: None,
                clear_token: None,
            })
            .unwrap_err();
        assert!(matches!(err, AppError::Invalid(_)), "缺 token 启用应报 Invalid");

        let err = mgr
            .update(RemoteAccessUpdate {
                relay_url: Some("ftp://bad".into()),
                ..Default::default()
            })
            .unwrap_err();
        assert!(matches!(err, AppError::Invalid(_)));

        // 保存但不启用：token 不回显，仅 token_set=true
        let view = mgr
            .update(RemoteAccessUpdate {
                enabled: Some(false),
                relay_url: Some("https://relay.example.com/".into()),
                hub_id: Some("home".into()),
                token: Some("super-secret-token".into()),
                clear_token: None,
            })
            .unwrap();
        assert!(view.configured);
        assert!(view.token_set);
        assert!(!view.enabled);
        assert_eq!(view.relay_url.as_deref(), Some("https://relay.example.com"));
        assert_eq!(view.hub_id.as_deref(), Some("home"));
        assert_eq!(view.remote_base_url, None);
        let json = serde_json::to_string(&view).unwrap();
        assert!(!json.contains("super-secret-token"), "视图不得泄露 token：{json}");
        assert!(!json.contains("\"token\""), "视图不得包含 token 字段：{json}");

        // 留空 token 保持原值
        let view = mgr
            .update(RemoteAccessUpdate {
                token: Some("   ".into()),
                ..Default::default()
            })
            .unwrap();
        assert!(view.token_set);
        // clear_token 清除
        let view = mgr
            .update(RemoteAccessUpdate {
                clear_token: Some(true),
                ..Default::default()
            })
            .unwrap();
        assert!(!view.token_set);
        assert!(!view.configured);
        assert!(mgr.shared.lock().unwrap().config.as_ref().unwrap().token.is_empty());
    }

    #[tokio::test]
    async fn enabled_without_local_port_reports_error_not_panic() {
        let mgr = RelayManager::new(None, CancellationToken::new(), None, "test-version");
        let view = mgr
            .update(RemoteAccessUpdate {
                enabled: Some(true),
                relay_url: Some("https://relay.example.com".into()),
                hub_id: Some("home".into()),
                token: Some("t0ken".into()),
                clear_token: None,
            })
            .unwrap();
        assert!(view.enabled && view.configured);
        assert!(!view.connected);
        assert!(view.last_error.as_deref().unwrap_or("").contains("本机 API 端口"));
        assert_eq!(view.remote_base_url.as_deref(), Some("https://relay.example.com/home"));
        mgr.stop();
        let view = mgr.view();
        assert!(!view.connected);
    }

    #[tokio::test]
    async fn forward_maps_local_response_and_unreachable() {
        use axum::{routing::get, Router};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let app = Router::new().route(
            "/api/v1/echo",
            get(|| async { ([("x-local", "yes")], "hello-relay") }),
        );
        tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        let mgr = RelayManager::new(Some(port), CancellationToken::new(), None, "test-version");
        let pending = PendingRequest {
            req_id: "r1".into(),
            method: "GET".into(),
            path: "/api/v1/echo?x=1".into(),
            headers: vec![("host".into(), "relay.example.com".into()), ("x-custom".into(), "v".into())],
            body_base64: String::new(),
        };
        let resp = mgr.forward(port, &pending).await;
        assert_eq!(resp.status, 200);
        assert!(resp.headers.iter().any(|(k, v)| k == "x-local" && v == "yes"));
        assert!(!resp.headers.iter().any(|(k, _)| k == "host"));
        let body = base64::engine::general_purpose::STANDARD
            .decode(resp.body_base64.as_bytes())
            .unwrap();
        assert_eq!(String::from_utf8(body).unwrap(), "hello-relay");

        // 不可达端口 → 502 JSON
        let dead_port = {
            let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            l.local_addr().unwrap().port()
        };
        let resp = mgr.forward(dead_port, &pending).await;
        assert_eq!(resp.status, 502);
        let body = base64::engine::general_purpose::STANDARD
            .decode(resp.body_base64.as_bytes())
            .unwrap();
        let v: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(v["error"], "hub_unreachable");
    }

    #[test]
    fn backoff_and_error_text() {
        assert_eq!(next_backoff(500, 0), 1000);
        assert_eq!(next_backoff(5000, 0), 8000);
        assert_eq!(next_backoff(8000, 0), 8000);
        assert_eq!(next_backoff(500, 401), 10_000);
        assert_eq!(next_backoff(20_000, 401), 30_000);
        assert!(relay_http_error(401, "").contains("token"));
        assert!(relay_http_error(404, "").contains("hub_id"));
        assert!(relay_http_error(500, "").contains("500"));
    }

    async fn wait_until(timeout_ms: u64, mut cond: impl FnMut() -> bool) -> bool {
        let deadline = tokio::time::Instant::now() + Duration::from_millis(timeout_ms);
        loop {
            if cond() {
                return true;
            }
            if tokio::time::Instant::now() >= deadline {
                return false;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    }

    /// 端到端：真实 dwell-relay 路由 + RelayManager 出站长轮询 + 本机回环 API。
    #[tokio::test]
    async fn end_to_end_through_real_relay() {
        use axum::extract::Json as AxJson;
        use axum::http::StatusCode;
        use axum::response::IntoResponse;
        use axum::routing::{get, post};
        use axum::Router;

        async fn echo() -> impl IntoResponse {
            (StatusCode::OK, [("x-local", "yes"), ("content-type", "text/plain")], "hello-via-relay")
        }
        async fn command(AxJson(v): AxJson<serde_json::Value>) -> impl IntoResponse {
            let len = v.to_string().len();
            (StatusCode::CREATED, AxJson(serde_json::json!({ "echo": v, "len": len })))
        }

        // 1) 公网 relay（随机端口）
        let relay_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let relay_addr = relay_listener.local_addr().unwrap();
        let relay_app = dwell_relay::router(
            dwell_relay::RelayConfig::new("e2e-token").with_hub_id(Some("home-e2e".into())),
        );
        tokio::spawn(async move {
            let _ = axum::serve(relay_listener, relay_app).await;
        });

        // 2) 本机 dwell-api（用两个路由模拟真实 API）
        let local_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let local_port = local_listener.local_addr().unwrap().port();
        let local_app = Router::new()
            .route("/api/v1/echo", get(echo))
            .route("/api/v1/command", post(command));
        tokio::spawn(async move {
            let _ = axum::serve(local_listener, local_app).await;
        });

        // 3) 中枢侧 relay 客户端
        let shutdown = CancellationToken::new();
        let mgr = RelayManager::new(Some(local_port), shutdown.clone(), None, "e2e-version");
        mgr.set_initial(RemoteAccessConfig {
            enabled: true,
            relay_url: format!("http://{relay_addr}/"),
            hub_id: "home-e2e".into(),
            token: "e2e-token".into(),
        });
        mgr.start();
        assert!(
            wait_until(5000, || mgr.view().connected).await,
            "relay 客户端应连上：{:?}",
            mgr.view()
        );
        let view = mgr.view();
        assert!(view.enabled && view.configured && view.token_set);
        assert_eq!(view.remote_base_url.as_deref(), Some(format!("http://{relay_addr}/home-e2e").as_str()));
        assert!(view.last_heartbeat.is_some());
        assert!(view.last_error.is_none());
        assert!(!view.websocket_forwarding);

        // 4) 外部访问：GET（查询串保留）+ POST（方法/头/体/状态码/响应头）
        let client = reqwest::Client::new();
        let r = client
            .get(format!("http://{relay_addr}/home-e2e/api/v1/echo?x=1&y=2"))
            .send()
            .await
            .unwrap();
        assert_eq!(r.status(), 200);
        assert_eq!(r.headers().get("x-local").unwrap(), "yes");
        assert_eq!(r.headers().get("access-control-allow-origin").unwrap(), "*");
        assert_eq!(r.text().await.unwrap(), "hello-via-relay");

        let payload = serde_json::json!({"capability": "power", "value": true});
        let r = client
            .post(format!("http://{relay_addr}/home-e2e/api/v1/command"))
            .header("content-type", "application/json")
            .json(&payload)
            .send()
            .await
            .unwrap();
        assert_eq!(r.status(), 201);
        let v: serde_json::Value = r.json().await.unwrap();
        assert_eq!(v["echo"]["capability"], "power");
        assert_eq!(v["len"], payload.to_string().len());

        // 5) relay 侧状态查询：在线、版本、转发计数
        let st: serde_json::Value = client
            .get(format!("http://{relay_addr}/relay/home-e2e/status?token=e2e-token"))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(st["online"], true);
        assert_eq!(st["version"], "e2e-version");
        assert!(st["requests_total"].as_u64().unwrap() >= 2);
        assert!(wait_until(2000, || mgr.view().requests_forwarded >= 2).await);

        // 6) 热更新为错误 token → 断开并给出可读错误；改回 → 自动恢复
        let view = mgr
            .update(RemoteAccessUpdate {
                token: Some("wrong-token".into()),
                ..Default::default()
            })
            .unwrap();
        assert!(view.token_set);
        assert!(
            wait_until(5000, || {
                let v = mgr.view();
                !v.connected && v.last_error.as_deref().unwrap_or("").contains("token")
            })
            .await,
            "错误 token 应报鉴权失败：{:?}",
            mgr.view()
        );
        mgr.update(RemoteAccessUpdate {
            token: Some("e2e-token".into()),
            ..Default::default()
        })
        .unwrap();
        assert!(wait_until(5000, || mgr.view().connected).await, "恢复 token 后应重新连接：{:?}", mgr.view());
        let r = client.get(format!("http://{relay_addr}/home-e2e/api/v1/echo")).send().await.unwrap();
        assert_eq!(r.status(), 200);

        // 7) 热停止：禁用后不再连接，远程地址清空，配置仍保留（token 仍在但不可见）
        let view = mgr
            .update(RemoteAccessUpdate {
                enabled: Some(false),
                ..Default::default()
            })
            .unwrap();
        assert!(!view.enabled);
        assert!(!view.connected);
        assert!(view.configured && view.token_set);
        assert_eq!(view.remote_base_url, None);
        assert!(!serde_json::to_string(&view).unwrap().contains("e2e-token"));
        mgr.stop();
        shutdown.cancel();
    }
}
