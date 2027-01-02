//! 远程访问（自托管反向中继）配置接口：`/api/v1/remote-access`。
//!
//! - `GET` 返回 [`RemoteAccessView`]：连接状态、relay 地址、hub_id、远程访问地址与最近错误。
//!   **绝不回显 token**，只返回 `token_set` 表示是否已保存。
//! - `PUT` 接收 [`RemoteAccessUpdate`]，保存后由后端热启动/停止出站长轮询。

use axum::extract::rejection::JsonRejection;
use axum::extract::State;
use axum::response::{IntoResponse, Response};
use axum::Json;

use crate::backend::RemoteAccessUpdate;
use crate::rest::{app_error, json_rejection, AppState};

/// `GET /api/v1/remote-access`
pub(crate) async fn get_remote_access(State(state): State<AppState>) -> Response {
    match state.backend.remote_access().await {
        Ok(view) => Json(view).into_response(),
        Err(e) => app_error(e),
    }
}

/// `PUT /api/v1/remote-access`
pub(crate) async fn put_remote_access(
    State(state): State<AppState>,
    payload: Result<Json<RemoteAccessUpdate>, JsonRejection>,
) -> Response {
    let Json(body) = match payload {
        Ok(json) => json,
        Err(rejection) => return json_rejection(rejection),
    };
    match state.backend.set_remote_access(body).await {
        Ok(view) => Json(view).into_response(),
        Err(e) => app_error(e),
    }
}
