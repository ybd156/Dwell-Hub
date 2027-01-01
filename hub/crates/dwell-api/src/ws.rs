//! WebSocket 实时通道（`GET /api/v1/ws`）。
//!
//! 协议（全部为文本帧）：
//! 1. 连接建立后立即发送 `{"type":"snapshot","snapshot":<HomeSnapshot>}`；
//! 2. 随后每个 `RegistryEvent` 原样序列化发送（自带 `type` 字段）；
//! 3. 订阅者落后被广播丢弃事件时发送 `{"type":"resync","skipped":n}`，客户端应重新拉取快照；
//! 4. 客户端发 `"ping"` 回 `"pong"`，其余文本忽略；收到 Close 或对端断开即结束任务。
//!
//! 每个连接一个独立 task + 独立 broadcast 订阅者：慢客户端只会让自己落后（触发 resync），
//! 不会阻塞其他连接或 Hub 广播。

use std::sync::Arc;
use std::time::Duration;

use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::extract::State;
use axum::response::Response;
use futures_util::stream::SplitSink;
use futures_util::{SinkExt, StreamExt};
use dwell_core::registry::HomeSnapshot;
use tokio::sync::broadcast::error::RecvError;
use tokio::time::timeout;
use tokio_util::sync::CancellationToken;

use crate::backend::HubBackend;
use crate::metrics::ApiMetrics;
use crate::rest::AppState;

/// 单帧写超时：客户端长时间不读导致发送缓冲写满时，主动断开这个慢客户端，
/// 避免它的任务与缓冲无限期占用资源（不影响其他连接）。
const SEND_TIMEOUT: Duration = Duration::from_secs(10);

/// 优雅退出时发送 Close 帧的等待上限。
const CLOSE_TIMEOUT: Duration = Duration::from_millis(200);

/// `GET /api/v1/ws`：升级为 WebSocket。
pub(crate) async fn ws_handler(ws: WebSocketUpgrade, State(state): State<AppState>) -> Response {
    let backend = state.backend.clone();
    let metrics = state.metrics.clone();
    let shutdown = state.shutdown.clone();
    ws.on_upgrade(move |socket| handle_socket(socket, backend, metrics, shutdown))
}

#[derive(serde::Serialize)]
struct SnapshotFrame<'a> {
    #[serde(rename = "type")]
    kind: &'static str,
    snapshot: &'a HomeSnapshot,
}

#[derive(serde::Serialize)]
struct ResyncFrame {
    #[serde(rename = "type")]
    kind: &'static str,
    skipped: u64,
}

/// 连接存活计数守卫：无论正常结束还是提前返回都会递减 `ws_active`。
struct ActiveGuard(ApiMetrics);

impl ActiveGuard {
    fn begin(metrics: ApiMetrics) -> Self {
        metrics.ws_started();
        Self(metrics)
    }
}

impl Drop for ActiveGuard {
    fn drop(&mut self) {
        self.0.ws_finished();
    }
}

/// 发送一帧文本。返回 `false` 表示连接已断、写超时（慢客户端）或服务正在退出。
async fn send_text(
    tx: &mut SplitSink<WebSocket, Message>,
    text: String,
    shutdown: &CancellationToken,
) -> bool {
    tokio::select! {
        biased;
        _ = shutdown.cancelled() => false,
        result = timeout(SEND_TIMEOUT, tx.send(Message::Text(text.into()))) => {
            matches!(result, Ok(Ok(())))
        }
    }
}

async fn handle_socket(
    socket: WebSocket,
    backend: Arc<dyn HubBackend>,
    metrics: ApiMetrics,
    shutdown: CancellationToken,
) {
    let _guard = ActiveGuard::begin(metrics);
    tracing::debug!("ws connection opened");

    // 顺序很重要：先订阅再取快照，避免两者之间产生的事件丢失。
    let mut events = backend.subscribe();
    let snapshot = backend.snapshot();

    let (mut tx, mut rx) = socket.split();

    let hello = SnapshotFrame {
        kind: "snapshot",
        snapshot: &snapshot,
    };
    let hello_text = match serde_json::to_string(&hello) {
        Ok(text) => text,
        Err(err) => {
            tracing::warn!(error = %err, "failed to serialize snapshot frame");
            return;
        }
    };
    if !send_text(&mut tx, hello_text, &shutdown).await {
        tracing::debug!("ws connection closed before snapshot was sent");
        return;
    }

    loop {
        tokio::select! {
            biased;
            _ = shutdown.cancelled() => break,
            event = events.recv() => {
                let text = match event {
                    Ok(event) => match serde_json::to_string(&event) {
                        Ok(text) => text,
                        Err(err) => {
                            tracing::warn!(error = %err, "failed to serialize registry event");
                            continue;
                        }
                    },
                    Err(RecvError::Lagged(skipped)) => {
                        match serde_json::to_string(&ResyncFrame { kind: "resync", skipped }) {
                            Ok(text) => text,
                            Err(err) => {
                                tracing::warn!(error = %err, "failed to serialize resync frame");
                                continue;
                            }
                        }
                    }
                    Err(RecvError::Closed) => break,
                };
                if !send_text(&mut tx, text, &shutdown).await {
                    break;
                }
            }
            incoming = rx.next() => {
                match incoming {
                    Some(Ok(Message::Text(text))) => {
                        if text.as_str() == "ping"
                            && !send_text(&mut tx, "pong".to_string(), &shutdown).await
                        {
                            break;
                        }
                    }
                    Some(Ok(Message::Close(_))) | None => break,
                    Some(Ok(_)) => {
                        // 二进制帧、协议层 Ping/Pong 等一律忽略（协议层 Pong 由底层自动回复）。
                    }
                    Some(Err(_)) => break,
                }
            }
        }
    }

    if shutdown.is_cancelled() {
        // 尽力告知客户端这是服务端主动关闭；写不出去也不等待。
        let _ = timeout(CLOSE_TIMEOUT, tx.send(Message::Close(None))).await;
    }

    tracing::debug!("ws connection closed");
}
