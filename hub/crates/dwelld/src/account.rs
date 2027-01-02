//! 云账号绑定：调用 `dwell-account` 完成云登录与密钥获取，把设备接入当前中枢，
//! 并用 `dwell-store` 的加密 vault 保存本地控制密钥（**绝不保存账号密码**）。
//!
//! 存储布局（settings）：
//! - `account:binding:{eco}` → JSON [`StoredBinding`]（账号、区域、设备元数据，不含密钥）
//!
//! 存储布局（secrets，ChaCha20-Poly1305 加密）：
//! - `account:gree:key:{mac}` → 16 字节格力本地 key
//! - `account:midea:token:{appliance_id}` → 64 字节 token
//! - `account:midea:key:{appliance_id}` → 32 字节 key

use std::collections::HashMap;
use std::net::{Ipv4Addr, SocketAddr};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use dwell_account::gree::{GreeClient, GreeRegion};
use dwell_account::midea::MideaCloudClient;
use dwell_account::xiaomi::{
    self, XiaomiCloudClient, XiaomiOAuthClient, XiaomiOptions,
};
use dwell_account::AccountError;
use dwell_xiaomi::XiaomiCloudConfig;
use dwell_api::{
    AccountBindingView, AccountDiscoverRequest, AccountDiscoverResult, AccountSyncResult,
    AttachDeviceRequest, BindAccountRequest, BindAccountResult, DeviceAddress,
    DiscoveredAccountDevice, OAuthCompleteRequest, OAuthStartRequest, OAuthStartView,
    PendingDevice,
};
use dwell_core::app::AppError;
use dwell_core::model::Eco;
use dwell_core::now_ms;
use dwell_gree::discovery::normalize_mac;
use dwell_gree::{GreeAdapter, GreeConfig, GreeDeviceConfig, GreeEncryption};
use dwell_midea::{MideaAdapter, MideaConfig, MideaDeviceConfig, MideaKind};
use dwell_store::Store;
use dwell_xiaomi::{XiaomiAdapter, XiaomiConfig, XiaomiCredentials};
use serde::{Deserialize, Serialize};
use tracing::{info, warn};

use crate::hub::{Hub, ManagedAdapter};

const BINDING_PREFIX: &str = "account:binding:";

#[derive(Debug, Clone, Serialize, Deserialize)]
struct StoredBinding {
    ecosystem: String,
    account: String,
    region: String,
    bound_at: i64,
    status: String,
    #[serde(default)]
    note: Option<String>,
    #[serde(default)]
    devices: Vec<StoredDevice>,
    /// 是否允许用本机加密 vault 中保存的凭据自动续期。
    #[serde(default)]
    auto_renew: bool,
    /// 访问令牌 / 证书到期时间（Unix 毫秒）。
    #[serde(default)]
    expires_at: Option<i64>,
    /// 小米客户端证书到期时间（Unix 毫秒）。
    #[serde(default)]
    cert_expires_at: Option<i64>,
    /// 最近一次成功续期时间（Unix 毫秒）。
    #[serde(default)]
    last_renewed_at: Option<i64>,
    /// 最近一次续期失败原因。
    #[serde(default)]
    renew_error: Option<String>,
    /// 小米云家庭 ID。
    #[serde(default)]
    cloud_home_id: Option<String>,
    /// 标记 needs_reauth 前的状态，续期成功后恢复。
    #[serde(default)]
    prev_status: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct StoredDevice {
    device_id: String,
    name: String,
    kind: String,
    #[serde(default)]
    model: Option<String>,
    #[serde(default)]
    ip: Option<String>,
    #[serde(default)]
    port: Option<u16>,
    /// 云端返回的房间归属（目前小米 gethome 提供）。
    #[serde(default)]
    room_id: Option<String>,
    #[serde(default)]
    room_name: Option<String>,
    #[serde(default)]
    encryption: Option<String>,
    /// 云端是否已给出可用本地密钥。
    #[serde(default)]
    has_key: bool,
    /// 是否已交给当前适配器连接。
    #[serde(default)]
    connected: bool,
}

fn persist_err(e: impl std::fmt::Display) -> AppError {
    AppError::Persist(format!("保存账号绑定失败：{e}"))
}

fn binding_key(eco: &str) -> String {
    format!("{BINDING_PREFIX}{eco}")
}

fn load_binding(store: &Store, eco: &str) -> Result<Option<StoredBinding>, AppError> {
    match store.get_setting(&binding_key(eco)) {
        Ok(Some(json)) => serde_json::from_str(&json)
            .map(Some)
            .map_err(|e| AppError::Persist(format!("账号绑定数据损坏：{e}"))),
        Ok(None) => Ok(None),
        Err(e) => Err(persist_err(e)),
    }
}

fn save_binding(store: &Store, binding: &StoredBinding) -> Result<(), AppError> {
    let json = serde_json::to_string(binding)
        .map_err(|e| AppError::Persist(format!("序列化账号绑定失败：{e}")))?;
    store
        .set_setting(&binding_key(&binding.ecosystem), &json)
        .map_err(persist_err)
}

fn view_of(b: &StoredBinding) -> AccountBindingView {
    AccountBindingView {
        ecosystem: b.ecosystem.clone(),
        account: if b.ecosystem == "xiaomi" { b.account.clone() } else { mask_account(&b.account) },
        region: b.region.clone(),
        bound_at: b.bound_at,
        devices: b.devices.len(),
        connected_devices: b.devices.iter().filter(|d| d.connected).count(),
        status: b.status.clone(),
        note: b.note.clone(),
        renewable: b.ecosystem == "xiaomi"
            || (b.auto_renew && matches!(b.ecosystem.as_str(), "gree" | "midea")),
        auto_renew: b.auto_renew || b.ecosystem == "xiaomi",
        expires_at: b.expires_at,
        last_renewed_at: b.last_renewed_at,
        renew_error: b.renew_error.clone(),
        cloud_devices: b
            .devices
            .iter()
            // 米家中枢网关本身不是可控制设备，云端清单里只展示真实设备与多路开关子通道。
            .filter(|d| {
                d.model.as_deref() != Some("xiaomi.gateway.hub1")
                    && d.kind.as_str() != "hub"
                    && !d.device_id.starts_with("xiaomi:hub")
            })
            .map(|d| dwell_api::CloudDeviceView {
                device_id: d.device_id.clone(),
                name: d.name.clone(),
                model: d.model.clone(),
                kind: d.kind.clone(),
                room_name: d.room_name.clone(),
                has_key: d.has_key,
                connected: d.connected,
            })
            .collect(),
    }
}

/// 手机号保留前 3 后 4；邮箱保留首字符与域名；其它只保留首尾字符。
fn mask_account(account: &str) -> String {
    let a = account.trim();
    if a.len() >= 7 && a.chars().all(|c| c.is_ascii_digit()) {
        return format!("{}****{}", &a[..3], &a[a.len() - 4..]);
    }
    if let Some((name, domain)) = a.split_once('@') {
        let first = name
            .chars()
            .next()
            .map(|c| c.to_string())
            .unwrap_or_default();
        return format!("{first}***@{domain}");
    }
    let chars: Vec<char> = a.chars().collect();
    if chars.len() <= 2 {
        return "*".repeat(chars.len());
    }
    format!("{}***{}", chars[0], chars[chars.len() - 1])
}

/// 列出已持久化的账号绑定（只读，不含密钥）。
pub fn list_bindings(store: &Store) -> Vec<AccountBindingView> {
    let mut out = Vec::new();
    for eco in ["gree", "midea", "xiaomi"] {
        match load_binding(store, eco) {
            Ok(Some(b)) => out.push(view_of(&b)),
            Ok(None) => {}
            Err(e) => warn!(eco, error = %e, "读取账号绑定失败"),
        }
    }
    out
}

fn address_map(addresses: &[DeviceAddress]) -> HashMap<String, (String, Option<u16>)> {
    let mut out = HashMap::new();
    for a in addresses {
        let ip = a.ip.trim().to_string();
        if ip.is_empty() {
            continue;
        }
        out.insert(a.device_id.trim().to_lowercase(), (ip, a.port));
    }
    out
}

fn valid_ipv4(ip: &str) -> Result<(), AppError> {
    ip.parse::<std::net::Ipv4Addr>()
        .map(|_| ())
        .map_err(|_| AppError::Invalid(format!("局域网 IP 格式无效：{ip}")))
}

fn is_wsl() -> bool {
    std::env::var_os("WSL_DISTRO_NAME").is_some()
        || std::fs::read_to_string("/proc/version")
            .map(|v| v.to_ascii_lowercase().contains("microsoft"))
            .unwrap_or(false)
}

/// 本机各非回环 IPv4 网卡的 CIDR（如 `192.168.1.0/24`），用于发现接口的 `scanned` 字段。
fn local_interface_cidrs() -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let Ok(ifs) = if_addrs::get_if_addrs() else {
        return out;
    };
    for iface in ifs {
        if iface.is_loopback() || iface.is_link_local() {
            continue;
        }
        let if_addrs::IfAddr::V4(v4) = iface.addr else {
            continue;
        };
        let ip = v4.ip;
        if ip.is_loopback() || ip.is_link_local() || ip.is_unspecified() || ip.is_multicast() {
            continue;
        }
        let prefix = v4.prefixlen.min(32);
        let mask = if prefix == 0 {
            0
        } else {
            u32::MAX << (32 - prefix)
        };
        let network = Ipv4Addr::from(u32::from(ip) & mask);
        let cidr = format!("{network}/{prefix}");
        if !out.contains(&cidr) {
            out.push(cidr);
        }
    }
    out
}

/// 规范化用户传入的 `subnet`（单 IP → `ip/32`，CIDR → 网络地址/前缀），同时校验语法。
fn scanned_for_spec(spec: &str) -> Result<Vec<String>, AppError> {
    let mut out: Vec<String> = Vec::new();
    for part in spec.split(',').map(str::trim).filter(|s| !s.is_empty()) {
        if let Some((addr_s, prefix_s)) = part.split_once('/') {
            let ip: Ipv4Addr = addr_s.trim().parse().map_err(|_| {
                AppError::Invalid(format!(
                    "无效的扫描目标 `{part}`（应为 IPv4 或 CIDR，如 192.168.1.0/24）"
                ))
            })?;
            let prefix: u8 = prefix_s.trim().parse().map_err(|_| {
                AppError::Invalid(format!("无效的 CIDR 前缀：`{part}`"))
            })?;
            if prefix > 32 {
                return Err(AppError::Invalid(format!(
                    "无效的 CIDR 前缀 /{prefix}（必须在 0..=32）：`{part}`"
                )));
            }
            let mask = if prefix == 0 {
                0
            } else {
                u32::MAX << (32 - prefix)
            };
            let network = Ipv4Addr::from(u32::from(ip) & mask);
            let cidr = format!("{network}/{prefix}");
            if !out.contains(&cidr) {
                out.push(cidr);
            }
        } else {
            let ip: Ipv4Addr = part.parse().map_err(|_| {
                AppError::Invalid(format!(
                    "无效的扫描目标 `{part}`（应为 IPv4 或 CIDR，如 192.168.1.0/24）"
                ))
            })?;
            let cidr = format!("{ip}/32");
            if !out.contains(&cidr) {
                out.push(cidr);
            }
        }
    }
    if out.is_empty() {
        return Err(AppError::Invalid(
            "subnet 不能为空（应提供 CIDR 或单个 IPv4 地址）".into(),
        ));
    }
    Ok(out)
}

fn midea_kind_label(device_type: u8) -> &'static str {
    match device_type {
        0xAC => "ac",
        0xE2 => "water_heater",
        0xE3 => "gas_water_heater",
        _ => "unknown",
    }
}

fn midea_kind_zh(kind: &str) -> &'static str {
    match kind {
        "ac" => "空调",
        "water_heater" => "电热水器",
        "gas_water_heater" => "燃气热水器",
        _ => "设备",
    }
}

/// 账号生态局域网发现（`GET /api/v1/accounts/{eco}/discover`）：
///
/// - 自动枚举本机各网卡所在网段（格力：`/24` 定向广播 `x.x.x.255:7000` + 单播；美的：定向广播 + 单播，
///   UDP 6445/20086）；
/// - `subnet` 可追加 CIDR（如 `192.168.1.0/24`，展开为定向广播 + 单播）或单个 IPv4；
/// - WSL 下同时走 Windows 宿主发现路径与 WSL 本机路径，合并去重；
/// - 总超时限制在 200ms..=8000ms；未发现设备时返回 `ok: true, list: []` 并附 `warnings`。
pub async fn discover_account_devices(
    eco: &str,
    req: AccountDiscoverRequest,
) -> Result<AccountDiscoverResult, AppError> {
    let eco = match eco.trim().to_ascii_lowercase().as_str() {
        "gree" => "gree",
        "midea" => "midea",
        "xiaomi" | "mijia" => {
            return Err(AppError::Invalid(
                "小米米家设备由中枢网关自动发现，不需要账号局域网发现".into(),
            ))
        }
        other => {
            return Err(AppError::Invalid(format!(
                "不支持的生态 `{other}`（可选 gree / midea）"
            )))
        }
    };
    let timeout_ms = req.timeout_ms.unwrap_or(5000).clamp(200, 8000);
    let timeout = Duration::from_millis(timeout_ms);
    let subnet_spec = req
        .subnet
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());

    let mut scanned = local_interface_cidrs();
    if let Some(spec) = subnet_spec {
        for cidr in scanned_for_spec(spec)? {
            if !scanned.contains(&cidr) {
                scanned.push(cidr);
            }
        }
    }
    let mut warnings: Vec<String> = Vec::new();
    let wsl = is_wsl();
    if wsl {
        warnings.push("检测到 WSL：自动发现同时通过 Windows 宿主物理网卡与 WSL 本机网卡扫描".into());
    }
    let mut result = AccountDiscoverResult {
        ok: true,
        list: Vec::new(),
        scanned,
        warnings,
    };
    let started = Instant::now();

    match eco {
        "gree" => {
            let user_targets: Vec<SocketAddr> = match subnet_spec {
                Some(spec) => dwell_gree::expand_scan_spec(spec)
                    .map_err(|e| AppError::Invalid(e.to_string()))?,
                None => Vec::new(),
            };
            let mut local_targets = dwell_gree::local_scan_targets();
            for t in &user_targets {
                if !local_targets.contains(t) {
                    local_targets.push(*t);
                }
            }
            let found: Vec<dwell_gree::DiscoveredGree> = if wsl {
                let win_timeout = timeout
                    .saturating_sub(Duration::from_millis(500))
                    .max(Duration::from_millis(200))
                    .min(timeout);
                let extra = user_targets.clone();
                let win = tokio::task::spawn_blocking(move || {
                    dwell_gree::scan_via_windows_host_targets(win_timeout, &extra)
                });
                let loc_targets = local_targets.clone();
                let loc = async move { dwell_gree::scan_targets(timeout, &loc_targets).await };
                let (win_res, loc_res) = tokio::join!(win, loc);
                let mut merged: Vec<dwell_gree::DiscoveredGree> = Vec::new();
                match win_res {
                    Ok(Ok(list)) => {
                        for d in list {
                            if !merged
                                .iter()
                                .any(|f| f.mac == d.mac && f.ip == d.ip && f.port == d.port)
                            {
                                merged.push(d);
                            }
                        }
                    }
                    Ok(Err(e)) => {
                        tracing::debug!(error = %e, "Windows 宿主格力扫描未发现设备");
                    }
                    Err(e) => tracing::debug!(error = %e, "Windows 宿主格力扫描任务异常"),
                }
                match loc_res {
                    Ok(list) => {
                        for d in list {
                            if !merged
                                .iter()
                                .any(|f| f.mac == d.mac && f.ip == d.ip && f.port == d.port)
                            {
                                merged.push(d);
                            }
                        }
                    }
                    Err(dwell_gree::GreeError::Timeout(_)) => {}
                    Err(dwell_gree::GreeError::Invalid(msg)) => {
                        return Err(AppError::Invalid(msg));
                    }
                    Err(e) => {
                        tracing::debug!(error = %e, "WSL 本机格力扫描失败");
                    }
                }
                merged
            } else {
                match dwell_gree::scan_targets(timeout, &local_targets).await {
                    Ok(list) => list,
                    Err(dwell_gree::GreeError::Timeout(_)) => Vec::new(),
                    Err(dwell_gree::GreeError::Invalid(msg)) => {
                        return Err(AppError::Invalid(msg));
                    }
                    Err(e) => {
                        result.ok = false;
                        result.warnings.push(format!("格力局域网扫描失败：{e}"));
                        Vec::new()
                    }
                }
            };
            if found.is_empty() && result.ok {
                result.warnings.push(
                    "局域网未发现格力设备：请确认设备已开机且与中枢在同一网段，或通过 subnet 指定网段/单 IP"
                        .into(),
                );
            }
            for d in found {
                result.list.push(DiscoveredAccountDevice {
                    ip: d.ip,
                    port: d.port,
                    mac: Some(d.mac.clone()),
                    device_id: Some(d.mac.clone()),
                    name: d.name,
                    model: None,
                    kind: Some("ac".into()),
                    sn: None,
                    device_type: None,
                    udp_version: None,
                    secure_transport: None,
                    encryption_hint: d
                        .encryption_hint
                        .map(|h| h.as_str().to_ascii_uppercase()),
                });
            }
        }
        "midea" => {
            let user_targets: Vec<Ipv4Addr> = match subnet_spec {
                Some(spec) => dwell_midea::expand_scan_targets(spec)
                    .map_err(|e| AppError::Invalid(e.to_string()))?,
                None => Vec::new(),
            };
            let mut local_targets = dwell_midea::local_scan_targets();
            for t in &user_targets {
                if !local_targets.contains(t) {
                    local_targets.push(*t);
                }
            }
            let found: Vec<dwell_midea::DiscoveredDevice> = if wsl {
                let win_timeout = timeout
                    .saturating_sub(Duration::from_millis(500))
                    .max(Duration::from_millis(200))
                    .min(timeout);
                let extra = user_targets.clone();
                let win = tokio::task::spawn_blocking(move || {
                    dwell_midea::discover_via_windows_host_targets(win_timeout, &extra)
                });
                let loc_targets = local_targets.clone();
                let loc = tokio::task::spawn_blocking(move || {
                    dwell_midea::discover_targets(timeout, &loc_targets)
                });
                let (win_res, loc_res) = tokio::join!(win, loc);
                let mut merged: Vec<dwell_midea::DiscoveredDevice> = Vec::new();
                match win_res {
                    Ok(Ok(list)) => {
                        for d in list {
                            if !merged.iter().any(|f| f.device_id == d.device_id) {
                                merged.push(d);
                            }
                        }
                    }
                    Ok(Err(e)) => {
                        tracing::debug!(error = %e, "Windows 宿主美的扫描未发现设备");
                    }
                    Err(e) => tracing::debug!(error = %e, "Windows 宿主美的扫描任务异常"),
                }
                match loc_res {
                    Ok(Ok(list)) => {
                        for d in list {
                            if !merged.iter().any(|f| f.device_id == d.device_id) {
                                merged.push(d);
                            }
                        }
                    }
                    Ok(Err(e)) => tracing::debug!(error = %e, "WSL 本机美的扫描失败"),
                    Err(e) => tracing::debug!(error = %e, "WSL 本机美的扫描任务异常"),
                }
                merged
            } else {
                let targets = local_targets.clone();
                match tokio::task::spawn_blocking(move || {
                    dwell_midea::discover_targets(timeout, &targets)
                })
                .await
                {
                    Ok(Ok(list)) => list,
                    Ok(Err(e)) => {
                        result.ok = false;
                        result.warnings.push(format!("美的局域网扫描失败：{e}"));
                        Vec::new()
                    }
                    Err(e) => {
                        result.ok = false;
                        result.warnings.push(format!("美的局域网扫描任务异常：{e}"));
                        Vec::new()
                    }
                }
            };
            if found.is_empty() && result.ok {
                result.warnings.push(
                    "局域网未发现美的设备：请确认设备已开机且与中枢在同一网段，或通过 subnet 指定网段/单 IP"
                        .into(),
                );
            }
            for d in found {
                let kind = midea_kind_label(d.device_type);
                let kind_zh = midea_kind_zh(kind);
                let model = d.model.trim().to_string();
                let name = if model.is_empty() {
                    format!("美的{} {}", kind_zh, d.device_id)
                } else {
                    format!("美的{} {}", kind_zh, model)
                };
                if d.secure_transport {
                    result.warnings.push(format!(
                        "设备 {}（{}）使用新版 TLS 发现协议（udp_version={}），当前经典 V3 适配器暂不支持",
                        d.device_id, d.ip, d.udp_version
                    ));
                }
                result.list.push(DiscoveredAccountDevice {
                    ip: d.ip,
                    port: d.port,
                    mac: d.mac,
                    device_id: Some(d.device_id),
                    name,
                    model: (!model.is_empty()).then_some(model),
                    kind: Some(kind.into()),
                    sn: (!d.sn.trim().is_empty()).then_some(d.sn),
                    device_type: Some(d.device_type),
                    udp_version: Some(d.udp_version),
                    secure_transport: Some(d.secure_transport),
                    encryption_hint: None,
                });
            }
        }
        _ => unreachable!(),
    }
    result
        .list
        .sort_by(|a, b| (a.ip.as_str(), a.port).cmp(&(b.ip.as_str(), b.port)));
    let elapsed = started.elapsed();
    tracing::debug!(eco, timeout_ms, elapsed_ms = elapsed.as_millis() as u64, found = result.list.len(), "账号生态局域网发现完成");
    Ok(result)
}

fn parse_hex_exact(text: &str, len: usize, what: &str) -> Result<Vec<u8>, AppError> {
    let bytes = hex::decode(text.trim())
        .map_err(|_| AppError::Invalid(format!("云端返回的{what}不是有效十六进制")))?;
    if bytes.len() != len {
        return Err(AppError::Invalid(format!(
            "云端返回的{what}长度异常（期望 {len} 字节，实际 {} 字节）",
            bytes.len()
        )));
    }
    Ok(bytes)
}

/// 绑定入口：由 `HubBackend::bind_account` 调用。
pub async fn bind_account(
    hub: &Hub,
    req: BindAccountRequest,
) -> Result<BindAccountResult, AppError> {
    let store = hub
        .store()
        .ok_or_else(|| AppError::Unsupported("模拟模式不支持账号绑定".into()))?;
    let eco = req.ecosystem.trim().to_ascii_lowercase();
    match eco.as_str() {
        "gree" => bind_gree(hub, store, req).await,
        "midea" => bind_midea(hub, store, req).await,
        "xiaomi" | "mijia" => {
            if load_binding(store, "xiaomi")?.is_some() && req.password.is_empty() {
                // 已有 OAuth 绑定：本次请求是在补全小米中枢 IP 后继续接入。
                resume_xiaomi(hub, store, &req.addresses, req.auto_renew).await
            } else {
                Err(AppError::Invalid(
                    "小米米家使用 OAuth 授权登录：请先调用 /api/v1/accounts/xiaomi/oauth/start 获取授权链接，再完成授权".into(),
                ))
            }
        }
        other => Err(AppError::Invalid(format!(
            "不支持的生态 `{other}`（可选 gree / midea）"
        ))),
    }
}

async fn bind_gree(
    hub: &Hub,
    store: &Arc<Store>,
    req: BindAccountRequest,
) -> Result<BindAccountResult, AppError> {
    if hub.has_eco(Eco::Gree) {
        return Err(AppError::Invalid(
            "格力生态已有适配器在运行；更换账号请先移除配置里的 gree 段并重启中枢".into(),
        ));
    }
    let account = req.account.trim().to_string();
    if account.is_empty() || req.password.is_empty() {
        return Err(AppError::Invalid("请填写格力账号和密码".into()));
    }
    let region_text = req
        .region
        .as_deref()
        .unwrap_or("cn")
        .trim()
        .to_ascii_lowercase();
    let region = GreeRegion::parse(&region_text).map_err(|e| AppError::Invalid(e.to_string()))?;
    let mut warnings = Vec::new();

    // 允许通过环境变量把格力云指向自建代理/本地模拟服务（集成测试与私有网关用）。
    let mut client = match std::env::var("DWELL_GREE_API_BASE") {
        Ok(base) if !base.trim().is_empty() => {
            GreeClient::with_base_url(base, account.clone(), req.password.clone())
        }
        _ => GreeClient::new(region, account.clone(), req.password.clone()),
    };
    client
        .login()
        .await
        .map_err(|e| AppError::Invalid(format!("格力云登录失败：{e}")))?;
    let homes = client
        .homes()
        .await
        .map_err(|e| AppError::Invalid(format!("获取格力家庭列表失败：{e}")))?;
    if homes.is_empty() {
        return Err(AppError::Invalid("格力云账号下没有家庭".into()));
    }
    let cloud_devices = client
        .all_devices()
        .await
        .map_err(|e| AppError::Invalid(format!("获取格力设备列表失败：{e}")))?;
    if cloud_devices.is_empty() {
        return Err(AppError::Invalid("格力云账号下没有空调设备".into()));
    }

    let manual = address_map(&req.addresses);
    let mut discovered = HashMap::new();
    let needs_scan = cloud_devices.iter().any(|d| {
        let mac = normalize_mac(&d.mac);
        !manual.contains_key(&mac)
    });
    if needs_scan {
        match dwell_gree::scan(Duration::from_secs(4), None).await {
            Ok(found) => {
                for d in found {
                    discovered.insert(normalize_mac(&d.mac), d);
                }
            }
            Err(e) => {
                warn!(error = %e, "格力局域网扫描失败");
                warnings.push("局域网未发现格力设备，可手工填写 IP 后重新提交".into());
            }
        }
    }

    let mut stored = StoredBinding {
        ecosystem: "gree".into(),
        account: account.clone(),
        region: region_text.clone(),
        bound_at: now_ms(),
        status: "needs_setup".into(),
        note: None,
        devices: Vec::new(),
        auto_renew: req.auto_renew,
        expires_at: None,
        cert_expires_at: None,
        last_renewed_at: None,
        renew_error: None,
        cloud_home_id: None,
        prev_status: None,
    };
    let mut configs: Vec<GreeDeviceConfig> = Vec::new();
    let mut pending: Vec<PendingDevice> = Vec::new();
    let mut new_keys: Vec<(String, Vec<u8>)> = Vec::new();

    for d in &cloud_devices {
        let mac = normalize_mac(&d.mac);
        let device_id = format!("gree:{mac}");
        let key = dwell_account::gree::decode_cloud_key(&d.key);
        // 前端补全 IP 时回传的是 pending.device_id（`gree:<mac>`）；也兼容直接传裸 MAC。
        let manual_addr = manual
            .get(&mac)
            .or_else(|| manual.get(&device_id.to_lowercase()));
        let (addr, hint) = match manual_addr {
            Some((ip, port)) => {
                valid_ipv4(ip)?;
                (Some((ip.clone(), port.unwrap_or(7000))), None)
            }
            None => match discovered.get(&mac) {
                Some(found) => (Some((found.ip.clone(), found.port)), found.encryption_hint),
                None => (None, None),
            },
        };
        let mut item = StoredDevice {
            device_id: mac.clone(),
            name: d.name.clone(),
            kind: "ac".into(),
            model: d.model.clone(),
            ip: addr.as_ref().map(|a| a.0.clone()),
            port: addr.as_ref().map(|a| a.1),
            room_id: None,
            room_name: None,
            encryption: hint.map(|h| h.as_str().to_string()),
            has_key: key.is_some(),
            connected: false,
        };
        match (key, addr) {
            (Some(key), Some((ip, port))) => {
                let encryption = match hint {
                    Some(GreeEncryption::V2) => GreeEncryption::V2,
                    Some(GreeEncryption::V1) => GreeEncryption::V1,
                    _ => GreeEncryption::Auto,
                };
                configs.push(GreeDeviceConfig {
                    mac: mac.clone(),
                    ip,
                    port,
                    name: Some(d.name.clone()),
                    key: Some(key.clone()),
                    encryption,
                    model: d.model.clone(),
                });
                item.connected = true;
                new_keys.push((format!("account:gree:key:{mac}"), key));
            }
            (None, _) => pending.push(PendingDevice {
                device_id: device_id.clone(),
                name: d.name.clone(),
                kind: "ac".into(),
                model: d.model.clone(),
                reason: "云端未返回可用的本地控制密钥".into(),
            }),
            (Some(_), None) => pending.push(PendingDevice {
                device_id: device_id.clone(),
                name: d.name.clone(),
                kind: "ac".into(),
                model: d.model.clone(),
                reason: "局域网未发现该设备，请填写 IP".into(),
            }),
        }
        stored.devices.push(item);
    }

    // 先保存云端密钥与元数据（即使暂时连不上，也避免重复登录）。
    for (name, bytes) in &new_keys {
        store.put_secret(name, bytes).map_err(persist_err)?;
    }
    stored.note = if pending.is_empty() {
        None
    } else {
        Some(
            "部分设备尚未接入：请确认设备与中枢同一局域网，或在绑定表单中补全 IP 后重新提交".into(),
        )
    };

    // 只要还有设备缺地址/密钥，就先不挂载适配器：保持「待补全」状态，补全后重新提交即可一次接入全部设备。
    if !pending.is_empty() {
        for d in &mut stored.devices {
            d.connected = false;
        }
    }
    let added = if configs.is_empty() || !pending.is_empty() {
        0
    } else {
        let home_id = hub.home_id();
        let cfg = GreeConfig::new(configs).with_home_id(home_id);
        let adapter = GreeAdapter::connect(cfg).await.map_err(|e| {
            AppError::Invalid(format!("格力设备已取到密钥，但本地适配器初始化失败：{e}"))
        })?;
        let shutdown = hub
            .shutdown_token()
            .ok_or_else(|| AppError::Persist("中枢尚未启动适配器调度".into()))?;
        let added = adapter_device_count(&stored);
        let hub_arc = hub
            .arc()
            .ok_or_else(|| AppError::Persist("中枢尚未启动适配器调度".into()))?;
        hub_arc
            .add_adapter(
                ManagedAdapter::new(Arc::new(adapter), |a| a.health()),
                shutdown,
            )
            .map_err(AppError::Invalid)?;
        stored.status = if pending.is_empty() {
            "active".into()
        } else {
            "needs_setup".into()
        };
        added
    };
    if req.auto_renew {
        store
            .put_secret("account:gree:password", req.password.as_bytes())
            .map_err(persist_err)?;
    } else {
        let _ = store.delete_secret("account:gree:password");
    }
    save_binding(store, &stored)?;
    info!(eco = "gree", account = %mask_account(&account), devices = stored.devices.len(), added, "格力账号已绑定");
    Ok(BindAccountResult {
        binding: view_of(&stored),
        added_devices: added,
        pending_devices: pending,
        warnings,
    })
}

fn adapter_device_count(b: &StoredBinding) -> usize {
    b.devices.iter().filter(|d| d.connected).count()
}

async fn bind_midea(
    hub: &Hub,
    store: &Arc<Store>,
    req: BindAccountRequest,
) -> Result<BindAccountResult, AppError> {
    if hub.has_eco(Eco::Midea) {
        return Err(AppError::Invalid(
            "美的生态已有适配器在运行；更换账号请先移除配置里的 midea 段并重启中枢".into(),
        ));
    }
    let account = req.account.trim().to_string();
    if account.is_empty() {
        return Err(AppError::Invalid("请填写美的美居账号".into()));
    }
    let region = req
        .region
        .as_deref()
        .unwrap_or("cn")
        .trim()
        .to_ascii_lowercase();
    if region != "cn" {
        return Err(AppError::Invalid(
            "当前仅支持美居国内版（区域 cn）；海外 SmartHome 云暂未接入".into(),
        ));
    }
    let existing = load_binding(store, "midea")?;
    let keep_auto_renew = existing.as_ref().map(|b| b.auto_renew).unwrap_or(false);
    let want_auto_renew = req.auto_renew || keep_auto_renew;
    let manual = address_map(&req.addresses);
    let mut warnings = Vec::new();
    let mut pending: Vec<PendingDevice> = Vec::new();

    // 已有绑定且本次带了地址/空密码：复用 vault 中密钥，不再要求重新输入密码。
    let can_reuse = existing
        .as_ref()
        .map(|b| b.account == account && !b.devices.is_empty())
        .unwrap_or(false)
        && req.password.is_empty();
    let mut stored = if can_reuse {
        let mut b = existing.unwrap();
        b.bound_at = now_ms();
        b
    } else {
        if req.password.is_empty() {
            return Err(AppError::Invalid("请填写美的美居账号密码".into()));
        }
        let mut client = MideaCloudClient::new(account.clone(), req.password.clone());
        client
            .login()
            .await
            .map_err(|e| AppError::Invalid(format!("美的美居登录失败：{e}")))?;
        let homes = client
            .homes()
            .await
            .map_err(|e| AppError::Invalid(format!("获取美居家庭列表失败：{e}")))?;
        if homes.is_empty() {
            return Err(AppError::Invalid("美的美居账号下没有家庭".into()));
        }
        let mut all = Vec::new();
        for h in &homes {
            let list = client
                .appliances(&h.id)
                .await
                .map_err(|e| AppError::Invalid(format!("获取美居设备列表失败：{e}")))?;
            all.extend(list);
        }
        if all.is_empty() {
            return Err(AppError::Invalid("美的美居账号下没有设备".into()));
        }
        let mut devices = Vec::new();
        for app in all {
            let kind = match app.kind.as_str() {
                "ac" => "ac",
                "e2" => "water_heater",
                "e3" => "gas_water_heater",
                _ => continue,
            };
            let mut item = StoredDevice {
                device_id: app.appliance_id.clone(),
                name: app.name.clone(),
                kind: kind.into(),
                model: app.model.clone(),
                ip: None,
                port: None,
                room_id: None,
                room_name: None,
                encryption: None,
                has_key: false,
                connected: false,
            };
            match client.cloud_keys(&app.appliance_id, &homes).await {
                Ok((token_hex, key_hex)) => {
                    let token = parse_hex_exact(&token_hex, 64, "美的 token")?;
                    let key = parse_hex_exact(&key_hex, 32, "美的 key")?;
                    store
                        .put_secret(&format!("account:midea:token:{}", app.appliance_id), &token)
                        .map_err(persist_err)?;
                    store
                        .put_secret(&format!("account:midea:key:{}", app.appliance_id), &key)
                        .map_err(persist_err)?;
                    item.has_key = true;
                }
                Err(e) => {
                    warn!(error = %e, appliance = %app.name, "美的未取到本地密钥");
                    warnings.push(format!(
                        "{}：未取到本地密钥，请确认账号下有该设备",
                        app.name
                    ));
                }
            }
            devices.push(item);
        }
        StoredBinding {
            ecosystem: "midea".into(),
            account: account.clone(),
            region: region.clone(),
            bound_at: now_ms(),
            status: "needs_setup".into(),
            note: None,
            devices,
            auto_renew: false,
            expires_at: None,
            cert_expires_at: None,
            last_renewed_at: None,
            renew_error: None,
            cloud_home_id: None,
            prev_status: None,
        }
    };

    // 用本次提供的地址刷新元数据。
    for d in stored.devices.iter_mut() {
        if let Some((ip, port)) = manual.get(&d.device_id.to_lowercase()) {
            valid_ipv4(ip)?;
            d.ip = Some(ip.clone());
            d.port = port.or(Some(6444));
        }
        // 已连接的设备保持连接状态；适配器未启动时全部重新计算。
        d.connected = false;
    }

    // 云端只给密钥，不给局域网地址；对仍未填 IP 的设备做一次 UDP 广播自动发现。
    if stored.devices.iter().any(|d| d.has_key && d.ip.is_none()) {
        match tokio::task::spawn_blocking(|| dwell_midea::discover(std::time::Duration::from_secs(6))).await {
            Ok(Ok(found)) => {
                for d in stored.devices.iter_mut() {
                    if d.ip.is_some() {
                        continue;
                    }
                    let Some(hit) = found.iter().find(|f| f.device_id == d.device_id) else {
                        continue;
                    };
                    if hit.secure_transport {
                        warnings.push(format!(
                            "{}：设备使用新版 TLS 发现协议（udp_version={}），当前经典 V3 适配器暂不支持",
                            d.name, hit.udp_version
                        ));
                        continue;
                    }
                    d.ip = Some(hit.ip.clone());
                    d.port = Some(hit.port);
                    info!(appliance = %d.device_id, ip = %hit.ip, port = hit.port, "美的设备已通过局域网广播自动发现");
                }
                if found.is_empty() {
                    warnings.push("局域网广播未发现美的设备：请确认设备与中枢在同一网段、路由器未拦截 UDP 广播，或手工填写 IP".into());
                }
            }
            Ok(Err(e)) => {
                warn!(error = %e, "美的局域网自动发现失败");
                warnings.push("局域网自动发现失败，可手工填写设备 IP".into());
            }
            Err(e) => {
                warn!(error = %e, "美的局域网自动发现任务异常");
                warnings.push("局域网自动发现任务异常，可手工填写设备 IP".into());
            }
        }
    }

    let mut configs: Vec<MideaDeviceConfig> = Vec::new();
    for d in stored.devices.iter_mut() {
        let kind = match d.kind.as_str() {
            "ac" => MideaKind::Ac,
            "water_heater" => MideaKind::ElectricWaterHeater,
            "gas_water_heater" => MideaKind::GasWaterHeater,
            _ => {
                pending.push(PendingDevice {
                    device_id: d.device_id.clone(),
                    name: d.name.clone(),
                    kind: d.kind.clone(),
                    model: d.model.clone(),
                    reason: "该设备类型暂未支持本地控制".into(),
                });
                continue;
            }
        };
        if !d.has_key {
            pending.push(PendingDevice {
                device_id: d.device_id.clone(),
                name: d.name.clone(),
                kind: d.kind.clone(),
                model: d.model.clone(),
                reason: "云端未返回可用的本地 token/key".into(),
            });
            continue;
        }
        let Some(ip) = d.ip.clone() else {
            pending.push(PendingDevice {
                device_id: d.device_id.clone(),
                name: d.name.clone(),
                kind: d.kind.clone(),
                model: d.model.clone(),
                reason: "局域网未发现该设备（请确认已通电并连接同一 Wi-Fi），可稍后重试或手工填写 IP".into(),
            });
            continue;
        };
        let token = store
            .get_secret(&format!("account:midea:token:{}", d.device_id))
            .map_err(persist_err)?
            .ok_or_else(|| AppError::Persist("缺少已保存的美的 token".into()))?;
        let key = store
            .get_secret(&format!("account:midea:key:{}", d.device_id))
            .map_err(persist_err)?
            .ok_or_else(|| AppError::Persist("缺少已保存的美的 key".into()))?;
        configs.push(MideaDeviceConfig {
            id: format!("midea:{}", d.device_id),
            ip: ip.clone(),
            port: d.port.unwrap_or(6444),
            token,
            key,
            kind,
            name: Some(d.name.clone()),
            model: d.model.clone(),
        });
        d.connected = true;
    }

    // 只要有一台设备就绪就启动适配器；暂时离线的设备留在 pending 里，不阻塞其余设备接入。
    // （适配器当前不支持热加设备，离线设备重新上线后需重新绑定或重启中枢。）
    let unsupported_pending = pending
        .iter()
        .any(|p| p.reason == "该设备类型暂未支持本地控制");
    let can_start = !configs.is_empty();
    let added = if can_start {
        let cfg = MideaConfig::new(hub.home_id(), configs);
        let adapter = MideaAdapter::connect(cfg).map_err(|e| {
            AppError::Invalid(format!("美的设备已取到密钥，但本地适配器初始化失败：{e}"))
        })?;
        let shutdown = hub
            .shutdown_token()
            .ok_or_else(|| AppError::Persist("中枢尚未启动适配器调度".into()))?;
        let count = stored.devices.iter().filter(|d| d.connected).count();
        let hub_arc = hub
            .arc()
            .ok_or_else(|| AppError::Persist("中枢尚未启动适配器调度".into()))?;
        hub_arc
            .add_adapter(
                ManagedAdapter::new(Arc::new(adapter), |a| a.health()),
                shutdown,
            )
            .map_err(AppError::Invalid)?;
        stored.status = "active".into();
        count
    } else {
        // 没有启动适配器时不要把设备标成已连接。
        for d in stored.devices.iter_mut() {
            d.connected = false;
        }
        stored.status = "needs_setup".into();
        0
    };
    stored.note = if can_start && pending.is_empty() {
        None
    } else if can_start {
        Some(format!(
            "已接入 {} 台设备；{} 台暂未就绪：{}",
            added,
            pending.len(),
            pending.iter().map(|p| format!("{}（{}）", p.name, p.reason)).collect::<Vec<_>>().join("；")
        ))
    } else if unsupported_pending {
        Some("部分设备类型暂未支持；其余设备已保存云端密钥".into())
    } else {
        Some("已从美居云端取到设备密钥，但局域网内没有发现可用设备。请确认设备已通电并连接同一 Wi-Fi，或手工填写 IP 后重试".into())
    };
    stored.auto_renew = want_auto_renew;
    if want_auto_renew && !req.password.is_empty() {
        store
            .put_secret("account:midea:password", req.password.as_bytes())
            .map_err(persist_err)?;
    } else if !want_auto_renew {
        let _ = store.delete_secret("account:midea:password");
    }
    save_binding(store, &stored)?;
    info!(eco = "midea", account = %mask_account(&account), devices = stored.devices.len(), added, "美居账号已绑定");
    Ok(BindAccountResult {
        binding: view_of(&stored),
        added_devices: added,
        pending_devices: pending,
        warnings,
    })
}

// ============================================================================
// 小米米家：OAuth 授权、云端发现、中枢证书、自动续期
// ============================================================================

const XIAOMI_DEVICE_ID_KEY: &str = "account:xiaomi:device_id";
const XIAOMI_FLOW_KEY: &str = "account:xiaomi:oauth_flow";
const XIAOMI_HUB_IP_KEY: &str = "account:xiaomi:hub_ip";
const XIAOMI_ACCESS_TOKEN: &str = "account:xiaomi:access_token";
const XIAOMI_REFRESH_TOKEN: &str = "account:xiaomi:refresh_token";
const XIAOMI_CLIENT_KEY: &str = "account:xiaomi:client_key";
const XIAOMI_CLIENT_CERT: &str = "account:xiaomi:client_cert";
const XIAOMI_UID: &str = "account:xiaomi:uid";
const XIAOMI_VIRTUAL_DID: &str = "account:xiaomi:virtual_did";
const XIAOMI_GROUP_ID: &str = "account:xiaomi:group_id";
const XIAOMI_HOME_ID: &str = "account:xiaomi:home_id";
const OAUTH_FLOW_TTL_MS: i64 = 15 * 60 * 1000;
/// 访问令牌剩余不足 30 分钟即提前刷新。
const TOKEN_REFRESH_AHEAD_MS: i64 = 30 * 60 * 1000;
/// 客户端证书剩余不足 3 天即提前换证（与参考实现一致）。
const CERT_REFRESH_AHEAD_MS: i64 = 3 * 24 * 60 * 60 * 1000;

#[derive(Debug, Clone, Serialize, Deserialize)]
struct PendingOAuth {
    flow_id: String,
    state: String,
    region: String,
    created_at_ms: i64,
    /// 发起授权时实际使用的 OAuth 参数。换令牌必须与授权请求逐字一致，
    /// 否则小米返回 96002 invalid request；旧流程没有这些字段，按兼容逻辑回退。
    #[serde(default)]
    client_id: Option<String>,
    #[serde(default)]
    redirect_uri: Option<String>,
    #[serde(default)]
    device_id: Option<String>,
}

fn secret_text(store: &Store, name: &str) -> Result<Option<String>, AppError> {
    match store.get_secret(name).map_err(persist_err)? {
        Some(bytes) => String::from_utf8(bytes)
            .map(Some)
            .map_err(|_| AppError::Persist(format!("vault 中的 {name} 不是合法 UTF-8"))),
        None => Ok(None),
    }
}

fn put_secret_text(store: &Store, name: &str, value: &str) -> Result<(), AppError> {
    store.put_secret(name, value.as_bytes()).map_err(persist_err)
}

fn required_secret(store: &Store, name: &str) -> Result<String, AppError> {
    secret_text(store, name)?.ok_or_else(|| AppError::Persist(format!("缺少已保存的凭据 {name}")))
}

fn xiaomi_device_id(store: &Store) -> Result<String, AppError> {
    // 小米公共 OAuth 客户端要求设备标识为 `ha.<32 位小写十六进制>`（参考实现的
    // sha256(...).hexdigest()[:32]）。旧版本生成过 `dwell.<带连字符的 UUID>`，
    // 授权页能通过但换令牌会被小米以 96002 invalid request 拒绝，这里原地迁移。
    let normalize = |raw: &str| -> Option<String> {
        let raw = raw.trim();
        let tail = raw.strip_prefix("ha.").or_else(|| raw.strip_prefix("dwell."))?;
        let hex: String = tail.chars().filter(|c| *c != '-').collect::<String>().to_ascii_lowercase();
        (hex.len() == 32 && hex.chars().all(|c| c.is_ascii_hexdigit())).then(|| format!("ha.{hex}"))
    };
    if let Some(existing) = store.get_setting(XIAOMI_DEVICE_ID_KEY).map_err(persist_err)? {
        if let Some(fixed) = normalize(&existing) {
            if fixed != existing {
                store.set_setting("account:xiaomi:device_id_legacy", &existing).map_err(persist_err)?;
                store.set_setting(XIAOMI_DEVICE_ID_KEY, &fixed).map_err(persist_err)?;
            }
            return Ok(fixed);
        }
    }
    let id = format!("ha.{}", uuid::Uuid::new_v4().simple());
    store.set_setting(XIAOMI_DEVICE_ID_KEY, &id).map_err(persist_err)?;
    Ok(id)
}

/// 把米家云端下发的设备 miIO 令牌写入 vault（不进入 settings/前端视图）。
fn save_xiaomi_miio_tokens(store: &Store, devices: &[xiaomi::XiaomiDevice]) -> Result<usize, AppError> {
    let mut saved = 0usize;
    for d in devices {
        let Some(token) = d.token.as_deref().map(str::trim).filter(|t| t.len() == 32 && t.chars().all(|c| c.is_ascii_hexdigit())) else {
            continue;
        };
        put_secret_text(store, &format!("account:xiaomi:miio:{token_key}", token_key = d.did), &token.to_ascii_lowercase())?;
        saved += 1;
    }
    Ok(saved)
}

fn xiaomi_miio_token(store: &Store, did: &str) -> Option<String> {
    let name = format!("account:xiaomi:miio:{did}");
    secret_text(store, &name).ok().flatten().filter(|t| t.len() == 32 && t.chars().all(|c| c.is_ascii_hexdigit()))
}

fn xiaomi_options(store: &Store) -> Result<XiaomiOptions, AppError> {
    let device_id = xiaomi_device_id(store)?;
    XiaomiOptions::from_env(device_id, "cn").map_err(|e| AppError::Unsupported(e.to_string()))
}

/// 生成授权链接并保存待完成的授权流程。
pub async fn start_xiaomi_oauth(
    store: &Store,
    req: OAuthStartRequest,
) -> Result<OAuthStartView, AppError> {
    let region = req
        .region
        .as_deref()
        .unwrap_or("cn")
        .trim()
        .to_ascii_lowercase();
    if region != "cn" {
        return Err(AppError::Unsupported(
            "小米仅中国大陆（cn）区域支持中枢网关本地控制；其它区域暂未接入".into(),
        ));
    }
    let opts = xiaomi_options(store)?;
    let oauth = XiaomiOAuthClient::new(opts.clone());
    let auth_url = oauth.auth_url().map_err(|e| AppError::Invalid(e.to_string()))?;
    let state = xiaomi::oauth_state(&opts.device_id);
    let flow = PendingOAuth {
        flow_id: uuid::Uuid::new_v4().to_string(),
        state: state.clone(),
        region,
        created_at_ms: now_ms(),
        client_id: Some(opts.client_id.clone()),
        redirect_uri: Some(opts.redirect_uri.clone()),
        device_id: Some(opts.device_id.clone()),
    };
    let json = serde_json::to_string(&flow)
        .map_err(|e| AppError::Persist(format!("序列化 OAuth 流程失败：{e}")))?;
    store.set_setting(XIAOMI_FLOW_KEY, &json).map_err(persist_err)?;
    Ok(OAuthStartView {
        flow_id: flow.flow_id,
        auth_url,
        state,
        expires_in_secs: OAUTH_FLOW_TTL_MS / 1000,
        auto_callback: false,
    })
}

fn percent_decode(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'+' => {
                out.push(b' ');
                i += 1;
            }
            b'%' if i + 2 < bytes.len() => {
                let hex = std::str::from_utf8(&bytes[i + 1..i + 3]).ok();
                match hex.and_then(|h| u8::from_str_radix(h, 16).ok()) {
                    Some(v) => {
                        out.push(v);
                        i += 3;
                    }
                    None => {
                        out.push(b'%');
                        i += 1;
                    }
                }
            }
            b => {
                out.push(b);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).to_string()
}

/// 从用户粘贴的回调 URL 或纯授权码中提取 `(code, state)`。
fn parse_oauth_input(raw: &str) -> (String, Option<String>) {
    let trimmed = raw.trim();
    if let Some((_, query)) = trimmed.split_once('?') {
        let mut code = None;
        let mut state = None;
        for pair in query.split('#').next().unwrap_or("").split('&') {
            let (k, v) = pair.split_once('=').unwrap_or((pair, ""));
            match k {
                "code" => code = Some(percent_decode(v)),
                "state" => state = Some(percent_decode(v)),
                _ => {}
            }
        }
        if let Some(code) = code.filter(|c| !c.is_empty()) {
            return (code, state);
        }
    }
    (trimmed.to_string(), None)
}

/// 用授权码（或回调 URL）完成小米 OAuth：发现家庭/设备、签发客户端证书、保存到 vault，并尝试连接中枢网关。
pub async fn complete_xiaomi_oauth(
    hub: &Hub,
    store: &Arc<Store>,
    req: OAuthCompleteRequest,
) -> Result<BindAccountResult, AppError> {
    let raw = req.code.as_deref().unwrap_or("").trim();
    if raw.is_empty() {
        return Err(AppError::Invalid("缺少授权码 code".into()));
    }
    let (code, url_state) = parse_oauth_input(raw);
    let state = req.state.clone().or(url_state);
    let flow: Option<PendingOAuth> = match store.get_setting(XIAOMI_FLOW_KEY).map_err(persist_err)? {
        Some(json) => Some(serde_json::from_str(&json)
            .map_err(|e| AppError::Persist(format!("OAuth 流程数据损坏：{e}")))?),
        None => None,
    };
    if let Some(fid) = req.flow_id.as_deref().filter(|s| !s.trim().is_empty()) {
        match flow.as_ref() {
            Some(f) if fid == f.flow_id => {}
            _ => return Err(AppError::Invalid("授权流程 ID 不匹配，请重新生成授权链接".into())),
        }
    }
    let Some(flow) = flow else {
        return Err(AppError::Invalid("授权流程不存在或已完成，请重新生成授权链接".into()));
    };
    // 授权链接里的 device_id / redirect_uri / client_id 在换令牌时必须与授权请求逐字一致。
    // 旧版本生成的流程没有保存这组参数，升级后设备标识又已迁移，继续换令牌只会得到 96002；
    // 因此直接判为过期，要求用户重新生成链接，而不是拿新参数去换旧授权码。
    let (Some(saved_client_id), Some(saved_redirect_uri), Some(saved_device_id)) = (
        flow.client_id.as_deref().filter(|v| !v.is_empty()),
        flow.redirect_uri.as_deref().filter(|v| !v.is_empty()),
        flow.device_id.as_deref().filter(|v| !v.is_empty()),
    ) else {
        let _ = store.delete_setting(XIAOMI_FLOW_KEY);
        return Err(AppError::Invalid("授权链接由旧版本生成，参数已失效：请回到应用重新生成授权链接后再授权".into()));
    };
    // 授权链接有有效期：超时后旧链接可能指向已更换的参数或已被使用过的授权码，必须重新生成。
    let age_ms = now_ms().saturating_sub(flow.created_at_ms);
    if flow.created_at_ms <= 0 || age_ms > OAUTH_FLOW_TTL_MS {
        let _ = store.delete_setting(XIAOMI_FLOW_KEY);
        return Err(AppError::Invalid("授权链接已过期：请回到应用重新生成授权链接后再授权".into()));
    }
    // state 是防伪标记，必须与发起授权时保存的值一致。
    if let Some(s) = state.as_deref().filter(|s| !s.is_empty()) {
        if s != flow.state {
            tracing::warn!(eco = "xiaomi", "小米 OAuth 回调 state 与本机记录不一致，已拒绝");
            return Err(AppError::Invalid("授权回调的 state 与本机授权请求不一致：请回到应用重新生成授权链接".into()));
        }
    }
    if code.is_empty() {
        return Err(AppError::Invalid("回调地址中没有授权码 code".into()));
    }

    let mut opts = xiaomi_options(store)?;
    // 换令牌沿用发起授权时保存的同一组 client_id / redirect_uri / device_id。
    opts.client_id = saved_client_id.to_string();
    opts.redirect_uri = saved_redirect_uri.to_string();
    opts.device_id = saved_device_id.to_string();
    tracing::info!(eco = "xiaomi", device_id = %opts.device_id, redirect_uri = %opts.redirect_uri, "小米 OAuth 换取令牌");
    let oauth = XiaomiOAuthClient::new(opts.clone());
    let token = oauth
        .exchange_code(&code)
        .await
        .map_err(|e| AppError::Invalid(format!("小米授权码换取令牌失败：{e}")))?;
    let cloud = XiaomiCloudClient::new(opts.clone(), token.access_token.clone());
    let data = cloud
        .discover()
        .await
        .map_err(|e| AppError::Invalid(format!("读取小米家庭与设备失败：{e}")))?;
    if data.homes.is_empty() {
        return Err(AppError::Invalid("小米账号下没有米家家庭".into()));
    }
    let home = match req.home_id.as_deref().filter(|s| !s.trim().is_empty()) {
        Some(wanted) => data
            .homes
            .iter()
            .find(|h| h.id == wanted)
            .ok_or_else(|| AppError::Invalid(format!("小米账号下找不到家庭 {wanted}")))?,
        None => &data.homes[0],
    };
    let virtual_did = ((uuid::Uuid::new_v4().as_u128() & 0x7fff_ffff_ffff_ffff) as u64).max(1).to_string();
    let (key_pem, csr_pem) = xiaomi::generate_key_and_csr(&data.uid, &virtual_did)
        .map_err(|e| AppError::Invalid(e.to_string()))?;
    let cert_pem = cloud
        .request_cert(&csr_pem)
        .await
        .map_err(|e| AppError::Invalid(format!("小米中枢证书签发失败：{e}")))?;
    let cert_expires = xiaomi::cert_not_after_ms(&cert_pem);
    if cert_expires.is_none() {
        return Err(AppError::Invalid("小米云端返回的客户端证书无法解析".into()));
    }
    let group_id = xiaomi::calc_group_id(&data.uid, &home.id);

    put_secret_text(store, XIAOMI_ACCESS_TOKEN, &token.access_token)?;
    put_secret_text(store, XIAOMI_REFRESH_TOKEN, &token.refresh_token)?;
    put_secret_text(store, XIAOMI_CLIENT_KEY, &key_pem)?;
    put_secret_text(store, XIAOMI_CLIENT_CERT, &cert_pem)?;
    put_secret_text(store, XIAOMI_UID, &data.uid)?;
    put_secret_text(store, XIAOMI_VIRTUAL_DID, &virtual_did)?;
    put_secret_text(store, XIAOMI_GROUP_ID, &group_id)?;
    put_secret_text(store, XIAOMI_HOME_ID, &home.id)?;
    let _ = save_xiaomi_miio_tokens(store, &data.devices)?;
    let _ = store.delete_setting(XIAOMI_FLOW_KEY);

    let devices: Vec<StoredDevice> = data
        .devices
        .iter()
        .filter(|d| d.home_id.as_deref() == Some(home.id.as_str()))
        .map(|d| StoredDevice {
            device_id: d.did.clone(),
            name: d.name.clone(),
            kind: d.model.clone().unwrap_or_else(|| "miot".into()),
            model: d.model.clone(),
            ip: d.local_ip.clone(),
            port: None,
            room_id: d.room_id.clone(),
            room_name: d.room_name.clone(),
            encryption: None,
            has_key: false,
            connected: false,
        })
        .collect();
    let label = if data.nickname.trim().is_empty() {
        format!("小米账号 {}", data.uid)
    } else {
        data.nickname.trim().to_string()
    };
    let now = now_ms();
    let mut stored = StoredBinding {
        ecosystem: "xiaomi".into(),
        account: label,
        region: "cn".into(),
        bound_at: now,
        status: "needs_setup".into(),
        note: Some("已取得米家云凭证与中枢证书，正在连接家庭中枢网关".into()),
        devices,
        auto_renew: true,
        expires_at: Some(token.expires_at_ms),
        cert_expires_at: cert_expires,
        last_renewed_at: Some(now),
        renew_error: None,
        cloud_home_id: Some(home.id.clone()),
        prev_status: None,
    };
    save_binding(store, &stored)?;
    info!(eco = "xiaomi", account = %stored.account, home = %home.name, devices = stored.devices.len(), "小米米家授权成功，开始连接中枢网关");

    let explicit_ip = req.hub_ip.as_deref().map(str::trim).filter(|s| !s.is_empty());
    let mut warnings = Vec::new();
    if let Err(e) = attach_xiaomi(hub, store, &mut stored, explicit_ip, None, &mut warnings).await {
        // 凭证已安全落盘；连接失败不应让用户重复 OAuth。
        warn!(error = %e, "小米中枢连接流程异常");
        stored.status = "needs_setup".into();
        stored.note = Some("已取得米家云凭证与中枢证书，但连接家庭中枢网关失败".into());
        save_binding(store, &stored)?;
        let pending = vec![xiaomi_hub_pending()];
        return Ok(BindAccountResult { binding: view_of(&stored), added_devices: 0, pending_devices: pending, warnings });
    }
    Ok(BindAccountResult {
        added_devices: if stored.status == "active" { stored.devices.len() } else { 0 },
        pending_devices: if stored.status == "active" { Vec::new() } else { vec![xiaomi_hub_pending()] },
        warnings,
        binding: view_of(&stored),
    })
}

fn xiaomi_hub_pending() -> PendingDevice {
    PendingDevice {
        device_id: "xiaomi:hub".into(),
        name: "家庭中枢网关".into(),
        kind: "hub".into(),
        model: None,
        reason: "未发现可连接的小米中枢网关，请填写中枢局域网 IP".into(),
    }
}

/// 已有小米绑定、补全中枢 IP 后继续接入（不重复 OAuth）。
async fn resume_xiaomi(
    hub: &Hub,
    store: &Arc<Store>,
    addresses: &[DeviceAddress],
    auto_renew: bool,
) -> Result<BindAccountResult, AppError> {
    let mut stored = load_binding(store, "xiaomi")?
        .ok_or_else(|| AppError::Invalid("尚未绑定小米米家账号".into()))?;
    if auto_renew {
        stored.auto_renew = true;
    }
    let manual = address_map(addresses);
    let entry = manual.get("xiaomi:hub").or_else(|| manual.get("hub"));
    let (ip, port) = match entry {
        Some((ip, port)) => (Some(ip.as_str()), *port),
        None => (None, None),
    };
    if let Some(ip) = ip {
        valid_ipv4(ip)?;
    }
    let mut warnings = Vec::new();
    attach_xiaomi(hub, store, &mut stored, ip, port, &mut warnings).await?;
    let active = stored.status == "active";
    Ok(BindAccountResult {
        binding: view_of(&stored),
        added_devices: if active { stored.devices.len() } else { 0 },
        pending_devices: if active { Vec::new() } else { vec![xiaomi_hub_pending()] },
        warnings,
    })
}

fn build_xiaomi_config(
    store: &Store,
    home_id: &str,
    hub_ip: Option<std::net::Ipv4Addr>,
    hub_port: u16,
) -> Result<XiaomiConfig, AppError> {
    let creds = XiaomiCredentials {
        uid: required_secret(store, XIAOMI_UID)?,
        virtual_did: required_secret(store, XIAOMI_VIRTUAL_DID)?,
        group_id: required_secret(store, XIAOMI_GROUP_ID)?,
        client_cert_pem: required_secret(store, XIAOMI_CLIENT_CERT)?,
        client_key_pem: required_secret(store, XIAOMI_CLIENT_KEY)?,
        ca_pem: xiaomi::MIHOME_CA_PEM.to_string(),
        hub_ip,
        hub_port,
    };
    let mut cfg = XiaomiConfig::new(creds);
    cfg.home_id = home_id.to_string();
    // 云端兜底：specV2Access=false 的设备经米家云 prop/get、prop/set 读写。
    let opts = xiaomi_options(store)?;
    if let (Some(access), Some(refresh)) = (
        secret_text(store, XIAOMI_ACCESS_TOKEN)?,
        secret_text(store, XIAOMI_REFRESH_TOKEN)?,
    ) {
        if !access.is_empty() && !refresh.is_empty() {
            cfg.cloud = Some(XiaomiCloudConfig::new(
                opts.endpoints.api_base.clone(),
                opts.client_id.clone(),
                access,
                refresh,
            ));
        }
    }
    // 房间归属与设备清单来自最近一次云端刷新（保存在绑定里）。
    if let Some(binding) = load_binding(store, "xiaomi")? {
        for d in binding.devices {
            if let (Some(rid), Some(rname)) = (d.room_id.clone(), d.room_name.clone()) {
                cfg.rooms.insert(d.device_id.clone(), (rid, rname));
            }
            let model = d.model.clone().or_else(|| {
                if d.kind.is_empty() || d.kind == "miot" { None } else { Some(d.kind.clone()) }
            });
            // 中枢网关自身与多路开关的云端子设备不单独建统一设备：
            // 网关不是家电；子通道由主设备 profile 的 power2/power3 能力表达。
            if model.as_deref() == Some("xiaomi.gateway.hub1") || d.device_id.contains(".s") {
                continue;
            }
            cfg.cloud_devices.push(dwell_xiaomi::XiaomiCloudDevice {
                did: d.device_id.clone(),
                name: d.name,
                model,
                ip: d.ip.clone(),
                token: xiaomi_miio_token(store, &d.device_id),
            });
        }
    }
    Ok(cfg)
}

/// 启动后适配器已连上（本地或云端模式）时，把仍停留在 needs_setup 的小米绑定修正为 active。
pub(crate) fn reconcile_xiaomi_binding(store: &Store, connected: bool) {
    if !connected {
        return;
    }
    let Ok(Some(mut b)) = load_binding(store, "xiaomi") else { return };
    let dirty = b.status != "active" || b.note.is_some() || b.devices.iter().any(|d| !d.connected);
    if !dirty {
        return;
    }
    b.status = "active".into();
    b.note = None;
    for d in b.devices.iter_mut() {
        d.connected = true;
    }
    if let Err(e) = save_binding(store, &b) {
        warn!(error = %e, "更新小米绑定状态失败");
    }
}

/// 用米家云刷新已绑定设备的房间归属；失败只记告警，不影响中枢连接。
async fn refresh_xiaomi_rooms(store: &Store, stored: &mut StoredBinding, warnings: &mut Vec<String>) {
    let opts = match xiaomi_options(store) {
        Ok(o) => o,
        Err(e) => {
            warnings.push(format!("未能刷新小米房间信息：{e}"));
            return;
        }
    };
    let access = match secret_text(store, XIAOMI_ACCESS_TOKEN) {
        Ok(Some(t)) if !t.is_empty() => t,
        _ => {
            warnings.push("未能刷新小米房间信息：缺少云端访问令牌".into());
            return;
        }
    };
    let client = xiaomi::XiaomiCloudClient::new(opts, &access);
    let result = async {
        let homes = client.homes().await?;
        let devices = client.devices(&homes).await?;
        Ok::<_, AccountError>(devices)
    }
    .await;
    match result {
        Ok(devices) => {
            let mut updated = 0usize;
            for d in stored.devices.iter_mut() {
                if let Some(cloud) = devices.iter().find(|x| x.did == d.device_id) {
                    if cloud.room_name.is_some() {
                        d.room_id = cloud.room_id.clone();
                        d.room_name = cloud.room_name.clone();
                        updated += 1;
                    }
                }
            }
            info!(updated, total = stored.devices.len(), "已从米家云刷新设备房间归属");
        }
        Err(e) => warnings.push(format!("未能刷新小米房间信息：{e}")),
    }
}

/// 连接小米中枢网关并把适配器挂到中枢；失败时把绑定标为 needs_setup 并写入说明。
async fn attach_xiaomi(
    hub: &Hub,
    store: &Arc<Store>,
    stored: &mut StoredBinding,
    explicit_ip: Option<&str>,
    explicit_port: Option<u16>,
    warnings: &mut Vec<String>,
) -> Result<(), AppError> {
    if hub.has_eco(Eco::Mijia) {
        // 适配器已挂载（后台会持续重连）：只按真实健康状态更新绑定，不把“已创建”当成“已连接”。
        // 云端模式/本地模式刚挂载时后台任务可能还在启动，给一点连接时间，避免授权完成后误报“需要补中枢 IP”。
        let wait_ms = env_u64("DWELL_XIAOMI_CONNECT_WAIT_MS", 6000).min(30000);
        let deadline = tokio::time::Instant::now() + Duration::from_millis(wait_ms);
        let mut health = hub.eco_health(Eco::Mijia);
        while !health.as_ref().map(|h| h.connected).unwrap_or(false) && tokio::time::Instant::now() < deadline {
            tokio::time::sleep(Duration::from_millis(100)).await;
            health = hub.eco_health(Eco::Mijia);
        }
        if health.as_ref().map(|h| h.connected).unwrap_or(false) {
            stored.status = "active".into();
            stored.note = None;
            for d in stored.devices.iter_mut() {
                d.connected = true;
            }
        } else {
            stored.status = "needs_setup".into();
            stored.note = Some("已加载小米米家适配器，但当前未连接到家庭中枢网关；请确认中枢 IP，或等待中枢上线后自动重连".into());
            for d in stored.devices.iter_mut() {
                d.connected = false;
            }
            if let Some(h) = health {
                if let Some(detail) = h.detail {
                    warnings.push(format!("小米中枢尚未连接：{detail}"));
                }
            }
        }
        save_binding(store, stored)?;
        return Ok(());
    }
    let saved_ip = store.get_setting(XIAOMI_HUB_IP_KEY).map_err(persist_err)?;
    let chosen_ip = explicit_ip.map(str::to_string).or(saved_ip);
    let (hub_ip, hub_port) = match chosen_ip.as_deref().filter(|s| !s.is_empty()) {
        Some(ip) => (
            Some(
                ip.parse::<std::net::Ipv4Addr>()
                    .map_err(|_| AppError::Invalid(format!("小米中枢 IP `{ip}` 不是合法 IPv4 地址")))?,
            ),
            explicit_port.unwrap_or(8883),
        ),
        None => (None, 0),
    };
    // 旧绑定没有房间字段：挂载前顺手从云端补一次，失败不阻断。
    if stored.devices.iter().any(|d| d.room_name.is_none()) {
        refresh_xiaomi_rooms(store, stored, warnings).await;
        save_binding(store, stored)?;
    }
    let cfg = build_xiaomi_config(store, &hub.home_id(), hub_ip, hub_port)?;
    match XiaomiAdapter::connect(cfg).await {
        Ok(adapter) => {
            let shutdown = hub
                .shutdown_token()
                .ok_or_else(|| AppError::Persist("中枢尚未启动适配器调度".into()))?;
            let hub_arc = hub
                .arc()
                .ok_or_else(|| AppError::Persist("中枢尚未启动适配器调度".into()))?;
            hub_arc
                .add_adapter(ManagedAdapter::new(Arc::new(adapter), |a| a.health()), shutdown)
                .map_err(AppError::Invalid)?;
            if let Some(ip) = explicit_ip {
                store.set_setting(XIAOMI_HUB_IP_KEY, ip).map_err(persist_err)?;
            }
            // `XiaomiAdapter::connect` 只解析端点与证书，不建立网络连接；等后台任务真正连上 MQTT 后再标记生效。
            let wait_ms = env_u64("DWELL_XIAOMI_CONNECT_WAIT_MS", 6000).min(30000);
            let deadline = tokio::time::Instant::now() + Duration::from_millis(wait_ms);
            let mut health = hub.eco_health(Eco::Mijia);
            while !health.as_ref().map(|h| h.connected).unwrap_or(false) && tokio::time::Instant::now() < deadline {
                tokio::time::sleep(Duration::from_millis(100)).await;
                health = hub.eco_health(Eco::Mijia);
            }
            if health.as_ref().map(|h| h.connected).unwrap_or(false) {
                stored.status = "active".into();
                stored.note = None;
                for d in stored.devices.iter_mut() {
                    d.connected = true;
                }
                save_binding(store, stored)?;
                info!(devices = stored.devices.len(), ?hub_ip, "已挂载并连接小米米家适配器");
            } else {
                let detail = health.and_then(|h| h.detail).unwrap_or_else(|| "等待连接超时".into());
                stored.status = "needs_setup".into();
                stored.note = Some("已加载小米米家适配器，但当前未连接到家庭中枢网关；请确认中枢 IP，或等待中枢上线后自动重连".into());
                for d in stored.devices.iter_mut() {
                    d.connected = false;
                }
                save_binding(store, stored)?;
                warnings.push(format!("已加载小米米家适配器，但暂时无法连接家庭中枢网关：{detail}。适配器会在后台自动重连"));
                info!(devices = stored.devices.len(), ?hub_ip, detail = %detail, "小米适配器已挂载但尚未连接中枢");
            }
            Ok(())
        }
        Err(e) => {
            stored.status = "needs_setup".into();
            stored.note = Some("已取得米家云凭证与中枢证书；请确认家庭中枢网关与中枢在同一局域网，或填写中枢 IP".into());
            for d in stored.devices.iter_mut() {
                d.connected = false;
            }
            save_binding(store, stored)?;
            warnings.push(format!("连接小米中枢网关失败：{e}"));
            Ok(())
        }
    }
}

// ============================================================================
// 凭证续期
// ============================================================================

fn env_u64(name: &str, default: u64) -> u64 {
    std::env::var(name).ok().and_then(|v| v.trim().parse().ok()).unwrap_or(default)
}

/// 格力/美的开启自动续期后的重新登录周期（默认 7 天，可用 `DWELL_ACCOUNT_LOCAL_RENEW_DAYS` 调整）。
fn local_renew_interval_ms() -> i64 {
    env_u64("DWELL_ACCOUNT_LOCAL_RENEW_DAYS", 7).max(1) as i64 * 24 * 60 * 60 * 1000
}

fn is_auth_error(e: &dwell_account::AccountError) -> bool {
    matches!(e, dwell_account::AccountError::Login(_) | dwell_account::AccountError::Http(401))
}

fn mark_renew_failure(b: &mut StoredBinding, msg: String, auth_failed: bool) {
    b.renew_error = Some(msg);
    if auth_failed && b.status == "active" {
        b.prev_status = Some(b.status.clone());
        b.status = "needs_reauth".into();
    }
}

fn mark_renew_success(b: &mut StoredBinding, now: i64) {
    b.last_renewed_at = Some(now);
    b.renew_error = None;
    if b.status == "needs_reauth" {
        b.status = b.prev_status.take().unwrap_or_else(|| "needs_setup".into());
    }
}

/// 判断一条绑定当前是否到了需要续期的时间。
fn renewal_due(b: &StoredBinding, now: i64) -> bool {
    if !b.auto_renew {
        return false;
    }
    match b.ecosystem.as_str() {
        "xiaomi" => {
            let token_due = b.expires_at.map(|t| t - now <= TOKEN_REFRESH_AHEAD_MS).unwrap_or(true);
            let cert_due = b.cert_expires_at.map(|t| t - now <= CERT_REFRESH_AHEAD_MS).unwrap_or(true);
            token_due || cert_due || b.renew_error.is_some() && b.status != "needs_reauth"
        }
        "gree" | "midea" => {
            b.last_renewed_at.map(|t| now - t >= local_renew_interval_ms()).unwrap_or(true)
        }
        _ => false,
    }
}

/// 立即续期指定生态；`force` 为 true 时忽略到期时间强制向云端重新获取。
pub async fn renew_binding(
    store: &Arc<Store>,
    eco: &str,
    force: bool,
) -> Result<AccountBindingView, AppError> {
    let eco = eco.trim().to_ascii_lowercase();
    let mut b = load_binding(store, &eco)?
        .ok_or_else(|| AppError::NotFound(format!("没有已绑定的 {eco} 账号")))?;
    let now = now_ms();
    if !force && !renewal_due(&b, now) {
        return Ok(view_of(&b));
    }
    match eco.as_str() {
        "xiaomi" => renew_xiaomi(store, &mut b, now, force).await?,
        "gree" | "midea" => {
            if !b.auto_renew {
                b.renew_error = Some("未开启自动续期：重新绑定并勾选「加密保存凭据以自动续期」后才能续期".into());
            } else if let Err(e) = renew_local(store, &mut b, now).await {
                let auth = e.to_string().contains("登录失败") || e.to_string().contains("401");
                mark_renew_failure(&mut b, e.to_string(), auth);
            } else {
                mark_renew_success(&mut b, now);
                b.expires_at = Some(now + local_renew_interval_ms());
            }
        }
        other => return Err(AppError::Invalid(format!("不支持的生态 `{other}`"))),
    }
    save_binding(store, &b)?;
    Ok(view_of(&b))
}

/// 重新从云端拉取设备清单并合并进本地绑定：新增设备、更新名称/型号/房间。
/// 小米走 OAuth 刷新令牌后重新 `discover`；格力/美的用 vault 中保存的密码重新登录（需已开启自动续期）。
pub async fn sync_binding(store: &Arc<Store>, eco: &str) -> Result<AccountSyncResult, AppError> {
    let eco = eco.trim().to_ascii_lowercase();
    let mut b = load_binding(store, &eco)?
        .ok_or_else(|| AppError::NotFound(format!("没有已绑定的 {eco} 账号")))?;
    let now = now_ms();
    let before = b.devices.len();
    match eco.as_str() {
        "xiaomi" => {
            // 先尝试刷新访问令牌；刷新失败但旧令牌仍可用时继续用旧令牌拉清单。
            let _ = renew_xiaomi(store, &mut b, now, false).await;
            let opts = xiaomi_options(store)?;
            let access = secret_text(store, XIAOMI_ACCESS_TOKEN)?
                .filter(|t| !t.is_empty())
                .ok_or_else(|| AppError::Invalid("缺少小米云端访问令牌，请重新授权".into()))?;
            let client = XiaomiCloudClient::new(opts, &access);
            let data = client
                .discover()
                .await
                .map_err(|e| AppError::Invalid(format!("读取小米云端设备清单失败：{e}")))?;
            let home = b
                .cloud_home_id
                .as_deref()
                .and_then(|id| data.homes.iter().find(|h| h.id == id))
                .or_else(|| data.homes.first())
                .ok_or_else(|| AppError::Invalid("小米账号下没有米家家庭".into()))?;
            let _ = save_xiaomi_miio_tokens(store, &data.devices)?;
            for d in data.devices.iter().filter(|d| d.home_id.as_deref() == Some(home.id.as_str())) {
                if let Some(item) = b.devices.iter_mut().find(|x| x.device_id == d.did) {
                    item.name = d.name.clone();
                    item.model = d.model.clone();
                    if d.local_ip.is_some() {
                        item.ip = d.local_ip.clone();
                    }
                    if d.room_name.is_some() {
                        item.room_id = d.room_id.clone();
                        item.room_name = d.room_name.clone();
                    }
                } else {
                    b.devices.push(StoredDevice {
                        device_id: d.did.clone(),
                        name: d.name.clone(),
                        kind: d.model.clone().unwrap_or_else(|| "miot".into()),
                        model: d.model.clone(),
                        ip: d.local_ip.clone(),
                        port: None,
                        room_id: d.room_id.clone(),
                        room_name: d.room_name.clone(),
                        encryption: None,
                        has_key: false,
                        connected: false,
                    });
                }
            }
            if b.renew_error.is_none() {
                b.last_renewed_at = Some(now);
            }
        }
        "gree" | "midea" => {
            if !b.auto_renew {
                return Err(AppError::Unsupported(
                    "未开启自动续期：请重新绑定并勾选「加密保存凭据以自动续期」后再刷新云端设备".into(),
                ));
            }
            renew_local(store, &mut b, now).await?;
            mark_renew_success(&mut b, now);
            b.expires_at = Some(now + local_renew_interval_ms());
        }
        other => return Err(AppError::Invalid(format!("不支持的生态 `{other}`"))),
    }
    save_binding(store, &b)?;
    let total = b.devices.len();
    let added = total.saturating_sub(before);
    let message = if added > 0 {
        format!("已从云端同步设备清单：新增 {added} 台，共 {total} 台")
    } else {
        format!("云端设备清单已是最新：共 {total} 台")
    };
    Ok(AccountSyncResult {
        binding: view_of(&b),
        added,
        total,
        message,
    })
}

async fn renew_xiaomi(
    store: &Arc<Store>,
    b: &mut StoredBinding,
    now: i64,
    force: bool,
) -> Result<(), AppError> {
    let token_due = force || b.expires_at.map(|t| t - now <= TOKEN_REFRESH_AHEAD_MS).unwrap_or(true);
    let cert_due = force || b.cert_expires_at.map(|t| t - now <= CERT_REFRESH_AHEAD_MS).unwrap_or(true);
    if !token_due && !cert_due {
        return Ok(());
    }
    let opts = xiaomi_options(store)?;
    let oauth = XiaomiOAuthClient::new(opts.clone());
    let mut access_token = required_secret(store, XIAOMI_ACCESS_TOKEN)?;
    let mut refreshed = false;
    if token_due {
        let refresh_token = match secret_text(store, XIAOMI_REFRESH_TOKEN)? {
            Some(t) if !t.is_empty() => t,
            _ => {
                mark_renew_failure(b, "缺少小米刷新令牌，请重新授权".into(), true);
                return Ok(());
            }
        };
        match oauth.refresh(&refresh_token).await {
            Ok(token) => {
                put_secret_text(store, XIAOMI_ACCESS_TOKEN, &token.access_token)?;
                if !token.refresh_token.is_empty() {
                    put_secret_text(store, XIAOMI_REFRESH_TOKEN, &token.refresh_token)?;
                }
                b.expires_at = Some(token.expires_at_ms);
                access_token = token.access_token;
                refreshed = true;
                info!(eco = "xiaomi", "小米访问令牌已刷新");
            }
            Err(e) => {
                mark_renew_failure(b, format!("刷新小米访问令牌失败：{e}"), is_auth_error(&e));
                return Ok(());
            }
        }
    }
    if cert_due {
        let uid = required_secret(store, XIAOMI_UID)?;
        let virtual_did = required_secret(store, XIAOMI_VIRTUAL_DID)?;
        let key_pem = required_secret(store, XIAOMI_CLIENT_KEY)?;
        let csr = match xiaomi::generate_csr_with_key(&uid, &virtual_did, &key_pem) {
            Ok(csr) => csr,
            Err(e) => {
                mark_renew_failure(b, format!("生成换证 CSR 失败：{e}"), false);
                return Ok(());
            }
        };
        let cloud = XiaomiCloudClient::new(opts, access_token);
        match cloud.request_cert(&csr).await {
            Ok(cert) => {
                let not_after = xiaomi::cert_not_after_ms(&cert);
                put_secret_text(store, XIAOMI_CLIENT_CERT, &cert)?;
                b.cert_expires_at = not_after;
                info!(eco = "xiaomi", "小米客户端证书已轮换");
            }
            Err(e) => {
                let auth = is_auth_error(&e);
                mark_renew_failure(b, format!("轮换小米客户端证书失败：{e}"), auth);
                return Ok(());
            }
        }
    }
    if refreshed || cert_due {
        mark_renew_success(b, now);
    }
    Ok(())
}

/// 格力/美的：用 vault 中加密保存的密码重新登录，刷新本地控制密钥。运行中的适配器仍用旧密钥，重启后生效。
async fn renew_local(store: &Arc<Store>, b: &mut StoredBinding, _now: i64) -> Result<(), AppError> {
    let password = required_secret(store, &format!("account:{}:password", b.ecosystem))
        .map_err(|_| AppError::Unsupported("未保存加密凭据，请重新绑定并勾选自动续期".into()))?;
    match b.ecosystem.as_str() {
        "gree" => {
            let region = GreeRegion::parse(&b.region).map_err(|e| AppError::Invalid(e.to_string()))?;
            let mut client = match std::env::var("DWELL_GREE_API_BASE") {
                Ok(base) if !base.trim().is_empty() => GreeClient::with_base_url(base, b.account.clone(), password),
                _ => GreeClient::new(region, b.account.clone(), password),
            };
            client.login().await.map_err(|e| AppError::Invalid(format!("格力云登录失败：{e}")))?;
            let _homes = client.homes().await.map_err(|e| AppError::Invalid(format!("获取格力家庭列表失败：{e}")))?;
            let devices = client.all_devices().await.map_err(|e| AppError::Invalid(format!("获取格力设备列表失败：{e}")))?;
            for d in &devices {
                let mac = normalize_mac(&d.mac);
                let key = dwell_account::gree::decode_cloud_key(&d.key);
                if let Some(key) = &key {
                    store.put_secret(&format!("account:gree:key:{mac}"), key).map_err(persist_err)?;
                }
                if let Some(item) = b.devices.iter_mut().find(|x| x.device_id == mac) {
                    item.name = d.name.clone();
                    item.model = d.model.clone();
                    if key.is_some() {
                        item.has_key = true;
                    }
                } else {
                    b.devices.push(StoredDevice {
                        device_id: mac,
                        name: d.name.clone(),
                        kind: "ac".into(),
                        model: d.model.clone(),
                        ip: None,
                        port: None,
                        room_id: None,
                        room_name: None,
                        encryption: None,
                        has_key: key.is_some(),
                        connected: false,
                    });
                }
            }
            Ok(())
        }
        "midea" => {
            let mut client = MideaCloudClient::new(b.account.clone(), password);
            client.login().await.map_err(|e| AppError::Invalid(format!("美的美居登录失败：{e}")))?;
            let homes = client.homes().await.map_err(|e| AppError::Invalid(format!("获取美居家庭列表失败：{e}")))?;
            for h in &homes {
                let apps = client.appliances(&h.id).await.map_err(|e| AppError::Invalid(format!("获取美居设备列表失败：{e}")))?;
                for app in apps {
                    match client.cloud_keys(&app.appliance_id, &homes).await {
                        Ok((token_hex, key_hex)) => {
                            let token = parse_hex_exact(&token_hex, 64, "美的 token")?;
                            let key = parse_hex_exact(&key_hex, 32, "美的 key")?;
                            store.put_secret(&format!("account:midea:token:{}", app.appliance_id), &token).map_err(persist_err)?;
                            store.put_secret(&format!("account:midea:key:{}", app.appliance_id), &key).map_err(persist_err)?;
                            if let Some(item) = b.devices.iter_mut().find(|x| x.device_id == app.appliance_id) {
                                item.has_key = true;
                                item.name = app.name.clone();
                                item.model = app.model.clone();
                            } else {
                                let kind = match app.kind.as_str() {
                                    "ac" => "ac",
                                    "e2" => "water_heater",
                                    "e3" => "gas_water_heater",
                                    _ => "unknown",
                                };
                                b.devices.push(StoredDevice {
                                    device_id: app.appliance_id.clone(),
                                    name: app.name.clone(),
                                    kind: kind.into(),
                                    model: app.model.clone(),
                                    ip: None,
                                    port: None,
                                    room_id: None,
                                    room_name: None,
                                    encryption: None,
                                    has_key: true,
                                    connected: false,
                                });
                            }
                        }
                        Err(e) => warn!(appliance = %app.name, error = %e, "续期时未取到美的本地密钥"),
                    }
                }
            }
            Ok(())
        }
        _ => Ok(()),
    }
}

/// 后台续期调度：启动即检查一次，之后按 `DWELL_ACCOUNT_RENEW_TICK_SECS`（默认 900 秒）轮询。
pub fn spawn_renewal_scheduler(
    store: Arc<Store>,
    shutdown: tokio_util::sync::CancellationToken,
    hub: Arc<Hub>,
) {
    tokio::spawn(async move {
        let tick_secs = env_u64("DWELL_ACCOUNT_RENEW_TICK_SECS", 900).max(5);
        let mut ticker = tokio::time::interval(Duration::from_secs(tick_secs));
        ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        loop {
            tokio::select! {
                _ = shutdown.cancelled() => break,
                _ = ticker.tick() => {
                    let now = now_ms();
                    for eco in ["xiaomi", "gree", "midea"] {
                        match load_binding(&store, eco) {
                            Ok(Some(b)) if renewal_due(&b, now) => {
                                if let Err(e) = renew_binding(&store, eco, false).await {
                                    warn!(eco, error = %e, "账号凭证续期失败");
                                } else if eco == "xiaomi" {
                                    // 令牌可能已刷新：同步给运行中的适配器，云端兜底立即使用新令牌。
                                    if let (Ok(access), Ok(refresh)) = (
                                        secret_text(&store, XIAOMI_ACCESS_TOKEN),
                                        secret_text(&store, XIAOMI_REFRESH_TOKEN),
                                    ) {
                                        if let Some(access) = access.filter(|s| !s.is_empty()) {
                                            hub.update_cloud_token(Eco::Mijia, access, refresh.filter(|s| !s.is_empty()));
                                        }
                                    }
                                }
                            }
                            Ok(_) => {}
                            Err(e) => warn!(eco, error = %e, "读取账号绑定失败，跳过续期"),
                        }
                    }
                }
            }
        }
    });
}

/// 启动时恢复已绑定的适配器（在 `run_real` 中、`Hub::new` 之前调用）。
/// 为绑定中的某台待接入设备补全局域网 IP，并立刻按最新配置启动（或替换）适配器。
/// 后台自动重试尚未找到局域网地址的格力/美的设备。
///
/// 绑定当时设备可能刚好离线、路由器还没发 DHCP 租约，或者用户后来才把设备接到同一网段。
/// 这里每 45 秒最多触发一轮自动发现，发现到就复用 `attach_account_device` 的自动匹配逻辑接入；
/// 找不到就保持原状，不会反复重建适配器或打扰用户。
static HEAL_RUNNING: AtomicBool = AtomicBool::new(false);
static HEAL_LAST_MS: AtomicU64 = AtomicU64::new(0);

fn now_epoch_ms() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_millis() as u64).unwrap_or(0)
}

pub fn heal_pending_accounts(hub: &Hub, store: &Arc<Store>) {
    let has_pending = ["gree", "midea"].iter().any(|eco| {
        load_binding(store, eco)
            .ok()
            .flatten()
            .map(|b| b.devices.iter().any(|d| d.has_key && d.ip.is_none()))
            .unwrap_or(false)
    });
    if !has_pending {
        return;
    }
    let now = now_epoch_ms();
    let last = HEAL_LAST_MS.load(Ordering::Relaxed);
    if now.saturating_sub(last) < 45_000 {
        return;
    }
    if HEAL_RUNNING.swap(true, Ordering::SeqCst) {
        return;
    }
    HEAL_LAST_MS.store(now, Ordering::Relaxed);
    let Some(hub_arc) = hub.arc() else {
        HEAL_RUNNING.store(false, Ordering::SeqCst);
        return;
    };
    let store = store.clone();
    tokio::spawn(async move {
        for eco in ["gree", "midea"] {
            let Ok(Some(binding)) = load_binding(&store, eco) else { continue };
            for d in binding.devices.iter().filter(|d| d.has_key && d.ip.is_none()) {
                let req = AttachDeviceRequest {
                    device_id: d.device_id.clone(),
                    ip: String::new(),
                    port: None,
                };
                match attach_account_device(&hub_arc, &store, eco, req).await {
                    Ok(res) => {
                        info!(eco, device = %d.device_id, added = res.added_devices, "待接入设备自动发现并接入成功");
                    }
                    Err(e) => {
                        tracing::debug!(eco, device = %d.device_id, error = %e, "待接入设备暂未发现，稍后重试");
                    }
                }
            }
        }
        HEAL_RUNNING.store(false, Ordering::SeqCst);
    });
}

pub async fn attach_account_device(
    hub: &Hub,
    store: &Arc<Store>,
    eco: &str,
    req: AttachDeviceRequest,
) -> Result<BindAccountResult, AppError> {
    let eco = match eco.trim().to_ascii_lowercase().as_str() {
        "gree" => "gree",
        "midea" => "midea",
        "xiaomi" | "mijia" => {
            return Err(AppError::Invalid(
                "小米米家设备由中枢网关自动发现，不需要手工填写设备 IP".into(),
            ))
        }
        other => return Err(AppError::Invalid(format!("不支持的生态 `{other}`"))),
    };
    let mut stored = load_binding(store, eco)?
        .ok_or_else(|| AppError::NotFound(format!("尚未绑定 {eco} 账号")))?;
    let mut ip = req.ip.trim().to_string();
    let wanted = req.device_id.trim();
    let target = stored
        .devices
        .iter_mut()
        .find(|d| d.device_id == wanted || format!("{eco}:{}", d.device_id) == wanted)
        .ok_or_else(|| AppError::NotFound(format!("云端设备清单里没有 {wanted}")))?;
    if !target.has_key {
        return Err(AppError::Invalid(
            "这台设备没有云端下发的本地密钥，无法仅凭 IP 接入".into(),
        ));
    }
    let mut port = req
        .port
        .or(target.port)
        .or(Some(if eco == "gree" { 7000 } else { 6444 }))
        .unwrap_or(7000);
    // 未手工填写 IP 时，用账号生态局域网发现结果按云端设备标识（格力 MAC / 美的 device_id）匹配。
    let auto_discovered = if ip.is_empty() {
        let wanted_id = target.device_id.clone();
        let wanted_name = target.name.clone();
        let disc = discover_account_devices(
            eco,
            AccountDiscoverRequest {
                subnet: None,
                timeout_ms: Some(if eco == "gree" { 4000 } else { 5000 }),
            },
        )
        .await?;
        let found = disc
            .list
            .into_iter()
            .find(|d| {
                d.device_id
                    .as_deref()
                    .map(|id| {
                        id.eq_ignore_ascii_case(&wanted_id)
                            || format!("{eco}:{id}").eq_ignore_ascii_case(&wanted_id)
                    })
                    .unwrap_or(false)
                    || d.mac
                        .as_deref()
                        .map(|m| normalize_mac(m) == normalize_mac(&wanted_id))
                        .unwrap_or(false)
            })
            .ok_or_else(|| {
                AppError::Invalid(format!(
                    "局域网未发现设备「{wanted_name}」，请确认设备已开机且与中枢在同一网段，或手工填写 IP"
                ))
            })?;
        ip = found.ip;
        port = found.port;
        true
    } else {
        valid_ipv4(&ip)?;
        false
    };
    // 先确认这个 IP 上确实有对应设备在响应，再改动绑定与适配器。
    if eco == "gree" && !auto_discovered {
        let probe = format!("{ip}:{port}");
        let found = dwell_gree::scan(Duration::from_secs(3), Some(&probe)).await.map_err(|_| {
            AppError::Invalid(format!("{ip} 上没有格力设备响应；请确认设备已开机、与中枢在同一局域网且 IP 正确（部分新固件只支持云控，无法本地接入）"))
        })?;
        let mac = dwell_gree::normalize_mac(&target.device_id);
        if !found.iter().any(|d| d.mac == mac) {
            let other = found.first().map(|d| d.name.as_str()).unwrap_or("其他设备");
            return Err(AppError::Invalid(format!(
                "{ip} 上响应的是{other}，与云端设备「{}」不匹配；请核对 IP 是否填错",
                target.name
            )));
        }
    } else if eco == "midea" {
        match tokio::time::timeout(Duration::from_secs(3), tokio::net::TcpStream::connect((ip.as_str(), port))).await {
            Ok(Ok(_)) => {}
            Ok(Err(e)) => {
                return Err(AppError::Invalid(format!("无法连接 {ip}:{port}（{e}）；请确认设备与中枢在同一局域网且 IP 正确")));
            }
            Err(_) => {
                return Err(AppError::Invalid(format!("连接 {ip}:{port} 超时；请确认设备已开机、与中枢在同一局域网且 IP 正确")));
            }
        }
    }
    target.ip = Some(ip);
    target.port = Some(port);
    for d in stored.devices.iter_mut() {
        d.connected = false;
    }

    let hub_arc = hub
        .arc()
        .ok_or_else(|| AppError::Persist("中枢尚未启动适配器调度".into()))?;
    let mut pending: Vec<PendingDevice> = Vec::new();

    if eco == "gree" {
        let mut configs: Vec<GreeDeviceConfig> = Vec::new();
        for d in stored.devices.iter_mut() {
            let Some(ip) = d.ip.clone() else {
                pending.push(PendingDevice {
                    device_id: format!("gree:{}", d.device_id),
                    name: d.name.clone(),
                    kind: d.kind.clone(),
                    model: d.model.clone(),
                    reason: "局域网未发现该设备，请填写 IP".into(),
                });
                continue;
            };
            let key = store
                .get_secret(&format!("account:gree:key:{}", d.device_id))
                .map_err(persist_err)?
                .ok_or_else(|| AppError::Persist("缺少已保存的格力本地密钥".into()))?;
            let encryption = match d.encryption.as_deref() {
                Some("v2") => GreeEncryption::V2,
                Some("v1") => GreeEncryption::V1,
                _ => GreeEncryption::Auto,
            };
            configs.push(GreeDeviceConfig {
                mac: d.device_id.clone(),
                ip,
                port: d.port.unwrap_or(7000),
                name: Some(d.name.clone()),
                key: Some(key),
                encryption,
                model: d.model.clone(),
            });
            d.connected = true;
        }
        if configs.is_empty() {
            return Err(AppError::Invalid("还没有可接入的格力设备地址".into()));
        }
        let cfg = GreeConfig::new(configs).with_home_id(hub.home_id());
        let adapter = GreeAdapter::connect(cfg).await.map_err(|e| {
            for d in stored.devices.iter_mut() {
                d.connected = false;
            }
            AppError::Invalid(format!("格力适配器连接失败：{e}"))
        })?;
        let managed = ManagedAdapter::new(Arc::new(adapter), |a| a.health());
        if hub.has_eco(Eco::Gree) {
            hub_arc.replace_adapter(managed).map_err(AppError::Invalid)?;
        } else {
            let shutdown = hub
                .shutdown_token()
                .ok_or_else(|| AppError::Persist("中枢尚未启动适配器调度".into()))?;
            hub_arc.add_adapter(managed, shutdown).map_err(AppError::Invalid)?;
        }
    } else {
        let mut configs: Vec<MideaDeviceConfig> = Vec::new();
        for d in stored.devices.iter_mut() {
            let kind = match d.kind.as_str() {
                "ac" => MideaKind::Ac,
                "water_heater" => MideaKind::ElectricWaterHeater,
                "gas_water_heater" => MideaKind::GasWaterHeater,
                _ => {
                    pending.push(PendingDevice {
                        device_id: d.device_id.clone(),
                        name: d.name.clone(),
                        kind: d.kind.clone(),
                        model: d.model.clone(),
                        reason: "该设备类型暂未支持本地控制".into(),
                    });
                    continue;
                }
            };
            let Some(ip) = d.ip.clone() else {
                pending.push(PendingDevice {
                    device_id: d.device_id.clone(),
                    name: d.name.clone(),
                    kind: d.kind.clone(),
                    model: d.model.clone(),
                    reason: "局域网未发现该设备（请确认已通电并连接同一 Wi-Fi），可稍后重试或手工填写 IP".into(),
                });
                continue;
            };
            if !d.has_key {
                continue;
            }
            let token = store
                .get_secret(&format!("account:midea:token:{}", d.device_id))
                .map_err(persist_err)?
                .ok_or_else(|| AppError::Persist("缺少已保存的美的 token".into()))?;
            let key = store
                .get_secret(&format!("account:midea:key:{}", d.device_id))
                .map_err(persist_err)?
                .ok_or_else(|| AppError::Persist("缺少已保存的美的 key".into()))?;
            configs.push(MideaDeviceConfig {
                id: format!("midea:{}", d.device_id),
                ip,
                port: d.port.unwrap_or(6444),
                token,
                key,
                kind,
                name: Some(d.name.clone()),
                model: d.model.clone(),
            });
            d.connected = true;
        }
        if configs.is_empty() {
            return Err(AppError::Invalid("还没有可接入的美的设备地址".into()));
        }
        let cfg = MideaConfig::new(hub.home_id(), configs);
        let adapter = MideaAdapter::connect(cfg).map_err(|e| {
            for d in stored.devices.iter_mut() {
                d.connected = false;
            }
            AppError::Invalid(format!("美的适配器连接失败：{e}"))
        })?;
        let managed = ManagedAdapter::new(Arc::new(adapter), |a| a.health());
        if hub.has_eco(Eco::Midea) {
            hub_arc.replace_adapter(managed).map_err(AppError::Invalid)?;
        } else {
            let shutdown = hub
                .shutdown_token()
                .ok_or_else(|| AppError::Persist("中枢尚未启动适配器调度".into()))?;
            hub_arc.add_adapter(managed, shutdown).map_err(AppError::Invalid)?;
        }
    }

    let added = stored.devices.iter().filter(|d| d.connected).count();
    stored.status = if pending.is_empty() { "active".into() } else { "needs_setup".into() };
    stored.note = if pending.is_empty() {
        None
    } else {
        Some(format!(
            "已接入 {} 台设备；{} 台暂未就绪：{}",
            added,
            pending.len(),
            pending.iter().map(|p| format!("{}（{}）", p.name, p.reason)).collect::<Vec<_>>().join("；")
        ))
    };
    stored.renew_error = None;
    save_binding(store, &stored)?;
    info!(eco, device = %wanted, added, "已手工补全 IP 并接入账号设备");
    Ok(BindAccountResult {
        binding: view_of(&stored),
        added_devices: added,
        pending_devices: pending,
        warnings: Vec::new(),
    })
}

pub async fn restore_bound_adapters(store: &Arc<Store>, home_id: &str) -> Vec<ManagedAdapter> {
    let mut out = Vec::new();

    if let Ok(Some(b)) = load_binding(store, "gree") {
        let mut devices = Vec::new();
        for d in b.devices.iter().filter(|d| d.connected) {
            let (Some(ip), Some(key)) = (
                d.ip.clone(),
                store
                    .get_secret(&format!("account:gree:key:{}", d.device_id))
                    .ok()
                    .flatten(),
            ) else {
                warn!(device = %d.device_id, "格力绑定缺少 IP 或 key，已跳过");
                continue;
            };
            let encryption = match d.encryption.as_deref() {
                Some("v2") => GreeEncryption::V2,
                Some("v1") => GreeEncryption::V1,
                _ => GreeEncryption::Auto,
            };
            devices.push(GreeDeviceConfig {
                mac: d.device_id.clone(),
                ip,
                port: d.port.unwrap_or(7000),
                name: Some(d.name.clone()),
                key: Some(key),
                encryption,
                model: d.model.clone(),
            });
        }
        if !devices.is_empty() {
            let cfg = GreeConfig::new(devices).with_home_id(home_id.to_string());
            match GreeAdapter::connect(cfg).await {
                Ok(a) => {
                    info!(
                        devices = adapter_device_count(&b),
                        "已从账号绑定恢复格力适配器"
                    );
                    out.push(ManagedAdapter::new(Arc::new(a), |a| a.health()));
                }
                Err(e) => warn!(error = %e, "恢复格力适配器失败"),
            }
        }
    }

    if let Ok(Some(b)) = load_binding(store, "midea") {
        let mut devices = Vec::new();
        for d in b.devices.iter().filter(|d| d.connected) {
            let kind = match d.kind.as_str() {
                "ac" => MideaKind::Ac,
                "water_heater" => MideaKind::ElectricWaterHeater,
                "gas_water_heater" => MideaKind::GasWaterHeater,
                _ => continue,
            };
            let (Some(ip), Ok(Some(token)), Ok(Some(key))) = (
                d.ip.clone(),
                store.get_secret(&format!("account:midea:token:{}", d.device_id)),
                store.get_secret(&format!("account:midea:key:{}", d.device_id)),
            ) else {
                warn!(device = %d.device_id, "美的绑定缺少 IP、token 或 key，已跳过");
                continue;
            };
            devices.push(MideaDeviceConfig {
                id: format!("midea:{}", d.device_id),
                ip,
                port: d.port.unwrap_or(6444),
                token,
                key,
                kind,
                name: Some(d.name.clone()),
                model: d.model.clone(),
            });
        }
        if !devices.is_empty() {
            let cfg = MideaConfig::new(home_id.to_string(), devices);
            match MideaAdapter::connect(cfg) {
                Ok(a) => {
                    info!(
                        devices = adapter_device_count(&b),
                        "已从账号绑定恢复美的适配器"
                    );
                    out.push(ManagedAdapter::new(Arc::new(a), |a| a.health()));
                }
                Err(e) => warn!(error = %e, "恢复美的适配器失败"),
            }
        }
    }

    if let Ok(Some(mut b)) = load_binding(store, "xiaomi") {
        // 旧绑定没有房间字段：启动时从云端补一次（失败不阻断恢复）。
        if b.devices.iter().any(|d| d.room_name.is_none()) {
            let mut warnings = Vec::new();
            refresh_xiaomi_rooms(store, &mut b, &mut warnings).await;
            for w in &warnings {
                warn!("{w}");
            }
            if let Err(e) = save_binding(store, &b) {
                warn!(error = %e, "保存小米房间信息失败");
            }
        }
        let saved_ip = store.get_setting(XIAOMI_HUB_IP_KEY).ok().flatten();
        let (hub_ip, hub_port) = match saved_ip.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            Some(ip) => match ip.parse::<std::net::Ipv4Addr>() {
                Ok(ip) => (Some(ip), 8883),
                Err(_) => (None, 0),
            },
            None => (None, 0),
        };
        match build_xiaomi_config(store, home_id, hub_ip, hub_port) {
            Ok(cfg) => match XiaomiAdapter::connect(cfg).await {
                Ok(a) => {
                    info!(devices = b.devices.len(), "已从账号绑定恢复小米米家适配器");
                    out.push(ManagedAdapter::new(Arc::new(a), |a| a.health()));
                }
                Err(e) => warn!(error = %e, "恢复小米米家适配器失败（凭证仍保留，可稍后重试续期或重启）"),
            },
            Err(e) => warn!(error = %e, "小米米家绑定缺少 vault 凭据，无法恢复"),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn xiaomi_device_id_uses_ha_prefix_and_migrates_legacy_uuid() {
        let store = Store::open_in_memory().expect("store");
        let fresh = xiaomi_device_id(&store).unwrap();
        assert!(fresh.starts_with("ha."), "fresh id: {fresh}");
        assert_eq!(fresh.len(), 3 + 32);
        assert!(fresh[3..].chars().all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase()));
        let legacy = format!("dwell.{}", uuid::Uuid::new_v4());
        store.set_setting(XIAOMI_DEVICE_ID_KEY, &legacy).unwrap();
        let migrated = xiaomi_device_id(&store).unwrap();
        assert!(migrated.starts_with("ha."));
        assert_eq!(migrated.len(), 35);
        assert!(!migrated.contains('-'));
        assert_eq!(xiaomi_device_id(&store).unwrap(), migrated);
    }

    #[test]
    fn masks_accounts_without_leaking_full_value() {
        assert_eq!(mask_account("13800001234"), "138****1234");
        assert_eq!(mask_account("someone@example.com"), "s***@example.com");
        assert_eq!(mask_account("ab"), "**");
        assert!(!mask_account("13800001234").contains("00001"));
    }

    #[test]
    fn hex_exact_rejects_wrong_length_and_non_hex() {
        assert!(parse_hex_exact(&"ab".repeat(16), 16, "key").is_ok());
        assert!(parse_hex_exact("zz", 16, "key").is_err());
        assert!(parse_hex_exact(&"ab".repeat(15), 16, "key").is_err());
    }

    #[test]
    fn ipv4_validation() {
        assert!(valid_ipv4("192.168.1.20").is_ok());
        assert!(valid_ipv4("999.1.1.1").is_err());
        assert!(valid_ipv4("evil.example").is_err());
    }

    /// 最小 HTTP/1.1 模拟格力云：读取一个请求并返回加密的 `enRes` 信封。
    async fn spawn_mock_gree_cloud() -> String {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind mock gree cloud");
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            loop {
                let Ok((mut sock, _)) = listener.accept().await else {
                    break;
                };
                tokio::spawn(async move {
                    let mut buf = Vec::new();
                    let mut tmp = [0u8; 4096];
                    let header_end = loop {
                        let n = sock.read(&mut tmp).await.unwrap_or(0);
                        if n == 0 {
                            return;
                        }
                        buf.extend_from_slice(&tmp[..n]);
                        if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                            break pos + 4;
                        }
                    };
                    let head = String::from_utf8_lossy(&buf[..header_end]).to_string();
                    let path = head
                        .lines()
                        .next()
                        .and_then(|l| l.split_whitespace().nth(1))
                        .unwrap_or("/")
                        .to_string();
                    let content_len: usize = head
                        .lines()
                        .find_map(|l| {
                            let (k, v) = l.split_once(':')?;
                            k.eq_ignore_ascii_case("content-length")
                                .then(|| v.trim().parse::<usize>().ok())
                                .flatten()
                        })
                        .unwrap_or(0);
                    while buf.len() < header_end + content_len {
                        let n = sock.read(&mut tmp).await.unwrap_or(0);
                        if n == 0 {
                            break;
                        }
                        buf.extend_from_slice(&tmp[..n]);
                    }
                    let body = match path.as_str() {
                        "/App/UserLoginV2" => {
                            serde_json::json!({"r": 200, "uid": "u-1", "token": "tok"})
                        }
                        "/App/GetHomes" => {
                            serde_json::json!({"home": [{"id": 123, "name": "测试的家"}]})
                        }
                        "/App/GetDevsInRoomsOfHomeV2" => serde_json::json!({
                            "rooms": [{"devs": [{
                                "mac": "502cc6a1b2c3",
                                "name": "客厅格力",
                                "key": "00112233445566778899aabbccddeeff",
                                "prodModel": "KFR-35"
                            }]}]
                        }),
                        _ => serde_json::json!({"r": 404, "msg": "not found"}),
                    };
                    let envelope = dwell_account::gree::mock_envelope_for_test(&body);
                    let resp = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                        envelope.len(),
                        envelope
                    );
                    let _ = sock.write_all(resp.as_bytes()).await;
                });
            }
        });
        format!("http://{addr}")
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn gree_bind_fetches_devices_saves_vault_and_adds_adapter() {
        use dwell_api::HubBackend;
        use dwell_core::registry::DeviceRegistry;
        use tokio_util::sync::CancellationToken;

        let base = spawn_mock_gree_cloud().await;
        // 本测试是二进制内唯一读取该变量的用例。
        std::env::set_var("DWELL_GREE_API_BASE", &base);

        let store = Arc::new(Store::open_in_memory().expect("store"));
        let hub = Arc::new(Hub::new(
            DeviceRegistry::new(Default::default()),
            Vec::new(),
            Some(store.clone()),
        ));
        hub.spawn_adapters(CancellationToken::new());
        // 第一步：没有设备地址 → 返回待补全设备，不挂载半成品适配器。
        let first = hub
            .bind_account(BindAccountRequest {
                ecosystem: "gree".into(),
                account: "13800001234".into(),
                password: "secret-pass".into(),
                region: Some("cn".into()),
                addresses: vec![],
                auto_renew: false,
            })
            .await
            .expect("first step succeeds");
        assert_eq!(first.added_devices, 0);
        assert_eq!(first.pending_devices.len(), 1);
        assert_eq!(first.pending_devices[0].device_id, "gree:502cc6a1b2c3");
        assert_eq!(first.binding.status, "needs_setup");
        assert!(!hub.has_eco(Eco::Gree), "待补全时不应挂载适配器");

        // 第二步：补全 IP 后重新提交（仍需密码重新登录云账号）。
        let res = hub
            .bind_account(BindAccountRequest {
                ecosystem: "gree".into(),
                account: "13800001234".into(),
                password: "secret-pass".into(),
                region: Some("cn".into()),
                addresses: vec![DeviceAddress {
                    // 与前端回传的 pending.device_id 一致（带生态前缀）。
                    device_id: "gree:502cc6a1b2c3".into(),
                    ip: "127.0.0.1".into(),
                    port: Some(7000),
                }],
                auto_renew: false,
            })
            .await
            .expect("bind succeeds");
        std::env::remove_var("DWELL_GREE_API_BASE");

        assert_eq!(res.added_devices, 1);
        assert!(res.pending_devices.is_empty());
        assert_eq!(res.binding.ecosystem, "gree");
        assert_eq!(res.binding.account, "138****1234");
        assert_eq!(res.binding.connected_devices, 1);
        assert!(hub.has_eco(Eco::Gree), "适配器应动态加入中枢");

        // 密钥写入 vault，但账号密码不落盘。
        let key = store
            .get_secret("account:gree:key:502cc6a1b2c3")
            .expect("read secret")
            .expect("gree key stored");
        assert_eq!(
            key,
            vec![
                0x00, 0x11, 0x22, 0x33, 0x44, 0x55, 0x66, 0x77, 0x88, 0x99, 0xaa, 0xbb, 0xcc, 0xdd,
                0xee, 0xff
            ]
        );
        let all_settings = store.list_settings().expect("settings");
        assert!(
            all_settings.values().all(|v| !v.contains("secret-pass")),
            "密码不应写入 settings"
        );
        assert!(
            all_settings
                .values()
                .all(|v| !v.contains("0011223344556677")),
            "密钥不应写入 settings"
        );

        // 列表接口读出同一绑定。
        let list = hub.account_bindings().await.expect("list bindings");
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].status, "active");
        assert_eq!(list[0].devices, 1);

        // 同生态再次绑定应被拒绝（不产生第二个适配器）。
        let dup = hub
            .bind_account(BindAccountRequest {
                ecosystem: "gree".into(),
                account: "13900001111".into(),
                password: "x".into(),
                region: None,
                addresses: vec![],
                auto_renew: false,
            })
            .await;
        assert!(dup.is_err());

        // 重启：从绑定与 vault 恢复适配器。
        let restored = restore_bound_adapters(&store, "home-1").await;
        assert_eq!(restored.len(), 1, "重启后应恢复 1 个格力适配器");
    }

    fn renewal_test_binding(eco: &str, now: i64) -> StoredBinding {
        StoredBinding {
            ecosystem: eco.into(),
            account: "13800001234".into(),
            region: "cn".into(),
            bound_at: now,
            status: "active".into(),
            note: None,
            devices: Vec::new(),
            auto_renew: true,
            expires_at: Some(now + 60 * 60 * 1000),
            cert_expires_at: Some(now + 30 * 24 * 60 * 60 * 1000),
            last_renewed_at: Some(now),
            renew_error: None,
            cloud_home_id: None,
            prev_status: None,
        }
    }

    #[test]
    fn renewal_due_respects_token_cert_and_local_intervals() {
        let now = 1_800_000_000_000i64;
        let mut x = renewal_test_binding("xiaomi", now);
        assert!(!renewal_due(&x, now), "令牌与证书都还早，不应续期");
        x.expires_at = Some(now + 10 * 60 * 1000);
        assert!(renewal_due(&x, now), "访问令牌剩余不足 30 分钟应提前刷新");
        x.expires_at = Some(now + 24 * 60 * 60 * 1000);
        x.cert_expires_at = Some(now + 2 * 24 * 60 * 60 * 1000);
        assert!(renewal_due(&x, now), "客户端证书剩余不足 3 天应换证");
        let mut g = renewal_test_binding("gree", now);
        assert!(!renewal_due(&g, now + 24 * 60 * 60 * 1000));
        assert!(renewal_due(&g, now + local_renew_interval_ms() + 1));
        g.auto_renew = false;
        assert!(!renewal_due(&g, now + local_renew_interval_ms() * 10), "未开启自动续期不调度");
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn xiaomi_oauth_bind_stores_credentials_and_renews() {
        use axum::extract::State;
        use axum::routing::{get, post};
        use axum::{Json, Router};
        use dwell_api::HubBackend;
        use dwell_core::registry::DeviceRegistry;
        use std::sync::atomic::{AtomicUsize, Ordering};
        use tokio_util::sync::CancellationToken;

        let key = rcgen::KeyPair::generate().unwrap();
        let cert_pem = rcgen::CertificateParams::new(vec!["mock".into()]).unwrap().self_signed(&key).unwrap().pem();
        let calls = Arc::new(AtomicUsize::new(0));
        #[derive(Clone)]
        struct Mock { cert: String, calls: Arc<AtomicUsize> }
        let m = Mock { cert: cert_pem, calls: calls.clone() };
        let app = Router::new()
            .route("/app/v2/ha/oauth/get_token", get(|State(m): State<Mock>, axum::extract::Query(q): axum::extract::Query<std::collections::HashMap<String, String>>| async move {
                let n = m.calls.fetch_add(1, Ordering::SeqCst) + 1;
                let data: serde_json::Value = serde_json::from_str(&q["data"]).unwrap();
                assert!(data.get("code").is_some() || data.get("refresh_token").is_some());
                Json(serde_json::json!({"code": 0, "result": {"access_token": format!("access-{n}"), "refresh_token": format!("refresh-{n}"), "expires_in": 7200}}))
            }))
            .route("/user/profile", get(|| async { Json(serde_json::json!({"code": 0, "data": {"miliaoNick": "测试米家", "userId": "10001"}})) }))
            .route("/app/v2/homeroom/gethome", post(|| async { Json(serde_json::json!({"code": 0, "result": {"homelist": [{"id": "20002", "name": "测试的家", "uid": "10001", "dids": ["d1", "d2"]}], "has_more": false}})) }))
            .route("/app/v2/home/device_list_page", post(|| async { Json(serde_json::json!({"code": 0, "result": {"list": [
                {"did": "d1", "name": "客厅灯", "model": "yeelink.light.ceiling", "isOnline": true, "local_ip": "192.168.1.20"},
                {"did": "d2", "name": "空调伴侣", "model": "lumi.acpartner.v3", "isOnline": true}
            ], "has_more": false}})) }))
            .route("/app/v2/ha/oauth/get_central_crt", post(|State(m): State<Mock>, Json(body): Json<serde_json::Value>| async move {
                assert!(body["csr"].as_str().map(|s| !s.is_empty()).unwrap_or(false));
                Json(serde_json::json!({"code": 0, "result": {"cert": m.cert}}))
            }))
            .with_state(m);
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap(); });
        let base = format!("http://{addr}");
        // 本二进制内仅本测试读取这些变量。
        std::env::set_var("DWELL_XIAOMI_CLIENT_ID", "mock-client-id");
        std::env::set_var("DWELL_XIAOMI_REDIRECT_URI", "http://127.0.0.1:8787/api/v1/accounts/xiaomi/oauth/callback");
        std::env::set_var("DWELL_XIAOMI_AUTH_BASE", format!("{base}/oauth"));
        std::env::set_var("DWELL_XIAOMI_OAUTH_BASE", &base);
        std::env::set_var("DWELL_XIAOMI_API_BASE", &base);
        std::env::set_var("DWELL_XIAOMI_ACCOUNT_BASE", &base);

        let store = Arc::new(Store::open_in_memory().expect("store"));
        let hub = Arc::new(Hub::new(DeviceRegistry::new(Default::default()), Vec::new(), Some(store.clone())));
        hub.spawn_adapters(CancellationToken::new());

        let start = hub.start_account_oauth(OAuthStartRequest { region: Some("cn".into()) }).await.expect("start");
        assert!(start.auth_url.starts_with(&format!("{base}/oauth/oauth2/authorize?")));
        assert!(start.auth_url.contains("client_id=mock-client-id"));
        assert!(start.auth_url.contains(&format!("state={}", start.state)));
        assert_eq!(start.expires_in_secs, 900);

        // flow_id 与本机流程不匹配必须被拒绝，且不消耗授权码。
        let bad = hub.complete_account_oauth("xiaomi", OAuthCompleteRequest {
            flow_id: Some("not-this-flow".into()), code: Some("mock-code".into()), state: Some("wrong".into()), home_id: None, hub_ip: None,
        }).await;
        assert!(bad.is_err());
        assert_eq!(calls.load(Ordering::SeqCst), 0);

        // 超过有效期的旧授权链接必须被拒绝且不能消耗授权码。
        let fresh: PendingOAuth =
            serde_json::from_str(&store.get_setting(XIAOMI_FLOW_KEY).unwrap().unwrap()).unwrap();
        let mut stale = fresh.clone();
        stale.created_at_ms = now_ms() - OAUTH_FLOW_TTL_MS - 1000;
        store
            .set_setting(XIAOMI_FLOW_KEY, &serde_json::to_string(&stale).unwrap())
            .unwrap();
        let expired = hub.complete_account_oauth("xiaomi", OAuthCompleteRequest {
            flow_id: Some(start.flow_id.clone()), code: Some("mock-code".into()), state: Some(stale.state.clone()), home_id: None, hub_ip: None,
        }).await;
        let expired_msg = expired.expect_err("过期授权链接应被拒绝").to_string();
        assert!(expired_msg.contains("过期"), "unexpected error: {expired_msg}");
        assert_eq!(calls.load(Ordering::SeqCst), 0, "过期流程不应消耗授权码");
        // 恢复有效流程；state 不一致同样拒绝。
        store
            .set_setting(XIAOMI_FLOW_KEY, &serde_json::to_string(&fresh).unwrap())
            .unwrap();
        let bad_state = hub.complete_account_oauth("xiaomi", OAuthCompleteRequest {
            flow_id: Some(start.flow_id.clone()), code: Some("mock-code".into()), state: Some("wrong-state".into()), home_id: None, hub_ip: None,
        }).await;
        assert!(bad_state.is_err());
        assert_eq!(calls.load(Ordering::SeqCst), 0, "state 不一致不应消耗授权码");

        // 有效流程、state 正确、给出的中枢 IP 不可达 → 凭证落盘，并自动退回米家云端模式。
        let callback = format!("http://127.0.0.1:8787/api/v1/accounts/xiaomi/oauth/callback?code=mock-code&state={}", fresh.state);
        let res = hub.complete_account_oauth("xiaomi", OAuthCompleteRequest {
            flow_id: Some(start.flow_id.clone()), code: Some(callback), state: None, home_id: None, hub_ip: Some("127.0.0.1".into()),
        }).await.expect("complete");
        assert_eq!(res.binding.ecosystem, "xiaomi");
        assert_eq!(res.binding.devices, 2);
        assert_eq!(res.binding.status, "active");
        assert!(res.pending_devices.is_empty());
        assert!(res.binding.auto_renew && res.binding.renewable);
        assert!(res.binding.expires_at.unwrap_or(0) > now_ms());
        assert_eq!(required_secret(&store, XIAOMI_ACCESS_TOKEN).unwrap(), "access-1");
        assert_eq!(required_secret(&store, XIAOMI_GROUP_ID).unwrap(), xiaomi::calc_group_id("10001", "20002"));
        assert!(required_secret(&store, XIAOMI_CLIENT_CERT).unwrap().contains("BEGIN CERTIFICATE"));
        assert!(required_secret(&store, XIAOMI_CLIENT_KEY).unwrap().contains("PRIVATE KEY"));
        assert!(store.get_setting(XIAOMI_FLOW_KEY).unwrap().is_none(), "授权流程完成后应清理");
        assert!(hub.has_eco(Eco::Mijia), "中枢不可达时应自动以云端模式接入");
        tokio::time::sleep(std::time::Duration::from_millis(600)).await;
        let health = hub.eco_health(Eco::Mijia).expect("小米适配器已注册");
        assert!(health.connected, "云端模式适配器应已连接: {:?}", health.detail);

        // 同一授权码不能二次使用（流程已清理）。
        let replay = hub.complete_account_oauth("xiaomi", OAuthCompleteRequest {
            flow_id: None, code: Some("mock-code".into()), state: None, home_id: None, hub_ip: None,
        }).await;
        assert!(replay.is_err());

        // 强制续期：刷新访问令牌并轮换证书。
        let view = hub.renew_account("xiaomi").await.expect("renew");
        assert_eq!(view.renew_error, None);
        assert_eq!(required_secret(&store, XIAOMI_ACCESS_TOKEN).unwrap(), "access-2");
        assert_eq!(required_secret(&store, XIAOMI_REFRESH_TOKEN).unwrap(), "refresh-2");
        assert!(view.last_renewed_at.is_some());
        assert_eq!(calls.load(Ordering::SeqCst), 2, "一次授权换取 + 一次刷新");
        server.abort();
    }

    #[test]
    fn xiaomi_cloud_view_hides_gateway_but_keeps_devices_and_channels() {
        let dev = |id: &str, name: &str, kind: &str, model: Option<&str>| StoredDevice {
            device_id: id.into(),
            name: name.into(),
            kind: kind.into(),
            model: model.map(str::to_string),
            ip: None,
            port: None,
            room_id: None,
            room_name: None,
            encryption: None,
            has_key: false,
            connected: true,
        };
        let binding = StoredBinding {
            ecosystem: "xiaomi".into(),
            account: "小米账号".into(),
            region: "cn".into(),
            bound_at: 1,
            status: "active".into(),
            note: None,
            devices: vec![
                dev("1072912151", "Xiaomi 中枢网关", "hub", Some("xiaomi.gateway.hub1")),
                dev("557975889", "吸顶灯", "light", Some("babai.switch.bb103s")),
                dev("557975889.s2", "灯带", "light", Some("babai.switch.bb103s")),
            ],
            auto_renew: true,
            expires_at: None,
            cert_expires_at: None,
            last_renewed_at: None,
            renew_error: None,
            cloud_home_id: None,
            prev_status: None,
        };
        let view = view_of(&binding);
        let ids: Vec<_> = view.cloud_devices.iter().map(|d| d.device_id.as_str()).collect();
        assert_eq!(ids, vec!["557975889", "557975889.s2"]);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn account_discover_contract_validates_and_reports_scanned() {
        let res = discover_account_devices(
            "gree",
            AccountDiscoverRequest {
                subnet: Some("127.0.0.1".into()),
                timeout_ms: Some(200),
            },
        )
        .await
        .expect("discover gree loopback");
        assert!(res.ok);
        assert!(res.scanned.contains(&"127.0.0.1/32".to_string()));
        assert!(res.list.iter().all(|d| d.port != 0 && !d.ip.is_empty()));

        let res = discover_account_devices(
            "midea",
            AccountDiscoverRequest {
                subnet: Some("127.0.0.0/30".into()),
                timeout_ms: Some(200),
            },
        )
        .await
        .expect("discover midea loopback");
        assert!(res.ok);
        assert!(res.scanned.contains(&"127.0.0.0/30".to_string()));

        for bad_eco in ["xiaomi", "mijia", "unknown"] {
            let err = discover_account_devices(bad_eco, AccountDiscoverRequest::default())
                .await
                .unwrap_err();
            assert!(matches!(err, AppError::Invalid(_)), "eco {bad_eco}: {err:?}");
        }
        for bad_subnet in ["not-an-ip", "192.168.1.0/33", "192.168.0.0/16", " , "] {
            let err = discover_account_devices(
                "gree",
                AccountDiscoverRequest {
                    subnet: Some(bad_subnet.into()),
                    timeout_ms: Some(200),
                },
            )
            .await
            .unwrap_err();
            assert!(matches!(err, AppError::Invalid(_)), "subnet {bad_subnet}: {err:?}");
        }
    }

    #[test]
    fn scanned_for_spec_normalizes_targets() {
        assert_eq!(
            scanned_for_spec("192.168.1.50").unwrap(),
            vec!["192.168.1.50/32".to_string()]
        );
        assert_eq!(
            scanned_for_spec("192.168.1.77/24").unwrap(),
            vec!["192.168.1.0/24".to_string()]
        );
        assert_eq!(
            scanned_for_spec("192.168.1.50, 192.168.1.50/32").unwrap(),
            vec!["192.168.1.50/32".to_string()]
        );
        assert!(scanned_for_spec("").is_err());
        assert!(scanned_for_spec("192.168.1.0/33").is_err());
    }

}
