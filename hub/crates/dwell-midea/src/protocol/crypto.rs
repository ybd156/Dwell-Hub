//! M-Smart v3 8370 传输层加解密与帧编解码。
//!
//! 逐行对照 `wuwentao/midea_ac_lan` v2026.12.0 的 `midealan/security.py`
//! （`LocalSecurity`）移植。所有多字节整数均为大端（网络序）。
//!
//! 说明：这里的 “v3” 是 M-Smart 局域网的 8370 会话协议，不是 TLS。
//! 新固件（`udp_version >= 4`）的 5a5a/证书/ECDH 通道不在本模块实现范围内，
//! 只由适配器识别并上报 `Unsupported`。

use aes::cipher::block_padding::{NoPadding, Pkcs7};
use aes::cipher::{BlockDecryptMut, BlockEncryptMut, KeyInit, KeyIvInit};
use md5::Md5;
use rand::RngCore;
use sha2::{Digest, Sha256};

/// 8370 帧魔数。
pub const HEADER_8370: [u8; 2] = [0x83, 0x70];
/// 4th header byte（固定 0x20）。
pub const HEADER_4TH: u8 = 0x20;
/// 8370 固定头长度。
pub const HEADER_8370_LEN: usize = 6;
/// 会话计数器长度。
pub const COUNTER_LEN: usize = 2;
/// 签名长度（sha256）。
pub const SIGN_LEN: usize = 32;

/// 客户端 → 设备：握手请求（明文，携带 token）。
pub const MSGTYPE_HANDSHAKE_REQUEST: u8 = 0x0;
/// 设备 → 客户端：握手响应（AES-CBC + sha256 签名）。
pub const MSGTYPE_HANDSHAKE_RESPONSE: u8 = 0x1;
/// 设备 → 客户端：加密响应。
pub const MSGTYPE_ENCRYPTED_RESPONSE: u8 = 0x3;
/// 客户端 → 设备：加密请求。
pub const MSGTYPE_ENCRYPTED_REQUEST: u8 = 0x6;
/// 明文消息（仅用于设备返回 `ERROR`）。
pub const MSGTYPE_PLAINTEXT: u8 = 0xF;

/// 本地静态 AES-128 密钥（`security.py: AES_KEY`），用于解密 AA 应用帧。
pub const LOCAL_AES_KEY: [u8; 16] = [
    0x6a, 0x92, 0xef, 0x40, 0x6b, 0xad, 0x2f, 0x03, 0x59, 0xba, 0xad, 0x99, 0x41, 0x71, 0xea, 0x6d,
];

/// 5a5a 数据包尾签名盐（`security.py: SALT`）。
pub const SALT: &[u8] = b"xhdiwjnchekd4d512chdjx5d8e4c394D2D7S";

/// 全零 IV（`security.py: IV`）。
pub const ZERO_IV: [u8; 16] = [0u8; 16];

/// `tcp_key` 握手响应中密文/签名的长度。
pub const TCP_KEY_RESPONSE_LENGTH: usize = 64;

/// 会话密钥长度（32 字节，对应 AES-256-CBC）。
pub const SESSION_KEY_LENGTH: usize = 32;

/// 8370 层错误。
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum SecurityError {
    /// 不是 8370 帧（魔数不符）。
    #[error("not an 8370 message")]
    Not8370,
    /// 头部字段非法。
    #[error("invalid 8370 header")]
    InvalidHeader,
    /// 未知的 8370 消息类型。
    #[error("unexpected 8370 message type 0x{0:02x}")]
    UnexpectedMsgType(u8),
    /// 帧长度非法。
    #[error("invalid 8370 frame length")]
    InvalidLength,
    /// 尚未派生会话密钥。
    #[error("8370 session key is not established")]
    NoSessionKey,
    /// 签名校验失败。
    #[error("8370 signature mismatch")]
    SignMismatch,
    /// 填充字节非法。
    #[error("invalid 8370 padding")]
    InvalidPadding,
    /// 响应计数器回放。
    #[error("replayed 8370 response counter")]
    ReplayedCounter,
    /// 密钥长度非法（会话密钥必须 32 字节）。
    #[error("invalid key length: {0}")]
    InvalidKeyLength(usize),
    /// 密文长度非法。
    #[error("invalid cipher data length")]
    InvalidDataLength,
    /// 设备以明文 `ERROR` 拒绝认证（token 错误）。
    #[error("device rejected authentication (ERROR)")]
    AuthRejected,
}

/// 计算 MD5。
pub fn md5(data: &[u8]) -> [u8; 16] {
    let mut h = Md5::new();
    h.update(data);
    h.finalize().into()
}

/// 计算 SHA-256。
pub fn sha256(data: &[u8]) -> [u8; 32] {
    let mut h = Sha256::new();
    h.update(data);
    h.finalize().into()
}

/// `encode32_data(raw) = md5(raw + SALT)`，用于 5a5a 包尾签名。
pub fn encode32_data(raw: &[u8]) -> [u8; 16] {
    let mut h = Md5::new();
    h.update(raw);
    h.update(SALT);
    h.finalize().into()
}

/// 静态密钥 AES-128-ECB + PKCS7 加密（AA 应用帧载荷）。
pub fn aes_ecb_encrypt_pkcs7(data: &[u8]) -> Result<Vec<u8>, SecurityError> {
    let cipher = aes::Aes128::new_from_slice(&LOCAL_AES_KEY)
        .map_err(|_| SecurityError::InvalidKeyLength(16))?;
    let mut buf = vec![0u8; data.len() + 16];
    buf[..data.len()].copy_from_slice(data);
    let n = cipher
        .encrypt_padded_mut::<Pkcs7>(&mut buf, data.len())
        .map_err(|_| SecurityError::InvalidDataLength)?
        .len();
    buf.truncate(n);
    Ok(buf)
}

/// 静态密钥 AES-128-ECB + PKCS7 解密并去填充。失败返回 `None`（对应源码 `ValueError -> b""`）。
pub fn aes_ecb_decrypt_pkcs7(data: &[u8]) -> Option<Vec<u8>> {
    if data.is_empty() || data.len() % 16 != 0 {
        return None;
    }
    let cipher = aes::Aes128::new_from_slice(&LOCAL_AES_KEY).ok()?;
    let mut buf = data.to_vec();
    let n = cipher.decrypt_padded_mut::<Pkcs7>(&mut buf).ok()?.len();
    buf.truncate(n);
    Some(buf)
}

/// AES-CBC（零 IV、无填充）加密；密钥 16 或 32 字节。
pub fn aes_cbc_encrypt(key: &[u8], data: &[u8]) -> Result<Vec<u8>, SecurityError> {
    if data.len() % 16 != 0 {
        return Err(SecurityError::InvalidDataLength);
    }
    let mut buf = data.to_vec();
    match key.len() {
        16 => {
            let c = cbc::Encryptor::<aes::Aes128>::new_from_slices(key, &ZERO_IV)
                .map_err(|_| SecurityError::InvalidKeyLength(16))?;
            c.encrypt_padded_mut::<NoPadding>(&mut buf, data.len())
                .map_err(|_| SecurityError::InvalidDataLength)?;
        }
        32 => {
            let c = cbc::Encryptor::<aes::Aes256>::new_from_slices(key, &ZERO_IV)
                .map_err(|_| SecurityError::InvalidKeyLength(32))?;
            c.encrypt_padded_mut::<NoPadding>(&mut buf, data.len())
                .map_err(|_| SecurityError::InvalidDataLength)?;
        }
        n => return Err(SecurityError::InvalidKeyLength(n)),
    }
    Ok(buf)
}

/// AES-CBC（零 IV、无填充）解密；密钥 16 或 32 字节。
pub fn aes_cbc_decrypt(key: &[u8], data: &[u8]) -> Result<Vec<u8>, SecurityError> {
    if data.len() % 16 != 0 {
        return Err(SecurityError::InvalidDataLength);
    }
    let mut buf = data.to_vec();
    match key.len() {
        16 => {
            let c = cbc::Decryptor::<aes::Aes128>::new_from_slices(key, &ZERO_IV)
                .map_err(|_| SecurityError::InvalidKeyLength(16))?;
            c.decrypt_padded_mut::<NoPadding>(&mut buf)
                .map_err(|_| SecurityError::InvalidDataLength)?;
        }
        32 => {
            let c = cbc::Decryptor::<aes::Aes256>::new_from_slices(key, &ZERO_IV)
                .map_err(|_| SecurityError::InvalidKeyLength(32))?;
            c.decrypt_padded_mut::<NoPadding>(&mut buf)
                .map_err(|_| SecurityError::InvalidDataLength)?;
        }
        n => return Err(SecurityError::InvalidKeyLength(n)),
    }
    Ok(buf)
}

/// 8370 会话状态机（对应源码 `LocalSecurity`）。
#[derive(Debug, Clone)]
pub struct LocalSecurity {
    tcp_key: Option<Vec<u8>>,
    request_count: u16,
    /// 源码初始为 -1；这里用 i32 以保持一致语义。
    response_count: i32,
}

impl Default for LocalSecurity {
    fn default() -> Self {
        Self::new()
    }
}

impl LocalSecurity {
    /// 新建会话（未派生会话密钥）。
    pub fn new() -> Self {
        Self {
            tcp_key: None,
            request_count: 0,
            response_count: -1,
        }
    }

    /// 重置会话（对应 `reset_8370_session`）。
    pub fn reset_session(&mut self) {
        self.tcp_key = None;
        self.request_count = 0;
        self.response_count = -1;
    }

    /// 是否已派生会话密钥。
    pub fn has_session_key(&self) -> bool {
        self.tcp_key.is_some()
    }

    /// 派生会话密钥（对应 `tcp_key(response, key)`）。
    ///
    /// - `response`：握手响应中 8370 帧的 64 字节载荷（或设备返回的明文 `b"ERROR"`）。
    /// - `key`：设备本地密钥，32 字节。
    ///
    /// 成功后会话密钥 = `AES-CBC-decrypt(response[..32], key) XOR key`，并重置计数器。
    pub fn derive_tcp_key(&mut self, response: &[u8], key: &[u8]) -> Result<(), SecurityError> {
        if response == b"ERROR" {
            return Err(SecurityError::AuthRejected);
        }
        if response.len() != TCP_KEY_RESPONSE_LENGTH {
            return Err(SecurityError::InvalidLength);
        }
        if key.len() != SESSION_KEY_LENGTH {
            return Err(SecurityError::InvalidKeyLength(key.len()));
        }
        let payload = &response[..32];
        let sign = &response[32..];
        let plain = aes_cbc_decrypt(key, payload)?;
        if sha256(&plain).as_slice() != sign {
            return Err(SecurityError::SignMismatch);
        }
        // 源码 strxor(plain, bytes(key)) 要求等长：plain 32 字节、key 32 字节。
        let session: Vec<u8> = plain.iter().zip(key.iter()).map(|(a, b)| a ^ b).collect();
        self.tcp_key = Some(session);
        self.request_count = 0;
        self.response_count = -1;
        Ok(())
    }

    /// 用会话密钥加密一段数据（`encode_8370`，msgtype 0x6）。
    pub fn encode_encrypted_request(&mut self, data: &[u8]) -> Result<Vec<u8>, SecurityError> {
        self.encode_8370(data, MSGTYPE_ENCRYPTED_REQUEST)
    }

    /// 构造握手请求帧（`encode_8370(token, 0x0)`）。
    ///
    /// 帧布局：`[83 70 | size(2) | 0x20 | (padding<<4)|0x00 | counter(2) | token(64)]`。
    pub fn encode_handshake_request(&mut self, token: &[u8]) -> Vec<u8> {
        let mut header = vec![HEADER_8370[0], HEADER_8370[1]];
        header.extend_from_slice(&(token.len() as u16).to_be_bytes());
        header.push(HEADER_4TH);
        header.push(MSGTYPE_HANDSHAKE_REQUEST);
        let mut out = header;
        out.extend_from_slice(&self.request_count.to_be_bytes());
        self.request_count = self.request_count.wrapping_add(1);
        if self.request_count == 0xFFFF {
            self.request_count = 0;
        }
        out.extend_from_slice(token);
        out
    }

    /// 通用编码（对应 `encode_8370(data, msg_type)`）。
    ///
    /// - `msgtype == 0x0`：握手请求，明文（等价于 `encode_handshake_request`）。
    /// - `msgtype == 0x6`：加密请求，需要已派生的会话密钥。
    pub fn encode_8370(&mut self, data: &[u8], msgtype: u8) -> Result<Vec<u8>, SecurityError> {
        let mut payload = data.to_vec();
        let mut size = payload.len();
        let mut padding = 0usize;
        if msgtype == MSGTYPE_ENCRYPTED_REQUEST {
            let session = self.tcp_key.as_ref().ok_or(SecurityError::NoSessionKey)?;
            if session.len() != SESSION_KEY_LENGTH {
                return Err(SecurityError::InvalidKeyLength(session.len()));
            }
            if (size + COUNTER_LEN) % 16 != 0 {
                padding = 16 - ((size + COUNTER_LEN) & 15);
                size += padding;
                let mut pad = vec![0u8; padding];
                rand::rngs::OsRng.fill_bytes(&mut pad);
                payload.extend_from_slice(&pad);
            }
            size += SIGN_LEN;
        }
        let mut header =
            Vec::with_capacity(HEADER_8370_LEN + COUNTER_LEN + payload.len() + SIGN_LEN);
        header.extend_from_slice(&HEADER_8370);
        header.extend_from_slice(&(size as u16).to_be_bytes());
        header.push(HEADER_4TH);
        header.push(((padding as u8) << 4) | (msgtype & 0x0F));

        let mut body = Vec::with_capacity(COUNTER_LEN + payload.len());
        body.extend_from_slice(&self.request_count.to_be_bytes());
        self.request_count = self.request_count.wrapping_add(1);
        if self.request_count == 0xFFFF {
            self.request_count = 0;
        }
        body.extend_from_slice(&payload);

        if msgtype == MSGTYPE_ENCRYPTED_REQUEST {
            let session = self.tcp_key.as_ref().ok_or(SecurityError::NoSessionKey)?;
            let mut signed = header.clone();
            signed.extend_from_slice(&body);
            let sign = sha256(&signed);
            let encrypted = aes_cbc_encrypt(session, &body)?;
            let mut out = header;
            out.extend_from_slice(&encrypted);
            out.extend_from_slice(&sign);
            Ok(out)
        } else {
            let mut out = header;
            out.extend_from_slice(&body);
            Ok(out)
        }
    }

    /// 解码缓冲区中的全部完整帧（对应 `decode_8370`）。
    ///
    /// 返回 `(已解出的明文帧列表, 尚未完整的剩余字节)`。遇到协议错误立即返回 `Err`，
    /// 调用方应断开并重连。
    pub fn decode_8370(&mut self, data: &[u8]) -> Result<(Vec<Vec<u8>>, Vec<u8>), SecurityError> {
        let mut packets: Vec<Vec<u8>> = Vec::new();
        let mut rest = data;
        while !rest.is_empty() {
            if rest.len() < HEADER_8370_LEN {
                return Ok((packets, rest.to_vec()));
            }
            if rest[0..2] != HEADER_8370 || rest[4] != HEADER_4TH {
                return Err(SecurityError::InvalidHeader);
            }
            let size = u16::from_be_bytes([rest[2], rest[3]]) as usize + 8;
            if size < 8 || rest.len() < size {
                return Ok((packets, rest.to_vec()));
            }
            let frame = &rest[..size];
            let decoded = self.decode_frame(frame)?;
            packets.push(decoded);
            rest = &rest[size..];
        }
        Ok((packets, Vec::new()))
    }

    fn decode_frame(&mut self, frame: &[u8]) -> Result<Vec<u8>, SecurityError> {
        if frame.len() < HEADER_8370_LEN {
            return Err(SecurityError::InvalidLength);
        }
        let header = &frame[..HEADER_8370_LEN];
        let padding = (header[5] >> 4) as usize;
        let msgtype = header[5] & 0x0F;
        let data = &frame[HEADER_8370_LEN..];
        match msgtype {
            MSGTYPE_PLAINTEXT => {
                if padding != 0 {
                    return Err(SecurityError::InvalidPadding);
                }
                if data.len() < COUNTER_LEN {
                    return Err(SecurityError::InvalidLength);
                }
                let plain = &data[COUNTER_LEN..];
                if plain == b"ERROR" {
                    return Ok(plain.to_vec());
                }
                Err(SecurityError::InvalidHeader)
            }
            MSGTYPE_ENCRYPTED_RESPONSE => {
                if data.len() < SIGN_LEN {
                    return Err(SecurityError::InvalidLength);
                }
                let encrypted_len = data.len() - SIGN_LEN;
                if encrypted_len < 16 || encrypted_len % 16 != 0 {
                    return Err(SecurityError::InvalidLength);
                }
                let session = self.tcp_key.as_ref().ok_or(SecurityError::NoSessionKey)?;
                if session.len() != SESSION_KEY_LENGTH {
                    return Err(SecurityError::InvalidKeyLength(session.len()));
                }
                let (encrypted, sign) = data.split_at(encrypted_len);
                let mut plain = aes_cbc_decrypt(session, encrypted)?;
                let mut signed = header.to_vec();
                signed.extend_from_slice(&plain);
                if sha256(&signed).as_slice() != sign {
                    return Err(SecurityError::SignMismatch);
                }
                if padding > 0 {
                    // 源码：padding >= len(plain) - 2 + 1 判非法
                    if padding > plain.len().saturating_sub(COUNTER_LEN) {
                        return Err(SecurityError::InvalidPadding);
                    }
                    plain.truncate(plain.len() - padding);
                }
                if plain.len() < COUNTER_LEN {
                    return Err(SecurityError::InvalidLength);
                }
                let count = u16::from_be_bytes([plain[0], plain[1]]);
                self.validate_response_counter(count)?;
                Ok(plain[COUNTER_LEN..].to_vec())
            }
            other => Err(SecurityError::UnexpectedMsgType(other)),
        }
    }

    fn validate_response_counter(&mut self, count: u16) -> Result<(), SecurityError> {
        let prev = self.response_count;
        let expected_floor = (prev + 1).rem_euclid(0xFFFF);
        let rollover = expected_floor == 0xFFFE && count == 0;
        let repeated = i32::from(count) == prev;
        if repeated || (i32::from(count) < expected_floor && !rollover) {
            return Err(SecurityError::ReplayedCounter);
        }
        self.response_count = i32::from(count);
        Ok(())
    }

    /// 拆分出一个连接上的发送/接收两个会话视图，避免在 `select!` 中同时可变借用同一状态。
    ///
    /// 发送侧沿用 `request_count`，接收侧沿用 `response_count`，二者共享会话密钥副本。
    pub fn fork_data_session(&self) -> Option<(LocalSecurity, LocalSecurity)> {
        let key = self.tcp_key.clone()?;
        let tx = LocalSecurity {
            tcp_key: Some(key.clone()),
            request_count: self.request_count,
            response_count: -1,
        };
        let rx = LocalSecurity {
            tcp_key: Some(key),
            request_count: 0,
            response_count: self.response_count,
        };
        Some((tx, rx))
    }
}

/// 服务端视角：编码握手响应帧（msgtype 0x1）。
///
/// `plain32` 为设备生成的 32 字节随机明文；响应载荷 = `AES-CBC-Encrypt(plain, key) || sha256(plain)`。
pub fn encode_handshake_response(plain32: &[u8], key: &[u8]) -> Result<Vec<u8>, SecurityError> {
    if plain32.len() != SESSION_KEY_LENGTH {
        return Err(SecurityError::InvalidLength);
    }
    if key.len() != SESSION_KEY_LENGTH {
        return Err(SecurityError::InvalidKeyLength(key.len()));
    }
    let payload = aes_cbc_encrypt(key, plain32)?;
    let mut response = payload;
    response.extend_from_slice(&sha256(plain32));
    let mut out = vec![HEADER_8370[0], HEADER_8370[1]];
    out.extend_from_slice(&(response.len() as u16).to_be_bytes());
    out.push(HEADER_4TH);
    out.push(MSGTYPE_HANDSHAKE_RESPONSE);
    out.extend_from_slice(&[0x00, 0x00]); // 握手响应计数器固定 0
    out.extend_from_slice(&response);
    Ok(out)
}

/// 服务端视角：编码明文 `ERROR` 响应帧（msgtype 0xF）。
pub fn encode_error_response() -> Vec<u8> {
    let mut out = vec![
        0x83,
        0x70,
        0x00,
        0x05,
        HEADER_4TH,
        MSGTYPE_PLAINTEXT,
        0x00,
        0x00,
    ];
    out.extend_from_slice(b"ERROR");
    out
}

/// 服务端视角：编码加密响应帧（msgtype 0x3）。
pub fn encode_server_response(
    data: &[u8],
    counter: u16,
    session_key: &[u8],
) -> Result<Vec<u8>, SecurityError> {
    if session_key.len() != SESSION_KEY_LENGTH {
        return Err(SecurityError::InvalidKeyLength(session_key.len()));
    }
    let mut body = counter.to_be_bytes().to_vec();
    body.extend_from_slice(data);
    let mut padding = 0usize;
    if body.len() % 16 != 0 {
        padding = 16 - (body.len() % 16);
        let mut pad = vec![0u8; padding];
        rand::rngs::OsRng.fill_bytes(&mut pad);
        body.extend_from_slice(&pad);
    }
    let mut header = vec![HEADER_8370[0], HEADER_8370[1]];
    // 源码 size 字段 = 加密载荷（counter+data+padding）长度 + 签名长度；解密端按 size+8 切帧。
    let size = body.len() - COUNTER_LEN + SIGN_LEN;
    header.extend_from_slice(&(size as u16).to_be_bytes());
    header.push(HEADER_4TH);
    header.push(((padding as u8) << 4) | MSGTYPE_ENCRYPTED_RESPONSE);
    let mut signed = header.clone();
    signed.extend_from_slice(&body);
    let sign = sha256(&signed);
    let encrypted = aes_cbc_encrypt(session_key, &body)?;
    let mut out = header;
    out.extend_from_slice(&encrypted);
    out.extend_from_slice(&sign);
    Ok(out)
}

/// 解码得到的帧列表：`(msgtype, 明文载荷)`。
pub type ClientFrames = Vec<(u8, Vec<u8>)>;

/// 服务端视角：解析客户端发来的 8370 帧流。
///
/// 返回 `(完整帧列表, 剩余未完整字节)`；每帧为 `(msgtype, 载荷)`：
/// - msgtype 0x0：载荷为 `[counter(2) | token]`；
/// - msgtype 0x6：载荷为解密、验签并去除填充后的 `[counter(2) | data]`。
///
/// 握手帧（0x0）始终明文解析；加密帧需要 `session_key`。
pub fn decode_client_stream(
    data: &[u8],
    session_key: Option<&[u8]>,
) -> Result<(ClientFrames, Vec<u8>), SecurityError> {
    let mut frames = Vec::new();
    let mut rest = data;
    while !rest.is_empty() {
        if rest.len() < HEADER_8370_LEN {
            return Ok((frames, rest.to_vec()));
        }
        if rest[0..2] != HEADER_8370 || rest[4] != HEADER_4TH {
            return Err(SecurityError::InvalidHeader);
        }
        let size = u16::from_be_bytes([rest[2], rest[3]]) as usize + 8;
        if rest.len() < size {
            return Ok((frames, rest.to_vec()));
        }
        let frame = &rest[..size];
        rest = &rest[size..];
        let header = &frame[..HEADER_8370_LEN];
        let padding = (header[5] >> 4) as usize;
        let msgtype = header[5] & 0x0F;
        let body = &frame[HEADER_8370_LEN..];
        match msgtype {
            MSGTYPE_HANDSHAKE_REQUEST => {
                if padding != 0 || body.len() < COUNTER_LEN {
                    return Err(SecurityError::InvalidHeader);
                }
                frames.push((msgtype, body.to_vec()));
            }
            MSGTYPE_ENCRYPTED_REQUEST => {
                let key = session_key.ok_or(SecurityError::NoSessionKey)?;
                if key.len() != SESSION_KEY_LENGTH {
                    return Err(SecurityError::InvalidKeyLength(key.len()));
                }
                if body.len() < SIGN_LEN + 16 {
                    return Err(SecurityError::InvalidLength);
                }
                let (encrypted, sign) = body.split_at(body.len() - SIGN_LEN);
                if encrypted.len() % 16 != 0 {
                    return Err(SecurityError::InvalidLength);
                }
                let mut plain = aes_cbc_decrypt(key, encrypted)?;
                let mut signed = header.to_vec();
                signed.extend_from_slice(&plain);
                if sha256(&signed).as_slice() != sign {
                    return Err(SecurityError::SignMismatch);
                }
                if padding > 0 {
                    if padding > plain.len().saturating_sub(COUNTER_LEN) {
                        return Err(SecurityError::InvalidPadding);
                    }
                    plain.truncate(plain.len() - padding);
                }
                if plain.len() < COUNTER_LEN {
                    return Err(SecurityError::InvalidLength);
                }
                frames.push((msgtype, plain));
            }
            other => return Err(SecurityError::UnexpectedMsgType(other)),
        }
    }
    Ok((frames, Vec::new()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn known_vectors_from_source() {
        // security.py 注释中的已知向量。
        assert_eq!(hex(&md5(b"abc")), "900150983cd24fb0d6963f7d28e17f72");
        let mut input = b"abc".to_vec();
        input.extend_from_slice(SALT);
        assert_eq!(hex(&md5(&input)), "7bf9911d1564779a8697404edf20bd02");
        assert_eq!(hex(&LOCAL_AES_KEY), "6a92ef406bad2f0359baad994171ea6d");
    }

    fn hex(bytes: &[u8]) -> String {
        bytes.iter().map(|b| format!("{b:02x}")).collect()
    }

    #[test]
    fn ecb_pkcs7_roundtrip() {
        let plain = b"hello midea";
        let enc = aes_ecb_encrypt_pkcs7(plain).unwrap();
        assert_eq!(enc.len() % 16, 0);
        let dec = aes_ecb_decrypt_pkcs7(&enc).unwrap();
        assert_eq!(dec, plain);
        // 非法数据不 panic
        assert!(aes_ecb_decrypt_pkcs7(&[0u8; 5]).is_none());
    }

    #[test]
    fn handshake_and_encrypted_roundtrip() {
        let token = vec![0x5Au8; 64];
        let key = vec![0x3Cu8; 32];
        let mut client = LocalSecurity::new();
        let hs = client.encode_handshake_request(&token);
        assert_eq!(hs.len(), 72);
        assert_eq!(&hs[..6], &[0x83, 0x70, 0x00, 0x40, 0x20, 0x00]);
        assert_eq!(&hs[6..8], &[0x00, 0x00]);
        assert_eq!(&hs[8..], &token[..]);

        // 模拟设备：生成随机明文，CBC 加密并签名
        let mut plain = vec![0x11u8; 32];
        for (i, b) in plain.iter_mut().enumerate() {
            *b = (i as u8).wrapping_mul(7).wrapping_add(3);
        }
        let payload = aes_cbc_encrypt(&key, &plain).unwrap();
        let mut response = payload.clone();
        response.extend_from_slice(&sha256(&plain));
        assert_eq!(response.len(), 64);
        let mut frame = vec![0x83, 0x70, 0x00, 0x40, 0x20, 0x01, 0x00, 0x00];
        frame.extend_from_slice(&response);

        // 握手响应不走 decode_8370（源码 _recv_8370_auth_frame 直接读 72 字节帧，取 frame[8:] 派生密钥）。
        assert_eq!(frame[2..4], [0x00, 0x40]);
        client.derive_tcp_key(&frame[8..], &key).unwrap();
        assert!(client.has_session_key());
        // 错误 key → 签名校验失败（Auth）
        let mut wrong = LocalSecurity::new();
        assert_eq!(
            wrong
                .derive_tcp_key(&frame[8..], &[0x99u8; 32])
                .unwrap_err(),
            SecurityError::SignMismatch
        );

        // 客户端加密请求 → 服务端视角解密
        let mut server = LocalSecurity::new();
        server.tcp_key = Some(plain.iter().zip(key.iter()).map(|(a, b)| a ^ b).collect());
        server.response_count = -1;
        let msg = b"aa-frame-data";
        let wire = client.encode_8370(msg, MSGTYPE_ENCRYPTED_REQUEST).unwrap();
        // 手动构造服务端解密：请求计数器 + 明文 + 填充 + 签名
        let header = &wire[..6];
        let body = &wire[6..];
        let sign = &body[body.len() - 32..];
        let enc = &body[..body.len() - 32];
        let session = server.tcp_key.clone().unwrap();
        let dec = aes_cbc_decrypt(&session, enc).unwrap();
        let mut signed = header.to_vec();
        signed.extend_from_slice(&dec);
        assert_eq!(sha256(&signed).as_slice(), sign);
        assert_eq!(u16::from_be_bytes([dec[0], dec[1]]), 0);
        let padding = (header[5] >> 4) as usize;
        assert_eq!(&dec[2..dec.len() - padding], msg);
    }

    #[test]
    fn decode_encrypted_response_roundtrip_and_counters() {
        let key = vec![0x77u8; 32];
        let mut sec = LocalSecurity::new();
        sec.tcp_key = Some(key.clone());
        // 构造设备响应：counter 0, 数据 + padding
        let build = |counter: u16, payload: &[u8], padding: usize| -> Vec<u8> {
            let mut body = counter.to_be_bytes().to_vec();
            body.extend_from_slice(payload);
            body.extend(std::iter::repeat_n(0xABu8, padding));
            let mut header = vec![0x83, 0x70, 0x00, 0x00, 0x20];
            header.push(((padding as u8) << 4) | MSGTYPE_ENCRYPTED_RESPONSE);
            let size = body.len() - COUNTER_LEN + SIGN_LEN;
            header[2..4].copy_from_slice(&(size as u16).to_be_bytes());
            let mut signed = header.clone();
            signed.extend_from_slice(&body);
            let sign = sha256(&signed);
            let enc = aes_cbc_encrypt(&key, &body).unwrap();
            let mut out = header;
            out.extend_from_slice(&enc);
            out.extend_from_slice(&sign);
            out
        };
        // padding 让 (counter 2B + payload) 补齐到 16 的倍数：2+5+9=16，2+6+8=16
        let f0 = build(0, b"first", 9);
        let f1 = build(1, b"second", 8);
        let mut stream = f0.clone();
        stream.extend_from_slice(&f1);
        // 半帧输入
        let (pk, rest) = sec.decode_8370(&stream[..10]).unwrap();
        assert!(pk.is_empty());
        assert_eq!(rest.len(), 10);
        let (pk, rest) = sec.decode_8370(&stream).unwrap();
        assert!(rest.is_empty());
        assert_eq!(pk, vec![b"first".to_vec(), b"second".to_vec()]);
        // 回放 counter 0 → 报错
        assert_eq!(
            sec.decode_8370(&f0).unwrap_err(),
            SecurityError::ReplayedCounter
        );
    }

    #[test]
    fn auth_errors() {
        let mut sec = LocalSecurity::new();
        assert_eq!(
            sec.derive_tcp_key(b"ERROR", &[0u8; 32]).unwrap_err(),
            SecurityError::AuthRejected
        );
        assert_eq!(
            sec.derive_tcp_key(&[0u8; 10], &[0u8; 32]).unwrap_err(),
            SecurityError::InvalidLength
        );
        // 错误 key：签名校验失败
        let key = vec![0x01u8; 32];
        let plain = vec![0x22u8; 32];
        let mut response = aes_cbc_encrypt(&key, &plain).unwrap();
        response.extend_from_slice(&sha256(&plain));
        assert_eq!(
            sec.derive_tcp_key(&response, &[0x02u8; 32]).unwrap_err(),
            SecurityError::SignMismatch
        );
    }

    #[test]
    fn plaintext_error_frame_and_malformed() {
        let mut sec = LocalSecurity::new();
        let frame = [
            0x83, 0x70, 0x00, 0x05, 0x20, 0x0F, 0x00, 0x00, b'E', b'R', b'R', b'O', b'R',
        ];
        let (pk, rest) = sec.decode_8370(&frame).unwrap();
        assert!(rest.is_empty());
        assert_eq!(pk, vec![b"ERROR".to_vec()]);
        // 畸形头不 panic
        assert!(sec
            .decode_8370(&[0x00, 0x01, 0x02, 0x03, 0x04, 0x05, 0x06])
            .is_err());
        // 声明长度不足 16 的密文
        let bad = [0x83, 0x70, 0x00, 0x00, 0x20, 0x03, 0x00, 0x00];
        assert!(sec.decode_8370(&bad).is_err());
        // 未派生密钥时加密失败
        assert_eq!(
            sec.encode_8370(b"x", MSGTYPE_ENCRYPTED_REQUEST)
                .unwrap_err(),
            SecurityError::NoSessionKey
        );
    }
}
