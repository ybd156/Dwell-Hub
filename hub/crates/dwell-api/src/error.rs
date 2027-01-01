//! 错误类型与统一 JSON 错误体。

use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::Json;
use serde::Serialize;

/// `serve` 的返回错误。
#[derive(Debug, thiserror::Error)]
pub enum ApiError {
    /// 监听、绑定或 HTTP 服务运行期的 I/O 错误。
    #[error("dwell-api I/O error: {0}")]
    Io(#[from] std::io::Error),
}

/// 统一错误体：`{"error":"<机器可读码>","message":"<人类可读说明>"}`。
#[derive(Debug, Clone, Serialize)]
pub struct ErrorBody {
    pub error: &'static str,
    pub message: String,
}

impl ErrorBody {
    pub(crate) fn new(error: &'static str, message: impl Into<String>) -> Self {
        Self {
            error,
            message: message.into(),
        }
    }

    pub(crate) fn respond(self, status: StatusCode) -> Response {
        (status, Json(self)).into_response()
    }
}
