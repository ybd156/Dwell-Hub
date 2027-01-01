//! 静态资源托管与 `/api/*` 优先级测试。

mod common;

use axum::http::StatusCode;
use common::*;
use serde_json::Value;

fn static_cfg(dir: &std::path::Path) -> dwell_api::ApiConfig {
    let mut cfg = test_cfg();
    cfg.static_dir = Some(dir.to_path_buf());
    cfg
}

#[tokio::test]
async fn static_dir_serves_index_assets_and_spa_fallback_while_api_wins() {
    let dir = tempfile::tempdir().expect("tempdir");
    std::fs::write(
        dir.path().join("index.html"),
        "<!doctype html><title>栖居</title><h1>Dwell-Hub</h1>",
    )
    .expect("write index");
    std::fs::write(dir.path().join("app.js"), "console.log('dwell');").expect("write app.js");
    std::fs::write(dir.path().join("about.html"), "<p>about dwell</p>").expect("write about.html");

    let fake = FakeBackend::new();
    let app = app_with(fake, static_cfg(dir.path()));

    // `/` → index.html
    let (status, headers, body) = call(&app, get("/")).await;
    assert_eq!(status, StatusCode::OK);
    let content_type = headers
        .get("content-type")
        .and_then(|v| v.to_str().ok())
        .unwrap_or_default();
    assert!(
        content_type.starts_with("text/html"),
        "content-type: {content_type}"
    );
    assert!(String::from_utf8_lossy(&body).contains("Dwell-Hub"));

    // 具体文件与 `.html` 默认补全
    let (status, _, body) = call(&app, get("/app.js")).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(String::from_utf8_lossy(&body), "console.log('dwell');");

    let (status, _, body) = call(&app, get("/about")).await;
    assert_eq!(
        status,
        StatusCode::OK,
        "/about should resolve to about.html"
    );
    assert!(String::from_utf8_lossy(&body).contains("about dwell"));

    // 前端路由（无扩展名、非文件）回落到 index.html
    let (status, _, body) = call(&app, get("/rooms/living")).await;
    assert_eq!(status, StatusCode::OK);
    assert!(String::from_utf8_lossy(&body).contains("Dwell-Hub"));

    // `/api/v1/*` 优先于静态资源
    let (status, health) = call_json(&app, get("/api/v1/health")).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(health["status"], "ok");

    let (status, devices) = call_json(&app, get("/api/v1/devices")).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(devices, Value::Array(vec![]));

    // 未知 API 路径返回 JSON 404，而不是 index.html
    let (status, err) = call_json(&app, get("/api/v1/does-not-exist")).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(err["error"], "not_found");
    let (status, err) = call_json(&app, get("/api")).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(err["error"], "not_found");
}

#[tokio::test]
async fn missing_static_dir_only_disables_static_hosting() {
    let missing = tempfile::tempdir()
        .expect("tempdir")
        .path()
        .join("no-such-dir");
    let fake = FakeBackend::new();
    fake.add_device(lamp());
    let app = app_with(fake, static_cfg(&missing));

    let (status, health) = call_json(&app, get("/api/v1/health")).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(health["status"], "ok");

    let (status, err) = call_json(&app, get("/")).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(err["error"], "not_found");
}

#[tokio::test]
async fn static_dir_without_index_still_serves_existing_files_and_api() {
    let dir = tempfile::tempdir().expect("tempdir");
    std::fs::write(dir.path().join("hello.txt"), "hi").expect("write hello.txt");
    let fake = FakeBackend::new();
    let app = app_with(fake, static_cfg(dir.path()));

    let (status, _, body) = call(&app, get("/hello.txt")).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(String::from_utf8_lossy(&body), "hi");

    let (status, health) = call_json(&app, get("/api/v1/health")).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(health["status"], "ok");
}
