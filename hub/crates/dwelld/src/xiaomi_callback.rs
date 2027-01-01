//! 小米 OAuth 局域网自动回调。
//!
//! 内置公共客户端只登记了固定回调 `http://homeassistant.local:8123`，无法改成中枢自己的地址。
//! 这里在 8123 端口提供回调页，并通过 mDNS 广播 `homeassistant.local` 指向本机，
//! 浏览器授权后即可自动完成绑定，无需复制粘贴回调地址。端口被占用（例如本机装了
//! Home Assistant）或网络不支持 mDNS 时自动退回手动粘贴流程。

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use axum::extract::{Query, State};
use axum::response::Html;
use axum::routing::get;
use axum::Router;
use mdns_sd::{ServiceDaemon, ServiceInfo};
use serde::Deserialize;
use tokio_util::sync::CancellationToken;
use tracing::{info, warn};

use dwell_api::{HubBackend, OAuthCompleteRequest};

use crate::hub::Hub;

static ACTIVE: AtomicBool = AtomicBool::new(false);

/// 自动回调监听是否就绪。
pub fn is_active() -> bool {
    ACTIVE.load(Ordering::Relaxed)
}

#[derive(Debug, Deserialize)]
struct CallbackQuery {
    code: Option<String>,
    state: Option<String>,
    error: Option<String>,
}

fn esc(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

fn page(ok: bool, title: &str, message: &str) -> Html<String> {
    let color = if ok { "#1F7A4D" } else { "#B4472D" };
    let icon = if ok { "✓" } else { "!" };
    Html(format!(
        "<!doctype html><html lang=\"zh-CN\"><head><meta charset=\"utf-8\"><meta name=\"viewport\" content=\"width=device-width,initial-scale=1\"><title>{}</title><style>\
body{{margin:0;min-height:100vh;display:flex;align-items:center;justify-content:center;background:#F3F1EA;color:#1D2B24;font:15px/1.7 -apple-system,'PingFang SC','Microsoft YaHei',sans-serif}}\
.card{{max-width:460px;margin:24px;padding:32px 30px;background:#fff;border-radius:22px;box-shadow:0 18px 50px rgba(24,48,36,.12);text-align:center}}\
.i{{width:56px;height:56px;margin:0 auto 16px;border-radius:50%;background:{};color:#fff;font-size:30px;line-height:56px;font-weight:700}}\
h1{{margin:0 0 8px;font-size:21px}}p{{margin:0;color:#5E6A62;white-space:pre-wrap}}small{{display:block;margin-top:18px;color:#8A948E}}</style></head>\
<body><div class=\"card\"><div class=\"i\">{}</div><h1>{}</h1><p>{}</p><small>可以关闭此页，返回「栖居」应用查看结果。</small></div></body></html>",
        esc(title),
        color,
        icon,
        esc(title),
        esc(message)
    ))
}

async fn callback(
    State(hub): State<Arc<Hub>>,
    Query(q): Query<CallbackQuery>,
) -> Html<String> {
    if let Some(err) = q.error.as_deref().filter(|s| !s.trim().is_empty()) {
        return page(false, "小米授权未完成", &format!("小米返回了错误：{err}\n请回到应用重新发起授权。"));
    }
    let code = match q.code.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        Some(c) => c.to_string(),
        None => return page(false, "缺少授权码", "回调地址中没有 code，请回到应用重新发起授权。"),
    };
    let req = OAuthCompleteRequest {
        flow_id: None,
        code: Some(code),
        state: q.state.clone(),
        home_id: None,
        hub_ip: None,
    };
    match hub.complete_account_oauth("xiaomi", req).await {
        Ok(res) => {
            let added = res.added_devices;
            if res.pending_devices.is_empty() {
                info!(added, "小米 OAuth 自动回调绑定成功");
                page(true, "小米米家已绑定", &format!("已接入 {added} 台设备。\n回到应用即可查看与控制。"))
            } else {
                info!(added, "小米 OAuth 自动回调完成，仍需补全中枢网关 IP");
                page(true, "小米账号已授权", "米家云凭证已保存，但还需要在应用里填写家庭中枢网关的局域网 IP，才能接入设备。\n请回到应用继续完成。")
            }
        }
        Err(e) => {
            warn!(error = %e, "小米 OAuth 自动回调失败");
            page(false, "小米授权失败", &format!("{e}\n请回到应用重新发起授权，或改用手动粘贴回调地址。"))
        }
    }
}

fn local_ipv4s() -> Vec<String> {
    if_addrs::get_if_addrs()
        .map(|list| {
            list.into_iter()
                .filter(|i| !i.is_loopback())
                .filter_map(|i| match i.ip() {
                    std::net::IpAddr::V4(v4) => Some(v4.to_string()),
                    _ => None,
                })
                .collect()
        })
        .unwrap_or_default()
}

/// 启动自动回调服务（失败时静默退回手动流程）。
pub fn spawn(hub: Arc<Hub>, shutdown: CancellationToken) {
    let port: u16 = std::env::var("DWELL_XIAOMI_CALLBACK_PORT")
        .ok()
        .and_then(|s| s.trim().parse().ok())
        .unwrap_or(8123);
    if port == 0 {
        return;
    }
    tokio::spawn(async move {
        let addr = std::net::SocketAddr::from(([0, 0, 0, 0], port));
        let listener = match tokio::net::TcpListener::bind(addr).await {
            Ok(l) => l,
            Err(e) => {
                info!(%addr, error = %e, "小米 OAuth 自动回调端口不可用，保留手动粘贴回调地址");
                return;
            }
        };
        ACTIVE.store(true, Ordering::Relaxed);

        // mDNS：把 homeassistant.local 指向本机（仅当本机 8123 可用时启用）。
        let mut mdns: Option<ServiceDaemon> = None;
        let ips = local_ipv4s();
        if !ips.is_empty() {
            match ServiceDaemon::new() {
                Ok(daemon) => {
                    let ip_list = ips.join(",");
                    match ServiceInfo::new(
                        "_http._tcp.local.",
                        "dwell-xiaomi-oauth",
                        "homeassistant.local.",
                        ip_list.as_str(),
                        port,
                        &[("path", "/")][..],
                    ) {
                        Ok(info) => match daemon.register(info) {
                            Ok(()) => {
                                info!(port, %ip_list, "小米 OAuth 自动回调已就绪：http://homeassistant.local:8123");
                                mdns = Some(daemon);
                            }
                            Err(e) => warn!(error = %e, "mDNS 注册失败，自动回调仅在本机可用"),
                        },
                        Err(e) => warn!(error = %e, "mDNS 服务信息无效"),
                    }
                }
                Err(e) => warn!(error = %e, "无法启动 mDNS 守护"),
            }
        }

        let app = Router::new()
            .route("/", get(callback))
            .with_state(hub);
        let serve = axum::serve(listener, app).with_graceful_shutdown({
            let token = shutdown.clone();
            async move { token.cancelled().await }
        });
        if let Err(e) = serve.await {
            warn!(error = %e, "小米 OAuth 自动回调服务异常退出");
        }
        ACTIVE.store(false, Ordering::Relaxed);
        if let Some(d) = mdns {
            let _ = d.shutdown();
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    });
}
