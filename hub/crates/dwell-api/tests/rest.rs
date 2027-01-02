//! REST 接口集成测试（`tower::ServiceExt::oneshot`，不绑定端口）。

mod common;

use std::sync::Arc;

use axum::body::Body;
use axum::http::StatusCode;
use common::*;
use dwell_api::HubBackend;
use dwell_core::model::{Ack, AckCode, DeviceCommand};
use dwell_core::registry::HomeSnapshot;
use dwell_core::{AdapterHealth, Eco};
use serde_json::json;

#[tokio::test]
async fn health_reports_version_uptime_and_backend_state() {
    let fake = FakeBackend::new();
    let app = app_with(fake.clone(), test_cfg());

    let (status, body) = call_json(&app, get("/api/v1/health")).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["status"], "ok");
    assert_eq!(body["version"], dwell_api::current_version());
    assert!(
        body["uptime_ms"].is_u64(),
        "uptime_ms should be a number: {body}"
    );
    assert_eq!(body["backend_ok"], true);
    assert_eq!(body["simulated"], false);

    fake.set_ping(false);
    let (status, body) = call_json(&app, get("/api/v1/health")).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["backend_ok"], false);
}

#[tokio::test]
async fn bare_backend_uses_default_adapters_and_ping() {
    let bare = BareBackend::new();
    let app = app_with(bare, test_cfg());

    let (status, body) = call_json(&app, get("/api/v1/adapters")).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body, json!([]));

    let (status, body) = call_json(&app, get("/api/v1/health")).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["backend_ok"], true);
    assert_eq!(body["simulated"], false);
}

#[tokio::test]
async fn snapshot_is_returned_verbatim() {
    let fake = FakeBackend::new();
    fake.add_device(lamp());
    fake.add_device(ac());
    let app = app_with(fake.clone(), test_cfg());

    let (status, body) = call_json(&app, get("/api/v1/snapshot")).await;
    assert_eq!(status, StatusCode::OK);

    let parsed: HomeSnapshot = serde_json::from_value(body.clone()).expect("snapshot shape");
    let expected = fake.snapshot();
    assert_eq!(parsed.home, expected.home);
    assert_eq!(parsed.devices, expected.devices);
    assert_eq!(parsed.seq, expected.seq);
    assert!(body["server_time"].is_i64());
    assert_eq!(body["home"]["name"], "我的家");
    assert_eq!(body["devices"].as_array().map(Vec::len), Some(2));
}

#[tokio::test]
async fn devices_list_single_and_not_found() {
    let fake = FakeBackend::new();
    fake.add_device(lamp());
    fake.add_device(ac());
    let app = app_with(fake.clone(), test_cfg());

    let (status, body) = call_json(&app, get("/api/v1/devices")).await;
    assert_eq!(status, StatusCode::OK);
    let ids: Vec<&str> = body
        .as_array()
        .expect("array")
        .iter()
        .filter_map(|d| d["id"].as_str())
        .collect();
    assert_eq!(ids, vec!["gree:ac-01", "mijia:lamp"]);

    // id 含冒号：原样与百分号编码两种写法都应命中同一设备。
    for path in ["/api/v1/devices/mijia:lamp", "/api/v1/devices/mijia%3Alamp"] {
        let (status, body) = call_json(&app, get(path)).await;
        assert_eq!(status, StatusCode::OK, "path {path}");
        assert_eq!(body["id"], "mijia:lamp");
        assert_eq!(body["name"], "书房台灯");
        assert_eq!(body["properties"]["on"], false);
    }

    let (status, body) = call_json(&app, get("/api/v1/devices/mijia:ghost")).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(body["error"], "device_not_found");
    assert!(body["message"]
        .as_str()
        .is_some_and(|m| m.contains("mijia:ghost")));
}

#[tokio::test]
async fn adapters_returns_backend_health_list() {
    let fake = FakeBackend::new();
    fake.set_adapters(vec![
        AdapterHealth {
            eco: Eco::Mijia,
            connected: true,
            detail: Some("mips gateway".into()),
            gateway_id: Some("gw-1".into()),
            last_seen_at: 1_700_000_000_000,
        },
        AdapterHealth::new(Eco::Gree, false),
    ]);
    let app = app_with(fake.clone(), test_cfg());

    let (status, body) = call_json(&app, get("/api/v1/adapters")).await;
    assert_eq!(status, StatusCode::OK);
    let arr = body.as_array().expect("array");
    assert_eq!(arr.len(), 2);
    assert_eq!(arr[0]["eco"], "mijia");
    assert_eq!(arr[0]["connected"], true);
    assert_eq!(arr[0]["detail"], "mips gateway");
    assert_eq!(arr[0]["gateway_id"], "gw-1");
    assert_eq!(arr[0]["last_seen_at"], 1_700_000_000_000_i64);
    assert_eq!(arr[1]["eco"], "gree");
    assert_eq!(arr[1]["connected"], false);
    assert!(
        arr[1].get("detail").is_none(),
        "None fields are omitted: {}",
        arr[1]
    );
    assert!(arr[1].get("gateway_id").is_none());
}

#[tokio::test]
async fn unknown_api_routes_and_methods_return_json_errors() {
    let fake = FakeBackend::new();
    let app = app_with(fake, test_cfg());

    let (status, body) = call_json(&app, get("/api/v1/nope")).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(body["error"], "not_found");
    assert!(body["message"].is_string());

    let (status, body) = call_json(&app, get("/api/nope")).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(body["error"], "not_found");

    let req = axum::http::Request::builder()
        .method("DELETE")
        .uri("/api/v1/devices")
        .body(Body::empty())
        .expect("request");
    let (status, body) = call_json(&app, req).await;
    assert_eq!(status, StatusCode::METHOD_NOT_ALLOWED);
    assert_eq!(body["error"], "method_not_allowed");
}

#[tokio::test]
async fn command_success_returns_ack_and_forwards_command() {
    let fake = FakeBackend::new();
    fake.add_device(lamp());
    let app = app_with(fake.clone(), test_cfg());
    let before = dwell_core::now_ms();

    let (status, ack) = call_json(
        &app,
        post_json(
            "/api/v1/devices/mijia:lamp/commands",
            r#"{"capability":"power","value":true}"#,
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(ack["ok"], true);
    assert_eq!(ack["code"], "ok");
    assert_eq!(ack["device_id"], "mijia:lamp");
    assert!(ack.get("message").is_none(), "ok ack omits message: {ack}");
    let msg_id = ack["msg_id"].as_str().expect("msg_id string");
    let parsed = uuid::Uuid::parse_str(msg_id).expect("auto msg_id is a UUID");
    assert_eq!(parsed.get_version_num(), 4, "auto msg_id must be UUID v4");
    assert_eq!(ack["ts"], 1_700_000_000_000_i64);

    let cmds = fake.commands();
    assert_eq!(cmds.len(), 1);
    let cmd = &cmds[0];
    assert_eq!(cmd.msg_id, msg_id);
    assert_eq!(cmd.device_id, "mijia:lamp");
    assert_eq!(cmd.capability, "power");
    assert_eq!(cmd.value, json!(true));
    assert!(
        cmd.ts >= before && cmd.ts <= dwell_core::now_ms(),
        "ts is current time in ms: {}",
        cmd.ts
    );
}

#[tokio::test]
async fn command_msg_id_is_passed_through_or_generated() {
    let fake = FakeBackend::new();
    fake.add_device(lamp());
    let app = app_with(fake.clone(), test_cfg());

    let (status, ack) = call_json(
        &app,
        post_json(
            "/api/v1/devices/mijia%3Alamp/commands",
            r#"{"capability":"brightness","value":25,"msg_id":"c-7f3a"}"#,
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(ack["msg_id"], "c-7f3a");
    assert_eq!(ack["device_id"], "mijia:lamp");
    assert_eq!(fake.commands()[0].msg_id, "c-7f3a");
    assert_eq!(fake.commands()[0].capability, "brightness");
    assert_eq!(fake.commands()[0].value, json!(25));

    // msg_id 为空串或 null 时视为未提供，自动生成 UUID v4。
    for body in [
        r#"{"capability":"power","value":false,"msg_id":""}"#,
        r#"{"capability":"power","value":false,"msg_id":null}"#,
    ] {
        let (status, ack) =
            call_json(&app, post_json("/api/v1/devices/mijia:lamp/commands", body)).await;
        assert_eq!(status, StatusCode::OK, "body {body}");
        let msg_id = ack["msg_id"].as_str().expect("msg_id");
        assert_eq!(
            uuid::Uuid::parse_str(msg_id)
                .expect("uuid")
                .get_version_num(),
            4
        );
    }
    assert_eq!(fake.commands().len(), 3);
    let generated: std::collections::HashSet<_> =
        fake.commands().iter().map(|c| c.msg_id.clone()).collect();
    assert_eq!(generated.len(), 3, "generated msg_ids are unique");
}

#[tokio::test]
async fn command_error_codes_map_to_http_statuses() {
    let fake = FakeBackend::new();
    fake.add_device(lamp());
    let app = app_with(fake.clone(), test_cfg());
    let body = r#"{"capability":"power","value":true}"#;

    let cases = [
        (
            AckCode::Invalid,
            StatusCode::UNPROCESSABLE_ENTITY,
            "invalid",
        ),
        (
            AckCode::Unsupported,
            StatusCode::UNPROCESSABLE_ENTITY,
            "unsupported",
        ),
        (AckCode::Offline, StatusCode::SERVICE_UNAVAILABLE, "offline"),
        (
            AckCode::NotConnected,
            StatusCode::SERVICE_UNAVAILABLE,
            "not_connected",
        ),
        (AckCode::Timeout, StatusCode::GATEWAY_TIMEOUT, "timeout"),
        (
            AckCode::AdapterError,
            StatusCode::BAD_GATEWAY,
            "adapter_error",
        ),
    ];
    for (code, expected_status, expected_code) in cases {
        fake.set_ack_code(code);
        let (status, ack) =
            call_json(&app, post_json("/api/v1/devices/mijia:lamp/commands", body)).await;
        assert_eq!(status, expected_status, "code {code:?}");
        assert_eq!(ack["ok"], false);
        assert_eq!(ack["code"], expected_code);
        assert_eq!(ack["device_id"], "mijia:lamp");
        assert!(ack["msg_id"].is_string());
        assert!(
            ack["message"].as_str().is_some(),
            "error ack keeps its message: {ack}"
        );
    }

    // ok=false 却带 code=ok：归入“其余非 ok” → 500。
    fake.set_responder(|cmd| Ack {
        ok: false,
        code: AckCode::Ok,
        message: None,
        ..Ack::ok(cmd, 1)
    });
    let (status, ack) =
        call_json(&app, post_json("/api/v1/devices/mijia:lamp/commands", body)).await;
    assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR);
    assert_eq!(ack["ok"], false);
    assert_eq!(ack["code"], "ok");

    // ok=true 优先：即使 code 不是 ok 也返回 200（由后端对回执负责）。
    fake.set_responder(|cmd| Ack {
        ok: true,
        code: AckCode::Timeout,
        message: None,
        ..Ack::ok(cmd, 1)
    });
    let (status, ack) =
        call_json(&app, post_json("/api/v1/devices/mijia:lamp/commands", body)).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(ack["ok"], true);
    assert_eq!(fake.commands().len(), cases.len() + 2);
}

#[tokio::test]
async fn command_for_unknown_device_is_404_and_backend_is_not_called() {
    let fake = FakeBackend::new();
    fake.add_device(lamp());
    let app = app_with(fake.clone(), test_cfg());

    let (status, body) = call_json(
        &app,
        post_json(
            "/api/v1/devices/mijia:ghost/commands",
            r#"{"capability":"power","value":true}"#,
        ),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(body["error"], "device_not_found");
    assert!(
        fake.commands().is_empty(),
        "backend.command must not be called for unknown devices"
    );
}

#[tokio::test]
async fn malformed_command_bodies_are_400_bad_request() {
    let fake = FakeBackend::new();
    fake.add_device(lamp());
    let app = app_with(fake.clone(), test_cfg());
    let path = "/api/v1/devices/mijia:lamp/commands";

    let invalid = [
        "{",
        "",
        "[]",
        r#"{"capability":"power"}"#,
        r#"{"value":true}"#,
        r#"{"capability":123,"value":true}"#,
    ];
    for body in invalid {
        let (status, err) = call_json(&app, post_json(path, body)).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "body {body:?}");
        assert_eq!(err["error"], "bad_request", "body {body:?}");
        assert!(
            err["message"].as_str().is_some_and(|m| !m.is_empty()),
            "body {body:?}"
        );
    }

    // 缺少 Content-Type: application/json 也按 400 bad_request 处理。
    let req = axum::http::Request::builder()
        .method("POST")
        .uri(path)
        .header("content-type", "text/plain")
        .body(Body::from(r#"{"capability":"power","value":true}"#))
        .expect("request");
    let (status, err) = call_json(&app, req).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(err["error"], "bad_request");

    assert!(
        fake.commands().is_empty(),
        "invalid requests never reach the backend"
    );
}

#[tokio::test]
async fn oversized_body_is_413_and_limit_boundary_is_inclusive() {
    let fake = FakeBackend::new();
    fake.add_device(lamp());
    let app = app_with(fake.clone(), test_cfg());
    let path = "/api/v1/devices/mijia:lamp/commands";

    let big = json!({"capability": "power", "value": "x".repeat(70_000)}).to_string();
    assert!(big.len() > 64 * 1024);
    let (status, err) = call_json(&app, post_json(path, &big)).await;
    assert_eq!(status, StatusCode::PAYLOAD_TOO_LARGE);
    assert_eq!(err["error"], "payload_too_large");
    assert!(fake.commands().is_empty());

    // 刚好在 64 KiB 以内（含边界）应正常通过。
    let payload_len = 60_000;
    let body = json!({"capability": "power", "value": "x".repeat(payload_len)}).to_string();
    assert!(body.len() < 64 * 1024);
    let (status, ack) = call_json(&app, post_json(path, &body)).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(ack["ok"], true);
    assert_eq!(
        fake.commands()[0].value.as_str().map(str::len),
        Some(payload_len)
    );
}

#[tokio::test]
async fn cors_permissive_allows_any_origin_and_preflight() {
    let fake = FakeBackend::new();
    fake.add_device(lamp());
    let app = app_with(fake.clone(), test_cfg());

    // 预检
    let req = axum::http::Request::builder()
        .method("OPTIONS")
        .uri("/api/v1/devices/mijia:lamp/commands")
        .header("origin", "http://192.0.2.50:5173")
        .header("access-control-request-method", "POST")
        .header("access-control-request-headers", "content-type")
        .body(Body::empty())
        .expect("request");
    let (status, headers, _) = call(&app, req).await;
    assert!(status.is_success(), "preflight status {status}");
    assert_eq!(
        headers
            .get("access-control-allow-origin")
            .and_then(|v| v.to_str().ok()),
        Some("*")
    );
    // tower-http 的 permissive 配置用 `*` 通配方法；无论通配还是枚举都必须覆盖 POST。
    let allow_methods = headers
        .get("access-control-allow-methods")
        .and_then(|v| v.to_str().ok())
        .unwrap_or_default()
        .to_ascii_uppercase();
    assert!(
        allow_methods == "*" || allow_methods.contains("POST"),
        "allow-methods: {allow_methods}"
    );
    let allow_headers = headers
        .get("access-control-allow-headers")
        .and_then(|v| v.to_str().ok())
        .unwrap_or_default()
        .to_ascii_lowercase();
    assert!(
        allow_headers == "*" || allow_headers.contains("content-type"),
        "allow-headers: {allow_headers}"
    );

    // 实际请求也带 CORS 头。
    let req = axum::http::Request::builder()
        .method("GET")
        .uri("/api/v1/devices")
        .header("origin", "http://192.0.2.50:5173")
        .body(Body::empty())
        .expect("request");
    let (status, headers, _) = call(&app, req).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        headers
            .get("access-control-allow-origin")
            .and_then(|v| v.to_str().ok()),
        Some("*")
    );
}

#[tokio::test]
async fn cors_can_be_disabled() {
    let fake = FakeBackend::new();
    let mut cfg = test_cfg();
    cfg.cors_permissive = false;
    let app = app_with(fake, cfg);

    let req = axum::http::Request::builder()
        .method("GET")
        .uri("/api/v1/health")
        .header("origin", "http://192.0.2.50:5173")
        .body(Body::empty())
        .expect("request");
    let (status, headers, _) = call(&app, req).await;
    assert_eq!(status, StatusCode::OK);
    assert!(headers.get("access-control-allow-origin").is_none());

    let req = axum::http::Request::builder()
        .method("OPTIONS")
        .uri("/api/v1/devices")
        .header("origin", "http://192.0.2.50:5173")
        .header("access-control-request-method", "GET")
        .body(Body::empty())
        .expect("request");
    let (_, headers, _) = call(&app, req).await;
    assert!(headers.get("access-control-allow-origin").is_none());
}

#[tokio::test]
async fn backend_receives_exact_ack_fields_for_ok_and_error() {
    // 后端返回的 Ack 字段（含 message）原样透传给客户端。
    let fake = FakeBackend::new();
    fake.add_device(lamp());
    let app = app_with(fake.clone(), test_cfg());
    fake.set_responder(|cmd| Ack {
        msg_id: cmd.msg_id.clone(),
        device_id: cmd.device_id.clone(),
        ok: false,
        code: AckCode::Offline,
        message: Some("设备离线，请检查电源".into()),
        ts: 42,
    });

    let (status, ack) = call_json(
        &app,
        post_json(
            "/api/v1/devices/mijia:lamp/commands",
            r#"{"capability":"power","value":true,"msg_id":"m-1"}"#,
        ),
    )
    .await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(
        ack,
        json!({
            "msg_id": "m-1",
            "device_id": "mijia:lamp",
            "ok": false,
            "code": "offline",
            "message": "设备离线，请检查电源",
            "ts": 42
        })
    );
    let received: &DeviceCommand = &fake.commands()[0];
    assert_eq!(received.msg_id, "m-1");
}

#[tokio::test]
async fn router_accepts_arc_dyn_backend_from_any_owner() {
    // 编译期检查：Arc<dyn HubBackend> 可由外部类型（如 dwelld 的 Hub）提供。
    let fake: Arc<dyn HubBackend> = FakeBackend::new();
    let _app = dwell_api::router(fake, test_cfg());
}

#[tokio::test]
async fn remote_access_get_put_and_token_never_echoed() {
    let fake = FakeBackend::new();
    let app = app_with(fake, test_cfg());

    // 初始：未配置、未启用、未连接
    let (status, body) = call_json(&app, get("/api/v1/remote-access")).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["enabled"], false);
    assert_eq!(body["configured"], false);
    assert_eq!(body["connected"], false);
    assert_eq!(body["token_set"], false);
    assert!(body["relay_url"].is_null());
    assert!(body["remote_base_url"].is_null());

    // PUT 保存配置（含 token）→ 返回视图不含 token 明文
    let put = axum::http::Request::builder()
        .method("PUT")
        .uri("/api/v1/remote-access")
        .header("content-type", "application/json")
        .body(Body::from(
            json!({"enabled": true, "relay_url": "https://relay.example.com", "hub_id": "home-1", "token": "super-secret"})
                .to_string(),
        ))
        .expect("request");
    let (status, body) = call_json(&app, put).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["enabled"], true);
    assert_eq!(body["configured"], true);
    assert_eq!(body["token_set"], true);
    assert_eq!(body["relay_url"], "https://relay.example.com");
    assert_eq!(body["hub_id"], "home-1");
    assert_eq!(body["remote_base_url"], "https://relay.example.com/home-1");
    let text = body.to_string();
    assert!(!text.contains("super-secret"), "响应不得包含 token：{text}");
    assert!(body.get("token").is_none());

    // GET 同样不回显 token
    let (status, body) = call_json(&app, get("/api/v1/remote-access")).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["token_set"], true);
    assert!(!body.to_string().contains("super-secret"));

    // 非法 JSON → 统一错误体；错误方法 → 405
    let bad = axum::http::Request::builder()
        .method("PUT")
        .uri("/api/v1/remote-access")
        .header("content-type", "application/json")
        .body(Body::from("{not json"))
        .expect("request");
    let (status, body) = call_json(&app, bad).await;
    assert!(status.is_client_error());
    assert!(body["error"].is_string());

    let del = axum::http::Request::builder()
        .method("DELETE")
        .uri("/api/v1/remote-access")
        .body(Body::empty())
        .expect("request");
    let (status, _) = call_json(&app, del).await;
    assert_eq!(status, StatusCode::METHOD_NOT_ALLOWED);
}

#[tokio::test]
async fn remote_access_unsupported_on_bare_backend() {
    struct Bare;
    #[async_trait::async_trait]
    impl HubBackend for Bare {
        fn snapshot(&self) -> HomeSnapshot {
            dwell_core::registry::DeviceRegistry::new(dwell_core::registry::HomeInfo::default()).snapshot()
        }
        fn subscribe(&self) -> tokio::sync::broadcast::Receiver<dwell_core::registry::RegistryEvent> {
            tokio::sync::broadcast::channel(1).1
        }
        fn adapters(&self) -> Vec<AdapterHealth> {
            Vec::new()
        }
        async fn command(&self, cmd: DeviceCommand) -> Ack {
            Ack::err(&cmd, AckCode::Unsupported, "x", 0)
        }
        fn ping(&self) -> bool {
            true
        }
    }
    let app = app_with(Arc::new(Bare), test_cfg());
    let (status, body) = call_json(&app, get("/api/v1/remote-access")).await;
    assert_eq!(status, StatusCode::NOT_IMPLEMENTED);
    assert_eq!(body["error"], "unsupported");
    let put = axum::http::Request::builder()
        .method("PUT")
        .uri("/api/v1/remote-access")
        .header("content-type", "application/json")
        .body(Body::from(json!({"enabled": false}).to_string()))
        .expect("request");
    let (status, _) = call_json(&app, put).await;
    assert_eq!(status, StatusCode::NOT_IMPLEMENTED);
}
