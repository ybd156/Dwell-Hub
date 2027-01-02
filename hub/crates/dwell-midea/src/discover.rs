//! 美的局域网 UDP 自动发现（移植自 `midealan/discover.py` 的 V2/V3 广播应答解析）。
//!
//! 向广播地址的 UDP 6445 / 20086 端口发送 `BROADCAST_MSG`，设备会回一个
//! `5a5a`（V2）或 `8370…5a5a`（V3）帧；帧体用固定 AES-128-ECB 密钥解密后得到
//! 设备 ID、控制端口、SSID（含设备类型）和 MAC。只有拿到设备 ID 才能与云端
//! `applianceCode` 对应，所以这一步不需要账号密码，也不需要用户手填 IP。

use std::net::{IpAddr, Ipv4Addr, SocketAddr, UdpSocket};
use std::time::{Duration, Instant};

use aes::cipher::{BlockDecrypt, KeyInit};
use aes::Aes128;
use base64::Engine as _;

/// 官方 App 扫描广播端口：6445 为当前端口，20086 为兼容旧设备。
pub const BROADCAST_PORTS: [u16; 2] = [6445, 20086];
/// 部分设备固定往这两个端口广播应答。
const FIXED_RECEIVE_PORTS: [u16; 2] = [7083, 15000];
const DISCOVERY_KEY: [u8; 16] = [
    0x6a, 0x92, 0xef, 0x40, 0x6b, 0xad, 0x2f, 0x03, 0x59, 0xba, 0xad, 0x99, 0x41, 0x71, 0xea, 0x6d,
];
const MIN_RESPONSE_LEN: usize = 104;
const MIN_REPLY_LEN: usize = 41;
const UDP_ID_LEN: usize = 16;

/// 参考实现里的 `BROADCAST_MSG`：5a5a 帧头 + 固定挑战数据。
const BROADCAST_MSG: [u8; 72] = [
    0x5A, 0x5A, 0x01, 0x11, 0x48, 0x00, 0x92, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
    0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
    0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x7F, 0x75, 0xBD, 0x6B, 0x3E,
    0x4F, 0x8B, 0x76, 0x2E, 0x84, 0x9C, 0x6E, 0x57, 0x8D, 0x65, 0x90, 0x03, 0x6E, 0x9D, 0x43,
    0x42, 0xA5, 0x0F, 0x1F, 0x56, 0x9E, 0xB8, 0xEC, 0x91, 0x8E, 0x92, 0xE5,
];

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiscoveredDevice {
    /// 与美居云端 `applianceCode` 对应的十进制设备 ID。
    pub device_id: String,
    pub ip: String,
    pub port: u16,
    pub model: String,
    pub sn: String,
    pub mac: Option<String>,
    pub device_type: u8,
    pub udp_version: u32,
    /// udp_version >= 4 的设备走证书/ECDH 新传输层，当前经典 V3 适配器无法直连。
    pub secure_transport: bool,
}

fn aes_ecb_decrypt_pkcs7(data: &[u8]) -> Option<Vec<u8>> {
    if data.is_empty() || data.len() % 16 != 0 {
        return None;
    }
    let cipher = Aes128::new_from_slice(&DISCOVERY_KEY).ok()?;
    let mut out = data.to_vec();
    for chunk in out.chunks_exact_mut(16) {
        cipher.decrypt_block(chunk.into());
    }
    let pad = *out.last()? as usize;
    if pad == 0 || pad > 16 || pad > out.len() || !out[out.len() - pad..].iter().all(|&b| b as usize == pad) {
        return None;
    }
    out.truncate(out.len() - pad);
    Some(out)
}

fn ascii_or_hex(raw: &[u8]) -> String {
    match std::str::from_utf8(raw) {
        Ok(s) => s.trim_matches('\0').trim().to_string(),
        Err(_) => raw.iter().map(|b| format!("{b:02x}")).collect(),
    }
}

fn is_valid_reply(reply: &[u8]) -> bool {
    if reply.len() <= MIN_REPLY_LEN {
        return false;
    }
    let ssid_len = reply[40] as usize;
    if ssid_len == 0 || ssid_len + MIN_REPLY_LEN > reply.len() {
        return false;
    }
    let Ok(raw_ssid) = std::str::from_utf8(&reply[MIN_REPLY_LEN..MIN_REPLY_LEN + ssid_len]) else {
        return false;
    };
    let mut parts = raw_ssid.split('_');
    let _prefix = parts.next();
    let Some(kind) = parts.next() else {
        return false;
    };
    u8::from_str_radix(kind, 16).is_ok()
}

/// 解析解密后的应答体（不含帧头/校验尾）。
fn parse_reply_body(reply: &[u8], device_id: u64, ip: &str) -> Option<DiscoveredDevice> {
    if !is_valid_reply(reply) {
        return None;
    }
    let ssid_len = reply[40] as usize;
    let ssid = std::str::from_utf8(&reply[MIN_REPLY_LEN..MIN_REPLY_LEN + ssid_len]).ok()?;
    let device_type = u8::from_str_radix(ssid.split('_').nth(1)?, 16).ok()?;
    let port = u32::from_le_bytes(reply.get(4..8)?.try_into().ok()?) as u16;
    let model = ascii_or_hex(reply.get(17..25)?);
    let sn = ascii_or_hex(reply.get(8..40)?);
    let mac_start = 63 + ssid_len;
    let mac = reply.get(mac_start..mac_start + 6).map(|m| m.iter().map(|b| format!("{b:02x}")).collect::<String>());
    let base = MIN_REPLY_LEN + ssid_len;
    let udp_version = if reply.len() >= base + 8 {
        u32::from_le_bytes(reply[base + 4..base + 8].try_into().ok()?)
    } else {
        0
    };
    Some(DiscoveredDevice {
        device_id: device_id.to_string(),
        ip: ip.to_string(),
        port: if port == 0 { 6444 } else { port },
        model,
        sn,
        mac,
        device_type,
        udp_version,
        secure_transport: udp_version >= 4,
    })
}

/// 解析一条来自 `addr` 的 UDP 应答。不是美的发现帧或无法解码时返回 `None`。
pub fn parse_response(data: &[u8], addr: SocketAddr) -> Option<DiscoveredDevice> {
    if data.len() < MIN_RESPONSE_LEN {
        return None;
    }
    let mut frame: &[u8] = data;
    if data.starts_with(&[0x5a, 0x5a]) {
        // V2：裸 5a5a 帧。
    } else if data.starts_with(&[0x83, 0x70]) && data.get(8..10) == Some(&[0x5a, 0x5a]) {
        // V3：8 字节 8370 头 + 内层 5a5a 帧 + 16 字节 udp_id 尾（部分固件没有尾）。
        let without_tail = &data[8..data.len().saturating_sub(UDP_ID_LEN)];
        let without_tail_len = u16::from_le_bytes([without_tail[4], without_tail[5]]) as usize;
        frame = if without_tail.len() >= MIN_RESPONSE_LEN && without_tail_len == without_tail.len() {
            without_tail
        } else {
            &data[8..]
        };
        if frame.len() < MIN_RESPONSE_LEN {
            return None;
        }
    } else {
        return None;
    }
    if frame.len() < MIN_RESPONSE_LEN {
        return None;
    }
    let device_id = u64::from_le_bytes(frame[20..26].try_into().ok().map(|b: [u8; 6]| {
        let mut full = [0u8; 8];
        full[..6].copy_from_slice(&b);
        full
    })?);
    let encrypted = &frame[40..frame.len() - 16];
    let reply = aes_ecb_decrypt_pkcs7(encrypted).filter(|r| is_valid_reply(r)).or_else(|| {
        // 2024+ 的部分设备直接广播明文应答体。
        is_valid_reply(encrypted).then(|| encrypted.to_vec())
    })?;
    parse_reply_body(&reply, device_id, &addr.ip().to_string())
}

fn default_local_ipv4() -> Option<Ipv4Addr> {
    let probe = UdpSocket::bind("0.0.0.0:0").ok()?;
    // UDP connect 不发送任何包，只用于让内核选出默认出口网卡的本地地址。
    probe.connect("8.8.8.8:80").ok()?;
    match probe.local_addr().ok()?.ip() {
        IpAddr::V4(ip) => Some(ip),
        IpAddr::V6(_) => None,
    }
}

fn prefix_mask(prefix: u8) -> u32 {
    if prefix == 0 {
        0
    } else {
        u32::MAX << (32 - prefix)
    }
}

/// 本机所有非回环/非链路本地 IPv4 地址（Linux 读 `/proc/net/fib_trie`，失败时用默认出口地址兜底）。
fn local_ipv4_addrs() -> Vec<Ipv4Addr> {
    let mut out: Vec<Ipv4Addr> = Vec::new();
    #[cfg(target_os = "linux")]
    {
        if let Ok(text) = std::fs::read_to_string("/proc/net/fib_trie") {
            let lines: Vec<&str> = text.lines().collect();
            for (idx, line) in lines.iter().enumerate() {
                let t = line.trim();
                let cand = if let Some(rest) = t.strip_prefix("|-- ") {
                    rest
                } else if let Some(rest) = t.strip_prefix("+-- ") {
                    rest
                } else {
                    continue;
                };
                let Ok(ip) = cand.trim().parse::<Ipv4Addr>() else { continue };
                let is_local = lines
                    .get(idx + 1)
                    .map(|next| next.contains("/32 host LOCAL"))
                    .unwrap_or(false);
                if is_local
                    && !ip.is_loopback()
                    && !ip.is_link_local()
                    && !ip.is_unspecified()
                    && !ip.is_broadcast()
                    && !out.contains(&ip)
                {
                    out.push(ip);
                }
            }
        }
    }
    if out.is_empty() {
        if let Some(ip) = default_local_ipv4() {
            if !ip.is_loopback() && !ip.is_unspecified() {
                out.push(ip);
            }
        }
    }
    out
}

/// 内核路由表中直连的 IPv4 子网广播地址（按真实掩码计算，适配 /20、/24 等）。
fn route_broadcasts() -> Vec<Ipv4Addr> {
    let mut out: Vec<Ipv4Addr> = Vec::new();
    #[cfg(target_os = "linux")]
    {
        if let Ok(routes) = std::fs::read_to_string("/proc/net/route") {
            for line in routes.lines().skip(1) {
                let f: Vec<&str> = line.split_whitespace().collect();
                if f.len() < 8 || f[2] != "00000000" {
                    continue;
                }
                let flags = u32::from_str_radix(f[3], 16).unwrap_or(0);
                if flags & 0x1 == 0 {
                    continue;
                }
                let Ok(dest_raw) = u32::from_str_radix(f[1], 16) else { continue };
                let Ok(raw) = u32::from_str_radix(f[7], 16) else { continue };
                let mask = raw.swap_bytes();
                if mask == 0 {
                    continue;
                }
                let network = dest_raw.swap_bytes() & mask;
                let net_ip = Ipv4Addr::from(network);
                if net_ip.is_loopback()
                    || net_ip.is_link_local()
                    || net_ip.is_multicast()
                    || net_ip.is_broadcast()
                {
                    continue;
                }
                let broadcast = Ipv4Addr::from(network | !mask);
                if broadcast != Ipv4Addr::BROADCAST && !out.contains(&broadcast) {
                    out.push(broadcast);
                }
            }
        }
    }
    out
}

/// 本机各网卡所在 `/24` 网段的定向广播地址（`x.x.x.255`）以及真实直连子网广播地址，另含 `255.255.255.255`。
pub fn local_broadcast_targets() -> Vec<Ipv4Addr> {
    let mut out = vec![Ipv4Addr::BROADCAST];
    for ip in local_ipv4_addrs() {
        let [a, b, c, _] = ip.octets();
        let subnet = Ipv4Addr::new(a, b, c, 255);
        if subnet != Ipv4Addr::BROADCAST && !out.contains(&subnet) {
            out.push(subnet);
        }
    }
    for broadcast in route_broadcasts() {
        if !out.contains(&broadcast) {
            out.push(broadcast);
        }
    }
    out
}

/// 自动发现目标：定向广播 + 本机各 `/24` 网段内的单播主机地址（跳过本机）。
pub fn local_scan_targets() -> Vec<Ipv4Addr> {
    let mut out = local_broadcast_targets();
    for ip in local_ipv4_addrs() {
        let [a, b, c, d] = ip.octets();
        for h in 1..=254u8 {
            if h == d {
                continue;
            }
            let target = Ipv4Addr::new(a, b, c, h);
            if !out.contains(&target) {
                out.push(target);
            }
        }
    }
    out
}

fn parse_cidr_targets(part: &str) -> std::io::Result<Vec<Ipv4Addr>> {
    let invalid = |msg: String| std::io::Error::new(std::io::ErrorKind::InvalidInput, msg);
    let Some((addr_s, prefix_s)) = part.split_once('/') else {
        return Err(invalid(format!(
            "invalid CIDR scan target `{part}` (expected `a.b.c.d/prefix`)"
        )));
    };
    let ip: Ipv4Addr = addr_s.trim().parse().map_err(|_| {
        invalid(format!(
            "invalid scan target `{part}` (expected IPv4 `ip` or CIDR `a.b.c.d/prefix`)"
        ))
    })?;
    let prefix: u8 = prefix_s
        .trim()
        .parse()
        .map_err(|_| invalid(format!("invalid CIDR prefix in scan target `{part}`")))?;
    if prefix > 32 {
        return Err(invalid(format!(
            "invalid CIDR prefix /{prefix} in scan target `{part}` (must be 0..=32)"
        )));
    }
    let mask = prefix_mask(prefix);
    let network = u32::from(ip) & mask;
    let broadcast = network | !mask;
    let mut out: Vec<Ipv4Addr> = Vec::new();
    if prefix == 32 {
        out.push(Ipv4Addr::from(network));
        return Ok(out);
    }
    let host_count: u64 = if prefix >= 31 {
        2
    } else {
        (1u64 << (32 - prefix)) - 2
    };
    if host_count > 1024 {
        return Err(invalid(format!(
            "CIDR scan target `{part}` is too large (max /22, 1024 hosts)"
        )));
    }
    if prefix <= 30 {
        out.push(Ipv4Addr::from(broadcast));
        for host in (network + 1)..broadcast {
            out.push(Ipv4Addr::from(host));
        }
    } else {
        for host in network..=broadcast {
            out.push(Ipv4Addr::from(host));
        }
    }
    Ok(out)
}

/// 解析用户传入的扫描目标：支持单 IP、CIDR（如 `192.168.1.0/24`），逗号分隔多个。
///
/// CIDR 会展开为“定向广播地址 + 网段内单播地址”；单网段最多 /22（1024 台主机）。
pub fn expand_scan_targets(spec: &str) -> std::io::Result<Vec<Ipv4Addr>> {
    let invalid = |msg: &str| std::io::Error::new(std::io::ErrorKind::InvalidInput, msg);
    let mut out: Vec<Ipv4Addr> = Vec::new();
    for part in spec.split(',').map(str::trim).filter(|s| !s.is_empty()) {
        if part.contains('/') {
            for ip in parse_cidr_targets(part)? {
                if !out.contains(&ip) {
                    out.push(ip);
                }
            }
            continue;
        }
        let ip: Ipv4Addr = part.parse().map_err(|_| {
            invalid(&format!(
                "invalid scan target `{part}` (expected IPv4 `ip` or CIDR `a.b.c.d/prefix`, multiple targets separated by `,`)"
            ))
        })?;
        if !out.contains(&ip) {
            out.push(ip);
        }
    }
    if out.is_empty() {
        return Err(invalid("empty scan target list"));
    }
    Ok(out)
}

fn drain(sock: &UdpSocket, found: &mut Vec<DiscoveredDevice>, seen: &mut std::collections::HashSet<String>) {
    let mut buf = [0u8; 1024];
    loop {
        match sock.recv_from(&mut buf) {
            Ok((n, addr)) => {
                if let Some(d) = parse_response(&buf[..n], addr) {
                    if seen.insert(d.device_id.clone()) {
                        found.push(d);
                    }
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => break,
            Err(_) => break,
        }
    }
}

/// 向给定目标地址发送美的发现报文（UDP 6445/20086）并收集应答。
///
/// 目标可为广播地址（含定向广播）或单播 IP；应答按 `device_id` 去重。
pub fn discover_targets(
    timeout: Duration,
    targets: &[Ipv4Addr],
) -> std::io::Result<Vec<DiscoveredDevice>> {
    if targets.is_empty() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "empty scan target list",
        ));
    }
    let send_sock = UdpSocket::bind("0.0.0.0:0")?;
    send_sock.set_broadcast(true)?;
    send_sock.set_nonblocking(true)?;
    let mut socks = vec![send_sock];
    for port in FIXED_RECEIVE_PORTS {
        if let Ok(s) = UdpSocket::bind(("0.0.0.0", port)) {
            let _ = s.set_broadcast(true);
            let _ = s.set_nonblocking(true);
            socks.push(s);
        }
    }
    for target in targets {
        for port in BROADCAST_PORTS {
            let _ = socks[0].send_to(&BROADCAST_MSG, (*target, port));
        }
    }
    let deadline = Instant::now() + timeout;
    let mut found = Vec::new();
    let mut seen = std::collections::HashSet::new();
    loop {
        for sock in &socks {
            drain(sock, &mut found, &mut seen);
        }
        if Instant::now() >= deadline {
            break;
        }
        std::thread::sleep(Duration::from_millis(40));
    }
    Ok(found)
}

/// 在本机网卡上做广播 + 定向广播 + `/24` 单播扫描。
fn discover_local(timeout: Duration) -> std::io::Result<Vec<DiscoveredDevice>> {
    discover_targets(timeout, &local_scan_targets())
}

fn is_wsl() -> bool {
    std::env::var_os("WSL_DISTRO_NAME").is_some()
        || std::fs::read_to_string("/proc/version")
            .map(|v| v.to_ascii_lowercase().contains("microsoft"))
            .unwrap_or(false)
}

/// WSL 默认 NAT 网络收不到物理局域网的 UDP 广播；改由 Windows 宿主执行同一份广播探测并回传原始应答。
/// 非 WSL 或找不到 `powershell.exe` 时返回错误，由调用方决定是否忽略。
pub fn discover_via_windows_host(timeout: Duration) -> std::io::Result<Vec<DiscoveredDevice>> {
    discover_via_windows_host_targets(timeout, &[])
}

/// 同 [`discover_via_windows_host`]，但额外向指定目标发送探测（用于显式网段/单 IP，经宿主网络栈发出）。
pub fn discover_via_windows_host_targets(
    timeout: Duration,
    extra_targets: &[Ipv4Addr],
) -> std::io::Result<Vec<DiscoveredDevice>> {
    let msg_hex = BROADCAST_MSG.iter().map(|b| format!("0x{b:02X}")).collect::<Vec<_>>().join(",");
    let timeout_ms = timeout.as_millis().max(500);
    let extra_ps = format!(
        "@({})",
        extra_targets
            .iter()
            .map(|ip| format!("'{ip}'"))
            .collect::<Vec<_>>()
            .join(",")
    );
    let script = format!(
        "$ErrorActionPreference='Stop'\n\
         $msg=[byte[]]({msg_hex})\n\
         $u=New-Object System.Net.Sockets.UdpClient\n\
         $u.EnableBroadcast=$true\n\
         $u.Client.ReceiveTimeout=180\n\
         $targets=New-Object System.Collections.Generic.List[string]\n\
         foreach($a in Get-NetIPAddress -AddressFamily IPv4){{ if($a.IPAddress -like '127.*' -or $a.IPAddress -like '169.254.*'){{continue}}\n\
           $ip=[System.Net.IPAddress]::Parse($a.IPAddress).GetAddressBytes(); $prefix=[int]$a.PrefixLength; $bc=New-Object byte[] 4\n\
           for($i=0;$i -lt 4;$i++){{ $bits=[Math]::Max(0,[Math]::Min(8,$prefix-8*$i)); $mask=[int](256-[Math]::Pow(2,8-$bits)); $bc[$i]=[byte]($ip[$i] -bor (255-$mask)) }}\n\
           $t=\"$($bc[0]).$($bc[1]).$($bc[2]).$($bc[3])\"; if(-not $targets.Contains($t)){{$targets.Add($t)}} }}\n\
         if(-not $targets.Contains('255.255.255.255')){{$targets.Add('255.255.255.255')}}\n\
         foreach($t in $targets){{ foreach($port in @(6445,20086)){{ try {{ $ep=New-Object System.Net.IPEndPoint([System.Net.IPAddress]::Parse($t),[int]$port); [void]$u.Send($msg,$msg.Length,$ep) }} catch {{}} }} }}\n\
         foreach($a in Get-NetIPAddress -AddressFamily IPv4){{ if([int]$a.PrefixLength -ne 24){{continue}}; $ip=[System.Net.IPAddress]::Parse($a.IPAddress).GetAddressBytes(); if($ip[0] -eq 127 -or ($ip[0] -eq 169 -and $ip[1] -eq 254)){{continue}}; $net=\"$($ip[0]).$($ip[1]).$($ip[2]).\"; foreach($h in 1..254){{ if($h -eq [int]$ip[3]){{continue}}; $t=$net+$h; foreach($port in @(6445,20086)){{ try {{ $ep=New-Object System.Net.IPEndPoint([System.Net.IPAddress]::Parse($t),[int]$port); [void]$u.Send($msg,$msg.Length,$ep) }} catch {{}} }} }} }}\n\
         foreach($t in {extra_ps}){{ foreach($port in @(6445,20086)){{ try {{ $ep=New-Object System.Net.IPEndPoint([System.Net.IPAddress]::Parse($t),[int]$port); [void]$u.Send($msg,$msg.Length,$ep) }} catch {{}} }} }}\n\
         $deadline=(Get-Date).AddMilliseconds({timeout_ms})\n\
         $remote=New-Object System.Net.IPEndPoint([System.Net.IPAddress]::Any,0)\n\
         while((Get-Date) -lt $deadline){{ try {{ $r=$u.Receive([ref]$remote); $hex=([BitConverter]::ToString($r)) -replace '-',''; Write-Output (\"FOUND|\" + $remote.Address.ToString() + \"|\" + $remote.Port + \"|\" + $hex) }} catch {{ Start-Sleep -Milliseconds 40 }} }}\n"
    );
    let utf16: Vec<u8> = script.encode_utf16().flat_map(|u| u.to_le_bytes()).collect();
    let encoded = base64::engine::general_purpose::STANDARD.encode(utf16);
    let output = std::process::Command::new("powershell.exe")
        .args(["-NoProfile", "-NonInteractive", "-EncodedCommand", &encoded])
        .output()?;
    let text = String::from_utf8_lossy(&output.stdout);
    if !output.status.success() || text.trim().is_empty() {
        let err: String = String::from_utf8_lossy(&output.stderr).chars().take(300).collect();
        tracing::warn!(status = ?output.status, stdout_bytes = output.stdout.len(), stderr = %err, "Windows 宿主发现脚本未返回有效结果");
    }
    let mut found = Vec::new();
    let mut seen = std::collections::HashSet::new();
    for line in text.lines() {
        let line = line.trim();
        let mut parts = line.split('|');
        if parts.next() != Some("FOUND") {
            continue;
        }
        let (Some(ip), Some(port), Some(hex)) = (parts.next(), parts.next(), parts.next()) else { continue };
        let Ok(port) = port.parse::<u16>() else { continue };
        let Ok(ip) = ip.parse::<IpAddr>() else { continue };
        let bytes: Option<Vec<u8>> = hex
            .as_bytes()
            .chunks_exact(2)
            .map(|p| u8::from_str_radix(std::str::from_utf8(p).ok()?, 16).ok())
            .collect();
        let Some(bytes) = bytes else { continue };
        if let Some(d) = parse_response(&bytes, SocketAddr::new(ip, port)) {
            if seen.insert(d.device_id.clone()) {
                found.push(d);
            }
        }
    }
    tracing::debug!(count = found.len(), "Windows 宿主发现完成");
    Ok(found)
}

/// 同步广播扫描；建议在 `spawn_blocking` 中调用。超时后返回所有应答设备。
///
/// WSL NAT 下物理局域网广播到不了 Linux 侧，因此优先让 Windows 宿主代发；其余环境直接本机广播。
pub fn discover(timeout: Duration) -> std::io::Result<Vec<DiscoveredDevice>> {
    if is_wsl() {
        match discover_via_windows_host(timeout) {
            Ok(found) if !found.is_empty() => return Ok(found),
            Ok(_) => {}
            Err(e) => tracing::debug!(error = %e, "Windows 宿主发现不可用，回退本机广播"),
        }
        return discover_local(Duration::from_millis(800));
    }
    discover_local(timeout)
}

#[cfg(test)]
mod tests {
    use super::*;
    use aes::cipher::BlockEncrypt;

    fn build_reply(device_id: u64, port: u16, ssid: &str, plaintext: bool) -> Vec<u8> {
        let mut body = vec![0u8; 63 + ssid.len() + 6 + 8];
        body[4..8].copy_from_slice(&(port as u32).to_le_bytes());
        body[8..12].copy_from_slice(b"TEST");
        body[17..21].copy_from_slice(b"KFR1");
        body[40] = ssid.len() as u8;
        body[41..41 + ssid.len()].copy_from_slice(ssid.as_bytes());
        let mac_at = 63 + ssid.len();
        body[mac_at..mac_at + 6].copy_from_slice(&[0xaa, 0xbb, 0xcc, 0xdd, 0xee, 0xff]);
        let base = 41 + ssid.len();
        body[base + 4..base + 8].copy_from_slice(&3u32.to_le_bytes());
        let payload = if plaintext {
            body
        } else {
            let pad = 16 - body.len() % 16;
            body.resize(body.len() + pad, pad as u8);
            let cipher = Aes128::new_from_slice(&DISCOVERY_KEY).unwrap();
            for chunk in body.chunks_exact_mut(16) {
                cipher.encrypt_block(chunk.into());
            }
            body
        };
        let mut frame = vec![0u8; 40];
        frame[20..26].copy_from_slice(&device_id.to_le_bytes()[..6]);
        frame.extend_from_slice(&payload);
        frame.extend_from_slice(&[0u8; 16]);
        let mut out = vec![0x5a, 0x5a];
        out.extend_from_slice(&frame[2..]);
        out
    }

    #[test]
    fn parses_encrypted_and_plaintext_v2_replies() {
        let addr: SocketAddr = "192.168.1.50:6445".parse().unwrap();
        let id = 151_732_605_197_068u64;
        for plaintext in [false, true] {
            let frame = build_reply(id, 6444, "net_ac_1234", plaintext);
            let d = parse_response(&frame, addr).expect("should parse discovery reply");
            assert_eq!(d.device_id, id.to_string());
            assert_eq!(d.ip, "192.168.1.50");
            assert_eq!(d.port, 6444);
            assert_eq!(d.device_type, 0xac);
            assert_eq!(d.model, "KFR1");
            assert_eq!(d.mac.as_deref(), Some("aabbccddeeff"));
            assert_eq!(d.udp_version, 3);
            assert!(!d.secure_transport);
        }
        assert!(parse_response(&[0u8; 104], addr).is_none());
        assert!(parse_response(b"hello", addr).is_none());
    }

    #[test]
    #[ignore = "需要真实局域网与美的设备"]
    fn live_discover() {
        let found = discover(Duration::from_secs(5)).unwrap();
        println!("{found:#?}");
        assert!(!found.is_empty(), "未发现美的设备");
    }

    #[test]
    fn expand_scan_targets_handles_cidr_single_ip_and_errors() {
        let cidr = expand_scan_targets("192.168.1.0/24").expect("valid /24");
        assert_eq!(cidr.len(), 255, "/24 should expand to broadcast + 254 hosts");
        assert!(cidr.contains(&Ipv4Addr::new(192, 168, 1, 255)));
        assert!(cidr.contains(&Ipv4Addr::new(192, 168, 1, 1)));
        assert!(cidr.contains(&Ipv4Addr::new(192, 168, 1, 254)));
        assert!(!cidr.contains(&Ipv4Addr::new(192, 168, 1, 0)));

        let single = expand_scan_targets("192.168.1.50").expect("single ip");
        assert_eq!(single, vec![Ipv4Addr::new(192, 168, 1, 50)]);

        let multi = expand_scan_targets("192.168.1.50, 10.0.0.0/32").expect("multi");
        assert_eq!(multi.len(), 2);
        assert!(multi.contains(&Ipv4Addr::new(10, 0, 0, 0)));

        for bad in ["192.168.0.0/16", "192.168.1.0/33", "not-an-ip", " , "] {
            let err = expand_scan_targets(bad).unwrap_err();
            assert_eq!(err.kind(), std::io::ErrorKind::InvalidInput, "input: {bad}");
        }
    }

    #[test]
    fn local_scan_targets_cover_broadcast_and_unicast() {
        let broadcast = local_broadcast_targets();
        assert!(broadcast.contains(&Ipv4Addr::BROADCAST));
        for ip in local_ipv4_addrs() {
            let o = ip.octets();
            let directed = Ipv4Addr::new(o[0], o[1], o[2], 255);
            assert!(broadcast.contains(&directed), "missing directed broadcast {directed}");
        }
        let targets = local_scan_targets();
        for b in &broadcast {
            assert!(targets.contains(b));
        }
        for ip in local_ipv4_addrs() {
            let o = ip.octets();
            let host = Ipv4Addr::new(o[0], o[1], o[2], 1);
            assert!(targets.contains(&host), "missing unicast probe {host}");
        }
        let mut sorted = targets.clone();
        sorted.sort();
        sorted.dedup();
        assert_eq!(sorted.len(), targets.len());
    }

    #[test]
    fn discover_targets_validates_and_finds_local_responder() {
        let err = discover_targets(Duration::from_millis(50), &[]).unwrap_err();
        assert_eq!(err.kind(), std::io::ErrorKind::InvalidInput);

        // 美的发现端口固定为 UDP 6445/20086；若本地 6445 被占用则跳过应答断言。
        let Ok(responder) = UdpSocket::bind(("127.0.0.1", 6445)) else {
            return;
        };
        responder
            .set_read_timeout(Some(Duration::from_secs(2)))
            .unwrap();
        let id = 151_732_605_197_068u64;
        let handle = std::thread::spawn(move || {
            let mut buf = [0u8; 128];
            if let Ok((n, peer)) = responder.recv_from(&mut buf) {
                assert_eq!(&buf[..n.min(2)], &[0x5a, 0x5a]);
                let reply = build_reply(id, 6444, "net_ac_1234", false);
                let _ = responder.send_to(&reply, peer);
            }
        });
        let found = discover_targets(Duration::from_millis(600), &[Ipv4Addr::LOCALHOST])
            .expect("discover_targets");
        let _ = handle.join();
        assert!(
            found.iter().any(|d| d.device_id == id.to_string() && d.ip == "127.0.0.1" && d.port == 6444),
            "expected local mock responder in {found:?}"
        );
    }
}
