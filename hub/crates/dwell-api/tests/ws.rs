//! WebSocket 集成测试：连真实 127.0.0.1 端口（tokio-tungstenite 客户端）。

mod common;

use std::time::Duration;

use common::*;
use futures_util::{SinkExt, StreamExt};
use dwell_core::model::{cap, prop, Ack};
use dwell_core::registry::RegistryEvent;
use serde_json::json;
use tokio::time::timeout;
use tokio_tungstenite::tungstenite::Message;

#[tokio::test]
async fn ws_sends_snapshot_frame_first() {
    let fake = FakeBackend::new();
    fake.add_device(lamp());
    fake.add_device(ac());
    let server = TestServer::start(fake.clone()).await;

    let mut ws = ws_connect(server.addr).await;
    let frame = next_json(&mut ws).await;
    assert_eq!(frame["type"], "snapshot");
    let snap = &frame["snapshot"];
    assert_eq!(snap["home"]["name"], "我的家");
    let ids: Vec<&str> = snap["devices"]
        .as_array()
        .expect("devices array")
        .iter()
        .filter_map(|d| d["id"].as_str())
        .collect();
    assert_eq!(ids, vec!["gree:ac-01", "mijia:lamp"]);
    assert_eq!(snap["seq"], fake.registry.snapshot().seq);
    assert!(snap["server_time"].is_i64());

    ws.close(None).await.expect("close ws");
    server.stop().await.expect("server stops");
}

#[tokio::test]
async fn ws_forwards_each_registry_event_verbatim() {
    let fake = FakeBackend::new();
    fake.add_device(lamp());
    let server = TestServer::start(fake.clone()).await;
    let mut ws = ws_connect(server.addr).await;
    let hello = next_json(&mut ws).await;
    assert_eq!(hello["type"], "snapshot");

    // 1) upsert → device_upserted
    let new_plug = plug();
    assert!(fake.registry.upsert_device(new_plug.clone()));
    let expected = RegistryEvent::DeviceUpserted {
        device: new_plug.clone(),
        seq: fake.registry.seq(),
    };
    let frame = next_json(&mut ws).await;
    assert_eq!(frame, serde_json::to_value(&expected).expect("event json"));
    assert_eq!(frame["type"], "device_upserted");
    assert_eq!(frame["device"]["id"], "mijia:plug-9");

    // 2) patch → state_changed
    let patch = dwell_core::model::PropertyPatch::new("mijia:lamp", 1_700_000_000_100)
        .set(prop::ON, json!(true));
    let seq = fake
        .registry
        .apply_patch(patch.clone())
        .expect("patch applied");
    let expected = RegistryEvent::StateChanged { patch, seq };
    let frame = next_json(&mut ws).await;
    assert_eq!(frame, serde_json::to_value(&expected).expect("event json"));
    assert_eq!(frame["type"], "state_changed");
    assert_eq!(frame["patch"]["properties"]["on"], true);

    // 3) online → online_changed
    assert!(fake
        .registry
        .set_online("mijia:lamp", false, 1_700_000_000_200));
    let expected = RegistryEvent::OnlineChanged {
        device_id: "mijia:lamp".into(),
        online: false,
        ts: 1_700_000_000_200,
        seq: fake.registry.seq(),
    };
    let frame = next_json(&mut ws).await;
    assert_eq!(frame, serde_json::to_value(&expected).expect("event json"));
    assert_eq!(frame["type"], "online_changed");
    assert_eq!(frame["online"], false);

    // 4) ack → command_ack
    let cmd = dwell_core::model::DeviceCommand {
        msg_id: "c-ws-1".into(),
        device_id: "mijia:lamp".into(),
        capability: cap::POWER.into(),
        value: json!(true),
        ts: 1_700_000_000_300,
    };
    let ack = Ack::ok(&cmd, 1_700_000_000_301);
    fake.registry.publish_ack(ack.clone());
    let frame = next_json(&mut ws).await;
    assert_eq!(
        frame,
        serde_json::to_value(RegistryEvent::CommandAck { ack }).expect("event json")
    );
    assert_eq!(frame["type"], "command_ack");
    assert_eq!(frame["ack"]["msg_id"], "c-ws-1");
    assert_eq!(frame["ack"]["ok"], true);

    // 5) remove → device_removed
    assert!(fake.registry.remove_device("mijia:lamp").is_some());
    let expected = RegistryEvent::DeviceRemoved {
        device_id: "mijia:lamp".into(),
        seq: fake.registry.seq(),
    };
    let frame = next_json(&mut ws).await;
    assert_eq!(frame, serde_json::to_value(&expected).expect("event json"));
    assert_eq!(frame["type"], "device_removed");

    ws.close(None).await.expect("close ws");
    server.stop().await.expect("server stops");
}

#[tokio::test]
async fn ws_ping_gets_pong_and_other_text_is_ignored() {
    let fake = FakeBackend::new();
    let server = TestServer::start(fake.clone()).await;
    let mut ws = ws_connect(server.addr).await;
    assert_eq!(next_json(&mut ws).await["type"], "snapshot");

    send_text(&mut ws, "ping").await;
    assert_eq!(next_text(&mut ws).await, "pong");

    // 其他文本、二进制帧都被忽略，不产生任何回复。
    send_text(&mut ws, "PING").await;
    send_text(&mut ws, "hello").await;
    send_text(&mut ws, r#"{"type":"subscribe"}"#).await;
    ws.send(Message::Binary(vec![1, 2, 3].into()))
        .await
        .expect("send binary");
    let quiet = timeout(Duration::from_millis(150), ws.next()).await;
    assert!(
        quiet.is_err(),
        "server must ignore non-ping client frames, got {quiet:?}"
    );

    // 连接仍可用：再次 ping 与事件转发都正常。
    send_text(&mut ws, "ping").await;
    assert_eq!(next_text(&mut ws).await, "pong");

    fake.add_device(plug());
    let frame = next_json(&mut ws).await;
    assert_eq!(frame["type"], "device_upserted");
    assert_eq!(frame["device"]["id"], "mijia:plug-9");

    ws.close(None).await.expect("close ws");
    server.stop().await.expect("server stops");
}

#[tokio::test(flavor = "current_thread")]
async fn ws_lag_triggers_resync_and_then_keeps_streaming() {
    // broadcast 最小容量 16；一次同步突发 40 条事件必然溢出。
    let fake = FakeBackend::with_capacity(16);
    fake.add_device(lamp());
    let server = TestServer::start(fake.clone()).await;
    let mut ws = ws_connect(server.addr).await;
    assert_eq!(next_json(&mut ws).await["type"], "snapshot");

    // 不 await 的同步突发：服务端任务在此期间得不到调度，广播缓冲区溢出。
    for i in 1..=40 {
        let patch = dwell_core::model::PropertyPatch::new("mijia:lamp", i).set("n", json!(i));
        assert!(fake.registry.apply_patch(patch).is_some());
    }

    let frame = next_json(&mut ws).await;
    assert_eq!(frame["type"], "resync");
    assert_eq!(
        frame["skipped"], 24,
        "40 events sent, 16 buffered → 24 skipped: {frame}"
    );

    // 溢出后仍保留最新的 16 条事件（patch 25..=40）。
    for i in 25..=40 {
        let frame = next_json(&mut ws).await;
        assert_eq!(frame["type"], "state_changed", "event {i}");
        assert_eq!(frame["patch"]["properties"]["n"], json!(i));
    }

    // resync 之后连接继续实时推送新事件。
    let patch = dwell_core::model::PropertyPatch::new("mijia:lamp", 41).set("n", json!(41));
    fake.registry.apply_patch(patch).expect("patch");
    let frame = next_json(&mut ws).await;
    assert_eq!(frame["type"], "state_changed");
    assert_eq!(frame["patch"]["properties"]["n"], json!(41));

    ws.close(None).await.expect("close ws");
    server.stop().await.expect("server stops");
}

#[tokio::test]
async fn ws_multiple_clients_receive_snapshots_and_live_events() {
    let fake = FakeBackend::new();
    fake.add_device(lamp());
    let server = TestServer::start(fake.clone()).await;

    let mut ws_a = ws_connect(server.addr).await;
    let mut ws_b = ws_connect(server.addr).await;
    for ws in [&mut ws_a, &mut ws_b] {
        let hello = next_json(ws).await;
        assert_eq!(hello["type"], "snapshot");
        assert_eq!(
            hello["snapshot"]["devices"].as_array().map(Vec::len),
            Some(1)
        );
        assert_eq!(hello["snapshot"]["devices"][0]["id"], "mijia:lamp");
    }
    assert_eq!(server.metrics.ws_active(), 2);
    assert_eq!(server.metrics.ws_total(), 2);

    fake.registry.upsert_device(plug());
    for ws in [&mut ws_a, &mut ws_b] {
        let frame = next_json(ws).await;
        assert_eq!(frame["type"], "device_upserted");
        assert_eq!(frame["device"]["id"], "mijia:plug-9");
    }

    let patch = dwell_core::model::PropertyPatch::new("mijia:lamp", 7).set(prop::BRI, json!(80));
    fake.registry.apply_patch(patch).expect("patch");
    for ws in [&mut ws_a, &mut ws_b] {
        let frame = next_json(ws).await;
        assert_eq!(frame["type"], "state_changed");
        assert_eq!(frame["patch"]["properties"]["bri"], json!(80));
    }

    // A 主动关闭后，B 仍持续收到事件。
    ws_a.close(None).await.expect("close a");
    drop(ws_a);
    assert!(
        wait_until(Duration::from_secs(1), || server.metrics.ws_active() == 1).await,
        "closed client task should exit promptly, active={}",
        server.metrics.ws_active()
    );
    assert_eq!(server.metrics.ws_total(), 2);

    fake.registry.set_online("mijia:lamp", false, 99);
    let frame = next_json(&mut ws_b).await;
    assert_eq!(frame["type"], "online_changed");
    assert_eq!(frame["device_id"], "mijia:lamp");

    ws_b.close(None).await.expect("close b");
    drop(ws_b);
    server.stop().await.expect("server stops");
}

#[tokio::test]
async fn ws_disconnect_cleans_up_server_task_without_leak() {
    let fake = FakeBackend::new();
    let server = TestServer::start(fake.clone()).await;
    assert_eq!(server.metrics.ws_active(), 0);
    assert_eq!(server.metrics.ws_total(), 0);

    // 1) 正常 Close 握手。
    let mut ws = ws_connect(server.addr).await;
    assert_eq!(next_json(&mut ws).await["type"], "snapshot");
    assert!(wait_until(Duration::from_secs(1), || server.metrics.ws_active() == 1).await);
    ws.close(None).await.expect("close ws");
    drop(ws);
    assert!(
        wait_until(Duration::from_secs(1), || server.metrics.ws_active() == 0).await,
        "server task should exit after Close frame, active={}",
        server.metrics.ws_active()
    );

    // 2) 直接丢弃 TCP 连接（不发 Close 帧）同样能清理。
    let ws = ws_connect(server.addr).await;
    let mut ws = ws;
    assert_eq!(next_json(&mut ws).await["type"], "snapshot");
    assert!(wait_until(Duration::from_secs(1), || server.metrics.ws_active() == 1).await);
    drop(ws);
    assert!(
        wait_until(Duration::from_secs(1), || server.metrics.ws_active() == 0).await,
        "server task should exit after abrupt disconnect, active={}",
        server.metrics.ws_active()
    );

    // 3) 连续多轮连接/断开后计数回到 0，总数累计正确。
    for _ in 0..5 {
        let mut ws = ws_connect(server.addr).await;
        assert_eq!(next_json(&mut ws).await["type"], "snapshot");
        ws.close(None).await.expect("close ws");
        drop(ws);
    }
    assert!(wait_until(Duration::from_secs(1), || server.metrics.ws_active() == 0).await);
    assert_eq!(server.metrics.ws_total(), 7);
    assert_eq!(server.metrics.ws_active(), 0);

    server.stop().await.expect("server stops");
}

#[tokio::test]
async fn ws_slow_client_does_not_block_other_clients() {
    // A 连接后不读任何帧；B 正常读取。突发事件把 A 的发送缓冲/广播缓冲打满后，
    // B 仍应按时收到最新事件（A 最多收到 resync 或滞后的事件）。
    let fake = FakeBackend::with_capacity(16);
    fake.add_device(lamp());
    let server = TestServer::start(fake.clone()).await;

    let mut ws_a = ws_connect(server.addr).await;
    let mut ws_b = ws_connect(server.addr).await;
    assert_eq!(next_json(&mut ws_b).await["type"], "snapshot");
    // A 只读掉首帧 snapshot，之后不再读取。
    assert_eq!(next_json(&mut ws_a).await["type"], "snapshot");

    for i in 1..=300 {
        let patch = dwell_core::model::PropertyPatch::new("mijia:lamp", i).set("n", json!(i));
        fake.registry.apply_patch(patch).expect("patch");
    }

    // B 必须在超时内收到最后一条事件（或先收到 resync，再收到事件）。
    let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
    loop {
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        let frame = timeout(remaining, next_json(&mut ws_b))
            .await
            .expect("healthy client should not be blocked by a slow client");
        match frame["type"].as_str() {
            Some("resync") => continue,
            Some("state_changed") => {
                if frame["patch"]["properties"]["n"] == json!(300) {
                    break;
                }
            }
            other => panic!("unexpected frame type for B: {other:?}"),
        }
    }
    // 走到这里说明 B 在超时内收到了最新事件 n=300。

    drop(ws_a);
    drop(ws_b);
    server.stop().await.expect("server stops");
}
