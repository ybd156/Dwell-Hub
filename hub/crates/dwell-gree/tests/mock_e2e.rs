//! 端到端测试：真实 UDP 回环上的 [`MockGree`] ↔ [`GreeAdapter`]（V1 ECB 与 V2 GCM）。
//!
//! 注意：这些测试验证的是“实现与同一套 crypto/pack 的 mock 一致”，**不等于真机验证**。

use std::sync::Arc;
use std::time::{Duration, Instant};

use dwell_core::adapter::{Adapter, AdapterError, AdapterResult};
use dwell_core::model::{AdapterEvent, DeviceCommand, DeviceType, Eco};
use dwell_gree::{
    scan, GreeAdapter, GreeConfig, GreeDeviceConfig, GreeEncryption, GreeFanSpeed, GreeMode,
    GreeVerticalSwing, MockGree, MockGreeDevice, MockState,
};
use serde_json::{json, Map, Value};
use tokio::sync::mpsc;
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;

const V1_MAC: &str = "00005e005302";
const V1_ID: &str = "gree:00005e005302";
const V2_MAC: &str = "00005e005304";
const V2_ID: &str = "gree:00005e005304";

struct Running {
    adapter: Arc<GreeAdapter>,
    rx: mpsc::Receiver<AdapterEvent>,
    shutdown: CancellationToken,
    handle: JoinHandle<AdapterResult<()>>,
}

async fn launch(adapter: GreeAdapter) -> Running {
    let adapter = Arc::new(adapter);
    let (tx, rx) = mpsc::channel(256);
    let shutdown = CancellationToken::new();
    let a = adapter.clone();
    let sd = shutdown.clone();
    let handle = tokio::spawn(async move { a.run(tx, sd).await });
    Running {
        adapter,
        rx,
        shutdown,
        handle,
    }
}

async fn stop(running: Running) {
    let Running {
        adapter,
        mut rx,
        shutdown,
        handle,
    } = running;
    assert!(
        adapter.health().connected,
        "adapter should report connected while running"
    );
    let started = Instant::now();
    shutdown.cancel();
    let joined = tokio::time::timeout(Duration::from_millis(1000), handle).await;
    let elapsed = started.elapsed();
    let res = joined
        .expect("run() must return within 1s of shutdown")
        .expect("device task join");
    res.expect("run() should return Ok(()) on graceful shutdown");
    assert!(
        elapsed < Duration::from_millis(1000),
        "shutdown took {elapsed:?}"
    );
    assert!(
        !adapter.health().connected,
        "health.connected must be false after shutdown"
    );
    while rx.try_recv().is_ok() {}
}

fn cmd(device_id: &str, capability: &str, value: Value) -> DeviceCommand {
    DeviceCommand {
        msg_id: format!("m-{capability}"),
        device_id: device_id.to_string(),
        capability: capability.to_string(),
        value,
        ts: 0,
    }
}

async fn wait_for<F>(
    rx: &mut mpsc::Receiver<AdapterEvent>,
    wait: Duration,
    what: &str,
    pred: F,
) -> (AdapterEvent, Vec<AdapterEvent>)
where
    F: Fn(&AdapterEvent) -> bool,
{
    let deadline = tokio::time::Instant::now() + wait;
    let mut seen = Vec::new();
    loop {
        match tokio::time::timeout_at(deadline, rx.recv()).await {
            Ok(Some(ev)) => {
                if pred(&ev) {
                    return (ev, seen);
                }
                seen.push(ev);
            }
            Ok(None) => panic!("event channel closed while waiting for {what}"),
            Err(_) => panic!("timed out after {wait:?} waiting for {what}; seen: {seen:#?}"),
        }
    }
}

/// 累积 State 增量直到 `keys` 全部出现，返回合并后的属性（也吞掉 Upsert/Online 事件）。
async fn collect_props(
    rx: &mut mpsc::Receiver<AdapterEvent>,
    wait: Duration,
    keys: &[&str],
) -> Map<String, Value> {
    let deadline = tokio::time::Instant::now() + wait;
    let mut props = Map::new();
    loop {
        if keys.iter().all(|k| props.contains_key(*k)) {
            return props;
        }
        match tokio::time::timeout_at(deadline, rx.recv()).await {
            Ok(Some(AdapterEvent::State(p))) => {
                for (k, v) in p.properties {
                    props.insert(k, v);
                }
            }
            Ok(Some(_)) => {}
            Ok(None) => panic!("event channel closed while collecting props {keys:?}"),
            Err(_) => panic!("timed out collecting props {keys:?}; got {props:?}"),
        }
    }
}

fn expect_upsert(ev: AdapterEvent) -> dwell_core::model::Device {
    match ev {
        AdapterEvent::DeviceUpsert { device } => device,
        other => panic!("expected DeviceUpsert, got {other:?}"),
    }
}

fn expect_state(ev: AdapterEvent) -> dwell_core::model::PropertyPatch {
    match ev {
        AdapterEvent::State(p) => p,
        other => panic!("expected State, got {other:?}"),
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn v1_full_lifecycle() {
    let mock = MockGree::start(vec![MockGreeDevice::new(
        "00:00:5E:00:53:02",
        GreeEncryption::V1,
    )
    .with_name("客厅空调")
    .with_model("KFR-35GW")])
    .await
    .expect("mock start");

    let cfg = mock.config().with_poll_interval(Duration::from_millis(120));
    assert_eq!(cfg.devices.len(), 1);
    assert_eq!(cfg.devices[0].mac, V1_MAC);
    assert_eq!(cfg.devices[0].ip, "127.0.0.1");
    assert_eq!(cfg.devices[0].port, mock.port());
    assert_eq!(cfg.devices[0].encryption, GreeEncryption::V1);
    assert_eq!(
        cfg.devices[0].key, None,
        "config() leaves key empty so the adapter binds"
    );
    assert_eq!(cfg.devices[0].name.as_deref(), Some("客厅空调"));
    assert_eq!(cfg.devices[0].model.as_deref(), Some("KFR-35GW"));
    assert_eq!(mock.device_key(V1_MAC).map(|k| k.len()), Some(16));

    let adapter = GreeAdapter::connect(cfg).await.expect("connect");
    assert!(!adapter.health().connected, "not connected before run()");
    let Running {
        adapter,
        mut rx,
        shutdown,
        handle,
    } = launch(adapter).await;

    // ---- 首次查询 → DeviceUpsert + 初始 State + Online(true)
    let (up, _) = wait_for(
        &mut rx,
        Duration::from_secs(2),
        "initial DeviceUpsert",
        |e| matches!(e, AdapterEvent::DeviceUpsert { .. }),
    )
    .await;
    let device = expect_upsert(up);
    assert_eq!(device.id, V1_ID);
    assert_eq!(device.eco, Eco::Gree);
    assert_eq!(device.proto, "gree-udp");
    assert_eq!(device.device_type, DeviceType::Ac);
    assert_eq!(device.home_id, "mock-home");
    assert_eq!(device.name, "客厅空调");
    assert_eq!(device.model.as_deref(), Some("KFR-35GW"));
    assert_eq!(device.firmware.as_deref(), Some("MOCK-V1-1.0.0"));
    assert!(device.online);
    assert_eq!(
        device.capabilities,
        vec!["power", "mode", "target_temp", "fan_speed", "swing"]
    );
    assert_eq!(device.properties.get("on"), Some(&json!(false)));
    assert_eq!(device.properties.get("mode"), Some(&json!("cool")));
    assert_eq!(device.properties.get("target"), Some(&json!(26)));
    assert_eq!(device.properties.get("fan"), Some(&json!("auto")));
    assert_eq!(device.properties.get("swing"), Some(&json!(false)));
    assert_eq!(device.properties.get("indoor"), Some(&json!(26.5)));
    assert!(
        !device.properties.contains_key("power_w"),
        "Gree UDP pack has no power meter column"
    );

    let (online, seen) = wait_for(&mut rx, Duration::from_secs(2), "Online(true)", |e| {
        matches!(e, AdapterEvent::Online { online: true, .. })
    })
    .await;
    match online {
        AdapterEvent::Online {
            device_id,
            online: true,
            ..
        } => assert_eq!(device_id, V1_ID),
        other => panic!("unexpected {other:?}"),
    }
    let initial_state = seen
        .iter()
        .find_map(|e| match e {
            AdapterEvent::State(p) => Some(p.clone()),
            _ => None,
        })
        .expect("initial State patch after first poll");
    assert_eq!(initial_state.device_id, V1_ID);
    assert_eq!(initial_state.source.as_deref(), Some("gree-udp"));
    assert_eq!(initial_state.properties.len(), 6);
    assert_eq!(initial_state.properties.get("on"), Some(&json!(false)));

    // ---- command: power
    adapter
        .command(cmd(V1_ID, "power", json!(true)))
        .await
        .expect("power on");
    let (ev, _) = wait_for(
        &mut rx,
        Duration::from_millis(500),
        "State(on=true)",
        |e| matches!(e, AdapterEvent::State(p) if p.properties.get("on") == Some(&json!(true))),
    )
    .await;
    let patch = expect_state(ev);
    assert_eq!(patch.device_id, V1_ID);
    assert_eq!(patch.source.as_deref(), Some("gree-udp"));
    assert_eq!(
        patch.properties.len(),
        1,
        "command State must be incremental"
    );
    let pack = mock.state(V1_MAC).expect("mock state");
    assert_eq!(pack.power(), Some(true));
    let cmds = mock.received_commands();
    assert_eq!(cmds.len(), 1);
    assert_eq!(cmds[0].mac, V1_MAC);
    assert_eq!(cmds[0].opt, vec!["Pow"]);
    assert_eq!(cmds[0].p, vec![json!(1)]);

    // ---- command: target_temp
    adapter
        .command(cmd(V1_ID, "target_temp", json!(22)))
        .await
        .expect("target 22");
    let (ev, _) = wait_for(
        &mut rx,
        Duration::from_millis(500),
        "State(target=22)",
        |e| matches!(e, AdapterEvent::State(p) if p.properties.get("target") == Some(&json!(22))),
    )
    .await;
    let patch = expect_state(ev);
    assert_eq!(patch.properties.len(), 1);
    assert_eq!(mock.state(V1_MAC).and_then(|p| p.target_temp()), Some(22.0));
    let cmds = mock.received_commands();
    assert_eq!(
        cmds.last().map(|c| (c.opt.clone(), c.p.clone())),
        Some((vec!["SetTem".to_string()], vec![json!(22)]))
    );

    // ---- 稳定后不应有重复 State（仅变化时发 State）
    tokio::time::sleep(Duration::from_millis(420)).await;
    match rx.try_recv() {
        Err(mpsc::error::TryRecvError::Empty) => {}
        other => panic!("expected no events while state is stable, got {other:?}"),
    }

    // ---- 外部静默改状态 → 下一次轮询产生 State
    mock.set_property(V1_MAC, "target", json!(25)).unwrap();
    mock.set_property(V1_MAC, "indoor", json!(27.5)).unwrap();
    mock.set_property(V1_MAC, "power", json!(false)).unwrap();
    let props = collect_props(&mut rx, Duration::from_secs(1), &["target", "indoor", "on"]).await;
    assert_eq!(props.get("target"), Some(&json!(25)));
    assert_eq!(props.get("indoor"), Some(&json!(27.5)));
    assert_eq!(props.get("on"), Some(&json!(false)));
    // 只是静默改，不应产生任何设备指令
    assert_eq!(mock.received_commands().len(), 2);

    // ---- 校验失败 / 不支持：不触达设备
    let before = mock.received_commands().len();
    for bad in [
        json!(31),
        json!(15),
        json!(24.5),
        json!("warm"),
        json!(true),
        json!(null),
    ] {
        assert!(
            matches!(
                adapter
                    .command(cmd(V1_ID, "target_temp", bad.clone()))
                    .await,
                Err(AdapterError::Invalid(_))
            ),
            "target_temp {bad} should be Invalid"
        );
    }
    for bad in [json!("turbo"), json!(7), json!(-1), json!(true)] {
        assert!(matches!(
            adapter.command(cmd(V1_ID, "mode", bad)).await,
            Err(AdapterError::Invalid(_))
        ));
    }
    for bad in [json!("ultra"), json!(9), json!(true)] {
        assert!(matches!(
            adapter.command(cmd(V1_ID, "fan_speed", bad)).await,
            Err(AdapterError::Invalid(_))
        ));
    }
    for bad in [json!("maybe"), json!(2), json!(null)] {
        assert!(matches!(
            adapter.command(cmd(V1_ID, "power", bad)).await,
            Err(AdapterError::Invalid(_))
        ));
    }
    assert!(matches!(
        adapter.command(cmd(V1_ID, "swing", json!(3))).await,
        Err(AdapterError::Invalid(_))
    ));
    assert!(matches!(
        adapter.command(cmd(V1_ID, "brightness", json!(50))).await,
        Err(AdapterError::Unsupported(_))
    ));
    assert!(matches!(
        adapter
            .command(cmd("gree:ffffffffffff", "power", json!(true)))
            .await,
        Err(AdapterError::Unsupported(_))
    ));
    assert_eq!(
        mock.received_commands().len(),
        before,
        "invalid commands must not reach the device"
    );

    // ---- 幂等命令：目标状态已满足 → Ok 且不发送
    adapter
        .command(cmd(V1_ID, "power", json!(false)))
        .await
        .expect("idempotent power off");
    assert_eq!(
        mock.received_commands().len(),
        before,
        "idempotent command should not be sent"
    );

    // ---- 其余可写能力
    adapter
        .command(cmd(V1_ID, "mode", json!("heat")))
        .await
        .expect("mode heat");
    adapter
        .command(cmd(V1_ID, "fan_speed", json!("mid")))
        .await
        .expect("fan mid");
    adapter
        .command(cmd(V1_ID, "swing", json!(true)))
        .await
        .expect("swing on");
    adapter
        .command(cmd(V1_ID, "target_temp", json!(28)))
        .await
        .expect("target 28");
    let props = collect_props(
        &mut rx,
        Duration::from_secs(1),
        &["mode", "fan", "swing", "target"],
    )
    .await;
    assert_eq!(props.get("mode"), Some(&json!("heat")));
    assert_eq!(props.get("fan"), Some(&json!("mid")));
    assert_eq!(props.get("swing"), Some(&json!(true)));
    assert_eq!(props.get("target"), Some(&json!(28)));
    let pack = mock.state(V1_MAC).expect("mock state");
    assert_eq!(pack.mode(), Some(GreeMode::Heat));
    assert_eq!(pack.fan_speed(), Some(GreeFanSpeed::Medium));
    assert_eq!(pack.vertical_swing(), Some(GreeVerticalSwing::FullSwing));
    assert_eq!(pack.swing(), Some(true));
    assert_eq!(pack.target_temp(), Some(28.0));
    let cmds = mock.received_commands();
    let tail: Vec<(Vec<String>, Vec<Value>)> = cmds[before..]
        .iter()
        .map(|c| (c.opt.clone(), c.p.clone()))
        .collect();
    assert_eq!(
        tail,
        vec![
            (vec!["Mod".to_string()], vec![json!(4)]),
            (vec!["WdSpd".to_string()], vec![json!(3)]),
            (vec!["SwUpDn".to_string()], vec![json!(1)]),
            (vec!["SetTem".to_string()], vec![json!(28)]),
        ]
    );

    // ---- shutdown ≤1s；之后 command → NotConnected
    stop(Running {
        adapter: adapter.clone(),
        rx,
        shutdown,
        handle,
    })
    .await;
    assert!(matches!(
        adapter.command(cmd(V1_ID, "power", json!(true))).await,
        Err(AdapterError::NotConnected(_))
    ));
    mock.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn v2_full_lifecycle_with_auto_encryption() {
    let initial = MockState {
        power: true,
        mode: GreeMode::Heat,
        target_temp: 23,
        fan_speed: GreeFanSpeed::Medium,
        swing: true,
        horizontal_swing: true,
        indoor_temp: 21.5,
        outdoor_temp: Some(-3.0),
        light: false,
        sleep: true,
        turbo: true,
        quiet: false,
    };
    let mock = MockGree::start(vec![MockGreeDevice::new(V2_MAC, GreeEncryption::V2)
        .with_name("主卧空调")
        .with_initial(initial)])
    .await
    .expect("mock start");
    let pack = mock.state(V2_MAC).unwrap();
    assert_eq!(pack.outdoor_temp(), Some(-3.0));
    assert_eq!(
        pack.horizontal_swing(),
        Some(dwell_gree::GreeHorizontalSwing::FullSwing)
    );

    let mut cfg = mock.config().with_poll_interval(Duration::from_millis(120));
    // 让适配器自己判定版本：Auto 先试 V1（被 V2 设备忽略 → 超时），再 V2 成功。
    cfg.devices[0].encryption = GreeEncryption::Auto;
    let adapter = GreeAdapter::connect(cfg)
        .await
        .unwrap()
        .with_request_policy(Duration::from_millis(80), 1);
    let Running {
        adapter,
        mut rx,
        shutdown,
        handle,
    } = launch(adapter).await;

    let (up, _) = wait_for(&mut rx, Duration::from_secs(3), "DeviceUpsert (V2)", |e| {
        matches!(e, AdapterEvent::DeviceUpsert { .. })
    })
    .await;
    let device = expect_upsert(up);
    assert_eq!(device.id, V2_ID);
    assert_eq!(device.name, "主卧空调");
    assert_eq!(device.firmware.as_deref(), Some("MOCK-V2-1.0.0"));
    assert_eq!(device.model.as_deref(), Some("Mock-Gree-V1"));
    assert_eq!(device.properties.get("on"), Some(&json!(true)));
    assert_eq!(device.properties.get("mode"), Some(&json!("heat")));
    assert_eq!(device.properties.get("target"), Some(&json!(23)));
    assert_eq!(device.properties.get("fan"), Some(&json!("mid")));
    assert_eq!(device.properties.get("swing"), Some(&json!(true)));
    assert_eq!(device.properties.get("indoor"), Some(&json!(21.5)));
    let (online, _) = wait_for(&mut rx, Duration::from_secs(2), "Online(true) (V2)", |e| {
        matches!(e, AdapterEvent::Online { online: true, .. })
    })
    .await;
    assert!(matches!(online, AdapterEvent::Online { .. }));

    // command: power off
    adapter
        .command(cmd(V2_ID, "power", json!(false)))
        .await
        .expect("power off");
    let (ev, _) = wait_for(
        &mut rx,
        Duration::from_millis(500),
        "State(on=false)",
        |e| matches!(e, AdapterEvent::State(p) if p.properties.get("on") == Some(&json!(false))),
    )
    .await;
    assert_eq!(expect_state(ev).properties.len(), 1);
    assert_eq!(mock.state(V2_MAC).and_then(|p| p.power()), Some(false));

    // command: target_temp
    adapter
        .command(cmd(V2_ID, "target_temp", json!(19)))
        .await
        .expect("target 19");
    let (_, _) = wait_for(
        &mut rx,
        Duration::from_millis(500),
        "State(target=19)",
        |e| matches!(e, AdapterEvent::State(p) if p.properties.get("target") == Some(&json!(19))),
    )
    .await;
    assert_eq!(mock.state(V2_MAC).and_then(|p| p.target_temp()), Some(19.0));
    let cmds = mock.received_commands();
    assert_eq!(cmds.len(), 2);
    assert_eq!(cmds[0].opt, vec!["Pow"]);
    assert_eq!(cmds[0].p, vec![json!(0)]);
    assert_eq!(cmds[1].opt, vec!["SetTem"]);
    assert_eq!(cmds[1].p, vec![json!(19)]);

    // 外部静默改状态（V2 GCM 链路）→ 轮询产生 State
    mock.set_property(V2_MAC, "mode", json!("dry")).unwrap();
    mock.set_property(V2_MAC, "fan", json!("low")).unwrap();
    mock.set_property(V2_MAC, "swing", json!(false)).unwrap();
    mock.set_property(V2_MAC, "outdoor", json!(12.5)).unwrap();
    let props = collect_props(&mut rx, Duration::from_secs(1), &["mode", "fan", "swing"]).await;
    assert_eq!(props.get("mode"), Some(&json!("dry")));
    assert_eq!(props.get("fan"), Some(&json!("low")));
    assert_eq!(props.get("swing"), Some(&json!(false)));
    assert_eq!(
        mock.state(V2_MAC).and_then(|p| p.outdoor_temp()),
        Some(12.5)
    );

    // push_state 是尽力而为的设备回包模拟：不应报错也不应破坏后续轮询
    assert!(mock.push_state(V2_MAC).is_ok());
    assert!(matches!(
        mock.push_state("ffffffffffff"),
        Err(dwell_gree::GreeError::Unsupported(_))
    ));

    stop(Running {
        adapter,
        rx,
        shutdown,
        handle,
    })
    .await;
    mock.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn auto_encryption_handles_mixed_v1_and_v2_devices() {
    let mock = MockGree::start(vec![
        MockGreeDevice::new("aa0000000001", GreeEncryption::V1).with_name("书房空调"),
        MockGreeDevice::new("bb0000000002", GreeEncryption::V2)
            .with_name("次卧空调")
            .with_initial(MockState {
                power: true,
                mode: GreeMode::Heat,
                target_temp: 28,
                fan_speed: GreeFanSpeed::High,
                swing: true,
                indoor_temp: 20.5,
                ..MockState::default()
            }),
    ])
    .await
    .unwrap();
    let mut cfg = mock.config().with_poll_interval(Duration::from_millis(100));
    assert_eq!(cfg.devices.len(), 2);
    for d in &mut cfg.devices {
        d.encryption = GreeEncryption::Auto;
    }
    let adapter = GreeAdapter::connect(cfg)
        .await
        .unwrap()
        .with_request_policy(Duration::from_millis(70), 1);
    let Running {
        adapter,
        mut rx,
        shutdown,
        handle,
    } = launch(adapter).await;

    let deadline = tokio::time::Instant::now() + Duration::from_secs(4);
    let mut upserts: Map<String, Value> = Map::new();
    let mut online: Vec<String> = Vec::new();
    while upserts.len() < 2 || online.len() < 2 {
        match tokio::time::timeout_at(deadline, rx.recv()).await {
            Ok(Some(AdapterEvent::DeviceUpsert { device })) => {
                upserts.insert(device.id.clone(), serde_json::to_value(&device).unwrap());
            }
            Ok(Some(AdapterEvent::Online { device_id, online: true, .. })) => online.push(device_id),
            Ok(Some(_)) => {}
            other => panic!("timed out waiting for both devices: {other:?}; upserts={upserts:?} online={online:?}"),
        }
    }
    let v1 = upserts.get("gree:aa0000000001").expect("v1 upsert");
    assert_eq!(v1["name"], "书房空调");
    assert_eq!(v1["firmware"], "MOCK-V1-1.0.0");
    assert_eq!(v1["properties"]["on"], json!(false));
    assert_eq!(v1["properties"]["target"], json!(26));
    let v2 = upserts.get("gree:bb0000000002").expect("v2 upsert");
    assert_eq!(v2["name"], "次卧空调");
    assert_eq!(v2["firmware"], "MOCK-V2-1.0.0");
    assert_eq!(v2["properties"]["on"], json!(true));
    assert_eq!(v2["properties"]["mode"], json!("heat"));
    assert_eq!(v2["properties"]["target"], json!(28));
    assert_eq!(v2["properties"]["fan"], json!("high"));
    assert_eq!(v2["properties"]["swing"], json!(true));
    assert_eq!(v2["properties"]["indoor"], json!(20.5));

    // 两台设备都可独立控制
    adapter
        .command(cmd("gree:aa0000000001", "target_temp", json!(18)))
        .await
        .unwrap();
    adapter
        .command(cmd("gree:bb0000000002", "power", json!(false)))
        .await
        .unwrap();
    assert_eq!(
        mock.state("aa0000000001").and_then(|p| p.target_temp()),
        Some(18.0)
    );
    assert_eq!(
        mock.state("bb0000000002").and_then(|p| p.power()),
        Some(false)
    );
    assert_eq!(mock.received_commands().len(), 2);

    stop(Running {
        adapter,
        rx,
        shutdown,
        handle,
    })
    .await;
    mock.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn scan_discovers_mock_devices_and_rejects_noise() {
    let mock = MockGree::start(vec![
        MockGreeDevice::new("aa0000000001", GreeEncryption::V1)
            .with_name("书房空调")
            .with_model("GREE-V1"),
        MockGreeDevice::new("bb0000000002", GreeEncryption::V2)
            .with_name("次卧空调")
            .with_model("GREE-V2"),
    ])
    .await
    .unwrap();

    // 向 mock 注入畸形报文：不应影响其后的 scan。
    let noise = tokio::net::UdpSocket::bind("127.0.0.1:0").await.unwrap();
    for junk in [
        &b"garbage"[..],
        b"{}",
        b"{\"t\":\"pack\"}",
        b"{\"t\":\"pack\",\"pack\":\"@@@\"}",
        b"{\"t\":\"scan\"}extra",
    ] {
        let _ = noise.send_to(junk, mock.addr()).await;
    }
    let _ = noise.send_to(b"{\"t\":\"scan\"}", mock.addr()).await;
    let mut buf = [0u8; 2048];
    let _ = tokio::time::timeout(Duration::from_millis(50), noise.recv_from(&mut buf)).await;
    let _ = noise
        .send_to(
            b"{\"t\":\"pack\",\"tcid\":\"aa0000000001\",\"pack\":\"AAAAAAAAAAAAAAAAAAAAAA==\"}",
            mock.addr(),
        )
        .await;
    tokio::time::sleep(Duration::from_millis(30)).await;

    let found = scan(Duration::from_millis(300), Some(&mock.addr().to_string()))
        .await
        .expect("scan");
    assert_eq!(found.len(), 2);
    let v1 = found
        .iter()
        .find(|d| d.mac == "aa0000000001")
        .expect("v1 discovered");
    assert_eq!(v1.ip, "127.0.0.1");
    assert_eq!(v1.port, mock.port());
    assert_eq!(v1.name, "书房空调");
    assert_eq!(v1.encryption_hint, None);
    let v2 = found
        .iter()
        .find(|d| d.mac == "bb0000000002")
        .expect("v2 discovered");
    assert_eq!(v2.name, "次卧空调");
    assert_eq!(v2.encryption_hint, Some(GreeEncryption::V2));

    // 静默设备 → Timeout，消息提示可能为新固件仅云控
    mock.set_silent(true);
    let err = scan(Duration::from_millis(150), Some(&mock.addr().to_string()))
        .await
        .unwrap_err();
    match err {
        dwell_gree::GreeError::Timeout(msg) => {
            assert!(
                msg.to_lowercase().contains("cloud"),
                "timeout hint should mention cloud-only firmware: {msg}"
            );
        }
        other => panic!("expected Timeout, got {other:?}"),
    }
    mock.set_silent(false);

    // 关闭后的端口无人应答 → Timeout
    let closed_port = mock.port();
    mock.shutdown().await;
    let err = scan(
        Duration::from_millis(150),
        Some(&format!("127.0.0.1:{closed_port}")),
    )
    .await
    .unwrap_err();
    assert!(matches!(err, dwell_gree::GreeError::Timeout(_)));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn timeout_offline_recovery_and_error_mapping() {
    let mock = MockGree::start(vec![MockGreeDevice::new(
        "c0ffee000001",
        GreeEncryption::V1,
    )
    .with_name("餐厅空调")])
    .await
    .unwrap();
    let cfg = mock.config().with_poll_interval(Duration::from_millis(250));
    let adapter = GreeAdapter::connect(cfg)
        .await
        .unwrap()
        .with_request_policy(Duration::from_millis(60), 2);
    let Running {
        adapter,
        mut rx,
        shutdown,
        handle,
    } = launch(adapter).await;

    wait_for(&mut rx, Duration::from_secs(2), "initial Upsert", |e| {
        matches!(e, AdapterEvent::DeviceUpsert { .. })
    })
    .await;
    wait_for(&mut rx, Duration::from_secs(2), "Online(true)", |e| {
        matches!(e, AdapterEvent::Online { online: true, .. })
    })
    .await;

    // 设备“掉线”：不再回应任何报文
    mock.set_silent(true);
    let t0 = Instant::now();
    let res = adapter
        .command(cmd("gree:c0ffee000001", "power", json!(true)))
        .await;
    let elapsed = t0.elapsed();
    assert!(
        matches!(res, Err(AdapterError::Timeout(_))),
        "expected Timeout, got {res:?}"
    );
    // 1 次 + 2 次重试，每次 60ms → 至少 180ms，且远小于 3s
    assert!(
        elapsed >= Duration::from_millis(170),
        "retries should take ~180ms, took {elapsed:?}"
    );
    assert!(
        elapsed < Duration::from_millis(900),
        "timeout mapping must stay well under 3s, took {elapsed:?}"
    );

    // 轮询失败 → Online(false)
    wait_for(&mut rx, Duration::from_secs(2), "Online(false)", |e| {
        matches!(e, AdapterEvent::Online { online: false, .. })
    })
    .await;
    // 离线后 command → Offline（不触达设备）
    assert!(matches!(
        adapter
            .command(cmd("gree:c0ffee000001", "power", json!(true)))
            .await,
        Err(AdapterError::Offline(_))
    ));
    assert!(mock.received_commands().is_empty());
    assert!(
        adapter.health().connected,
        "adapter itself is still running"
    );

    // 设备恢复 → Online(true) + 重新 Upsert；命令恢复可用
    mock.set_silent(false);
    let (ev, seen) = wait_for(
        &mut rx,
        Duration::from_secs(2),
        "Online(true) after recovery",
        |e| matches!(e, AdapterEvent::Online { online: true, .. }),
    )
    .await;
    assert!(matches!(ev, AdapterEvent::Online { .. }));
    assert!(
        seen.iter()
            .any(|e| matches!(e, AdapterEvent::DeviceUpsert { .. })),
        "recovery re-upserts the device"
    );
    adapter
        .command(cmd("gree:c0ffee000001", "power", json!(true)))
        .await
        .expect("command after recovery");
    let props = collect_props(&mut rx, Duration::from_secs(1), &["on"]).await;
    assert_eq!(props.get("on"), Some(&json!(true)));
    assert_eq!(
        mock.state("c0ffee000001").and_then(|p| p.power()),
        Some(true)
    );

    stop(Running {
        adapter,
        rx,
        shutdown,
        handle,
    })
    .await;
    mock.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn wrong_preshared_key_marks_device_offline_without_upsert() {
    let mock = MockGree::start(vec![MockGreeDevice::new(
        "d00d00000001",
        GreeEncryption::V1,
    )])
    .await
    .unwrap();
    let mut cfg = mock.config().with_poll_interval(Duration::from_millis(150));
    cfg.devices[0].key = Some(b"wrongkey12345678".to_vec());
    let adapter = GreeAdapter::connect(cfg)
        .await
        .unwrap()
        .with_request_policy(Duration::from_millis(60), 1);
    let Running {
        adapter,
        mut rx,
        shutdown,
        handle,
    } = launch(adapter).await;

    let (ev, seen) = wait_for(&mut rx, Duration::from_secs(2), "Online(false)", |e| {
        matches!(e, AdapterEvent::Online { online: false, .. })
    })
    .await;
    assert!(matches!(ev, AdapterEvent::Online { online: false, .. }));
    assert!(
        !seen.iter().any(|e| matches!(
            e,
            AdapterEvent::DeviceUpsert { .. } | AdapterEvent::State(_)
        )),
        "wrong key must never produce device state: {seen:?}"
    );
    assert!(mock.received_commands().is_empty());
    assert!(adapter.health().connected);
    stop(Running {
        adapter,
        rx,
        shutdown,
        handle,
    })
    .await;
    mock.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn preshared_key_skips_bind_and_auto_detects_v2() {
    let key = b"0123456789abcdef";
    let mock = MockGree::start(vec![MockGreeDevice::new(V2_MAC, GreeEncryption::V2)
        .with_name("带预置密钥")
        .with_key(key)
        .with_initial(MockState {
            power: true,
            target_temp: 24,
            ..MockState::default()
        })])
    .await
    .unwrap();
    assert_eq!(mock.device_key(V2_MAC).as_deref(), Some(&key[..]));
    let mut cfg = mock.config().with_poll_interval(Duration::from_millis(120));
    cfg.devices[0].key = Some(key.to_vec());
    cfg.devices[0].encryption = GreeEncryption::Auto;
    let adapter = GreeAdapter::connect(cfg)
        .await
        .unwrap()
        .with_request_policy(Duration::from_millis(80), 1);
    let Running {
        adapter,
        mut rx,
        shutdown,
        handle,
    } = launch(adapter).await;

    let (up, _) = wait_for(
        &mut rx,
        Duration::from_secs(3),
        "Upsert with preshared key",
        |e| matches!(e, AdapterEvent::DeviceUpsert { .. }),
    )
    .await;
    let device = expect_upsert(up);
    assert_eq!(device.id, V2_ID);
    assert_eq!(device.properties.get("on"), Some(&json!(true)));
    assert_eq!(device.properties.get("target"), Some(&json!(24)));

    adapter
        .command(cmd(V2_ID, "target_temp", json!(20)))
        .await
        .unwrap();
    let (ev, _) = wait_for(
        &mut rx,
        Duration::from_secs(1),
        "State(target=20)",
        |e| matches!(e, AdapterEvent::State(p) if p.properties.get("target") == Some(&json!(20))),
    )
    .await;
    assert_eq!(expect_state(ev).properties.len(), 1);
    assert_eq!(mock.state(V2_MAC).and_then(|p| p.target_temp()), Some(20.0));
    assert_eq!(mock.received_commands().len(), 1);

    stop(Running {
        adapter,
        rx,
        shutdown,
        handle,
    })
    .await;
    mock.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn malformed_and_hostile_replies_do_not_panic() {
    // 一个“坏设备”：对每个请求轮流回垃圾/截断/非 pack 信封/伪造密文/超大包，然后不再回应。
    let raw = tokio::net::UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let raw_addr = raw.local_addr().unwrap();
    let responder = tokio::spawn(async move {
        let mut buf = vec![0u8; 4096];
        let replies: Vec<Vec<u8>> = vec![
            b"\xff\xfe\x00garbage".to_vec(),
            b"{\"t\":\"pack\",\"pack\":\"!!!notbase64!!!\"}".to_vec(),
            b"{\"t\":\"res\",\"r\":200}".to_vec(),
            b"{\"t\":\"pack\",\"pack\":\"AAAAAAAAAAAAAAAAAAAAAA==\",\"tag\":\"AAAAAAAAAAAAAAAAAAAAAA==\"}".to_vec(),
            vec![b'x'; 6000],
            b"{\"t\":\"pack\",\"pack\":\"".to_vec(),
            b"{\"t\":\"pack\",\"pack\":\"AAAA\",\"tag\":123}".to_vec(),
            b"[]".to_vec(),
        ];
        let mut i = 0usize;
        loop {
            let Ok((_n, peer)) = raw.recv_from(&mut buf).await else {
                break;
            };
            if let Some(reply) = replies.get(i) {
                let _ = raw.send_to(reply, peer).await;
                i += 1;
            }
        }
    });

    let mut device = GreeDeviceConfig::new("e1e2e3e4e5e6", "127.0.0.1", raw_addr.port());
    device.encryption = GreeEncryption::V1;
    device.key = Some(b"0123456789abcdef".to_vec());
    let cfg = GreeConfig::new(vec![device]).with_poll_interval(Duration::from_millis(80));
    let adapter = GreeAdapter::connect(cfg)
        .await
        .unwrap()
        .with_request_policy(Duration::from_millis(60), 1);
    let Running {
        adapter,
        mut rx,
        shutdown,
        handle,
    } = launch(adapter).await;

    let (ev, seen) = wait_for(
        &mut rx,
        Duration::from_secs(3),
        "Online(false) for hostile peer",
        |e| matches!(e, AdapterEvent::Online { online: false, .. }),
    )
    .await;
    assert!(matches!(ev, AdapterEvent::Online { online: false, .. }));
    assert!(!seen.iter().any(|e| matches!(
        e,
        AdapterEvent::DeviceUpsert { .. } | AdapterEvent::State(_)
    )));
    // 再跑几个轮询周期，确认持续收到畸形包也不会 panic
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(adapter.health().connected);
    assert!(matches!(
        adapter
            .command(cmd("gree:e1e2e3e4e5e6", "power", json!(true)))
            .await,
        Err(AdapterError::Offline(_))
    ));

    responder.abort();
    stop(Running {
        adapter,
        rx,
        shutdown,
        handle,
    })
    .await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn empty_config_idles_until_shutdown() {
    let adapter = GreeAdapter::connect(GreeConfig::default()).await.unwrap();
    let Running {
        adapter,
        mut rx,
        shutdown,
        handle,
    } = launch(adapter).await;
    tokio::time::sleep(Duration::from_millis(80)).await;
    assert!(adapter.health().connected);
    assert!(adapter.device_ids().is_empty());
    assert!(rx.try_recv().is_err(), "no events expected without devices");
    assert!(matches!(
        adapter
            .command(cmd("gree:00005e005302", "power", json!(true)))
            .await,
        Err(AdapterError::Unsupported(_))
    ));
    stop(Running {
        adapter,
        rx,
        shutdown,
        handle,
    })
    .await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn already_cancelled_shutdown_exits_immediately() {
    let adapter = GreeAdapter::connect(GreeConfig::default()).await.unwrap();
    let (tx, _rx) = mpsc::channel(8);
    let shutdown = CancellationToken::new();
    shutdown.cancel();
    let res = tokio::time::timeout(Duration::from_millis(500), adapter.run(tx, shutdown)).await;
    assert!(matches!(res, Ok(Ok(()))));
    assert!(!adapter.health().connected);
}
