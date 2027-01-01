//! UDP 7000 设备发现（scan）。
//!
//! 流程（`gree-remote/PythonCLI/gree.py` 的 `scan`）：向广播地址发送明文 `{"t":"scan"}`，
//! 设备以 **通用密钥加密的 `t:"pack"` 信封** 回应，解密后的 JSON 含 `mac`/`name`/`key`（设备 key）等。
//! 本模块只解析 `mac`/`name`/`model`，不保存设备 key（key 由适配器绑定流程获取）。

use std::net::{IpAddr, SocketAddr};
use std::time::Duration;

use base64::Engine as _;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::net::UdpSocket;

use crate::crypto::GreeError;
use crate::encryption::{CipherVersion, GreeCipher, GreeEncryption};
use crate::pack::json_from_pack_bytes;
use crate::wire;

/// 默认扫描目标：受限广播地址 + 本机回环（便于同一主机上的 mock / 本机测试）。
pub const DEFAULT_SCAN_TARGETS: &[&str] = &["255.255.255.255:7000", "127.0.0.1:7000"];

/// 扫描请求明文。
pub const SCAN_REQUEST: &[u8] = br#"{"t":"scan"}"#;

/// 扫描到的一台格力设备。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiscoveredGree {
    /// 12 位小写十六进制 MAC（无冒号）。
    pub mac: String,
    /// 回包来源 IP。
    pub ip: String,
    /// 回包来源 UDP 端口（通常为 7000；mock 使用临时端口）。
    pub port: u16,
    /// 设备广播名（`pack.name`）；缺失时回退为 `格力空调 <MAC 后 4 位>`。
    pub name: String,
    /// 加密版本提示：回包信封带 `tag`（GCM）→ `Some(V2)`；否则 `None`（V1 或未知）。
    /// 注意：真实设备的扫描回包由设备用 **通用密钥** 加密，`Auto` 模式无需此提示即可自动判定。
    pub encryption_hint: Option<GreeEncryption>,
}

/// 规范化 MAC：只保留十六进制字符并转小写（`A1:B2:...` → `a1b2...`）。
pub fn normalize_mac(raw: &str) -> String {
    raw.chars()
        .filter(|c| c.is_ascii_hexdigit())
        .map(|c| c.to_ascii_lowercase())
        .collect()
}

/// 解析一个扫描回包（UDP 载荷 + 来源地址）。纯函数，便于单测。
///
/// 任何畸形/无关/无法解密的回包都返回 `Err`，绝不 panic。
pub fn parse_scan_reply(data: &[u8], src: SocketAddr) -> Result<DiscoveredGree, GreeError> {
    let value = wire::parse_json_prefix(data)?;
    let obj = value
        .as_object()
        .ok_or_else(|| GreeError::Protocol("scan reply is not a JSON object".into()))?;
    let t = obj.get("t").and_then(Value::as_str).unwrap_or("");
    if t != "pack" {
        return Err(GreeError::Protocol(format!("not a scan reply (t={t:?})")));
    }
    let envelope = wire::envelope_pack(&value)?;
    // 扫描回包总是由设备的“通用密钥”加密：V1 用通用 V1 密钥（无 tag），V2 用通用 V2 密钥（带 tag）。
    // 对应 gree.py `decrypt_pack_data`：发现 tag 且当前是通用 V1 密钥时切换到通用 V2 密钥。
    let version = if envelope.tag.is_some() {
        CipherVersion::V2
    } else {
        CipherVersion::V1
    };
    let plain = GreeCipher::generic(version).decrypt(&envelope)?;
    let pack = json_from_pack_bytes(&plain)?;
    let pack_obj = pack
        .as_object()
        .ok_or_else(|| GreeError::Protocol("scan reply pack is not an object".into()))?;
    let raw_mac = pack_obj
        .get("mac")
        .and_then(Value::as_str)
        .or_else(|| obj.get("cid").and_then(Value::as_str))
        .unwrap_or("");
    let mac = normalize_mac(raw_mac);
    if mac.len() != 12 {
        return Err(GreeError::Protocol(format!(
            "scan reply has no usable MAC (got `{raw_mac}`)"
        )));
    }
    let name = pack_obj
        .get("name")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| format!("格力空调 {}", &mac[mac.len() - 4..]));
    let encryption_hint = match version {
        CipherVersion::V2 => Some(GreeEncryption::V2),
        CipherVersion::V1 => None,
    };
    Ok(DiscoveredGree {
        mac,
        ip: src.ip().to_string(),
        port: src.port(),
        name,
        encryption_hint,
    })
}

fn parse_targets(broadcast_addr: Option<&str>) -> Result<Vec<SocketAddr>, GreeError> {
    let mut out: Vec<SocketAddr> = Vec::new();
    match broadcast_addr {
        None => {
            for t in DEFAULT_SCAN_TARGETS {
                let sa: SocketAddr = t.parse().map_err(|e| {
                    GreeError::Invalid(format!("internal scan target `{t}` is invalid: {e}"))
                })?;
                out.push(sa);
            }
        }
        Some(spec) => {
            for part in spec.split(',').map(str::trim).filter(|s| !s.is_empty()) {
                let sa = if let Ok(sa) = part.parse::<SocketAddr>() {
                    sa
                } else if let Ok(ip) = part.parse::<IpAddr>() {
                    SocketAddr::new(ip, wire::DEFAULT_PORT)
                } else {
                    return Err(GreeError::Invalid(format!(
                        "invalid scan target `{part}` (expected `ip` or `ip:port`, multiple targets separated by `,`)"
                    )));
                };
                out.push(sa);
            }
            if out.is_empty() {
                return Err(GreeError::Invalid("empty scan target list".into()));
            }
        }
    }
    Ok(out)
}

fn is_wsl() -> bool {
    std::env::var_os("WSL_DISTRO_NAME").is_some()
        || std::fs::read_to_string("/proc/version")
            .map(|v| v.to_ascii_lowercase().contains("microsoft"))
            .unwrap_or(false)
}

/// WSL NAT 下收不到物理网卡的 UDP 广播，改由 Windows 宿主向各网卡定向广播并对 `/24` 网段做单播探测。
/// 回包由 Rust 侧按正常协议解析（解密/校验都在 `parse_scan_reply` 完成）。
pub fn scan_via_windows_host(timeout: Duration) -> Result<Vec<DiscoveredGree>, GreeError> {
    let timeout_ms = timeout.as_millis().max(500);
    let script = r#"$ErrorActionPreference='Stop'
$msg=[System.Text.Encoding]::ASCII.GetBytes('{"t":"scan"}')
$u=New-Object System.Net.Sockets.UdpClient
$u.EnableBroadcast=$true
$u.Client.ReceiveTimeout=180
$targets=New-Object System.Collections.Generic.List[string]
foreach($a in Get-NetIPAddress -AddressFamily IPv4){ if($a.IPAddress -like '127.*' -or $a.IPAddress -like '169.254.*'){continue}; $ip=[System.Net.IPAddress]::Parse($a.IPAddress).GetAddressBytes(); $prefix=[int]$a.PrefixLength; $bc=New-Object byte[] 4; for($i=0;$i -lt 4;$i++){ $bits=[Math]::Max(0,[Math]::Min(8,$prefix-8*$i)); $mask=[int](256-[Math]::Pow(2,8-$bits)); $bc[$i]=[byte]($ip[$i] -bor (255-$mask)) }; $t="$($bc[0]).$($bc[1]).$($bc[2]).$($bc[3])"; if(-not $targets.Contains($t)){$targets.Add($t)} }
if(-not $targets.Contains('255.255.255.255')){$targets.Add('255.255.255.255')}
foreach($t in $targets){ try{$ep=New-Object System.Net.IPEndPoint([System.Net.IPAddress]::Parse($t),7000);[void]$u.Send($msg,$msg.Length,$ep)}catch{} }
foreach($a in Get-NetIPAddress -AddressFamily IPv4){ if([int]$a.PrefixLength -ne 24){continue}; $ip=[System.Net.IPAddress]::Parse($a.IPAddress).GetAddressBytes(); if($ip[0] -eq 127 -or ($ip[0] -eq 169 -and $ip[1] -eq 254)){continue}; $net="$($ip[0]).$($ip[1]).$($ip[2])."; foreach($h in 1..254){ if($h -eq [int]$ip[3]){continue}; $t=$net+$h; try{$ep=New-Object System.Net.IPEndPoint([System.Net.IPAddress]::Parse($t),7000);[void]$u.Send($msg,$msg.Length,$ep)}catch{} } }
$deadline=(Get-Date).AddMilliseconds(__TIMEOUT_MS__); $remote=New-Object System.Net.IPEndPoint([System.Net.IPAddress]::Any,0)
while((Get-Date) -lt $deadline){ try{$r=$u.Receive([ref]$remote);$hex=([BitConverter]::ToString($r)) -replace '-','';Write-Output ("FOUND|"+$remote.Address.ToString()+"|"+$remote.Port+"|"+$hex)}catch{Start-Sleep -Milliseconds 40} }
"#.replace("__TIMEOUT_MS__", &timeout_ms.to_string());
    let utf16: Vec<u8> = script.encode_utf16().flat_map(|u| u.to_le_bytes()).collect();
    let encoded = base64::engine::general_purpose::STANDARD.encode(utf16);
    let output = std::process::Command::new("powershell.exe")
        .args(["-NoProfile", "-NonInteractive", "-EncodedCommand", &encoded])
        .output()?;
    let text = String::from_utf8_lossy(&output.stdout);
    let mut found: Vec<DiscoveredGree> = Vec::new();
    for line in text.lines() {
        let mut parts = line.trim().split('|');
        if parts.next() != Some("FOUND") {
            continue;
        }
        let (Some(ip), Some(port), Some(hex)) = (parts.next(), parts.next(), parts.next()) else { continue };
        let Ok(ip) = ip.parse::<IpAddr>() else { continue };
        let Ok(port) = port.parse::<u16>() else { continue };
        let bytes: Option<Vec<u8>> = hex
            .as_bytes()
            .chunks_exact(2)
            .map(|p| u8::from_str_radix(std::str::from_utf8(p).ok()?, 16).ok())
            .collect();
        let Some(bytes) = bytes else { continue };
        match parse_scan_reply(&bytes, SocketAddr::new(ip, port)) {
            Ok(d) => {
                if !found.iter().any(|f| f.mac == d.mac && f.ip == d.ip && f.port == d.port) {
                    found.push(d);
                }
            }
            Err(e) => tracing::debug!(%ip, error = %e, "dwell-gree: ignoring malformed host scan reply"),
        }
    }
    if found.is_empty() {
        return Err(GreeError::Timeout(
            "no Gree device answered the Windows host UDP 7000 scan before the timeout".into(),
        ));
    }
    Ok(found)
}

/// 发送扫描并收集在 `timeout` 内响应的设备。
///
/// - `broadcast_addr`：
///   - `None`：向 `255.255.255.255:7000` 与 `127.0.0.1:7000` 广播/发送（受限广播只在同一网段生效）；
///   - `Some("192.168.1.255")` / `Some("192.168.1.255:7000")`：定向广播到指定网段；
///   - `Some("127.0.0.1:45678")`：定向单播（mock 测试用）；
///   - 逗号分隔可指定多个目标（`"192.168.1.255,10.0.0.255:7000"`）。
/// - 同一 `mac+ip+port` 只保留一次；畸形回包被忽略（debug 日志）。
/// - 没有任何有效回包 → [`GreeError::Timeout`]，消息中提示可能原因（离线 / 跨网段 / 新固件仅云控）。
/// - 发送全部失败 → [`GreeError::Io`]。
pub async fn scan(
    timeout: Duration,
    broadcast_addr: Option<&str>,
) -> Result<Vec<DiscoveredGree>, GreeError> {
    if timeout.is_zero() {
        return Err(GreeError::Invalid(
            "scan timeout must be greater than zero".into(),
        ));
    }
    if broadcast_addr.is_none() && is_wsl() {
        match tokio::task::spawn_blocking(move || scan_via_windows_host(timeout)).await {
            Ok(Ok(found)) if !found.is_empty() => return Ok(found),
            Ok(Ok(_)) => {}
            Ok(Err(e)) => tracing::debug!(error = %e, "dwell-gree: Windows 宿主扫描未发现设备，回退本机广播"),
            Err(e) => tracing::debug!(error = %e, "dwell-gree: Windows 宿主扫描任务异常，回退本机广播"),
        }
    }
    let targets = parse_targets(broadcast_addr)?;
    let socket = UdpSocket::bind(("0.0.0.0", 0)).await?;
    socket.set_broadcast(true)?;
    let mut sent_any = false;
    let mut last_send_err: Option<std::io::Error> = None;
    for target in &targets {
        match socket.send_to(SCAN_REQUEST, target).await {
            Ok(_) => sent_any = true,
            Err(e) => {
                tracing::debug!(%target, error = %e, "dwell-gree: scan probe send failed");
                last_send_err = Some(e);
            }
        }
    }
    if !sent_any {
        return Err(GreeError::Io(last_send_err.unwrap_or_else(|| {
            std::io::Error::other("scan probe could not be sent")
        })));
    }
    let deadline = tokio::time::Instant::now() + timeout;
    let mut buf = vec![0u8; 2048];
    let mut found: Vec<DiscoveredGree> = Vec::new();
    loop {
        let now = tokio::time::Instant::now();
        if now >= deadline {
            break;
        }
        match tokio::time::timeout_at(deadline, socket.recv_from(&mut buf)).await {
            Err(_) => break,
            Ok(Err(e)) => {
                // 例如 ICMP 端口不可达；继续等到 deadline。
                tracing::debug!(error = %e, "dwell-gree: scan recv error");
            }
            Ok(Ok((n, src))) => match parse_scan_reply(&buf[..n], src) {
                Ok(d) => {
                    if !found
                        .iter()
                        .any(|f| f.mac == d.mac && f.ip == d.ip && f.port == d.port)
                    {
                        found.push(d);
                    }
                }
                Err(e) => {
                    tracing::debug!(%src, error = %e, "dwell-gree: ignoring malformed scan reply")
                }
            },
        }
    }
    if found.is_empty() {
        return Err(GreeError::Timeout(
            "no Gree device answered the UDP 7000 scan before the timeout; the unit may be powered off, on another \
             subnet (use a directed broadcast address), or a newer firmware (e.g. Clivia v2.12+) that disables local \
             UDP control and only works through Gree cloud MQTT"
                .into(),
        ));
    }
    Ok(found)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::encryption::GreeCipher;
    use crate::wire::encode_request;
    use serde_json::json;

    fn src() -> SocketAddr {
        "192.168.1.50:7000".parse().unwrap()
    }

    fn scan_reply(version: CipherVersion, inner: &Value) -> Vec<u8> {
        let cipher = GreeCipher::generic(version);
        encode_request("a1b2c3d4e5f6", 1, &cipher, inner.to_string().as_bytes()).unwrap()
    }

    #[test]
    fn normalize_mac_strips_separators_and_lowercases() {
        assert_eq!(normalize_mac("A1:B2:C3:D4:E5:F6"), "a1b2c3d4e5f6");
        assert_eq!(normalize_mac("a1-b2-c3-d4-e5-f6"), "a1b2c3d4e5f6");
        assert_eq!(normalize_mac("zz"), "");
    }

    #[test]
    fn parses_v1_scan_reply() {
        let inner = json!({"t":"dev","cid":"a1b2c3d4e5f6","mac":"a1b2c3d4e5f6","name":"客厅空调","brand":"gree","ver":"V1.0"});
        let d = parse_scan_reply(&scan_reply(CipherVersion::V1, &inner), src()).unwrap();
        assert_eq!(d.mac, "a1b2c3d4e5f6");
        assert_eq!(d.ip, "192.168.1.50");
        assert_eq!(d.port, 7000);
        assert_eq!(d.name, "客厅空调");
        assert_eq!(d.encryption_hint, None);
    }

    #[test]
    fn parses_v2_scan_reply_with_hint_and_uppercase_mac() {
        let inner =
            json!({"t":"dev","mac":"A1:B2:C3:D4:E5:F6","name":"卧室","key":"secretkey1234567"});
        let d = parse_scan_reply(&scan_reply(CipherVersion::V2, &inner), src()).unwrap();
        assert_eq!(d.mac, "a1b2c3d4e5f6");
        assert_eq!(d.name, "卧室");
        assert_eq!(d.encryption_hint, Some(GreeEncryption::V2));
    }

    #[test]
    fn name_falls_back_when_missing_or_blank() {
        let inner = json!({"t":"dev","mac":"a1b2c3d4e5f6","name":"  "});
        let d = parse_scan_reply(&scan_reply(CipherVersion::V1, &inner), src()).unwrap();
        assert_eq!(d.name, "格力空调 e5f6");
        let inner = json!({"t":"dev","mac":"a1b2c3d4e5f6"});
        let d = parse_scan_reply(&scan_reply(CipherVersion::V1, &inner), src()).unwrap();
        assert_eq!(d.name, "格力空调 e5f6");
    }

    #[test]
    fn malformed_scan_replies_are_errors_not_panics() {
        let cases: Vec<Vec<u8>> = vec![
            b"".to_vec(),
            b"garbage".to_vec(),
            b"{\"t\":\"scan\"}".to_vec(),
            b"{\"t\":\"pack\"}".to_vec(),
            b"{\"t\":\"pack\",\"pack\":\"!!!not-base64!!!\"}".to_vec(),
            // 合法信封但明文不是 JSON
            encode_request("x", 1, &GreeCipher::generic(CipherVersion::V1), b"not json").unwrap(),
            // 合法信封但缺 mac
            scan_reply(CipherVersion::V1, &json!({"t":"dev","name":"x"})),
            // 合法信封但 mac 不合法
            scan_reply(CipherVersion::V1, &json!({"t":"dev","mac":"zzzz"})),
            // V2 信封被篡改 tag
            {
                let mut v = scan_reply(CipherVersion::V2, &json!({"t":"dev","mac":"a1b2c3d4e5f6"}));
                let mut json: Value = serde_json::from_slice(&v).unwrap();
                json["tag"] = json!("AAAAAAAAAAAAAAAAAAAAAA==");
                v = json.to_string().into_bytes();
                v
            },
        ];
        for c in cases {
            assert!(parse_scan_reply(&c, src()).is_err());
        }
    }

    #[tokio::test]
    async fn scan_validates_arguments() {
        assert!(matches!(
            scan(Duration::ZERO, Some("127.0.0.1:1")).await,
            Err(GreeError::Invalid(_))
        ));
        assert!(matches!(
            scan(Duration::from_millis(50), Some("not-an-ip")).await,
            Err(GreeError::Invalid(_))
        ));
        assert!(matches!(
            scan(Duration::from_millis(50), Some(" , ")).await,
            Err(GreeError::Invalid(_))
        ));
    }

    #[tokio::test]
    async fn scan_without_responders_times_out_with_hint() {
        // 绑定一个本地端口但不回应，向它扫描应超时并带提示。
        let silent = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let addr = silent.local_addr().unwrap();
        let t0 = std::time::Instant::now();
        let err = scan(Duration::from_millis(150), Some(&addr.to_string()))
            .await
            .unwrap_err();
        match err {
            GreeError::Timeout(msg) => {
                assert!(
                    msg.contains("UDP 7000"),
                    "hint should mention UDP 7000: {msg}"
                );
                assert!(
                    msg.to_lowercase().contains("cloud"),
                    "hint should mention cloud-only firmware: {msg}"
                );
            }
            other => panic!("expected Timeout, got {other:?}"),
        }
        assert!(t0.elapsed() < Duration::from_secs(2));
    }

    #[tokio::test]
    #[ignore = "需要真实局域网与格力设备"]
    async fn live_scan() {
        let found = scan(Duration::from_secs(4), None).await.unwrap();
        println!("{found:#?}");
        assert!(!found.is_empty(), "未发现格力设备");
    }
}
