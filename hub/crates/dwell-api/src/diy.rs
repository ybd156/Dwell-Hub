//! ESP32 / ESP8266 自研设备 REST 处理器（`/api/v1/diy/devices*`）。
//!
//! - `GET    /api/v1/diy/devices`           已配对设备列表（不含 token）
//! - `POST   /api/v1/diy/devices`           探测并配对 `{name,host,port,token,room_name,kind,chip?,proto?,mqtt_topic?}`
//! - `DELETE /api/v1/diy/devices/{id}`      删除（`{id}` 可为 `esp32:<device_id>` 或 `<device_id>`）
//! - `POST   /api/v1/diy/devices/{id}/test` 立即探测（info + state），返回最新视图或具体失败原因

use axum::extract::rejection::JsonRejection;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::Json;
use dwell_diy::{DiyError, DiyPairRequest};

use crate::error::ErrorBody;
use crate::rest::AppState;

/// 自研设备错误 → HTTP：错误码与状态码由 `DiyError` 给出（404 / 422 / 502 / 503 / 504）。
pub(crate) fn diy_error(err: DiyError) -> Response {
    let status = StatusCode::from_u16(err.http_status()).unwrap_or(StatusCode::BAD_GATEWAY);
    ErrorBody::new(err.code(), err.to_string()).respond(status)
}

/// `GET /api/v1/diy/devices`
pub(crate) async fn list_diy_devices(State(state): State<AppState>) -> Response {
    match state.backend.diy_devices().await {
        Ok(list) => Json(list).into_response(),
        Err(e) => diy_error(e),
    }
}

/// `POST /api/v1/diy/devices`：探测并配对（失败不会保存任何配置）。
pub(crate) async fn post_diy_device(
    State(state): State<AppState>,
    payload: Result<Json<DiyPairRequest>, JsonRejection>,
) -> Response {
    let Json(req) = match payload {
        Ok(j) => j,
        Err(rejection) => {
            return ErrorBody::new("invalid_json", rejection.body_text())
                .respond(StatusCode::BAD_REQUEST)
        }
    };
    match state.backend.diy_pair(req).await {
        Ok(view) => (StatusCode::CREATED, Json(view)).into_response(),
        Err(e) => diy_error(e),
    }
}

/// `DELETE /api/v1/diy/devices/{id}`
pub(crate) async fn delete_diy_device(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Response {
    match state.backend.diy_remove(&id).await {
        Ok(()) => StatusCode::NO_CONTENT.into_response(),
        Err(e) => diy_error(e),
    }
}

/// `POST /api/v1/diy/devices/{id}/test`
pub(crate) async fn test_diy_device(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Response {
    match state.backend.diy_test(&id).await {
        Ok(view) => Json(view).into_response(),
        Err(e) => diy_error(e),
    }
}
