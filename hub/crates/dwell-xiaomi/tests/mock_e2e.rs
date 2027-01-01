//! 端到端集成测试：`MockHub`（真实回环 mTLS MQTT 5 broker，自签 PKI）+ `XiaomiAdapter`
//! （真实 rumqttc v5 + rustls 客户端，与生产路径同一套代码）。
//!
//! 注意：这些测试证明的是「适配器 ↔ 协议实现 ↔ Mock 中枢」自洽，**不等于真机验证**。

use std::collections::HashMap;
use std::net::Ipv4Addr;
use std::sync::Arc;
use std::time::Duration;

use dwell_core::{
    Adapter, AdapterError, AdapterEvent, Device, DeviceCommand, DeviceType, Eco, PropertyPatch,
};
use dwell_xiaomi::mock::{MockDevice, MockHub};
use dwell_xiaomi::{XiaomiAdapter, XiaomiConfig};
use serde_json::{json, Value};
use tokio::sync::mpsc;
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;

const LAMP_MODEL: &str = "yeelink.light.lamp1";
const LAMP_URN: &str = "urn:miot-spec-v2:device:light:0000A001:yeelight-lamp1:1";
const PLUG_MODEL: &str = "cuco.plug.v3";
const PLUG_URN: &str = "urn:miot-spec-v2:device:outlet:0000A002:cuco-plug3:1";
const DOOR_MODEL: &str = "bull.magnet.yf01";
const DOOR_URN: &str = "urn:miot-spec-v2:device:magnet-sensor:0000A016:bull-yf01:1";

type RunHandle = JoinHandle<Result<(), AdapterError>>;

/// `RUST_LOG=dwell_xiaomi=debug cargo test ... -- --nocapture` 可查看适配器与 Mock 的日志。
fn init_tracing() {
    let _ = tracing_subscriber::fmt()
        .with_env_filter(tracing_subscriber::EnvFilter::from_default_env())
        .with_test_writer()
        .try_init();
}

fn cmd(device_id: &str, capability: &str, value: Value) -> DeviceCommand {
    DeviceCommand {
        msg_id: format!("test-{device_id}-{capability}"),
        device_id: device_id.to_string(),
        capability: capability.to_string(),
        value,
        ts: 0,
    }
}

/// 把适配器事件流累积成便于断言的状态。
#[derive(Default)]
struct Collected {
    devices: HashMap<String, Device>,
    upserts: HashMap<String, usize>,
    patches: Vec<PropertyPatch>,
    online: Vec<(String, bool)>,
    removed: Vec<String>,
}

impl Collected {
    fn apply(&mut self, ev: AdapterEvent) {
        match ev {
            AdapterEvent::DeviceUpsert { device } => {
                *self.upserts.entry(device.id.clone()).or_insert(0) += 1;
                self.devices.insert(device.id.clone(), device);
            }
            AdapterEvent::State(patch) => self.patches.push(patch),
            AdapterEvent::Online {
                device_id, online, ..
            } => self.online.push((device_id, online)),
            AdapterEvent::DeviceRemoved { device_id } => self.removed.push(device_id),
        }
    }

    fn patches_of<'a>(
        &'a self,
        device_id: &'a str,
    ) -> impl Iterator<Item = &'a PropertyPatch> + 'a {
        self.patches
            .iter()
            .filter(move |p| p.device_id == device_id)
    }

    fn has_patch(&self, device_id: &str, key: &str, value: &Value) -> bool {
        self.patches_of(device_id)
            .any(|p| p.properties.get(key) == Some(value))
    }

    fn has_patch_from(&self, device_id: &str, key: &str, value: &Value, source: &str) -> bool {
        self.patches_of(device_id)
            .any(|p| p.source.as_deref() == Some(source) && p.properties.get(key) == Some(value))
    }

    fn upsert_count(&self, device_id: &str) -> usize {
        self.upserts.get(device_id).copied().unwrap_or(0)
    }
}

/// 持续从 channel 收事件直到条件满足或超时；返回最终条件是否成立。
async fn collect_until(
    rx: &mut mpsc::Receiver<AdapterEvent>,
    c: &mut Collected,
    timeout: Duration,
    mut pred: impl FnMut(&Collected) -> bool,
) -> bool {
    let deadline = tokio::time::Instant::now() + timeout;
    loop {
        if pred(c) {
            return true;
        }
        match tokio::time::timeout_at(deadline, rx.recv()).await {
            Ok(Some(ev)) => c.apply(ev),
            _ => return pred(c),
        }
    }
}

fn spawn_run(
    adapter: &Arc<XiaomiAdapter>,
) -> (mpsc::Receiver<AdapterEvent>, CancellationToken, RunHandle) {
    let (tx, rx) = mpsc::channel(256);
    let shutdown = CancellationToken::new();
    let a = adapter.clone();
    let s = shutdown.clone();
    let handle = tokio::spawn(async move { a.run(tx, s).await });
    (rx, shutdown, handle)
}

async fn connect_and_run(
    cfg: XiaomiConfig,
) -> (
    Arc<XiaomiAdapter>,
    mpsc::Receiver<AdapterEvent>,
    CancellationToken,
    RunHandle,
) {
    let adapter = Arc::new(
        XiaomiAdapter::connect(cfg)
            .await
            .expect("adapter should connect to mock hub"),
    );
    let (rx, shutdown, handle) = spawn_run(&adapter);
    (adapter, rx, shutdown, handle)
}

/// 取消后 `run()` 必须在 1s 内返回 `Ok(())`，且健康状态变为未连接。
async fn stop(adapter: &XiaomiAdapter, shutdown: CancellationToken, handle: RunHandle) {
    shutdown.cancel();
    match tokio::time::timeout(Duration::from_secs(1), handle).await {
        Ok(Ok(Ok(()))) => {}
        other => panic!("run() did not stop cleanly within 1s of shutdown: {other:?}"),
    }
    assert!(
        !adapter.health().connected,
        "health must report disconnected after shutdown"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn e2e_upsert_commands_push_offline_and_shutdown() {
    init_tracing();
    let devices = vec![
        MockDevice::new("2001", "书房台灯", LAMP_MODEL, LAMP_URN)
            .with_property(2, 1, json!(true))
            .with_property(2, 2, json!(80))
            .with_property(2, 3, json!(4000)),
        MockDevice::new("2002", "客厅插座", PLUG_MODEL, PLUG_URN).with_property(2, 1, json!(false)),
        MockDevice::new("2003", "大门传感器", DOOR_MODEL, DOOR_URN)
            .with_property(2, 1012, json!(true))
            .with_property(3, 1003, json!(90)),
        MockDevice::new(
            "2004",
            "未知设备",
            "acme.unknown.v1",
            "urn:miot-spec-v2:device:unknown:0000A000:acme-unknown:1",
        )
        .with_property(2, 1, json!(42)),
        MockDevice::new("2005", "仅米家App可控", LAMP_MODEL, LAMP_URN)
            .with_spec_v2_access(false)
            .with_property(2, 1, json!(true)),
        MockDevice::new("2006", "不支持推送", LAMP_MODEL, LAMP_URN)
            .with_push_available(false)
            .with_property(2, 1, json!(true)),
    ];
    let hub = MockHub::start(devices)
        .await
        .expect("mock hub should start");

    let cfg = hub.config();
    assert_eq!(cfg.home_id, "default");
    assert_eq!(cfg.request_timeout, Duration::from_secs(10));
    assert_eq!(cfg.credentials.hub_ip, Some(Ipv4Addr::LOCALHOST));
    assert_eq!(cfg.credentials.hub_port, hub.port());
    assert!(
        !cfg.profiles.is_empty(),
        "config should carry the builtin profiles"
    );

    let (adapter, mut rx, shutdown, handle) = connect_and_run(cfg).await;
    assert_eq!(adapter.hub_endpoint(), (Ipv4Addr::LOCALHOST, hub.port()));
    assert_eq!(adapter.health().eco, Eco::Mijia);

    // ---- connect → 订阅 → getDevList → DeviceUpsert + 初始 proxy/get ----
    // 初始读取目标：2001 台灯 3 条、2002 插座 1 条、2003 门磁 2 条、2006 台灯 1 条 = 7 条；
    // 2004 未知型号无 profile、2005 specV2Access=false 均不读。
    let mut c = Collected::default();
    let ok = collect_until(&mut rx, &mut c, Duration::from_secs(10), |c| {
        c.devices.len() >= 6 && c.patches.len() >= 7
    })
    .await;
    assert!(
        ok,
        "expected 6 upserts and 7 initial patches, got devices={} patches={} health={:?} run_finished={}",
        c.devices.len(),
        c.patches.len(),
        adapter.health(),
        handle.is_finished()
    );

    // ---- Upsert 元数据与映射后的 capabilities ----
    let lamp = c.devices.get("mijia:2001").expect("lamp upsert");
    assert_eq!(lamp.name, "书房台灯");
    assert_eq!(lamp.device_type, DeviceType::Light);
    assert_eq!(lamp.subtype.as_deref(), Some("lamp"));
    assert_eq!(lamp.eco, Eco::Mijia);
    assert_eq!(lamp.proto, "mips");
    assert_eq!(lamp.model.as_deref(), Some(LAMP_MODEL));
    assert_eq!(lamp.home_id, "default");
    assert!(lamp.online);
    assert_eq!(lamp.capabilities, vec!["power", "brightness", "color_temp"]);

    let plug = c.devices.get("mijia:2002").expect("plug upsert");
    assert_eq!(plug.device_type, DeviceType::Plug);
    assert_eq!(plug.subtype.as_deref(), Some("plug"));
    assert_eq!(plug.capabilities, vec!["power"]);

    let door = c.devices.get("mijia:2003").expect("door upsert");
    assert_eq!(door.device_type, DeviceType::Sensor);
    assert_eq!(door.subtype.as_deref(), Some("door"));
    assert_eq!(door.model.as_deref(), Some(DOOR_MODEL));
    assert!(
        door.capabilities.is_empty(),
        "sensor bindings are read-only; capabilities only lists writable ones"
    );

    let unknown = c.devices.get("mijia:2004").expect("unknown-model upsert");
    assert_eq!(unknown.device_type, DeviceType::Sensor);
    assert!(unknown.capabilities.is_empty());
    assert_eq!(unknown.model.as_deref(), Some("acme.unknown.v1"));
    assert_eq!(unknown.proto, "mips");

    assert!(c.devices.contains_key("mijia:2005"));
    assert!(c.devices.contains_key("mijia:2006"));

    // ---- 初始读取：profile 变换后的统一属性键 ----
    assert!(
        c.has_patch("mijia:2001", "on", &json!(true)),
        "lamp power from proxy/get"
    );
    assert!(
        c.has_patch("mijia:2001", "bri", &json!(80)),
        "lamp brightness from proxy/get"
    );
    assert!(
        c.has_patch("mijia:2001", "ct", &json!(4000)),
        "lamp color temp from proxy/get"
    );
    assert!(
        c.has_patch("mijia:2002", "on", &json!(false)),
        "plug power from proxy/get"
    );
    assert!(
        c.has_patch("mijia:2003", "open", &json!(false)),
        "door raw contact-state true must invert to open=false"
    );
    assert!(
        c.has_patch("mijia:2003", "battery", &json!(90)),
        "door battery from proxy/get"
    );
    assert!(
        c.has_patch("mijia:2006", "on", &json!(true)),
        "2006 lamp power from proxy/get"
    );
    assert!(
        !c.patches_of("mijia:2004").any(|_| true) && !c.patches_of("mijia:2005").any(|_| true),
        "unknown-model and specV2Access=false devices must not be polled with proxy/get"
    );

    // ---- 外部推送：未知型号保留原始 mip.<siid>.<piid>；已知型号经 profile 变换 ----
    hub.push_property("2004", 2, 1, json!(43));
    let ok = collect_until(&mut rx, &mut c, Duration::from_secs(5), |c| {
        c.has_patch_from("mijia:2004", "mip.2.1", &json!(43), "mips.push")
    })
    .await;
    assert!(
        ok,
        "unknown-model device should surface raw mip.<siid>.<piid> pushes"
    );

    hub.push_property("2003", 2, 1012, json!(false)); // 磁铁分离 → 门打开
    let ok = collect_until(&mut rx, &mut c, Duration::from_secs(5), |c| {
        c.has_patch_from("mijia:2003", "open", &json!(true), "mips.push")
    })
    .await;
    assert!(ok, "door sensor push should be mapped to open=true");

    // ---- command power：ack + mock 状态改变 + State 推送 ----
    adapter
        .command(cmd("mijia:2001", "power", json!(false)))
        .await
        .expect("power command should be acknowledged");
    assert_eq!(hub.device_state("2001", 2, 1), Some(json!(false)));
    assert_eq!(
        hub.received_commands(),
        vec![("2001".to_string(), 2, 1, json!(false))]
    );
    let ok = collect_until(&mut rx, &mut c, Duration::from_secs(5), |c| {
        c.has_patch_from("mijia:2001", "on", &json!(false), "mips.push")
    })
    .await;
    assert!(
        ok,
        "hub should push the new power state after set_properties"
    );

    // ---- command brightness：app 30% → 设备 31 → 推送映射回 30 ----
    adapter
        .command(cmd("mijia:2001", "brightness", json!(30)))
        .await
        .expect("brightness command should be acknowledged");
    assert_eq!(hub.device_state("2001", 2, 2), Some(json!(31)));
    assert_eq!(
        hub.received_commands().last(),
        Some(&("2001".to_string(), 2, 2, json!(31))),
        "30% should scale to device value 1 + 0.30 * 99 = 30.7 → 31"
    );
    let ok = collect_until(&mut rx, &mut c, Duration::from_secs(5), |c| {
        c.has_patch_from("mijia:2001", "bri", &json!(30), "mips.push")
    })
    .await;
    assert!(
        ok,
        "brightness round-trip should map device 31 back to app 30"
    );

    // ---- command color_temp ----
    adapter
        .command(cmd("mijia:2001", "color_temp", json!(5000)))
        .await
        .expect("color_temp command should be acknowledged");
    assert_eq!(hub.device_state("2001", 2, 3), Some(json!(5000)));
    let ok = collect_until(&mut rx, &mut c, Duration::from_secs(5), |c| {
        c.has_patch_from("mijia:2001", "ct", &json!(5000), "mips.push")
    })
    .await;
    assert!(ok, "color_temp push should arrive");

    // ---- 非法指令在本地被拒绝，不触达中枢 ----
    let before = hub.received_commands().len();
    assert!(matches!(
        adapter
            .command(cmd("mijia:2001", "brightness", json!(150)))
            .await,
        Err(AdapterError::Invalid(_))
    ));
    assert!(matches!(
        adapter
            .command(cmd("mijia:2001", "brightness", json!("high")))
            .await,
        Err(AdapterError::Invalid(_))
    ));
    assert!(matches!(
        adapter.command(cmd("mijia:2001", "power", json!(1))).await,
        Err(AdapterError::Invalid(_))
    ));
    assert!(matches!(
        adapter
            .command(cmd("mijia:2001", "swing", json!(true)))
            .await,
        Err(AdapterError::Unsupported(_))
    ));
    assert!(
        matches!(
            adapter
                .command(cmd("mijia:2003", "open", json!(true)))
                .await,
            Err(AdapterError::Unsupported(_))
        ),
        "read-only sensor property must not be writable"
    );
    assert!(
        matches!(
            adapter
                .command(cmd("mijia:2004", "power", json!(true)))
                .await,
            Err(AdapterError::Unsupported(_))
        ),
        "unknown model exposes no capabilities"
    );
    assert!(
        matches!(
            adapter
                .command(cmd("mijia:9999", "power", json!(true)))
                .await,
            Err(AdapterError::Unsupported(_))
        ),
        "unknown device must be rejected"
    );
    assert!(matches!(
        adapter
            .command(cmd("other:2001", "power", json!(true)))
            .await,
        Err(AdapterError::Unsupported(_))
    ));
    assert_eq!(
        hub.received_commands().len(),
        before,
        "rejected commands must not reach the hub"
    );

    // ---- specV2Access=false 不可控；pushAvailable=false 不订推送 ----
    assert!(
        matches!(
            adapter
                .command(cmd("mijia:2005", "power", json!(true)))
                .await,
            Err(AdapterError::Unsupported(_))
        ),
        "specV2Access=false devices must not be controllable through the hub"
    );
    hub.push_property("2006", 2, 1, json!(false));
    hub.push_property("2002", 2, 1, json!(true)); // 哨兵：确认后续事件已被处理
    let ok = collect_until(&mut rx, &mut c, Duration::from_secs(5), |c| {
        c.has_patch_from("mijia:2002", "on", &json!(true), "mips.push")
    })
    .await;
    assert!(ok, "plug push should arrive");
    assert!(
        !c.patches_of("mijia:2006")
            .any(|p| p.source.as_deref() == Some("mips.push")),
        "device without pushAvailable must not receive property pushes"
    );
    // 2006 只应有初始读取（mips.get）带来的 on=true，没有值 false 的推送。
    assert!(
        !c.patches_of("mijia:2006")
            .any(|p| p.properties.get("on") == Some(&json!(false))),
        "device without pushAvailable must not receive property pushes"
    );

    // ---- 设备离线：devListChange → 重取 → DeviceUpsert(online=false) + Online(false) → 命令 Offline ----
    hub.set_device_online("2001", false);
    let ok = collect_until(&mut rx, &mut c, Duration::from_secs(5), |c| {
        c.devices.get("mijia:2001").is_some_and(|d| !d.online)
    })
    .await;
    assert!(ok, "offline device should be re-upserted with online=false");
    let ok = collect_until(&mut rx, &mut c, Duration::from_secs(5), |c| {
        c.online.contains(&("mijia:2001".to_string(), false))
    })
    .await;
    assert!(
        ok,
        "Online(false) event should be emitted when a known device goes offline"
    );
    let err = adapter
        .command(cmd("mijia:2001", "power", json!(true)))
        .await
        .expect_err("offline device must reject commands");
    assert!(
        matches!(err, AdapterError::Offline(_)),
        "unexpected error: {err:?}"
    );
    // 设备恢复：
    hub.set_device_online("2001", true);
    let ok = collect_until(&mut rx, &mut c, Duration::from_secs(5), |c| {
        c.online.contains(&("mijia:2001".to_string(), true))
            && c.devices.get("mijia:2001").is_some_and(|d| d.online)
    })
    .await;
    assert!(
        ok,
        "Online(true) + DeviceUpsert(online=true) should follow when the device returns"
    );
    adapter
        .command(cmd("mijia:2001", "power", json!(true)))
        .await
        .expect("command should work again after the device is back online");
    assert_eq!(hub.device_state("2001", 2, 1), Some(json!(true)));

    // ---- shutdown：1s 内退出，之后命令返回 NotConnected ----
    stop(&adapter, shutdown, handle).await;
    let err = adapter
        .command(cmd("mijia:2001", "power", json!(false)))
        .await
        .expect_err("command after shutdown must fail");
    assert!(
        matches!(err, AdapterError::NotConnected(_)),
        "unexpected error: {err:?}"
    );
    hub.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn request_timeout_and_error_code_mapping() {
    init_tracing();
    let hub = MockHub::start(vec![MockDevice::new(
        "3001",
        "测试台灯",
        LAMP_MODEL,
        LAMP_URN,
    )
    .with_property(2, 1, json!(true))])
    .await
    .expect("mock hub should start");
    let mut cfg = hub.config();
    cfg.request_timeout = Duration::from_millis(300);

    // 未 run（未建立链路）时命令返回 NotConnected。
    let adapter = Arc::new(XiaomiAdapter::connect(cfg).await.expect("connect"));
    assert!(!adapter.health().connected);
    let err = adapter
        .command(cmd("mijia:3001", "power", json!(false)))
        .await
        .expect_err("command before run() must fail");
    assert!(
        matches!(err, AdapterError::NotConnected(_)),
        "unexpected error: {err:?}"
    );
    assert!(hub.received_commands().is_empty());

    let (mut rx, shutdown, handle) = spawn_run(&adapter);
    let mut c = Collected::default();
    let ok = collect_until(&mut rx, &mut c, Duration::from_secs(10), |c| {
        c.upsert_count("mijia:3001") >= 1 && c.has_patch("mijia:3001", "on", &json!(true))
    })
    .await;
    assert!(
        ok,
        "initial sync failed: health={:?} run_finished={}",
        adapter.health(),
        handle.is_finished()
    );
    assert!(adapter.health().connected);

    // ---- 请求超时：Mock 延迟回复 900ms，适配器 300ms 超时 ----
    hub.set_delay("proxy/rpcReq", Some(Duration::from_millis(900)));
    let started = tokio::time::Instant::now();
    let err = adapter
        .command(cmd("mijia:3001", "power", json!(false)))
        .await
        .expect_err("delayed reply must time out");
    let elapsed = started.elapsed();
    assert!(
        matches!(err, AdapterError::Timeout(_)),
        "unexpected error: {err:?}"
    );
    assert!(
        elapsed >= Duration::from_millis(250) && elapsed < Duration::from_millis(850),
        "timeout should fire around request_timeout=300ms, took {elapsed:?}"
    );
    hub.set_delay("proxy/rpcReq", None);

    // 超时后适配器仍可用（迟到的回复被丢弃，不会串到新请求）。
    adapter
        .command(cmd("mijia:3001", "power", json!(true)))
        .await
        .expect("adapter should still work after a timed-out request");
    assert_eq!(hub.device_state("3001", 2, 1), Some(json!(true)));
    // 第一条指令在 mock 侧已被执行（只是回复迟到），第二条再次执行；两条都已到达。
    let applied = hub.received_commands();
    assert_eq!(applied.len(), 2, "applied commands: {applied:?}");
    assert_eq!(
        applied.last(),
        Some(&("3001".to_string(), 2, 1, json!(true)))
    );

    // ---- rpc result code → AdapterError ----
    let cases = [
        (-7041_i64, "invalid"),
        (-7043, "offline"),
        (-7044, "unsupported"),
        (-7045, "timeout"),
        (-7046, "auth"),
        (-12345, "other"),
    ];
    for (code, label) in cases {
        hub.inject_rpc_code("3001", code);
        let err = adapter
            .command(cmd("mijia:3001", "power", json!(false)))
            .await
            .expect_err("injected rpc code must fail the command");
        let matched = match label {
            "invalid" => matches!(err, AdapterError::Invalid(_)),
            "offline" => matches!(err, AdapterError::Offline(_)),
            "unsupported" => matches!(err, AdapterError::Unsupported(_)),
            "timeout" => matches!(err, AdapterError::Timeout(_)),
            "auth" => matches!(err, AdapterError::Auth(_)),
            "other" => matches!(err, AdapterError::Other(_)),
            _ => false,
        };
        assert!(
            matched,
            "rpc code {code} should map to {label}, got {err:?}"
        );
        hub.clear_rpc_code("3001");
    }
    assert_eq!(
        hub.device_state("3001", 2, 1),
        Some(json!(true)),
        "failed rpc must not change state"
    );
    assert_eq!(
        hub.received_commands().len(),
        2,
        "failed rpc must not record commands"
    );

    // ---- 顶层 {"error":{code,message}} → AdapterError ----
    hub.inject_error("proxy/rpcReq", -10006, "hub timed out waiting for device");
    let err = adapter
        .command(cmd("mijia:3001", "power", json!(false)))
        .await
        .expect_err("injected hub error must fail the command");
    assert!(
        matches!(err, AdapterError::Timeout(_)),
        "unexpected error: {err:?}"
    );
    assert!(
        err.to_string().contains("hub timed out waiting for device"),
        "message should be kept: {err}"
    );

    hub.inject_error("proxy/rpcReq", -7046, "forbidden");
    let err = adapter
        .command(cmd("mijia:3001", "power", json!(false)))
        .await
        .expect_err("injected hub error must fail the command");
    assert!(
        matches!(err, AdapterError::Auth(_)),
        "unexpected error: {err:?}"
    );
    hub.clear_injected_error("proxy/rpcReq");

    // 错误注入清除后恢复正常。
    adapter
        .command(cmd("mijia:3001", "power", json!(false)))
        .await
        .expect("command should succeed once the injected error is cleared");
    assert_eq!(hub.device_state("3001", 2, 1), Some(json!(false)));

    // ---- 场景方法：正常与错误映射 ----
    assert_eq!(
        adapter.scenes().await.expect("scene list"),
        Vec::<Value>::new()
    );
    assert!(adapter.exec_scene("scene-1").await.is_ok());
    assert!(matches!(
        adapter.exec_scene("").await,
        Err(AdapterError::Invalid(_))
    ));
    hub.inject_error("proxy/getMijiaActionGroupList", -7043, "hub offline");
    let err = adapter
        .scenes()
        .await
        .expect_err("injected error must fail scenes()");
    assert!(
        matches!(err, AdapterError::Offline(_)),
        "unexpected error: {err:?}"
    );
    hub.clear_injected_error("proxy/getMijiaActionGroupList");
    assert_eq!(
        adapter.scenes().await.expect("scene list after clear"),
        Vec::<Value>::new()
    );

    stop(&adapter, shutdown, handle).await;
    hub.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn reconnect_rereads_devices_and_resubscribes_pushes() {
    init_tracing();
    let hub = MockHub::start(vec![MockDevice::new(
        "4001",
        "书房台灯",
        LAMP_MODEL,
        LAMP_URN,
    )
    .with_property(2, 1, json!(true))
    .with_property(2, 2, json!(10))])
    .await
    .expect("mock hub should start");
    let cfg = hub.config();
    let client_id = cfg.credentials.virtual_did.clone();

    let (adapter, mut rx, shutdown, handle) = connect_and_run(cfg).await;
    let mut c = Collected::default();
    let ok = collect_until(&mut rx, &mut c, Duration::from_secs(10), |c| {
        c.upsert_count("mijia:4001") >= 1
            && c.has_patch_from("mijia:4001", "on", &json!(true), "mips.get")
            && c.has_patch_from("mijia:4001", "bri", &json!(9), "mips.get")
    })
    .await;
    assert!(ok, "initial sync failed");
    assert_eq!(hub.connected_clients(), vec![client_id.clone()]);

    // 断线期间网关侧状态发生变化（不发推送）：电源关、亮度 77。
    hub.set_device_raw_property("4001", 2, 1, json!(false));
    hub.set_device_raw_property("4001", 2, 2, json!(77));
    let dropped_at = tokio::time::Instant::now();
    hub.drop_connections();

    // 重连（首次退避 0s）+ 重连后约 3s 全量重读 → 第二次 DeviceUpsert。
    let ok = collect_until(&mut rx, &mut c, Duration::from_secs(12), |c| {
        c.upsert_count("mijia:4001") >= 2
    })
    .await;
    let elapsed = dropped_at.elapsed();
    assert!(ok, "adapter did not re-sync after the connection dropped");
    assert!(
        elapsed >= Duration::from_millis(2500),
        "re-read after reconnect should be delayed ~3s, took {elapsed:?}"
    );
    assert!(
        adapter.health().connected,
        "health should report connected after reconnect: {:?}",
        adapter.health()
    );
    assert_eq!(hub.connected_clients(), vec![client_id]);

    // 重连后的初始读取发现缓存值过期 → 发 State（source = mips.get）。
    let ok = collect_until(&mut rx, &mut c, Duration::from_secs(5), |c| {
        c.has_patch_from("mijia:4001", "on", &json!(false), "mips.get")
            && c.has_patch_from("mijia:4001", "bri", &json!(77), "mips.get")
    })
    .await;
    assert!(
        ok,
        "reconnect re-read should emit State for properties changed while offline"
    );

    // 订阅被重放：重连后推送仍能到达。
    hub.push_property("4001", 2, 1, json!(true));
    let ok = collect_until(&mut rx, &mut c, Duration::from_secs(5), |c| {
        c.has_patch_from("mijia:4001", "on", &json!(true), "mips.push")
    })
    .await;
    assert!(ok, "push subscription was not replayed after reconnect");

    // 重连后指令正常。
    adapter
        .command(cmd("mijia:4001", "power", json!(false)))
        .await
        .expect("command after reconnect should succeed");
    assert_eq!(hub.device_state("4001", 2, 1), Some(json!(false)));

    stop(&adapter, shutdown, handle).await;
    hub.shutdown().await;
}

#[tokio::test]
async fn connect_rejects_bad_credentials_as_auth_error() {
    let hub = MockHub::start(vec![MockDevice::new("5001", "x", LAMP_MODEL, LAMP_URN)])
        .await
        .expect("mock hub should start");

    let mut cfg = hub.config();
    cfg.credentials.client_cert_pem =
        "-----BEGIN CERTIFICATE-----\nnot base64\n-----END CERTIFICATE-----\n".to_string();
    let err = XiaomiAdapter::connect(cfg)
        .await
        .expect_err("invalid client cert PEM must be rejected");
    assert!(
        matches!(err, AdapterError::Auth(_)),
        "unexpected error: {err:?}"
    );

    let mut cfg = hub.config();
    cfg.credentials.client_key_pem = "garbage".to_string();
    let err = XiaomiAdapter::connect(cfg)
        .await
        .expect_err("invalid client key PEM must be rejected");
    assert!(
        matches!(err, AdapterError::Auth(_)),
        "unexpected error: {err:?}"
    );

    let mut cfg = hub.config();
    cfg.credentials.virtual_did = String::new();
    let err = XiaomiAdapter::connect(cfg)
        .await
        .expect_err("empty virtual_did must be rejected");
    assert!(
        matches!(err, AdapterError::Auth(_)),
        "unexpected error: {err:?}"
    );

    hub.shutdown().await;
}
