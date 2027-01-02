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
        record_mode: dwell_camera::RecordMode::Off,
        retention_days: None,
        max_storage_mb: None,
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

#[tokio::test]
async fn update_keeps_credentials_and_echoes_config_view() {
    let mgr = CameraManager::new();
    let mut cfg = rtsp_offline("cam-upd");
    cfg.username = Some("admin".to_string());
    cfg.password = Some("secret".to_string());
    cfg.rtsp_url = Some("rtsp://admin:secret@127.0.0.1:1/stream1".to_string());
    cfg.record = true;
    let info = mgr.add(cfg.clone()).await.unwrap();
    assert_eq!(info.rtsp_url.as_deref(), Some("rtsp://admin:***@127.0.0.1:1/stream1"));
    assert!(!format!("{info:?}").contains("secret"), "视图不应泄露密码");
    assert!(info.record);
    assert_eq!(info.snapshot_url.as_deref(), Some("http://127.0.0.1:1/snap.jpg"));
    assert_eq!(info.onvif_path, None);

    // 模拟编辑表单：不重填账号密码，回传脱敏后的 URL
    let mut edit = cfg.clone();
    edit.name = "改名".to_string();
    edit.username = None;
    edit.password = None;
    edit.rtsp_url = info.rtsp_url.clone();
    edit.record = false;
    let info2 = mgr.add(edit).await.unwrap();
    assert_eq!(info2.name, "改名");
    assert!(!info2.record);
    let saved = mgr.config("cam-upd").await.unwrap();
    assert_eq!(saved.username.as_deref(), Some("admin"));
    assert_eq!(saved.password.as_deref(), Some("secret"));
    assert_eq!(saved.rtsp_url.as_deref(), Some("rtsp://admin:secret@127.0.0.1:1/stream1"));
    assert_eq!(mgr.infos().await.len(), 1, "更新不应产生重复摄像头");
}

#[tokio::test]
async fn invalid_port_and_snapshot_url_are_rejected() {
    let mgr = CameraManager::new();
    let mut cfg = rtsp_offline("cam-port");
    cfg.port = Some(0);
    assert!(matches!(mgr.add(cfg).await, Err(CameraError::Invalid(_))));
    let mut cfg = rtsp_offline("cam-snap-bad");
    cfg.snapshot_url = Some("ftp://127.0.0.1/snap.jpg".to_string());
    assert!(matches!(mgr.add(cfg).await, Err(CameraError::Invalid(_))));
}
