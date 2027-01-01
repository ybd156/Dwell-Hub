//! 端到端测试：真实 `MideaAdapter` + `MockMidea`（同一套帧格式/握手/加解密）。
//!
//! 注意：这些测试验证的是“按源码移植的实现”与“按同一源码模拟的设备”自洽，
//! **Mock 通过 ≠ 真机验证**。

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use dwell_core::{
    cap, now_ms, prop, Adapter, AdapterError, AdapterEvent, DeviceCommand, DeviceType, Eco,
};
use dwell_midea::mock::{MockMidea, MockMideaDevice};
use dwell_midea::{MideaAdapter, MideaConfig, MideaDeviceConfig, MideaKind, TLS_UNSUPPORTED_MSG};
use serde_json::{json, Value};
use tokio::sync::mpsc;
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;

const AC_ID: &str = "midea:1000000001";
const E2_ID: &str = "midea:2000000002";
const E3_ID: &str = "midea:3000000003";

type EventLog = Arc<Mutex<Vec<AdapterEvent>>>;

struct Harness {
    log: EventLog,
    shutdown: CancellationToken,
    task: JoinHandle<dwell_core::AdapterResult<()>>,
}

fn spawn_run(adapter: Arc<MideaAdapter>) -> Harness {
    let (tx, mut rx) = mpsc::channel::<AdapterEvent>(512);
    let log: EventLog = Arc::new(Mutex::new(Vec::new()));
    let log2 = log.clone();
    tokio::spawn(async move {
        while let Some(ev) = rx.recv().await {
            if let Ok(mut v) = log2.lock() {
                v.push(ev);
            }
        }
    });
    let shutdown = CancellationToken::new();
    let token = shutdown.clone();
    let task = tokio::spawn(async move { adapter.run(tx, token).await });
    Harness {
        log,
        shutdown,
        task,
    }
}

fn snapshot(log: &EventLog) -> Vec<AdapterEvent> {
    log.lock().map(|v| v.clone()).unwrap_or_default()
}

async fn wait_until<F>(log: &EventLog, dur: Duration, pred: F) -> bool
where
    F: Fn(&[AdapterEvent]) -> bool,
{
    let deadline = Instant::now() + dur;
    loop {
        if pred(&snapshot(log)) {
            return true;
        }
        if Instant::now() >= deadline {
            return false;
        }
        tokio::time::sleep(Duration::from_millis(15)).await;
    }
}

fn upserts(evs: &[AdapterEvent]) -> Vec<dwell_core::Device> {
    evs.iter()
        .filter_map(|e| match e {
            AdapterEvent::DeviceUpsert { device } => Some(device.clone()),
            _ => None,
        })
        .collect()
}

fn online_states(evs: &[AdapterEvent], device_id: &str) -> Vec<bool> {
    evs.iter()
        .filter_map(|e| match e {
            AdapterEvent::Online {
                device_id: id,
                online,
                ..
            } if id == device_id => Some(*online),
            _ => None,
        })
        .collect()
}

fn state_patches(evs: &[AdapterEvent], device_id: &str) -> Vec<serde_json::Map<String, Value>> {
    evs.iter()
        .filter_map(|e| match e {
            AdapterEvent::State(p) if p.device_id == device_id => Some(p.properties.clone()),
            _ => None,
        })
        .collect()
}

fn cmd(device_id: &str, capability: &str, value: Value) -> DeviceCommand {
    DeviceCommand {
        msg_id: format!("t-{capability}-{}", now_ms()),
        device_id: device_id.to_string(),
        capability: capability.to_string(),
        value,
        ts: now_ms(),
    }
}

fn short_poll(mut cfg: MideaConfig) -> MideaConfig {
    cfg.poll_interval = Duration::from_millis(200);
    cfg.offline_grace = Duration::from_millis(300);
    cfg
}

fn demo_devices() -> Vec<MockMideaDevice> {
    vec![
        MockMideaDevice {
            id: AC_ID.to_string(),
            kind: MideaKind::Ac,
            name: Some("客厅空调".to_string()),
            model: Some("KFR-35GW".to_string()),
            initial: vec![
                (prop::ON.to_string(), json!(false)),
                (prop::MODE.to_string(), json!("cool")),
                (prop::TARGET.to_string(), json!(24)),
                (prop::FAN.to_string(), json!("auto")),
                (prop::SWING.to_string(), json!("off")),
                (prop::INDOOR.to_string(), json!(27)),
                ("outdoor".to_string(), json!(33)),
            ],
        },
        MockMideaDevice {
            id: E2_ID.to_string(),
            kind: MideaKind::ElectricWaterHeater,
            name: Some("电热水器".to_string()),
            model: Some("F60".to_string()),
            initial: vec![
                (prop::ON.to_string(), json!(true)),
                (prop::TARGET.to_string(), json!(50)),
                (prop::HEATING.to_string(), json!(true)),
                (prop::WATER_TEMP.to_string(), json!(42)),
                (prop::REMAIN_MIN.to_string(), json!(1800)),
                (prop::POWER_W.to_string(), json!(2000)),
            ],
        },
        MockMideaDevice {
            id: E3_ID.to_string(),
            kind: MideaKind::GasWaterHeater,
            name: Some("燃气热水器".to_string()),
            model: Some("JSQ30".to_string()),
            initial: vec![
                (prop::ON.to_string(), json!(true)),
                (prop::TARGET.to_string(), json!(42)),
                (prop::HEATING.to_string(), json!(true)),
                (prop::WATER_TEMP.to_string(), json!(38)),
            ],
        },
    ]
}

async fn shutdown_within(h: Harness, limit: Duration) -> dwell_core::AdapterResult<()> {
    let started = Instant::now();
    h.shutdown.cancel();
    let res = tokio::time::timeout(limit, h.task)
        .await
        .expect("run() 未在 shutdown 时限内返回")
        .expect("run() 任务 panic");
    assert!(
        started.elapsed() <= limit,
        "shutdown 用时 {:?} 超过 {:?}",
        started.elapsed(),
        limit
    );
    res
}

#[test]
fn config_debug_redacts_token_and_key() {
    let cfg = MideaConfig {
        devices: vec![MideaDeviceConfig {
            id: AC_ID.to_string(),
            ip: "192.0.2.50".to_string(),
            port: 6444,
            token: vec![0xAB; 64],
            key: vec![0xCD; 32],
            kind: MideaKind::Ac,
            name: None,
            model: None,
        }],
        home_id: "home-1".to_string(),
        poll_interval: Duration::from_secs(5),
        offline_grace: Duration::from_millis(300),
    };
    let text = format!("{:?}", cfg);
    assert!(text.contains("redacted 64 bytes"), "{text}");
    assert!(text.contains("redacted 32 bytes"), "{text}");
    assert!(
        !text.contains("171"),
        "token 字节不应出现在 Debug 输出: {text}"
    );
    assert!(
        !text.contains("205"),
        "key 字节不应出现在 Debug 输出: {text}"
    );
    assert!(!text.to_lowercase().contains("abab"));
    assert!(!text.to_lowercase().contains("cdcd"));
}

#[test]
fn connect_validates_config() {
    let base = MideaDeviceConfig {
        id: AC_ID.to_string(),
        ip: "127.0.0.1".to_string(),
        port: 6444,
        token: vec![1u8; 64],
        key: vec![2u8; 32],
        kind: MideaKind::Ac,
        name: None,
        model: None,
    };
    let mk = |devices: Vec<MideaDeviceConfig>, poll: Duration| MideaConfig {
        devices,
        home_id: "h".to_string(),
        poll_interval: poll,
        offline_grace: Duration::from_millis(300),
    };
    assert!(MideaAdapter::connect(mk(vec![base.clone()], Duration::from_secs(5))).is_ok());
    // 非法 id
    let mut bad = base.clone();
    bad.id = "midea:xyz".to_string();
    assert!(matches!(
        MideaAdapter::connect(mk(vec![bad], Duration::from_secs(5))),
        Err(AdapterError::Invalid(_))
    ));
    // token/key 长度
    let mut bad = base.clone();
    bad.token = vec![0u8; 32];
    assert!(matches!(
        MideaAdapter::connect(mk(vec![bad], Duration::from_secs(5))),
        Err(AdapterError::Invalid(_))
    ));
    let mut bad = base.clone();
    bad.key = vec![0u8; 16];
    assert!(matches!(
        MideaAdapter::connect(mk(vec![bad], Duration::from_secs(5))),
        Err(AdapterError::Invalid(_))
    ));
    // 重复 id（不同写法解析到同一 applianceId）
    let mut dup = base.clone();
    dup.id = "0x3B9ACA01".to_string();
    assert!(matches!(
        MideaAdapter::connect(mk(vec![base.clone(), dup], Duration::from_secs(5))),
        Err(AdapterError::Invalid(_))
    ));
    // poll_interval 为 0
    assert!(matches!(
        MideaAdapter::connect(mk(vec![base.clone()], Duration::ZERO)),
        Err(AdapterError::Invalid(_))
    ));
    // port 0 / 空 ip
    let mut bad = base.clone();
    bad.port = 0;
    assert!(matches!(
        MideaAdapter::connect(mk(vec![bad], Duration::from_secs(5))),
        Err(AdapterError::Invalid(_))
    ));
    let mut bad = base;
    bad.ip = "  ".to_string();
    assert!(matches!(
        MideaAdapter::connect(mk(vec![bad], Duration::from_secs(5))),
        Err(AdapterError::Invalid(_))
    ));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn ac_e2_e3_connect_upsert_command_poll_report_shutdown() {
    let mock = MockMidea::start(demo_devices());
    let cfg = short_poll(mock.config());
    assert_eq!(cfg.devices.len(), 3);
    assert_eq!(cfg.home_id, "mock-home");
    assert_eq!(cfg.devices[0].id, AC_ID);
    assert_eq!(cfg.devices[0].port, mock.port());
    assert_eq!(cfg.devices[0].kind, MideaKind::Ac);
    assert_eq!(cfg.devices[1].kind, MideaKind::ElectricWaterHeater);
    assert_eq!(cfg.devices[2].kind, MideaKind::GasWaterHeater);

    let adapter = Arc::new(MideaAdapter::connect(cfg).expect("配置合法"));
    assert_eq!(adapter.eco(), Eco::Midea);
    assert_eq!(adapter.device_ids(), vec![AC_ID, E2_ID, E3_ID]);
    let h0 = adapter.health();
    assert!(!h0.connected);
    assert_eq!(h0.eco, Eco::Midea);
    // 未 run：NotConnected
    let err = adapter
        .command(cmd(AC_ID, cap::POWER, json!(true)))
        .await
        .unwrap_err();
    assert!(matches!(err, AdapterError::NotConnected(_)), "{err:?}");
    // 未知设备：NotConnected
    let err = adapter
        .command(cmd("midea:999", cap::POWER, json!(true)))
        .await
        .unwrap_err();
    assert!(matches!(err, AdapterError::NotConnected(_)), "{err:?}");

    let h = spawn_run(adapter.clone());

    // 1. 三台设备都发出 DeviceUpsert（带初始属性）并上线
    let ok = wait_until(&h.log, Duration::from_secs(5), |evs| {
        upserts(evs).len() == 3
            && evs.iter().any(|e| matches!(e, AdapterEvent::Online { device_id, online: true, .. } if device_id == AC_ID))
    })
    .await;
    assert!(
        ok,
        "未在 5s 内收到 3 个 DeviceUpsert: {:?}",
        snapshot(&h.log)
    );

    let evs = snapshot(&h.log);
    let ups = upserts(&evs);
    let ac = ups.iter().find(|d| d.id == AC_ID).expect("AC upsert");
    assert_eq!(ac.name, "客厅空调");
    assert_eq!(ac.model.as_deref(), Some("KFR-35GW"));
    assert_eq!(ac.home_id, "mock-home");
    assert_eq!(ac.eco, Eco::Midea);
    assert_eq!(ac.proto, "msmart-v3");
    assert_eq!(ac.device_type, DeviceType::Ac);
    assert!(ac.online);
    let caps: Vec<&str> = ac.capabilities.iter().map(|s| s.as_str()).collect();
    for c in [
        cap::POWER,
        cap::MODE,
        cap::TARGET_TEMP,
        cap::FAN_SPEED,
        cap::SWING,
    ] {
        assert!(caps.contains(&c), "AC 缺少能力 {c}");
    }
    assert_eq!(ac.properties.get(prop::ON), Some(&json!(false)));
    assert_eq!(ac.properties.get(prop::MODE), Some(&json!("cool")));
    assert_eq!(ac.properties.get(prop::TARGET), Some(&json!(24)));
    assert_eq!(ac.properties.get(prop::FAN), Some(&json!("auto")));
    assert_eq!(ac.properties.get(prop::SWING), Some(&json!("off")));
    assert_eq!(ac.properties.get(prop::INDOOR), Some(&json!(27)));
    assert_eq!(ac.properties.get("outdoor"), Some(&json!(33)));

    let e2 = ups.iter().find(|d| d.id == E2_ID).expect("E2 upsert");
    assert_eq!(e2.device_type, DeviceType::WaterHeater);
    assert_eq!(e2.proto, "msmart-v3");
    assert_eq!(e2.properties.get(prop::ON), Some(&json!(true)));
    assert_eq!(e2.properties.get(prop::TARGET), Some(&json!(50)));
    assert_eq!(e2.properties.get(prop::HEATING), Some(&json!(true)));
    assert_eq!(e2.properties.get(prop::WATER_TEMP), Some(&json!(42)));
    assert_eq!(e2.properties.get(prop::REMAIN_MIN), Some(&json!(1800)));
    assert_eq!(e2.properties.get(prop::POWER_W), Some(&json!(2000)));
    let e2_caps: Vec<&str> = e2.capabilities.iter().map(|s| s.as_str()).collect();
    assert_eq!(e2_caps, vec![cap::POWER, cap::TARGET_TEMP]);

    let e3 = ups.iter().find(|d| d.id == E3_ID).expect("E3 upsert");
    assert_eq!(e3.device_type, DeviceType::WaterHeater);
    assert_eq!(e3.name, "燃气热水器");
    assert_eq!(e3.properties.get(prop::ON), Some(&json!(true)));
    assert_eq!(e3.properties.get(prop::TARGET), Some(&json!(42)));
    assert_eq!(e3.properties.get(prop::HEATING), Some(&json!(true)));
    assert_eq!(e3.properties.get(prop::WATER_TEMP), Some(&json!(38)));

    let hh = adapter.health();
    assert!(hh.connected, "health: {hh:?}");
    assert!(hh.last_seen_at > 0);
    let detail = hh.detail.clone().unwrap_or_default();
    for id in [AC_ID, E2_ID, E3_ID] {
        assert!(
            detail.contains(&format!("{id}: online")),
            "detail: {detail}"
        );
    }

    // 2. 空调控制命令：ack 后 Ok，mock 状态变化，且产生 State patch
    adapter
        .command(cmd(AC_ID, cap::POWER, json!(true)))
        .await
        .expect("power on");
    let st = mock.state(AC_ID).expect("mock state");
    assert_eq!(st.get(prop::ON), Some(&json!(true)));
    let cmds = mock.received_commands();
    assert_eq!(cmds.len(), 1);
    assert_eq!(cmds[0].device_type, 0xAC);
    assert_eq!(cmds[0].message_type, 0x02);
    assert_eq!(cmds[0].body_type, 0x40);
    assert_eq!(cmds[0].changed.get(prop::ON), Some(&json!(true)));
    let ok = wait_until(&h.log, Duration::from_secs(2), |evs| {
        state_patches(evs, AC_ID)
            .iter()
            .any(|p| p.get(prop::ON) == Some(&json!(true)))
    })
    .await;
    assert!(ok, "power on 未产生 State(on=true)");

    adapter
        .command(cmd(AC_ID, cap::MODE, json!("heat")))
        .await
        .expect("mode heat");
    let st = mock.state(AC_ID).unwrap();
    assert_eq!(st.get(prop::MODE), Some(&json!("heat")));
    assert_eq!(st.get(prop::ON), Some(&json!(true)));

    adapter
        .command(cmd(AC_ID, cap::TARGET_TEMP, json!(26.5)))
        .await
        .expect("target 26.5");
    assert_eq!(
        mock.state(AC_ID).unwrap().get(prop::TARGET),
        Some(&json!(26.5))
    );

    adapter
        .command(cmd(AC_ID, cap::FAN_SPEED, json!("high")))
        .await
        .expect("fan high");
    assert_eq!(
        mock.state(AC_ID).unwrap().get(prop::FAN),
        Some(&json!("high"))
    );

    adapter
        .command(cmd(AC_ID, cap::SWING, json!("both")))
        .await
        .expect("swing both");
    let st = mock.state(AC_ID).unwrap();
    assert_eq!(st.get(prop::SWING), Some(&json!("both")));
    assert_eq!(st.get(prop::MODE), Some(&json!("heat")));
    assert_eq!(st.get(prop::TARGET), Some(&json!(26.5)));
    assert_eq!(st.get(prop::FAN), Some(&json!("high")));

    // 3. 非法值 → Invalid；不支持的能力 → Unsupported（均不发往设备）
    let before = mock.received_commands().len();
    for (c, v) in [
        (cap::TARGET_TEMP, json!(15)),
        (cap::TARGET_TEMP, json!(31)),
        (cap::TARGET_TEMP, json!("26")),
        (cap::MODE, json!("turbo")),
        (cap::FAN_SPEED, json!("turbo")),
        (cap::SWING, json!("up")),
        (cap::POWER, json!("on")),
    ] {
        let err = adapter.command(cmd(AC_ID, c, v.clone())).await.unwrap_err();
        assert!(
            matches!(err, AdapterError::Invalid(_)),
            "{c}={v} 应为 Invalid，实际 {err:?}"
        );
    }
    let err = adapter
        .command(cmd(AC_ID, cap::BRIGHTNESS, json!(50)))
        .await
        .unwrap_err();
    assert!(matches!(err, AdapterError::Unsupported(_)), "{err:?}");
    let err = adapter
        .command(cmd(E2_ID, cap::MODE, json!("cool")))
        .await
        .unwrap_err();
    assert!(matches!(err, AdapterError::Unsupported(_)), "{err:?}");
    let err = adapter
        .command(cmd(E2_ID, cap::FAN_SPEED, json!("high")))
        .await
        .unwrap_err();
    assert!(matches!(err, AdapterError::Unsupported(_)), "{err:?}");
    assert_eq!(
        mock.received_commands().len(),
        before,
        "非法/不支持命令不应到达设备"
    );

    // 4. 电热水器 / 燃气热水器控制
    adapter
        .command(cmd(E2_ID, cap::TARGET_TEMP, json!(55)))
        .await
        .expect("E2 target 55");
    assert_eq!(
        mock.state(E2_ID).unwrap().get(prop::TARGET),
        Some(&json!(55))
    );
    let ok = wait_until(&h.log, Duration::from_secs(2), |evs| {
        state_patches(evs, E2_ID)
            .iter()
            .any(|p| p.get(prop::TARGET) == Some(&json!(55)))
    })
    .await;
    assert!(ok, "E2 target 未产生 State");
    let err = adapter
        .command(cmd(E2_ID, cap::TARGET_TEMP, json!(80)))
        .await
        .unwrap_err();
    assert!(matches!(err, AdapterError::Invalid(_)), "{err:?}");
    adapter
        .command(cmd(E2_ID, cap::POWER, json!(false)))
        .await
        .expect("E2 power off");
    assert_eq!(
        mock.state(E2_ID).unwrap().get(prop::ON),
        Some(&json!(false))
    );

    let err = adapter
        .command(cmd(E3_ID, cap::TARGET_TEMP, json!(70)))
        .await
        .unwrap_err();
    assert!(matches!(err, AdapterError::Invalid(_)), "{err:?}");
    adapter
        .command(cmd(E3_ID, cap::TARGET_TEMP, json!(45)))
        .await
        .expect("E3 target 45");
    assert_eq!(
        mock.state(E3_ID).unwrap().get(prop::TARGET),
        Some(&json!(45))
    );
    adapter
        .command(cmd(E3_ID, cap::POWER, json!(false)))
        .await
        .expect("E3 power off");
    assert_eq!(
        mock.state(E3_ID).unwrap().get(prop::ON),
        Some(&json!(false))
    );
    adapter
        .command(cmd(E3_ID, cap::POWER, json!(true)))
        .await
        .expect("E3 power on");
    assert_eq!(mock.state(E3_ID).unwrap().get(prop::ON), Some(&json!(true)));

    // 5. 设备主动上报（unsolicited）→ 立即 State，不等轮询
    let t0 = Instant::now();
    mock.push_property(AC_ID, prop::INDOOR, json!(25))
        .expect("push indoor");
    let ok = wait_until(&h.log, Duration::from_millis(800), |evs| {
        state_patches(evs, AC_ID)
            .iter()
            .any(|p| p.get(prop::INDOOR) == Some(&json!(25)))
    })
    .await;
    assert!(ok, "AC 主动上报 indoor 未产生 State");
    assert!(
        t0.elapsed() < Duration::from_millis(800),
        "上报延迟过高: {:?}",
        t0.elapsed()
    );

    mock.push_property(E2_ID, prop::WATER_TEMP, json!(46))
        .expect("push water_temp");
    let ok = wait_until(&h.log, Duration::from_millis(800), |evs| {
        state_patches(evs, E2_ID)
            .iter()
            .any(|p| p.get(prop::WATER_TEMP) == Some(&json!(46)))
    })
    .await;
    assert!(ok, "E2 主动上报 water_temp 未产生 State");
    assert_eq!(
        mock.state(E2_ID).unwrap().get(prop::WATER_TEMP),
        Some(&json!(46))
    );

    mock.push_property(E3_ID, prop::HEATING, json!(false))
        .expect("push heating");
    let ok = wait_until(&h.log, Duration::from_millis(800), |evs| {
        state_patches(evs, E3_ID)
            .iter()
            .any(|p| p.get(prop::HEATING) == Some(&json!(false)))
    })
    .await;
    assert!(ok, "E3 主动上报 heating 未产生 State");

    // push_report 不改状态：若当前状态已被客户端同步，则不应产生 State
    let before_count = state_patches(&snapshot(&h.log), AC_ID).len();
    mock.push_report(AC_ID).expect("push report");
    tokio::time::sleep(Duration::from_millis(120)).await;
    assert_eq!(
        state_patches(&snapshot(&h.log), AC_ID).len(),
        before_count,
        "状态未变化时上报不应产生 State"
    );

    // 6. 静默改（set_raw_property）→ 下一次轮询产生 State，且 patch 只含变化键
    mock.set_raw_property(AC_ID, prop::TARGET, json!(22))
        .expect("raw target");
    let ok = wait_until(&h.log, Duration::from_secs(2), |evs| {
        state_patches(evs, AC_ID)
            .iter()
            .any(|p| p.get(prop::TARGET) == Some(&json!(22)))
    })
    .await;
    assert!(ok, "轮询未同步 set_raw_property 的变化");
    let patches = state_patches(&snapshot(&h.log), AC_ID);
    let last = patches.last().expect("patch");
    assert_eq!(last.len(), 1, "增量 patch 只应包含变化键: {last:?}");
    assert_eq!(last.get(prop::TARGET), Some(&json!(22)));

    mock.set_raw_property(E2_ID, prop::REMAIN_MIN, json!(600))
        .expect("raw remain");
    let ok = wait_until(&h.log, Duration::from_secs(2), |evs| {
        state_patches(evs, E2_ID)
            .iter()
            .any(|p| p.get(prop::REMAIN_MIN) == Some(&json!(600)))
    })
    .await;
    assert!(ok, "E2 轮询未同步 remain_min");

    // 7. 属性不变时轮询不发 State
    let total_before = snapshot(&h.log)
        .iter()
        .filter(|e| matches!(e, AdapterEvent::State(_)))
        .count();
    tokio::time::sleep(Duration::from_millis(700)).await; // 约 3 个轮询周期
    let total_after = snapshot(&h.log)
        .iter()
        .filter(|e| matches!(e, AdapterEvent::State(_)))
        .count();
    assert_eq!(total_after, total_before, "状态未变化时轮询不应发 State");

    // 8. shutdown ≤1s 返回 Ok(())
    let res = shutdown_within(h, Duration::from_secs(1)).await;
    assert!(res.is_ok(), "shutdown 结果: {res:?}");
    let hh = adapter.health();
    assert!(!hh.connected, "shutdown 后 health 应为未连接: {hh:?}");
    mock.shutdown();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn auth_failure_wrong_key_or_token_is_reported_not_panicked() {
    let mock = MockMidea::start(vec![
        MockMideaDevice::ac("4100000001").with_name("正常设备"),
        MockMideaDevice::ac("4100000002"),
        MockMideaDevice::ac("4100000003"),
    ]);
    let mut cfg = short_poll(mock.config());
    let good = "midea:4100000001";
    let bad_key = "midea:4100000002";
    let bad_token = "midea:4100000003";
    // 错误 key：设备用正确 key 加密握手响应，客户端用错误 key 解密 → 签名不匹配
    cfg.devices[1].key[0] ^= 0xFF;
    // 错误 token：设备查不到 token → 明文 ERROR
    cfg.devices[2].token[0] ^= 0xFF;
    let adapter = Arc::new(MideaAdapter::connect(cfg).expect("配置合法"));
    let mut h = spawn_run(adapter.clone());

    // 正常设备上线
    let ok = wait_until(&h.log, Duration::from_secs(5), |evs| {
        upserts(evs).iter().any(|d| d.id == good) && online_states(evs, good).contains(&true)
    })
    .await;
    assert!(ok, "正常设备未上线: {:?}", snapshot(&h.log));

    // 两台错误凭据设备进入 auth_failed，不产生 Upsert
    let ok = wait_until(&h.log, Duration::from_secs(5), |_| {
        let d = adapter.health().detail.unwrap_or_default();
        d.contains(&format!("{bad_key}: auth_failed"))
            && d.contains(&format!("{bad_token}: auth_failed"))
    })
    .await;
    let detail = adapter.health().detail.clone().unwrap_or_default();
    assert!(ok, "health 未体现鉴权失败: {detail}");

    let evs = snapshot(&h.log);
    let ups = upserts(&evs);
    assert_eq!(ups.len(), 1, "只有正常设备应 Upsert: {ups:?}");
    assert!(online_states(&evs, bad_key).is_empty());
    assert!(online_states(&evs, bad_token).is_empty());
    assert!(adapter.health().connected, "正常设备仍在线");

    // 命令映射：错误凭据设备 → Auth；正常设备 → Ok
    let err = adapter
        .command(cmd(bad_key, cap::POWER, json!(true)))
        .await
        .unwrap_err();
    assert!(matches!(err, AdapterError::Auth(_)), "{err:?}");
    let err = adapter
        .command(cmd(bad_token, cap::POWER, json!(true)))
        .await
        .unwrap_err();
    assert!(matches!(err, AdapterError::Auth(_)), "{err:?}");
    adapter
        .command(cmd(good, cap::POWER, json!(true)))
        .await
        .expect("正常设备可控");
    assert_eq!(mock.state(good).unwrap().get(prop::ON), Some(&json!(true)));

    // 鉴权失败设备不重试（不会持续冲击设备）：命令记录里没有它们的 SET
    let cmds = mock.received_commands();
    assert!(
        cmds.iter().all(|c| c.device_id == good),
        "鉴权失败设备不应发送控制帧"
    );

    // run 仍在运行（单台鉴权失败不拖垮其他设备）
    let alive = tokio::time::timeout(Duration::from_millis(250), &mut h.task).await;
    assert!(alive.is_err(), "run() 不应因单台鉴权失败而退出");

    let res = shutdown_within(h, Duration::from_secs(1)).await;
    assert!(res.is_ok());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn offline_reconnect_kick_and_command_mapping() {
    let mock = MockMidea::start(vec![MockMideaDevice::ac("5100000001").with_name("空调")]);
    let cfg = short_poll(mock.config());
    let id = "midea:5100000001";
    let adapter = Arc::new(MideaAdapter::connect(cfg).expect("配置合法"));
    let h = spawn_run(adapter.clone());

    let ok = wait_until(&h.log, Duration::from_secs(5), |evs| {
        online_states(evs, id).contains(&true) && !upserts(evs).is_empty()
    })
    .await;
    assert!(ok, "首次上线失败: {:?}", snapshot(&h.log));
    assert_eq!(online_states(&snapshot(&h.log), id), vec![true]);

    // 设备离线（拒绝新连接 + 断开现有连接）
    mock.set_offline(true);
    let ok = wait_until(&h.log, Duration::from_secs(3), |evs| {
        online_states(evs, id).last() == Some(&false)
    })
    .await;
    assert!(
        ok,
        "离线后未发 Online(false): {:?}",
        online_states(&snapshot(&h.log), id)
    );
    let hh = adapter.health();
    assert!(!hh.connected);
    assert!(
        hh.detail.clone().unwrap_or_default().contains("offline"),
        "{hh:?}"
    );
    let err = adapter
        .command(cmd(id, cap::POWER, json!(true)))
        .await
        .unwrap_err();
    assert!(
        matches!(err, AdapterError::Offline(_)),
        "离线命令应返回 Offline，实际 {err:?}"
    );

    // 设备恢复 → 指数退避重连后再次上线
    mock.set_offline(false);
    let ok = wait_until(&h.log, Duration::from_secs(6), |evs| {
        online_states(evs, id).iter().filter(|x| **x).count() >= 2
    })
    .await;
    assert!(
        ok,
        "设备恢复后未重连上线: {:?}",
        online_states(&snapshot(&h.log), id)
    );
    let seq = online_states(&snapshot(&h.log), id);
    assert_eq!(seq, vec![true, false, true], "Online 事件序列: {seq:?}");
    adapter
        .command(cmd(id, cap::POWER, json!(true)))
        .await
        .expect("重连后可控制");
    assert_eq!(mock.state(id).unwrap().get(prop::ON), Some(&json!(true)));

    // 被同网其他客户端“踢下线”（美的设备只允许单连接）：断开后应自动重连并恢复控制
    mock.disconnect_all();
    let ok = wait_until(&h.log, Duration::from_secs(6), |evs| {
        online_states(evs, id).iter().filter(|x| **x).count() >= 3
    })
    .await;
    assert!(
        ok,
        "被踢后未自动重连: {:?}",
        online_states(&snapshot(&h.log), id)
    );
    let seq = online_states(&snapshot(&h.log), id);
    assert_eq!(
        seq,
        vec![true, false, true, false, true],
        "Online 事件序列: {seq:?}"
    );
    adapter
        .command(cmd(id, cap::POWER, json!(false)))
        .await
        .expect("被踢重连后可控制");
    assert_eq!(mock.state(id).unwrap().get(prop::ON), Some(&json!(false)));
    assert_eq!(mock.received_commands().len(), 2);

    let res = shutdown_within(h, Duration::from_secs(1)).await;
    assert!(res.is_ok());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn command_timeout_when_device_does_not_ack() {
    let mock = MockMidea::start(vec![MockMideaDevice::ac("6100000001")]);
    let cfg = short_poll(mock.config());
    let id = "midea:6100000001";
    let adapter = Arc::new(MideaAdapter::connect(cfg).expect("配置合法"));
    let h = spawn_run(adapter.clone());
    let ok = wait_until(&h.log, Duration::from_secs(5), |evs| {
        online_states(evs, id).contains(&true)
    })
    .await;
    assert!(ok, "未上线");

    // 设备收到 SET 但不执行、不回复 → Timeout
    mock.set_mute_commands(true);
    let t0 = Instant::now();
    let err = adapter
        .command(cmd(id, cap::POWER, json!(true)))
        .await
        .unwrap_err();
    assert!(
        matches!(err, AdapterError::Timeout(_)),
        "应映射为 Timeout，实际 {err:?}"
    );
    assert!(
        t0.elapsed() >= Duration::from_secs(2),
        "超时过快: {:?}",
        t0.elapsed()
    );
    assert!(
        t0.elapsed() < Duration::from_secs(4),
        "超时过慢: {:?}",
        t0.elapsed()
    );
    assert_eq!(mock.state(id).unwrap().get(prop::ON), Some(&json!(false)));
    assert!(mock.received_commands().is_empty(), "静默命令不应生效");
    // 连接仍在线（查询/心跳仍被响应）
    assert!(adapter.health().connected);

    // 恢复响应后命令成功
    mock.set_mute_commands(false);
    adapter
        .command(cmd(id, cap::POWER, json!(true)))
        .await
        .expect("恢复后命令成功");
    assert_eq!(mock.state(id).unwrap().get(prop::ON), Some(&json!(true)));

    let res = shutdown_within(h, Duration::from_secs(1)).await;
    assert!(res.is_ok());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn unreachable_device_is_offline_and_recovers_when_mock_appears() {
    // 先占一个端口再释放，保证该端口当前无人监听（连接被拒绝）
    let port = {
        let l = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
        l.local_addr().expect("addr").port()
    };
    let id = "midea:7100000001";
    let cfg = MideaConfig {
        devices: vec![MideaDeviceConfig {
            id: id.to_string(),
            ip: "127.0.0.1".to_string(),
            port,
            token: vec![7u8; 64],
            key: vec![9u8; 32],
            kind: MideaKind::Ac,
            name: None,
            model: None,
        }],
        home_id: "home".to_string(),
        poll_interval: Duration::from_millis(200),
        offline_grace: Duration::from_millis(300),
    };
    let adapter = Arc::new(MideaAdapter::connect(cfg).expect("配置合法"));
    let h = spawn_run(adapter.clone());
    let ok = wait_until(&h.log, Duration::from_secs(3), |_| {
        let d = adapter.health().detail.unwrap_or_default();
        d.contains("offline") && d.contains("TCP 连接")
    })
    .await;
    assert!(ok, "连接被拒绝时应为 offline: {:?}", adapter.health());
    let err = adapter
        .command(cmd(id, cap::POWER, json!(true)))
        .await
        .unwrap_err();
    assert!(matches!(err, AdapterError::Offline(_)), "{err:?}");
    assert!(upserts(&snapshot(&h.log)).is_empty());
    let res = shutdown_within(h, Duration::from_secs(1)).await;
    assert!(res.is_ok());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn tls_5a5a_device_is_unsupported_and_cloud_only() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind");
    let port = listener.local_addr().expect("addr").port();
    let server = tokio::spawn(async move {
        while let Ok((mut stream, _)) = listener.accept().await {
            tokio::spawn(async move {
                use tokio::io::{AsyncReadExt, AsyncWriteExt};
                // 新固件（udp_version>=4）设备以 5a5a 帧应答，而不是 8370。
                let banner = [0x5Au8, 0x5A, 0x01, 0x11, 0x48, 0x00, 0x92, 0x00];
                let _ = stream.write_all(&banner).await;
                let mut buf = [0u8; 64];
                let _ = stream.read(&mut buf).await;
                tokio::time::sleep(Duration::from_secs(5)).await;
            });
        }
    });
    let id = "midea:8100000001";
    let cfg = MideaConfig {
        devices: vec![MideaDeviceConfig {
            id: id.to_string(),
            ip: "127.0.0.1".to_string(),
            port,
            token: vec![1u8; 64],
            key: vec![2u8; 32],
            kind: MideaKind::Ac,
            name: Some("新款空调".to_string()),
            model: None,
        }],
        home_id: "home".to_string(),
        poll_interval: Duration::from_millis(200),
        offline_grace: Duration::from_millis(300),
    };
    let adapter = Arc::new(MideaAdapter::connect(cfg).expect("配置合法"));
    let mut h = spawn_run(adapter.clone());
    let ok = wait_until(&h.log, Duration::from_secs(3), |_| {
        let hh = adapter.health();
        let d = hh.detail.unwrap_or_default();
        !hh.connected && d.contains("unsupported") && d.contains("该机型仅支持云端控制")
    })
    .await;
    let hh = adapter.health();
    assert!(ok, "未识别为 TLS 新固件: {hh:?}");
    assert!(hh.detail.unwrap_or_default().contains(TLS_UNSUPPORTED_MSG));

    let err = adapter
        .command(cmd(id, cap::POWER, json!(true)))
        .await
        .unwrap_err();
    match err {
        AdapterError::Unsupported(msg) => assert!(msg.contains("该机型仅支持云端控制"), "{msg}"),
        other => panic!("应为 Unsupported，实际 {other:?}"),
    }
    let evs = snapshot(&h.log);
    assert!(upserts(&evs).is_empty(), "TLS 设备不应被 Upsert");
    assert!(online_states(&evs, id).is_empty());
    // 不重试、不绕过：run 保持运行直到 shutdown
    let alive = tokio::time::timeout(Duration::from_millis(300), &mut h.task).await;
    assert!(alive.is_err(), "run() 不应退出");
    let res = shutdown_within(h, Duration::from_secs(1)).await;
    assert!(res.is_ok());
    server.abort();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn malformed_handshake_response_does_not_panic() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind");
    let port = listener.local_addr().expect("addr").port();
    let server = tokio::spawn(async move {
        while let Ok((mut stream, _)) = listener.accept().await {
            tokio::spawn(async move {
                use tokio::io::{AsyncReadExt, AsyncWriteExt};
                let mut buf = [0u8; 128];
                let _ = stream.read(&mut buf).await;
                // 伪造一个非法的 8370 握手响应：声明 0x20 长度但实际载荷不合法
                let junk = [0x83u8, 0x70, 0x00, 0x20, 0x20, 0x01, 0x00, 0x00];
                let _ = stream.write_all(&junk).await;
                let _ = stream.write_all(&[0xEEu8; 40]).await;
                tokio::time::sleep(Duration::from_millis(200)).await;
            });
        }
    });
    let id = "midea:8200000001";
    let cfg = MideaConfig {
        devices: vec![MideaDeviceConfig {
            id: id.to_string(),
            ip: "127.0.0.1".to_string(),
            port,
            token: vec![1u8; 64],
            key: vec![2u8; 32],
            kind: MideaKind::Ac,
            name: None,
            model: None,
        }],
        home_id: "home".to_string(),
        poll_interval: Duration::from_millis(200),
        offline_grace: Duration::from_millis(300),
    };
    let adapter = Arc::new(MideaAdapter::connect(cfg).expect("配置合法"));
    let mut h = spawn_run(adapter.clone());
    // 畸形握手响应 → 判为断开/离线并重试，不 panic、不 Upsert
    let ok = wait_until(&h.log, Duration::from_secs(3), |_| {
        let d = adapter.health().detail.unwrap_or_default();
        d.contains("offline")
    })
    .await;
    assert!(ok, "畸形握手响应后应进入 offline: {:?}", adapter.health());
    let evs = snapshot(&h.log);
    assert!(upserts(&evs).is_empty());
    assert!(online_states(&evs, id).is_empty());
    // 连接级错误不会让设备任务退出；仍会继续重试（200ms 后服务端已关闭连接）
    let alive = tokio::time::timeout(Duration::from_millis(400), &mut h.task).await;
    assert!(alive.is_err(), "run() 不应因畸形帧退出");
    let res = shutdown_within(h, Duration::from_secs(1)).await;
    assert!(res.is_ok());
    server.abort();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn empty_config_runs_until_shutdown() {
    let adapter = Arc::new(
        MideaAdapter::connect(MideaConfig {
            devices: Vec::new(),
            home_id: "home".to_string(),
            poll_interval: Duration::from_secs(5),
            offline_grace: Duration::from_millis(300),
        })
        .expect("空配置合法"),
    );
    let h = spawn_run(adapter.clone());
    assert!(!adapter.health().connected);
    assert_eq!(adapter.health().detail.as_deref(), Some("未配置设备"));
    let res = shutdown_within(h, Duration::from_secs(1)).await;
    assert!(res.is_ok());
}
