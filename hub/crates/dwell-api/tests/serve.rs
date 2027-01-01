//! `serve()` 真实端口测试：绑定、错误返回与优雅退出。

mod common;

use std::time::{Duration, Instant};

use common::*;
use futures_util::StreamExt;
use dwell_api::{serve, ApiError};
use tokio::net::TcpListener;
use tokio::time::timeout;
use tokio_tungstenite::tungstenite::Message;
use tokio_util::sync::CancellationToken;

async fn spawn_serve(
    backend: std::sync::Arc<dyn dwell_api::HubBackend>,
) -> (
    std::net::SocketAddr,
    CancellationToken,
    tokio::task::JoinHandle<Result<(), ApiError>>,
) {
    let addr = free_port();
    let mut cfg = test_cfg();
    cfg.bind = addr;
    let shutdown = CancellationToken::new();
    let handle = tokio::spawn(serve(backend, cfg, shutdown.clone()));
    // 等端口可连接（探针连接立即关闭）。
    let deadline = Instant::now() + Duration::from_secs(3);
    while tokio::net::TcpStream::connect(addr).await.is_err() {
        assert!(
            Instant::now() < deadline,
            "serve did not start listening on {addr}"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    (addr, shutdown, handle)
}

#[tokio::test]
async fn serve_stops_within_one_second_after_cancel() {
    let fake = FakeBackend::new();
    let (_addr, shutdown, handle) = spawn_serve(fake).await;

    let started = Instant::now();
    shutdown.cancel();
    let result = timeout(Duration::from_secs(1), handle)
        .await
        .expect("serve must return within 1s of cancellation")
        .expect("serve task panicked");
    assert!(result.is_ok(), "serve returned error: {result:?}");
    assert!(started.elapsed() < Duration::from_secs(1));
}

#[tokio::test]
async fn serve_closes_open_websockets_and_returns_within_one_second() {
    let fake = FakeBackend::new();
    fake.add_device(lamp());
    let (addr, shutdown, handle) = spawn_serve(fake.clone()).await;

    let mut ws = ws_connect(addr).await;
    assert_eq!(next_json(&mut ws).await["type"], "snapshot");

    let started = Instant::now();
    shutdown.cancel();
    let result = timeout(Duration::from_secs(1), handle)
        .await
        .expect("serve must return within 1s even with an open WebSocket")
        .expect("serve task panicked");
    assert!(result.is_ok(), "serve returned error: {result:?}");
    assert!(started.elapsed() < Duration::from_secs(1));

    // 服务端主动发送 Close（或直接结束流），客户端不会一直挂起。
    let closing = timeout(Duration::from_secs(1), async {
        loop {
            match ws.next().await {
                None => break,
                Some(Ok(Message::Close(_))) => break,
                Some(Ok(Message::Ping(_) | Message::Pong(_))) => continue,
                Some(Ok(other)) => panic!("unexpected frame during shutdown: {other:?}"),
                Some(Err(_)) => break,
            }
        }
    })
    .await;
    assert!(
        closing.is_ok(),
        "client should observe the server closing the WebSocket"
    );
}

#[tokio::test]
async fn serve_reports_bind_error_when_port_is_taken() {
    let occupied = TcpListener::bind("127.0.0.1:0").await.expect("occupy port");
    let addr = occupied.local_addr().expect("local addr");
    let mut cfg = test_cfg();
    cfg.bind = addr;

    let result = serve(FakeBackend::new(), cfg, CancellationToken::new()).await;
    let err = result.expect_err("binding an occupied port must fail");
    assert!(matches!(err, ApiError::Io(_)), "unexpected error: {err:?}");
    let text = err.to_string();
    assert!(text.contains("dwell-api I/O error"), "Display: {text}");
    drop(occupied);
}
