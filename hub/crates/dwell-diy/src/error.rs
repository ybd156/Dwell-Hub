//! 自研设备适配器的错误类型（可序列化给前端展示，中文说明）。

use dwell_core::adapter::AdapterError;

/// 自研设备操作错误。
#[derive(Debug, Clone, PartialEq, thiserror::Error)]
pub enum DiyError {
    /// 设备未配对或已删除。
    #[error("设备不存在：{0}")]
    NotFound(String),
    /// 请求参数不合法（host / port / token / kind 等）。
    #[error("参数无效：{0}")]
    Invalid(String),
    /// 设备无法连接（网络不通、拒绝连接、DNS 失败）。
    #[error("无法连接设备：{0}")]
    Unreachable(String),
    /// 设备拒绝了配对 token（HTTP 401/403）。
    #[error("设备拒绝访问：{0}")]
    Auth(String),
    /// 设备响应不符合统一 JSON 协议（非 JSON、缺字段、版本过高、HTTP 404 等）。
    #[error("设备协议不兼容：{0}")]
    Protocol(String),
    /// 设备离线或返回 503。
    #[error("设备离线：{0}")]
    Offline(String),
    /// 请求超时。
    #[error("设备响应超时：{0}")]
    Timeout(String),
    /// 设备固件不支持该能力（ack `ok=false, code=unsupported`）。
    #[error("设备不支持该能力：{0}")]
    Unsupported(String),
    /// 内部错误。
    #[error("{0}")]
    Internal(String),
}

impl DiyError {
    /// 机器可读错误码（REST 错误体 `code` 字段）。
    pub fn code(&self) -> &'static str {
        match self {
            Self::NotFound(_) => "diy_not_found",
            Self::Invalid(_) => "diy_invalid",
            Self::Unreachable(_) => "diy_unreachable",
            Self::Auth(_) => "diy_auth",
            Self::Protocol(_) => "diy_protocol",
            Self::Offline(_) => "diy_offline",
            Self::Timeout(_) => "diy_timeout",
            Self::Unsupported(_) => "diy_unsupported",
            Self::Internal(_) => "diy_internal",
        }
    }

    /// 建议的 HTTP 状态码。
    pub fn http_status(&self) -> u16 {
        match self {
            Self::NotFound(_) => 404,
            Self::Invalid(_) => 422,
            Self::Unreachable(_) | Self::Auth(_) | Self::Protocol(_) => 502,
            Self::Offline(_) => 503,
            Self::Timeout(_) => 504,
            Self::Unsupported(_) => 422,
            Self::Internal(_) => 500,
        }
    }

    /// 转成 `dwell-core` 适配器错误（用于命令路由的 AckCode 映射）。
    pub fn into_adapter_error(self) -> AdapterError {
        match self {
            Self::NotFound(m) => AdapterError::NotConnected(m),
            Self::Invalid(m) => AdapterError::Invalid(m),
            Self::Unreachable(m) | Self::Internal(m) => AdapterError::Other(m),
            Self::Auth(m) => AdapterError::Auth(m),
            Self::Protocol(m) => AdapterError::Protocol(m),
            Self::Offline(m) => AdapterError::Offline(m),
            Self::Timeout(m) => AdapterError::Timeout(m),
            Self::Unsupported(m) => AdapterError::Unsupported(m),
        }
    }
}
