//! IPC 摄像头 REST 处理器（`/api/v1/cameras*`）。
//!
//! - `GET    /cameras`                 已接入摄像头列表
//! - `POST   /cameras`                 新增或更新（ONVIF / RTSP / GB28181）
//! - `DELETE /cameras/{id}`            删除
//! - `POST   /cameras/{id}/refresh`    重新探测
//! - `GET    /cameras/discover`        ONVIF WS-Discovery 局域网发现
//! - `GET    /cameras/{id}/snapshot`   抓图（image/jpeg 等）
//! - `POST   /cameras/{id}/ptz`        云台控制 `{"cmd":"up|down|left|right|zoomin|zoomout|stop|home"}`
//! - `GET    /cameras/{id}/live`       实时预览（HTTP 分块 fMP4：`ftyp+moov` 后接 `moof+mdat`，供浏览器 MSE 播放）；`?channel=` 选通道/子码流
//! - `GET    /cameras/gb`              内置国标 SIP 平台信息（设备往哪注册、谁已注册）
//! - `GET    /cameras/{id}/presets`    预置位列表（ONVIF PTZ）
//! - `POST   /cameras/{id}/presets`    保存预置位 `{"name":"门口"}`
//! - `POST   /cameras/{id}/presets/{token}/goto`  转到预置位
//! - `DELETE /cameras/{id}/presets/{token}`       删除预置位
//! - `POST   /cameras/{id}/recording`  开始/停止录像 `{"on":true,"channel":null}`
//! - `GET    /cameras/{id}/recordings` 录像片段列表
//! - `GET    /cameras/{id}/recordings/{segment}/file` 下载/播放录像（MP4）
//! - `GET    /cameras/{id}/talk`       语音对讲 WebSocket（客户端发二进制 G.711 μ-law 8kHz 帧，每帧 160 字节 = 20ms）

use std::time::Duration;

use axum::body::Body;
use axum::extract::rejection::JsonRejection;
use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::extract::{Path, Query, State};
use axum::http::{header, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use futures_util::{SinkExt, StreamExt};
use dwell_camera::{
    CameraConfig, CameraError, CameraEventKind, EventFilter, LiveMsg, LiveSubscription, Protocol, PtzCommand,
    RecordingFilter, TalkSession,
};
use serde::Deserialize;
use tokio::sync::broadcast::error::RecvError;

use crate::error::ErrorBody;
use crate::rest::AppState;

/// 摄像头错误 → HTTP：不存在 404，配置无效 422，能力不支持 501，其余（连接/鉴权/协议）502。
pub(crate) fn cam_error(err: CameraError) -> Response {
    let (code, status) = match &err {
        CameraError::NotFound(_) => ("not_found", StatusCode::NOT_FOUND),
        CameraError::Invalid(_) => ("invalid", StatusCode::UNPROCESSABLE_ENTITY),
        CameraError::Unsupported(_) => ("unsupported", StatusCode::NOT_IMPLEMENTED),
        CameraError::Connect(_) => ("unreachable", StatusCode::BAD_GATEWAY),
        CameraError::Auth(_) => ("auth_failed", StatusCode::BAD_GATEWAY),
        CameraError::Protocol(_) => ("protocol_error", StatusCode::BAD_GATEWAY),
        CameraError::Io(_) | CameraError::IoStr(_) => ("io_error", StatusCode::BAD_GATEWAY),
    };
    ErrorBody::new(code, err.to_string()).respond(status)
}

/// `GET /api/v1/cameras`
pub(crate) async fn list_cameras(State(state): State<AppState>) -> Response {
    match state.backend.cameras().await {
        Ok(list) => Json(list).into_response(),
        Err(e) => cam_error(e),
    }
}

/// `POST /api/v1/cameras`：新增或更新一台摄像头（id 留空则自动生成）。
pub(crate) async fn post_camera(
    State(state): State<AppState>,
    payload: Result<Json<CameraConfig>, JsonRejection>,
) -> Response {
    let Json(mut cfg) = match payload {
        Ok(j) => j,
        Err(rejection) => {
            return ErrorBody::new("invalid_json", rejection.body_text())
                .respond(StatusCode::BAD_REQUEST)
        }
    };
    if cfg.id.trim().is_empty() {
        let rand = uuid::Uuid::new_v4().simple().to_string();
        cfg.id = format!("cam-{}", &rand[..8]);
    }
    if cfg.id.chars().count() > 64 {
        return ErrorBody::new("invalid", "摄像头 id 不能超过 64 个字符")
            .respond(StatusCode::UNPROCESSABLE_ENTITY);
    }
    if cfg.protocol == Protocol::Gb28181 && cfg.gb.is_none() {
        return ErrorBody::new("invalid", "GB28181 缺少国标参数").respond(StatusCode::UNPROCESSABLE_ENTITY);
    }
    match state.backend.add_camera(cfg).await {
        // 配置已保存即算成功；暂时连不上时 online=false 且 last_error 给出原因
        Ok(info) => Json(info).into_response(),
        Err(e) => cam_error(e),
    }
}

/// `PATCH /api/v1/cameras/{id}/settings`：调整录像计划、保留策略与码流，不需要重传密码。
pub(crate) async fn patch_camera_settings(
    State(state): State<AppState>,
    Path(id): Path<String>,
    payload: Result<Json<dwell_camera::CameraSettingsPatch>, JsonRejection>,
) -> Response {
    let Json(patch) = match payload {
        Ok(j) => j,
        Err(rejection) => {
            return ErrorBody::new("invalid_json", rejection.body_text())
                .respond(StatusCode::BAD_REQUEST)
        }
    };
    match state.backend.update_camera_settings(&id, patch).await {
        Ok(info) => Json(info).into_response(),
        Err(e) => cam_error(e),
    }
}

/// `DELETE /api/v1/cameras/{id}`
pub(crate) async fn delete_camera(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Response {
    match state.backend.remove_camera(&id).await {
        Ok(()) => Json(serde_json::json!({ "ok": true })).into_response(),
        Err(e) => cam_error(e),
    }
}

/// `POST /api/v1/cameras/{id}/refresh`
pub(crate) async fn refresh_camera(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Response {
    match state.backend.refresh_camera(&id).await {
        Ok(info) => Json(info).into_response(),
        Err(e) => cam_error(e),
    }
}

#[derive(Debug, Deserialize)]
pub(crate) struct DiscoverQuery {
    #[serde(default)]
    pub timeout_ms: Option<u64>,
}

/// `GET /api/v1/cameras/discover?timeout_ms=3000`
pub(crate) async fn discover_cameras(
    State(state): State<AppState>,
    Query(q): Query<DiscoverQuery>,
) -> Response {
    let ms = q.timeout_ms.unwrap_or(3000).clamp(300, 8000);
    match state.backend.discover_cameras(ms).await {
        Ok(list) => Json(list).into_response(),
        Err(e) => cam_error(e),
    }
}

/// `GET /api/v1/cameras/gb`：内置国标平台信息。
pub(crate) async fn gb_info(State(state): State<AppState>) -> Response {
    match state.backend.camera_gb_info().await {
        Ok(info) => Json(info).into_response(),
        Err(e) => cam_error(e),
    }
}

fn sniff_image_type(data: &[u8]) -> &'static str {
    if data.starts_with(&[0xFF, 0xD8]) {
        "image/jpeg"
    } else if data.starts_with(&[0x89, b'P', b'N', b'G']) {
        "image/png"
    } else if data.starts_with(b"GIF8") {
        "image/gif"
    } else if data.starts_with(b"RIFF") && data.get(8..12) == Some(b"WEBP") {
        "image/webp"
    } else {
        "application/octet-stream"
    }
}

/// `GET /api/v1/cameras/{id}/snapshot`
pub(crate) async fn camera_snapshot(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Response {
    match state.backend.camera_snapshot(&id).await {
        Ok((ctype, data)) => {
            let ctype = if ctype.starts_with("image/") {
                ctype
            } else {
                sniff_image_type(&data).to_string()
            };
            (
                StatusCode::OK,
                [
                    (header::CONTENT_TYPE, ctype),
                    (header::CACHE_CONTROL, "no-store".to_string()),
                ],
                data,
            )
                .into_response()
        }
        Err(e) => cam_error(e),
    }
}

#[derive(Debug, Deserialize)]
pub(crate) struct PtzBody {
    pub cmd: String,
}

/// `POST /api/v1/cameras/{id}/ptz`
pub(crate) async fn camera_ptz(
    State(state): State<AppState>,
    Path(id): Path<String>,
    payload: Result<Json<PtzBody>, JsonRejection>,
) -> Response {
    let Json(body) = match payload {
        Ok(j) => j,
        Err(rejection) => {
            return ErrorBody::new("invalid_json", rejection.body_text())
                .respond(StatusCode::BAD_REQUEST)
        }
    };
    let cmd = match PtzCommand::parse(&body.cmd) {
        Ok(c) => c,
        Err(e) => return cam_error(e),
    };
    match state.backend.camera_ptz(&id, cmd).await {
        Ok(()) => Json(serde_json::json!({ "ok": true })).into_response(),
        Err(e) => cam_error(e),
    }
}

fn live_bytes(msg: &LiveMsg) -> Vec<u8> {
    match msg {
        LiveMsg::Init { data, .. } => data.clone(),
        LiveMsg::Fragment { data, .. } => data.clone(),
        LiveMsg::Bytes(data) => data.clone(),
    }
}

/// `GET /api/v1/cameras/{id}/live`：分块 fMP4 流。
///
/// 响应体是首尾相接的 ISO BMFF box：先 `ftyp+moov`（初始化段），随后每个访问单元一个
/// `moof+mdat`（以关键帧开头的片段）。浏览器用 MSE 逐段 `appendBuffer` 即可播放。
pub(crate) async fn camera_live(
    State(state): State<AppState>,
    Path(id): Path<String>,
    Query(q): Query<ChannelQuery>,
) -> Response {
    let channel = q.channel.as_deref().map(str::trim).filter(|c| !c.is_empty());
    let LiveSubscription { init, rx } = match state.backend.camera_live(&id, channel).await {
        Ok(s) => s,
        Err(e) => return cam_error(e),
    };
    let first: Vec<Vec<u8>> = init.iter().map(live_bytes).collect();
    let stream = futures_util::stream::unfold(
        (first, rx),
        |(mut pending, mut rx)| async move {
            if !pending.is_empty() {
                let chunk = pending.remove(0);
                return Some((Ok::<Vec<u8>, std::io::Error>(chunk), (pending, rx)));
            }
            loop {
                match rx.recv().await {
                    Ok(msg) => return Some((Ok(live_bytes(&msg)), (pending, rx))),
                    // 观看端太慢被广播丢弃：继续接下一段（片段自带关键帧，可独立解码）
                    Err(RecvError::Lagged(_)) => continue,
                    Err(RecvError::Closed) => return None,
                }
            }
        },
    );
    Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, "video/mp4")
        .header(header::CACHE_CONTROL, "no-store")
        .header("x-accel-buffering", "no")
        .body(Body::from_stream(stream))
        .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response())
}

#[derive(Debug, Deserialize)]
pub(crate) struct ChannelQuery {
    #[serde(default)]
    pub channel: Option<String>,
}

/// `GET /api/v1/cameras/{id}/presets`
pub(crate) async fn camera_presets(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Response {
    match state.backend.camera_presets(&id).await {
        Ok(presets) => Json(serde_json::json!({ "presets": presets })).into_response(),
        Err(e) => cam_error(e),
    }
}

#[derive(Debug, Deserialize)]
pub(crate) struct PresetBody {
    pub name: String,
}

/// `POST /api/v1/cameras/{id}/presets`：把当前朝向存为预置位。
pub(crate) async fn camera_save_preset(
    State(state): State<AppState>,
    Path(id): Path<String>,
    payload: Result<Json<PresetBody>, JsonRejection>,
) -> Response {
    let Json(body) = match payload {
        Ok(j) => j,
        Err(rejection) => {
            return ErrorBody::new("invalid_json", rejection.body_text())
                .respond(StatusCode::BAD_REQUEST)
        }
    };
    match state.backend.camera_save_preset(&id, &body.name).await {
        Ok(preset) => Json(preset).into_response(),
        Err(e) => cam_error(e),
    }
}

/// `POST /api/v1/cameras/{id}/presets/{token}/goto`
pub(crate) async fn camera_goto_preset(
    State(state): State<AppState>,
    Path((id, token)): Path<(String, String)>,
) -> Response {
    match state.backend.camera_goto_preset(&id, &token).await {
        Ok(()) => Json(serde_json::json!({ "ok": true })).into_response(),
        Err(e) => cam_error(e),
    }
}

/// `DELETE /api/v1/cameras/{id}/presets/{token}`
pub(crate) async fn camera_delete_preset(
    State(state): State<AppState>,
    Path((id, token)): Path<(String, String)>,
) -> Response {
    match state.backend.camera_delete_preset(&id, &token).await {
        Ok(()) => Json(serde_json::json!({ "ok": true })).into_response(),
        Err(e) => cam_error(e),
    }
}

#[derive(Debug, Deserialize)]
pub(crate) struct RecordingBody {
    pub on: bool,
    #[serde(default)]
    pub channel: Option<String>,
}

/// `POST /api/v1/cameras/{id}/recording`：开始 / 停止录像。
pub(crate) async fn camera_set_recording(
    State(state): State<AppState>,
    Path(id): Path<String>,
    payload: Result<Json<RecordingBody>, JsonRejection>,
) -> Response {
    let Json(body) = match payload {
        Ok(j) => j,
        Err(rejection) => {
            return ErrorBody::new("invalid_json", rejection.body_text())
                .respond(StatusCode::BAD_REQUEST)
        }
    };
    let channel = body.channel.as_deref().map(str::trim).filter(|c| !c.is_empty());
    match state.backend.camera_set_recording(&id, body.on, channel).await {
        Ok(info) => Json(info).into_response(),
        Err(e) => cam_error(e),
    }
}

/// `GET /api/v1/cameras/{id}/recordings`
pub(crate) async fn camera_recordings(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Response {
    match state.backend.camera_recordings(&id).await {
        Ok(list) => Json(serde_json::json!({ "recordings": list })).into_response(),
        Err(e) => cam_error(e),
    }
}

/// `GET /api/v1/cameras/{id}/recordings/{segment}/file`：录像片段（MP4，可直接在浏览器播放）。
pub(crate) async fn camera_recording_file(
    State(state): State<AppState>,
    Path((id, segment)): Path<(String, String)>,
) -> Response {
    match state.backend.camera_recording_file(&id, &segment).await {
        Ok(data) => (
            StatusCode::OK,
            [
                (header::CONTENT_TYPE, "video/mp4".to_string()),
                (header::CACHE_CONTROL, "no-store".to_string()),
                (
                    header::CONTENT_DISPOSITION,
                    format!("inline; filename=\"{}-{}.mp4\"", id.replace(['"', '/', '\\'], "_"), segment),
                ),
            ],
            data,
        )
            .into_response(),
        Err(e) => cam_error(e),
    }
}

/// `GET /api/v1/cameras/{id}/talk`：语音对讲 WebSocket。
///
/// - 客户端 → 服务端：二进制帧，G.711 μ-law 8kHz 单声道（每 160 字节 = 20ms 一帧；一帧可装多段）。
/// - 服务端 → 客户端：文本状态帧 `{"type":"talk","state":"active|closed|error","frames":n,"sent_ms":ms,"error":...}`。
pub(crate) async fn camera_talk(
    ws: WebSocketUpgrade,
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Response {
    let session = match state.backend.camera_start_talk(&id).await {
        Ok(s) => s,
        Err(e) => return cam_error(e),
    };
    ws.on_upgrade(move |socket| talk_socket(socket, session))
}

fn talk_status(session: &TalkSession, state: &str, frames: u64) -> String {
    serde_json::json!({
        "type": "talk",
        "state": state,
        "frames": frames,
        "sent_ms": frames * 20,
        "error": session.error(),
    })
    .to_string()
}

async fn talk_socket(socket: WebSocket, session: TalkSession) {
    let (mut sink, mut stream) = socket.split();
    let mut tick = tokio::time::interval(Duration::from_millis(250));
    let mut frames: u64 = 0;
    loop {
        tokio::select! {
            msg = stream.next() => match msg {
                Some(Ok(Message::Binary(data))) => {
                    if data.is_empty() {
                        continue;
                    }
                    for chunk in data.chunks(160) {
                        if session.send(chunk.to_vec()).await.is_err() {
                            let _ = sink.send(Message::Text(talk_status(&session, "error", frames).into())).await;
                            let _ = sink.send(Message::Close(None)).await;
                            return;
                        }
                        frames += 1;
                    }
                }
                Some(Ok(Message::Text(text))) => {
                    if text.as_str() == "ping" {
                        let _ = sink.send(Message::Text("pong".into())).await;
                    }
                }
                Some(Ok(Message::Close(_))) | None => break,
                Some(Err(_)) => break,
                _ => {}
            },
            _ = tick.tick() => {
                if session.is_finished() {
                    let _ = sink.send(Message::Text(talk_status(&session, "closed", frames).into())).await;
                    let _ = sink.send(Message::Close(None)).await;
                    return;
                }
                if sink.send(Message::Text(talk_status(&session, "active", frames).into())).await.is_err() {
                    break;
                }
            }
        }
    }
    // 连接关闭 → 释放会话，对讲任务发送 BYE 并退出
    drop(session);
}

// ====================================================================== 事件中心 / NVR

/// 事件列表查询参数：`?camera_id=&kind=motion&from=&to=&limit=`
#[derive(Debug, Default, Deserialize)]
pub(crate) struct EventQuery {
    camera_id: Option<String>,
    kind: Option<String>,
    /// 只返回结束时间（进行中按当前时间）不早于该毫秒时间戳的事件
    from: Option<i64>,
    /// 只返回开始时间不晚于该毫秒时间戳的事件
    to: Option<i64>,
    limit: Option<usize>,
}

/// 录像时间轴查询参数：`?camera_id=&channel=&from=&to=&limit=`
#[derive(Debug, Default, Deserialize)]
pub(crate) struct TimelineQuery {
    camera_id: Option<String>,
    channel: Option<String>,
    from: Option<i64>,
    to: Option<i64>,
    limit: Option<usize>,
}

fn non_empty(v: Option<String>) -> Option<String> {
    v.map(|s| s.trim().to_string()).filter(|s| !s.is_empty())
}

fn bad_request(msg: &str) -> Response {
    ErrorBody::new("invalid", msg.to_string()).respond(StatusCode::UNPROCESSABLE_ENTITY)
}

/// `GET /api/v1/events`：事件中心列表（移动侦测 / 报警事件，最新在前，含关联录像片段）。
pub(crate) async fn list_events(State(state): State<AppState>, Query(q): Query<EventQuery>) -> Response {
    let kind = match non_empty(q.kind).as_deref() {
        None | Some("all") => None,
        Some("motion") => Some(CameraEventKind::Motion),
        Some(other) => return bad_request(&format!("未知的事件类型 `{other}`")),
    };
    if let (Some(from), Some(to)) = (q.from, q.to) {
        if from > to {
            return bad_request("from 不能晚于 to");
        }
    }
    let filter = EventFilter {
        camera_id: non_empty(q.camera_id),
        kind,
        from: q.from,
        to: q.to,
        limit: Some(q.limit.unwrap_or(200).min(500)),
    };
    match state.backend.camera_events(filter).await {
        Ok(events) => Json(serde_json::json!({ "events": events })).into_response(),
        Err(e) => cam_error(e),
    }
}

/// `GET /api/v1/events/{id}/thumbnail`：事件快照图片。
pub(crate) async fn event_thumbnail(State(state): State<AppState>, Path(id): Path<String>) -> Response {
    match state.backend.camera_event_thumbnail(&id).await {
        Ok(data) => {
            let ctype = sniff_image_type(&data).to_string();
            (
                StatusCode::OK,
                [
                    (header::CONTENT_TYPE, ctype),
                    (header::CACHE_CONTROL, "private, max-age=86400".to_string()),
                ],
                data,
            )
                .into_response()
        }
        Err(e) => cam_error(e),
    }
}

/// `GET /api/v1/nvr`：NVR 总览（摄像头 / 通道、录像计划、存储用量、事件统计与最近事件）。
pub(crate) async fn nvr_overview(State(state): State<AppState>) -> Response {
    match state.backend.nvr_overview().await {
        Ok(ov) => Json(ov).into_response(),
        Err(e) => cam_error(e),
    }
}

/// `GET /api/v1/nvr/recordings`：NVR 统一时间轴（跨摄像头录像段，按开始时间倒序）。
pub(crate) async fn nvr_recordings(State(state): State<AppState>, Query(q): Query<TimelineQuery>) -> Response {
    if let (Some(from), Some(to)) = (q.from, q.to) {
        if from > to {
            return bad_request("from 不能晚于 to");
        }
    }
    let filter = RecordingFilter {
        camera_id: non_empty(q.camera_id),
        channel: non_empty(q.channel),
        from: q.from,
        to: q.to,
        limit: Some(q.limit.unwrap_or(300).min(1000)),
    };
    match state.backend.nvr_recordings(filter).await {
        Ok(list) => {
            let total = list.len();
            Json(serde_json::json!({ "recordings": list, "total": total, "generated_at": dwell_camera::now_ms() }))
                .into_response()
        }
        Err(e) => cam_error(e),
    }
}

/// `POST /api/v1/nvr/cleanup`：立即按录像计划执行一次保留清理，返回被清理的片段。
pub(crate) async fn nvr_cleanup(State(state): State<AppState>) -> Response {
    match state.backend.camera_cleanup().await {
        Ok(removed) => {
            let freed_bytes: u64 = removed.iter().map(|s| s.size_bytes).sum();
            Json(serde_json::json!({
                "removed": removed,
                "removed_count": removed.len(),
                "freed_bytes": freed_bytes,
            }))
            .into_response()
        }
        Err(e) => cam_error(e),
    }
}
