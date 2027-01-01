//! 主密钥管理（32 字节）与凭证静态加密（XChaCha20-Poly1305）。
//!
//! 主密钥来源优先级：
//! 1. 环境变量 [`MASTER_KEY_ENV`]（`DWELL_MASTER_KEY`，64 位十六进制）；
//! 2. 数据目录下的 [`MASTER_KEY_FILE`]（`master.key`）：不存在时用 OS 随机源生成，
//!    以 `0600` 权限写入（数据目录不存在时以 `0700` 创建）。
//!
//! 落盘格式：`nonce`（24 字节，每次加密重新随机）与 `ciphertext || tag`（16 字节 tag）分列存放。
//! AAD 为 `"dwell-store:secret:v1:" || 条目名`，把密文绑定到具体条目，防止密文在条目间调换。
//!
//! 威胁模型见 crate 的 `README.md`。

use std::fmt;
use std::fs::{self, File, OpenOptions};
use std::io::{ErrorKind, Write};
use std::path::Path;

use chacha20poly1305::aead::{Aead, KeyInit, Payload};
use chacha20poly1305::{Key, XChaCha20Poly1305, XNonce};
use zeroize::Zeroize;

use crate::StoreError;

/// 环境变量名：64 位十六进制（32 字节）主密钥，优先级高于 `master.key`。
pub const MASTER_KEY_ENV: &str = "DWELL_MASTER_KEY";
/// 数据目录下保存主密钥的文件名。
pub const MASTER_KEY_FILE: &str = "master.key";
/// 主密钥长度（字节）。
pub const KEY_LEN: usize = 32;
/// XChaCha20-Poly1305 的 nonce 长度（字节）。
pub const NONCE_LEN: usize = 24;
/// Poly1305 认证标签长度（字节）。
pub const TAG_LEN: usize = 16;

const KEY_FILE_MODE: u32 = 0o600;
const DATA_DIR_MODE: u32 = 0o700;
/// AAD 前缀：把密文绑定到「dwell-store 凭证条目」这一用途。
const AAD_PREFIX: &[u8] = b"dwell-store:secret:v1:";
/// 改名前的 AAD 前缀：旧版本写入的凭证密文仍用它做认证，解密时兼容回退。
const LEGACY_AAD_PREFIX: &[u8] = b"qiju-store:secret:v1:";

/// 32 字节主密钥。`Debug` 输出脱敏；`Drop` 时清零内存。
pub struct MasterKey([u8; KEY_LEN]);

impl fmt::Debug for MasterKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("MasterKey([REDACTED])")
    }
}

impl Drop for MasterKey {
    fn drop(&mut self) {
        self.0.zeroize();
    }
}

impl MasterKey {
    /// 用 OS 随机源生成新的主密钥。
    pub fn generate() -> Result<Self, StoreError> {
        let mut bytes = [0u8; KEY_LEN];
        getrandom::fill(&mut bytes).map_err(os_rng_error)?;
        Ok(Self(bytes))
    }

    /// 解析 64 位十六进制主密钥（允许首尾空白）。错误信息只包含长度，不回显密钥内容。
    pub fn parse_hex(text: &str) -> Result<Self, StoreError> {
        let trimmed = text.trim();
        if trimmed.len() != KEY_LEN * 2 {
            return Err(StoreError::BadKey(format!(
                "master key must be {} hex characters, got {}",
                KEY_LEN * 2,
                trimmed.len()
            )));
        }
        let mut bytes = [0u8; KEY_LEN];
        hex::decode_to_slice(trimmed, &mut bytes)
            .map_err(|_| StoreError::BadKey("master key is not valid hexadecimal".into()))?;
        Ok(Self(bytes))
    }

    /// 读取环境变量 [`MASTER_KEY_ENV`]。未设置返回 `Ok(None)`；设置了但格式非法返回 [`StoreError::BadKey`]。
    pub fn from_env() -> Result<Option<Self>, StoreError> {
        match std::env::var(MASTER_KEY_ENV) {
            Ok(value) => Ok(Some(Self::parse_hex(&value)?)),
            Err(std::env::VarError::NotPresent) => Ok(None),
            Err(std::env::VarError::NotUnicode(_)) => Err(StoreError::BadKey(format!(
                "{MASTER_KEY_ENV} is not valid UTF-8"
            ))),
        }
    }

    /// 按优先级加载主密钥：环境变量 → `<data_dir>/master.key`（不存在则生成并写入）。
    pub fn load_or_create(data_dir: &Path) -> Result<Self, StoreError> {
        if let Some(key) = Self::from_env()? {
            return Ok(key);
        }
        let path = data_dir.join(MASTER_KEY_FILE);
        match fs::read_to_string(&path) {
            Ok(text) => {
                warn_if_permissions_loose(&path);
                Self::parse_hex(&text).map_err(|e| annotate_key_path(e, &path))
            }
            Err(e) if e.kind() == ErrorKind::NotFound => Self::create_key_file(data_dir, &path),
            Err(e) if e.kind() == ErrorKind::InvalidData => Err(StoreError::BadKey(format!(
                "{}: not valid UTF-8",
                path.display()
            ))),
            Err(e) => Err(StoreError::Io(e)),
        }
    }

    /// 加密一条凭证。返回 `(nonce, ciphertext || tag)`；每次调用都从 OS 随机源取新 nonce。
    /// AAD 绑定 `secret_name`：把密文搬到其他条目名下会解密失败。
    pub fn encrypt(
        &self,
        secret_name: &str,
        plaintext: &[u8],
    ) -> Result<([u8; NONCE_LEN], Vec<u8>), StoreError> {
        let cipher = self.cipher();
        let mut nonce_bytes = [0u8; NONCE_LEN];
        getrandom::fill(&mut nonce_bytes).map_err(os_rng_error)?;
        let nonce = XNonce::from(nonce_bytes);
        let aad = aad_for(secret_name);
        let ciphertext = cipher
            .encrypt(
                &nonce,
                Payload {
                    msg: plaintext,
                    aad: &aad,
                },
            )
            .map_err(|_| StoreError::Crypto("encryption failed".into()))?;
        Ok((nonce_bytes, ciphertext))
    }

    /// 解密一条凭证。主密钥不匹配、密文 / nonce / 条目名任一被改动都返回 [`StoreError::Crypto`]。
    pub fn decrypt(
        &self,
        secret_name: &str,
        nonce: &[u8],
        ciphertext: &[u8],
    ) -> Result<Vec<u8>, StoreError> {
        let nonce_bytes: [u8; NONCE_LEN] = nonce.try_into().map_err(|_| {
            StoreError::InvalidData(format!(
                "stored nonce has length {}, expected {NONCE_LEN}",
                nonce.len()
            ))
        })?;
        let cipher = self.cipher();
        let nonce = XNonce::from(nonce_bytes);
        let aad = aad_for(secret_name);
        let mut legacy = Vec::with_capacity(LEGACY_AAD_PREFIX.len() + secret_name.len());
        legacy.extend_from_slice(LEGACY_AAD_PREFIX);
        legacy.extend_from_slice(secret_name.as_bytes());
        cipher
            .decrypt(&nonce, Payload { msg: ciphertext, aad: &aad })
            .or_else(|_| cipher.decrypt(&nonce, Payload { msg: ciphertext, aad: &legacy }))
            .map_err(|_| {
                StoreError::Crypto(
                    "decryption failed: wrong master key or tampered ciphertext".into(),
                )
            })
    }

    fn cipher(&self) -> XChaCha20Poly1305 {
        let key = Key::from(self.0);
        XChaCha20Poly1305::new(&key)
    }

    fn to_hex(&self) -> String {
        hex::encode(self.0)
    }

    /// 首次启动：生成主密钥并原子发布到 `path`（已存在则回读，支持多进程并发启动）。
    fn create_key_file(data_dir: &Path, path: &Path) -> Result<Self, StoreError> {
        create_data_dir(data_dir)?;
        let key = Self::generate()?;
        let mut contents = key.to_hex().into_bytes();
        contents.push(b'\n');

        // 先写同目录临时文件（0600 + fsync），再 hard_link 发布为 master.key：
        // 并发进程只有一个能成功，其余回读已有密钥；崩溃不会留下半截的 master.key。
        let tmp = data_dir.join(format!(".{MASTER_KEY_FILE}.tmp-{}", random_suffix()?));
        write_new_private(&tmp, &contents)?;
        let linked = fs::hard_link(&tmp, path);
        let _ = fs::remove_file(&tmp);
        match linked {
            Ok(()) => {
                sync_dir_best_effort(data_dir);
                Ok(key)
            }
            Err(e) if e.kind() == ErrorKind::AlreadyExists => read_existing(path),
            Err(e)
                if e.kind() == ErrorKind::Unsupported
                    || e.kind() == ErrorKind::PermissionDenied =>
            {
                // 个别文件系统不支持硬链接：退化为 create_new 直接发布。
                match write_new_private(path, &contents) {
                    Ok(()) => {
                        sync_dir_best_effort(data_dir);
                        Ok(key)
                    }
                    Err(e2) if e2.kind() == ErrorKind::AlreadyExists => read_existing(path),
                    Err(e2) => Err(StoreError::Io(e2)),
                }
            }
            Err(e) => Err(StoreError::Io(e)),
        }
    }
}

/// 创建数据目录（含不存在的父目录），新建的目录权限为 `0700`；已存在的目录不改动。
pub(crate) fn create_data_dir(dir: &Path) -> Result<(), StoreError> {
    create_dir_all_private(dir).map_err(StoreError::Io)
}

fn read_existing(path: &Path) -> Result<MasterKey, StoreError> {
    let text = fs::read_to_string(path)?;
    warn_if_permissions_loose(path);
    MasterKey::parse_hex(&text).map_err(|e| annotate_key_path(e, path))
}

fn write_new_private(path: &Path, contents: &[u8]) -> std::io::Result<()> {
    let mut opts = OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(KEY_FILE_MODE);
    }
    let mut file = opts.open(path)?;
    file.write_all(contents)?;
    file.sync_all()?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        // 显式收紧权限，不依赖 umask。
        file.set_permissions(fs::Permissions::from_mode(KEY_FILE_MODE))?;
    }
    Ok(())
}

fn create_dir_all_private(dir: &Path) -> std::io::Result<()> {
    if dir.as_os_str().is_empty() || dir.exists() {
        return Ok(());
    }
    let mut builder = fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(DATA_DIR_MODE);
    }
    builder.create(dir)
}

fn sync_dir_best_effort(dir: &Path) {
    if let Ok(handle) = File::open(dir) {
        let _ = handle.sync_all();
    }
}

fn random_suffix() -> Result<String, StoreError> {
    let mut bytes = [0u8; 8];
    getrandom::fill(&mut bytes).map_err(os_rng_error)?;
    Ok(hex::encode(bytes))
}

fn aad_for(secret_name: &str) -> Vec<u8> {
    let mut aad = Vec::with_capacity(AAD_PREFIX.len() + secret_name.len());
    aad.extend_from_slice(AAD_PREFIX);
    aad.extend_from_slice(secret_name.as_bytes());
    aad
}

fn annotate_key_path(err: StoreError, path: &Path) -> StoreError {
    match err {
        StoreError::BadKey(msg) => StoreError::BadKey(format!("{}: {msg}", path.display())),
        other => other,
    }
}

fn os_rng_error(e: getrandom::Error) -> StoreError {
    StoreError::Io(std::io::Error::other(format!(
        "OS random source unavailable: {e}"
    )))
}

#[cfg(unix)]
fn warn_if_permissions_loose(path: &Path) {
    use std::os::unix::fs::PermissionsExt;
    if let Ok(meta) = fs::metadata(path) {
        let mode = meta.permissions().mode() & 0o777;
        if mode & 0o077 != 0 {
            tracing::warn!(
                path = %path.display(),
                mode = format_args!("{mode:o}"),
                "master key file is accessible by group/others; expected 0600"
            );
        }
    }
}

#[cfg(not(unix))]
fn warn_if_permissions_loose(_path: &Path) {}

#[cfg(test)]
mod tests {
    use super::*;

    // 仅用于单元测试的固定测试密钥，不是真实凭据。
    const TEST_KEY_A: &str = "000102030405060708090a0b0c0d0e0f101112131415161718191a1b1c1d1e1f";
    const TEST_KEY_B: &str = "ffeeddccbbaa99887766554433221100ffeeddccbbaa99887766554433221100";

    #[test]
    fn parse_hex_accepts_only_64_hex_chars() {
        let key = MasterKey::parse_hex(TEST_KEY_A).expect("valid key");
        assert_eq!(key.to_hex(), TEST_KEY_A);
        assert!(MasterKey::parse_hex(&format!("  {TEST_KEY_A}\n")).is_ok());
        assert!(matches!(
            MasterKey::parse_hex(""),
            Err(StoreError::BadKey(_))
        ));
        assert!(matches!(
            MasterKey::parse_hex(&TEST_KEY_A[..63]),
            Err(StoreError::BadKey(_))
        ));
        assert!(matches!(
            MasterKey::parse_hex(&format!("{TEST_KEY_A}0")),
            Err(StoreError::BadKey(_))
        ));
        let bad = format!("zz{}", &TEST_KEY_A[2..]);
        let err = MasterKey::parse_hex(&bad).expect_err("non-hex must fail");
        assert!(matches!(err, StoreError::BadKey(_)));
        assert!(!err.to_string().contains(&TEST_KEY_A[2..]));
    }

    #[test]
    fn debug_never_prints_key_material() {
        let key = MasterKey::parse_hex(TEST_KEY_A).expect("valid key");
        let rendered = format!("{key:?}");
        assert_eq!(rendered, "MasterKey([REDACTED])");
        assert!(!rendered.contains("00010203"));
    }

    #[test]
    fn encrypt_decrypt_roundtrip_binds_name_and_detects_tampering() {
        let key_a = MasterKey::parse_hex(TEST_KEY_A).expect("valid key");
        let key_b = MasterKey::parse_hex(TEST_KEY_B).expect("valid key");

        for plaintext in [&b""[..], &b"short"[..], &[0u8, 1, 2, 255, 254, 0, 7][..]] {
            let (nonce, ct) = key_a.encrypt("mijia.token", plaintext).expect("encrypt");
            assert_eq!(ct.len(), plaintext.len() + TAG_LEN);
            assert_eq!(
                key_a.decrypt("mijia.token", &nonce, &ct).expect("decrypt"),
                plaintext
            );

            // 换条目名（AAD 不匹配）
            assert!(matches!(
                key_a.decrypt("midea.token", &nonce, &ct),
                Err(StoreError::Crypto(_))
            ));
            // 错误密钥
            assert!(matches!(
                key_b.decrypt("mijia.token", &nonce, &ct),
                Err(StoreError::Crypto(_))
            ));
            // 篡改密文 / 篡改 nonce / 截断
            if !ct.is_empty() {
                let mut tampered = ct.clone();
                tampered[0] ^= 0x01;
                assert!(matches!(
                    key_a.decrypt("mijia.token", &nonce, &tampered),
                    Err(StoreError::Crypto(_))
                ));
                assert!(matches!(
                    key_a.decrypt("mijia.token", &nonce, &ct[..ct.len() - 1]),
                    Err(StoreError::Crypto(_))
                ));
            }
            let mut bad_nonce = nonce;
            bad_nonce[0] ^= 0x80;
            assert!(matches!(
                key_a.decrypt("mijia.token", &bad_nonce, &ct),
                Err(StoreError::Crypto(_))
            ));
            // nonce 长度非法
            assert!(matches!(
                key_a.decrypt("mijia.token", &nonce[..NONCE_LEN - 1], &ct),
                Err(StoreError::InvalidData(_))
            ));
        }
    }

    #[test]
    fn encrypt_uses_fresh_nonce_every_time() {
        let key = MasterKey::parse_hex(TEST_KEY_A).expect("valid key");
        let (n1, c1) = key.encrypt("token", b"same plaintext").expect("encrypt");
        let (n2, c2) = key.encrypt("token", b"same plaintext").expect("encrypt");
        assert_ne!(n1, n2);
        assert_ne!(c1, c2);
        assert_eq!(
            key.decrypt("token", &n1, &c1).expect("decrypt"),
            b"same plaintext"
        );
        assert_eq!(
            key.decrypt("token", &n2, &c2).expect("decrypt"),
            b"same plaintext"
        );
    }

    #[test]
    fn generated_keys_are_random_and_parseable() {
        let k1 = MasterKey::generate().expect("generate");
        let k2 = MasterKey::generate().expect("generate");
        assert_ne!(k1.to_hex(), k2.to_hex());
        let reparsed = MasterKey::parse_hex(&k1.to_hex()).expect("reparse");
        assert_eq!(reparsed.to_hex(), k1.to_hex());
    }
}
