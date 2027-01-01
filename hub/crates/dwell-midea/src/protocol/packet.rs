//! AA 应用帧（`message.py`）与 5a5a 数据包（`packet_builder.py`）的编解码。
//!
//! AA 帧（明文，位于 8370 加密层内部）：
//!
//! ```text
//! 0xAA | length(1) | device_type(1) | 0x00 x5 | protocol_version(1) | message_type(1) | body... | checksum(1)
//! ```
//!
//! - `length = 10 + body.len()`，整帧长度 = `length + 1`（含末尾校验字节）。
//! - `checksum = ((~sum(frame[1..length])) + 1) & 0xFF`。
//! - 请求的 `body = [body_type] + payload`；响应同样以 `body[0]` 为 body_type。
//!
//! 5a5a 数据包（v3 下位于 8370 加密层内部，包住 AA 帧密文）：
//!
//! ```text
//! 5A 5A | 01 11 | len(2 LE, 含末尾 16B 签名) | 20 00 | msg_id(4) | time(8) | device_id(8 LE) | 00 x12 | payload | md5(prefix+SALT)(16)
//! ```
//!
//! - 数据包 `payload = AES-128-ECB-PKCS7(AA 帧, LOCAL_AES_KEY)`。
//! - 心跳包 `msg_type != 1`：`[3]=0x10, [6]=0x7B`，无 payload，总长 56。

use super::crypto::{aes_ecb_decrypt_pkcs7, aes_ecb_encrypt_pkcs7, encode32_data, SecurityError};
use super::MideaKind;

/// AA 帧魔数。
pub const AA_MAGIC: u8 = 0xAA;
/// AA 帧固定头长度（不含校验字节）。
pub const AA_HEADER_LEN: usize = 10;
/// 5a5a 数据包固定头长度。
pub const PACKET_HEADER_LEN: usize = 40;
/// 5a5a 数据包尾签名长度。
pub const PACKET_SIGN_LEN: usize = 16;
/// 5a5a 数据包魔数。
pub const PACKET_MAGIC: [u8; 2] = [0x5A, 0x5A];

/// M-Smart AA 消息类型（`message.py: MessageType`）。
pub mod msg_type {
    /// 默认。
    pub const DEFAULT: u8 = 0x00;
    /// 控制写入（set）。
    pub const SET: u8 = 0x02;
    /// 查询（query）。
    pub const QUERY: u8 = 0x03;
    /// 设备主动上报 1（notify1）。
    pub const NOTIFY1: u8 = 0x04;
    /// 设备主动上报 2（notify2）。
    pub const NOTIFY2: u8 = 0x05;
    /// 异常。
    pub const EXCEPTION: u8 = 0x06;
    /// 异常 2。
    pub const EXCEPTION2: u8 = 0x0A;
    /// 查询设备信息（appliance query）。
    pub const QUERY_APPLIANCE: u8 = 0xA0;
}

/// 反射式 CRC-8（源码 `crc8.py`，多项式 0x8C 位反转 / CRC-8/MAXIM）。
const fn make_crc8_table() -> [u8; 256] {
    let mut table = [0u8; 256];
    let mut i = 0usize;
    while i < 256 {
        let mut crc = i as u8;
        let mut j = 0;
        while j < 8 {
            if crc & 1 != 0 {
                crc = (crc >> 1) ^ 0x8C;
            } else {
                crc >>= 1;
            }
            j += 1;
        }
        table[i] = crc;
        i += 1;
    }
    table
}

const CRC8_TABLE: [u8; 256] = make_crc8_table();

/// 计算 CRC-8（源码 `crc8(data)`）。
pub fn crc8(data: &[u8]) -> u8 {
    let mut crc = 0u8;
    for &b in data {
        crc = CRC8_TABLE[(crc ^ b) as usize];
    }
    crc
}

/// AA 帧校验和：`((~sum(data)) + 1) & 0xFF`。
pub fn checksum(data: &[u8]) -> u8 {
    let sum: u32 = data.iter().map(|&b| u32::from(b)).sum();
    ((!sum).wrapping_add(1) & 0xFF) as u8
}

/// 序列化 AA 请求帧。`body` 不含头部与校验字节。
pub fn build_aa_frame(
    device_type: u8,
    protocol_version: u8,
    message_type: u8,
    body: &[u8],
) -> Vec<u8> {
    let length = AA_HEADER_LEN + body.len();
    let mut out = Vec::with_capacity(length + 1);
    out.push(AA_MAGIC);
    out.push(length as u8);
    out.push(device_type);
    out.extend_from_slice(&[0u8; 5]);
    out.push(protocol_version);
    out.push(message_type);
    out.extend_from_slice(body);
    let ck = checksum(&out[1..]);
    out.push(ck);
    out
}

/// 解析后的 AA 帧视图（`body` 含 `body[0] = body_type`）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AaFrame {
    /// 设备类型字节（0xAC / 0xE2 / 0xE3 ...）。
    pub device_type: u8,
    /// 消息协议版本（响应中由设备给出）。
    pub protocol_version: u8,
    /// 消息类型（`msg_type::*`）。
    pub message_type: u8,
    /// body（含 body_type）。
    pub body: Vec<u8>,
    /// 末尾校验字节是否与计算值一致（源码解析不校验，这里仅作诊断）。
    pub checksum_ok: bool,
}

/// 解析 AA 帧。长度不足、魔数不符时返回 `None`（绝不 panic）。
pub fn parse_aa_frame(data: &[u8]) -> Option<AaFrame> {
    if data.len() < AA_HEADER_LEN + 1 || data[0] != AA_MAGIC {
        return None;
    }
    let length = data[1] as usize;
    if length < AA_HEADER_LEN || data.len() < length + 1 {
        return None;
    }
    let expected = checksum(&data[1..length]);
    let actual = data[length];
    Some(AaFrame {
        device_type: data[2],
        protocol_version: data[8],
        message_type: data[9],
        body: data[AA_HEADER_LEN..length].to_vec(),
        checksum_ok: expected == actual,
    })
}

/// 构造 “查询设备信息” 请求（A0，19 字节全零 body，protocol_version=0）。
pub fn build_query_appliance(kind: MideaKind) -> Vec<u8> {
    build_aa_frame(kind.device_type(), 0, msg_type::QUERY_APPLIANCE, &[0u8; 19])
}

/// 构造 5a5a 数据包（`PacketBuilder`）。
///
/// - `device_id`：applianceId（8 字节小端）。
/// - `aa_frame`：完整 AA 帧明文（内部用静态 AES 加密）。
/// - `is_heartbeat`：true 时生成 56 字节心跳包（`finalize(msg_type=0)`）。
pub fn build_5a5a_packet(device_id: u64, aa_frame: &[u8], is_heartbeat: bool) -> Vec<u8> {
    let mut packet = vec![0u8; PACKET_HEADER_LEN];
    packet[0] = 0x5A;
    packet[1] = 0x5A;
    packet[2] = 0x01;
    packet[3] = if is_heartbeat { 0x10 } else { 0x11 };
    // [4..6] 长度，稍后回填
    packet[6] = if is_heartbeat { 0x7B } else { 0x20 };
    packet[7] = 0x00;
    // [8..12] message id = 0
    let time = packet_time();
    packet[12..20].copy_from_slice(&time);
    packet[20..28].copy_from_slice(&device_id.to_le_bytes());
    if !is_heartbeat {
        if let Ok(enc) = aes_ecb_encrypt_pkcs7(aa_frame) {
            packet.extend_from_slice(&enc);
        }
    }
    let len = packet.len() + PACKET_SIGN_LEN;
    packet[4..6].copy_from_slice(&(len as u16).to_le_bytes());
    let sign = encode32_data(&packet);
    packet.extend_from_slice(&sign);
    packet
}

/// 当前 UTC 时间的 16 位十进制 BCD（源码 `packet_time`：`%Y%m%d%H%M%S%f` 前 16 位，
/// 每两位一组后逆序插入 → 低字节是百分之一秒）。
fn packet_time() -> [u8; 8] {
    use std::time::{SystemTime, UNIX_EPOCH};
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default();
    let total_cs = now.as_millis() / 10; // 百分之一秒
    let cs = (total_cs % 100) as u8;
    let secs = (now.as_secs()) % 86_400;
    let hh = (secs / 3600) as u8;
    let mm = ((secs % 3600) / 60) as u8;
    let ss = (secs % 60) as u8;
    // 源码字符串前 16 位是 YYYYMMDDHHMMSScc，逆序插入后数组 [0]=cc, [1]=ss, [2]=mm, [3]=hh,
    // 之后是 DD, MM, YY, YY（低位在前）。设备不校验该时间，这里保持同序。
    let days = (now.as_secs() / 86_400) as u32;
    let (_, mo, dd, yy) = civil_from_days(days as i64);
    let bcd = |v: u8| -> u8 { ((v / 10) << 4) | (v % 10) };
    [
        bcd(cs),
        bcd(ss),
        bcd(mm),
        bcd(hh),
        bcd(dd),
        bcd(mo),
        bcd((yy % 100) as u8),
        bcd((yy / 100) as u8),
    ]
}

/// 由 Unix 天数换算 (year, month, day)（Howard Hinnant 算法）。
fn civil_from_days(z: i64) -> (i64, u8, u8, i64) {
    let z = z + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = if m <= 2 { y + 1 } else { y };
    (year, m as u8, d as u8, year)
}

/// 校验 5a5a 数据包签名并取出 AA 帧明文（静态 AES 解密）。
///
/// 返回 `Ok(Some(aa_frame))`；心跳/非数据包返回 `Ok(None)`；格式非法或解密失败返回 `Err`。
pub fn open_5a5a_packet(packet: &[u8]) -> Result<Option<Vec<u8>>, SecurityError> {
    if packet.len() < PACKET_HEADER_LEN + PACKET_SIGN_LEN || packet[0..2] != PACKET_MAGIC {
        return Err(SecurityError::InvalidLength);
    }
    let packet_type = packet[6];
    if packet_type != 0x20 {
        // 心跳响应（0x7B）等：不含 AA 帧。真机的心跳响应不满足数据包的 encode32
        // 校验（参考实现同样不校验），必须先按类型放行，否则会被当成坏包。
        return Ok(None);
    }
    let sign_start = packet.len() - PACKET_SIGN_LEN;
    let expected = encode32_data(&packet[..sign_start]);
    if expected != packet[sign_start..] {
        return Err(SecurityError::SignMismatch);
    }
    let payload = &packet[PACKET_HEADER_LEN..sign_start];
    let plain = aes_ecb_decrypt_pkcs7(payload).ok_or(SecurityError::InvalidPadding)?;
    Ok(Some(plain))
}

/// 从 5a5a 数据包中取 applianceId（[20..28] 小端）。
pub fn packet_device_id(packet: &[u8]) -> Option<u64> {
    if packet.len() < PACKET_HEADER_LEN {
        return None;
    }
    let mut b = [0u8; 8];
    b.copy_from_slice(&packet[20..28]);
    Some(u64::from_le_bytes(b))
}

/// 包装 AA 帧为完整的 v3 数据包（5a5a 数据包）。
pub fn wrap_aa_frame(device_id: u64, aa_frame: &[u8]) -> Vec<u8> {
    build_5a5a_packet(device_id, aa_frame, false)
}

/// 心跳包。
pub fn heartbeat_packet(device_id: u64) -> Vec<u8> {
    build_5a5a_packet(device_id, &[], true)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn crc8_table_matches_source_values() {
        assert_eq!(CRC8_TABLE[0], 0x00);
        assert_eq!(CRC8_TABLE[1], 0x5E);
        assert_eq!(CRC8_TABLE[2], 0xBC);
        assert_eq!(CRC8_TABLE[3], 0xE2);
        assert_eq!(crc8(b"123456789"), 0xA1); // CRC-8/MAXIM 标准校验值
    }

    #[test]
    fn aa_frame_roundtrip() {
        let frame = build_aa_frame(0xAC, 3, msg_type::QUERY, &[0x41, 0x81, 0x00, 0xFF]);
        assert_eq!(frame[0], 0xAA);
        assert_eq!(frame[1] as usize, frame.len() - 1);
        assert_eq!(frame[2], 0xAC);
        assert_eq!(frame[8], 3);
        assert_eq!(frame[9], 0x03);
        let parsed = parse_aa_frame(&frame).unwrap();
        assert!(parsed.checksum_ok);
        assert_eq!(parsed.device_type, 0xAC);
        assert_eq!(parsed.protocol_version, 3);
        assert_eq!(parsed.message_type, 0x03);
        assert_eq!(parsed.body, vec![0x41, 0x81, 0x00, 0xFF]);
    }

    #[test]
    fn aa_malformed_does_not_panic() {
        assert!(parse_aa_frame(&[]).is_none());
        assert!(parse_aa_frame(&[0xAA]).is_none());
        assert!(parse_aa_frame(&[0xAA, 0x20, 0, 0, 0, 0, 0, 0, 0, 0, 0]).is_none());
        assert!(parse_aa_frame(&[0x00; 40]).is_none());
        let mut frame = build_aa_frame(0xAC, 3, msg_type::SET, &[0x40, 1, 2]);
        let n = frame.len();
        frame[n - 1] ^= 0xFF;
        let p = parse_aa_frame(&frame).unwrap();
        assert!(!p.checksum_ok);
    }

    #[test]
    fn packet_5a5a_roundtrip() {
        let aa = build_aa_frame(0xE2, 3, msg_type::QUERY, &[0x01, 0x01]);
        let pkt = wrap_aa_frame(123456789, &aa);
        assert_eq!(&pkt[0..2], &[0x5A, 0x5A]);
        // 源码 packet[4:6] = len(packet 至此) + 16 = 整包长度（含 16 字节签名）。
        assert_eq!(u16::from_le_bytes([pkt[4], pkt[5]]) as usize, pkt.len());
        assert_eq!(packet_device_id(&pkt), Some(123456789));
        let opened = open_5a5a_packet(&pkt).unwrap().unwrap();
        assert_eq!(opened, aa);
        // 篡改签名 → 校验失败
        let mut bad = pkt.clone();
        bad[45] ^= 0x01;
        assert_eq!(
            open_5a5a_packet(&bad).unwrap_err(),
            SecurityError::SignMismatch
        );
        // 心跳包
        let hb = heartbeat_packet(42);
        assert_eq!(hb.len(), 56);
        assert_eq!(hb[3], 0x10);
        assert_eq!(hb[6], 0x7B);
        assert_eq!(open_5a5a_packet(&hb).unwrap(), None);
        // 畸形输入
        assert!(open_5a5a_packet(&[0u8; 3]).is_err());
        assert_eq!(packet_device_id(&[0u8; 3]), None);
    }
}
