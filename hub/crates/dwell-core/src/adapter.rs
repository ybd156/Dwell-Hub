//! 适配器契约。每个生态一个 crate，实现 [`Adapter`]。

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use thiserror::Error;
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

use crate::model::{AckCode, AdapterEvent, DeviceCommand, DeviceId, Eco};

/// 适配器错误。Hub 会把它们映射为 [`AckCode`]。
#[derive(Debug, Error)]
pub enum AdapterError {
    #[error("adapter not connected: {0}")]
    NotConnected(String),
    #[error("device offline: {0}")]
    Offline(String),
    #[error("unsupported capability or device: {0}")]
    Unsupported(String),
    #[error("invalid argument: {0}")]
    Invalid(String),
    #[error("request timeout: {0}")]
    Timeout(String),
    #[error("protocol error: {0}")]
    Protocol(String),
    #[error("authentication failed: {0}")]
    Auth(String),
    #[error("io error: {0}")]
    Io(#[from] std::io::Error),
    #[error("{0}")]
    Other(String),
}

impl AdapterError {
    pub fn ack_code(&self) -> AckCode {
        match self {
            AdapterError::NotConnected(_) | AdapterError::Auth(_) => AckCode::NotConnected,
            AdapterError::Offline(_) => AckCode::Offline,
            AdapterError::Unsupported(_) => AckCode::Unsupported,
            AdapterError::Invalid(_) => AckCode::Invalid,
            AdapterError::Timeout(_) => AckCode::Timeout,
            _ => AckCode::AdapterError,
        }
    }
}

/// 适配器运行结果（`run` 正常返回意味着已优雅停止或连接终止）。
pub type AdapterResult<T> = Result<T, AdapterError>;

/// 生态适配器。
///
/// 生命周期：
/// 1. `connect(config)` 建立凭证/连接（或懒连接）；
/// 2. `run(events, shutdown)` 持续工作：发现设备、上报 [`AdapterEvent`]、直到 `shutdown` 被取消；
/// 3. 期间 Hub 可随时调用 `command()` 下发指令，返回 `Ok(())` 表示设备/网关已确认。
///
/// 实现必须满足：
/// - `run` 在 `shutdown.cancelled()` 时尽快返回 `Ok(())`；
/// - `command` 不阻塞事件循环超过一个请求超时（建议 ≤ 3 s）；
/// - 同一设备的状态上报只发增量，不重复发全量。
#[async_trait]
pub trait Adapter: Send + Sync + 'static {
    fn eco(&self) -> Eco;

    async fn run(
        &self,
        events: mpsc::Sender<AdapterEvent>,
        shutdown: CancellationToken,
    ) -> AdapterResult<()>;

    async fn command(&self, cmd: DeviceCommand) -> AdapterResult<()>;

    /// 账号续期后热更新云端访问令牌（仅使用云兜底的适配器需要实现）。
    fn update_cloud_token(&self, _access_token: String, _refresh_token: Option<String>) {}
}

/// 健康状态（供 API 展示“生态接入”页的连接状态）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AdapterHealth {
    pub eco: Eco,
    pub connected: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gateway_id: Option<String>,
    /// 最近一次成功同步/收到消息的时间（Unix 毫秒）。
    #[serde(default)]
    pub last_seen_at: i64,
}

impl AdapterHealth {
    pub fn new(eco: Eco, connected: bool) -> Self {
        Self {
            eco,
            connected,
            detail: None,
            gateway_id: None,
            last_seen_at: 0,
        }
    }
}

/// 在线状态辅助：适配器可以忽略。
pub fn online_event(device_id: impl Into<DeviceId>, online: bool, ts: i64) -> AdapterEvent {
    AdapterEvent::Online {
        device_id: device_id.into(),
        online,
        ts,
    }
}
