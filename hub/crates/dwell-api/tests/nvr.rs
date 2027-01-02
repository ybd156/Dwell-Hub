//! 事件中心 / NVR 聚合接口集成测试（`/api/v1/events*`、`/api/v1/nvr*`）。

mod common;

use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use axum::body::Body;
use axum::http::StatusCode;
use common::*;
use dwell_api::{
    CameraError, CameraEventKind, CameraEventRecord, EventClip, EventFilter, HubBackend, NvrOverview, NvrStorage,
    RecordingFilter, RecordingSegment,
};
use dwell_core::model::{Ack, DeviceCommand};
use dwell_core::registry::{HomeSnapshot, RegistryEvent};
use serde_json::{json, Value};
use tokio::sync::broadcast;

struct NvrBackend {
    inner: Arc<BareBackend>,
    events: Mutex<Vec<CameraEventRecord>>,
    recordings: Mutex<Vec<RecordingSegment>>,
    last_event_filter: Mutex<Option<String>>,
    last_recording_filter: Mutex<Option<String>>,
    cleanup: Mutex<Vec<RecordingSegment>>,
}

impl NvrBackend {
    fn new() -> Self {
        Self {
            inner: BareBackend::new(),
            events: Mutex::new(vec![
                CameraEventRecord {
                    id: "evt-2".into(),
                    camera_id: "cam-1".into(),
                    camera_name: "门口".into(),
                    room_name: Some("玄关".into()),
                    kind: CameraEventKind::Motion,
                    channel: None,
                    started_at: 2_000,
                    ended_at: Some(3_000),
                    last_at: 3_000,
                    thumbnail: Some("evt-2.jpg".into()),
                    clips: vec![EventClip {
                        segment_id: "seg-2".into(),
                        camera_id: "cam-1".into(),
                        started_at: 2_000,
                        ended_at: 62_000,
                    }],
                    active: false,
                },
                CameraEventRecord {
                    id: "evt-1".into(),
                    camera_id: "cam-2".into(),
                    camera_name: "车库".into(),
                    room_name: None,
                    kind: CameraEventKind::Motion,
                    channel: Some("ch2".into()),
                    started_at: 1_000,
                    ended_at: None,
                    last_at: 1_000,
                    thumbnail: None,
                    clips: Vec::new(),
                    active: true,
                },
            ]),
            recordings: Mutex::new(vec![
                RecordingSegment {
                    id: "seg-2".into(),
                    camera_id: "cam-1".into(),
                    camera_name: "门口".into(),
                    channel: Some("main".into()),
                    started_at: 2_000,
                    ended_at: 62_000,
                    duration_ms: 60_000,
                    size_bytes: 2048,
                    codec: Some("H.264".into()),
                    width: 1280,
                    height: 720,
                },
                RecordingSegment {
                    id: "seg-1".into(),
                    camera_id: "cam-2".into(),
                    camera_name: "车库".into(),
                    channel: Some("ch2".into()),
                    started_at: 1_000,
                    ended_at: 61_000,
                    duration_ms: 60_000,
                    size_bytes: 1024,
                    codec: Some("H.264".into()),
                    width: 640,
                    height: 360,
                },
            ]),
            last_event_filter: Mutex::new(None),
            last_recording_filter: Mutex::new(None),
            cleanup: Mutex::new(vec![RecordingSegment {
                id: "seg-0".into(),
                camera_id: "cam-1".into(),
                camera_name: "门口".into(),
                channel: None,
                started_at: 0,
                ended_at: 60_000,
                duration_ms: 60_000,
                size_bytes: 4096,
                codec: None,
                width: 0,
                height: 0,
            }]),
        }
    }
}

#[async_trait]
impl HubBackend for NvrBackend {
    fn snapshot(&self) -> HomeSnapshot {
        self.inner.snapshot()
    }
    fn subscribe(&self) -> broadcast::Receiver<RegistryEvent> {
        self.inner.subscribe()
    }
    async fn command(&self, cmd: DeviceCommand) -> Ack {
        Ack::ok(&cmd, 1)
    }

    async fn camera_events(&self, filter: EventFilter) -> Result<Vec<CameraEventRecord>, CameraError> {
        *self.last_event_filter.lock().unwrap() = Some(
            json!({
                "camera_id": filter.camera_id,
                "kind": filter.kind.map(|k| format!("{k:?}")),
                "from": filter.from,
                "to": filter.to,
                "limit": filter.limit,
            })
            .to_string(),
        );
        Ok(self.events.lock().unwrap().clone())
    }

    async fn camera_event_thumbnail(&self, event_id: &str) -> Result<Vec<u8>, CameraError> {
        match event_id {
            "evt-2" => Ok(vec![0xFF, 0xD8, 0xFF, 0xE0, 0x00, 0x10]),
            "evt-png" => Ok(vec![0x89, b'P', b'N', b'G', 0x0D, 0x0A]),
            _ => Err(CameraError::NotFound(format!("事件 {event_id}"))),
        }
    }

    async fn nvr_recordings(&self, filter: RecordingFilter) -> Result<Vec<RecordingSegment>, CameraError> {
        *self.last_recording_filter.lock().unwrap() = Some(
            json!({
                "camera_id": filter.camera_id,
                "channel": filter.channel,
                "from": filter.from,
                "to": filter.to,
                "limit": filter.limit,
            })
            .to_string(),
        );
        let mut list = self.recordings.lock().unwrap().clone();
        if let Some(n) = filter.limit {
            list.truncate(n);
        }
        Ok(list)
    }

    async fn nvr_overview(&self) -> Result<NvrOverview, CameraError> {
        Ok(NvrOverview {
            cameras: Vec::new(),
            storage: NvrStorage {
                used_bytes: 3072,
                segment_count: 2,
                oldest_ms: Some(1_000),
                newest_ms: Some(62_000),
                configured: true,
            },
            online_count: 0,
            recording_count: 0,
            event_count: 2,
            recent_events: self.events.lock().unwrap().clone(),
            generated_at: 9_999,
        })
    }

    async fn camera_cleanup(&self) -> Result<Vec<RecordingSegment>, CameraError> {
        Ok(self.cleanup.lock().unwrap().clone())
    }
}

fn app() -> (axum::Router, Arc<NvrBackend>) {
    let backend = Arc::new(NvrBackend::new());
    let app = app_with(backend.clone(), test_cfg());
    (app, backend)
}

#[tokio::test]
async fn nvr_routes_report_unsupported_on_default_backend() {
    let app = app_with(BareBackend::new(), test_cfg());
    for (req, expect) in [
        (get("/api/v1/events"), StatusCode::NOT_IMPLEMENTED),
        (get("/api/v1/events/evt-1/thumbnail"), StatusCode::NOT_IMPLEMENTED),
        (get("/api/v1/nvr"), StatusCode::NOT_IMPLEMENTED),
        (get("/api/v1/nvr/recordings"), StatusCode::NOT_IMPLEMENTED),
        (post_json("/api/v1/nvr/cleanup", "{}"), StatusCode::NOT_IMPLEMENTED),
    ] {
        let (status, body) = call_json(&app, req).await;
        assert_eq!(status, expect, "{body}");
        assert_eq!(body["error"], "unsupported");
    }
}

#[tokio::test]
async fn events_list_forwards_filters_and_returns_records() {
    let (app, backend) = app();
    let (status, body) = call_json(
        &app,
        get("/api/v1/events?camera_id=cam-1&kind=motion&from=1000&to=5000&limit=10"),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let events = body["events"].as_array().unwrap();
    assert_eq!(events.len(), 2);
    assert_eq!(events[0]["id"], "evt-2");
    assert_eq!(events[0]["kind"], "motion");
    assert_eq!(events[0]["thumbnail"], "evt-2.jpg");
    assert_eq!(events[0]["clips"][0]["segment_id"], "seg-2");
    assert_eq!(events[1]["active"], true);
    assert!(events[1]["ended_at"].is_null());
    let sent: Value = serde_json::from_str(&backend.last_event_filter.lock().unwrap().clone().unwrap()).unwrap();
    assert_eq!(sent["camera_id"], "cam-1");
    assert_eq!(sent["kind"], "Motion");
    assert_eq!(sent["from"], 1000);
    assert_eq!(sent["to"], 5000);
    assert_eq!(sent["limit"], 10);

    // 缺省：kind 空 / all 不过滤，limit 默认 200
    let (status, _) = call_json(&app, get("/api/v1/events")).await;
    assert_eq!(status, StatusCode::OK);
    let sent: Value = serde_json::from_str(&backend.last_event_filter.lock().unwrap().clone().unwrap()).unwrap();
    assert!(sent["kind"].is_null());
    assert_eq!(sent["limit"], 200);
    let (status, _) = call_json(&app, get("/api/v1/events?kind=all")).await;
    assert_eq!(status, StatusCode::OK);
    let sent: Value = serde_json::from_str(&backend.last_event_filter.lock().unwrap().clone().unwrap()).unwrap();
    assert!(sent["kind"].is_null());
}

#[tokio::test]
async fn events_list_rejects_bad_query() {
    let (app, _) = app();
    let (status, body) = call_json(&app, get("/api/v1/events?kind=fire")).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(body["error"], "invalid");
    let (status, body) = call_json(&app, get("/api/v1/events?from=500&to=100")).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(body["error"], "invalid");
    let (status, body) = call_json(&app, get("/api/v1/nvr/recordings?from=500&to=100")).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(body["error"], "invalid");
}

#[tokio::test]
async fn event_thumbnail_serves_sniffed_image_or_404() {
    let (app, _) = app();
    let (status, headers, bytes) = call(&app, get("/api/v1/events/evt-2/thumbnail")).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(headers.get("content-type").unwrap(), "image/jpeg");
    assert_eq!(bytes.len(), 6);
    let (status, headers, _) = call(&app, get("/api/v1/events/evt-png/thumbnail")).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(headers.get("content-type").unwrap(), "image/png");
    let (status, body) = call_json(&app, get("/api/v1/events/evt-missing/thumbnail")).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(body["error"], "not_found");
}

#[tokio::test]
async fn nvr_timeline_forwards_filters_and_sorts_contract() {
    let (app, backend) = app();
    let (status, body) = call_json(
        &app,
        get("/api/v1/nvr/recordings?camera_id=cam-1&channel=main&from=100&to=900&limit=1"),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let list = body["recordings"].as_array().unwrap();
    assert_eq!(list.len(), 1);
    assert_eq!(body["total"], 1);
    assert_eq!(list[0]["id"], "seg-2");
    assert_eq!(list[0]["camera_id"], "cam-1");
    assert_eq!(list[0]["size_bytes"], 2048);
    assert!(body["generated_at"].as_i64().unwrap() > 0);
    let sent: Value = serde_json::from_str(&backend.last_recording_filter.lock().unwrap().clone().unwrap()).unwrap();
    assert_eq!(sent["camera_id"], "cam-1");
    assert_eq!(sent["channel"], "main");
    assert_eq!(sent["from"], 100);
    assert_eq!(sent["to"], 900);
    assert_eq!(sent["limit"], 1);

    let (status, body) = call_json(&app, get("/api/v1/nvr/recordings")).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["recordings"].as_array().unwrap().len(), 2);
    let sent: Value = serde_json::from_str(&backend.last_recording_filter.lock().unwrap().clone().unwrap()).unwrap();
    assert!(sent["camera_id"].is_null());
    assert_eq!(sent["limit"], 300);
}

#[tokio::test]
async fn nvr_overview_and_cleanup() {
    let (app, _) = app();
    let (status, body) = call_json(&app, get("/api/v1/nvr")).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["storage"]["used_bytes"], 3072);
    assert_eq!(body["storage"]["segment_count"], 2);
    assert_eq!(body["storage"]["configured"], true);
    assert_eq!(body["event_count"], 2);
    assert_eq!(body["recent_events"].as_array().unwrap().len(), 2);
    assert_eq!(body["cameras"].as_array().unwrap().len(), 0);
    assert_eq!(body["generated_at"], 9_999);

    let (status, body) = call_json(&app, post_json("/api/v1/nvr/cleanup", "{}")).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["removed_count"], 1);
    assert_eq!(body["freed_bytes"], 4096);
    assert_eq!(body["removed"][0]["id"], "seg-0");
    let _ = Body::empty();
}
