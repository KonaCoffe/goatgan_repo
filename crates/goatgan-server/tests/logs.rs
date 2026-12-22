//! `/api/admin/logs` (docs/architecture.md, 10.6): the console's logs come
//! from memory until the server has log files, only for administrators, and
//! only from the names in the list.

use std::io::Write;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use base64::Engine;
use goatgan_server::config::Config;
use goatgan_server::logs;
use http_body_util::BodyExt;
use serde_json::Value;
use tower::ServiceExt;

const PASSWORD: &str = "Admin-password-1";

async fn get(app: &axum::Router, uri: &str, user: Option<&str>) -> (StatusCode, Vec<u8>) {
    let mut req = Request::get(uri);
    if let Some(u) = user {
        let b64 = base64::engine::general_purpose::STANDARD.encode(format!("{u}:{PASSWORD}"));
        req = req.header("authorization", format!("Basic {b64}"));
    }
    let resp = app
        .clone()
        .oneshot(req.body(Body::empty()).unwrap())
        .await
        .unwrap();
    let status = resp.status();
    let body = resp.into_body().collect().await.unwrap().to_bytes();
    (status, body.to_vec())
}

async fn json(app: &axum::Router, uri: &str) -> Value {
    let (s, b) = get(app, uri, Some("admin")).await;
    assert_eq!(s, StatusCode::OK, "{uri}");
    serde_json::from_slice(&b).unwrap()
}

fn names(v: &Value) -> Vec<&str> {
    let logs = v["logs"].as_array().unwrap();
    logs.iter().map(|l| l["name"].as_str().unwrap()).collect()
}

/// One test: where the logs are is set once for the process.
#[tokio::test]
async fn logs_are_listed_read_and_downloaded() {
    let dir = tempfile::tempdir().unwrap();
    let data = dir.path().join("data");
    let yaml = format!(
        "data: {{ dir: '{}' }}\nnetwork: {{ mode: offline }}\n",
        data.display()
    );
    let cfg: Config = serde_yaml::from_str(&yaml).unwrap();
    let svc = goatgan_server::build(&cfg).await.unwrap();
    goatgan_server::account::setup::create_admin(&svc, "admin", PASSWORD)
        .await
        .unwrap();
    let app = goatgan_server::http::router(goatgan_server::http::AppState::new(svc, &cfg));

    let (s, _) = get(&app, "/api/admin/logs", None).await;
    assert_eq!(s, StatusCode::UNAUTHORIZED);

    // No log files: the newest events, within a bound.
    let event = format!("{}\n", "x".repeat(1000));
    for _ in 0..1100 {
        logs::Recent.write_all(event.as_bytes()).unwrap();
    }
    logs::Recent.write_all(b"the newest event\n").unwrap();
    let list = json(&app, "/api/admin/logs").await;
    assert_eq!(names(&list), ["recent"]);
    assert!(list["logs"][0]["size"].as_u64().unwrap() <= 1 << 20);
    let v = json(&app, "/api/admin/logs/recent").await;
    assert_eq!(v["truncated"], true);
    let text = v["text"].as_str().unwrap();
    assert!(text.ends_with("the newest event\n"));
    assert!(text.starts_with(&event), "starts at a line");

    // Daily files, and what the update left.
    let log_dir = dir.path().join("logs");
    std::fs::create_dir_all(&log_dir).unwrap();
    logs::set_dir(&log_dir);
    std::fs::write(log_dir.join("goatgan.log.2026-01-01"), "old day\n").unwrap();
    std::fs::write(log_dir.join("goatgan.log.2026-01-02"), "new day\n").unwrap();
    std::fs::write(log_dir.join("other.txt"), "not a log\n").unwrap();
    let update = data.join("update");
    std::fs::create_dir_all(&update).unwrap();
    std::fs::write(update.join("helper.log"), "error: helper\n").unwrap();
    // msiexec writes UTF-16; longer than one answer.
    let line = "설치 프로그램 줄\r\n";
    let long = line.repeat(40_000) + "마지막 줄\r\n";
    let mut wide = vec![0xff, 0xfe];
    wide.extend(long.encode_utf16().flat_map(u16::to_le_bytes));
    std::fs::write(update.join("msiexec.log"), &wide).unwrap();

    let list = json(&app, "/api/admin/logs").await;
    assert_eq!(
        names(&list),
        [
            "goatgan.log.2026-01-02",
            "goatgan.log.2026-01-01",
            "helper.log",
            "msiexec.log"
        ]
    );
    let v = json(&app, "/api/admin/logs/goatgan.log.2026-01-01").await;
    assert_eq!(
        (v["text"].as_str(), &v["truncated"]),
        (Some("old day\n"), &false.into())
    );
    let v = json(&app, "/api/admin/logs/msiexec.log").await;
    let text = v["text"].as_str().unwrap();
    assert_eq!(v["truncated"], true);
    assert!(text.starts_with(line) && text.ends_with("마지막 줄\r\n"));

    let (s, b) = get(
        &app,
        "/api/admin/logs/msiexec.log?download=true",
        Some("admin"),
    )
    .await;
    assert_eq!(s, StatusCode::OK);
    assert!(b == wide, "a download is the file as it is");

    // Only names in the list, never a path.
    for name in ["other.txt", "..%2Fgoatgan.db", "..%5Cgoatgan.db", "recent"] {
        for q in ["", "?download=true"] {
            let (s, _) = get(&app, &format!("/api/admin/logs/{name}{q}"), Some("admin")).await;
            assert_eq!(s, StatusCode::NOT_FOUND, "{name}{q}");
        }
    }
}
