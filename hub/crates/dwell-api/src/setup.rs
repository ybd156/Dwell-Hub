//! 首次配置引导接口：环境检查、家庭信息、完成标记。

use axum::extract::rejection::JsonRejection;
use axum::extract::State;
use axum::response::{IntoResponse, Response};
use axum::Json;
use dwell_core::registry::HomeInfo;
use serde::{Deserialize, Serialize};

use crate::rest::{app_error, json_rejection, AppState};

/// `GET /api/v1/setup` 返回的引导状态。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct SetupStatus {
    /// 是否应展示首次配置引导。
    pub needs_setup: bool,
    /// 是否已完成过引导。
    pub completed: bool,
    /// 是否运行在模拟家居（`--sim`）模式。
    pub simulated: bool,
    /// 中枢版本号。
    pub version: String,
    /// 当前家庭信息（名称、时区）。
    pub home: HomeInfo,
    /// 已接入设备数。
    pub devices: usize,
    /// 已绑定生态账号数。
    pub accounts: usize,
    /// 已配置摄像头数。
    pub cameras: usize,
    /// 当前自动更新开关。
    pub auto_update: bool,
    /// 运行平台：`fnos`（飞牛 OS 原生应用）或 `standalone`。
    pub platform: String,
    /// 数据目录（SQLite / 密钥 / 录像 / 更新缓存）。
    pub data_dir: Option<String>,
}

impl Default for SetupStatus {
    fn default() -> Self {
        Self {
            needs_setup: false,
            completed: true,
            simulated: false,
            version: crate::update::current_version(),
            home: HomeInfo::default(),
            devices: 0,
            accounts: 0,
            cameras: 0,
            auto_update: false,
            platform: "standalone".to_string(),
            data_dir: None,
        }
    }
}

/// `POST /api/v1/setup/complete` 请求体；字段缺省表示保持原值。
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct SetupCompleteRequest {
    #[serde(default)]
    pub home_name: Option<String>,
    #[serde(default)]
    pub timezone: Option<String>,
    #[serde(default)]
    pub auto_update: Option<bool>,
}

pub(crate) async fn get_setup(State(state): State<AppState>) -> Response {
    match state.backend.setup_status().await {
        Ok(s) => Json(s).into_response(),
        Err(e) => app_error(e),
    }
}

pub(crate) async fn complete_setup(
    State(state): State<AppState>,
    payload: Result<Json<SetupCompleteRequest>, JsonRejection>,
) -> Response {
    let Json(body) = match payload {
        Ok(json) => json,
        Err(rejection) => return json_rejection(rejection),
    };
    match state.backend.complete_setup(body).await {
        Ok(s) => Json(s).into_response(),
        Err(e) => app_error(e),
    }
}
