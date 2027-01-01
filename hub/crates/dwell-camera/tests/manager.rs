//! CameraManager 的行为测试：不依赖真实摄像头，只验证离线/配置错误时的对外语义。

use dwell_camera::{CameraConfig, CameraError, CameraManager, Protocol};
use std::time::Duration;

fn rtsp_offline(id: &str) -> CameraConfig {
    CameraConfig {
        id: id.to_string(),
        name: "测试摄像头".to_string(),
        room_name: Some("玄关".to_string()),
        protocol: Protocol::Rtsp,
        rtsp_url: Some("rtsp://127.0.0.1:1/stream1".to_string()),
        snapshot_url: Some("http://127.0.0.1:1/snap.jpg".to_string()),
        host: None,
        port: None,
        username: None,
        password: None,
        onvif_path: None,
        profile_token: None,
        gb: None,
        record: false,
    }
}

#[tokio::test]
async fn offline_rtsp_is_saved_but_reported_offline() {
    let mgr = CameraManager::new();
    let info = mgr.add(rtsp_offline("cam-offline")).await.expect("配置应被接受");
    assert!(!info.online);
    assert_eq!(info.status, "offline");
    assert!(info.last_error.as_deref().unwrap_or("").contains("连接失败"), "{:?}", info.last_error);
    assert_eq!(mgr.infos().await.len(), 1);
    assert!(mgr.remove("cam-offline").await);
    assert!(!mgr.remove("cam-offline").await);
}

#[tokio::test]
async fn snapshot_uses_configured_url_even_when_offline() {
    let mgr = CameraManager::new();
    mgr.add(rtsp_offline("cam-snap")).await.unwrap();
    let err = mgr.snapshot("cam-snap").await.expect_err("设备不可达，抓图应失败");
    // 不能再报"没有抓图地址"——配置里明明给了
    assert!(!matches!(err, CameraError::Unsupported(_)), "unexpected: {err}");
    assert!(matches!(err, CameraError::Connect(_) | CameraError::Protocol(_) | CameraError::IoStr(_)), "unexpected: {err}");
}

#[tokio::test]
async fn snapshot_without_any_url_is_unsupported() {
    let mgr = CameraManager::new();
    let mut cfg = rtsp_offline("cam-nosnap");
    cfg.snapshot_url = None;
    mgr.add(cfg).await.unwrap();
    let err = mgr.snapshot("cam-nosnap").await.expect_err("没有抓图地址");
    assert!(matches!(err, CameraError::Unsupported(_)), "unexpected: {err}");
}

#[tokio::test]
async fn live_on_offline_camera_fails_fast_with_reason() {
    let mgr = CameraManager::new();
    mgr.add(rtsp_offline("cam-live")).await.unwrap();
    let started = std::time::Instant::now();
    let err = mgr.subscribe_live("cam-live", None).await.err().expect("离线设备不应返回空流");
    assert!(started.elapsed() < Duration::from_secs(5), "应快速失败");
    assert!(matches!(err, CameraError::Connect(_)), "unexpected: {err}");
}

#[tokio::test]
async fn unknown_camera_is_not_found() {
    let mgr = CameraManager::new();
    assert!(matches!(mgr.snapshot("ghost").await, Err(CameraError::NotFound(_))));
    assert!(matches!(mgr.subscribe_live("ghost", None).await, Err(CameraError::NotFound(_))));
    assert!(matches!(mgr.refresh("ghost").await, Err(CameraError::NotFound(_))));
    assert!(mgr.gb_platform_info().await.is_none());
}

#[tokio::test]
async fn invalid_config_is_rejected() {
    let mgr = CameraManager::new();
    let mut cfg = rtsp_offline("cam-bad");
    cfg.rtsp_url = Some("http://127.0.0.1/stream".to_string());
    assert!(matches!(mgr.add(cfg).await, Err(CameraError::Invalid(_))));
    assert!(mgr.infos().await.is_empty());
}
