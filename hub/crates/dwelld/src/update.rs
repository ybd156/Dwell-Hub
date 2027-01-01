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

struct Inner {
    status: UpdateStatus,
    asset_url: Option<String>,
    sha_url: Option<String>,
    asset_name: Option<String>,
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
    pub fn new(data_dir: PathBuf, static_dir: Option<PathBuf>, auto_update: bool) -> Arc<Self> {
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

    fn set_error(&self, message: String) {
        let mut g = self.inner.lock().unwrap();
        g.status.last_error = Some(message);
        g.status.checked_at_ms = Some(dwell_core::now_ms());
    }

    /// 联网检查最新版本；网络失败只记录在 `last_error`，不返回 Err。
    pub async fn check(&self) -> UpdateStatus {
        let url = format!("https://api.github.com/repos/{}/releases/latest", self.repo);
        let resp = match self
            .http
            .get(&url)
            .header("Accept", "application/vnd.github+json")
            .send()
            .await
        {
            Ok(r) => r,
            Err(e) => {
                self.set_error(format!("检查更新失败：{e}"));
                return self.status();
            }
        };
        let code = resp.status();
        if code == reqwest::StatusCode::NOT_FOUND {
            let mut g = self.inner.lock().unwrap();
            g.status.checked_at_ms = Some(dwell_core::now_ms());
            g.status.latest_version = None;
            g.status.available = false;
            g.status.notes = None;
            g.status.release_url = None;
            g.status.last_error = None;
            g.asset_url = None;
            g.sha_url = None;
            g.asset_name = None;
            return g.status.clone();
        }
        if !code.is_success() {
            // GitHub API 对匿名请求限流（60 次/小时/IP）。被限流时改走网页版
            // `releases/latest` 的跳转地址获取最新 tag，版本说明取该 tag 下的 CHANGELOG.md。
            if let Some(st) = self.check_via_web().await {
                return st;
            }
            self.set_error(format!("检查更新失败：更新源返回 HTTP {code}"));
            return self.status();
        }
        let body: serde_json::Value = match resp.json().await {
            Ok(v) => v,
            Err(e) => {
                self.set_error(format!("检查更新失败：更新源响应无法解析（{e}）"));
                return self.status();
            }
        };
        let tag = body.get("tag_name").and_then(|v| v.as_str()).unwrap_or("");
        let latest = tag.trim_start_matches(['v', 'V']).trim().to_string();
        if latest.is_empty() {
            self.set_error("检查更新失败：更新源未给出 tag_name".to_string());
            return self.status();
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
        if let Some(assets) = body.get("assets").and_then(|v| v.as_array()) {
            for a in assets {
                let name = a.get("name").and_then(|v| v.as_str()).unwrap_or("");
                if name.starts_with("dwell-hub-") && name.ends_with("-linux-x86_64.tar.gz") {
                    if let Some(u) = a.get("browser_download_url").and_then(|v| v.as_str()) {
                        asset_url = Some(u.to_string());
                        asset_name = Some(name.to_string());
                        let sha_name = format!("{name}.sha256");
                        sha_url = assets.iter().find_map(|s| {
                            let n = s.get("name").and_then(|v| v.as_str())?;
                            if n == sha_name {
                                s.get("browser_download_url").and_then(|v| v.as_str()).map(String::from)
                            } else {
                                None
                            }
                        });
                    }
                    break;
                }
            }
        }
        let mut g = self.inner.lock().unwrap();
        g.status.checked_at_ms = Some(dwell_core::now_ms());
        g.status.latest_version = Some(latest.clone());
        g.status.available = available;
        g.status.notes = notes;
        g.status.release_url = release_url;
        g.status.published_at = published_at;
        g.status.last_error = None;
        g.status.downloaded_bytes = 0;
        g.status.total_bytes = 0;
        g.status.downloading = false;
        g.asset_url = asset_url;
        g.sha_url = sha_url;
        g.asset_name = asset_name;
        g.status.clone()
    }

    /// 不依赖 GitHub API 的兜底检查：`/releases/latest` 会 302 到 `/releases/tag/<tag>`。
    async fn check_via_web(&self) -> Option<UpdateStatus> {
        let latest_url = format!("https://github.com/{}/releases/latest", self.repo);
        let resp = self.http.get(&latest_url).send().await.ok()?;
        if !resp.status().is_success() {
            return None;
        }
        let final_url = resp.url().to_string();
        let tag = final_url.rsplit('/').next()?.trim().to_string();
        let latest = tag.trim_start_matches(['v', 'V']).trim().to_string();
        if latest.is_empty() || !latest.chars().next().is_some_and(|c| c.is_ascii_digit()) {
            return None;
        }
        let current = dwell_api::current_version();
        let available = compare_versions(&latest, &current) == std::cmp::Ordering::Greater;
        let notes = self.fetch_changelog_section(&tag, &latest).await;
        let asset_name = format!("dwell-hub-{latest}-linux-x86_64.tar.gz");
        let base = format!("https://github.com/{}/releases/download/{tag}", self.repo);
        let mut g = self.inner.lock().unwrap();
        g.status.checked_at_ms = Some(dwell_core::now_ms());
        g.status.latest_version = Some(latest);
        g.status.available = available;
        g.status.notes = notes;
        g.status.release_url = Some(final_url);
        g.status.published_at = None;
        g.status.last_error = None;
        g.status.downloaded_bytes = 0;
        g.status.total_bytes = 0;
        g.status.downloading = false;
        g.asset_url = Some(format!("{base}/{asset_name}"));
        g.sha_url = Some(format!("{base}/{asset_name}.sha256"));
        g.asset_name = Some(asset_name);
        Some(g.status.clone())
    }

    async fn fetch_changelog_section(&self, tag: &str, version: &str) -> Option<String> {
        // 首选仓库原始 CHANGELOG（与内置更新记录同源）。
        if let Ok(resp) = self
            .http
            .get(format!("https://raw.githubusercontent.com/{}/{tag}/CHANGELOG.md", self.repo))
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
        // 某些网络访问不到 raw.githubusercontent.com，改从 Release 页面提取正文。
        self.fetch_release_notes_html(tag).await
    }

    async fn fetch_release_notes_html(&self, tag: &str) -> Option<String> {
        let url = format!("https://github.com/{}/releases/tag/{tag}", self.repo);
        let html = self.http.get(&url).send().await.ok()?.text().await.ok()?;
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
    pub async fn apply(&self) -> Result<UpdateStatus, String> {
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
        let (asset_url, sha_url, asset_name, version) = {
            let g = self.inner.lock().unwrap();
            (
                g.asset_url.clone(),
                g.sha_url.clone(),
                g.asset_name.clone(),
                g.status.latest_version.clone(),
            )
        };
        let (Some(asset_url), Some(asset_name), Some(version)) = (asset_url, asset_name, version) else {
            return Err("当前没有可安装的新版本，请先检查更新".to_string());
        };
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
            g.status.last_error = None;
            g.status.downloaded_bytes = 0;
            g.status.total_bytes = 0;
        }

        // 下载更新包
        let bytes = match self.download(&asset_url).await {
            Ok(b) => b,
            Err(e) => {
                self.finish_download(false, 0, 0);
                self.set_error(e.clone());
                return Err(e);
            }
        };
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
        }
        // 下载并校验 SHA-256
        let sha_text = match self.download(&sha_url).await {
            Ok(b) => String::from_utf8_lossy(&b).to_string(),
            Err(e) => {
                self.finish_download(false, 0, 0);
                let msg = format!("下载校验文件失败：{e}");
                self.set_error(msg.clone());
                return Err(msg);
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

        let status = {
            let mut g = self.inner.lock().unwrap();
            g.status.downloading = false;
            g.status.available = false;
            g.status.applied_version = Some(version.clone());
            g.status.restart_required = true;
            g.status.last_error = None;
            g.status.clone()
        };
        self.schedule_restart();
        Ok(status)
    }

    async fn download(&self, url: &str) -> Result<Vec<u8>, String> {
        let resp = self
            .http
            .get(url)
            .timeout(Duration::from_secs(600))
            .send()
            .await
            .map_err(|e| format!("下载失败：{e}"))?;
        if !resp.status().is_success() {
            return Err(format!("下载失败：HTTP {}", resp.status()));
        }
        if let Some(len) = resp.content_length() {
            self.inner.lock().unwrap().status.total_bytes = len;
        }
        resp.bytes()
            .await
            .map(|b| b.to_vec())
            .map_err(|e| format!("下载中断：{e}"))
    }

    fn finish_download(&self, ok: bool, downloaded: u64, total: u64) {
        let mut g = self.inner.lock().unwrap();
        g.status.downloading = false;
        g.status.downloaded_bytes = downloaded;
        g.status.total_bytes = total;
        if !ok {
            // 保留 last_error（由调用方随后写入）
        }
    }

    fn schedule_restart(&self) {
        if self.restarting.swap(true, Ordering::SeqCst) {
            return;
        }
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(1500)).await;
            if std::env::var("DWELL_SUPERVISED").ok().as_deref() == Some("1") {
                info!("更新完成，退出码 {RESTART_EXIT_CODE} 交由守护脚本重启");
                std::process::exit(RESTART_EXIT_CODE);
            }
            if let Ok(exe) = std::env::current_exe() {
                let args: Vec<String> = std::env::args().skip(1).collect();
                match std::process::Command::new(&exe).args(&args).spawn() {
                    Ok(child) => {
                        info!(pid = child.id(), "更新完成，已拉起新进程并退出旧进程");
                        std::process::exit(0);
                    }
                    Err(e) => warn!(error = %e, "拉起新进程失败，请手动重启 dwelld"),
                }
            }
        });
    }
}

/// 比较 `年份.月份.日.第几次修改`（也兼容普通数字版本）：a>b 返回 Greater。
pub fn compare_versions(a: &str, b: &str) -> std::cmp::Ordering {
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
    use super::compare_versions;
    use std::cmp::Ordering;

    #[test]
    fn compares_date_versions_numerically() {
        assert_eq!(compare_versions("2027.01.01.10", "2027.01.01.2"), Ordering::Greater);
        assert_eq!(compare_versions("2027.01.02.1", "2027.01.01.9"), Ordering::Greater);
        assert_eq!(compare_versions("v2027.1.1.1", "2027.01.01.1"), Ordering::Equal);
        assert_eq!(compare_versions("2026.12.31.9", "2027.01.01.1"), Ordering::Less);
        assert_eq!(compare_versions("0.1.0", "2027.01.01.1"), Ordering::Less);
    }
}
