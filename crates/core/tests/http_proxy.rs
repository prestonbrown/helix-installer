// SPDX-License-Identifier: GPL-3.0-or-later

//! The proxy settings the HTTP clients follow. One test in its own binary: it sets the process's
//! proxy environment, which every other test in the binary would see.

use helix_installer_core::transport::fetch_http::HttpFetch;
use helix_installer_core::transport::moonraker_http::HttpMoonraker;
use helix_installer_core::transport::{Fetch, Host, Moonraker};
use std::sync::{Arc, Mutex};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

/// Answers every request with `body` and keeps each request's first line.
async fn answering(body: &'static str) -> (u16, Arc<Mutex<Vec<String>>>) {
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = l.local_addr().unwrap().port();
    let seen = Arc::new(Mutex::new(Vec::new()));
    let kept = seen.clone();
    tokio::spawn(async move {
        loop {
            let Ok((mut s, _)) = l.accept().await else {
                return;
            };
            let mut buf = vec![0u8; 4096];
            let n = s.read(&mut buf).await.unwrap_or(0);
            let text = String::from_utf8_lossy(&buf[..n]).to_string();
            kept.lock()
                .unwrap()
                .push(text.lines().next().unwrap_or_default().to_string());
            let reply = format!(
                "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                body.len()
            );
            let _ = s.write_all(reply.as_bytes()).await;
        }
    });
    (port, seen)
}

#[tokio::test]
async fn downloads_go_through_the_proxy_and_the_printer_never_does() {
    let (proxy, through_proxy) = answering("from the proxy").await;
    let (printer, at_printer) = answering(r#"{"result": {"state": "ready"}}"#).await;
    for var in ["HTTP_PROXY", "http_proxy", "ALL_PROXY", "all_proxy"] {
        std::env::set_var(var, format!("http://127.0.0.1:{proxy}"));
    }
    for var in ["NO_PROXY", "no_proxy"] {
        std::env::remove_var(var);
    }

    let text = HttpFetch::new()
        .get_text("http://releases.example.invalid/installer/manifest.json")
        .await
        .unwrap();
    assert_eq!(text, "from the proxy");
    assert_eq!(
        through_proxy.lock().unwrap().as_slice(),
        ["GET http://releases.example.invalid/installer/manifest.json HTTP/1.1"]
    );

    let host = Host {
        addr: "127.0.0.1".into(),
        moonraker_port: printer,
        ssh_port: 22,
    };
    HttpMoonraker::new().printer_info(&host).await.unwrap();
    assert_eq!(at_printer.lock().unwrap().len(), 1);
    assert_eq!(
        through_proxy.lock().unwrap().len(),
        1,
        "the printer went through the proxy"
    );
}
