// SPDX-License-Identifier: GPL-3.0-or-later

use axum::extract::{Query, State};
use axum::http::StatusCode;
use axum::routing::{get, post};
use axum::{Json, Router};
use helix_installer_core::transport::fetch_http::HttpFetch;
use helix_installer_core::transport::moonraker_http::HttpMoonraker;
use helix_installer_core::transport::{Fetch, Host, Moonraker, TransportError};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

type Seen = Arc<Mutex<Vec<String>>>;

async fn serve(app: Router) -> Host {
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = l.local_addr().unwrap().port();
    tokio::spawn(async move { axum::serve(l, app).await.unwrap() });
    Host {
        addr: "127.0.0.1".into(),
        moonraker_port: port,
        ssh_port: 22,
    }
}

async fn script(State(seen): State<Seen>, Query(q): Query<HashMap<String, String>>) -> Json<Value> {
    seen.lock().unwrap().push(format!("script={}", q["script"]));
    Json(json!({"result": "ok"}))
}

async fn upgrade(
    State(seen): State<Seen>,
    Query(q): Query<HashMap<String, String>>,
) -> Json<Value> {
    seen.lock().unwrap().push(format!("name={}", q["name"]));
    Json(json!({"result": "ok"}))
}

fn moonraker_app(seen: Seen) -> Router {
    Router::new()
        .route(
            "/printer/info",
            get(|| async { Json(json!({"result": {"hostname": "voron", "state": "ready"}})) }),
        )
        .route(
            "/machine/system_info",
            get(|| async { Json(json!({"result": {"system_info": {}}})) }),
        )
        .route(
            "/printer/objects/list",
            get(|| async { Json(json!({"result": {"objects": ["extruder"]}})) }),
        )
        .route(
            "/machine/update/status",
            get(|| async { StatusCode::NOT_FOUND }),
        )
        .route(
            "/server/files/directory",
            get(|Query(q): Query<HashMap<String, String>>| async move {
                if q["path"] == "config/mod_data/helixscreen" {
                    Ok(Json(json!({"result": {
                        "dirs": [],
                        "files": [{"filename": "release_info.json", "size": 120}],
                    }})))
                } else if q["path"] == "config/mod_data" {
                    Ok(Json(json!({"result": {
                        "dirs": [],
                        "files": [{"filename": "variables.cfg", "size": 30}],
                    }})))
                } else {
                    Err(StatusCode::NOT_FOUND)
                }
            }),
        )
        .route(
            "/server/files/config/mod_data/helixscreen/release_info.json",
            get(|| async { Json(json!({"project_name": "helixscreen", "version": "v1.2.0"})) }),
        )
        .route(
            "/server/files/config/mod_data/variables.cfg",
            get(|| async { "[Variables]\nhelix = 1\n" }),
        )
        .route("/printer/gcode/script", post(script))
        .route("/machine/update/upgrade", post(upgrade))
        .with_state(seen)
}

#[tokio::test]
async fn reads_unwrap_the_result_envelope() {
    let host = serve(moonraker_app(Seen::default())).await;
    let mr = HttpMoonraker::new();
    assert_eq!(mr.printer_info(&host).await.unwrap()["hostname"], "voron");
    assert!(mr
        .system_info(&host)
        .await
        .unwrap()
        .get("system_info")
        .is_some());
    assert_eq!(
        mr.objects_list(&host).await.unwrap()["objects"],
        json!(["extruder"])
    );
}

#[tokio::test]
async fn a_non_2xx_answer_is_an_http_error() {
    let host = serve(moonraker_app(Seen::default())).await;
    assert_eq!(
        HttpMoonraker::new().update_status(&host).await,
        Err(TransportError::Http(404))
    );
}

#[tokio::test]
async fn gcode_and_upgrade_post_their_query_parameters() {
    let seen = Seen::default();
    let host = serve(moonraker_app(seen.clone())).await;
    let mr = HttpMoonraker::new();
    mr.gcode(&host, "G28 X").await.unwrap();
    mr.update_upgrade(&host, "helixscreen").await.unwrap();
    assert_eq!(*seen.lock().unwrap(), ["script=G28 X", "name=helixscreen"]);
}

#[tokio::test]
async fn delete_dir_asks_moonraker_to_delete_the_folder_and_everything_in_it() {
    let seen = Seen::default();
    let app = Router::new()
        .route(
            "/server/files/directory",
            axum::routing::delete(
                |State(seen): State<Seen>, Query(q): Query<HashMap<String, String>>| async move {
                    seen.lock()
                        .unwrap()
                        .push(format!("path={} force={}", q["path"], q["force"]));
                    Json(json!({"result": {"action": "delete_dir"}}))
                },
            ),
        )
        .with_state(seen.clone());
    let host = serve(app).await;
    HttpMoonraker::new()
        .delete_dir(&host, "gcodes/.helix_backups/q2-1")
        .await
        .unwrap();
    assert_eq!(
        *seen.lock().unwrap(),
        ["path=gcodes/.helix_backups/q2-1 force=true"]
    );
}

#[tokio::test]
async fn a_refused_connection_is_unreachable() {
    let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = l.local_addr().unwrap().port();
    drop(l);
    let host = Host {
        addr: "127.0.0.1".into(),
        moonraker_port: port,
        ssh_port: 22,
    };
    match HttpMoonraker::new().printer_info(&host).await {
        Err(TransportError::Unreachable(Some(why))) => assert!(!why.is_empty()),
        other => panic!("{other:?}"),
    }
}

/// A server that answers TLS with plain HTTP, as a broken proxy or an inspecting filter might.
async fn plain_http_server() -> u16 {
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = l.local_addr().unwrap().port();
    tokio::spawn(async move {
        loop {
            let Ok((mut s, _)) = l.accept().await else {
                return;
            };
            use tokio::io::AsyncWriteExt;
            let _ = s
                .write_all(b"HTTP/1.1 200 OK\r\ncontent-length: 2\r\n\r\nok")
                .await;
        }
    });
    port
}

#[tokio::test]
async fn a_failed_tls_handshake_says_why_and_counts_as_unreachable() {
    let port = plain_http_server().await;
    let err = HttpFetch::new()
        .get_text(&format!("https://127.0.0.1:{port}/manifest.json"))
        .await
        .unwrap_err();
    let TransportError::Unreachable(Some(why)) = &err else {
        panic!("{err:?}")
    };
    // The words are the platform's: a corrupt-message alert on one, a reset on another.
    assert!(!why.trim().is_empty(), "{err:?}");
    assert!(
        !why.contains("https://"),
        "the reason, not the URL it failed on: {why}"
    );
    assert!(err.to_string().contains(why.as_str()), "{err}");
}

#[tokio::test]
async fn a_stalled_server_times_out() {
    let app = Router::new().route(
        "/printer/info",
        get(|| async {
            tokio::time::sleep(std::time::Duration::from_secs(5)).await;
            "late"
        }),
    );
    let host = serve(app).await;
    let mr = HttpMoonraker::with_timeouts(
        std::time::Duration::from_millis(500),
        std::time::Duration::from_millis(200),
        std::time::Duration::from_millis(200),
    );
    assert_eq!(mr.printer_info(&host).await, Err(TransportError::Timeout));
}

fn fetch_app() -> Router {
    Router::new()
        .route("/big.bin", get(|| async { vec![7u8; 300_000] }))
        .route("/text", get(|| async { "hello" }))
        .route("/missing", get(|| async { StatusCode::NOT_FOUND }))
        // A body whose length the server does not announce.
        .route(
            "/unsized",
            get(|| async {
                let chunks = [Ok::<_, std::io::Error>("he"), Ok("llo")];
                axum::body::Body::from_stream(futures_util::stream::iter(chunks))
            }),
        )
}

#[tokio::test]
async fn a_download_over_its_limit_fails_whether_or_not_its_length_is_announced() {
    let host = serve(fetch_app()).await;
    let dir = tempfile::tempdir().unwrap();
    for path in ["text", "unsized"] {
        let url = format!("http://127.0.0.1:{}/{path}", host.moonraker_port);
        let dest = dir.path().join(path);
        let f = HttpFetch::new();
        assert_eq!(f.get(&url, &dest, 5, &|_, _| {}).await, Ok(()), "{path}");
        assert_eq!(
            f.get(&url, &dest, 4, &|_, _| {}).await,
            Err(TransportError::Protocol("larger than 4 bytes".into())),
            "{path}"
        );
    }
}

#[tokio::test]
async fn fetch_streams_to_disk_and_reports_progress() {
    let host = serve(fetch_app()).await;
    let dir = tempfile::tempdir().unwrap();
    let dest = dir.path().join("big.bin");
    let ticks: Mutex<Vec<(u64, Option<u64>)>> = Mutex::new(Vec::new());
    HttpFetch::new()
        .get(
            &format!("http://127.0.0.1:{}/big.bin", host.moonraker_port),
            &dest,
            u64::MAX,
            &|n, total| ticks.lock().unwrap().push((n, total)),
        )
        .await
        .unwrap();
    assert_eq!(std::fs::read(&dest).unwrap(), vec![7u8; 300_000]);
    let ticks = ticks.lock().unwrap();
    assert_eq!(ticks.last(), Some(&(300_000, Some(300_000))));
}

#[tokio::test]
async fn fetch_truncates_an_existing_destination() {
    let host = serve(fetch_app()).await;
    let dir = tempfile::tempdir().unwrap();
    let dest = dir.path().join("t");
    std::fs::write(&dest, vec![1u8; 1_000_000]).unwrap();
    HttpFetch::new()
        .get(
            &format!("http://127.0.0.1:{}/text", host.moonraker_port),
            &dest,
            u64::MAX,
            &|_, _| {},
        )
        .await
        .unwrap();
    assert_eq!(std::fs::read(&dest).unwrap(), b"hello");
}

#[tokio::test]
async fn fetch_maps_http_errors_and_reads_text() {
    let host = serve(fetch_app()).await;
    let base = format!("http://127.0.0.1:{}", host.moonraker_port);
    let f = HttpFetch::new();
    assert_eq!(f.get_text(&format!("{base}/text")).await.unwrap(), "hello");
    let text = format!("{base}/text");
    assert_eq!(f.get_bytes(&text, 5).await.unwrap(), b"hello");
    assert_eq!(
        f.get_bytes(&text, 4).await,
        Err(TransportError::Protocol("larger than 4 bytes".into()))
    );
    assert_eq!(
        f.get_text(&format!("{base}/missing")).await,
        Err(TransportError::Http(404))
    );
    let dir = tempfile::tempdir().unwrap();
    assert_eq!(
        f.get(
            &format!("{base}/missing"),
            &dir.path().join("x"),
            u64::MAX,
            &|_, _| {}
        )
        .await,
        Err(TransportError::Http(404))
    );
}

#[tokio::test]
async fn json_file_lists_the_directory_then_downloads_the_file() {
    let host = serve(moonraker_app(Seen::default())).await;
    let mr = HttpMoonraker::new();
    let v = mr
        .json_file(&host, "config/mod_data/helixscreen", "release_info.json")
        .await
        .unwrap();
    assert_eq!(v["version"], "v1.2.0");
}

#[tokio::test]
async fn json_file_fails_when_the_listing_lacks_it_or_the_directory_is_missing() {
    let host = serve(moonraker_app(Seen::default())).await;
    let mr = HttpMoonraker::new();
    assert!(mr
        .json_file(&host, "config/mod_data/helixscreen", "other.json")
        .await
        .is_err());
    assert!(mr
        .json_file(&host, "config/mod_data/nothing", "release_info.json")
        .await
        .is_err());
}

#[tokio::test]
async fn text_file_reads_a_listed_file_as_it_is_and_refuses_an_unlisted_one() {
    let host = serve(moonraker_app(Seen::default())).await;
    let mr = HttpMoonraker::new();
    assert_eq!(
        mr.text_file(&host, "config/mod_data", "variables.cfg")
            .await
            .unwrap(),
        "[Variables]\nhelix = 1\n"
    );
    assert!(mr
        .text_file(&host, "config/mod_data", "printer.cfg")
        .await
        .is_err());
}

/// A reply of `size` bytes of JSON padding, sent with its length (`sized`) or chunked without one.
fn huge(size: usize, sized: bool) -> axum::response::Response {
    let body = format!("{{\"result\": {{\"pad\": \"{}\"}}}}", "x".repeat(size));
    if sized {
        return axum::response::IntoResponse::into_response(body);
    }
    let chunks: Vec<Result<axum::body::Bytes, std::io::Error>> = body
        .into_bytes()
        .chunks(1 << 20)
        .map(|c| Ok(axum::body::Bytes::copy_from_slice(c)))
        .collect();
    axum::response::Response::new(axum::body::Body::from_stream(futures_util::stream::iter(
        chunks,
    )))
}

#[tokio::test]
async fn a_reply_past_the_size_cap_is_refused_with_or_without_a_length() {
    use helix_installer_core::transport::moonraker_http::MAX_BODY;
    let app = Router::new()
        .route("/sized", get(|| async { huge(MAX_BODY, true) }))
        .route("/chunked", get(|| async { huge(MAX_BODY, false) }))
        .route("/small", get(|| async { huge(1000, false) }));
    let host = serve(app).await;
    let mr = HttpMoonraker::new();
    for path in ["/sized", "/chunked"] {
        match mr.get_json(&host, path).await {
            Err(TransportError::Protocol(m)) => assert!(m.contains("larger"), "{path}: {m}"),
            other => panic!("{path}: {other:?}"),
        }
    }
    assert_eq!(
        mr.get_json(&host, "/small").await.unwrap()["pad"]
            .as_str()
            .unwrap()
            .len(),
        1000
    );
}

#[tokio::test]
async fn the_questions_every_found_host_is_asked_take_a_smaller_reply() {
    use helix_installer_core::transport::moonraker_http::SMALL_BODY;
    // Past the small cap, still under the general one.
    let size = SMALL_BODY + 1000;
    let app = Router::new()
        .route(
            "/printer/info",
            get(move || async move { huge(size, false) }),
        )
        .route(
            "/machine/system_info",
            get(move || async move { huge(size, false) }),
        )
        .route(
            "/machine/update/status",
            get(move || async move { huge(size, false) }),
        )
        .route(
            "/printer/objects/list",
            get(move || async move { huge(size, false) }),
        )
        .route(
            "/printer/objects/query",
            get(move || async move { huge(size, false) }),
        );
    let host = serve(app).await;
    let mr = HttpMoonraker::new();
    let refused = |r: Result<serde_json::Value, TransportError>, what: &str| match r {
        Err(TransportError::Protocol(m)) => assert!(m.contains("larger"), "{what}: {m}"),
        other => panic!("{what}: {other:?}"),
    };
    refused(mr.printer_info(&host).await, "printer_info");
    refused(mr.system_info(&host).await, "system_info");
    refused(mr.update_status(&host).await, "update_status");
    refused(mr.objects_list(&host).await, "objects_list");
    let config = mr
        .get_json(&host, helix_installer_core::discovery::CONFIG_QUERY)
        .await
        .unwrap();
    assert_eq!(config["pad"].as_str().unwrap().len(), size);
}

#[tokio::test]
async fn an_update_may_take_longer_than_any_other_request() {
    let slow = post(|| async {
        tokio::time::sleep(Duration::from_millis(400)).await;
        Json(json!({"result": "ok"}))
    });
    let host = serve(Router::new().route("/machine/update/upgrade", slow)).await;
    let short = Duration::from_millis(50);
    let mr = HttpMoonraker::with_timeouts(Duration::from_secs(2), short, short);
    mr.update_upgrade(&host, "helixscreen").await.unwrap();
}
