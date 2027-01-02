//! # dwell-diy — 栖居自研设备接入（ESP32 / ESP8266）
//!
//! 按 `docs/接入扩展方案.md` 的统一 JSON 协议（v1）实现一个 [`Adapter`]：
//!
//! - 设备通过 HTTP 暴露 `GET /api/v1/info`、`GET /api/v1/state`、`POST /api/v1/cmd`，
//!   全部要求 `Authorization: Bearer <配对 token>`；
//! - 中枢侧 [`DiyAdapter`] 周期性轮询状态，把元数据/属性变化以 `AdapterEvent` 推给 Hub，
//!   设备以 `esp32:<device_id>` 出现在 `/devices`（`eco = esp32`，`proto = diy-http`）；
//! - 命令按中枢能力键（`power` / `brightness` / `color_temp` / `target_temp` / `mode` /
//!   `fan_speed` / `swing` / `position`）下发到 `/api/v1/cmd`，解析 ack 的 `ok/code/message`；
//! - 配对前先 [`DiyAdapter::probe`] 探测 `/api/v1/info`，校验协议版本、`device_id` 与 token；
//! - 固件侧可声明 `capabilities` / `props`（如 `switch` → `power`、`sensor` → `temp`/`hum`、
//!   计量 → `power_w`/`energy_total_kwh`）；未声明时按品类给默认能力；未知属性被忽略；
//! - 配置里的 `proto = diy-mqtt` 与 `mqtt_topic` 仅作为字段保留，当前通信一律走 HTTP 轮询
//!   （局域网内无 broker 也可用）。

pub mod adapter;
pub mod config;
pub mod error;
pub mod protocol;

pub use adapter::{base_url, build_device, now_ms, DiyAdapter, DiyEntry, DiyRuntime, SharedDiy};
pub use config::{
    normalize_host, normalize_token, token_secret_name, validate_port, DiyDeviceConfig,
    DiyDeviceView, DiyPairRequest,
};
pub use error::DiyError;
pub use protocol::{
    ack_error, derive_capabilities, device_type_str, model_id, native_id, normalize_device_id,
    parse_ack, parse_device_type, parse_meta, parse_state, validate_meta, AckCode, AckMsg, CmdMsg,
    DeviceMeta, StateMsg, CAP_FLOW_METERING, CAP_METERING, KNOWN_CAPABILITIES, PATH_CMD,
    PATH_INFO, PATH_STATE, PROTO_HTTP, PROTO_MQTT, SCHEMA_VERSION, TELEMETRY_PROPERTIES,
    WRITABLE_PROPERTIES,
};

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicBool, AtomicU16, Ordering};
    use std::sync::Arc;
    use std::time::Duration;

    use axum::extract::State;
    use axum::http::{HeaderMap, StatusCode};
    use axum::routing::{get, post};
    use axum::{Json, Router};
    use dwell_core::adapter::{Adapter, AdapterError};
    use dwell_core::model::{AdapterEvent, DeviceCommand, DeviceType, Eco};
    use serde_json::{json, Map, Value};
    use tokio::sync::mpsc;
    use tokio_util::sync::CancellationToken;

    use super::*;

    struct MockDevice {
        token: String,
        meta: Value,
        state: std::sync::Mutex<Value>,
        commands: std::sync::Mutex<Vec<Value>>,
        fail_state: AtomicBool,
        cmd_http_status: AtomicU16,
    }

    impl MockDevice {
        fn new(token: &str, meta: Value, state: Value) -> Arc<Self> {
            Arc::new(Self {
                token: token.to_string(),
                meta,
                state: std::sync::Mutex::new(state),
                commands: std::sync::Mutex::new(Vec::new()),
                fail_state: AtomicBool::new(false),
                cmd_http_status: AtomicU16::new(200),
            })
        }

        fn set_state(&self, props: Value) {
            let mut st = self.state.lock().unwrap();
            st["props"] = props;
            st["ts"] = json!(now_ms());
        }

        fn props(&self) -> Value {
            self.state.lock().unwrap()["props"].clone()
        }

        fn commands(&self) -> Vec<Value> {
            self.commands.lock().unwrap().clone()
        }
    }

    fn authorized(headers: &HeaderMap, token: &str) -> bool {
        headers
            .get("authorization")
            .and_then(|v| v.to_str().ok())
            .map(|v| v == format!("Bearer {token}"))
            .unwrap_or(false)
    }

    async fn mock_info(State(dev): State<Arc<MockDevice>>, headers: HeaderMap) -> (StatusCode, Json<Value>) {
        if !authorized(&headers, &dev.token) {
            return (StatusCode::UNAUTHORIZED, Json(json!({"error": "unauthorized"})));
        }
        (StatusCode::OK, Json(dev.meta.clone()))
    }

    async fn mock_state(State(dev): State<Arc<MockDevice>>, headers: HeaderMap) -> (StatusCode, Json<Value>) {
        if !authorized(&headers, &dev.token) {
            return (StatusCode::UNAUTHORIZED, Json(json!({"error": "unauthorized"})));
        }
        if dev.fail_state.load(Ordering::SeqCst) {
            return (StatusCode::SERVICE_UNAVAILABLE, Json(json!({"error": "busy"})));
        }
        let st = dev.state.lock().unwrap().clone();
        (StatusCode::OK, Json(st))
    }

    async fn mock_cmd(
        State(dev): State<Arc<MockDevice>>,
        headers: HeaderMap,
        Json(body): Json<Value>,
    ) -> (StatusCode, Json<Value>) {
        if !authorized(&headers, &dev.token) {
            return (StatusCode::UNAUTHORIZED, Json(json!({"ok": false, "code": "unknown", "message": "unauthorized"})));
        }
        let status = dev.cmd_http_status.load(Ordering::SeqCst);
        if status != 200 {
            return (
                StatusCode::from_u16(status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR),
                Json(json!({"error": "forced"})),
            );
        }
        dev.commands.lock().unwrap().push(body.clone());
        let msg_id = body["msg_id"].as_str().unwrap_or("").to_string();
        let capability = body["capability"].as_str().unwrap_or("");
        let value = body["value"].clone();
        match capability {
            "power" => {
                let mut st = dev.state.lock().unwrap();
                st["props"]["on"] = value;
                let ts = now_ms();
                st["ts"] = json!(ts);
                drop(st);
                (
                    StatusCode::OK,
                    Json(json!({"schema": 1, "msg_id": msg_id, "ok": true, "code": "ok", "ts": ts})),
                )
            }
            "target_temp" if !value.is_number() => (
                StatusCode::OK,
                Json(json!({"schema": 1, "msg_id": msg_id, "ok": false, "code": "invalid", "message": "目标温度必须是数字"})),
            ),
            _ => (
                StatusCode::OK,
                Json(json!({"schema": 1, "msg_id": msg_id, "ok": false, "code": "unsupported", "message": "固件不支持该能力"})),
            ),
        }
    }

    async fn spawn_mock(dev: Arc<MockDevice>) -> (String, u16) {
        let app = Router::new()
            .route(PATH_INFO, get(mock_info))
            .route(PATH_STATE, get(mock_state))
            .route(PATH_CMD, post(mock_cmd))
            .with_state(dev);
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        (addr.ip().to_string(), addr.port())
    }

    fn relay_meta() -> Value {
        json!({
            "schema": 1,
            "device_id": "Relay-01",
            "name": "书房插座",
            "model": "esp32-c3-relay-1",
            "firmware": "1.0.0",
            "type": "switch",
            "capabilities": ["power", "unknown_cap"],
            "props": ["on", "power_w", "energy_total_kwh", "bogus_prop"]
        })
    }

    fn relay_state(on: bool) -> Value {
        json!({
            "schema": 1,
            "ts": 0,
            "online": true,
            "props": {"on": on, "power_w": 42.5, "energy_total_kwh": 12.25, "bogus_prop": 1}
        })
    }

    fn cfg_for(device_id: &str, host: &str, port: u16) -> DiyDeviceConfig {
        let mut cfg = DiyDeviceConfig {
            device_id: device_id.to_string(),
            host: host.to_string(),
            port,
            name: "书房插座".to_string(),
            kind: Some("plug".to_string()),
            room_name: Some("书房".to_string()),
            room_id: Some("room-study".to_string()),
            chip: Some("esp32-c3".to_string()),
            proto: PROTO_HTTP.to_string(),
            mqtt_topic: None,
            added_at: 1_798_761_600_000,
        };
        cfg.normalize().unwrap();
        cfg
    }

    async fn recv_until<F: Fn(&AdapterEvent) -> bool>(
        rx: &mut mpsc::Receiver<AdapterEvent>,
        pred: F,
        dur: Duration,
    ) -> Vec<AdapterEvent> {
        let deadline = tokio::time::Instant::now() + dur;
        let mut seen = Vec::new();
        loop {
            let left = deadline.saturating_duration_since(tokio::time::Instant::now());
            if left.is_zero() {
                panic!("等待事件超时，已收到：{seen:?}");
            }
            match tokio::time::timeout(left, rx.recv()).await {
                Ok(Some(ev)) => {
                    let done = pred(&ev);
                    seen.push(ev);
                    if done {
                        return seen;
                    }
                }
                Ok(None) => panic!("事件通道已关闭，已收到：{seen:?}"),
                Err(_) => panic!("等待事件超时，已收到：{seen:?}"),
            }
        }
    }

    #[tokio::test]
    async fn probe_accepts_valid_device_and_reports_auth_and_protocol_errors() {
        let dev = MockDevice::new("s3cr3t-token", relay_meta(), relay_state(true));
        let (host, port) = spawn_mock(dev).await;

        let meta = DiyAdapter::probe(&host, port, "s3cr3t-token").await.unwrap();
        assert_eq!(meta.device_id, "relay-01", "device_id 规范化为小写");
        assert_eq!(meta.device_type, DeviceType::Switch);
        assert_eq!(meta.capabilities, vec!["power"]);
        assert_eq!(meta.props, vec!["on", "power_w", "energy_total_kwh"]);

        // 错误 token → Auth
        let err = DiyAdapter::probe(&host, port, "wrong-token").await.unwrap_err();
        assert!(matches!(err, DiyError::Auth(_)), "{err:?}");
        assert_eq!(err.http_status(), 502);

        // 参数校验在发请求前就失败
        assert!(matches!(
            DiyAdapter::probe("192.168.1.5:8080", port, "t").await.unwrap_err(),
            DiyError::Invalid(_)
        ));
        assert!(matches!(
            DiyAdapter::probe(&host, 0, "t").await.unwrap_err(),
            DiyError::Invalid(_)
        ));
        assert!(matches!(
            DiyAdapter::probe(&host, port, "has space").await.unwrap_err(),
            DiyError::Invalid(_)
        ));

        // 非统一协议设备（任意 HTTP 服务返回非 JSON）→ Protocol
        let junk = Router::new().route(PATH_INFO, get(|| async { "hello" }));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let _ = axum::serve(listener, junk).await;
        });
        let err = DiyAdapter::probe(&addr.ip().to_string(), addr.port(), "t").await.unwrap_err();
        assert!(matches!(err, DiyError::Protocol(_)), "{err:?}");

        // 无监听端口 → Unreachable
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let dead_port = listener.local_addr().unwrap().port();
        drop(listener);
        let err = DiyAdapter::probe("127.0.0.1", dead_port, "t").await.unwrap_err();
        assert!(matches!(err, DiyError::Unreachable(_)), "{err:?}");
    }

    #[tokio::test]
    async fn run_polls_upserts_device_and_tracks_online_and_state_changes() {
        let dev = MockDevice::new("tok", relay_meta(), relay_state(true));
        let (host, port) = spawn_mock(dev.clone()).await;
        let adapter = Arc::new(DiyAdapter::with_timings(Duration::from_millis(40), Duration::from_millis(500)));
        adapter.set_device(cfg_for("relay-01", &host, port), "tok".to_string());
        assert_eq!(adapter.len(), 1);

        let (tx, mut rx) = mpsc::channel::<AdapterEvent>(64);
        let sd = CancellationToken::new();
        let a2 = adapter.clone();
        let sd2 = sd.clone();
        let handle = tokio::spawn(async move { a2.run(tx, sd2).await });

        // 首次轮询：DeviceUpsert + Online(true) + State(on=true)
        let seen = recv_until(&mut rx, |ev| matches!(ev, AdapterEvent::State(_)), Duration::from_secs(3)).await;
        let device = seen
            .iter()
            .find_map(|ev| match ev {
                AdapterEvent::DeviceUpsert { device } => Some(device.clone()),
                _ => None,
            })
            .expect("应推送 DeviceUpsert");
        assert_eq!(device.id, "esp32:relay-01");
        assert_eq!(device.eco, Eco::Esp32);
        assert_eq!(device.device_type, DeviceType::Plug, "配对时选择的 kind 覆盖设备自报 type");
        assert_eq!(device.name, "书房插座");
        assert_eq!(device.room_id.as_deref(), Some("room-study"));
        assert_eq!(device.ip.as_deref(), Some(host.as_str()));
        assert_eq!(device.proto, PROTO_HTTP);
        assert!(device.online);
        assert_eq!(device.capabilities, vec!["power", "metering"]);
        assert_eq!(device.properties["on"], json!(true));
        assert!(device.properties.get("bogus_prop").is_none(), "未知属性应被忽略");
        assert!(seen.iter().any(|ev| matches!(ev, AdapterEvent::Online { online: true, .. })));
        let state_ev = seen.iter().find_map(|ev| match ev {
            AdapterEvent::State(p) => Some(p),
            _ => None,
        }).unwrap();
        assert_eq!(state_ev.device_id, "esp32:relay-01");
        assert_eq!(state_ev.properties["power_w"], json!(42.5));
        assert_eq!(state_ev.properties["energy_total_kwh"], json!(12.25));
        assert_eq!(state_ev.source.as_deref(), Some(PROTO_HTTP));

        // 设备状态变化 → 只推送变化的键
        dev.set_state(json!({"on": false, "power_w": 0, "energy_total_kwh": 12.3}));
        let seen = recv_until(&mut rx, |ev| matches!(ev, AdapterEvent::State(_)), Duration::from_secs(3)).await;
        let patch = seen.iter().find_map(|ev| match ev {
            AdapterEvent::State(p) => Some(p),
            _ => None,
        }).unwrap();
        assert_eq!(patch.properties["on"], json!(false));
        assert_eq!(patch.properties["energy_total_kwh"], json!(12.3));
        assert!(!patch.properties.contains_key("power_w") || patch.properties["power_w"] == json!(0));

        // 设备 503 → 推送 Online(false)，视图带 last_error
        dev.fail_state.store(true, Ordering::SeqCst);
        let seen = recv_until(
            &mut rx,
            |ev| matches!(ev, AdapterEvent::Online { online: false, .. }),
            Duration::from_secs(3),
        ).await;
        assert!(seen.iter().any(|ev| matches!(ev, AdapterEvent::Online { online: false, .. })));
        let view = adapter.view("relay-01").unwrap();
        assert!(!view.online);
        assert!(view.last_error.as_deref().unwrap_or("").contains("503"), "{:?}", view.last_error);
        assert!(view.has_token);
        assert_eq!(view.capabilities, vec!["power", "metering"]);
        assert_eq!(view.kind, "plug");
        assert!(adapter.current_device("relay-01").is_some());

        // 设备恢复 → 再次 Online(true)
        dev.fail_state.store(false, Ordering::SeqCst);
        let _ = recv_until(
            &mut rx,
            |ev| matches!(ev, AdapterEvent::Online { online: true, .. }),
            Duration::from_secs(3),
        ).await;
        let view = adapter.view("relay-01").unwrap();
        assert!(view.online);
        assert!(view.last_error.is_none());
        assert!(view.last_seen_at.is_some());

        sd.cancel();
        let res = tokio::time::timeout(Duration::from_secs(2), handle).await.unwrap().unwrap();
        assert!(res.is_ok());
    }

    #[tokio::test]
    async fn command_posts_capability_and_maps_ack_errors() {
        let dev = MockDevice::new("tok", relay_meta(), relay_state(false));
        let (host, port) = spawn_mock(dev.clone()).await;
        let adapter = DiyAdapter::with_timings(Duration::from_millis(40), Duration::from_millis(500));
        adapter.set_device(cfg_for("relay-01", &host, port), "tok".to_string());

        // 成功：下发 power=true → 设备状态变更，适配器即时回读
        let cmd = DeviceCommand {
            msg_id: "msg-1".to_string(),
            device_id: "esp32:relay-01".to_string(),
            capability: "power".to_string(),
            value: json!(true),
            ts: now_ms(),
        };
        adapter.command(cmd).await.unwrap();
        let sent = dev.commands();
        assert_eq!(sent.len(), 1);
        assert_eq!(sent[0]["schema"], json!(1));
        assert_eq!(sent[0]["msg_id"], json!("msg-1"));
        assert_eq!(sent[0]["capability"], json!("power"));
        assert_eq!(sent[0]["value"], json!(true));
        assert_eq!(dev.props()["on"], json!(true));
        let view = adapter.view("relay-01").unwrap();
        assert!(view.online);
        let dev_shadow = adapter.current_device("relay-01").unwrap();
        assert_eq!(dev_shadow.properties["on"], json!(true));

        // 设备 ack ok=false code=unsupported → AdapterError::Unsupported
        let cmd = DeviceCommand {
            msg_id: "msg-2".to_string(),
            device_id: "esp32:relay-01".to_string(),
            capability: "brightness".to_string(),
            value: json!(50),
            ts: now_ms(),
        };
        let err = adapter.command(cmd).await.unwrap_err();
        assert!(matches!(err, AdapterError::Unsupported(_)), "{err:?}");
        assert!(err.to_string().contains("固件不支持该能力"), "{err}");

        // ack code=invalid → AdapterError::Invalid
        let cmd = DeviceCommand {
            msg_id: "msg-3".to_string(),
            device_id: "esp32:relay-01".to_string(),
            capability: "target_temp".to_string(),
            value: json!("abc"),
            ts: now_ms(),
        };
        let err = adapter.command(cmd).await.unwrap_err();
        assert!(matches!(err, AdapterError::Invalid(_)), "{err:?}");

        // 未配对设备 → NotConnected
        let cmd = DeviceCommand {
            msg_id: "msg-4".to_string(),
            device_id: "esp32:nope".to_string(),
            capability: "power".to_string(),
            value: json!(true),
            ts: now_ms(),
        };
        let err = adapter.command(cmd).await.unwrap_err();
        assert!(matches!(err, AdapterError::NotConnected(_)), "{err:?}");

        // 错误 token → Auth（模拟设备换 token 后中枢仍是旧 token）
        let adapter_bad = DiyAdapter::with_timings(Duration::from_millis(40), Duration::from_millis(500));
        adapter_bad.set_device(cfg_for("relay-01", &host, port), "stale-token".to_string());
        let cmd = DeviceCommand {
            msg_id: "msg-5".to_string(),
            device_id: "esp32:relay-01".to_string(),
            capability: "power".to_string(),
            value: json!(false),
            ts: now_ms(),
        };
        let err = adapter_bad.command(cmd).await.unwrap_err();
        assert!(matches!(err, AdapterError::Auth(_)), "{err:?}");

        // 设备返回 HTTP 404（未实现 cmd 接口）→ Protocol
        dev.cmd_http_status.store(404, Ordering::SeqCst);
        let cmd = DeviceCommand {
            msg_id: "msg-6".to_string(),
            device_id: "esp32:relay-01".to_string(),
            capability: "power".to_string(),
            value: json!(false),
            ts: now_ms(),
        };
        let err = adapter.command(cmd).await.unwrap_err();
        assert!(matches!(err, AdapterError::Protocol(_)), "{err:?}");
    }

    #[tokio::test]
    async fn test_device_reports_failure_and_recovers() {
        let dev = MockDevice::new("tok", relay_meta(), relay_state(true));
        let (host, port) = spawn_mock(dev.clone()).await;
        let adapter = DiyAdapter::with_timings(Duration::from_millis(40), Duration::from_millis(500));
        adapter.set_device(cfg_for("relay-01", &host, port), "tok".to_string());

        let view = adapter.test_device("relay-01").await.unwrap();
        assert!(view.online);
        assert_eq!(view.props, vec!["on", "power_w", "energy_total_kwh"]);
        assert_eq!(view.firmware.as_deref(), Some("1.0.0"));
        assert_eq!(view.model.as_deref(), Some("esp32-c3-relay-1"));

        dev.fail_state.store(true, Ordering::SeqCst);
        let err = adapter.test_device("relay-01").await.unwrap_err();
        assert!(matches!(err, DiyError::Offline(_)), "{err:?}");
        assert!(!adapter.view("relay-01").unwrap().online);

        assert!(matches!(
            adapter.test_device("missing").await.unwrap_err(),
            DiyError::NotFound(_)
        ));
    }

    #[test]
    fn capabilities_are_derived_from_declaration_or_device_type() {
        // 未声明 capabilities 的开关 → 默认 power；计量属性自动追加 metering
        let mut meta = DeviceMeta {
            schema: 1,
            device_id: "sw-1".to_string(),
            name: None,
            model: None,
            firmware: None,
            device_type: DeviceType::Switch,
            subtype: None,
            capabilities: vec![],
            props: vec!["on".to_string(), "power_w".to_string(), "energy_total_kwh".to_string()],
        };
        validate_meta(&mut meta).unwrap();
        assert_eq!(derive_capabilities(&meta, DeviceType::Switch), vec!["power", "metering"]);

        // 灯：未声明 → power/brightness/color_temp
        let mut light = meta.clone();
        light.device_type = DeviceType::Light;
        light.props = vec![];
        assert_eq!(
            derive_capabilities(&light, DeviceType::Light),
            vec!["power", "brightness", "color_temp"]
        );

        // 传感器：无指令能力；遥测属性保留
        let mut sensor = meta.clone();
        sensor.device_type = DeviceType::Sensor;
        sensor.subtype = Some("TH".to_string());
        sensor.props = vec!["temp".to_string(), "hum".to_string(), "battery".to_string(), "x".to_string()];
        validate_meta(&mut sensor).unwrap();
        assert!(derive_capabilities(&sensor, DeviceType::Sensor).is_empty());
        assert_eq!(sensor.props, vec!["temp", "hum", "battery"]);
        assert_eq!(sensor.subtype.as_deref(), Some("th"));

        // 水表：流量属性 → flow_metering
        let mut water = meta.clone();
        water.device_type = DeviceType::Sensor;
        water.capabilities = vec![];
        water.props = vec!["volume_total_m3".to_string(), "flow_m3h".to_string()];
        validate_meta(&mut water).unwrap();
        assert_eq!(derive_capabilities(&water, DeviceType::Sensor), vec!["flow_metering"]);

        // 固件显式声明优先（只保留中枢认识的键）
        let mut declared = meta.clone();
        declared.capabilities = vec!["power".into(), "brightness".into(), "bogus".into()];
        validate_meta(&mut declared).unwrap();
        assert_eq!(declared.capabilities, vec!["power", "brightness"]);
        assert_eq!(
            derive_capabilities(&declared, DeviceType::Switch),
            vec!["power", "brightness", "metering"]
        );
    }

    #[test]
    fn protocol_version_and_device_id_are_validated() {
        let mut meta: DeviceMeta = serde_json::from_value(json!({
            "schema": 2, "device_id": "a", "type": "switch"
        })).unwrap();
        assert!(matches!(validate_meta(&mut meta).unwrap_err(), DiyError::Protocol(_)));

        let mut meta: DeviceMeta = serde_json::from_value(json!({
            "schema": 1, "device_id": "bad id!", "type": "switch"
        })).unwrap();
        assert!(matches!(validate_meta(&mut meta).unwrap_err(), DiyError::Invalid(_)));

        // 缺少 type → 解析失败
        assert!(parse_meta(r#"{"schema":1,"device_id":"a"}"#).is_err());
        // state 版本过高 → 拒绝
        assert!(matches!(parse_state(r#"{"schema":9,"online":true,"props":{}}"#).unwrap_err(), DiyError::Protocol(_)));
        // state 缺省 online=true，未知属性被过滤
        let st = parse_state(r#"{"schema":1,"props":{"on":true,"secret":"x"}}"#).unwrap();
        assert!(st.online);
        assert_eq!(st.props.len(), 1);
        assert_eq!(st.props["on"], json!(true));
        // ack 解析
        let ack = parse_ack(r#"{"ok":false,"code":"invalid","message":"bad"}"#).unwrap();
        assert_eq!(ack.code, AckCode::Invalid);
        assert!(matches!(ack_error(&ack), DiyError::Invalid(_)));
    }

    #[test]
    fn pairing_config_validation_and_serde_roundtrip() {
        assert_eq!(normalize_host("http://192.168.1.50/").unwrap(), "192.168.1.50");
        assert_eq!(normalize_host(" esp32.local ").unwrap(), "esp32.local");
        assert_eq!(normalize_host("fe80::1").unwrap(), "fe80::1");
        assert!(normalize_host("192.168.1.50:8080").is_err());
        assert!(normalize_host("https://192.168.1.50").is_err());
        assert!(normalize_host("").is_err());
        assert!(normalize_host("192.168.1.50/api").is_err());
        assert_eq!(normalize_token(" s3cr3t ").unwrap(), "s3cr3t");
        assert!(normalize_token("   ").is_err());
        assert!(normalize_token("a b").is_err());
        assert!(validate_port(0).is_err());
        assert!(validate_port(80).is_ok());

        let mut cfg = cfg_for("relay-01", "192.168.1.50", 8080);
        cfg.kind = Some("light".to_string());
        cfg.normalize().unwrap();
        let json = serde_json::to_value(&cfg).unwrap();
        assert!(json.get("token").is_none(), "配置里不应出现 token 字段");
        let back: DiyDeviceConfig = serde_json::from_value(json).unwrap();
        assert_eq!(back, cfg);
        assert_eq!(token_secret_name("relay-01"), "diy.token.relay-01");

        let mut bad = cfg.clone();
        bad.kind = Some("toaster".to_string());
        assert!(matches!(bad.normalize().unwrap_err(), DiyError::Invalid(_)));

        let mut mqtt = cfg.clone();
        mqtt.proto = "mqtt".to_string();
        mqtt.normalize().unwrap();
        assert_eq!(mqtt.proto, PROTO_MQTT);
        assert_eq!(base_url("fe80::1", 8080), "http://[fe80::1]:8080");
        assert_eq!(base_url("192.168.1.5", 80), "http://192.168.1.5:80");
    }

    #[test]
    fn adapter_registry_tracks_devices_and_views() {
        let adapter = DiyAdapter::new();
        let cfg = cfg_for("relay-01", "192.168.1.50", 8080);
        adapter.set_device(cfg.clone(), "tok".to_string());
        assert_eq!(adapter.device_ids(), vec!["relay-01"]);
        let view = adapter.view("relay-01").unwrap();
        assert_eq!(view.id, "esp32:relay-01");
        assert_eq!(view.kind, "plug");
        assert_eq!(view.device_type, DeviceType::Plug);
        assert!(!view.online);
        assert!(view.has_token);
        assert!(adapter.health().detail.unwrap().contains("已配对 1 台"));

        // 重复 set_device 替换而不是追加；endpoint 变化重置运行时
        let mut cfg2 = cfg.clone();
        cfg2.port = 9090;
        cfg2.name = "新名字".to_string();
        adapter.set_device(cfg2.clone(), "tok2".to_string());
        assert_eq!(adapter.len(), 1);
        assert_eq!(adapter.configs()[0], cfg2);
        assert_eq!(adapter.view("relay-01").unwrap().name, "新名字");

        // 删除
        assert!(adapter.remove_device("relay-01"));
        assert!(!adapter.remove_device("relay-01"));
        assert!(adapter.view("relay-01").is_none());
        assert!(adapter.current_device("relay-01").is_none());
        assert!(adapter.views().is_empty());
    }

    #[test]
    fn empty_state_props_map_is_valid() {
        let mut m = Map::new();
        m.insert("on".to_string(), Value::Bool(true));
        assert_eq!(super::adapter::base_url("127.0.0.1", 80), "http://127.0.0.1:80");
        let mut cfg = cfg_for("relay-01", "127.0.0.1", 80);
        cfg.kind = None;
        cfg.name = String::new();
        let meta = DeviceMeta {
            schema: 1,
            device_id: "relay-01".into(),
            name: Some("自报名称".into()),
            model: None,
            firmware: None,
            device_type: DeviceType::Switch,
            subtype: None,
            capabilities: vec!["power".into()],
            props: vec!["on".into()],
        };
        let dev = build_device(&cfg, &meta, m, true, 123);
        assert_eq!(dev.name, "自报名称");
        assert_eq!(dev.device_type, DeviceType::Switch);
    }
}
