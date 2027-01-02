//! REST 处理器（`/api/v1/*`）。

use std::sync::Arc;
use std::time::Instant;

use axum::extract::rejection::JsonRejection;
use axum::extract::{Path, Query, State};
use axum::http::{Method, StatusCode, Uri};
use axum::response::{Html, IntoResponse, Response};
use axum::Json;
use dwell_core::app::{AppError, AppState as HomeState, Automation, RunReport, Scene, SecurityMode};
use dwell_core::model::{Ack, AckCode, DeviceCommand};
use dwell_core::AdapterHealth;
use serde::{Deserialize, Serialize};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use crate::backend::{
    AccountDiscoverRequest, AttachDeviceRequest, BindAccountRequest, HubBackend,
    OAuthCompleteRequest, OAuthStartRequest,
};
use crate::error::ErrorBody;
use crate::metrics::ApiMetrics;

/// 请求体上限（64 KiB）。超限返回 413。
pub const MAX_BODY_BYTES: usize = 64 * 1024;

/// 处理器共享状态。
#[derive(Clone)]
pub(crate) struct AppState {
    pub backend: Arc<dyn HubBackend>,
    pub started: Instant,
    pub metrics: ApiMetrics,
    pub shutdown: CancellationToken,
}

/// `GET /api/v1/health` 的响应。
#[derive(Debug, Serialize)]
pub(crate) struct HealthResponse {
    pub status: &'static str,
    pub version: String,
    pub uptime_ms: u64,
    pub backend_ok: bool,
    /// 是否连接的是进程内模拟家居；`true` 时设备均为模拟设备，不代表真机在线。
    pub simulated: bool,
}

/// `POST /api/v1/devices/{id}/commands` 的请求体。
#[derive(Debug, Deserialize)]
pub(crate) struct CommandBody {
    pub capability: String,
    pub value: serde_json::Value,
    #[serde(default)]
    pub msg_id: Option<String>,
}

/// `PUT /api/v1/devices/{id}/room` 的请求体。
#[derive(Debug, Deserialize)]
pub(crate) struct RoomBody {
    #[serde(default)]
    pub room_id: Option<String>,
    #[serde(default)]
    pub room_name: String,
}

/// `PUT /api/v1/devices/{id}/display` 的请求体。
#[derive(Debug, Deserialize)]
pub(crate) struct DisplayBody {
    pub mode: String,
}

/// `PUT /api/v1/devices/{id}/display`：设置多路开关的显示方式（`merged` / `split`）。
pub(crate) async fn put_device_display(
    State(state): State<AppState>,
    Path(id): Path<String>,
    Json(body): Json<DisplayBody>,
) -> Response {
    match state.backend.set_device_display(&id, &body.mode).await {
        Ok(prefs) => Json(prefs).into_response(),
        Err(e) => app_error(e),
    }
}

/// `PUT /api/v1/devices/{id}/room`：手动指定设备房间（本地覆盖云端房间）。
pub(crate) async fn put_device_room(
    State(state): State<AppState>,
    Path(id): Path<String>,
    payload: Result<Json<RoomBody>, JsonRejection>,
) -> Response {
    let Json(body) = match payload {
        Ok(json) => json,
        Err(rejection) => return json_rejection(rejection),
    };
    let name = body.room_name.trim().to_string();
    if name.chars().count() > 24 {
        return ErrorBody::new("invalid", "房间名称不能超过 24 个字").respond(StatusCode::UNPROCESSABLE_ENTITY);
    }
    let room_id = body.room_id.map(|s| s.trim().to_string()).filter(|s| !s.is_empty());
    match state.backend.set_device_room(&id, room_id, name).await {
        Ok(device) => Json(device).into_response(),
        Err(e) => app_error(e),
    }
}

pub(crate) async fn health(State(state): State<AppState>) -> Json<HealthResponse> {
    let backend_ok = state.backend.ping();
    Json(HealthResponse {
        status: "ok",
        version: crate::update::current_version(),
        uptime_ms: state.started.elapsed().as_millis() as u64,
        backend_ok,
        simulated: state.backend.simulated(),
    })
}

pub(crate) async fn snapshot(
    State(state): State<AppState>,
) -> Json<dwell_core::registry::HomeSnapshot> {
    Json(state.backend.snapshot())
}

pub(crate) async fn list_devices(
    State(state): State<AppState>,
) -> Json<Vec<dwell_core::model::Device>> {
    Json(state.backend.snapshot().devices)
}

pub(crate) async fn get_device(State(state): State<AppState>, Path(id): Path<String>) -> Response {
    match state
        .backend
        .snapshot()
        .devices
        .into_iter()
        .find(|d| d.id == id)
    {
        Some(device) => Json(device).into_response(),
        None => device_not_found(&id),
    }
}

pub(crate) async fn adapters(State(state): State<AppState>) -> Json<Vec<AdapterHealth>> {
    Json(state.backend.adapters())
}

/// 把回执映射为 HTTP 状态码。
///
/// `ok == true` 一律 200；否则按 `code`：
/// `Invalid | Unsupported → 422`，`Offline | NotConnected → 503`，
/// `Timeout → 504`，`AdapterError → 502`，`Ok`（自相矛盾的 `ok=false`）→ 500。
pub(crate) fn ack_status(ack: &Ack) -> StatusCode {
    if ack.ok {
        return StatusCode::OK;
    }
    match ack.code {
        AckCode::Ok => StatusCode::INTERNAL_SERVER_ERROR,
        AckCode::Invalid | AckCode::Unsupported => StatusCode::UNPROCESSABLE_ENTITY,
        AckCode::Offline | AckCode::NotConnected => StatusCode::SERVICE_UNAVAILABLE,
        AckCode::Timeout => StatusCode::GATEWAY_TIMEOUT,
        AckCode::AdapterError => StatusCode::BAD_GATEWAY,
    }
}

fn device_not_found(id: &str) -> Response {
    ErrorBody::new("device_not_found", format!("device `{id}` not found"))
        .respond(StatusCode::NOT_FOUND)
}

/// 把 `Json` 提取失败统一成 JSON 错误体：超限 413，其余（语法错误、缺字段、Content-Type 不对）400。
pub(crate) fn json_rejection(rejection: JsonRejection) -> Response {
    let status = rejection.status();
    if status == StatusCode::PAYLOAD_TOO_LARGE {
        ErrorBody::new(
            "payload_too_large",
            format!("request body exceeds the {MAX_BODY_BYTES} byte limit"),
        )
        .respond(StatusCode::PAYLOAD_TOO_LARGE)
    } else {
        ErrorBody::new("bad_request", rejection.body_text()).respond(StatusCode::BAD_REQUEST)
    }
}

pub(crate) async fn post_command(
    State(state): State<AppState>,
    Path(id): Path<String>,
    payload: Result<Json<CommandBody>, JsonRejection>,
) -> Response {
    let Json(body) = match payload {
        Ok(json) => json,
        Err(rejection) => return json_rejection(rejection),
    };

    // 设备必须存在于影子中；不存在时不调用后端。
    if !state.backend.snapshot().devices.iter().any(|d| d.id == id) {
        return device_not_found(&id);
    }

    let msg_id = match body.msg_id {
        Some(id) if !id.trim().is_empty() => id,
        _ => Uuid::new_v4().to_string(),
    };
    let cmd = DeviceCommand {
        msg_id,
        device_id: id,
        capability: body.capability,
        value: body.value,
        ts: dwell_core::now_ms(),
    };
    let ack = state.backend.command(cmd).await;
    let status = ack_status(&ack);
    (status, Json(ack)).into_response()
}

// ----------------------------------------------------------------------
// 家居应用层：/api/v1/app*
// ----------------------------------------------------------------------

/// 把应用层错误映射为统一的 JSON 错误体与 HTTP 状态码。
pub(crate) fn app_error(err: AppError) -> Response {
    match err {
        AppError::NotFound(msg) => ErrorBody::new("not_found", msg).respond(StatusCode::NOT_FOUND),
        AppError::Invalid(msg) => {
            ErrorBody::new("invalid", msg).respond(StatusCode::UNPROCESSABLE_ENTITY)
        }
        AppError::Unsupported(msg) => {
            ErrorBody::new("unsupported", msg).respond(StatusCode::NOT_IMPLEMENTED)
        }
        AppError::Persist(msg) => {
            ErrorBody::new("persist_failed", msg).respond(StatusCode::INTERNAL_SERVER_ERROR)
        }
    }
}

fn app_result(result: Result<HomeState, AppError>) -> Response {
    match result {
        Ok(state) => Json(state).into_response(),
        Err(e) => app_error(e),
    }
}

/// `GET /api/v1/accounts`：已绑定的云账号（不含任何密钥）。
pub(crate) async fn list_accounts(State(state): State<AppState>) -> Response {
    match state.backend.account_bindings().await {
        Ok(list) => Json(list).into_response(),
        Err(e) => app_error(e),
    }
}

/// `POST /api/v1/accounts/bind`：用云账号登录并接入设备。请求体含密码，处理器不记录请求体。
pub(crate) async fn bind_account(
    State(state): State<AppState>,
    payload: Result<Json<BindAccountRequest>, JsonRejection>,
) -> Response {
    let Json(req) = match payload {
        Ok(json) => json,
        Err(rejection) => return json_rejection(rejection),
    };
    match state.backend.bind_account(req).await {
        Ok(result) => Json(result).into_response(),
        Err(e) => app_error(e),
    }
}

/// `POST /api/v1/accounts/{eco}/renew`：立即续期（小米刷新访问令牌并按需换证；格力/美的重新登录刷新本地密钥）。
pub(crate) async fn renew_account(
    State(state): State<AppState>,
    Path(eco): Path<String>,
) -> Response {
    match state.backend.renew_account(&eco).await {
        Ok(view) => Json(view).into_response(),
        Err(e) => app_error(e),
    }
}

/// `POST /api/v1/accounts/{eco}/sync`：重新拉取云端设备清单并合并到本地绑定。
pub(crate) async fn sync_account(
    State(state): State<AppState>,
    Path(eco): Path<String>,
) -> Response {
    match state.backend.sync_account(&eco).await {
        Ok(result) => Json(result).into_response(),
        Err(e) => app_error(e),
    }
}

/// `POST /api/v1/accounts/{eco}/attach`：给待接入设备补局域网 IP 并立即接入。
pub(crate) async fn attach_account_device(
    State(state): State<AppState>,
    Path(eco): Path<String>,
    Json(req): Json<AttachDeviceRequest>,
) -> Response {
    match state.backend.attach_account_device(&eco, req).await {
        Ok(result) => Json(result).into_response(),
        Err(e) => app_error(e),
    }
}

/// `GET /api/v1/accounts/{eco}/discover` 的查询参数。
#[derive(Debug, Default, Deserialize)]
pub(crate) struct AccountDiscoverQuery {
    /// 额外扫描的 CIDR 或单 IP（逗号分隔）；缺省只扫本机网卡网段。
    #[serde(default)]
    pub subnet: Option<String>,
    /// 扫描总超时（毫秒）；默认 5000，服务端上限 8000。
    #[serde(default)]
    pub timeout_ms: Option<u64>,
}

/// `GET /api/v1/accounts/{eco}/discover?subnet=192.168.1.0/24&timeout_ms=5000`
///
/// 局域网发现可绑定的格力/美的设备（无需云登录）。返回 `{ok, list, scanned, warnings?}`。
pub(crate) async fn discover_account_devices(
    State(state): State<AppState>,
    Path(eco): Path<String>,
    Query(q): Query<AccountDiscoverQuery>,
) -> Response {
    let timeout_ms = q.timeout_ms.unwrap_or(5000).clamp(200, 8000);
    let req = AccountDiscoverRequest {
        subnet: q.subnet,
        timeout_ms: Some(timeout_ms),
    };
    match state.backend.discover_account_devices(&eco, req).await {
        Ok(result) => Json(result).into_response(),
        Err(e) => app_error(e),
    }
}

/// `POST /api/v1/accounts/xiaomi/oauth/start`：生成小米 OAuth 授权链接。
pub(crate) async fn start_xiaomi_oauth(
    State(state): State<AppState>,
    payload: Result<Json<OAuthStartRequest>, JsonRejection>,
) -> Response {
    let req = match payload {
        Ok(Json(req)) => req,
        Err(rejection) => return json_rejection(rejection),
    };
    match state.backend.start_account_oauth(req).await {
        Ok(view) => Json(view).into_response(),
        Err(e) => app_error(e),
    }
}

/// `GET /api/v1/accounts/xiaomi/oauth/go`：每次打开都重新生成授权流程并跳转小米授权页。
/// 这样浏览器里收藏/残留的旧授权链接不会带着过期 state 反复回调。
pub(crate) async fn xiaomi_oauth_go(State(state): State<AppState>) -> Response {
    let req = OAuthStartRequest {
        region: Some("cn".into()),
        ..Default::default()
    };
    match state.backend.start_account_oauth(req).await {
        Ok(view) => axum::response::Redirect::to(&view.auth_url).into_response(),
        Err(e) => callback_page(false, "无法发起小米授权", &app_error_message(e)),
    }
}

/// `POST /api/v1/accounts/xiaomi/oauth/complete`：用授权码或回调 URL 完成绑定。
pub(crate) async fn complete_xiaomi_oauth(
    State(state): State<AppState>,
    payload: Result<Json<OAuthCompleteRequest>, JsonRejection>,
) -> Response {
    let req = match payload {
        Ok(Json(req)) => req,
        Err(rejection) => return json_rejection(rejection),
    };
    match state.backend.complete_account_oauth("xiaomi", req).await {
        Ok(result) => Json(result).into_response(),
        Err(e) => app_error(e),
    }
}

#[derive(Debug, Default, Deserialize)]
pub(crate) struct XiaomiCallbackQuery {
    #[serde(default)]
    code: Option<String>,
    #[serde(default)]
    state: Option<String>,
    #[serde(default)]
    error: Option<String>,
    #[serde(default)]
    error_description: Option<String>,
}

fn html_escape(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

fn callback_page(ok: bool, title: &str, detail: &str) -> Response {
    let color = if ok { "#1f7a55" } else { "#b23b2e" };
    let body = format!(
        "<!doctype html><html lang=\"zh-CN\"><meta charset=\"utf-8\"><meta name=\"viewport\" content=\"width=device-width,initial-scale=1\"><title>{title}</title><body style=\"margin:0;font-family:system-ui,sans-serif;background:#f4f1ea;color:#1c2a24;display:grid;place-items:center;min-height:100vh\"><main style=\"max-width:420px;padding:32px;background:#fff;border-radius:20px;box-shadow:0 12px 40px rgba(0,0,0,.08);text-align:center\"><h1 style=\"font-size:20px;color:{color};margin:0 0 12px\">{title}</h1><p style=\"font-size:14px;line-height:1.7;color:#4b5a53;word-break:break-word\">{detail}</p><p style=\"font-size:12px;color:#8a948e\">栖居 · 家庭中枢</p></main></body></html>",
        title = html_escape(title),
        detail = html_escape(detail),
    );
    let status = if ok { StatusCode::OK } else { StatusCode::BAD_REQUEST };
    (status, Html(body)).into_response()
}

/// `GET /api/v1/accounts/xiaomi/oauth/callback`：小米授权后浏览器回跳地址；自动完成绑定并展示结果页。
pub(crate) async fn xiaomi_oauth_callback(
    State(state): State<AppState>,
    Query(q): Query<XiaomiCallbackQuery>,
) -> Response {
    if let Some(err) = q.error.as_deref().filter(|s| !s.is_empty()) {
        let detail = q.error_description.unwrap_or_else(|| err.to_string());
        return callback_page(false, "小米授权未完成", &detail);
    }
    let Some(code) = q.code.clone().filter(|s| !s.trim().is_empty()) else {
        return callback_page(false, "缺少授权码", "回调地址中没有 code 参数，请回到栖居重新发起授权。");
    };
    let req = OAuthCompleteRequest {
        flow_id: None,
        code: Some(code),
        state: q.state,
        home_id: None,
        hub_ip: None,
    };
    match state.backend.complete_account_oauth("xiaomi", req).await {
        Ok(result) => {
            let pending = result.pending_devices.len();
            let detail = if pending > 0 {
                format!(
                    "已读取云端 {} 台设备，其中 {} 台已接入；还有 {} 台需要回到栖居「我的 → 账号绑定」补全中枢 IP。现在可以关闭此页面。",
                    result.binding.devices,
                    result.added_devices,
                    pending
                )
            } else {
                format!(
                    "已接入 {} 台设备。现在可以关闭此页面，回到栖居查看设备。",
                    result.added_devices
                )
            };
            callback_page(true, "小米米家绑定成功", &detail)
        }
        Err(e) => callback_page(false, "小米米家绑定失败", &app_error_message(e)),
    }
}

fn app_error_message(err: AppError) -> String {
    match err {
        AppError::NotFound(m) | AppError::Invalid(m) | AppError::Unsupported(m) | AppError::Persist(m) => m,
    }
}

/// `GET /api/v1/app`：场景、自动化、安防模式与消息的全量状态。
pub(crate) async fn get_app(State(state): State<AppState>) -> Response {
    app_result(state.backend.app_state().await)
}

/// `PUT /api/v1/app/scenes/{id}`：新建或覆盖场景，返回新的全量应用状态。
pub(crate) async fn put_scene(
    State(state): State<AppState>,
    Path(id): Path<String>,
    payload: Result<Json<Scene>, JsonRejection>,
) -> Response {
    let Json(mut scene) = match payload {
        Ok(json) => json,
        Err(rejection) => return json_rejection(rejection),
    };
    scene.id = id;
    app_result(state.backend.save_scene(scene).await)
}

/// `DELETE /api/v1/app/scenes/{id}`。
pub(crate) async fn delete_scene(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Response {
    app_result(state.backend.delete_scene(&id).await)
}

/// `POST /api/v1/app/scenes/{id}/run`：本地执行场景。
pub(crate) async fn run_scene(State(state): State<AppState>, Path(id): Path<String>) -> Response {
    match state.backend.run_scene(&id).await {
        Ok(report) => Json::<RunReport>(report).into_response(),
        Err(e) => app_error(e),
    }
}

/// `PUT /api/v1/app/automations/{id}`：新建或覆盖自动化规则。
pub(crate) async fn put_automation(
    State(state): State<AppState>,
    Path(id): Path<String>,
    payload: Result<Json<Automation>, JsonRejection>,
) -> Response {
    let Json(mut auto) = match payload {
        Ok(json) => json,
        Err(rejection) => return json_rejection(rejection),
    };
    auto.id = id;
    app_result(state.backend.save_automation(auto).await)
}

/// `DELETE /api/v1/app/automations/{id}`。
pub(crate) async fn delete_automation(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Response {
    app_result(state.backend.delete_automation(&id).await)
}

#[derive(Debug, Deserialize)]
pub(crate) struct EnabledBody {
    pub enabled: bool,
}

/// `PUT /api/v1/app/automations/{id}/enabled`。
pub(crate) async fn put_automation_enabled(
    State(state): State<AppState>,
    Path(id): Path<String>,
    payload: Result<Json<EnabledBody>, JsonRejection>,
) -> Response {
    let Json(body) = match payload {
        Ok(json) => json,
        Err(rejection) => return json_rejection(rejection),
    };
    app_result(
        state
            .backend
            .set_automation_enabled(&id, body.enabled)
            .await,
    )
}

#[derive(Debug, Deserialize)]
pub(crate) struct SecurityBody {
    pub mode: SecurityMode,
}

/// `PUT /api/v1/app/security`。
pub(crate) async fn put_security(
    State(state): State<AppState>,
    payload: Result<Json<SecurityBody>, JsonRejection>,
) -> Response {
    let Json(body) = match payload {
        Ok(json) => json,
        Err(rejection) => return json_rejection(rejection),
    };
    app_result(state.backend.set_security(body.mode).await)
}

#[derive(Debug, Deserialize)]
pub(crate) struct ReadBody {
    #[serde(default)]
    pub id: Option<String>,
}

/// `POST /api/v1/app/messages/read`：`{"id":"..."}` 标记单条，`{}` 标记全部。
pub(crate) async fn read_messages(
    State(state): State<AppState>,
    payload: Result<Json<ReadBody>, JsonRejection>,
) -> Response {
    let Json(body) = match payload {
        Ok(json) => json,
        Err(rejection) => return json_rejection(rejection),
    };
    app_result(state.backend.mark_messages_read(body.id).await)
}

/// `DELETE /api/v1/app/messages`：清空全部消息。
pub(crate) async fn clear_messages(State(state): State<AppState>) -> Response {
    app_result(state.backend.clear_messages().await)
}

// ------------------------------------------------------------------
// 多家庭
// ------------------------------------------------------------------

#[derive(Debug, Deserialize)]
pub(crate) struct HomeNameBody {
    #[serde(default)]
    pub name: String,
}

#[derive(Debug, Deserialize)]
pub(crate) struct DeviceHomeBody {
    #[serde(default)]
    pub home_id: String,
}

fn validate_home_name(name: &str) -> Result<String, Response> {
    let name = name.trim();
    if name.is_empty() || name.chars().count() > 40 {
        return Err(ErrorBody::new("invalid", "家庭名称需为 1–40 个字符")
            .respond(StatusCode::UNPROCESSABLE_ENTITY));
    }
    if name.chars().any(|c| c.is_control()) {
        return Err(ErrorBody::new("invalid", "家庭名称不能包含控制字符")
            .respond(StatusCode::UNPROCESSABLE_ENTITY));
    }
    Ok(name.to_string())
}

/// `GET /api/v1/homes`：家庭列表与当前家庭。
pub(crate) async fn get_homes(State(state): State<AppState>) -> Response {
    match state.backend.homes().await {
        Ok(h) => Json(h).into_response(),
        Err(e) => app_error(e),
    }
}

/// `POST /api/v1/homes`：创建家庭。
pub(crate) async fn post_home(
    State(state): State<AppState>,
    payload: Result<Json<HomeNameBody>, JsonRejection>,
) -> Response {
    let Json(body) = match payload {
        Ok(json) => json,
        Err(rejection) => return json_rejection(rejection),
    };
    let name = match validate_home_name(&body.name) {
        Ok(n) => n,
        Err(resp) => return resp,
    };
    match state.backend.create_home(name).await {
        Ok(h) => Json(h).into_response(),
        Err(e) => app_error(e),
    }
}

/// `PUT /api/v1/homes/{id}`：家庭改名。
pub(crate) async fn put_home(
    State(state): State<AppState>,
    Path(id): Path<String>,
    payload: Result<Json<HomeNameBody>, JsonRejection>,
) -> Response {
    let Json(body) = match payload {
        Ok(json) => json,
        Err(rejection) => return json_rejection(rejection),
    };
    let name = match validate_home_name(&body.name) {
        Ok(n) => n,
        Err(resp) => return resp,
    };
    match state.backend.rename_home(&id, name).await {
        Ok(h) => Json(h).into_response(),
        Err(e) => app_error(e),
    }
}

/// `DELETE /api/v1/homes/{id}`：删除家庭（禁止删除最后一个）。
pub(crate) async fn delete_home(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Response {
    match state.backend.delete_home(&id).await {
        Ok(h) => Json(h).into_response(),
        Err(e) => app_error(e),
    }
}

/// `POST /api/v1/homes/{id}/select`：切换当前家庭。
pub(crate) async fn select_home(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Response {
    match state.backend.select_home(&id).await {
        Ok(h) => Json(h).into_response(),
        Err(e) => app_error(e),
    }
}

/// `PUT /api/v1/devices/{id}/home`：把设备移动到某家庭。
pub(crate) async fn put_device_home(
    State(state): State<AppState>,
    Path(id): Path<String>,
    payload: Result<Json<DeviceHomeBody>, JsonRejection>,
) -> Response {
    let Json(body) = match payload {
        Ok(json) => json,
        Err(rejection) => return json_rejection(rejection),
    };
    let home_id = body.home_id.trim().to_string();
    if home_id.is_empty() {
        return ErrorBody::new("invalid", "缺少 home_id").respond(StatusCode::UNPROCESSABLE_ENTITY);
    }
    match state.backend.set_device_home(&id, &home_id).await {
        Ok(device) => Json(device).into_response(),
        Err(e) => app_error(e),
    }
}

/// `/api/*` 下未匹配的路径：JSON 404（不落到静态资源的 index.html）。
pub(crate) async fn api_not_found(method: Method, uri: Uri) -> Response {
    ErrorBody::new(
        "not_found",
        format!("no API route for {method} {}", uri.path()),
    )
    .respond(StatusCode::NOT_FOUND)
}

/// 没有静态目录时的全局兜底：JSON 404。
pub(crate) async fn not_found(method: Method, uri: Uri) -> Response {
    ErrorBody::new("not_found", format!("no route for {method} {}", uri.path()))
        .respond(StatusCode::NOT_FOUND)
}

/// 已知路径、不支持的方法：JSON 405。
pub(crate) async fn method_not_allowed(method: Method, uri: Uri) -> Response {
    ErrorBody::new(
        "method_not_allowed",
        format!("method {method} is not allowed for {}", uri.path()),
    )
    .respond(StatusCode::METHOD_NOT_ALLOWED)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ack(ok: bool, code: AckCode) -> Ack {
        Ack {
            msg_id: "m".into(),
            device_id: "mijia:lamp".into(),
            ok,
            code,
            message: None,
            ts: 1,
        }
    }

    #[test]
    fn ack_status_mapping() {
        assert_eq!(ack_status(&ack(true, AckCode::Ok)), StatusCode::OK);
        assert_eq!(
            ack_status(&ack(false, AckCode::Invalid)),
            StatusCode::UNPROCESSABLE_ENTITY
        );
        assert_eq!(
            ack_status(&ack(false, AckCode::Unsupported)),
            StatusCode::UNPROCESSABLE_ENTITY
        );
        assert_eq!(
            ack_status(&ack(false, AckCode::Offline)),
            StatusCode::SERVICE_UNAVAILABLE
        );
        assert_eq!(
            ack_status(&ack(false, AckCode::NotConnected)),
            StatusCode::SERVICE_UNAVAILABLE
        );
        assert_eq!(
            ack_status(&ack(false, AckCode::Timeout)),
            StatusCode::GATEWAY_TIMEOUT
        );
        assert_eq!(
            ack_status(&ack(false, AckCode::AdapterError)),
            StatusCode::BAD_GATEWAY
        );
        assert_eq!(
            ack_status(&ack(false, AckCode::Ok)),
            StatusCode::INTERNAL_SERVER_ERROR
        );
        // ok=true 优先于 code。
        assert_eq!(ack_status(&ack(true, AckCode::Timeout)), StatusCode::OK);
    }
}
