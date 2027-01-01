//! 在线更新与版本说明接口。
//!
//! 真正的网络检查、下载与替换由 `dwelld` 的更新管理器完成；这里只定义
//! 与前端共享的数据结构、`HubBackend` 默认实现所需的类型，以及 HTTP 处理器。

use axum::extract::State;
use axum::response::{IntoResponse, Response};
use axum::Json;
use serde::{Deserialize, Serialize};

use crate::rest::{app_error, AppState};

/// 内置更新日志（仓库根 `CHANGELOG.md`），随二进制一起发布。
pub const CHANGELOG: &str = include_str!("../../../../CHANGELOG.md");

/// 把 Cargo 的 semver 版本（不能带前导零，如 `2027.1.1.1`）格式化为展示用的
/// `年份.月份.日.第几次修改`（如 `2027.01.01.1`）。
pub fn display_version(raw: &str) -> String {
    // semver 的构建元数据（`+第几次修改`）承载修订序号；例如 `2027.1.1+2` → `2027.01.01.2`。
    let (base, build) = match raw.split_once('+') {
        Some((b, m)) => (b, Some(m)),
        None => (raw, None),
    };
    let parts: Vec<&str> = base.split('.').collect();
    if parts.len() == 3 && parts[0].len() == 4 && parts.iter().all(|p| p.chars().all(|c| c.is_ascii_digit())) {
        let mut out: Vec<String> = parts.iter().map(|p| format!("{p:0>2}")).collect();
        out.push(build.unwrap_or("0").to_string());
        out.join(".")
    } else if parts.len() == 4 && build.is_none() && parts[0].len() == 4 && parts.iter().all(|p| p.chars().all(|c| c.is_ascii_digit())) {
        parts
            .iter()
            .enumerate()
            .map(|(i, p)| if i < 3 { format!("{p:0>2}") } else { p.to_string() })
            .collect::<Vec<_>>()
            .join(".")
    } else {
        raw.to_string()
    }
}

/// 当前运行版本（展示格式）。
pub fn current_version() -> String {
    display_version(env!("CARGO_PKG_VERSION"))
}

/// 更新状态快照。字段全部可序列化，前端按需渲染。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct UpdateStatus {
    /// 当前运行版本（`年份.月份.日.第几次修改`）。
    pub current_version: String,
    /// 最近一次检查得到的最新版本。
    pub latest_version: Option<String>,
    /// 是否有比当前更新的版本可安装。
    pub available: bool,
    /// 是否开启自动更新（发现新版本自动下载并应用）。
    pub auto_update: bool,
    /// 更新源仓库（`owner/name`）。
    pub repo: String,
    /// 最新版本的 Release 页面。
    pub release_url: Option<String>,
    /// 最新版本的说明（来自 CHANGELOG / Release notes，Markdown）。
    pub notes: Option<String>,
    /// 最新版本发布时间（RFC3339）。
    pub published_at: Option<String>,
    /// 最近一次检查完成时间（Unix 毫秒）。
    pub checked_at_ms: Option<i64>,
    /// 是否正在下载。
    pub downloading: bool,
    /// 已下载字节数。
    pub downloaded_bytes: u64,
    /// 更新包总字节数（未知为 0）。
    pub total_bytes: u64,
    /// 最近一次检查或安装的错误。
    pub last_error: Option<String>,
    /// 最近一次成功应用的版本（等待重启时非空）。
    pub applied_version: Option<String>,
    /// 是否已替换文件、需要重启生效。
    pub restart_required: bool,
}

impl Default for UpdateStatus {
    fn default() -> Self {
        Self {
            current_version: current_version(),
            latest_version: None,
            available: false,
            auto_update: false,
            repo: "ybd156/Dwell-Hub".to_string(),
            release_url: None,
            notes: None,
            published_at: None,
            checked_at_ms: None,
            downloading: false,
            downloaded_bytes: 0,
            total_bytes: 0,
            last_error: None,
            applied_version: None,
            restart_required: false,
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
pub struct UpdateSettingsBody {
    pub auto_update: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct ChangelogView {
    pub current_version: String,
    pub changelog: String,
}

pub(crate) async fn get_update(State(state): State<AppState>) -> Response {
    match state.backend.update_status().await {
        Ok(s) => Json(s).into_response(),
        Err(e) => app_error(e),
    }
}

pub(crate) async fn check_update(State(state): State<AppState>) -> Response {
    match state.backend.check_update().await {
        Ok(s) => Json(s).into_response(),
        Err(e) => app_error(e),
    }
}

pub(crate) async fn apply_update(State(state): State<AppState>) -> Response {
    match state.backend.apply_update().await {
        Ok(s) => Json(s).into_response(),
        Err(e) => app_error(e),
    }
}

pub(crate) async fn put_update_settings(
    State(state): State<AppState>,
    payload: Result<Json<UpdateSettingsBody>, axum::extract::rejection::JsonRejection>,
) -> Response {
    let Json(body) = match payload {
        Ok(json) => json,
        Err(rejection) => return crate::rest::json_rejection(rejection),
    };
    match state.backend.save_update_settings(body.auto_update).await {
        Ok(s) => Json(s).into_response(),
        Err(e) => app_error(e),
    }
}

pub(crate) async fn get_changelog() -> Response {
    Json(ChangelogView {
        current_version: current_version(),
        changelog: CHANGELOG.to_string(),
    })
    .into_response()
}

#[cfg(test)]
mod tests {
    use super::display_version;

    #[test]
    fn formats_date_version() {
        assert_eq!(display_version("2027.1.1+1"), "2027.01.01.1");
        assert_eq!(display_version("2027.12.31+12"), "2027.12.31.12");
        assert_eq!(display_version("2027.01.01.3"), "2027.01.01.3");
        assert_eq!(display_version("0.1.0"), "0.1.0");
    }
}
