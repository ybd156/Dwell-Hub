//! 格力空调局域网 UDP 7000 协议的加解密原语（V1 = AES-128-ECB+PKCS7，V2 = AES-128-GCM）。
//!
//! 出处（公开源码，已逐行核对）：
//! - `tomikaa87/gree-remote` → `PythonCLI/gree.py`：`GENERIC_KEY`、`GENERIC_GCM_KEY`、`GCM_IV`、
//!   `GCM_ADD`、`add_pkcs7_padding`、`encrypt`/`decrypt`、`encrypt_GCM`/`decrypt_GCM`。
//! - `RobHofmann/HomeAssistant-GreeClimateComponent`（master 即 `hass-gree/gree-climate`）→
//!   `custom_components/gree_custom/aiogree/cipher.py`：`CipherV1`/`CipherV2` 与 `tests/test_cipher.py`
//!   中的已知向量（本文件测试直接使用这些向量）。
//!
//! 说明：
//! - 设备在 `bindok` 里返回的 `key` 是 16 个 ASCII 字符，这 16 个字节直接作为 AES-128 密钥。
//! - V1 的明文按 16 字节块做 PKCS7 填充；V2 使用固定 12 字节 IV + AAD `qualcomm-test`，
//!   16 字节认证 tag 由调用方放在信封的 `tag` 字段（base64）。
//! - 解密后载荷末尾可能带有非 UTF-8 的填充/垃圾字节（V2 某些固件用 0xFF 填充 `bc` 字段），
//!   源码的做法是先/后截取到最后一个 `}` 再解码。本模块的 `decrypt_*` 返回原始明文字节，
//!   截断与容错解码由 [`crate::pack::json_from_pack_bytes`] 完成。

use aes::cipher::{BlockDecrypt, BlockEncrypt, KeyInit};
use aes::Aes128;
use aes_gcm::aead::{Aead, Payload};
use aes_gcm::{Aes128Gcm, Nonce};
use base64::engine::general_purpose::{STANDARD, STANDARD_NO_PAD};
use base64::Engine;
use thiserror::Error;

/// V1（ECB）绑定前使用的通用密钥。出处：`gree.py` `GENERIC_KEY`。
pub const GENERIC_KEY_V1: &[u8; 16] = b"a3K8Bx%2r8Y7#xDh";
/// V2（GCM）绑定前使用的通用密钥。出处：`gree.py` `GENERIC_GCM_KEY`。
pub const GENERIC_KEY_V2: &[u8; 16] = b"{yxAHAY_Lm6pbC/<";
/// V2 固定 nonce（12 字节）。出处：`gree.py` `GCM_IV`。
pub const GCM_IV: [u8; 12] = [
    0x54, 0x40, 0x78, 0x44, 0x49, 0x67, 0x5a, 0x51, 0x6c, 0x5e, 0x63, 0x13,
];
/// V2 的附加认证数据。出处：`gree.py` `GCM_ADD`。
pub const GCM_AAD: &[u8] = b"qualcomm-test";
/// V2 认证 tag 长度（字节）。
pub const GCM_TAG_LEN: usize = 16;
/// AES-128 密钥长度（字节）。
pub const KEY_LEN: usize = 16;

/// 格力协议层错误。适配器会把它映射为 `dwell_core::adapter::AdapterError`。
#[derive(Debug, Error)]
pub enum GreeError {
    /// 加解密失败（base64 非法、长度非法、GCM tag 校验失败等）。
    #[error("crypto error: {0}")]
    Crypto(String),
    /// 调用方输入非法（参数、密钥长度、配置等）。
    #[error("invalid input: {0}")]
    Invalid(String),
    /// 对端回包不符合协议。
    #[error("protocol error: {0}")]
    Protocol(String),
    /// 等待设备回包超时（含：设备可能为新固件仅支持云 MQTT）。
    #[error("timeout: {0}")]
    Timeout(String),
    /// 设备/固件不支持该能力或字段。
    #[error("unsupported: {0}")]
    Unsupported(String),
    /// 网络 I/O 错误。
    #[error("io error: {0}")]
    Io(#[from] std::io::Error),
}

/// 标准 base64 编码（带 `=` 填充），与源码 `base64.b64encode` 一致。
pub fn b64_encode(data: &[u8]) -> String {
    STANDARD.encode(data)
}

/// base64 解码：容忍空白，带或不带 `=` 填充都接受（源码用 Python `base64.b64decode`，对填充较宽松）。
pub fn b64_decode(input: &str) -> Result<Vec<u8>, GreeError> {
    let cleaned: String = input.chars().filter(|c| !c.is_whitespace()).collect();
    if cleaned.is_empty() {
        return Err(GreeError::Crypto("empty base64 payload".into()));
    }
    let decoded = if cleaned.ends_with('=') {
        STANDARD.decode(cleaned.as_bytes())
    } else {
        STANDARD_NO_PAD.decode(cleaned.as_bytes())
    };
    decoded.map_err(|e| GreeError::Crypto(format!("invalid base64: {e}")))
}

/// 把外部给的密钥字节转成 16 字节 AES-128 密钥（`bindok.key` 的 ASCII 字节或配置里直接给的 16 字节）。
pub fn key_from_bytes(bytes: &[u8]) -> Result<[u8; KEY_LEN], GreeError> {
    <[u8; KEY_LEN]>::try_from(bytes).map_err(|_| {
        GreeError::Invalid(format!(
            "gree key must be exactly {KEY_LEN} bytes, got {}",
            bytes.len()
        ))
    })
}

/// 把 `bindok.key` 字符串转成 16 字节密钥。
pub fn key_from_str(key: &str) -> Result<[u8; KEY_LEN], GreeError> {
    key_from_bytes(key.as_bytes())
}

/// PKCS7 填充（块大小 16）。与 `gree.py::add_pkcs7_padding` 一致：总是追加 1..=16 字节。
pub fn pkcs7_pad(data: &[u8]) -> Vec<u8> {
    let pad = 16 - (data.len() % 16);
    let mut out = Vec::with_capacity(data.len() + pad);
    out.extend_from_slice(data);
    out.resize(data.len() + pad, pad as u8);
    out
}

/// 严格 PKCS7 去填充：填充长度必须在 1..=16 且所有填充字节相同。
pub fn pkcs7_unpad(data: &[u8]) -> Result<&[u8], GreeError> {
    if data.is_empty() || data.len() % 16 != 0 {
        return Err(GreeError::Crypto(format!(
            "invalid PKCS7 data length {}",
            data.len()
        )));
    }
    let pad = *data.last().unwrap_or(&0) as usize;
    if pad == 0 || pad > 16 || pad > data.len() {
        return Err(GreeError::Crypto(format!(
            "invalid PKCS7 padding length {pad}"
        )));
    }
    let split = data.len() - pad;
    if data[split..].iter().any(|&b| b as usize != pad) {
        return Err(GreeError::Crypto("invalid PKCS7 padding bytes".into()));
    }
    Ok(&data[..split])
}

/// V1 加密：AES-128-ECB + PKCS7，返回 base64 密文（对应 `gree.py::encrypt`）。
pub fn encrypt_v1(key: &[u8; KEY_LEN], plaintext: &[u8]) -> Result<String, GreeError> {
    let cipher =
        Aes128::new_from_slice(key).map_err(|_| GreeError::Crypto("invalid AES-128 key".into()))?;
    let mut buf = pkcs7_pad(plaintext);
    for chunk in buf.chunks_exact_mut(16) {
        cipher.encrypt_block(chunk.into());
    }
    Ok(b64_encode(&buf))
}

/// V1 解密：base64 → AES-128-ECB → 去填充，返回明文字节。
///
/// 与源码一致的容错：PKCS7 填充非法时（某些固件填充不规范）**不报错**，原样返回解密后的字节，
/// 由上层截取到最后一个 `}` 再解码（HA master `CipherV1.decrypt` 的 fallback 行为）。
/// 密钥错误时通常得到无法解析的垃圾字节，上层 JSON 解析会失败。
pub fn decrypt_v1(key: &[u8; KEY_LEN], pack_b64: &str) -> Result<Vec<u8>, GreeError> {
    let mut buf = b64_decode(pack_b64)?;
    if buf.is_empty() || buf.len() % 16 != 0 {
        return Err(GreeError::Crypto(format!(
            "V1 ciphertext length {} is not a positive multiple of 16",
            buf.len()
        )));
    }
    let cipher =
        Aes128::new_from_slice(key).map_err(|_| GreeError::Crypto("invalid AES-128 key".into()))?;
    for chunk in buf.chunks_exact_mut(16) {
        cipher.decrypt_block(chunk.into());
    }
    match pkcs7_unpad(&buf) {
        Ok(unpadded) => Ok(unpadded.to_vec()),
        Err(_) => Ok(buf),
    }
}

/// V2 加密：AES-128-GCM（固定 IV、固定 AAD），返回 `(pack_base64, tag_base64)`。
/// 对应 `gree.py::encrypt_GCM`。
pub fn encrypt_v2(key: &[u8; KEY_LEN], plaintext: &[u8]) -> Result<(String, String), GreeError> {
    let cipher = Aes128Gcm::new_from_slice(key)
        .map_err(|_| GreeError::Crypto("invalid AES-128 key".into()))?;
    let nonce = Nonce::from_slice(&GCM_IV);
    let ciphertext = cipher
        .encrypt(
            nonce,
            Payload {
                msg: plaintext,
                aad: GCM_AAD,
            },
        )
        .map_err(|_| GreeError::Crypto("V2 GCM encryption failed".into()))?;
    // aes-gcm 0.10 把 16 字节 tag 附在密文末尾。
    if ciphertext.len() < GCM_TAG_LEN {
        return Err(GreeError::Crypto("V2 GCM output shorter than tag".into()));
    }
    let (ct, tag) = ciphertext.split_at(ciphertext.len() - GCM_TAG_LEN);
    Ok((b64_encode(ct), b64_encode(tag)))
}

/// V2 解密：先校验 16 字节 tag（失败即返回错误），成功返回明文字节。
/// 对应 `gree.py::decrypt_GCM`（它先 `decrypt_and_verify`，再把 `0xFF` 去掉后 UTF-8 解码）。
pub fn decrypt_v2(
    key: &[u8; KEY_LEN],
    pack_b64: &str,
    tag_b64: &str,
) -> Result<Vec<u8>, GreeError> {
    let ciphertext = b64_decode(pack_b64)?;
    let tag = b64_decode(tag_b64)?;
    if tag.len() != GCM_TAG_LEN {
        return Err(GreeError::Crypto(format!(
            "V2 tag must be {GCM_TAG_LEN} bytes, got {}",
            tag.len()
        )));
    }
    let cipher = Aes128Gcm::new_from_slice(key)
        .map_err(|_| GreeError::Crypto("invalid AES-128 key".into()))?;
    let nonce = Nonce::from_slice(&GCM_IV);
    let mut msg = Vec::with_capacity(ciphertext.len() + GCM_TAG_LEN);
    msg.extend_from_slice(&ciphertext);
    msg.extend_from_slice(&tag);
    cipher
        .decrypt(
            nonce,
            Payload {
                msg: &msg,
                aad: GCM_AAD,
            },
        )
        .map_err(|_| {
            GreeError::Crypto("V2 GCM authentication failed (tag mismatch or wrong key)".into())
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    // 出处：hass-gree/gree-climate `tests/test_cipher.py`。
    const KNOWN_KEY: &[u8; 16] = b"0123456789abcdef";
    const KNOWN_PLAINTEXT: &str = r#"{"t":"status","mac":"a1b2c3d4e5f6","cols":["Pow"]}"#;
    const KNOWN_V1_CIPHERTEXT: &str =
        "FpOYBS8AEeklmEYStgCWuiPk3KD3Zi9EVuKN7PpeKBVDDYCHDRq1SxMpjeyLvYoN2egG25oDL4XgMoDqgSfZKQ==";
    const KNOWN_V2_CIPHERTEXT: &str =
        "i3fKw/EEZf5wEbrPdpe/74zwHJNK7RsgvwzZc5YfskspMzOtJl2tM9qX3jhp7vCMfNQ=";
    const KNOWN_V2_TAG: &str = "f3NinRCUZccLJ/8FirW7nA==";
    // 出处：hass-gree/gree-climate `tests/fakes/device.py`（V2 某些固件用 0xFF 填充 bc 字段）。
    const NON_UTF8_V2_CIPHERTEXT: &str =
        "JtoKliwtrZWlpNCVOSARFZVj6dJA0ET1ZFAxCLzdhOTTdG5N10OhtRdqKHNblceSwfLxUYS1LrdHoIiJc6rA07SZm06n";
    const NON_UTF8_V2_TAG: &str = "y/hmQ0ZLDnx6vSztOEftNg==";

    #[test]
    fn generic_keys_match_source_constants() {
        assert_eq!(GENERIC_KEY_V1, b"a3K8Bx%2r8Y7#xDh");
        assert_eq!(GENERIC_KEY_V2, b"{yxAHAY_Lm6pbC/<");
        assert_eq!(GENERIC_KEY_V1.len(), 16);
        assert_eq!(GENERIC_KEY_V2.len(), 16);
        assert_eq!(GCM_IV.len(), 12);
        assert_eq!(GCM_AAD, b"qualcomm-test");
    }

    #[test]
    fn v1_matches_known_vector() {
        let ct = encrypt_v1(KNOWN_KEY, KNOWN_PLAINTEXT.as_bytes()).unwrap();
        assert_eq!(ct, KNOWN_V1_CIPHERTEXT);
        let pt = decrypt_v1(KNOWN_KEY, KNOWN_V1_CIPHERTEXT).unwrap();
        assert_eq!(String::from_utf8(pt).unwrap(), KNOWN_PLAINTEXT);
    }

    #[test]
    fn v1_roundtrip_various_lengths() {
        for len in [0usize, 1, 15, 16, 17, 31, 32, 33, 200] {
            let data: Vec<u8> = (0..len).map(|i| (i * 7 % 251) as u8).collect();
            let ct = encrypt_v1(GENERIC_KEY_V1, &data).unwrap();
            let raw = b64_decode(&ct).unwrap();
            assert_eq!(raw.len() % 16, 0);
            assert!(raw.len() > data.len(), "PKCS7 always pads");
            let pt = decrypt_v1(GENERIC_KEY_V1, &ct).unwrap();
            assert_eq!(pt, data);
        }
    }

    #[test]
    fn v1_wrong_key_does_not_yield_plaintext() {
        let ct = encrypt_v1(KNOWN_KEY, KNOWN_PLAINTEXT.as_bytes()).unwrap();
        let out = decrypt_v1(GENERIC_KEY_V2, &ct).unwrap();
        assert_ne!(out, KNOWN_PLAINTEXT.as_bytes());
        // 截取到最后一个 '}' 后也不是合法 JSON（若碰巧含 '}' 则解析失败）。
        let trimmed = crate::pack::json_from_pack_bytes(&out);
        assert!(trimmed.is_err());
    }

    #[test]
    fn v1_rejects_bad_ciphertext() {
        assert!(matches!(
            decrypt_v1(KNOWN_KEY, ""),
            Err(GreeError::Crypto(_))
        ));
        assert!(matches!(
            decrypt_v1(KNOWN_KEY, "!!!not-base64!!!"),
            Err(GreeError::Crypto(_))
        ));
        let short = b64_encode(b"12345");
        assert!(matches!(
            decrypt_v1(KNOWN_KEY, &short),
            Err(GreeError::Crypto(_))
        ));
    }

    #[test]
    fn pkcs7_rules() {
        assert_eq!(pkcs7_pad(b""), vec![16u8; 16]);
        assert_eq!(pkcs7_pad(b"abc"), {
            let mut v = b"abc".to_vec();
            v.extend_from_slice(&[13u8; 13]);
            v
        });
        assert!(pkcs7_unpad(&[1u8; 15]).is_err());
        let mut bad = vec![7u8; 16];
        bad[15] = 2;
        assert!(pkcs7_unpad(&bad).is_err());
        assert_eq!(pkcs7_unpad(&[16u8; 16]).unwrap(), b"");
    }

    #[test]
    fn v2_matches_known_vector() {
        let (ct, tag) = encrypt_v2(KNOWN_KEY, KNOWN_PLAINTEXT.as_bytes()).unwrap();
        assert_eq!(ct, KNOWN_V2_CIPHERTEXT);
        assert_eq!(tag, KNOWN_V2_TAG);
        let pt = decrypt_v2(KNOWN_KEY, KNOWN_V2_CIPHERTEXT, KNOWN_V2_TAG).unwrap();
        assert_eq!(String::from_utf8(pt).unwrap(), KNOWN_PLAINTEXT);
    }

    #[test]
    fn v2_roundtrip_and_determinism() {
        let msg = br#"{"t":"cmd","opt":["Pow"],"p":[1]}"#;
        let (c1, t1) = encrypt_v2(GENERIC_KEY_V2, msg).unwrap();
        let (c2, t2) = encrypt_v2(GENERIC_KEY_V2, msg).unwrap();
        assert_eq!(c1, c2);
        assert_eq!(t1, t2);
        assert_eq!(b64_decode(&t1).unwrap().len(), 16);
        assert_eq!(decrypt_v2(GENERIC_KEY_V2, &c1, &t1).unwrap(), msg);
    }

    #[test]
    fn v2_detects_tampering() {
        let msg = KNOWN_PLAINTEXT.as_bytes();
        let (ct, tag) = encrypt_v2(KNOWN_KEY, msg).unwrap();
        let mut raw_ct = b64_decode(&ct).unwrap();
        raw_ct[0] ^= 0x01;
        let tampered_ct = b64_encode(&raw_ct);
        assert!(matches!(
            decrypt_v2(KNOWN_KEY, &tampered_ct, &tag),
            Err(GreeError::Crypto(_))
        ));

        let mut raw_tag = b64_decode(&tag).unwrap();
        raw_tag[15] ^= 0x80;
        let tampered_tag = b64_encode(&raw_tag);
        assert!(matches!(
            decrypt_v2(KNOWN_KEY, &ct, &tampered_tag),
            Err(GreeError::Crypto(_))
        ));

        // 换密钥 / 换 AAD 等价于 tag 校验失败
        assert!(matches!(
            decrypt_v2(GENERIC_KEY_V2, &ct, &tag),
            Err(GreeError::Crypto(_))
        ));

        // tag 长度非法 / 缺失
        assert!(matches!(
            decrypt_v2(KNOWN_KEY, &ct, &b64_encode(b"short")),
            Err(GreeError::Crypto(_))
        ));
        assert!(matches!(
            decrypt_v2(KNOWN_KEY, &ct, ""),
            Err(GreeError::Crypto(_))
        ));
    }

    #[test]
    fn v2_known_non_utf8_payload_decodes_lossily() {
        let pt = decrypt_v2(GENERIC_KEY_V2, NON_UTF8_V2_CIPHERTEXT, NON_UTF8_V2_TAG).unwrap();
        // 原始明文里 bc 字段是 8 个 0xFF，不是合法 UTF-8。
        assert!(std::str::from_utf8(&pt).is_err());
        let v = crate::pack::json_from_pack_bytes(&pt).unwrap();
        assert_eq!(v["t"], "dev");
        assert_eq!(v["bc"], "\u{fffd}".repeat(8));
    }

    #[test]
    fn key_helpers() {
        assert_eq!(
            key_from_bytes(b"0123456789abcdef").unwrap(),
            *b"0123456789abcdef"
        );
        assert!(matches!(
            key_from_bytes(b"short"),
            Err(GreeError::Invalid(_))
        ));
        assert_eq!(
            key_from_str("s5h0vcJrYgN0D5S9").unwrap(),
            *b"s5h0vcJrYgN0D5S9"
        );
        assert!(key_from_str("too-long-key-123456").is_err());
    }

    #[test]
    fn base64_padding_tolerant() {
        let raw = b"hello world!!";
        let padded = b64_encode(raw);
        let unpadded = padded.trim_end_matches('=').to_string();
        assert_eq!(b64_decode(&padded).unwrap(), raw);
        assert_eq!(b64_decode(&unpadded).unwrap(), raw);
        assert_eq!(b64_decode(&format!(" {padded}\n")).unwrap(), raw);
        assert!(b64_decode("").is_err());
    }
}
