//! 统一错误类型。

use dwell_core::AdapterError;
use thiserror::Error;

/// dwell-xiaomi 的底层错误。适配器对外（[`dwell_core::Adapter`]）统一转换为 [`AdapterError`]。
#[derive(Debug, Error)]
pub enum MipsError {
    /// MIPS 帧格式非法（截断、超长、缺 NUL、非 UTF-8、id 缺失等）。
    #[error("mips frame error: {0}")]
    Frame(String),
    /// mDNS 发现失败或 TXT profile 非法。
    #[error("hub discovery error: {0}")]
    Discovery(String),
    /// TXT `profile` 字段非法。
    #[error("invalid hub profile: {0}")]
    Profile(String),
    /// 凭据/证书 PEM 非法。
    #[error("invalid credentials: {0}")]
    Credentials(String),
    /// 请求超时。
    #[error("timeout: {0}")]
    Timeout(String),
    /// 传输层失败（MQTT/TLS/连接断开）。
    #[error("transport error: {0}")]
    Transport(String),
    /// 对端返回了无法理解的内容。
    #[error("protocol error: {0}")]
    Protocol(String),
    /// IO 错误。
    #[error("io error: {0}")]
    Io(#[from] std::io::Error),
}

impl From<MipsError> for AdapterError {
    fn from(e: MipsError) -> Self {
        match e {
            MipsError::Frame(m) | MipsError::Profile(m) => AdapterError::Protocol(m),
            MipsError::Credentials(m) => AdapterError::Auth(m),
            MipsError::Discovery(m) | MipsError::Transport(m) => AdapterError::NotConnected(m),
            MipsError::Timeout(m) => AdapterError::Timeout(m),
            MipsError::Protocol(m) => AdapterError::Protocol(m),
            MipsError::Io(e) => AdapterError::Io(e),
        }
    }
}
