//! 能源模块 REST 处理器（`/api/v1/energy*`）。
//!
//! - `GET    /api/v1/energy`           汇总（日 / 月序列、分种类合计、数据来源说明、`has_data`）
//! - `POST   /api/v1/energy/readings`  批量导入：JSON 数组或 CSV 文本（请求体即原文，最多 2 MiB）
//! - `DELETE /api/v1/energy`           清空全部读数
//!
//! 国网 / 南网 / 水电燃气没有面向个人的公开实时 API，本模块只接受真实的手工导入 / 本地计量读数，
//! 不生成任何估算或演示数据。

use axum::body::Bytes;
use axum::extract::State;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::Json;

use crate::error::ErrorBody;
use crate::rest::{app_error, AppState};

/// `GET /api/v1/energy`
pub(crate) async fn get_energy(State(state): State<AppState>) -> Response {
    match state.backend.energy_summary().await {
        Ok(summary) => Json(summary).into_response(),
        Err(e) => app_error(e),
    }
}

/// `POST /api/v1/energy/readings`：请求体为 JSON 数组（`[{ts,kind,value,unit,cost?}]`）或 CSV 文本。
pub(crate) async fn post_energy_readings(State(state): State<AppState>, body: Bytes) -> Response {
    let text = match String::from_utf8(body.to_vec()) {
        Ok(t) => t,
        Err(_) => {
            return ErrorBody::new("invalid_encoding", "导入内容必须是 UTF-8 文本（JSON 或 CSV）")
                .respond(StatusCode::BAD_REQUEST)
        }
    };
    match state.backend.energy_import(&text).await {
        Ok(result) => Json(result).into_response(),
        Err(e) => app_error(e),
    }
}

/// `DELETE /api/v1/energy`：清空全部读数。
pub(crate) async fn delete_energy(State(state): State<AppState>) -> Response {
    match state.backend.energy_clear().await {
        Ok(()) => StatusCode::NO_CONTENT.into_response(),
        Err(e) => app_error(e),
    }
}
