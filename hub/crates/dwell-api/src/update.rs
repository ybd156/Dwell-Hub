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

/// 版本展示：新方案为 `年份.月日.当日第几次修改`（如 `2027.102.1` 表示 2027-01-02 当天第 1 次）；
/// 兼容旧版 Cargo semver（`2027.1.1+2` → `2027.01.01.2`）。
pub fn display_version(raw: &str) -> String {
    let (base, build) = match raw.split_once('+') {
        Some((b, m)) => (b, Some(m)),
        None => (raw, None),
    };
    let parts: Vec<&str> = base.split('.').collect();
    // 新方案：年.月日.次数，例如 2027.102.1 / 2027.1231.12。月日合并为一个整数段，天然满足 semver 三段式。
    if build.is_none()
        && parts.len() == 3
        && parts[0].len() == 4
        && parts.iter().all(|p| !p.is_empty() && p.chars().all(|c| c.is_ascii_digit()))
        && parts[1].parse::<u32>().map(|m| m >= 100).unwrap_or(false)
    {
        return raw.to_string();
    }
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

/// 内置更新线路。`auto` 会按顺序尝试镜像并回退官方；其余为固定线路。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct UpdateSource {
    pub id: String,
    pub name: String,
    pub note: String,
    /// `auto` / `official` / `mirror`
    pub kind: String,
}

/// 内置可选更新线路列表（与 dwelld 更新管理器中的路由表一一对应）。
pub fn update_sources() -> Vec<UpdateSource> {
    [
        ("auto", "智能选择（推荐）", "自动尝试可用线路，失败时切换下一条", "auto"),
        ("official", "GitHub 官方直连", "不经过第三方反代，适合可直连 GitHub 的网络", "official"),
        ("ghproxy_com", "gh-proxy.com 反代", "第三方 GitHub 加速线路，检查与下载都经它转发", "mirror"),
        ("ghproxy_org", "gh-proxy.org 反代", "第三方 GitHub 加速线路，检查与下载都经它转发", "mirror"),
        ("ghproxy_net", "ghproxy.net 反代（仅加速下载）", "检查更新走 GitHub 官方 API，安装包下载走 ghproxy.net", "mirror"),
    ]
    .into_iter()
    .map(|(id, name, note, kind)| UpdateSource {
        id: id.to_string(),
        name: name.to_string(),
        note: note.to_string(),
        kind: kind.to_string(),
    })
    .collect()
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
    /// 当前选择的更新线路 id（见 `sources`）。
    #[serde(default = "default_source_id")]
    pub source: String,
    /// 当前选择的更新线路显示名。
    #[serde(default)]
    pub source_name: String,
    /// 可选线路列表。
    #[serde(default = "update_sources")]
    pub sources: Vec<UpdateSource>,
    /// 最近一次成功使用的线路显示名（用于前端提示实际走了哪条线）。
    #[serde(default)]
    pub active_source: Option<String>,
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
    /// 当前安装阶段：downloading / verifying / extracting / installing / restarting（空闲为空）。
    #[serde(default)]
    pub stage: String,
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
    /// 安装方式：`binary` 直接替换程序与前端资源；`appcenter` 在飞牛 fnOS 上交给官方应用中心安装 fpk。
    #[serde(default = "default_install_mode")]
    pub install_mode: String,
}

fn default_install_mode() -> String {
    "binary".to_string()
}

fn default_source_id() -> String {
    "auto".to_string()
}

impl Default for UpdateStatus {
    fn default() -> Self {
        let sources = update_sources();
        let source = default_source_id();
        let source_name = sources
            .iter()
            .find(|s| s.id == source)
            .map(|s| s.name.clone())
            .unwrap_or_default();
        Self {
            current_version: current_version(),
            latest_version: None,
            available: false,
            auto_update: false,
            source,
            source_name,
            sources,
            active_source: None,
            repo: "ybd156/Dwell-Hub".to_string(),
            release_url: None,
            notes: None,
            published_at: None,
            checked_at_ms: None,
            downloading: false,
            stage: String::new(),
            downloaded_bytes: 0,
            total_bytes: 0,
            last_error: None,
            applied_version: None,
            restart_required: false,
            install_mode: default_install_mode(),
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
pub struct UpdateSettingsBody {
    pub auto_update: bool,
    /// 可选的更新线路 id；缺省时保持当前线路不变。
    #[serde(default)]
    pub source: Option<String>,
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
    match state.backend.save_update_settings(body.auto_update, body.source).await {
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
    use super::{display_version, update_sources};

    #[test]
    fn formats_date_version() {
        assert_eq!(display_version("2027.1.1+1"), "2027.01.01.1");
        assert_eq!(display_version("2027.12.31+12"), "2027.12.31.12");
        assert_eq!(display_version("2027.01.01.3"), "2027.01.01.3");
        assert_eq!(display_version("2027.102.1"), "2027.102.1");
        assert_eq!(display_version("2027.1231.12"), "2027.1231.12");
        assert_eq!(display_version("0.1.0"), "0.1.0");
    }

    #[test]
    fn builtin_sources_are_selectable_and_unique() {
        let list = update_sources();
        let ids: Vec<&str> = list.iter().map(|s| s.id.as_str()).collect();
        assert!(ids.contains(&"auto"));
        assert!(ids.contains(&"official"));
        assert!(ids.len() >= 4);
        for (i, id) in ids.iter().enumerate() {
            assert!(!ids[i + 1..].contains(id), "duplicate source id {id}");
        }
    }
}
