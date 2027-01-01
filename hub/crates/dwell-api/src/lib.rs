//! dwell-api — 栖居 Dwell-Hub 的局域网 REST + WebSocket 接口层。
//!
//! - 所有接口以 `/api/v1` 为前缀，JSON 收发；`GET /api/v1/ws` 为实时事件通道。
//! - 数据来源是 [`HubBackend`]（由 `dwelld` 实现），本 crate 不依赖任何适配器或守护进程。
//! - 可选托管静态资源目录（前端原型构建产物），`/api/*` 优先于静态资源。
//!
//! 最小用法：
//!
//! ```no_run
//! use std::sync::Arc;
//! use dwell_api::{serve, ApiConfig, HubBackend};
//! use tokio_util::sync::CancellationToken;
//!
//! # async fn demo(backend: Arc<dyn HubBackend>) -> Result<(), dwell_api::ApiError> {
//! let shutdown = CancellationToken::new();
//! serve(backend, ApiConfig::default(), shutdown).await
//! # }
//! ```

mod backend;
mod cam;
mod config;
mod error;
mod metrics;
mod rest;
mod setup;
mod update;
mod ws;

use std::sync::Arc;
use std::time::Instant;

use axum::extract::{DefaultBodyLimit, Request};
use axum::middleware::{self, Next};
use axum::response::Response;
use axum::routing::{delete, get, post, put};
use axum::Router;
use tokio::net::TcpListener;
use tokio_util::sync::CancellationToken;
use tower_http::cors::CorsLayer;
use tower_http::services::{ServeDir, ServeFile};

pub use backend::{
    AccountBindingView, AccountSyncResult, BindAccountRequest, BindAccountResult, CloudDeviceView, DeviceAddress, HubBackend,
    OAuthCompleteRequest, OAuthStartRequest, OAuthStartView, PendingDevice,
};
pub use dwell_camera::{
    CameraConfig, CameraError, CameraEvent, CameraEventKind, CameraInfo, DiscoveredCamera, GbChannel,
    GbConfig, GbPlatformInfo, LiveMsg, LiveSubscription, Protocol, PtzCommand, PtzPreset,
    RecordingSegment, TalkSession,
};
pub use config::ApiConfig;
pub use error::{ApiError, ErrorBody};
pub use metrics::ApiMetrics;
pub use setup::{SetupCompleteRequest, SetupStatus};
pub use update::{
    current_version, display_version, ChangelogView, UpdateSettingsBody, UpdateStatus, CHANGELOG,
};
pub use rest::MAX_BODY_BYTES;

use rest::AppState;

/// 构建完整的 Axum 路由（含 `/api/v1/*`、可选静态托管、CORS、请求日志与 64 KiB 请求体上限）。
///
/// `router` 本身不绑定端口；测试可直接用 `tower::ServiceExt::oneshot` 驱动，
/// `dwelld` 也可把它挂到自己的服务里。需要观测 WebSocket 连接数时用 [`router_with_metrics`]。
pub fn router(backend: Arc<dyn HubBackend>, cfg: ApiConfig) -> Router {
    router_with_metrics(backend, cfg).0
}

/// 同 [`router`]，额外返回连接计数句柄 [`ApiMetrics`]。
pub fn router_with_metrics(backend: Arc<dyn HubBackend>, cfg: ApiConfig) -> (Router, ApiMetrics) {
    let metrics = ApiMetrics::default();
    let app = build_router(backend, cfg, CancellationToken::new(), metrics.clone());
    (app, metrics)
}

/// 绑定 `cfg.bind` 并开始服务，直到 `shutdown` 被取消。
///
/// 取消后通过 `axum::serve(...).with_graceful_shutdown` 停止接受新连接：
/// 进行中的 REST 请求允许完成，WebSocket 连接会收到 Close 帧并结束任务，随后返回 `Ok(())`。
pub async fn serve(
    backend: Arc<dyn HubBackend>,
    cfg: ApiConfig,
    shutdown: CancellationToken,
) -> Result<(), ApiError> {
    let addr = cfg.bind;
    let app = build_router(backend, cfg, shutdown.clone(), ApiMetrics::default());
    let listener = TcpListener::bind(addr).await?;
    let local = listener.local_addr()?;
    tracing::info!(%local, "dwell-api listening");
    let signal = shutdown.clone();
    axum::serve(listener, app)
        .with_graceful_shutdown(async move {
            signal.cancelled().await;
        })
        .await?;
    tracing::info!("dwell-api stopped");
    Ok(())
}

fn build_router(
    backend: Arc<dyn HubBackend>,
    cfg: ApiConfig,
    shutdown: CancellationToken,
    metrics: ApiMetrics,
) -> Router {
    let state = AppState {
        backend,
        started: Instant::now(),
        metrics,
        shutdown,
    };

    let api_v1 = Router::new()
        .route("/health", get(rest::health))
        .route("/snapshot", get(rest::snapshot))
        .route("/devices", get(rest::list_devices))
        .route("/devices/{id}", get(rest::get_device))
        .route("/devices/{id}/room", put(rest::put_device_room))
        .route("/devices/{id}/display", put(rest::put_device_display))
        .route("/devices/{id}/commands", post(rest::post_command))
        .route("/adapters", get(rest::adapters))
        .route("/accounts", get(rest::list_accounts))
        .route("/accounts/bind", post(rest::bind_account))
        .route("/accounts/{eco}/renew", post(rest::renew_account))
        .route("/accounts/{eco}/sync", post(rest::sync_account))
        .route("/accounts/xiaomi/oauth/start", post(rest::start_xiaomi_oauth))
        .route("/accounts/xiaomi/oauth/complete", post(rest::complete_xiaomi_oauth))
        .route("/accounts/xiaomi/oauth/callback", get(rest::xiaomi_oauth_callback))
        .route("/app", get(rest::get_app))
        .route(
            "/app/scenes/{id}",
            put(rest::put_scene).delete(rest::delete_scene),
        )
        .route("/app/scenes/{id}/run", post(rest::run_scene))
        .route(
            "/app/automations/{id}",
            put(rest::put_automation).delete(rest::delete_automation),
        )
        .route(
            "/app/automations/{id}/enabled",
            put(rest::put_automation_enabled),
        )
        .route("/app/security", put(rest::put_security))
        .route("/app/messages/read", post(rest::read_messages))
        .route("/app/messages", delete(rest::clear_messages))
        .route("/cameras", get(cam::list_cameras).post(cam::post_camera))
        .route("/cameras/discover", get(cam::discover_cameras))
        .route("/cameras/gb", get(cam::gb_info))
        .route("/cameras/{id}", delete(cam::delete_camera))
        .route("/cameras/{id}/refresh", post(cam::refresh_camera))
        .route("/cameras/{id}/snapshot", get(cam::camera_snapshot))
        .route("/cameras/{id}/ptz", post(cam::camera_ptz))
        .route("/cameras/{id}/live", get(cam::camera_live))
        .route("/cameras/{id}/presets", get(cam::camera_presets).post(cam::camera_save_preset))
        .route("/cameras/{id}/presets/{token}/goto", post(cam::camera_goto_preset))
        .route("/cameras/{id}/presets/{token}", delete(cam::camera_delete_preset))
        .route("/cameras/{id}/recording", post(cam::camera_set_recording))
        .route("/cameras/{id}/recordings", get(cam::camera_recordings))
        .route("/cameras/{id}/recordings/{segment}/file", get(cam::camera_recording_file))
        .route("/cameras/{id}/talk", get(cam::camera_talk))
        .route("/setup", get(setup::get_setup))
        .route("/setup/complete", post(setup::complete_setup))
        .route("/update", get(update::get_update))
        .route("/update/check", post(update::check_update))
        .route("/update/apply", post(update::apply_update))
        .route("/update/settings", put(update::put_update_settings))
        .route("/update/changelog", get(update::get_changelog))
        .route("/ws", get(ws::ws_handler))
        .fallback(rest::api_not_found)
        .method_not_allowed_fallback(rest::method_not_allowed)
        .with_state(state);

    // `/api/*` 整体优先于静态资源；未知的 API 路径返回 JSON 404，而不是 index.html。
    let api = Router::new()
        .nest("/v1", api_v1)
        .fallback(rest::api_not_found);
    let mut app = Router::new().nest("/api", api);

    app = match cfg.static_dir.as_deref() {
        Some(dir) if dir.is_dir() => {
            let index = dir.join("index.html");
            // 目录 → index.html；无扩展名路径 → 尝试 `.html`；其余未命中 → index.html（SPA 前端路由）。
            let serve_dir = ServeDir::new(dir)
                .append_index_html_on_directories(true)
                .html_as_default_extension(true)
                .fallback(ServeFile::new(index));
            tracing::info!(path = %dir.display(), "serving static files");
            app.fallback_service(serve_dir)
        }
        Some(dir) => {
            tracing::warn!(path = %dir.display(), "static_dir does not exist; static hosting disabled");
            app.fallback(rest::not_found)
        }
        None => app.fallback(rest::not_found),
    };

    app = app.layer(DefaultBodyLimit::max(MAX_BODY_BYTES));
    if cfg.cors_permissive {
        app = app.layer(CorsLayer::permissive());
    }
    app.layer(middleware::from_fn(access_log))
}

/// 请求日志中间件：只记录方法、路径（不含查询串）、状态码与耗时，不读取也不打印请求体。
async fn access_log(req: Request, next: Next) -> Response {
    let method = req.method().clone();
    let path = req.uri().path().to_string();
    let started = Instant::now();
    let response = next.run(req).await;
    let latency_ms = started.elapsed().as_secs_f64() * 1000.0;
    tracing::info!(
        method = %method,
        path = %path,
        status = response.status().as_u16(),
        latency_ms = format_args!("{latency_ms:.2}"),
        "http request"
    );
    response
}
