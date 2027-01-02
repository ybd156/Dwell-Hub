//! 摄像头接口集成测试（`/api/v1/cameras*`）：默认后端不支持、参数校验、抓图内容类型嗅探、
//! 云台转发、fMP4 分块流与错误码映射。

mod common;

use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use axum::body::Body;
use axum::http::StatusCode;
use common::*;
use dwell_api::{
    CameraConfig, CameraError, CameraInfo, CameraProfileView, DiscoveredCamera, GbPlatformInfo, HubBackend,
    LiveMsg, LiveSubscription, PtzCommand, PtzPreset, RecordingSegment, TalkSession,
};
use dwell_core::model::{Ack, DeviceCommand};
use dwell_core::registry::{HomeSnapshot, RegistryEvent};
use serde_json::json;
use tokio::sync::{broadcast, mpsc};

/// 可编程摄像头后端：记录调用，按需返回成功或错误。
struct CamBackend {
    inner: Arc<BareBackend>,
    cams: Mutex<Vec<CameraInfo>>,
    added: Mutex<Vec<CameraConfig>>,
    ptz: Mutex<Vec<(String, PtzCommand)>>,
    snapshot: Mutex<Result<(String, Vec<u8>), String>>,
    live: Mutex<Option<(Option<LiveMsg>, Vec<LiveMsg>)>>,
    live_channels: Mutex<Vec<Option<String>>>,
    presets: Mutex<Vec<PtzPreset>>,
    preset_calls: Mutex<Vec<(String, String)>>,
    recording: Mutex<Vec<(bool, Option<String>)>>,
    recordings: Mutex<Vec<RecordingSegment>>,
    talk_rx: Mutex<Option<mpsc::Receiver<Vec<u8>>>>,
}

impl CamBackend {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            inner: BareBackend::new(),
            cams: Mutex::new(Vec::new()),
            added: Mutex::new(Vec::new()),
            ptz: Mutex::new(Vec::new()),
            snapshot: Mutex::new(Ok((String::new(), vec![0xFF, 0xD8, 0xFF, 0xE0, 0x00]))),
            live: Mutex::new(None),
            live_channels: Mutex::new(Vec::new()),
            presets: Mutex::new(Vec::new()),
            preset_calls: Mutex::new(Vec::new()),
            recording: Mutex::new(Vec::new()),
            recordings: Mutex::new(Vec::new()),
            talk_rx: Mutex::new(None),
        })
    }
}

#[async_trait]
impl HubBackend for CamBackend {
    fn snapshot(&self) -> HomeSnapshot {
        self.inner.snapshot()
    }
    fn subscribe(&self) -> broadcast::Receiver<RegistryEvent> {
        self.inner.subscribe()
    }
    async fn command(&self, cmd: DeviceCommand) -> Ack {
        Ack::ok(&cmd, 1)
    }

    async fn cameras(&self) -> Result<Vec<CameraInfo>, CameraError> {
        Ok(self.cams.lock().unwrap().clone())
    }

    async fn add_camera(&self, cfg: CameraConfig) -> Result<CameraInfo, CameraError> {
        cfg.validate()?;
        if cfg.name == "boom" {
            return Err(CameraError::Connect("dial tcp: i/o timeout".into()));
        }
        self.added.lock().unwrap().push(cfg.clone());
        let current_token = if cfg.profile_token.as_deref() == Some("main") { "p-main" } else { "p-sub" };
        let info = CameraInfo {
            id: cfg.id.clone(),
            name: cfg.name.clone(),
            protocol: cfg.protocol.as_str().to_string(),
            status: "online".into(),
            online: true,
            host: cfg.host.clone(),
            port: cfg.port,
            room_name: cfg.room_name.clone(),
            profiles: vec![
                CameraProfileView {
                    token: "p-main".into(),
                    name: "主码流".into(),
                    encoding: "H.264".into(),
                    width: 1920,
                    height: 1080,
                    resolution: Some("1920×1080".into()),
                    fps: Some(25.0),
                    bitrate_kbps: Some(4096),
                    source_token: None,
                    main: true,
                    current: current_token == "p-main",
                },
                CameraProfileView {
                    token: "p-sub".into(),
                    name: "子码流".into(),
                    encoding: "H.264".into(),
                    width: 640,
                    height: 360,
                    resolution: Some("640×360".into()),
                    fps: Some(15.0),
                    bitrate_kbps: Some(512),
                    source_token: None,
                    main: false,
                    current: current_token == "p-sub",
                },
            ],
            profile_token: Some(current_token.into()),
            record: cfg.record,
            snapshot_url: cfg.snapshot_url.clone(),
            rtsp_url: cfg.rtsp_url.clone(),
            onvif_path: cfg.onvif_path.clone(),
            ..Default::default()
        };
        let mut cams = self.cams.lock().unwrap();
        // 同一 id 视为更新：替换旧记录而不是追加
        if let Some(pos) = cams.iter().position(|c| c.id == info.id) {
            cams[pos] = info.clone();
        } else {
            cams.push(info.clone());
        }
        Ok(info)
    }

    async fn remove_camera(&self, id: &str) -> Result<(), CameraError> {
        let mut cams = self.cams.lock().unwrap();
        let before = cams.len();
        cams.retain(|c| c.id != id);
        if cams.len() == before {
            Err(CameraError::NotFound(id.to_string()))
        } else {
            Ok(())
        }
    }

    async fn refresh_camera(&self, id: &str) -> Result<CameraInfo, CameraError> {
        self.cams
            .lock()
            .unwrap()
            .iter()
            .find(|c| c.id == id)
            .cloned()
            .ok_or_else(|| CameraError::NotFound(id.to_string()))
    }

    async fn discover_cameras(&self, timeout_ms: u64) -> Result<Vec<DiscoveredCamera>, CameraError> {
        Ok(vec![DiscoveredCamera {
            ip: "192.0.2.64".into(),
            xaddr: format!("http://192.0.2.64/onvif/device_service?t={timeout_ms}"),
            types: "tdn:NetworkVideoTransmitter".into(),
            scopes: String::new(),
        }])
    }

    async fn camera_snapshot(&self, _id: &str) -> Result<(String, Vec<u8>), CameraError> {
        self.snapshot.lock().unwrap().clone().map_err(CameraError::Unsupported)
    }

    async fn camera_ptz(&self, id: &str, cmd: PtzCommand) -> Result<(), CameraError> {
        if id == "no-ptz" {
            return Err(CameraError::Unsupported("该摄像头没有云台能力".into()));
        }
        self.ptz.lock().unwrap().push((id.to_string(), cmd));
        Ok(())
    }

    async fn camera_live(&self, id: &str, channel: Option<&str>) -> Result<LiveSubscription, CameraError> {
        self.live_channels.lock().unwrap().push(channel.map(str::to_string));
        let plan = self.live.lock().unwrap().take();
        match plan {
            None => Err(CameraError::NotFound(id.to_string())),
            Some((init, frames)) => {
                let (tx, rx) = broadcast::channel(8);
                for f in frames {
                    let _ = tx.send(f);
                }
                // tx 在此处丢弃 → 流在发完预置片段后自然结束
                Ok(LiveSubscription { init, rx })
            }
        }
    }

    async fn camera_presets(&self, id: &str) -> Result<Vec<PtzPreset>, CameraError> {
        if id == "no-ptz" {
            return Err(CameraError::Unsupported("该摄像头没有云台能力".into()));
        }
        Ok(self.presets.lock().unwrap().clone())
    }

    async fn camera_save_preset(&self, id: &str, name: &str) -> Result<PtzPreset, CameraError> {
        if id == "no-ptz" {
            return Err(CameraError::Unsupported("该摄像头没有云台能力".into()));
        }
        if name.trim().is_empty() {
            return Err(CameraError::Invalid("预置位名称不能为空".into()));
        }
        let mut list = self.presets.lock().unwrap();
        let preset = PtzPreset { token: format!("p{}", list.len() + 1), name: name.trim().to_string() };
        list.push(preset.clone());
        self.preset_calls.lock().unwrap().push(("save".into(), preset.token.clone()));
        Ok(preset)
    }

    async fn camera_goto_preset(&self, _id: &str, token: &str) -> Result<(), CameraError> {
        if self.presets.lock().unwrap().iter().any(|p| p.token == token) {
            self.preset_calls.lock().unwrap().push(("goto".into(), token.to_string()));
            Ok(())
        } else {
            Err(CameraError::NotFound(format!("预置位 {token}")))
        }
    }

    async fn camera_delete_preset(&self, _id: &str, token: &str) -> Result<(), CameraError> {
        let mut list = self.presets.lock().unwrap();
        let before = list.len();
        list.retain(|p| p.token != token);
        if list.len() == before {
            Err(CameraError::NotFound(format!("预置位 {token}")))
        } else {
            Ok(())
        }
    }

    async fn camera_set_recording(&self, id: &str, on: bool, channel: Option<&str>) -> Result<CameraInfo, CameraError> {
        if id == "no-rec" {
            return Err(CameraError::Unsupported("该摄像头当前无法取流，无法录像".into()));
        }
        self.recording.lock().unwrap().push((on, channel.map(str::to_string)));
        Ok(CameraInfo { id: id.to_string(), name: "门口摄像头".into(), online: true, recording: on, ..Default::default() })
    }

    async fn camera_recordings(&self, id: &str) -> Result<Vec<RecordingSegment>, CameraError> {
        if id == "ghost" {
            return Err(CameraError::NotFound(id.to_string()));
        }
        Ok(self.recordings.lock().unwrap().clone())
    }

    async fn camera_recording_file(&self, _id: &str, segment_id: &str) -> Result<Vec<u8>, CameraError> {
        if segment_id == "seg-1" {
            Ok(vec![0x00, 0x00, 0x00, 0x18, b'f', b't', b'y', b'p'])
        } else {
            Err(CameraError::NotFound(format!("录像 {segment_id}")))
        }
    }

    async fn camera_start_talk(&self, id: &str) -> Result<TalkSession, CameraError> {
        if id == "no-talk" {
            return Err(CameraError::Unsupported("该摄像头没有音频回传通道".into()));
        }
        let (session, rx) = TalkSession::channel(8);
        *self.talk_rx.lock().unwrap() = Some(rx);
        Ok(session)
    }

    async fn camera_gb_info(&self) -> Result<Option<GbPlatformInfo>, CameraError> {
        Ok(Some(GbPlatformInfo {
            local_ip: "192.0.2.10".into(),
            port: 5060,
            platform_id: "34020000002000000001".into(),
            domain: "3402000000".into(),
            registered: vec!["34020000001320000001".into()],
        }))
    }
}

fn rtsp_body(id: &str) -> String {
    json!({
        "id": id,
        "name": "门口摄像头",
        "room_name": "玄关",
        "protocol": "rtsp",
        "rtsp_url": "rtsp://192.0.2.64:554/stream1",
        "snapshot_url": "http://192.0.2.64/snap.jpg"
    })
    .to_string()
}

#[tokio::test]
async fn bare_backend_reports_unsupported_for_camera_writes() {
    let app = app_with(BareBackend::new(), test_cfg());
    let (status, body) = call_json(&app, get("/api/v1/cameras")).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body, json!([]));
    let (status, _) = call_json(&app, post_json("/api/v1/cameras", &rtsp_body("cam-1"))).await;
    assert_eq!(status, StatusCode::NOT_IMPLEMENTED);
    let (status, _) = call_json(&app, get("/api/v1/cameras/discover")).await;
    assert_eq!(status, StatusCode::NOT_IMPLEMENTED);
    let (status, body) = call_json(&app, get("/api/v1/cameras/gb")).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body, json!(null));
}

#[tokio::test]
async fn add_list_refresh_and_delete_camera() {
    let fake = CamBackend::new();
    let app = app_with(fake.clone(), test_cfg());

    // 不带 id：自动生成 cam-xxxxxxxx
    let mut body: serde_json::Value = serde_json::from_str(&rtsp_body("")).unwrap();
    body["id"] = json!("");
    let (status, info) = call_json(&app, post_json("/api/v1/cameras", &body.to_string())).await;
    assert_eq!(status, StatusCode::OK, "{info}");
    let id = info["id"].as_str().unwrap().to_string();
    assert!(id.starts_with("cam-") && id.len() == 12, "id = {id}");
    assert_eq!(info["protocol"], "rtsp");
    assert_eq!(info["online"], true);

    // 已保存的配置里带密码，但响应绝不回显
    let added = fake.added.lock().unwrap().clone();
    assert_eq!(added[0].snapshot_url.as_deref(), Some("http://192.0.2.64/snap.jpg"));
    let (status, list) = call_json(&app, get("/api/v1/cameras")).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(list.as_array().unwrap().len(), 1);
    assert!(!list.to_string().contains("password"));

    let (status, one) = call_json(&app, get(&format!("/api/v1/cameras/{id}"))).await;
    // 没有单台查询路由，/cameras/{id} 只有 DELETE
    assert_eq!(status, StatusCode::METHOD_NOT_ALLOWED, "{one}");

    let (status, refreshed) = call_json(
        &app,
        axum::http::Request::builder()
            .method("POST")
            .uri(format!("/api/v1/cameras/{id}/refresh"))
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(refreshed["id"], id.as_str());

    let (status, _) = call_json(&app, delete_req(&format!("/api/v1/cameras/{id}"))).await;
    assert_eq!(status, StatusCode::OK);
    let (status, body) = call_json(&app, delete_req(&format!("/api/v1/cameras/{id}"))).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(body["error"], "not_found");
}

fn delete_req(uri: &str) -> axum::http::Request<Body> {
    axum::http::Request::builder()
        .method("DELETE")
        .uri(uri)
        .body(Body::empty())
        .unwrap()
}

#[tokio::test]
async fn invalid_camera_configs_are_rejected() {
    let fake = CamBackend::new();
    let app = app_with(fake.clone(), test_cfg());

    // 协议未知
    let mut b: serde_json::Value = serde_json::from_str(&rtsp_body("cam-1")).unwrap();
    b["protocol"] = json!("rtmp");
    let (status, _) = call_json(&app, post_json("/api/v1/cameras", &b.to_string())).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);

    // RTSP 地址不是 rtsp://
    let mut b: serde_json::Value = serde_json::from_str(&rtsp_body("cam-1")).unwrap();
    b["rtsp_url"] = json!("http://192.0.2.64/stream1");
    let (status, body) = call_json(&app, post_json("/api/v1/cameras", &b.to_string())).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
    assert_eq!(body["error"], "invalid");

    // 国标缺参数
    let b = json!({"id":"gb-1","name":"国标枪机","protocol":"gb28181"});
    let (status, body) = call_json(&app, post_json("/api/v1/cameras", &b.to_string())).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}");

    // 国标编码不是 20 位
    let b = json!({"id":"gb-1","name":"国标枪机","protocol":"gb28181","gb":{"device_id":"12345","password":"p"}});
    let (status, body) = call_json(&app, post_json("/api/v1/cameras", &b.to_string())).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
    assert!(body["message"].as_str().unwrap().contains("20 位"));

    // 国标协议别名 "GB/T28181" 也接受
    let b = json!({"id":"gb-1","name":"国标枪机","protocol":"GB/T28181","gb":{"device_id":"34020000001320000001","password":"p"}});
    let (status, info) = call_json(&app, post_json("/api/v1/cameras", &b.to_string())).await;
    assert_eq!(status, StatusCode::OK, "{info}");
    assert_eq!(info["protocol"], "gb28181");

    // 上游连不上 → 502 + unreachable
    let mut b: serde_json::Value = serde_json::from_str(&rtsp_body("cam-2")).unwrap();
    b["name"] = json!("boom");
    let (status, body) = call_json(&app, post_json("/api/v1/cameras", &b.to_string())).await;
    assert_eq!(status, StatusCode::BAD_GATEWAY);
    assert_eq!(body["error"], "unreachable");
    assert_eq!(fake.added.lock().unwrap().len(), 1, "失败的新增不应落库");
}

#[tokio::test]
async fn snapshot_is_served_with_sniffed_content_type() {
    let fake = CamBackend::new();
    let app = app_with(fake.clone(), test_cfg());

    let (status, headers, bytes) = call(&app, get("/api/v1/cameras/cam-1/snapshot")).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(headers.get("content-type").unwrap(), "image/jpeg");
    assert_eq!(bytes, vec![0xFF, 0xD8, 0xFF, 0xE0, 0x00]);

    *fake.snapshot.lock().unwrap() = Ok((String::new(), vec![0x89, b'P', b'N', b'G', 0x0D]));
    let (_, headers, _) = call(&app, get("/api/v1/cameras/cam-1/snapshot")).await;
    assert_eq!(headers.get("content-type").unwrap(), "image/png");

    *fake.snapshot.lock().unwrap() = Err("国标摄像头暂不支持抓图".into());
    let (status, body) = call_json(&app, get("/api/v1/cameras/cam-1/snapshot")).await;
    assert_eq!(status, StatusCode::NOT_IMPLEMENTED);
    assert_eq!(body["error"], "unsupported");
}

#[tokio::test]
async fn ptz_commands_are_validated_and_forwarded() {
    let fake = CamBackend::new();
    let app = app_with(fake.clone(), test_cfg());

    let (status, _) = call_json(&app, post_json("/api/v1/cameras/cam-1/ptz", r#"{"cmd":"left"}"#)).await;
    assert_eq!(status, StatusCode::OK);
    let (status, _) = call_json(&app, post_json("/api/v1/cameras/cam-1/ptz", r#"{"cmd":"zoom_in"}"#)).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        *fake.ptz.lock().unwrap(),
        vec![("cam-1".to_string(), PtzCommand::Left), ("cam-1".to_string(), PtzCommand::ZoomIn)]
    );

    let (status, body) = call_json(&app, post_json("/api/v1/cameras/cam-1/ptz", r#"{"cmd":"fly"}"#)).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    assert!(body["message"].as_str().unwrap().contains("fly"));

    let (status, body) = call_json(&app, post_json("/api/v1/cameras/no-ptz/ptz", r#"{"cmd":"up"}"#)).await;
    assert_eq!(status, StatusCode::NOT_IMPLEMENTED);
    assert!(body["message"].as_str().unwrap().contains("云台"));
}

#[tokio::test]
async fn live_stream_concatenates_init_and_fragments_as_fmp4() {
    let fake = CamBackend::new();
    let app = app_with(fake.clone(), test_cfg());

    let init = LiveMsg::Init {
        codec: "avc1.42E01F".into(),
        width: 1280,
        height: 720,
        data: b"ftypmoov".to_vec(),
    };
    let f1 = LiveMsg::Fragment { data: b"moofmdat1".to_vec(), keyframe: true };
    let f2 = LiveMsg::Fragment { data: b"moofmdat2".to_vec(), keyframe: false };
    *fake.live.lock().unwrap() = Some((Some(init), vec![f1, f2]));

    let (status, headers, bytes) = call(&app, get("/api/v1/cameras/cam-1/live")).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(headers.get("content-type").unwrap(), "video/mp4");
    assert_eq!(headers.get("cache-control").unwrap(), "no-store");
    assert_eq!(bytes, b"ftypmoovmoofmdat1moofmdat2");

    // 未知摄像头 → 404
    let (status, body) = call_json(&app, get("/api/v1/cameras/ghost/live")).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(body["error"], "not_found");
}

#[tokio::test]
async fn discover_and_gb_platform_info() {
    let fake = CamBackend::new();
    let app = app_with(fake.clone(), test_cfg());

    let (status, list) = call_json(&app, get("/api/v1/cameras/discover?timeout_ms=1500")).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(list.as_array().unwrap().len(), 1);
    assert_eq!(list[0]["ip"], "192.0.2.64");
    assert!(list[0]["xaddr"].as_str().unwrap().ends_with("t=1500"));

    let (status, gb) = call_json(&app, get("/api/v1/cameras/gb")).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(gb["port"], 5060);
    assert_eq!(gb["platform_id"], "34020000002000000001");
    assert_eq!(gb["registered"][0], "34020000001320000001");
}

#[tokio::test]
async fn presets_can_be_saved_listed_gone_to_and_deleted() {
    let fake = CamBackend::new();
    let app = app_with(fake.clone(), test_cfg());

    let (status, saved) = call_json(&app, post_json("/api/v1/cameras/cam-1/presets", r#"{"name":" 门口 "}"#)).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(saved["token"], "p1");
    assert_eq!(saved["name"], "门口");

    let (status, _) = call_json(&app, post_json("/api/v1/cameras/cam-1/presets", r#"{"name":"客厅"}"#)).await;
    assert_eq!(status, StatusCode::OK);

    let (status, list) = call_json(&app, get("/api/v1/cameras/cam-1/presets")).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(list["presets"].as_array().unwrap().len(), 2);

    let (status, _) = call_json(&app, post_json("/api/v1/cameras/cam-1/presets/p2/goto", "")).await;
    assert_eq!(status, StatusCode::OK);

    let (status, _) = call_json(&app, post_json("/api/v1/cameras/cam-1/presets/nope/goto", "")).await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    let (status, _) = call_json(&app, delete_req("/api/v1/cameras/cam-1/presets/p1")).await;
    assert_eq!(status, StatusCode::OK);
    let (status, _) = call_json(&app, delete_req("/api/v1/cameras/cam-1/presets/p1")).await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    let (status, body) = call_json(&app, post_json("/api/v1/cameras/cam-1/presets", r#"{"name":"   "}"#)).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(body["error"], "invalid");

    let (status, body) = call_json(&app, post_json("/api/v1/cameras/cam-1/presets", "{not json")).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(body["error"], "invalid_json");

    let (status, body) = call_json(&app, get("/api/v1/cameras/no-ptz/presets")).await;
    assert_eq!(status, StatusCode::NOT_IMPLEMENTED);
    assert_eq!(body["error"], "unsupported");

    assert_eq!(
        fake.preset_calls.lock().unwrap().iter().map(|c| c.0.as_str()).collect::<Vec<_>>(),
        vec!["save", "save", "goto"]
    );
}

#[tokio::test]
async fn recording_can_be_toggled_and_segments_are_listed_and_served() {
    let fake = CamBackend::new();
    fake.recordings.lock().unwrap().push(RecordingSegment {
        id: "seg-1".into(),
        camera_id: "cam-1".into(),
        camera_name: "门口摄像头".into(),
        channel: None,
        started_at: 1_767_225_600_000,
        ended_at: 1_767_225_660_000,
        duration_ms: 60_000,
        size_bytes: 8,
        codec: Some("avc1.640028".into()),
        width: 1920,
        height: 1080,
    });
    let app = app_with(fake.clone(), test_cfg());

    let (status, info) = call_json(&app, post_json("/api/v1/cameras/cam-1/recording", r#"{"on":true}"#)).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(info["recording"], true);

    let (status, info) = call_json(&app, post_json("/api/v1/cameras/cam-1/recording", r#"{"on":false,"channel":"2"}"#)).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(info["recording"], false);
    assert_eq!(
        fake.recording.lock().unwrap().as_slice(),
        &[(true, None), (false, Some("2".to_string()))]
    );

    let (status, body) = call_json(&app, post_json("/api/v1/cameras/cam-1/recording", r#"{"on":"yes"}"#)).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(body["error"], "invalid_json");

    let (status, body) = call_json(&app, post_json("/api/v1/cameras/no-rec/recording", r#"{"on":true}"#)).await;
    assert_eq!(status, StatusCode::NOT_IMPLEMENTED);
    assert_eq!(body["error"], "unsupported");

    let (status, list) = call_json(&app, get("/api/v1/cameras/cam-1/recordings")).await;
    assert_eq!(status, StatusCode::OK);
    let segs = list["recordings"].as_array().unwrap();
    assert_eq!(segs.len(), 1);
    assert_eq!(segs[0]["id"], "seg-1");
    assert_eq!(segs[0]["duration_ms"], 60_000);

    let (status, _) = call_json(&app, get("/api/v1/cameras/ghost/recordings")).await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    let (status, headers, bytes) = call(&app, get("/api/v1/cameras/cam-1/recordings/seg-1/file")).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(headers.get("content-type").unwrap(), "video/mp4");
    assert!(headers.get("content-disposition").unwrap().to_str().unwrap().contains("seg-1.mp4"));
    assert_eq!(&bytes[..4], &[0x00, 0x00, 0x00, 0x18]);

    let (status, _) = call_json(&app, get("/api/v1/cameras/cam-1/recordings/seg-404/file")).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn live_channel_query_is_forwarded_to_backend() {
    let fake = CamBackend::new();
    *fake.live.lock().unwrap() = Some((Some(LiveMsg::Init { codec: "avc1".into(), width: 640, height: 360, data: b"INIT".to_vec() }), vec![]));
    let app = app_with(fake.clone(), test_cfg());
    let (status, _, _) = call(&app, get("/api/v1/cameras/cam-1/live?channel=2")).await;
    assert_eq!(status, StatusCode::OK);
    *fake.live.lock().unwrap() = Some((None, vec![]));
    let (status, _, _) = call(&app, get("/api/v1/cameras/cam-1/live")).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(*fake.live_channels.lock().unwrap(), vec![Some("2".to_string()), None]);
}

#[tokio::test]
async fn talk_socket_forwards_mulaw_frames_to_backend() {
    use futures_util::{SinkExt, StreamExt};
    use tokio_tungstenite::tungstenite::Message;

    let fake = CamBackend::new();
    let server = TestServer::start(fake.clone()).await;
    let url = format!("ws://{}/api/v1/cameras/cam-1/talk", server.addr);
    let (mut ws, _) = tokio_tungstenite::connect_async(url).await.expect("connect talk ws");

    let mut rx = fake.talk_rx.lock().unwrap().take().expect("talk session created");
    // 320 字节 → 切成两段 160 字节（每段 20ms μ-law）
    let payload: Vec<u8> = (0..320u32).map(|i| (i % 251) as u8).collect();
    ws.send(Message::Binary(payload.clone().into())).await.expect("send audio");
    let first = tokio::time::timeout(std::time::Duration::from_secs(2), rx.recv()).await.expect("frame 1").expect("channel open");
    let second = tokio::time::timeout(std::time::Duration::from_secs(2), rx.recv()).await.expect("frame 2").expect("channel open");
    assert_eq!(first, payload[..160]);
    assert_eq!(second, payload[160..]);

    ws.send(Message::Text("ping".into())).await.expect("send ping");
    let mut saw_pong = false;
    let mut saw_active = false;
    let mut max_frames = 0u64;
    // 服务端每 250ms 推送一次 active 状态；连接建立后的第一次 tick 可能早于音频帧处理（frames=0），
    // 所以这里持续读到既收到 pong、又看到 frames 追平到 2 为止，而不是对第一条 active 帧断言。
    for _ in 0..16 {
        let msg = tokio::time::timeout(std::time::Duration::from_secs(2), ws.next()).await.expect("frame").expect("stream open").expect("ok frame");
        if let Message::Text(t) = msg {
            if t.as_str() == "pong" { saw_pong = true; }
            else if let Ok(v) = serde_json::from_str::<serde_json::Value>(t.as_str()) {
                if v["type"] == "talk" && v["state"] == "active" {
                    saw_active = true;
                    max_frames = max_frames.max(v["frames"].as_u64().unwrap_or(0));
                }
            }
        }
        if saw_pong && max_frames >= 2 { break; }
    }
    assert!(saw_pong, "应回复 pong");
    assert!(saw_active, "应推送对讲状态帧");
    assert!(max_frames >= 2, "状态帧应报告已转发的音频帧数，实际 {max_frames}");

    ws.close(None).await.expect("close");
    // 连接关闭 → 会话释放 → 接收端关闭
    let end = tokio::time::timeout(std::time::Duration::from_secs(2), async {
        loop { if rx.recv().await.is_none() { break; } }
    }).await;
    assert!(end.is_ok(), "关闭连接后对讲会话应被释放");
    server.stop().await.expect("server stops");
}

#[tokio::test]
async fn talk_on_camera_without_backchannel_is_unsupported() {
    let fake = CamBackend::new();
    let app = app_with(fake.clone(), test_cfg());
    let server = TestServer::start(fake.clone()).await;
    let url = format!("ws://{}/api/v1/cameras/no-talk/talk", server.addr);
    // 握手阶段直接返回 501，而不是升级后再报错
    let err = tokio_tungstenite::connect_async(url).await.expect_err("should be rejected");
    match err {
        tokio_tungstenite::tungstenite::Error::Http(resp) => assert_eq!(resp.status(), StatusCode::NOT_IMPLEMENTED),
        other => panic!("unexpected error: {other}"),
    }
    let _ = app;
    server.stop().await.expect("server stops");
}

#[tokio::test]
async fn update_camera_via_post_exposes_profiles_and_config_view() {
    let fake = CamBackend::new();
    let app = app_with(fake.clone(), test_cfg());

    let mut body: serde_json::Value = serde_json::from_str(&rtsp_body("cam-edit")).unwrap();
    body["protocol"] = json!("onvif");
    body["host"] = json!("192.0.2.64");
    body["onvif_path"] = json!("/onvif/device_service");
    body["profile_token"] = json!("main");
    body["record"] = json!(true);
    let (status, info) = call_json(&app, post_json("/api/v1/cameras", &body.to_string())).await;
    assert_eq!(status, StatusCode::OK, "{info}");
    assert_eq!(info["id"], "cam-edit");
    let profiles = info["profiles"].as_array().unwrap();
    assert_eq!(profiles.len(), 2);
    assert_eq!(profiles[0]["token"], "p-main");
    assert_eq!(profiles[0]["main"], true);
    assert_eq!(profiles[0]["current"], true);
    assert_eq!(profiles[0]["resolution"], "1920×1080");
    assert_eq!(profiles[0]["fps"], 25.0);
    assert_eq!(profiles[0]["bitrate_kbps"], 4096);
    assert_eq!(profiles[1]["token"], "p-sub");
    assert_eq!(profiles[1]["main"], false);
    assert_eq!(profiles[1]["current"], false);
    assert_eq!(info["profile_token"], "p-main");
    assert_eq!(info["record"], true);
    assert_eq!(info["onvif_path"], "/onvif/device_service");
    assert_eq!(info["rtsp_url"], "rtsp://192.0.2.64:554/stream1");

    // 复用 POST 更新已有摄像头：换子码流、改名、关闭录像
    let mut edit = body.clone();
    edit["name"] = json!("门口摄像头 2");
    edit["profile_token"] = json!("p-sub");
    edit["record"] = json!(false);
    let (status, info2) = call_json(&app, post_json("/api/v1/cameras", &edit.to_string())).await;
    assert_eq!(status, StatusCode::OK, "{info2}");
    assert_eq!(info2["name"], "门口摄像头 2");
    assert_eq!(info2["profile_token"], "p-sub");
    assert_eq!(info2["profiles"][0]["current"], false);
    assert_eq!(info2["profiles"][1]["current"], true);
    assert_eq!(info2["record"], false);

    let added = fake.added.lock().unwrap().clone();
    assert_eq!(added.len(), 2, "更新复用同一 id 的 POST");
    assert_eq!(added[1].id, "cam-edit");
    assert_eq!(added[1].profile_token.as_deref(), Some("p-sub"));
    assert_eq!(added[1].record, false);

    let (_, list) = call_json(&app, get("/api/v1/cameras")).await;
    assert_eq!(list.as_array().unwrap().len(), 1, "更新后列表中仍是同一台摄像头");
    assert!(!list.to_string().contains("password"));
}
