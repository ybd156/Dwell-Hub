//! 在线更新管理器：检查 GitHub Releases、校验并替换程序与前端资源、请求重启。
//!
//! 更新包约定（由 `scripts/release.sh` 生成）：
//! - `dwell-hub-<version>-linux-x86_64.tar.gz`：包含 `dwelld` 与 `www/`（前端静态资源）
//! - 同名 `.sha256`：十六进制 SHA-256 与文件名
//!
//! 校验不通过绝不替换文件。替换完成后：受监管进程（fnOS `cmd/main` 设置
//! `DWELL_SUPERVISED=1`）以退出码 75 请求守护脚本重启；独立运行时自行拉起新进程。

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use dwell_api::UpdateStatus;
use sha2::{Digest, Sha256};
use tokio::sync::Mutex as AsyncMutex;
use tracing::{info, warn};

const USER_AGENT: &str = concat!("DwellHub/", env!("CARGO_PKG_VERSION"));
const RESTART_EXIT_CODE: i32 = 75;

/// 一条更新线路。前缀为空表示直连官方；非空时把完整的 GitHub 地址拼在前缀后交给反代转发。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Route {
    id: &'static str,
    name: &'static str,
    api_prefix: &'static str,
    file_prefix: &'static str,
    raw_prefix: &'static str,
}

const ROUTE_OFFICIAL: Route = Route {
    id: "official",
    name: "GitHub 官方",
    api_prefix: "",
    file_prefix: "",
    raw_prefix: "",
};
const ROUTE_GH_PROXY_COM: Route = Route {
    id: "ghproxy_com",
    name: "gh-proxy.com",
    api_prefix: "https://gh-proxy.com/",
    file_prefix: "https://gh-proxy.com/",
    raw_prefix: "https://gh-proxy.com/",
};
const ROUTE_GH_PROXY_ORG: Route = Route {
    id: "ghproxy_org",
    name: "gh-proxy.org",
    api_prefix: "https://gh-proxy.org/",
    file_prefix: "https://gh-proxy.org/",
    raw_prefix: "https://gh-proxy.org/",
};
const ROUTE_GH_PROXY_NET: Route = Route {
    id: "ghproxy_net",
    name: "ghproxy.net",
    api_prefix: "",
    file_prefix: "https://ghproxy.net/",
    raw_prefix: "https://ghproxy.net/",
};

impl Route {
    fn api(&self, url: &str) -> String {
        join_prefix(self.api_prefix, url)
    }
    fn file(&self, url: &str) -> String {
        join_prefix(self.file_prefix, url)
    }
    fn raw(&self, url: &str) -> String {
        join_prefix(self.raw_prefix, url)
    }
}

fn join_prefix(prefix: &str, url: &str) -> String {
    if prefix.is_empty() {
        url.to_string()
    } else {
        format!("{prefix}{url}")
    }
}

fn route_by_id(id: &str) -> Option<Route> {
    match id {
        "official" => Some(ROUTE_OFFICIAL),
        "ghproxy_com" => Some(ROUTE_GH_PROXY_COM),
        "ghproxy_org" => Some(ROUTE_GH_PROXY_ORG),
        "ghproxy_net" => Some(ROUTE_GH_PROXY_NET),
        _ => None,
    }
}

/// 检查更新时尝试的线路顺序。自动模式优先国内反代，全部失败再回退官方。
fn check_routes(source: &str) -> Vec<Route> {
    match source {
        "auto" => vec![ROUTE_GH_PROXY_ORG, ROUTE_GH_PROXY_COM, ROUTE_OFFICIAL],
        "official" => vec![ROUTE_OFFICIAL],
        "ghproxy_com" => vec![ROUTE_GH_PROXY_COM],
        "ghproxy_org" => vec![ROUTE_GH_PROXY_ORG],
        // ghproxy.net 不转发 GitHub API：检查版本走官方 API，下载走它的文件加速。
        "ghproxy_net" => vec![ROUTE_GH_PROXY_NET],
        _ => vec![ROUTE_GH_PROXY_ORG, ROUTE_GH_PROXY_COM, ROUTE_OFFICIAL],
    }
}

/// 下载安装包时尝试的线路顺序。自动模式先走上次检查成功的线路，再依次尝试其它反代与官方。
fn download_routes(source: &str, active_id: Option<&str>) -> Vec<Route> {
    let mut out: Vec<Route> = Vec::new();
    let mut push = |r: Route| {
        if !out.iter().any(|x| x.id == r.id) {
            out.push(r);
        }
    };
    if source == "auto" {
        if let Some(r) = active_id.and_then(route_by_id) {
            if r.id != "official" {
                push(r);
            }
        }
        push(ROUTE_GH_PROXY_ORG);
        push(ROUTE_GH_PROXY_COM);
        push(ROUTE_GH_PROXY_NET);
        push(ROUTE_OFFICIAL);
    } else if let Some(r) = route_by_id(source) {
        push(r);
    } else {
        push(ROUTE_GH_PROXY_ORG);
        push(ROUTE_GH_PROXY_COM);
        push(ROUTE_OFFICIAL);
    }
    out
}

fn source_name(id: &str) -> String {
    dwell_api::update_sources()
        .into_iter()
        .find(|s| s.id == id)
        .map(|s| s.name)
        .unwrap_or_else(|| "智能选择（推荐）".to_string())
}

/// 把 reqwest 的错误转成面向用户的短句，不暴露内部 API 地址。
fn friendly_net_error(action: &str, e: &reqwest::Error) -> String {
    if e.is_timeout() {
        format!("{action}超时")
    } else if e.is_connect() {
        format!("{action}失败：无法连接线路")
    } else if e.is_decode() {
        format!("{action}失败：响应无法解析")
    } else {
        format!("{action}失败：网络异常")
    }
}

struct Inner {
    status: UpdateStatus,
    asset_url: Option<String>,
    sha_url: Option<String>,
    asset_name: Option<String>,
    /// fnOS 官方应用包（.fpk）及校验文件；仅在发布资产中存在时填写。
    fpk_url: Option<String>,
    fpk_sha_url: Option<String>,
    fpk_name: Option<String>,
    /// `appcenter`：由飞牛应用中心安装 fpk；`binary`：直接替换二进制与静态资源。
    install_mode: &'static str,
    active_source_id: Option<String>,
}

pub struct UpdateManager {
    http: reqwest::Client,
    repo: String,
    data_dir: PathBuf,
    static_dir: Option<PathBuf>,
    inner: Mutex<Inner>,
    apply_lock: AsyncMutex<()>,
    restarting: AtomicBool,
}

impl UpdateManager {
    pub fn new(
        data_dir: PathBuf,
        static_dir: Option<PathBuf>,
        auto_update: bool,
        source: Option<String>,
    ) -> Arc<Self> {
        let repo = std::env::var("DWELL_UPDATE_REPO")
            .ok()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| "ybd156/Dwell-Hub".to_string());
        let http = reqwest::Client::builder()
            .user_agent(USER_AGENT)
            .timeout(Duration::from_secs(20))
            .connect_timeout(Duration::from_secs(10))
            .build()
            .unwrap_or_else(|_| reqwest::Client::new());
        let mut status = UpdateStatus::default();
        status.auto_update = auto_update;
        status.repo = repo.clone();
        let on_fnos = std::env::var("DWELL_PLATFORM").map(|v| v == "fnos").unwrap_or(false)
            || std::env::var("DWELL_FNOS_MANIFEST").map(|v| !v.trim().is_empty()).unwrap_or(false)
            || Path::new("/var/apps/dwellhub/manifest").is_file();
        let install_mode: &'static str = if on_fnos { "appcenter" } else { "binary" };
        status.install_mode = install_mode.to_string();
        let valid = source
            .as_deref()
            .filter(|id| dwell_api::update_sources().iter().any(|s| s.id == *id))
            .unwrap_or("auto")
            .to_string();
        status.source_name = source_name(&valid);
        status.source = valid;
        Arc::new(Self {
            http,
            repo,
            data_dir,
            static_dir,
            inner: Mutex::new(Inner {
                status,
                asset_url: None,
                sha_url: None,
                asset_name: None,
                fpk_url: None,
                fpk_sha_url: None,
                fpk_name: None,
                install_mode,
                active_source_id: None,
            }),
            apply_lock: AsyncMutex::new(()),
            restarting: AtomicBool::new(false),
        })
    }

    pub fn status(&self) -> UpdateStatus {
        self.inner.lock().unwrap().status.clone()
    }

    pub fn auto_update(&self) -> bool {
        self.inner.lock().unwrap().status.auto_update
    }

    pub fn set_auto_update(&self, enabled: bool) {
        self.inner.lock().unwrap().status.auto_update = enabled;
    }

    pub fn source(&self) -> String {
        self.inner.lock().unwrap().status.source.clone()
    }

    /// 切换更新线路。未知线路返回错误，由 HTTP 层转成 422。
    pub fn set_source(&self, id: &str) -> Result<(), String> {
        let id = id.trim();
        if !dwell_api::update_sources().iter().any(|s| s.id == id) {
            return Err(format!("未知的更新线路：{id}"));
        }
        let mut g = self.inner.lock().unwrap();
        g.status.source = id.to_string();
        g.status.source_name = source_name(id);
        g.status.last_error = None;
        g.active_source_id = None;
        g.status.active_source = None;
        Ok(())
    }

    fn set_error(&self, message: String) {
        let mut g = self.inner.lock().unwrap();
        g.status.last_error = Some(message);
        g.status.checked_at_ms = Some(dwell_core::now_ms());
    }

    /// 联网检查最新版本；按线路顺序尝试，全部失败只记录在 `last_error`，不返回 Err。
    pub async fn check(&self) -> UpdateStatus {
        let source = self.source();
        let routes = check_routes(&source);
        let mut errors: Vec<String> = Vec::new();
        for route in &routes {
            match self.check_via_api(route).await {
                Ok(Some(st)) => return st,
                Ok(None) => return self.status(),
                Err(e) => errors.push(format!("{}：{}", route.name, e)),
            }
        }
        // GitHub API 限流或反代不转发 API 时，改走网页版 `releases/latest` 的跳转地址。
        for route in &routes {
            if let Some(st) = self.check_via_web(route).await {
                return st;
            }
        }
        let detail = if errors.is_empty() {
            "没有可用线路".to_string()
        } else {
            errors.join("；")
        };
        self.set_error(format!("检查更新失败：所有线路均不可用（{detail}）"));
        self.status()
    }

    /// 通过一条线路的 GitHub API 读取最新 Release。
    /// `Ok(None)` 表示官方 API 明确返回 404（仓库没有 Release），属于确定结果而非线路故障。
    async fn check_via_api(&self, route: &Route) -> Result<Option<UpdateStatus>, String> {
        let url = route.api(&format!(
            "https://api.github.com/repos/{}/releases/latest",
            self.repo
        ));
        let resp = self
            .http
            .get(&url)
            .header("Accept", "application/vnd.github+json")
            .send()
            .await
            .map_err(|e| friendly_net_error("连接更新线路", &e))?;
        let code = resp.status();
        if code == reqwest::StatusCode::NOT_FOUND {
            if route.api_prefix.is_empty() {
                let mut g = self.inner.lock().unwrap();
                g.status.checked_at_ms = Some(dwell_core::now_ms());
                g.status.latest_version = None;
                g.status.available = false;
                g.status.notes = None;
                g.status.release_url = None;
                g.status.last_error = None;
                g.active_source_id = Some(route.id.to_string());
                g.status.active_source = Some(route.name.to_string());
                g.asset_url = None;
                g.sha_url = None;
                g.asset_name = None;
                g.fpk_url = None;
                g.fpk_sha_url = None;
                g.fpk_name = None;
                return Ok(None);
            }
            return Err("HTTP 404".to_string());
        }
        if !code.is_success() {
            return Err(format!("HTTP {code}"));
        }
        let body: serde_json::Value = resp
            .json()
            .await
            .map_err(|_| "响应无法解析".to_string())?;
        let tag = body.get("tag_name").and_then(|v| v.as_str()).unwrap_or("");
        let latest = tag.trim_start_matches(['v', 'V']).trim().to_string();
        if latest.is_empty() {
            return Err("更新源未给出 tag_name".to_string());
        }
        let current = dwell_api::current_version();
        let available = compare_versions(&latest, &current) == std::cmp::Ordering::Greater;
        let notes = body
            .get("body")
            .and_then(|v| v.as_str())
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());
        let release_url = body.get("html_url").and_then(|v| v.as_str()).map(String::from);
        let published_at = body
            .get("published_at")
            .and_then(|v| v.as_str())
            .map(String::from);
        let mut asset_url = None;
        let mut sha_url = None;
        let mut asset_name = None;
        let mut fpk_url = None;
        let mut fpk_sha_url = None;
        let mut fpk_name = None;
        if let Some(assets) = body.get("assets").and_then(|v| v.as_array()) {
            let sha_for = |name: &str| -> Option<String> {
                let sha_name = format!("{name}.sha256");
                assets.iter().find_map(|s| {
                    let n = s.get("name").and_then(|v| v.as_str())?;
                    if n == sha_name {
                        s.get("browser_download_url")
                            .and_then(|v| v.as_str())
                            .map(String::from)
                    } else {
                        None
                    }
                })
            };
            for a in assets {
                let name = a.get("name").and_then(|v| v.as_str()).unwrap_or("");
                if asset_url.is_none() && name.starts_with("dwell-hub-") && name.ends_with("-linux-x86_64.tar.gz") {
                    if let Some(u) = a.get("browser_download_url").and_then(|v| v.as_str()) {
                        asset_url = Some(u.to_string());
                        asset_name = Some(name.to_string());
                        sha_url = sha_for(name);
                    }
                }
                if fpk_url.is_none() && name.starts_with("dwellhub_") && name.ends_with("_x86.fpk") {
                    if let Some(u) = a.get("browser_download_url").and_then(|v| v.as_str()) {
                        fpk_url = Some(u.to_string());
                        fpk_name = Some(name.to_string());
                        fpk_sha_url = sha_for(name);
                    }
                }
            }
        }
        let mut g = self.inner.lock().unwrap();
        g.status.checked_at_ms = Some(dwell_core::now_ms());
        g.status.latest_version = Some(latest);
        g.status.available = available;
        g.status.notes = notes;
        g.status.release_url = release_url;
        g.status.published_at = published_at;
        g.status.last_error = None;
        g.status.downloaded_bytes = 0;
        g.status.total_bytes = 0;
        g.status.downloading = false;
        g.active_source_id = Some(route.id.to_string());
        g.status.active_source = Some(route.name.to_string());
        g.asset_url = asset_url;
        g.sha_url = sha_url;
        g.asset_name = asset_name;
        g.fpk_url = fpk_url;
        g.fpk_sha_url = fpk_sha_url;
        g.fpk_name = fpk_name;
        Ok(Some(g.status.clone()))
    }

    /// 不依赖 GitHub API 的兜底检查：`/releases/latest` 会 302 到 `/releases/tag/<tag>`。
    async fn check_via_web(&self, route: &Route) -> Option<UpdateStatus> {
        let latest_url = route.file(&format!(
            "https://github.com/{}/releases/latest",
            self.repo
        ));
        let resp = self.http.get(&latest_url).send().await.ok()?;
        if !resp.status().is_success() {
            return None;
        }
        let final_url = resp.url().to_string();
        let tag = final_url
            .rsplit('/')
            .next()?
            .split(['?', '#'])
            .next()?
            .trim()
            .to_string();
        let latest = tag.trim_start_matches(['v', 'V']).trim().to_string();
        if latest.is_empty() || !latest.chars().next().is_some_and(|c| c.is_ascii_digit()) {
            return None;
        }
        let current = dwell_api::current_version();
        let available = compare_versions(&latest, &current) == std::cmp::Ordering::Greater;
        let notes = self.fetch_changelog_section(route, &tag, &latest).await;
        let asset_name = format!("dwell-hub-{latest}-linux-x86_64.tar.gz");
        let base = format!("https://github.com/{}/releases/download/{tag}", self.repo);
        let mut g = self.inner.lock().unwrap();
        g.status.checked_at_ms = Some(dwell_core::now_ms());
        g.status.latest_version = Some(latest);
        g.status.available = available;
        g.status.notes = notes;
        g.status.release_url = Some(format!(
            "https://github.com/{}/releases/tag/{tag}",
            self.repo
        ));
        g.status.published_at = None;
        g.status.last_error = None;
        g.status.downloaded_bytes = 0;
        g.status.total_bytes = 0;
        g.status.downloading = false;
        g.active_source_id = Some(route.id.to_string());
        g.status.active_source = Some(route.name.to_string());
        g.asset_url = Some(format!("{base}/{asset_name}"));
        g.sha_url = Some(format!("{base}/{asset_name}.sha256"));
        g.asset_name = Some(asset_name);
        g.fpk_url = None;
        g.fpk_sha_url = None;
        g.fpk_name = None;
        Some(g.status.clone())
    }

    async fn fetch_changelog_section(
        &self,
        route: &Route,
        tag: &str,
        version: &str,
    ) -> Option<String> {
        // 首选仓库原始 CHANGELOG（与内置更新记录同源）。
        let raw_url = route.raw(&format!(
            "https://raw.githubusercontent.com/{}/{tag}/CHANGELOG.md",
            self.repo
        ));
        if let Ok(resp) = self
            .http
            .get(&raw_url)
            .timeout(Duration::from_secs(15))
            .send()
            .await
        {
            if resp.status().is_success() {
                if let Ok(text) = resp.text().await {
                    let header = format!("## [{version}]");
                    if let Some(start) = text.find(&header) {
                        let rest = &text[start..];
                        if let Some(nl) = rest.find('\n') {
                            let body = &rest[nl + 1..];
                            let end = body.find("\n## [").unwrap_or(body.len());
                            let section = body[..end].trim();
                            if !section.is_empty() {
                                return Some(section.to_string());
                            }
                        }
                    }
                }
            }
        }
        // 某些线路访问不到 raw.githubusercontent.com，改从 Release 页面提取正文。
        self.fetch_release_notes_html(route, tag).await
    }

    async fn fetch_release_notes_html(&self, route: &Route, tag: &str) -> Option<String> {
        let url = route.file(&format!(
            "https://github.com/{}/releases/tag/{tag}",
            self.repo
        ));
        let html = self
            .http
            .get(&url)
            .timeout(Duration::from_secs(15))
            .send()
            .await
            .ok()?
            .text()
            .await
            .ok()?;
        let marker = "data-test-selector=\"body-content\"";
        let at = html.find(marker)?;
        let start = html[at..].find('>')? + at + 1;
        let tail = &html[start..];
        let end = tail.find("</div>")?;
        let text = html_to_text(&tail[..end]);
        let text = text.trim();
        if text.is_empty() { None } else { Some(text.to_string()) }
    }

    /// 下载、校验并替换程序与前端资源；随后安排重启。
    pub async fn apply(self: &Arc<Self>) -> Result<UpdateStatus, String> {
        let _guard = self.apply_lock.lock().await;
        {
            let g = self.inner.lock().unwrap();
            if g.status.restart_required {
                return Ok(g.status.clone());
            }
        }
        if self.inner.lock().unwrap().asset_url.is_none() {
            self.check().await;
        }
        let (asset_url, sha_url, asset_name, version, use_appcenter) = {
            let g = self.inner.lock().unwrap();
            let appcenter = g.install_mode == "appcenter" && g.fpk_url.is_some();
            if appcenter {
                (
                    g.fpk_url.clone(),
                    g.fpk_sha_url.clone(),
                    g.fpk_name.clone(),
                    g.status.latest_version.clone(),
                    true,
                )
            } else {
                (
                    g.asset_url.clone(),
                    g.sha_url.clone(),
                    g.asset_name.clone(),
                    g.status.latest_version.clone(),
                    false,
                )
            }
        };
        let (Some(asset_url), Some(asset_name), Some(version)) = (asset_url, asset_name, version) else {
            return Err("当前没有可安装的新版本，请先检查更新".to_string());
        };
        if use_appcenter && sha_url.is_none() {
            return Err("fnOS 应用包缺少 SHA-256 校验文件，已拒绝安装".to_string());
        }
        if !self.inner.lock().unwrap().status.available {
            return Err("当前已是最新版本".to_string());
        }
        let Some(sha_url) = sha_url else {
            return Err("更新包缺少 SHA-256 校验文件，已拒绝安装".to_string());
        };

        let updates_dir = self.data_dir.join("updates");
        if let Err(e) = tokio::fs::create_dir_all(&updates_dir).await {
            return Err(format!("无法创建更新目录 {}：{e}", updates_dir.display()));
        }
        {
            let mut g = self.inner.lock().unwrap();
            g.status.downloading = true;
            g.status.stage = "downloading".into();
            g.status.last_error = None;
            g.status.downloaded_bytes = 0;
            g.status.total_bytes = 0;
        }

        // 下载更新包：按线路顺序尝试，自动模式优先上次检查成功的线路。
        let (source, active_id) = {
            let g = self.inner.lock().unwrap();
            (g.status.source.clone(), g.active_source_id.clone())
        };
        let routes = download_routes(&source, active_id.as_deref());
        let (bytes, used) = match self
            .download_with_routes(&asset_url, &routes, "下载更新包")
            .await
        {
            Ok(v) => v,
            Err(e) => {
                self.finish_download(false, 0, 0);
                self.set_error(e.clone());
                return Err(e);
            }
        };
        {
            let mut g = self.inner.lock().unwrap();
            g.status.active_source = Some(used.name.to_string());
            g.active_source_id = Some(used.id.to_string());
        }
        let pkg_path = updates_dir.join(&asset_name);
        if let Err(e) = tokio::fs::write(&pkg_path, &bytes).await {
            self.finish_download(false, 0, 0);
            let msg = format!("写入更新包失败：{e}");
            self.set_error(msg.clone());
            return Err(msg);
        }
        {
            let mut g = self.inner.lock().unwrap();
            g.status.total_bytes = bytes.len() as u64;
            g.status.downloaded_bytes = bytes.len() as u64;
            g.status.stage = "verifying".into();
        }
        // 下载并校验 SHA-256
        let mut sha_routes = vec![used];
        for r in &routes {
            if r.id != used.id {
                sha_routes.push(*r);
            }
        }
        let sha_text = match self
            .download_with_routes(&sha_url, &sha_routes, "下载校验文件")
            .await
        {
            Ok((b, _)) => String::from_utf8_lossy(&b).to_string(),
            Err(e) => {
                self.finish_download(false, 0, 0);
                self.set_error(e.clone());
                return Err(e);
            }
        };
        let expected = sha_text
            .split_whitespace()
            .next()
            .unwrap_or("")
            .to_ascii_lowercase();
        let actual = hex::encode(Sha256::digest(&bytes));
        if expected.len() != 64 || expected != actual {
            let msg = format!("更新包 SHA-256 校验失败（期望 {expected}，实际 {actual}），已拒绝安装");
            self.finish_download(false, 0, 0);
            self.set_error(msg.clone());
            return Err(msg);
        }
        info!(version = %version, sha256 = %actual, "更新包下载并校验通过");
        if use_appcenter {
            // 飞牛 fnOS 官方流程：把校验通过的 fpk 交给应用中心命令行安装/升级。
            // 关键：appcenter-cli 返回不等于安装完成。必须等到已安装 manifest 的版本
            // 变成目标版本再重启；否则旧进程会被重新拉起，自动更新又下载一遍，形成死循环。
            self.inner.lock().unwrap().status.stage = "installing".into();
            let pending_file = updates_dir.join("fnos-install-pending.txt");
            let _ = tokio::fs::write(&pending_file, format!("{version}\n{}\n", now_millis())).await;
            let mut official_note;
            let mut installed = false;
            match install_fnos_fpk(&pkg_path).await {
                Ok(out) => {
                    official_note = if out.is_empty() {
                        "appcenter-cli 无输出".to_string()
                    } else {
                        format!("appcenter-cli 输出：{out}")
                    };
                    // 轮询等待应用中心真正把新版本落到安装目录（最多 30 秒）。
                    for i in 0..(FNOS_INSTALL_WAIT_SECS * 2) {
                        if fnos_installed_version_matches(&version).await {
                            installed = true;
                            break;
                        }
                        if i == 0 {
                            info!(version = %version, "appcenter-cli 已返回，等待应用中心完成安装");
                        }
                        tokio::time::sleep(Duration::from_millis(500)).await;
                    }
                    if !installed {
                        official_note = format!(
                            "飞牛应用中心命令已返回，但 {} 秒内安装目录的 manifest 版本仍未变成 {}（{}）",
                            FNOS_INSTALL_WAIT_SECS,
                            fnos_manifest_version(&version).unwrap_or_else(|| version.clone()),
                            official_note
                        );
                    }
                }
                Err(e) => {
                    official_note = format!("调用飞牛应用中心安装 fpk 失败：{e}");
                }
            }
            if installed {
                let _ = tokio::fs::remove_file(&pending_file).await;
                info!(version = %version, "fnOS 应用中心已完成 fpk 安装，准备重启");
                let exe = std::env::current_exe().unwrap_or_else(|_| PathBuf::from("dwelld"));
                let status = {
                    let mut g = self.inner.lock().unwrap();
                    g.status.downloading = false;
                    g.status.stage = "restarting".into();
                    g.status.available = false;
                    g.status.applied_version = Some(version.clone());
                    g.status.restart_required = true;
                    g.status.last_error = None;
                    g.status.clone()
                };
                // 文件已确认替换为新版本；如果应用中心没有结束旧进程，这里拉起新程序接管。
                if let Err(e) = self.schedule_restart(exe) {
                    let msg = format!("飞牛应用中心已安装新版本，但自动重启失败：{e}");
                    self.finish_download(false, 0, 0);
                    self.set_error(msg.clone());
                    return Err(msg);
                }
                return Ok(status);
            }
            // 官方命令行在部分 fnOS 版本/权限组合下会卡住或安装不落地。
            // 已经下载并校验过 fpk，这里直接按应用包内容自更新兜底，保证不会永远停在「交给应用中心」。
            warn!(version = %version, reason = %official_note, "飞牛应用中心安装未确认，改用应用内自更新兜底");
            let _ = tokio::fs::remove_file(&pending_file).await;
            let exe = match self.apply_fnos_fallback(&pkg_path, &version, &updates_dir).await {
                Ok(exe) => exe,
                Err(e) => {
                    let msg = format!(
                        "{}；应用内自更新兜底也失败：{}",
                        official_note, e
                    );
                    self.finish_download(false, 0, 0);
                    self.set_error(msg.clone());
                    return Err(msg);
                }
            };
            info!(version = %version, exe = %exe.display(), "应用内自更新兜底完成，准备重启");
            let status = {
                let mut g = self.inner.lock().unwrap();
                g.status.downloading = false;
                g.status.stage = "restarting".into();
                g.status.available = false;
                g.status.applied_version = Some(version.clone());
                g.status.restart_required = true;
                g.status.last_error = None;
                g.status.clone()
            };
            if let Err(e) = self.schedule_restart(exe) {
                let msg = format!("新版本已安装，但自动重启失败：{e}");
                self.finish_download(false, 0, 0);
                self.set_error(msg.clone());
                return Err(msg);
            }
            return Ok(status);
        }
        self.inner.lock().unwrap().status.stage = "extracting".into();

        // 解包到数据目录内的暂存区
        let staging = updates_dir.join(format!("staging-{version}"));
        let _ = tokio::fs::remove_dir_all(&staging).await;
        if let Err(e) = tokio::fs::create_dir_all(&staging).await {
            let msg = format!("创建暂存目录失败：{e}");
            self.finish_download(false, 0, 0);
            self.set_error(msg.clone());
            return Err(msg);
        }
        let pkg_for_tar = pkg_path.clone();
        let staging_for_tar = staging.clone();
        let tar_result = tokio::task::spawn_blocking(move || {
            std::process::Command::new("tar")
                .arg("-xzf")
                .arg(&pkg_for_tar)
                .arg("-C")
                .arg(&staging_for_tar)
                .output()
        })
        .await;
        match tar_result {
            Ok(Ok(out)) if out.status.success() => {}
            Ok(Ok(out)) => {
                let msg = format!(
                    "解包更新包失败：{}",
                    String::from_utf8_lossy(&out.stderr).trim()
                );
                self.finish_download(false, 0, 0);
                self.set_error(msg.clone());
                return Err(msg);
            }
            Ok(Err(e)) => {
                let msg = format!("无法执行 tar：{e}");
                self.finish_download(false, 0, 0);
                self.set_error(msg.clone());
                return Err(msg);
            }
            Err(e) => {
                let msg = format!("解包任务失败：{e}");
                self.finish_download(false, 0, 0);
                self.set_error(msg.clone());
                return Err(msg);
            }
        }
        let new_bin = staging.join("dwelld");
        let new_www = staging.join("www");
        if !new_bin.is_file() {
            let msg = "更新包内容不完整：缺少 dwelld".to_string();
            self.finish_download(false, 0, 0);
            self.set_error(msg.clone());
            return Err(msg);
        }
        self.inner.lock().unwrap().status.stage = "installing".into();

        // 替换前端资源（先备后换，失败回滚）
        if new_www.is_dir() {
            if let Some(static_dir) = self.static_dir.clone() {
                if let Err(e) = replace_dir(&new_www, &static_dir, &updates_dir).await {
                    let msg = format!("替换前端资源失败：{e}");
                    self.finish_download(false, 0, 0);
                    self.set_error(msg.clone());
                    return Err(msg);
                }
            }
        }

        // 替换可执行文件
        let current_exe = match std::env::current_exe() {
            Ok(p) => p,
            Err(e) => {
                let msg = format!("无法定位当前程序路径：{e}");
                self.finish_download(false, 0, 0);
                self.set_error(msg.clone());
                return Err(msg);
            }
        };
        if let Err(e) = replace_file(&new_bin, &current_exe).await {
            let msg = format!("替换程序文件失败：{e}");
            self.finish_download(false, 0, 0);
            self.set_error(msg.clone());
            return Err(msg);
        }
        info!(version = %version, exe = %current_exe.display(), "更新已安装，准备重启生效");
        self.update_fnos_manifest(&version).await;

        let status = {
            let mut g = self.inner.lock().unwrap();
            g.status.downloading = false;
            g.status.stage = "restarting".into();
            g.status.available = false;
            g.status.applied_version = Some(version.clone());
            g.status.restart_required = true;
            g.status.last_error = None;
            g.status.clone()
        };
        // 注意：替换后 /proc/self/exe 会指向被改名的 dwelld.old（旧程序），
        // 必须把替换前记录的目标路径传下去，独立运行时才能拉起新程序。
        if let Err(e) = self.schedule_restart(current_exe) {
            let msg = format!("新版本已安装，但自动重启失败：{e}");
            self.finish_download(false, 0, 0);
            self.set_error(msg.clone());
            return Err(msg);
        }
        Ok(status)
    }

    /// fnOS 兜底自更新：从已校验的 fpk 内解出 app.tgz，替换前端目录、可执行文件并同步 manifest。
    /// 仅在官方 `appcenter-cli` 超时或安装未落地时使用；返回替换前记录的目标可执行文件路径。
    async fn apply_fnos_fallback(
        &self,
        pkg: &Path,
        version: &str,
        updates_dir: &Path,
    ) -> Result<PathBuf, String> {
        let staging = updates_dir.join(format!("staging-fnos-{version}"));
        let _ = tokio::fs::remove_dir_all(&staging).await;
        let outer = staging.join("outer");
        let app = staging.join("app");
        tokio::fs::create_dir_all(&outer).await.map_err(|e| format!("创建暂存目录失败：{e}"))?;
        tokio::fs::create_dir_all(&app).await.map_err(|e| format!("创建暂存目录失败：{e}"))?;
        let pkg = pkg.to_path_buf();
        let outer_for_tar = outer.clone();
        let app_for_tar = app.clone();
        tokio::task::spawn_blocking(move || -> Result<(), String> {
            let out = std::process::Command::new("tar")
                .arg("-xzf").arg(&pkg).arg("-C").arg(&outer_for_tar)
                .output().map_err(|e| format!("无法执行 tar：{e}"))?;
            if !out.status.success() {
                return Err(format!("解包 fpk 失败：{}", String::from_utf8_lossy(&out.stderr).trim()));
            }
            let inner = outer_for_tar.join("app.tgz");
            if !inner.is_file() {
                return Err("fpk 内容不完整：缺少 app.tgz".to_string());
            }
            let out = std::process::Command::new("tar")
                .arg("-xzf").arg(&inner).arg("-C").arg(&app_for_tar)
                .output().map_err(|e| format!("无法执行 tar：{e}"))?;
            if !out.status.success() {
                return Err(format!("解包 app.tgz 失败：{}", String::from_utf8_lossy(&out.stderr).trim()));
            }
            Ok(())
        })
        .await
        .map_err(|e| format!("解包任务失败：{e}"))??;
        let new_bin = app.join("bin/dwelld");
        let new_www = app.join("www");
        if !new_bin.is_file() {
            return Err("更新包内容不完整：缺少 bin/dwelld".to_string());
        }
        if let Some(static_dir) = self.static_dir.clone() {
            if new_www.is_dir() {
                let parent = static_dir.parent().ok_or_else(|| "无法确定前端目录的父目录".to_string())?.to_path_buf();
                let stamp = now_millis();
                let fresh = parent.join(format!(".www-new-{stamp}"));
                let backup = parent.join(format!(".www-old-{stamp}"));
                let src = new_www.clone();
                let dst = fresh.clone();
                tokio::task::spawn_blocking(move || copy_dir_all(&src, &dst))
                    .await.map_err(|e| format!("复制前端任务失败：{e}"))?
                    .map_err(|e| format!("复制新前端失败：{e}"))?;
                let had_old = static_dir.exists();
                if had_old {
                    tokio::fs::rename(&static_dir, &backup).await.map_err(|e| format!("备份旧前端失败：{e}"))?;
                }
                if let Err(e) = tokio::fs::rename(&fresh, &static_dir).await {
                    if had_old { let _ = tokio::fs::rename(&backup, &static_dir).await; }
                    let _ = tokio::fs::remove_dir_all(&fresh).await;
                    return Err(format!("替换前端目录失败：{e}"));
                }
                if had_old { let _ = tokio::fs::remove_dir_all(&backup).await; }
            }
        }
        let current_exe = std::env::current_exe().map_err(|e| format!("无法定位当前程序路径：{e}"))?;
        let current_exe = sanitize_exe_path(current_exe);
        let tmp_bin = current_exe.with_file_name(format!(".dwelld-new-{}", std::process::id()));
        tokio::fs::copy(&new_bin, &tmp_bin).await.map_err(|e| format!("复制新程序失败：{e}"))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            tokio::fs::set_permissions(&tmp_bin, std::fs::Permissions::from_mode(0o755))
                .await.map_err(|e| format!("设置程序权限失败：{e}"))?;
        }
        if let Err(e) = tokio::fs::rename(&tmp_bin, &current_exe).await {
            let _ = tokio::fs::remove_file(&tmp_bin).await;
            return Err(format!("替换程序文件失败：{e}"));
        }
        self.update_fnos_manifest(version).await;
        let _ = tokio::fs::remove_dir_all(&staging).await;
        Ok(current_exe)
    }

    /// 依次尝试各线路下载同一个 GitHub 资源；返回内容与实际成功的线路。
    async fn download_with_routes(
        &self,
        url: &str,
        routes: &[Route],
        what: &str,
    ) -> Result<(Vec<u8>, Route), String> {
        let mut errors: Vec<String> = Vec::new();
        for route in routes {
            match self.download_once(&route.file(url)).await {
                Ok(bytes) => return Ok((bytes, *route)),
                Err(e) => errors.push(format!("{}：{}", route.name, e)),
            }
        }
        Err(format!(
            "{what}失败：所有线路均不可用（{}）",
            errors.join("；")
        ))
    }

    async fn download_once(&self, url: &str) -> Result<Vec<u8>, String> {
        // 分两段限时：等响应头最多 20 秒，响应体按块读取、每块最多等 30 秒。
        // 这样某条反代能连上却一直不吐数据时，会尽快回退到下一条线路，而不是等到整体超时。
        let send = self.http.get(url).timeout(Duration::from_secs(600)).send();
        let resp = match tokio::time::timeout(Duration::from_secs(20), send).await {
            Ok(Ok(r)) => r,
            Ok(Err(e)) => return Err(friendly_net_error("下载", &e)),
            Err(_) => return Err("下载超时：线路长时间没有响应".to_string()),
        };
        if !resp.status().is_success() {
            return Err(format!("下载失败：HTTP {}", resp.status()));
        }
        if let Some(len) = resp.content_length() {
            self.inner.lock().unwrap().status.total_bytes = len;
        }
        let mut resp = resp;
        let mut out: Vec<u8> = Vec::new();
        loop {
            match tokio::time::timeout(Duration::from_secs(30), resp.chunk()).await {
                Ok(Ok(Some(chunk))) => {
                    out.extend_from_slice(&chunk);
                    let mut g = self.inner.lock().unwrap();
                    g.status.downloaded_bytes = out.len() as u64;
                }
                Ok(Ok(None)) => break,
                Ok(Err(e)) => return Err(friendly_net_error("下载中断", &e)),
                Err(_) => return Err("下载超时：线路长时间没有数据".to_string()),
            }
        }
        Ok(out)
    }

    fn finish_download(&self, ok: bool, downloaded: u64, total: u64) {
        let mut g = self.inner.lock().unwrap();
        g.status.downloading = false;
        if !ok {
            g.status.stage.clear();
        }
        g.status.downloaded_bytes = downloaded;
        g.status.total_bytes = total;
        if !ok {
            // 保留 last_error（由调用方随后写入）
        }
    }

    /// fnOS 应用中心读取应用根目录的 `manifest` 里的 `version`。自更新替换二进制后同步改写它，
    /// 否则应用中心仍显示安装时的旧版本（独立部署找不到 manifest 时静默跳过）。
    async fn update_fnos_manifest(&self, display: &str) {
        let Some(fnos_version) = fnos_manifest_version(display) else { return };
        let candidates = fnos_manifest_candidates();
        let desc = "家庭局域网内的智能家居中枢：接入小米米家、格力、美的设备与 ONVIF / RTSP / GB28181 摄像头，提供场景自动化、安防消息和在线更新。";
        let mut updated = 0usize;
        for path in candidates {
            let Ok(text) = tokio::fs::read_to_string(&path).await else { continue };
            let mut out = String::with_capacity(text.len() + 64);
            let mut changed = false;
            for line in text.lines() {
                let trimmed = line.trim_start();
                if trimmed.starts_with("version") && trimmed.contains('=') {
                    out.push_str(&format!("version = {fnos_version}\n"));
                    changed = true;
                } else if trimmed.starts_with("desc") && trimmed.contains('=') {
                    out.push_str(&format!("desc = {desc}\n"));
                    changed = true;
                } else if trimmed.starts_with("changelog") && trimmed.contains('=') {
                    out.push_str(&format!("changelog = {fnos_version} 在线更新\n"));
                    changed = true;
                } else {
                    out.push_str(line);
                    out.push('\n');
                }
            }
            if !changed {
                continue;
            }
            match tokio::fs::write(&path, out).await {
                Ok(()) => {
                    updated += 1;
                    info!(path = %path.display(), version = %fnos_version, "已同步 fnOS 应用元数据");
                }
                Err(e) => warn!(path = %path.display(), error = %e, "同步 fnOS 应用元数据失败（可能无写权限）"),
            }
        }
        if updated == 0 {
            warn!("未能更新任何 fnOS 应用 manifest：应用中心里的版本与介绍可能仍显示旧值");
        }
    }

    fn schedule_restart(self: &Arc<Self>, exe: std::path::PathBuf) -> Result<(), String> {
        if self.restarting.swap(true, Ordering::SeqCst) {
            return Ok(());
        }
        // Linux 上可执行文件被应用中心替换（unlink 后重建）后，/proc/self/exe 会带 " (deleted)" 后缀。
        // 必须去掉后缀，否则新进程会去启动一个不存在的路径，旧进程继续活着并反复触发自动更新。
        let exe = sanitize_exe_path(exe);
        if !exe.is_file() {
            self.restarting.store(false, Ordering::SeqCst);
            return Err(format!("找不到可执行文件 {}", exe.display()));
        }
        let me = Arc::clone(self);
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(1500)).await;
            if std::env::var("DWELL_SUPERVISED").ok().as_deref() == Some("1") {
                info!("更新完成，退出码 {RESTART_EXIT_CODE} 交由守护脚本重启");
                std::process::exit(RESTART_EXIT_CODE);
            }
            // exe 是替换前记录的目标程序路径（新程序已写到这里）；
            // 不要用 current_exe()：旧进程的可执行文件已被改名为 .old，会重新拉起旧版本。
            let args: Vec<String> = std::env::args().skip(1).collect();
            // 新进程先等旧进程退出并释放监听端口，避免 "Address in use" 后退出。
            match std::process::Command::new(&exe)
                .args(&args)
                .env("DWELL_RESTART_GRACE_MS", "1200")
                .spawn()
            {
                Ok(child) => {
                    info!(pid = child.id(), exe = %exe.display(), "更新完成，已拉起新进程并退出旧进程");
                    std::process::exit(0);
                }
                Err(e) => {
                    warn!(error = %e, exe = %exe.display(), "拉起新进程失败，请手动重启 dwelld");
                    me.restarting.store(false, Ordering::SeqCst);
                    let msg = format!("新版本已安装，但自动重启失败：{e}；请手动重启应用");
                    let mut g = me.inner.lock().unwrap();
                    g.status.stage.clear();
                    g.status.last_error = Some(msg);
                }
            }
        });
        Ok(())
    }
}

/// 调用飞牛官方 `appcenter-cli install-fpk <路径>` 安装或升级应用包。
const FNOS_INSTALL_WAIT_SECS: u64 = 30;

/// 去掉 Linux `/proc/self/exe` 在可执行文件被替换后附加的 ` (deleted)` 后缀。
fn sanitize_exe_path(exe: PathBuf) -> PathBuf {
    let raw = exe.to_string_lossy();
    let cleaned = raw.strip_suffix(" (deleted)").unwrap_or(&raw);
    PathBuf::from(cleaned)
}

/// 注意：不能用 `Command::output()`。应用中心命令可能派生后台子进程并继承标准输出/错误管道，
/// `output()` 会一直等到管道 EOF，表现为界面永远停在“正在交给飞牛应用中心安装新版本”。
/// 这里把输出重定向到日志文件，只等待直接子进程退出，并给命令本身设置超时。
async fn install_fnos_fpk(pkg: &Path) -> Result<String, String> {
    use std::process::Stdio;
    let cli = std::env::var("DWELL_APPCENTER_CLI")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .or_else(|| {
            ["/usr/trim/bin/appcenter-cli", "/usr/local/bin/appcenter-cli", "/usr/bin/appcenter-cli"]
                .into_iter()
                .find(|p| Path::new(p).is_file())
                .map(String::from)
        })
        .unwrap_or_else(|| "appcenter-cli".to_string());
    let log_path = pkg.parent().unwrap_or_else(|| Path::new(".")).join("fnos-install.log");
    let log = std::fs::OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(true)
        .open(&log_path)
        .map_err(|e| format!("无法创建安装日志 {}：{e}", log_path.display()))?;
    let log_err = log.try_clone().map_err(|e| format!("无法复制安装日志句柄：{e}"))?;
    let pkg_path = pkg.to_path_buf();
    let cli_for_log = cli.clone();
    let mut cmd = std::process::Command::new(&cli);
    cmd.arg("install-fpk")
        .arg(&pkg_path)
        .stdin(Stdio::null())
        .stdout(Stdio::from(log))
        .stderr(Stdio::from(log_err));
    let mut child = cmd
        .spawn()
        .map_err(|e| format!("无法执行 {cli_for_log}：{e}"))?;
    let pid = child.id();
    let wait = tokio::task::spawn_blocking(move || child.wait());
    let status = match tokio::time::timeout(Duration::from_secs(30), wait).await {
        Ok(Ok(Ok(status))) => status,
        Ok(Ok(Err(e))) => return Err(format!("等待 {cli_for_log} 退出失败：{e}")),
        Ok(Err(e)) => return Err(format!("安装任务异常：{e}")),
        Err(_) => {
            let _ = std::process::Command::new("kill")
                .arg("-9")
                .arg(pid.to_string())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status();
            return Err(format!(
                "{cli_for_log} install-fpk 运行超过 30 秒仍未退出；安装日志见 {}",
                log_path.display()
            ));
        }
    };
    let text = std::fs::read_to_string(&log_path).unwrap_or_default();
    let tail: String = text.chars().rev().take(400).collect::<Vec<_>>().into_iter().rev().collect();
    let short = tail.trim();
    if status.success() {
        if !short.is_empty() {
            info!(cli = %cli_for_log, output = %short, "appcenter-cli 输出");
        }
        Ok(short.to_string())
    } else {
        Err(format!(
            "appcenter-cli 退出码 {}：{}",
            status.code().map(|c| c.to_string()).unwrap_or_else(|| "未知".into()),
            if short.is_empty() { "（无输出）" } else { short }
        ))
    }
}

/// 比较 `年份.月份.日.第几次修改`（也兼容普通数字版本）：a>b 返回 Greater。
pub fn now_millis() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

fn compare_versions(a: &str, b: &str) -> std::cmp::Ordering {
    let parse = |s: &str| -> Vec<u64> {
        s.trim_start_matches(['v', 'V'])
            .split(['.', '-', '+'])
            .map(|p| p.trim().parse::<u64>().unwrap_or(0))
            .collect()
    };
    let (va, vb) = (parse(a), parse(b));
    let n = va.len().max(vb.len());
    for i in 0..n {
        let x = va.get(i).copied().unwrap_or(0);
        let y = vb.get(i).copied().unwrap_or(0);
        if x != y {
            return x.cmp(&y);
        }
    }
    std::cmp::Ordering::Equal
}

async fn replace_file(new_bin: &Path, target: &Path) -> Result<(), String> {
    let parent = target.parent().ok_or_else(|| "目标程序没有父目录".to_string())?;
    let staged = parent.join(format!(".{}.new", target.file_name().and_then(|n| n.to_str()).unwrap_or("dwelld")));
    let backup = target.with_extension("old");
    let bytes = tokio::fs::read(new_bin).await.map_err(|e| e.to_string())?;
    tokio::fs::write(&staged, &bytes).await.map_err(|e| e.to_string())?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        tokio::fs::set_permissions(&staged, std::fs::Permissions::from_mode(0o755))
            .await
            .map_err(|e| e.to_string())?;
    }
    let _ = tokio::fs::remove_file(&backup).await;
    tokio::fs::rename(target, &backup).await.map_err(|e| e.to_string())?;
    if let Err(e) = tokio::fs::rename(&staged, target).await {
        let _ = tokio::fs::rename(&backup, target).await;
        return Err(e.to_string());
    }
    Ok(())
}

/// fnOS 已安装应用 manifest 的候选路径。
fn fnos_manifest_candidates() -> Vec<PathBuf> {
    let mut candidates: Vec<PathBuf> = Vec::new();
    let mut push_unique = |p: PathBuf| {
        if !p.as_os_str().is_empty() && !candidates.contains(&p) {
            candidates.push(p);
        }
    };
    if let Ok(p) = std::env::var("DWELL_FNOS_MANIFEST") {
        if !p.trim().is_empty() {
            push_unique(PathBuf::from(p));
        }
    }
    if let Ok(dest) = std::env::var("TRIM_APPDEST") {
        let dest = PathBuf::from(dest);
        if let Some(app_root) = dest.parent() {
            push_unique(app_root.join("manifest"));
            push_unique(app_root.join("app").join("manifest"));
            push_unique(app_root.join("target").join("manifest"));
        }
        push_unique(dest.join("manifest"));
    }
    push_unique(PathBuf::from("/var/apps/dwellhub/manifest"));
    push_unique(PathBuf::from("/var/apps/dwellhub/target/manifest"));
    candidates
}

/// 已安装 manifest 的 version 是否已经变成目标版本（应用中心安装完成后才会变）。
async fn fnos_installed_version_matches(display: &str) -> bool {
    let Some(want) = fnos_manifest_version(display) else { return false };
    for path in fnos_manifest_candidates() {
        let Ok(text) = tokio::fs::read_to_string(&path).await else { continue };
        for line in text.lines() {
            let trimmed = line.trim();
            if let Some(v) = trimmed.strip_prefix("version") {
                if let Some(v) = v.trim_start().strip_prefix('=') {
                    if v.trim() == want {
                        return true;
                    }
                }
            }
        }
    }
    false
}

/// 把展示版本 `2027.01.01.9` 转成 fnOS manifest 的 `20270101.9`（8 位日期 + 当日序号）。
fn fnos_manifest_version(display: &str) -> Option<String> {
    let parts: Vec<&str> = display.split('.').collect();
    if parts.is_empty() || parts[0].len() != 4 {
        return None;
    }
    if !parts.iter().all(|p| !p.is_empty() && p.chars().all(|c| c.is_ascii_digit())) {
        return None;
    }
    // 新方案本身就是三段整数（2027.102.1），fnOS manifest 直接使用同一字符串。
    if parts.len() == 3 {
        let mdd: u32 = parts[1].parse().ok()?;
        let month = mdd / 100;
        let day = mdd % 100;
        if !(1..=12).contains(&month) || !(1..=31).contains(&day) {
            return None;
        }
        return Some(display.to_string());
    }
    // 兼容旧版四段展示（2027.01.01.9）→ 20270101.9。
    if parts.len() != 4 {
        return None;
    }
    let month: u32 = parts[1].parse().ok()?;
    let day: u32 = parts[2].parse().ok()?;
    if !(1..=12).contains(&month) || !(1..=31).contains(&day) {
        return None;
    }
    let build: u64 = parts[3].parse().ok()?;
    Some(format!("{}{:02}{:02}.{}", parts[0], month, day, build))
}

fn copy_dir_all(src: &Path, dst: &Path) -> std::io::Result<()> {
    std::fs::create_dir_all(dst)?;
    for entry in std::fs::read_dir(src)? {
        let entry = entry?;
        let ty = entry.file_type()?;
        let to = dst.join(entry.file_name());
        if ty.is_dir() {
            copy_dir_all(&entry.path(), &to)?;
        } else {
            std::fs::copy(entry.path(), &to)?;
        }
    }
    Ok(())
}

async fn replace_dir(new_dir: &Path, target: &Path, work: &Path) -> Result<(), String> {
    let backup = work.join(format!(
        "www-old-{}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0)
    ));
    let had_old = target.exists();
    if had_old {
        tokio::fs::rename(target, &backup).await.map_err(|e| e.to_string())?;
    }
    if let Err(e) = tokio::fs::rename(new_dir, target).await {
        if had_old {
            let _ = tokio::fs::rename(&backup, target).await;
        }
        return Err(e.to_string());
    }
    if had_old {
        let _ = tokio::fs::remove_dir_all(&backup).await;
    }
    Ok(())
}

/// 自动更新后台任务：启动后延迟 20 秒首次检查，此后每 6 小时一次；
/// 仅当用户开启自动更新时下载安装。
pub fn spawn_auto_update(manager: Arc<UpdateManager>, shutdown: tokio_util::sync::CancellationToken) {
    tokio::spawn(async move {
        // 启动时先同步一次已安装应用的 manifest（版本、介绍、更新说明），
        // 这样即使替换文件的旧进程还没写入新介绍，新版本起来后应用中心元数据也会被校正。
        manager.update_fnos_manifest(&dwell_api::current_version()).await;
        // 若上次应用中心安装仍在进行（进程在安装完成前被重启），不要立刻重复下载。
        let pending_file = manager.data_dir.join("updates/fnos-install-pending.txt");
        if let Ok(text) = tokio::fs::read_to_string(&pending_file).await {
            let mut lines = text.lines();
            let ver = lines.next().unwrap_or("").trim().to_string();
            let at: i64 = lines.next().unwrap_or("0").trim().parse().unwrap_or(0);
            let current = dwell_api::current_version();
            let fresh = now_millis() - at < 15 * 60 * 1000;
            if !ver.is_empty() && compare_versions(&current, &ver) == std::cmp::Ordering::Less && fresh {
                info!(pending = %ver, current = %current, "检测到飞牛应用中心安装尚未完成，暂不重复下载");
                tokio::select! {
                    _ = shutdown.cancelled() => return,
                    _ = tokio::time::sleep(Duration::from_secs(6 * 3600)) => {}
                }
            } else if !ver.is_empty() && compare_versions(&current, &ver) != std::cmp::Ordering::Less {
                let _ = tokio::fs::remove_file(&pending_file).await;
            }
        }
        let mut first = true;
        loop {
            let delay = if first { Duration::from_secs(20) } else { Duration::from_secs(6 * 3600) };
            first = false;
            tokio::select! {
                _ = shutdown.cancelled() => break,
                _ = tokio::time::sleep(delay) => {}
            }
            if !manager.auto_update() {
                continue;
            }
            let st = manager.check().await;
            if let Some(err) = &st.last_error {
                warn!(error = %err, "自动检查更新失败");
                continue;
            }
            if st.available {
                info!(latest = ?st.latest_version, "发现新版本，自动更新已开启，开始安装");
                if let Err(e) = manager.apply().await {
                    warn!(error = %e, "自动更新失败");
                }
            }
        }
    });
}


/// 把 GitHub Release 页面里的简单 HTML 片段转成带 Markdown 列表标记的纯文本。
fn html_to_text(html: &str) -> String {
    let mut s = html.to_string();
    for (a, b) in [("<br>", "\n"), ("<br/>", "\n"), ("<br />", "\n"), ("</p>", "\n\n"), ("</li>", "\n"), ("<li>", "- "), ("</h3>", "\n"), ("<h3>", "\n### "), ("</ul>", "\n")] {
        s = s.replace(a, b);
    }
    let mut out = String::with_capacity(s.len());
    let mut in_tag = false;
    for ch in s.chars() {
        match ch {
            '<' => in_tag = true,
            '>' => in_tag = false,
            c if !in_tag => out.push(c),
            _ => {}
        }
    }
    let out = out
        .replace("&nbsp;", " ")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
        .replace("&amp;", "&");
    out.lines().map(|l| l.trim_end()).collect::<Vec<_>>().join("\n").trim().to_string()
}

#[cfg(test)]
mod tests {
    use super::{
        check_routes, compare_versions, download_routes, fnos_manifest_version, route_by_id, sanitize_exe_path,
        UpdateManager, ROUTE_GH_PROXY_COM, ROUTE_GH_PROXY_NET, ROUTE_GH_PROXY_ORG, ROUTE_OFFICIAL,
    };
    use std::cmp::Ordering;
    use std::path::PathBuf;

    #[test]
    fn deleted_exe_suffix_is_removed() {
        assert_eq!(
            sanitize_exe_path(PathBuf::from("/var/apps/dwellhub/target/dwelld (deleted)")),
            PathBuf::from("/var/apps/dwellhub/target/dwelld")
        );
        assert_eq!(
            sanitize_exe_path(PathBuf::from("/tmp/fnos-sim/app/bin/dwelld")),
            PathBuf::from("/tmp/fnos-sim/app/bin/dwelld")
        );
    }

    #[test]
    fn fnos_manifest_version_is_compact_date_and_daily_build() {
        assert_eq!(fnos_manifest_version("2027.01.01.9").as_deref(), Some("20270101.9"));
        assert_eq!(fnos_manifest_version("2027.12.31.12").as_deref(), Some("20271231.12"));
        assert_eq!(fnos_manifest_version("2027.102.1").as_deref(), Some("2027.102.1"));
        assert_eq!(fnos_manifest_version("2027.1231.12").as_deref(), Some("2027.1231.12"));
        assert_eq!(fnos_manifest_version("2027.1.1"), None);
        assert_eq!(fnos_manifest_version("v2027.01.01.9"), None);
    }

    #[test]
    fn auto_check_prefers_mirrors_then_official() {
        let ids: Vec<&str> = check_routes("auto").iter().map(|r| r.id).collect();
        assert_eq!(ids, vec!["ghproxy_org", "ghproxy_com", "official"]);
    }

    #[test]
    fn fixed_sources_use_their_own_route() {
        assert_eq!(check_routes("official").iter().map(|r| r.id).collect::<Vec<_>>(), vec!["official"]);
        assert_eq!(check_routes("ghproxy_com").iter().map(|r| r.id).collect::<Vec<_>>(), vec!["ghproxy_com"]);
        assert_eq!(check_routes("ghproxy_org").iter().map(|r| r.id).collect::<Vec<_>>(), vec!["ghproxy_org"]);
        // ghproxy.net 不转发 API：检查走官方 API，下载才走它的加速地址。
        let net = check_routes("ghproxy_net");
        assert_eq!(net.len(), 1);
        assert_eq!(net[0].id, "ghproxy_net");
        assert!(net[0].api_prefix.is_empty());
        assert_eq!(net[0].file("https://github.com/a/b"), "https://ghproxy.net/https://github.com/a/b");
    }

    #[test]
    fn auto_download_starts_with_active_mirror_and_ends_with_official() {
        let ids: Vec<&str> = download_routes("auto", Some("ghproxy_org"))
            .iter()
            .map(|r| r.id)
            .collect();
        assert_eq!(ids.first(), Some(&"ghproxy_org"));
        assert_eq!(ids.last(), Some(&"official"));
        for id in ["ghproxy_com", "ghproxy_net", "ghproxy_org", "official"] {
            assert!(ids.contains(&id), "missing {id}");
        }
        let mut sorted = ids.clone();
        sorted.sort_unstable();
        sorted.dedup();
        assert_eq!(sorted.len(), ids.len(), "download routes must be unique");
        // 官方线路不会因为“上次成功”而被排到最前。
        let official_first = download_routes("auto", Some("official"));
        assert_eq!(official_first.first().map(|r| r.id), Some("ghproxy_org"));
        // 实测 gh-proxy.org 最稳：回退顺序里它排在 gh-proxy.com 与仅加速下载的 ghproxy.net 之前。
        let fallback = download_routes("auto", Some("ghproxy_com"));
        assert_eq!(fallback.iter().map(|r| r.id).collect::<Vec<_>>(), vec!["ghproxy_com", "ghproxy_org", "ghproxy_net", "official"]);
        assert_eq!(download_routes("ghproxy_com", None).iter().map(|r| r.id).collect::<Vec<_>>(), vec!["ghproxy_com"]);
    }

    #[test]
    fn route_prefixes_only_apply_to_mirrors() {
        assert_eq!(ROUTE_OFFICIAL.file("https://github.com/a/b"), "https://github.com/a/b");
        assert_eq!(ROUTE_GH_PROXY_COM.api("https://api.github.com/x"), "https://gh-proxy.com/https://api.github.com/x");
        assert_eq!(ROUTE_GH_PROXY_ORG.raw("https://raw.githubusercontent.com/x"), "https://gh-proxy.org/https://raw.githubusercontent.com/x");
        assert_eq!(ROUTE_GH_PROXY_NET.raw("https://raw.githubusercontent.com/x"), "https://ghproxy.net/https://raw.githubusercontent.com/x");
        assert!(route_by_id("nope").is_none());
    }

    #[test]
    fn update_manager_validates_source_and_falls_back_to_auto() {
        let dir = PathBuf::from("/tmp/dwell-update-unit-test");
        let bad = UpdateManager::new(dir.clone(), None, true, Some("not-a-route".into()));
        assert_eq!(bad.source(), "auto");
        assert_eq!(bad.status().source_name, "智能选择（推荐）");
        assert!(bad.set_source("not-a-route").is_err());
        assert_eq!(bad.source(), "auto");
        bad.set_source("ghproxy_org").unwrap();
        assert_eq!(bad.source(), "ghproxy_org");
        assert_eq!(bad.status().source_name, "gh-proxy.org 反代");
        let official = UpdateManager::new(dir, None, false, Some("official".into()));
        assert_eq!(official.source(), "official");
        assert_eq!(official.status().source_name, "GitHub 官方直连");
    }

    #[test]
    fn compares_date_versions_numerically() {
        assert_eq!(compare_versions("2027.01.01.10", "2027.01.01.2"), Ordering::Greater);
        assert_eq!(compare_versions("2027.01.02.1", "2027.01.01.9"), Ordering::Greater);
        assert_eq!(compare_versions("v2027.1.1.1", "2027.01.01.1"), Ordering::Equal);
        assert_eq!(compare_versions("2026.12.31.9", "2027.01.01.1"), Ordering::Less);
        assert_eq!(compare_versions("0.1.0", "2027.01.01.1"), Ordering::Less);
    }
}
