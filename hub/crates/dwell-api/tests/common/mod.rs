//! 集成测试共用：内存 FakeBackend、请求辅助、真实端口测试服务器与 WebSocket 客户端辅助。
#![allow(dead_code)]

use std::net::{SocketAddr, TcpListener as StdTcpListener};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use axum::body::Body;
use axum::http::{HeaderMap, Request, StatusCode};
use axum::Router;
use futures_util::{SinkExt, StreamExt};
use http_body_util::BodyExt;
use dwell_api::{
    router_with_metrics, ApiConfig, ApiError, ApiMetrics, HubBackend, MemberPolicy, RemoteAccessUpdate,
    RemoteAccessView,
};
use dwell_core::model::{Ack, AckCode, Device, DeviceCommand, DeviceType, Eco};
use dwell_core::registry::{HomeInfo, HomeSnapshot, RegistryEvent};
use dwell_core::AdapterHealth;
use serde_json::{json, Value};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::broadcast;
use tokio::task::JoinHandle;
use tokio::time::{sleep, timeout};
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::{MaybeTlsStream, WebSocketStream};
use tokio_util::sync::CancellationToken;
use tower::ServiceExt;

type Responder = Box<dyn Fn(&DeviceCommand) -> Ack + Send + Sync>;

/// 内存后端：真实 `DeviceRegistry` + 记录收到的指令 + 可编程回执。
pub struct FakeBackend {
    pub registry: Arc<dwell_core::registry::DeviceRegistry>,
    commands: Mutex<Vec<DeviceCommand>>,
    responder: Mutex<Responder>,
    adapter_list: Mutex<Vec<AdapterHealth>>,
    ping_ok: AtomicBool,
    member_policy: Mutex<MemberPolicy>,
    remote: Mutex<RemoteAccessView>,
}

impl FakeBackend {
    pub fn new() -> Arc<Self> {
        Self::with_capacity(512)
    }

    pub fn with_capacity(capacity: usize) -> Arc<Self> {
        Arc::new(Self {
            registry: dwell_core::registry::DeviceRegistry::with_capacity(
                HomeInfo::default(),
                capacity,
            ),
            commands: Mutex::new(Vec::new()),
            responder: Mutex::new(Box::new(|cmd| Ack::ok(cmd, 1_700_000_000_000))),
            adapter_list: Mutex::new(Vec::new()),
            ping_ok: AtomicBool::new(true),
            member_policy: Mutex::new(MemberPolicy::Readonly),
            remote: Mutex::new(RemoteAccessView::default()),
        })
    }

    pub fn add_device(&self, device: Device) {
        self.registry.upsert_device(device);
    }

    /// 让后端对所有指令返回 `ok=false` 且 `code` 为给定值。
    pub fn set_ack_code(&self, code: AckCode) {
        self.set_responder(move |cmd| {
            Ack::err(cmd, code, format!("preset {code:?}"), 1_700_000_000_123)
        });
    }

    pub fn set_responder<F>(&self, f: F)
    where
        F: Fn(&DeviceCommand) -> Ack + Send + Sync + 'static,
    {
        *self.responder.lock().expect("responder lock") = Box::new(f);
    }

    pub fn set_adapters(&self, adapters: Vec<AdapterHealth>) {
        *self.adapter_list.lock().expect("adapter lock") = adapters;
    }

    pub fn set_ping(&self, ok: bool) {
        self.ping_ok.store(ok, Ordering::SeqCst);
    }

    pub fn commands(&self) -> Vec<DeviceCommand> {
        self.commands.lock().expect("commands lock").clone()
    }
}

#[async_trait]
impl HubBackend for FakeBackend {
    fn snapshot(&self) -> HomeSnapshot {
        self.registry.snapshot()
    }

    fn subscribe(&self) -> broadcast::Receiver<RegistryEvent> {
        self.registry.subscribe()
    }

    fn adapters(&self) -> Vec<AdapterHealth> {
        self.adapter_list.lock().expect("adapter lock").clone()
    }

    async fn command(&self, cmd: DeviceCommand) -> Ack {
        self.commands
            .lock()
            .expect("commands lock")
            .push(cmd.clone());
        let responder = self.responder.lock().expect("responder lock");
        responder(&cmd)
    }

    fn ping(&self) -> bool {
        self.ping_ok.load(Ordering::SeqCst)
    }

    async fn remote_access(&self) -> Result<dwell_api::RemoteAccessView, dwell_core::app::AppError> {
        Ok(self.remote.lock().expect("remote lock").clone())
    }

    async fn set_remote_access(
        &self,
        req: RemoteAccessUpdate,
    ) -> Result<dwell_api::RemoteAccessView, dwell_core::app::AppError> {
        let mut v = self.remote.lock().expect("remote lock");
        if let Some(enabled) = req.enabled {
            v.enabled = enabled;
        }
        if let Some(url) = req.relay_url {
            v.relay_url = (!url.is_empty()).then_some(url);
        }
        if let Some(hub) = req.hub_id {
            v.hub_id = (!hub.is_empty()).then_some(hub);
        }
        if req.clear_token == Some(true) {
            v.token_set = false;
        }
        if req.token.as_deref().map(|t| !t.trim().is_empty()).unwrap_or(false) {
            v.token_set = true;
        }
        v.configured = v.relay_url.is_some() && v.hub_id.is_some() && v.token_set;
        v.remote_base_url = if v.enabled && v.configured {
            Some(format!("{}/{}", v.relay_url.clone().unwrap_or_default(), v.hub_id.clone().unwrap_or_default()))
        } else {
            None
        };
        Ok(v.clone())
    }

    fn member_policy(&self) -> MemberPolicy {
        *self.member_policy.lock().expect("policy lock")
    }

    fn set_member_policy(&self, policy: MemberPolicy) -> Result<(), dwell_core::app::AppError> {
        *self.member_policy.lock().expect("policy lock") = policy;
        Ok(())
    }
}

/// 只实现必需方法的后端：验证 `adapters()` 默认空实现与 `ping()` 默认 `true`。
pub struct BareBackend {
    pub registry: Arc<dwell_core::registry::DeviceRegistry>,
}

impl BareBackend {
    pub fn new() -> Arc<Self> {
        Arc::new(Self {
            registry: dwell_core::registry::DeviceRegistry::new(HomeInfo::default()),
        })
    }
}

#[async_trait]
impl HubBackend for BareBackend {
    fn snapshot(&self) -> HomeSnapshot {
        self.registry.snapshot()
    }

    fn subscribe(&self) -> broadcast::Receiver<RegistryEvent> {
        self.registry.subscribe()
    }

    async fn command(&self, cmd: DeviceCommand) -> Ack {
        Ack::ok(&cmd, 1)
    }
}

pub fn lamp() -> Device {
    Device::new(
        "mijia:lamp",
        "书房台灯",
        DeviceType::Light,
        Eco::Mijia,
        "mips",
    )
    .with_capabilities(["power", "brightness"])
    .with_properties([("on", json!(false)), ("bri", json!(50))])
}

pub fn ac() -> Device {
    Device::new(
        "gree:ac-01",
        "客厅空调",
        DeviceType::Ac,
        Eco::Gree,
        "gree-udp",
    )
    .with_capabilities(["power", "target_temp", "mode"])
    .with_properties([("on", json!(true)), ("target", json!(26))])
}

pub fn plug() -> Device {
    Device::new(
        "mijia:plug-9",
        "咖啡机插座",
        DeviceType::Plug,
        Eco::Mijia,
        "mips",
    )
    .with_capabilities(["power"])
    .with_properties([("on", json!(false))])
}

pub fn test_cfg() -> ApiConfig {
    ApiConfig {
        bind: SocketAddr::from(([127, 0, 0, 1], 0)),
        static_dir: None,
        cors_permissive: true,
        gateway: None,
    }
}

pub fn app_with(backend: Arc<dyn HubBackend>, cfg: ApiConfig) -> Router {
    dwell_api::router(backend, cfg)
}

pub fn get(path: &str) -> Request<Body> {
    Request::builder()
        .method("GET")
        .uri(path)
        .body(Body::empty())
        .expect("build GET request")
}

pub fn post_json(path: &str, body: &str) -> Request<Body> {
    Request::builder()
        .method("POST")
        .uri(path)
        .header("content-type", "application/json")
        .body(Body::from(body.to_string()))
        .expect("build POST request")
}

pub async fn call(app: &Router, req: Request<Body>) -> (StatusCode, HeaderMap, Vec<u8>) {
    let res = app
        .clone()
        .oneshot(req)
        .await
        .expect("router is infallible");
    let status = res.status();
    let headers = res.headers().clone();
    let bytes = res
        .into_body()
        .collect()
        .await
        .expect("collect body")
        .to_bytes();
    (status, headers, bytes.to_vec())
}

pub async fn call_json(app: &Router, req: Request<Body>) -> (StatusCode, Value) {
    let (status, _, body) = call(app, req).await;
    let value = serde_json::from_slice(&body).unwrap_or_else(|err| {
        panic!(
            "expected JSON body, got ({err}): {}",
            String::from_utf8_lossy(&body)
        )
    });
    (status, value)
}

pub fn free_port() -> SocketAddr {
    let listener = StdTcpListener::bind("127.0.0.1:0").expect("bind ephemeral port");
    let addr = listener.local_addr().expect("local addr");
    drop(listener);
    addr
}

async fn wait_ready(addr: SocketAddr) {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
    loop {
        if TcpStream::connect(addr).await.is_ok() {
            return;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "server did not start listening on {addr}"
        );
        sleep(Duration::from_millis(10)).await;
    }
}

/// 真实监听 127.0.0.1 端口的测试服务器（与 `serve` 相同的路由 + 优雅退出方式，额外暴露 metrics）。
pub struct TestServer {
    pub addr: SocketAddr,
    pub shutdown: CancellationToken,
    pub metrics: ApiMetrics,
    handle: Option<JoinHandle<Result<(), ApiError>>>,
}

impl TestServer {
    pub async fn start(backend: Arc<dyn HubBackend>) -> Self {
        Self::start_with(backend, |_| {}).await
    }

    pub async fn start_with(
        backend: Arc<dyn HubBackend>,
        tweak: impl FnOnce(&mut ApiConfig),
    ) -> Self {
        let mut cfg = test_cfg();
        tweak(&mut cfg);
        let addr = free_port();
        cfg.bind = addr;
        let shutdown = CancellationToken::new();
        let (app, metrics) = router_with_metrics(backend, cfg);
        let listener = TcpListener::bind(addr).await.expect("bind test listener");
        let signal = shutdown.clone();
        let handle = tokio::spawn(async move {
            axum::serve(listener, app)
                .with_graceful_shutdown(async move { signal.cancelled().await })
                .await
                .map_err(ApiError::from)
        });
        wait_ready(addr).await;
        Self {
            addr,
            shutdown,
            metrics,
            handle: Some(handle),
        }
    }

    pub fn ws_url(&self) -> String {
        format!("ws://{}/api/v1/ws", self.addr)
    }

    /// 触发优雅退出并等待服务器任务结束。
    pub async fn stop(mut self) -> Result<(), ApiError> {
        self.shutdown.cancel();
        let handle = self.handle.take().expect("server handle");
        handle.await.expect("server task panicked")
    }
}

impl Drop for TestServer {
    fn drop(&mut self) {
        self.shutdown.cancel();
        if let Some(handle) = self.handle.take() {
            handle.abort();
        }
    }
}

pub type WsClient = WebSocketStream<MaybeTlsStream<TcpStream>>;

pub async fn ws_connect(addr: SocketAddr) -> WsClient {
    let url = format!("ws://{addr}/api/v1/ws");
    let (ws, response) = tokio_tungstenite::connect_async(url)
        .await
        .expect("ws connect");
    assert_eq!(response.status(), 101);
    ws
}

/// 读取下一帧文本（跳过协议层 Ping/Pong）。
pub async fn next_text(ws: &mut WsClient) -> String {
    loop {
        let frame = timeout(Duration::from_secs(2), ws.next())
            .await
            .expect("timed out waiting for ws frame")
            .expect("ws stream ended unexpectedly")
            .expect("ws read error");
        match frame {
            Message::Text(text) => return text.as_str().to_string(),
            Message::Ping(_) | Message::Pong(_) => continue,
            other => panic!("unexpected ws frame: {other:?}"),
        }
    }
}

pub async fn next_json(ws: &mut WsClient) -> Value {
    let text = next_text(ws).await;
    serde_json::from_str(&text).unwrap_or_else(|err| panic!("ws frame is not JSON ({err}): {text}"))
}

pub async fn send_text(ws: &mut WsClient, text: &str) {
    ws.send(Message::Text(text.to_string().into()))
        .await
        .expect("send ws text");
}

/// 在 `limit` 内轮询直到条件成立。
pub async fn wait_until(limit: Duration, mut cond: impl FnMut() -> bool) -> bool {
    let deadline = tokio::time::Instant::now() + limit;
    loop {
        if cond() {
            return true;
        }
        if tokio::time::Instant::now() >= deadline {
            return false;
        }
        sleep(Duration::from_millis(5)).await;
    }
}

