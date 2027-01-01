//! 加密版本判定与“密钥 + 版本”组合的 [`GreeCipher`]。
//!
//! 源码依据：
//! - `tomikaa87/gree-remote` `PythonCLI/gree.py`：扫描回包若信封含 `tag` → GCM，否则 ECB；
//!   绑定先按 ECB 发，超时无响应再改用 GCM 重试（`bind_device`）。
//! - `RobHofmann/HomeAssistant-GreeClimateComponent` `aiogree/helpers.py::gree_decrypt_pack`：
//!   绑定前用通用 V1 密钥解包时，若回包带 `tag` 且密钥是通用 V1 密钥，则改用通用 V2 密钥（GCM）；
//!   `aiogree/api.py::_bind_ciphers`：按配置版本（默认 V1）先试，失败再回退到另一个版本。
//! - `cmroche/greeclimate` `network.py::DeviceProtocol2`：`i == 1`（bind）用通用密钥，其余用设备密钥。
//!
//! 因此“自动判定”分两层：
//! 1. **解包**：信封带 `tag` → V2（GCM），否则 V1（ECB）。见 [`decrypt_auto`]。
//! 2. **绑定握手**：`Auto` 依次尝试 V1、V2（[`candidate_versions`]）；某一版本绑定成功并拿到设备
//!    key 后，后续所有请求都用该版本 + 设备 key。

use std::fmt;
use std::str::FromStr;

use serde::{Deserialize, Serialize};

use crate::crypto::{self, GreeError, GENERIC_KEY_V1, GENERIC_KEY_V2, KEY_LEN};

/// 配置里的加密版本选择。`Auto` 表示运行时按源码逻辑探测（先 V1，超时再 V2）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum GreeEncryption {
    #[default]
    Auto,
    V1,
    V2,
}

impl GreeEncryption {
    pub fn as_str(self) -> &'static str {
        match self {
            GreeEncryption::Auto => "auto",
            GreeEncryption::V1 => "v1",
            GreeEncryption::V2 => "v2",
        }
    }
}

impl fmt::Display for GreeEncryption {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for GreeEncryption {
    type Err = GreeError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.trim().to_ascii_lowercase().as_str() {
            "auto" | "" => Ok(GreeEncryption::Auto),
            "v1" | "1" | "ecb" => Ok(GreeEncryption::V1),
            "v2" | "2" | "gcm" => Ok(GreeEncryption::V2),
            other => Err(GreeError::Invalid(format!(
                "unknown gree encryption {other:?} (expected auto|v1|v2)"
            ))),
        }
    }
}

/// 已确定的协议加密版本。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum CipherVersion {
    V1,
    V2,
}

impl CipherVersion {
    /// 绑定前使用的通用密钥。
    pub fn generic_key(self) -> &'static [u8; KEY_LEN] {
        match self {
            CipherVersion::V1 => GENERIC_KEY_V1,
            CipherVersion::V2 => GENERIC_KEY_V2,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            CipherVersion::V1 => "v1",
            CipherVersion::V2 => "v2",
        }
    }
}

impl fmt::Display for CipherVersion {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// 自动模式下尝试绑定握手的版本顺序（先 V1，再 V2）。固定模式下只尝试指定版本。
pub fn candidate_versions(encryption: GreeEncryption) -> &'static [CipherVersion] {
    match encryption {
        GreeEncryption::Auto => &[CipherVersion::V1, CipherVersion::V2],
        GreeEncryption::V1 => &[CipherVersion::V1],
        GreeEncryption::V2 => &[CipherVersion::V2],
    }
}

/// 加密后的 pack：base64 密文 + 可选 base64 tag（V2 必需）。
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct EncryptedPack {
    pub pack: String,
    pub tag: Option<String>,
}

impl EncryptedPack {
    pub fn new(pack: impl Into<String>, tag: Option<String>) -> Self {
        Self {
            pack: pack.into(),
            tag,
        }
    }
}

/// 某个版本 + 某把密钥的加解密器。`Debug` 不打印密钥。
#[derive(Clone, PartialEq, Eq)]
pub struct GreeCipher {
    version: CipherVersion,
    key: [u8; KEY_LEN],
}

impl fmt::Debug for GreeCipher {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("GreeCipher")
            .field("version", &self.version)
            .field("key", &"<redacted>")
            .finish()
    }
}

impl GreeCipher {
    pub fn new(version: CipherVersion, key: [u8; KEY_LEN]) -> Self {
        Self { version, key }
    }

    /// 指定版本的通用密钥（绑定/扫描用）。
    pub fn generic(version: CipherVersion) -> Self {
        Self {
            version,
            key: *version.generic_key(),
        }
    }

    pub fn version(&self) -> CipherVersion {
        self.version
    }

    /// 用同一版本、换一把密钥（例如绑定成功后换成设备 key）。
    pub fn with_key(&self, key: [u8; KEY_LEN]) -> Self {
        Self {
            version: self.version,
            key,
        }
    }

    /// 加密一段明文（JSON 字符串的字节），返回可直接放进信封的 base64 pack/tag。
    pub fn encrypt(&self, plaintext: &[u8]) -> Result<EncryptedPack, GreeError> {
        match self.version {
            CipherVersion::V1 => Ok(EncryptedPack::new(
                crypto::encrypt_v1(&self.key, plaintext)?,
                None,
            )),
            CipherVersion::V2 => {
                let (pack, tag) = crypto::encrypt_v2(&self.key, plaintext)?;
                Ok(EncryptedPack::new(pack, Some(tag)))
            }
        }
    }

    /// 用本 cipher 的版本解密一个信封 pack。V2 必须有 tag；V1 忽略 tag。
    pub fn decrypt(&self, pack: &EncryptedPack) -> Result<Vec<u8>, GreeError> {
        match self.version {
            CipherVersion::V1 => crypto::decrypt_v1(&self.key, &pack.pack),
            CipherVersion::V2 => {
                let tag = pack.tag.as_deref().ok_or_else(|| {
                    GreeError::Protocol("V2 (GCM) reply is missing the `tag` field".into())
                })?;
                crypto::decrypt_v2(&self.key, &pack.pack, tag)
            }
        }
    }
}

/// 未知版本时自动判定并解密：信封带 `tag` → V2，否则 V1（与源码判据一致）。
///
/// 返回判定出的版本与明文字节。若调用方期望“先试 V1、失败再试 V2”，注意：V2 的 GCM 需要
/// `tag` 才能校验，没有 `tag` 的密文无法按 V2 解密，因此 `tag` 的存在本身就是源码使用的判据。
/// 绑定握手阶段的 V1→V2 回退见 [`candidate_versions`]。
pub fn decrypt_auto(
    key: &[u8; KEY_LEN],
    pack: &EncryptedPack,
) -> Result<(CipherVersion, Vec<u8>), GreeError> {
    if let Some(tag) = pack.tag.as_deref() {
        let plain = crypto::decrypt_v2(key, &pack.pack, tag)?;
        return Ok((CipherVersion::V2, plain));
    }
    let plain = crypto::decrypt_v1(key, &pack.pack)?;
    Ok((CipherVersion::V1, plain))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pack::json_from_pack_bytes;

    const MSG: &str = r#"{"t":"bindok","mac":"00005e005302","key":"0123456789abcdef","r":200}"#;

    #[test]
    fn cipher_v1_roundtrip_and_no_tag() {
        let cipher = GreeCipher::generic(CipherVersion::V1);
        let enc = cipher.encrypt(MSG.as_bytes()).unwrap();
        assert!(enc.tag.is_none());
        assert_eq!(cipher.decrypt(&enc).unwrap(), MSG.as_bytes());
        let (ver, plain) = decrypt_auto(GENERIC_KEY_V1, &enc).unwrap();
        assert_eq!(ver, CipherVersion::V1);
        assert_eq!(plain, MSG.as_bytes());
    }

    #[test]
    fn cipher_v2_roundtrip_with_device_key() {
        let key = *b"s5h0vcJrYgN0D5S9";
        let cipher = GreeCipher::new(CipherVersion::V2, key);
        let enc = cipher.encrypt(MSG.as_bytes()).unwrap();
        assert!(enc.tag.is_some());
        assert_eq!(cipher.decrypt(&enc).unwrap(), MSG.as_bytes());
        let (ver, plain) = decrypt_auto(&key, &enc).unwrap();
        assert_eq!(ver, CipherVersion::V2);
        assert_eq!(plain, MSG.as_bytes());
    }

    #[test]
    fn v2_without_tag_is_rejected() {
        let cipher = GreeCipher::new(CipherVersion::V2, *b"s5h0vcJrYgN0D5S9");
        let mut enc = cipher.encrypt(MSG.as_bytes()).unwrap();
        enc.tag = None;
        assert!(matches!(cipher.decrypt(&enc), Err(GreeError::Protocol(_))));
    }

    #[test]
    fn v1_tagged_payload_is_treated_as_v2_by_auto() {
        // 信封带 tag 就按 GCM 解；用 V1 密文冒充会被 tag 校验拒绝。
        let v1 = GreeCipher::generic(CipherVersion::V1)
            .encrypt(MSG.as_bytes())
            .unwrap();
        let fake = EncryptedPack::new(v1.pack.clone(), Some(crypto::b64_encode(&[0u8; 16])));
        assert!(matches!(
            decrypt_auto(GENERIC_KEY_V1, &fake),
            Err(GreeError::Crypto(_))
        ));
    }

    #[test]
    fn debug_redacts_key() {
        let cipher = GreeCipher::new(CipherVersion::V2, *b"s5h0vcJrYgN0D5S9");
        let dbg = format!("{cipher:?}");
        assert!(dbg.contains("redacted"));
        assert!(!dbg.contains("s5h0vcJrYgN0D5S9"));
    }

    #[test]
    fn candidates_follow_source_fallback_order() {
        assert_eq!(
            candidate_versions(GreeEncryption::Auto),
            &[CipherVersion::V1, CipherVersion::V2]
        );
        assert_eq!(candidate_versions(GreeEncryption::V1), &[CipherVersion::V1]);
        assert_eq!(candidate_versions(GreeEncryption::V2), &[CipherVersion::V2]);
    }

    #[test]
    fn encryption_from_str() {
        assert_eq!(
            "auto".parse::<GreeEncryption>().unwrap(),
            GreeEncryption::Auto
        );
        assert_eq!("V1".parse::<GreeEncryption>().unwrap(), GreeEncryption::V1);
        assert_eq!("ecb".parse::<GreeEncryption>().unwrap(), GreeEncryption::V1);
        assert_eq!("gcm".parse::<GreeEncryption>().unwrap(), GreeEncryption::V2);
        assert!("v3".parse::<GreeEncryption>().is_err());
    }

    #[test]
    fn decrypted_garbage_is_not_json() {
        let cipher = GreeCipher::generic(CipherVersion::V1);
        let enc = cipher.encrypt(b"not json at all").unwrap();
        let plain = cipher.decrypt(&enc).unwrap();
        assert!(json_from_pack_bytes(&plain).is_err());
    }
}
