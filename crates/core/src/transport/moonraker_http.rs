// SPDX-License-Identifier: GPL-3.0-or-later

//! `Moonraker` over HTTP with reqwest.

use super::{Host, Moonraker, Result, TransportError};
use async_trait::async_trait;
use reqwest::{Client, Method};
use serde_json::Value;
use std::time::Duration;

const CONNECT_TIMEOUT: Duration = Duration::from_secs(5);
const REQUEST_TIMEOUT: Duration = Duration::from_secs(10);
const GCODE_TIMEOUT: Duration = Duration::from_secs(60);
/// Moonraker answers an update only once it has downloaded and installed it, which takes minutes
/// on a slow printer or network.
const UPDATE_TIMEOUT: Duration = Duration::from_secs(20 * 60);
/// The largest reply read from a printer for a config query, a file or any other `get_json`
/// answer. Real ones are well under a megabyte (a config query is 70-180 KB); the cap keeps a
/// misbehaving host from filling memory, since parsed JSON takes many times its text.
pub const MAX_BODY: usize = 2 << 20;
/// The largest reply to the fixed questions every found host is asked (printer and system
/// info, update status, object list, process stats): real ones are a few KB to tens of KB.
pub const SMALL_BODY: usize = 512 << 10;

pub struct HttpMoonraker {
    client: Client,
    request_timeout: Duration,
    gcode_timeout: Duration,
}

impl Default for HttpMoonraker {
    fn default() -> Self {
        Self::new()
    }
}

/// The reply body, refused once it passes `cap` bytes.
async fn capped_body(mut resp: reqwest::Response, cap: usize) -> Result<Vec<u8>> {
    let mut body = Vec::new();
    while let Some(chunk) = resp.chunk().await.map_err(map_err)? {
        if body.len() + chunk.len() > cap {
            return Err(TransportError::Protocol(format!(
                "reply is larger than {cap} bytes"
            )));
        }
        body.extend_from_slice(&chunk);
    }
    Ok(body)
}

/// Maps a reqwest failure to the transport's vocabulary. A failed connection keeps what made
/// it fail (refused, DNS, TLS certificate, proxy): reqwest reports all of them as connect errors.
pub(crate) fn map_err(e: reqwest::Error) -> TransportError {
    if e.is_timeout() {
        TransportError::Timeout
    } else if e.is_connect() {
        TransportError::Unreachable(Some(causes(&e)))
    } else {
        TransportError::Protocol(e.to_string())
    }
}

/// The errors under `e`, outermost first, each said once: reqwest's own message only names the
/// URL, and the reason sits in its sources.
fn causes(e: &dyn std::error::Error) -> String {
    let mut parts: Vec<String> = Vec::new();
    let mut next = e.source();
    while let Some(cause) = next {
        let text = cause.to_string();
        if !parts.iter().any(|p| p.contains(&text)) {
            parts.push(text);
        }
        next = cause.source();
    }
    if parts.is_empty() {
        e.to_string()
    } else {
        parts.join(": ")
    }
}

impl HttpMoonraker {
    pub fn new() -> Self {
        Self::with_timeouts(CONNECT_TIMEOUT, REQUEST_TIMEOUT, GCODE_TIMEOUT)
    }

    pub fn with_timeouts(connect: Duration, request: Duration, gcode: Duration) -> Self {
        // Building a client with these options only fails when the TLS backend cannot
        // initialise; the default client then is the best remaining option.
        // Moonraker is on the local network: a system proxy for the internet must not carry it.
        let client = Client::builder()
            .connect_timeout(connect)
            .no_proxy()
            .build()
            .unwrap_or_default();
        HttpMoonraker {
            client,
            request_timeout: request,
            gcode_timeout: gcode,
        }
    }

    async fn call(
        &self,
        method: Method,
        host: &Host,
        path: &str,
        query: &[(&str, &str)],
        timeout: Duration,
        cap: usize,
    ) -> Result<Value> {
        let url = format!("http://{}:{}{path}", host.addr, host.moonraker_port);
        let resp = self
            .client
            .request(method, url)
            .query(query)
            .timeout(timeout)
            .send()
            .await
            .map_err(map_err)?;
        let status = resp.status();
        if !status.is_success() {
            return Err(TransportError::Http(status.as_u16()));
        }
        let bytes = capped_body(resp, cap).await?;
        let mut body: Value = serde_json::from_slice(&bytes)
            .map_err(|e| TransportError::Protocol(format!("reply is not JSON: {e}")))?;
        Ok(body.get_mut("result").map(Value::take).unwrap_or(body))
    }

    async fn get(&self, host: &Host, path: &str, cap: usize) -> Result<Value> {
        self.call(Method::GET, host, path, &[], self.request_timeout, cap)
            .await
    }

    /// Fails unless the directory listing names `name`: a missing file is then told apart
    /// from a Moonraker that does not answer.
    async fn listed(&self, host: &Host, dir: &str, name: &str) -> Result<()> {
        let listing = self
            .call(
                Method::GET,
                host,
                "/server/files/directory",
                &[("path", dir)],
                self.request_timeout,
                MAX_BODY,
            )
            .await?;
        if directory_lists(&listing, name) {
            Ok(())
        } else {
            Err(TransportError::Protocol(format!(
                "{dir}/{name} is not there"
            )))
        }
    }
}

/// Whether a `/server/files/directory` answer lists a file called `name`.
fn directory_lists(listing: &Value, name: &str) -> bool {
    listing
        .get("files")
        .and_then(Value::as_array)
        .is_some_and(|files| {
            files.iter().any(|f| {
                ["filename", "path"]
                    .iter()
                    .any(|k| f.get(*k).and_then(Value::as_str) == Some(name))
            })
        })
}

#[async_trait]
impl Moonraker for HttpMoonraker {
    async fn printer_info(&self, host: &Host) -> Result<Value> {
        self.get(host, "/printer/info", SMALL_BODY).await
    }
    async fn system_info(&self, host: &Host) -> Result<Value> {
        self.get(host, "/machine/system_info", SMALL_BODY).await
    }
    async fn update_status(&self, host: &Host) -> Result<Value> {
        self.get(host, "/machine/update/status", SMALL_BODY).await
    }
    async fn objects_list(&self, host: &Host) -> Result<Value> {
        self.get(host, "/printer/objects/list", SMALL_BODY).await
    }
    async fn proc_stats(&self, host: &Host) -> Result<Value> {
        self.get(host, "/machine/proc_stats", SMALL_BODY).await
    }
    async fn json_file(&self, host: &Host, dir: &str, name: &str) -> Result<Value> {
        self.listed(host, dir, name).await?;
        self.get(host, &format!("/server/files/{dir}/{name}"), MAX_BODY)
            .await
    }
    async fn text_file(&self, host: &Host, dir: &str, name: &str) -> Result<String> {
        self.listed(host, dir, name).await?;
        let url = format!(
            "http://{}:{}/server/files/{dir}/{name}",
            host.addr, host.moonraker_port
        );
        let resp = self
            .client
            .get(url)
            .timeout(self.request_timeout)
            .send()
            .await
            .map_err(map_err)?;
        let status = resp.status();
        if !status.is_success() {
            return Err(TransportError::Http(status.as_u16()));
        }
        let bytes = capped_body(resp, MAX_BODY).await?;
        Ok(String::from_utf8_lossy(&bytes).into_owned())
    }
    async fn gcode(&self, host: &Host, script: &str) -> Result<()> {
        self.call(
            Method::POST,
            host,
            "/printer/gcode/script",
            &[("script", script)],
            self.gcode_timeout,
            SMALL_BODY,
        )
        .await
        .map(drop)
    }
    async fn update_upgrade(&self, host: &Host, name: &str) -> Result<()> {
        self.call(
            Method::POST,
            host,
            "/machine/update/upgrade",
            &[("name", name)],
            UPDATE_TIMEOUT,
            SMALL_BODY,
        )
        .await
        .map(drop)
    }
    async fn delete_dir(&self, host: &Host, path: &str) -> Result<()> {
        self.call(
            Method::DELETE,
            host,
            "/server/files/directory",
            &[("path", path), ("force", "true")],
            self.gcode_timeout,
            SMALL_BODY,
        )
        .await
        .map(drop)
    }
    async fn get_json(&self, host: &Host, path: &str) -> Result<Value> {
        self.get(host, path, MAX_BODY).await
    }
}
