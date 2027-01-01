//! 小米中枢网关 mDNS 发现与 TXT `profile` 解析。
//!
//! 协议依据（unihome `central-protocol.md`）：
//! - mDNS 服务类型 `_miot-central._tcp.local.`，端口取 SRV 记录（通常 8883）。
//! - TXT 单键 `profile`，值为 base64 编码的 23 字节：
//!   - `[1:9]` hub DID（u64 大端，十进制字符串）
//!   - `[9:17]` home group id（`bytes[9:17][::-1].hex()` 等于云 group_id）
//!   - `[20] >> 4` role（仅 1 = primary 接受 app 客户端）
//!   - `([22] >> 1) & 1` suite_mqtt（必须为 1）
//!
//! 其余字节未使用。真实中枢是否还会发布别的 TXT 键/字段，本机无从验证。

use std::collections::HashSet;
use std::net::Ipv4Addr;
use std::time::Duration;

use base64::Engine as _;

use crate::error::MipsError;

/// mDNS 服务类型。
pub const CENTRAL_SERVICE: &str = "_miot-central._tcp.local.";
/// TXT 中承载 profile 的键名。
pub const PROFILE_TXT_KEY: &str = "profile";
/// role 字段中代表 primary（接受 app 客户端）的取值。
pub const ROLE_PRIMARY: u8 = 1;

/// TXT `profile` 解码结果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HubProfile {
    /// 中枢 DID（十进制字符串）。
    pub hub_did: String,
    /// home group id（小写十六进制，等于云 group_id）。
    pub group_id: String,
    /// `byte[20] >> 4`，1 = primary。
    pub role: u8,
    /// `(byte[22] >> 1) & 1 == 1`，表示支持 MQTT suite。
    pub suite_mqtt: bool,
}

/// 发现到的一个中枢。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiscoveredHub {
    /// 中枢 DID（十进制字符串）。
    pub hub_did: String,
    /// home group id（小写十六进制）。
    pub group_id: String,
    /// 角色，1 = primary。
    pub role: u8,
    /// 是否支持 MQTT suite。
    pub suite_mqtt: bool,
    /// 中枢的 IPv4 地址（来自 SRV 目标的 A 记录）。
    pub addrs: Vec<Ipv4Addr>,
    /// 端口（来自 SRV 记录，通常 8883）。
    pub port: u16,
}

impl DiscoveredHub {
    /// 是否可作为 app 客户端接入：primary 且 suite_mqtt 为真且有 IPv4 地址。
    pub fn is_connectable(&self) -> bool {
        self.role == ROLE_PRIMARY && self.suite_mqtt && !self.addrs.is_empty() && self.port != 0
    }
}

/// 解析 TXT `profile` 的原始值字节（即 TXT 记录里 `profile` 对应的 base64 文本）。
///
/// 容错：忽略首尾 ASCII 空白与结尾 NUL；标准 base64 失败时尝试无填充 base64。
pub fn parse_profile(txt_bytes: &[u8]) -> Result<HubProfile, MipsError> {
    let trimmed = trim_ascii(txt_bytes);
    if trimmed.is_empty() {
        return Err(MipsError::Profile("empty profile value".to_string()));
    }
    let text = std::str::from_utf8(trimmed)
        .map_err(|e| MipsError::Profile(format!("profile value is not UTF-8 base64: {e}")))?;
    let decoded = base64::engine::general_purpose::STANDARD
        .decode(text)
        .or_else(|_| {
            base64::engine::general_purpose::STANDARD_NO_PAD.decode(text.trim_end_matches('='))
        })
        .map_err(|e| MipsError::Profile(format!("profile value is not valid base64: {e}")))?;
    decode_profile_bytes(&decoded)
}

/// 直接从 23 字节 profile 解码。
pub fn decode_profile_bytes(bytes: &[u8]) -> Result<HubProfile, MipsError> {
    if bytes.len() != 23 {
        return Err(MipsError::Profile(format!(
            "profile must be 23 bytes, got {}",
            bytes.len()
        )));
    }
    let mut did_bytes = [0u8; 8];
    did_bytes.copy_from_slice(&bytes[1..9]);
    let did = u64::from_be_bytes(did_bytes);

    let mut group_bytes = [0u8; 8];
    group_bytes.copy_from_slice(&bytes[9..17]);
    group_bytes.reverse();
    let mut group_id = String::with_capacity(16);
    for b in group_bytes {
        use std::fmt::Write as _;
        // 写入 String 不会失败。
        let _ = write!(&mut group_id, "{b:02x}");
    }

    // UNVERIFIED: 字段位定义来自 unihome 文档，未在真实固件上逐位核对。
    let role = bytes[20] >> 4;
    let suite_mqtt = ((bytes[22] >> 1) & 1) == 1;
    Ok(HubProfile {
        hub_did: did.to_string(),
        group_id,
        role,
        suite_mqtt,
    })
}

fn trim_ascii(mut b: &[u8]) -> &[u8] {
    while let [first, rest @ ..] = b {
        if first.is_ascii_whitespace() || *first == 0 {
            b = rest;
        } else {
            break;
        }
    }
    while let [rest @ .., last] = b {
        if last.is_ascii_whitespace() || *last == 0 {
            b = rest;
        } else {
            break;
        }
    }
    b
}

/// 浏览 `_miot-central._tcp.local.`，在 `timeout` 内收集所有解析出的中枢（按 hub_did+port 去重）。
///
/// 不做 role/suite_mqtt 过滤，调用方自行筛选（适配器只连 primary + suite_mqtt + group_id 匹配者）。
/// `timeout` 从调用时刻起算，到点即返回已收集结果。
pub async fn discover_hubs(timeout: Duration) -> Result<Vec<DiscoveredHub>, MipsError> {
    use mdns_sd::{ServiceDaemon, ServiceEvent};

    let daemon = ServiceDaemon::new()
        .map_err(|e| MipsError::Discovery(format!("failed to start mdns daemon: {e}")))?;
    let receiver = daemon
        .browse(CENTRAL_SERVICE)
        .map_err(|e| MipsError::Discovery(format!("failed to browse {CENTRAL_SERVICE}: {e}")))?;

    let deadline = tokio::time::Instant::now() + timeout;
    let mut hubs: Vec<DiscoveredHub> = Vec::new();
    let mut seen: HashSet<(String, u16)> = HashSet::new();
    let mut last_error: Option<String> = None;

    loop {
        let event = match tokio::time::timeout_at(deadline, receiver.recv_async()).await {
            Ok(Ok(ev)) => ev,
            Ok(Err(e)) => {
                last_error = Some(format!("mdns receiver closed: {e}"));
                break;
            }
            Err(_) => break,
        };
        if let ServiceEvent::ServiceResolved(info) = event {
            let Some(profile_b64) = info.get_property_val_str(PROFILE_TXT_KEY) else {
                tracing::debug!(
                    service = info.get_fullname(),
                    "miot-central service without profile TXT; ignored"
                );
                continue;
            };
            let profile = match parse_profile(profile_b64.as_bytes()) {
                Ok(p) => p,
                Err(e) => {
                    tracing::warn!(service = info.get_fullname(), error = %e, "invalid miot-central profile TXT; ignored");
                    continue;
                }
            };
            let port = info.get_port();
            let mut addrs: Vec<Ipv4Addr> = info.get_addresses_v4().into_iter().collect();
            addrs.sort();
            if addrs.is_empty() {
                tracing::debug!(
                    service = info.get_fullname(),
                    "miot-central service has no IPv4 address; ignored"
                );
                continue;
            }
            if seen.insert((profile.hub_did.clone(), port)) {
                hubs.push(DiscoveredHub {
                    hub_did: profile.hub_did,
                    group_id: profile.group_id,
                    role: profile.role,
                    suite_mqtt: profile.suite_mqtt,
                    addrs,
                    port,
                });
            }
        }
    }

    // 尽力关闭 daemon，不阻塞结果返回。
    let _ = daemon.shutdown();
    if hubs.is_empty() {
        if let Some(err) = last_error {
            return Err(MipsError::Discovery(err));
        }
    }
    Ok(hubs)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_bytes() -> [u8; 23] {
        let mut b = [0u8; 23];
        // did = 0x0000_0012_3456_789A = 78187493530
        b[1..9].copy_from_slice(&0x0000_0012_3456_789Au64.to_be_bytes());
        // 云 group_id = "0102030405060708" → 反转后的小端字节序列
        b[9..17].copy_from_slice(&[8, 7, 6, 5, 4, 3, 2, 1]);
        b[20] = 0x10; // role = 1
        b[22] = 0b0000_0010; // suite_mqtt = 1
        b
    }

    fn b64(bytes: &[u8]) -> String {
        base64::engine::general_purpose::STANDARD.encode(bytes)
    }

    #[test]
    fn parse_profile_decodes_fields() {
        let bytes = sample_bytes();
        let profile = parse_profile(b64(&bytes).as_bytes()).unwrap();
        assert_eq!(profile.hub_did, "78187493530");
        assert_eq!(profile.group_id, "0102030405060708");
        assert_eq!(profile.role, 1);
        assert!(profile.suite_mqtt);
    }

    #[test]
    fn parse_profile_role_and_suite_bits() {
        let mut bytes = sample_bytes();
        bytes[20] = 0x00; // role 0
        bytes[22] = 0x00; // suite off
        let profile = parse_profile(b64(&bytes).as_bytes()).unwrap();
        assert_eq!(profile.role, 0);
        assert!(!profile.suite_mqtt);

        bytes[20] = 0x20; // role 2
        bytes[22] = 0b0000_0001; // 只有 bit0，suite 必须看 bit1
        let profile = parse_profile(b64(&bytes).as_bytes()).unwrap();
        assert_eq!(profile.role, 2);
        assert!(!profile.suite_mqtt);

        bytes[20] = 0xF0;
        bytes[22] = 0b0000_0110;
        let profile = parse_profile(b64(&bytes).as_bytes()).unwrap();
        assert_eq!(profile.role, 15);
        assert!(profile.suite_mqtt);
    }

    #[test]
    fn parse_profile_accepts_txt_padding_whitespace_and_nul() {
        let bytes = sample_bytes();
        let encoded = b64(&bytes);
        let padded = format!("  {encoded}\0");
        let profile = parse_profile(padded.as_bytes()).unwrap();
        assert_eq!(profile.hub_did, "78187493530");
        // 无填充 base64（去掉 '='）也能解
        let no_pad = encoded.trim_end_matches('=');
        assert!(parse_profile(no_pad.as_bytes()).is_ok());
    }

    #[test]
    fn parse_profile_rejects_bad_input() {
        assert!(parse_profile(b"").is_err());
        assert!(parse_profile(b"   ").is_err());
        assert!(parse_profile(b"not base64!!!").is_err());
        assert!(parse_profile(&[0xff, 0xfe]).is_err());
        // 22 字节 / 24 字节都拒绝
        assert!(parse_profile(b64(&[0u8; 22]).as_bytes()).is_err());
        assert!(parse_profile(b64(&[0u8; 24]).as_bytes()).is_err());
    }

    #[test]
    fn group_id_is_reversed_hex() {
        let mut bytes = sample_bytes();
        // 小端存储的 u64 0x0102030405060708 → 字节 [08,07,06,05,04,03,02,01]
        bytes[9..17].copy_from_slice(&[0x08, 0x07, 0x06, 0x05, 0x04, 0x03, 0x02, 0x01]);
        let profile = parse_profile(b64(&bytes).as_bytes()).unwrap();
        assert_eq!(profile.group_id, "0102030405060708");
    }

    #[test]
    fn connectable_requires_primary_suite_and_addr() {
        let hub = DiscoveredHub {
            hub_did: "1".into(),
            group_id: "g".into(),
            role: 1,
            suite_mqtt: true,
            addrs: vec![Ipv4Addr::new(192, 168, 1, 2)],
            port: 8883,
        };
        assert!(hub.is_connectable());
        let mut h2 = hub.clone();
        h2.role = 0;
        assert!(!h2.is_connectable());
        let mut h3 = hub.clone();
        h3.suite_mqtt = false;
        assert!(!h3.is_connectable());
        let mut h4 = hub.clone();
        h4.addrs.clear();
        assert!(!h4.is_connectable());
    }
}
