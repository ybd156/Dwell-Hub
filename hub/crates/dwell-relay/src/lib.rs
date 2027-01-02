//! dwell-relay —— 可自托管的公网反向中继服务。
//!
//! 家庭中枢（内网 `dwelld`）主动出站连接本服务并长轮询待处理请求；
//! 外部浏览器/客户端访问 `http://<relay>/{hub_id}/...`，relay 将请求入队，
//! 由中枢执行后回传响应。relay 只做转发，不持久化任何业务数据。
//!
//! 协议（中枢侧，需 token 鉴权，可用 `?token=` 或 `X-Relay-Token` 头）：
//! - `GET  /relay/{hub_id}/poll?token=...` 长轮询取一条待处理请求（200 JSON / 204 无请求）
//! - `POST /relay/{hub_id}/respond/{req_id}?token=...` 回传响应
//! - `POST /relay/{hub_id}/heartbeat?token=...` 上报在线/版本/延迟
//! - `GET  /relay/{hub_id}/status?token=...` 查询在线状态
//!
//! 外部访问侧：
//! - 任意方法 `/{hub_id}/...` 转发到中枢；WebSocket Upgrade 暂不支持（返回 426）。

use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use axum::body::Bytes;
use axum::extract::{DefaultBodyLimit, Path, Query, Request, State};
use axum::http::{header, HeaderMap, HeaderName, HeaderValue, Method, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use base64::Engine as _;
use serde::{Deserialize, Serialize};
use tokio::sync::{oneshot, Notify};
use uuid::Uuid;

/// 单个请求体上限（2 MiB）。
pub const MAX_BODY_BYTES: usize = 2 * 1024 * 1024;
/// 外部请求等待中枢回传的默认超时。
pub const DEFAULT_REQUEST_TIMEOUT: Duration = Duration::from_secs(30);
/// 中枢长轮询挂起的默认时长。
pub const DEFAULT_POLL_TIMEOUT: Duration = Duration::from_secs(25);
/// 超过该时间未收到心跳/轮询即视为中枢离线。
pub const ONLINE_TTL: Duration = Duration::from_secs(45);

const HOP_BY_HOP: &[&str] = &[
    "connection",
    "keep-alive",
    "proxy-authenticate",
    "proxy-authorization",
    "proxy-connection",
    "te",
    "trailer",
    "transfer-encoding",
    "upgrade",
    "host",
    "content-length",
];

/// relay 配置。
#[derive(Debug, Clone)]
pub struct RelayConfig {
    /// 中枢鉴权 token（常量时间比较）。
    pub token: String,
    /// 可选的固定 hub_id；设置后只接受该 hub_id。
    pub hub_id: Option<String>,
    pub request_timeout: Duration,
    pub poll_timeout: Duration,
}

impl RelayConfig {
    pub fn new(token: impl Into<String>) -> Self {
        Self {
            token: token.into(),
            hub_id: None,
            request_timeout: DEFAULT_REQUEST_TIMEOUT,
            poll_timeout: DEFAULT_POLL_TIMEOUT,
        }
    }
    pub fn with_hub_id(mut self, hub_id: Option<String>) -> Self {
        self.hub_id = hub_id;
        self
    }
    pub fn with_request_timeout(mut self, d: Duration) -> Self {
        self.request_timeout = d;
        self
    }
    pub fn with_poll_timeout(mut self, d: Duration) -> Self {
        self.poll_timeout = d;
        self
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PendingRequest {
    pub req_id: String,
    pub method: String,
    /// 去掉 `/{hub_id}` 前缀后的路径与查询串，例如 `/api/v1/snapshot?x=1`。
    pub path: String,
    pub headers: Vec<(String, String)>,
    pub body_base64: String,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct RelayResponse {
    pub status: u16,
    #[serde(default)]
    pub headers: Vec<(String, String)>,
    #[serde(default)]
    pub body_base64: String,
}

#[derive(Debug, Deserialize)]
struct HeartbeatBody {
    #[serde(default)]
    version: Option<String>,
    #[serde(default)]
    latency_ms: Option<u64>,
}

#[derive(Debug, Serialize)]
struct StatusResponse {
    hub_id: String,
    online: bool,
    last_heartbeat_ms: Option<u64>,
    last_seen_ms_ago: Option<u64>,
    version: Option<String>,
    latency_ms: Option<u64>,
    pending_requests: usize,
    requests_total: u64,
    remote_base_url: String,
    request_timeout_s: u64,
    poll_timeout_s: u64,
    websocket_forwarding: bool,
}

struct HubState {
    pending: VecDeque<PendingRequest>,
    waiters: HashMap<String, oneshot::Sender<RelayResponse>>,
    notify: Arc<Notify>,
    last_seen: Option<Instant>,
    last_heartbeat_ms: Option<u64>,
    version: Option<String>,
    latency_ms: Option<u64>,
    requests_total: u64,
}

impl HubState {
    fn new() -> Self {
        Self {
            pending: VecDeque::new(),
            waiters: HashMap::new(),
            notify: Arc::new(Notify::new()),
            last_seen: None,
            last_heartbeat_ms: None,
            version: None,
            latency_ms: None,
            requests_total: 0,
        }
    }
    fn online(&self) -> bool {
        self.last_seen
            .map(|t| t.elapsed() <= ONLINE_TTL)
            .unwrap_or(false)
    }
}

struct Inner {
    config: RelayConfig,
    hubs: Mutex<HashMap<String, HubState>>,
}

impl Inner {
    fn with_hub<R>(&self, hub_id: &str, f: impl FnOnce(&mut HubState) -> R) -> R {
        let mut hubs = self.hubs.lock().unwrap();
        let hub = hubs.entry(hub_id.to_string()).or_insert_with(HubState::new);
        f(hub)
    }
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// 常量时间字节比较，避免 token 校验的时序侧信道。
fn ct_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (x, y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

fn valid_hub_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 64
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

fn json_response(status: StatusCode, body: impl Serialize) -> Response {
    let mut resp = (status, Json(body)).into_response();
    let headers = resp.headers_mut();
    headers.insert(
        header::ACCESS_CONTROL_ALLOW_ORIGIN,
        HeaderValue::from_static("*"),
    );
    resp
}

fn error_response(status: StatusCode, code: &'static str, message: impl Into<String>) -> Response {
    json_response(
        status,
        serde_json::json!({ "error": code, "message": message.into() }),
    )
}

fn header_token(headers: &HeaderMap) -> Option<String> {
    headers
        .get("x-relay-token")
        .and_then(|v| v.to_str().ok())
        .map(|s| s.to_string())
        .or_else(|| {
            headers
                .get(header::AUTHORIZATION)
                .and_then(|v| v.to_str().ok())
                .and_then(|s| s.strip_prefix("Bearer ").or_else(|| s.strip_prefix("bearer ")))
                .map(|s| s.to_string())
        })
}

fn check_auth(inner: &Inner, query_token: Option<&str>, headers: &HeaderMap) -> Result<(), Response> {
    let provided = header_token(headers).or_else(|| query_token.map(|s| s.to_string()));
    match provided {
        Some(t) if ct_eq(t.as_bytes(), inner.config.token.as_bytes()) => Ok(()),
        Some(_) => Err(error_response(
            StatusCode::UNAUTHORIZED,
            "unauthorized",
            "relay token 无效",
        )),
        None => Err(error_response(
            StatusCode::UNAUTHORIZED,
            "unauthorized",
            "缺少 relay token",
        )),
    }
}

fn check_hub_allowed(inner: &Inner, hub_id: &str) -> Result<(), Response> {
    if !valid_hub_id(hub_id) {
        return Err(error_response(
            StatusCode::BAD_REQUEST,
            "invalid_hub_id",
            "hub_id 只能包含字母、数字、-、_，长度 1-64",
        ));
    }
    if let Some(fixed) = &inner.config.hub_id {
        if fixed != hub_id {
            return Err(error_response(
                StatusCode::NOT_FOUND,
                "unknown_hub",
                "该 hub_id 未在 relay 上配置",
            ));
        }
    }
    Ok(())
}

/// 构建 relay 的 Axum 路由。
pub fn router(config: RelayConfig) -> Router {
    let inner = Arc::new(Inner {
        config,
        hubs: Mutex::new(HashMap::new()),
    });
    Router::new()
        .route("/healthz", get(healthz))
        .route("/relay/{hub_id}/poll", get(poll))
        .route("/relay/{hub_id}/respond/{req_id}", post(respond))
        .route("/relay/{hub_id}/heartbeat", post(heartbeat))
        .route("/relay/{hub_id}/status", get(status))
        .fallback(proxy)
        .layer(DefaultBodyLimit::max(MAX_BODY_BYTES * 2))
        .with_state(inner)
}

/// 绑定监听地址并运行 relay，直到进程退出。
pub async fn serve(config: RelayConfig, bind: std::net::SocketAddr) -> anyhow::Result<()> {
    let app = router(config);
    let listener = tokio::net::TcpListener::bind(bind).await?;
    let local = listener.local_addr()?;
    tracing::info!(%local, "dwell-relay listening");
    axum::serve(listener, app).await?;
    Ok(())
}

async fn healthz() -> Response {
    json_response(
        StatusCode::OK,
        serde_json::json!({ "status": "ok", "service": "dwell-relay" }),
    )
}

/// `GET /relay/{hub_id}/poll`：中枢长轮询取待处理请求。
async fn poll(
    State(inner): State<Arc<Inner>>,
    Path(hub_id): Path<String>,
    Query(q): Query<HashMap<String, String>>,
    headers: HeaderMap,
) -> Response {
    if let Err(r) = check_auth(&inner, q.get("token").map(String::as_str), &headers) {
        return r;
    }
    if let Err(r) = check_hub_allowed(&inner, &hub_id) {
        return r;
    }
    let notify = inner.with_hub(&hub_id, |hub| {
        hub.last_seen = Some(Instant::now());
        if let Some(v) = q.get("version") {
            if !v.trim().is_empty() {
                hub.version = Some(v.clone());
            }
        }
        if let Some(l) = q.get("latency_ms").and_then(|s| s.parse::<u64>().ok()) {
            hub.latency_ms = Some(l);
        }
        if let Some(v) = q.get("version") {
            if !v.trim().is_empty() {
                hub.last_heartbeat_ms = Some(now_ms());
            }
        }
        hub.notify.clone()
    });

    let deadline = tokio::time::Instant::now() + inner.config.poll_timeout;
    loop {
        let taken = inner.with_hub(&hub_id, |hub| {
            hub.last_seen = Some(Instant::now());
            hub.pending.pop_front()
        });
        if let Some(req) = taken {
            return json_response(StatusCode::OK, req);
        }
        let notified = notify.notified();
        if tokio::time::timeout_at(deadline, notified).await.is_err() {
            return StatusCode::NO_CONTENT.into_response();
        }
    }
}

/// `POST /relay/{hub_id}/respond/{req_id}`：中枢回传响应。
async fn respond(
    State(inner): State<Arc<Inner>>,
    Path((hub_id, req_id)): Path<(String, String)>,
    Query(q): Query<HashMap<String, String>>,
    headers: HeaderMap,
    Json(body): Json<RelayResponse>,
) -> Response {
    if let Err(r) = check_auth(&inner, q.get("token").map(String::as_str), &headers) {
        return r;
    }
    if let Err(r) = check_hub_allowed(&inner, &hub_id) {
        return r;
    }
    let waiter = inner.with_hub(&hub_id, |hub| {
        hub.last_seen = Some(Instant::now());
        hub.waiters.remove(&req_id)
    });
    match waiter {
        Some(tx) => {
            let _ = tx.send(body);
            json_response(StatusCode::OK, serde_json::json!({ "ok": true }))
        }
        None => error_response(
            StatusCode::NOT_FOUND,
            "unknown_request",
            "请求不存在或已超时",
        ),
    }
}

/// `POST /relay/{hub_id}/heartbeat`：中枢上报在线/版本/延迟。
async fn heartbeat(
    State(inner): State<Arc<Inner>>,
    Path(hub_id): Path<String>,
    Query(q): Query<HashMap<String, String>>,
    headers: HeaderMap,
    Json(body): Json<HeartbeatBody>,
) -> Response {
    if let Err(r) = check_auth(&inner, q.get("token").map(String::as_str), &headers) {
        return r;
    }
    if let Err(r) = check_hub_allowed(&inner, &hub_id) {
        return r;
    }
    let remote_base_url = remote_base_url(&headers, &hub_id);
    inner.with_hub(&hub_id, |hub| {
        hub.last_seen = Some(Instant::now());
        hub.last_heartbeat_ms = Some(now_ms());
        if let Some(v) = body.version {
            if !v.trim().is_empty() {
                hub.version = Some(v);
            }
        }
        if let Some(l) = body.latency_ms {
            hub.latency_ms = Some(l);
        }
    });
    json_response(
        StatusCode::OK,
        serde_json::json!({ "ok": true, "hub_id": hub_id, "time_ms": now_ms(), "remote_base_url": remote_base_url }),
    )
}

/// `GET /relay/{hub_id}/status`：查询中枢在线状态。
async fn status(
    State(inner): State<Arc<Inner>>,
    Path(hub_id): Path<String>,
    Query(q): Query<HashMap<String, String>>,
    headers: HeaderMap,
) -> Response {
    if let Err(r) = check_auth(&inner, q.get("token").map(String::as_str), &headers) {
        return r;
    }
    if let Err(r) = check_hub_allowed(&inner, &hub_id) {
        return r;
    }
    let remote_base_url = remote_base_url(&headers, &hub_id);
    let view = inner.with_hub(&hub_id, |hub| StatusResponse {
        hub_id: hub_id.clone(),
        online: hub.online(),
        last_heartbeat_ms: hub.last_heartbeat_ms,
        last_seen_ms_ago: hub.last_seen.map(|t| t.elapsed().as_millis() as u64),
        version: hub.version.clone(),
        latency_ms: hub.latency_ms,
        pending_requests: hub.pending.len(),
        requests_total: hub.requests_total,
        remote_base_url: remote_base_url.clone(),
        request_timeout_s: inner.config.request_timeout.as_secs(),
        poll_timeout_s: inner.config.poll_timeout.as_secs(),
        websocket_forwarding: false,
    });
    json_response(StatusCode::OK, view)
}

fn remote_base_url(headers: &HeaderMap, hub_id: &str) -> String {
    let proto = headers
        .get("x-forwarded-proto")
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.split(',').next())
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
        .unwrap_or("http");
    let host = headers
        .get("x-forwarded-host")
        .and_then(|v| v.to_str().ok())
        .or_else(|| headers.get(header::HOST).and_then(|v| v.to_str().ok()))
        .and_then(|s| s.split(',').next())
        .map(|s| s.trim())
        .unwrap_or("relay");
    format!("{proto}://{host}/{hub_id}")
}

/// 外部访问入口：`/{hub_id}/...` 入队并等待中枢回传。
async fn proxy(State(inner): State<Arc<Inner>>, req: Request) -> Response {
    let method = req.method().clone();
    let uri = req.uri().clone();
    let raw_path = uri.path().to_string();

    // CORS 预检
    if method == Method::OPTIONS && req.headers().contains_key("access-control-request-method") {
        let mut resp = StatusCode::NO_CONTENT.into_response();
        let h = resp.headers_mut();
        h.insert(header::ACCESS_CONTROL_ALLOW_ORIGIN, HeaderValue::from_static("*"));
        h.insert(
            header::ACCESS_CONTROL_ALLOW_METHODS,
            HeaderValue::from_static("GET, POST, PUT, DELETE, PATCH, OPTIONS, HEAD"),
        );
        h.insert(
            header::ACCESS_CONTROL_ALLOW_HEADERS,
            HeaderValue::from_static("Content-Type, Authorization, X-Requested-With"),
        );
        h.insert(header::ACCESS_CONTROL_MAX_AGE, HeaderValue::from_static("600"));
        return resp;
    }

    let trimmed = raw_path.trim_start_matches('/');
    let (hub_id, rest) = match trimmed.split_once('/') {
        Some((h, r)) => (h.to_string(), format!("/{r}")),
        None => (trimmed.to_string(), "/".to_string()),
    };
    if let Err(r) = check_hub_allowed(&inner, &hub_id) {
        return r;
    }
    let full_path = match uri.query() {
        Some(q) => format!("{rest}?{q}"),
        None => rest,
    };

    // WebSocket 转发暂未实现：快速返回 426，让客户端降级到 REST 轮询。
    if req
        .headers()
        .get(header::UPGRADE)
        .and_then(|v| v.to_str().ok())
        .map(|v| v.eq_ignore_ascii_case("websocket"))
        .unwrap_or(false)
    {
        return error_response(
            StatusCode::UPGRADE_REQUIRED,
            "websocket_unsupported",
            "relay 暂不支持 WebSocket 转发，请使用 REST 轮询（/api/v1/*）",
        );
    }

    let (parts, body) = req.into_parts();
    let body_bytes = match axum::body::to_bytes(body, MAX_BODY_BYTES).await {
        Ok(b) => b,
        Err(_) => {
            return error_response(
                StatusCode::PAYLOAD_TOO_LARGE,
                "payload_too_large",
                format!("请求体超过上限 {MAX_BODY_BYTES} 字节"),
            )
        }
    };

    let mut headers: Vec<(String, String)> = Vec::new();
    for (name, value) in parts.headers.iter() {
        let lower = name.as_str().to_ascii_lowercase();
        if HOP_BY_HOP.contains(&lower.as_str()) {
            continue;
        }
        if let Ok(v) = value.to_str() {
            headers.push((lower, v.to_string()));
        }
    }

    let req_id = Uuid::new_v4().to_string();
    let (tx, rx) = oneshot::channel::<RelayResponse>();
    let notify = {
        let mut hubs = inner.hubs.lock().unwrap();
        let hub = hubs.entry(hub_id.clone()).or_insert_with(HubState::new);
        if !hub.online() {
            return error_response(
                StatusCode::BAD_GATEWAY,
                "hub_offline",
                "家庭中枢当前离线（relay 未收到中枢心跳），请确认 dwelld 正在运行并已启用远程访问",
            );
        }
        hub.waiters.insert(req_id.clone(), tx);
        hub.pending.push_back(PendingRequest {
            req_id: req_id.clone(),
            method: method.as_str().to_string(),
            path: full_path,
            headers,
            body_base64: base64::engine::general_purpose::STANDARD.encode(&body_bytes),
        });
        hub.requests_total += 1;
        hub.notify.clone()
    };
    notify.notify_one();

    match tokio::time::timeout(inner.config.request_timeout, rx).await {
        Ok(Ok(relay_resp)) => {
            let status = StatusCode::from_u16(relay_resp.status).unwrap_or(StatusCode::BAD_GATEWAY);
            let bytes = base64::engine::general_purpose::STANDARD
                .decode(relay_resp.body_base64.as_bytes())
                .unwrap_or_default();
            let mut resp = (status, Bytes::from(bytes)).into_response();
            let h = resp.headers_mut();
            for (k, v) in relay_resp.headers {
                let lower = k.to_ascii_lowercase();
                if HOP_BY_HOP.contains(&lower.as_str()) {
                    continue;
                }
                if let (Ok(name), Ok(val)) = (
                    HeaderName::from_bytes(lower.as_bytes()),
                    HeaderValue::from_str(&v),
                ) {
                    h.append(name, val);
                }
            }
            h.insert(
                header::ACCESS_CONTROL_ALLOW_ORIGIN,
                HeaderValue::from_static("*"),
            );
            resp
        }
        _ => {
            inner.with_hub(&hub_id, |hub| {
                hub.waiters.remove(&req_id);
                if let Some(pos) = hub.pending.iter().position(|p| p.req_id == req_id) {
                    hub.pending.remove(pos);
                }
            });
            error_response(
                StatusCode::GATEWAY_TIMEOUT,
                "hub_timeout",
                "等待家庭中枢响应超时（30 秒），请检查中枢是否在线",
            )
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::Value;

    async fn start(cfg: RelayConfig) -> std::net::SocketAddr {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let app = router(cfg);
        tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        addr
    }

    #[test]
    fn ct_eq_and_hub_id_validation() {
        assert!(ct_eq(b"secret", b"secret"));
        assert!(!ct_eq(b"secret", b"secreT"));
        assert!(!ct_eq(b"secret", b"secret2"));
        assert!(valid_hub_id("home-1_a"));
        assert!(!valid_hub_id(""));
        assert!(!valid_hub_id("a/b"));
        assert!(!valid_hub_id("中文"));
    }

    #[tokio::test]
    async fn auth_is_enforced_for_hub_endpoints() {
        let addr = start(RelayConfig::new("s3cret")).await;
        let client = reqwest::Client::new();
        let base = format!("http://{addr}");
        let r = client
            .get(format!("{base}/relay/h1/poll"))
            .send()
            .await
            .unwrap();
        assert_eq!(r.status(), 401);
        let r = client
            .get(format!("{base}/relay/h1/poll?token=wrong"))
            .send()
            .await
            .unwrap();
        assert_eq!(r.status(), 401);
        let r = client
            .get(format!("{base}/relay/h1/status?token=wrong"))
            .send()
            .await
            .unwrap();
        assert_eq!(r.status(), 401);
        let r = client
            .post(format!("{base}/relay/h1/respond/abc?token=wrong"))
            .json(&serde_json::json!({"status":200}))
            .send()
            .await
            .unwrap();
        assert_eq!(r.status(), 401);
        // 正确 token（查询参数或请求头）可通过
        let r = client
            .get(format!("{base}/relay/h1/status?token=s3cret"))
            .send()
            .await
            .unwrap();
        assert_eq!(r.status(), 200);
        let r = client
            .post(format!("{base}/relay/h1/heartbeat"))
            .header("x-relay-token", "s3cret")
            .json(&serde_json::json!({"version":"1.0.0"}))
            .send()
            .await
            .unwrap();
        assert_eq!(r.status(), 200);
    }

    #[tokio::test]
    async fn hub_id_restriction_and_invalid_ids() {
        let addr = start(RelayConfig::new("tok").with_hub_id(Some("home1".into()))).await;
        let client = reqwest::Client::new();
        let base = format!("http://{addr}");
        let r = client
            .get(format!("{base}/relay/other/status?token=tok"))
            .send()
            .await
            .unwrap();
        assert_eq!(r.status(), 404);
        let r = client
            .get(format!("{base}/bad!id/api/v1/health"))
            .send()
            .await
            .unwrap();
        assert_eq!(r.status(), 400);
        let r = client.get(format!("{base}/healthz")).send().await.unwrap();
        assert_eq!(r.status(), 200);
    }

    #[tokio::test]
    async fn heartbeat_status_and_poll_empty() {
        let addr = start(RelayConfig::new("tok").with_poll_timeout(Duration::from_millis(120))).await;
        let client = reqwest::Client::new();
        let base = format!("http://{addr}");
        let hb: Value = client
            .post(format!("{base}/relay/h1/heartbeat?token=tok"))
            .json(&serde_json::json!({"version":"2027.102.3","latency_ms":12}))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(hb["ok"], true);
        assert!(hb["remote_base_url"].as_str().unwrap().ends_with("/h1"));
        let st: Value = client
            .get(format!("{base}/relay/h1/status?token=tok"))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(st["online"], true);
        assert_eq!(st["version"], "2027.102.3");
        assert_eq!(st["latency_ms"], 12);
        assert_eq!(st["websocket_forwarding"], false);
        // 无待处理请求：长轮询在超时后返回 204
        let r = client
            .get(format!("{base}/relay/h1/poll?token=tok"))
            .send()
            .await
            .unwrap();
        assert_eq!(r.status(), 204);
    }

    #[tokio::test]
    async fn forwards_request_and_response_both_ways() {
        let addr = start(RelayConfig::new("tok").with_poll_timeout(Duration::from_secs(2))).await;
        let base = format!("http://{addr}");
        let client = reqwest::Client::new();
        // 先心跳，中枢视为在线
        let r = client
            .post(format!("{base}/relay/h1/heartbeat?token=tok"))
            .json(&serde_json::json!({"version":"1.0.0"}))
            .send()
            .await
            .unwrap();
        assert_eq!(r.status(), 200);

        let hub = async {
            let polled: PendingRequest = client
                .get(format!("{base}/relay/h1/poll?token=tok"))
                .send()
                .await
                .unwrap()
                .json()
                .await
                .unwrap();
            assert_eq!(polled.method, "POST");
            assert_eq!(polled.path, "/api/v1/devices/x/commands?foo=bar");
            let ct = polled
                .headers
                .iter()
                .find(|(k, _)| k == "content-type")
                .map(|(_, v)| v.as_str());
            assert_eq!(ct, Some("application/json"));
            assert_eq!(polled.headers.iter().any(|(k, _)| k == "host"), false);
            let body = base64::engine::general_purpose::STANDARD
                .decode(polled.body_base64.as_bytes())
                .unwrap();
            assert_eq!(String::from_utf8(body).unwrap(), "{\"capability\":\"power\"}");
            let resp_body = base64::engine::general_purpose::STANDARD.encode(b"{\"ok\":true}");
            let r = client
                .post(format!("{base}/relay/h1/respond/{}?token=tok", polled.req_id))
                .json(&serde_json::json!({
                    "status": 201,
                    "headers": [["content-type", "application/json"], ["x-relay-test", "1"]],
                    "body_base64": resp_body
                }))
                .send()
                .await
                .unwrap();
            assert_eq!(r.status(), 200);
        };
        let external = async {
            let r = client
                .post(format!("{base}/h1/api/v1/devices/x/commands?foo=bar"))
                .header("content-type", "application/json")
                .body("{\"capability\":\"power\"}")
                .send()
                .await
                .unwrap();
            assert_eq!(r.status(), 201);
            assert_eq!(r.headers().get("x-relay-test").unwrap(), "1");
            assert_eq!(r.headers().get("access-control-allow-origin").unwrap(), "*");
            assert_eq!(r.text().await.unwrap(), "{\"ok\":true}");
        };
        tokio::join!(hub, external);
    }

    #[tokio::test]
    async fn external_request_gets_502_when_hub_offline() {
        let addr = start(RelayConfig::new("tok")).await;
        let client = reqwest::Client::new();
        let r = client
            .get(format!("http://{addr}/h1/api/v1/health"))
            .send()
            .await
            .unwrap();
        assert_eq!(r.status(), 502);
        let v: Value = r.json().await.unwrap();
        assert_eq!(v["error"], "hub_offline");
    }

    #[tokio::test]
    async fn external_request_times_out_with_504() {
        let addr = start(
            RelayConfig::new("tok")
                .with_poll_timeout(Duration::from_millis(200))
                .with_request_timeout(Duration::from_millis(250)),
        )
        .await;
        let base = format!("http://{addr}");
        let client = reqwest::Client::new();
        client
            .post(format!("{base}/relay/h1/heartbeat?token=tok"))
            .json(&serde_json::json!({}))
            .send()
            .await
            .unwrap();
        let r = client
            .get(format!("{base}/h1/api/v1/snapshot"))
            .send()
            .await
            .unwrap();
        assert_eq!(r.status(), 504);
        let v: Value = r.json().await.unwrap();
        assert_eq!(v["error"], "hub_timeout");
    }

    #[tokio::test]
    async fn websocket_upgrade_and_large_body_are_rejected() {
        let addr = start(RelayConfig::new("tok")).await;
        let base = format!("http://{addr}");
        let client = reqwest::Client::new();
        client
            .post(format!("{base}/relay/h1/heartbeat?token=tok"))
            .json(&serde_json::json!({}))
            .send()
            .await
            .unwrap();
        let r = client
            .get(format!("{base}/h1/api/v1/ws"))
            .header("upgrade", "websocket")
            .header("connection", "Upgrade")
            .send()
            .await
            .unwrap();
        assert_eq!(r.status(), 426);
        let big = vec![b'a'; MAX_BODY_BYTES + 16];
        let r = client
            .post(format!("{base}/h1/api/v1/x"))
            .body(big)
            .send()
            .await
            .unwrap();
        assert_eq!(r.status(), 413);
    }
}
