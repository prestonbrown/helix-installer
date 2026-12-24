// SPDX-License-Identifier: GPL-3.0-or-later

//! `Fetch` over HTTP(S) with reqwest, streaming downloads to disk.

use super::moonraker_http::map_err;
use super::{too_large, Fetch, Result, TransportError};
use async_trait::async_trait;
use reqwest::Client;
use std::path::Path;
use std::time::Duration;
use tokio::io::AsyncWriteExt;

const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
/// Longest a download may stall between chunks.
const READ_TIMEOUT: Duration = Duration::from_secs(30);

pub struct HttpFetch {
    client: Client,
}

impl Default for HttpFetch {
    fn default() -> Self {
        Self::new()
    }
}

impl HttpFetch {
    /// Trusts the bundled roots and the OS certificate store, so a certificate an HTTPS-inspecting
    /// antivirus or a company signs works as in the browser, and goes through the system proxy
    /// (Windows and macOS settings, else `HTTPS_PROXY`/`ALL_PROXY`). The release and printer
    /// lists are still checked against their own signing keys either way.
    pub fn new() -> Self {
        let builder = || {
            Client::builder()
                .user_agent(concat!("helix-installer/", env!("CARGO_PKG_VERSION")))
                .connect_timeout(CONNECT_TIMEOUT)
                .read_timeout(READ_TIMEOUT)
        };
        // An OS store with no usable certificate fails the build; the bundled roots still serve.
        let client = builder()
            .build()
            .or_else(|_| builder().tls_built_in_native_certs(false).build())
            .unwrap_or_default();
        HttpFetch { client }
    }

    async fn request(&self, url: &str) -> Result<reqwest::Response> {
        let resp = self.client.get(url).send().await.map_err(map_err)?;
        let status = resp.status();
        if status.is_success() {
            Ok(resp)
        } else {
            Err(TransportError::Http(status.as_u16()))
        }
    }
}

fn io(e: std::io::Error) -> TransportError {
    TransportError::Io(e.to_string())
}

#[async_trait]
impl Fetch for HttpFetch {
    async fn get(
        &self,
        url: &str,
        dest: &Path,
        max: u64,
        progress: &(dyn Fn(u64, Option<u64>) + Sync),
    ) -> Result<()> {
        let mut resp = self.request(url).await?;
        let total = resp.content_length();
        if total.is_some_and(|t| t > max) {
            return Err(too_large(max));
        }
        let mut file = tokio::fs::File::create(dest).await.map_err(io)?;
        let mut done = 0u64;
        while let Some(chunk) = resp.chunk().await.map_err(map_err)? {
            done += chunk.len() as u64;
            if done > max {
                return Err(too_large(max));
            }
            file.write_all(&chunk).await.map_err(io)?;
            progress(done, total);
        }
        file.flush().await.map_err(io)
    }

    async fn get_text(&self, url: &str) -> Result<String> {
        self.request(url).await?.text().await.map_err(map_err)
    }

    async fn get_bytes(&self, url: &str, max: usize) -> Result<Vec<u8>> {
        let mut resp = self.request(url).await?;
        let mut body = Vec::new();
        while let Some(chunk) = resp.chunk().await.map_err(map_err)? {
            if body.len() + chunk.len() > max {
                return Err(too_large(max as u64));
            }
            body.extend_from_slice(&chunk);
        }
        Ok(body)
    }
}
