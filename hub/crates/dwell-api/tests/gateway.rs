//! 飞牛统一网关模式：Unix Socket、公开前缀、X-Trim-* 身份头与成员权限矩阵。
#![cfg(unix)]

use std::path::Path;
use std::time::Duration;

mod common;

use common::*;
use dwell_api::{ApiConfig, GatewayConfig};
use serde_json::{json, Value};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::UnixStream;
use tokio_util::sync::CancellationToken;

const ADMIN: &[(&str, &str)] = &[
    ("X-Trim-Userid", "1000"),
    ("X-Trim-Username", "admin"),
    ("X-Trim-Isadmin", "true"),
];
const MEMBER: &[(&str, &str)] = &[
    ("X-Trim-Userid", "1001"),
    ("X-Trim-Username", "alice"),
    ("X-Trim-Isadmin", "false"),
];

async fn unix_http(
    socket: &Path,
    method: &str,
    path: &str,
    headers: &[(&str, &str)],
    body: Option<&str>,
) -> (u16, String, String) {
    let mut stream = UnixStream::connect(socket).await.expect("connect unix socket");
    let mut req = format!("{method} {path} HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n");
    for (k, v) in headers {
        req.push_str(&format!("{k}: {v}\r\n"));
    }
    if let Some(b) = body {
        req.push_str("Content-Type: application/json\r\n");
        req.push_str(&format!("Content-Length: {}\r\n", b.len()));
    }
    req.push_str("\r\n");
    if let Some(b) = body {
        req.push_str(b);
    }
    stream.write_all(req.as_bytes()).await.expect("write request");
    let mut buf = Vec::new();
    stream.read_to_end(&mut buf).await.expect("read response");
    let text = String::from_utf8_lossy(&buf).to_string();
    let (head, body) = text.split_once("\r\n\r\n").unwrap_or((&text, ""));
    let status = head
        .lines()
        .next()
        .and_then(|l| l.split_whitespace().nth(1))
        .and_then(|s| s.parse::<u16>().ok())
        .unwrap_or(0);
    (status, head.to_string(), body.to_string())
}

async fn spawn_gateway() -> (tempfile::TempDir, std::path::PathBuf, std::sync::Arc<FakeBackend>, CancellationToken) {
    let dir = tempfile::tempdir().expect("tempdir");
    let web = dir.path().join("web");
    std::fs::create_dir_all(&web).unwrap();
    std::fs::write(web.join("index.html"), "<!doctype html><title>INDEX</title>").unwrap();
    let socket = dir.path().join("app.sock");
    let backend = FakeBackend::new();
    let mut cfg = test_cfg();
    cfg.static_dir = Some(web);
    cfg.gateway = Some(GatewayConfig::new(&socket, "/app/dwellhub"));
    let shutdown = CancellationToken::new();
    let b = backend.clone();
    let sd = shutdown.clone();
    tokio::spawn(async move {
        let _ = dwell_api::serve(b, cfg, sd).await;
    });
    for _ in 0..50 {
        if socket.exists() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(socket.exists(), "gateway socket should be created");
    (dir, socket, backend, shutdown)
}

fn json_body(body: &str) -> Value {
    serde_json::from_str(body).unwrap_or_else(|e| panic!("invalid json: {e}: {body}"))
}

#[tokio::test]
async fn gateway_requires_identity_and_serves_prefixed_api_and_static() {
    let (_dir, socket, _backend, shutdown) = spawn_gateway().await;

    // 没有网关身份头：API 返回 JSON 401，页面返回 401 文本。
    let (status, _, body) = unix_http(&socket, "GET", "/app/dwellhub/api/v1/health", &[], None).await;
    assert_eq!(status, 401);
    assert_eq!(json_body(&body)["error"], "unauthenticated");
    let (status, _, _) = unix_http(&socket, "GET", "/app/dwellhub/", &[], None).await;
    assert_eq!(status, 401);

    // 带前缀的 API 命中路由（而不是落到静态 index）。
    let (status, _, body) = unix_http(&socket, "GET", "/app/dwellhub/api/v1/health", ADMIN, None).await;
    assert_eq!(status, 200);
    assert_eq!(json_body(&body)["status"], "ok");

    // 未知 API 返回 JSON 404。
    let (status, _, body) = unix_http(&socket, "GET", "/app/dwellhub/api/v1/nope", ADMIN, None).await;
    assert_eq!(status, 404);
    assert_eq!(json_body(&body)["error"], "not_found");

    // 静态页面与资源在带斜杠前缀下可用；不带斜杠的入口 308 到带斜杠地址。
    let (status, _, body) = unix_http(&socket, "GET", "/app/dwellhub/", MEMBER, None).await;
    assert_eq!(status, 200);
    assert!(body.contains("INDEX"));
    let (status, head, _) = unix_http(&socket, "GET", "/app/dwellhub?x=1", &[], None).await;
    assert_eq!(status, 308);
    assert!(head.to_ascii_lowercase().contains("location: /app/dwellhub/?x=1"), "{head}");

    // 兼容网关已剥离前缀的转发方式。
    let (status, _, body) = unix_http(&socket, "GET", "/api/v1/health", ADMIN, None).await;
    assert_eq!(status, 200);
    assert_eq!(json_body(&body)["status"], "ok");

    // 身份信息来自网关头。
    let (status, _, body) = unix_http(&socket, "GET", "/app/dwellhub/api/v1/auth/me", MEMBER, None).await;
    assert_eq!(status, 200);
    let me = json_body(&body);
    assert_eq!(me["source"], "fnos");
    assert_eq!(me["uid"], "1001");
    assert_eq!(me["username"], "alice");
    assert_eq!(me["is_admin"], false);
    assert_eq!(me["member_policy"], "readonly");
    assert_eq!(me["can_view"], true);
    assert_eq!(me["can_control"], false);
    assert_eq!(me["can_admin"], false);

    shutdown.cancel();
}

#[tokio::test]
async fn gateway_member_policy_matrix_readonly_control_denied() {
    let (_dir, socket, backend, shutdown) = spawn_gateway().await;
    let dev = lamp();
    backend.add_device(dev);
    let cmd = json!({"capability": "power", "value": true}).to_string();

    // 默认只读：可读快照，不可控制、不可读账号/摄像头、不可改策略。
    let (status, _, _) = unix_http(&socket, "GET", "/app/dwellhub/api/v1/snapshot", MEMBER, None).await;
    assert_eq!(status, 200);
    let (status, _, _) = unix_http(&socket, "POST", "/app/dwellhub/api/v1/devices/mijia:lamp/commands", MEMBER, Some(&cmd)).await;
    assert_eq!(status, 403);
    let (status, _, _) = unix_http(&socket, "GET", "/app/dwellhub/api/v1/accounts", MEMBER, None).await;
    assert_eq!(status, 403);
    let (status, _, _) = unix_http(&socket, "GET", "/app/dwellhub/api/v1/cameras", MEMBER, None).await;
    assert_eq!(status, 403);
    let (status, _, _) = unix_http(&socket, "PUT", "/app/dwellhub/api/v1/access", MEMBER, Some(r#"{"member_policy":"control"}"#)).await;
    assert_eq!(status, 403);
    assert!(backend.commands().is_empty());

    // 管理员改为「可控制」：成员可以下发指令与执行场景，但仍不能改策略/自动化。
    let (status, _, body) = unix_http(&socket, "PUT", "/app/dwellhub/api/v1/access", ADMIN, Some(r#"{"member_policy":"control"}"#)).await;
    assert_eq!(status, 200);
    assert_eq!(json_body(&body)["member_policy"], "control");
    let (status, _, body) = unix_http(&socket, "POST", "/app/dwellhub/api/v1/devices/mijia:lamp/commands", MEMBER, Some(&cmd)).await;
    assert_eq!(status, 200);
    assert_eq!(json_body(&body)["ok"], true);
    assert_eq!(backend.commands().len(), 1);
    let (status, _, _) = unix_http(&socket, "GET", "/app/dwellhub/api/v1/accounts", MEMBER, None).await;
    assert_eq!(status, 403);
    let (status, _, _) = unix_http(&socket, "PUT", "/app/dwellhub/api/v1/app/automations/a1/enabled", MEMBER, Some(r#"{"enabled":false}"#)).await;
    assert_eq!(status, 403);
    let (status, _, _) = unix_http(&socket, "PUT", "/app/dwellhub/api/v1/access", MEMBER, Some(r#"{"member_policy":"control"}"#)).await;
    assert_eq!(status, 403);

    // 管理员改为「禁止访问」：成员除身份自述外全部 403，且前端可见 can_view=false。
    let (status, _, _) = unix_http(&socket, "PUT", "/app/dwellhub/api/v1/access", ADMIN, Some(r#"{"member_policy":"denied"}"#)).await;
    assert_eq!(status, 200);
    let (status, _, _) = unix_http(&socket, "GET", "/app/dwellhub/api/v1/snapshot", MEMBER, None).await;
    assert_eq!(status, 403);
    let (status, _, body) = unix_http(&socket, "GET", "/app/dwellhub/api/v1/auth/me", MEMBER, None).await;
    assert_eq!(status, 200);
    assert_eq!(json_body(&body)["can_view"], false);
    // 管理员始终拥有全部权限。
    let (status, _, _) = unix_http(&socket, "GET", "/app/dwellhub/api/v1/accounts", ADMIN, None).await;
    assert_eq!(status, 200);
    let (status, _, body) = unix_http(&socket, "GET", "/app/dwellhub/api/v1/access", ADMIN, None).await;
    assert_eq!(status, 200);
    assert_eq!(json_body(&body)["member_policy"], "denied");

    shutdown.cancel();
}

#[tokio::test]
async fn local_tcp_mode_ignores_forwarded_identity_headers() {
    // 独立 TCP 模式没有网关身份，本机直连视为管理员；伪造 X-Trim-* 头不会降权或提权。
    let backend = FakeBackend::new();
    let cfg = ApiConfig {
        bind: "127.0.0.1:0".parse().unwrap(),
        ..test_cfg()
    };
    let app = app_with(backend, cfg);
    let req = axum::http::Request::builder()
        .uri("/api/v1/auth/me")
        .header("X-Trim-Userid", "1001")
        .header("X-Trim-Isadmin", "false")
        .body(axum::body::Body::empty())
        .unwrap();
    let resp = tower::ServiceExt::oneshot(app, req).await.unwrap();
    assert_eq!(resp.status(), 200);
    let bytes = http_body_util::BodyExt::collect(resp.into_body()).await.unwrap().to_bytes();
    let me: Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(me["source"], "local");
    assert_eq!(me["is_admin"], true);
    assert_eq!(me["can_admin"], true);
}
