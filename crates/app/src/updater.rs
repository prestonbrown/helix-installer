// SPDX-License-Identifier: GPL-3.0-or-later

//! The in-app updater: one check at startup against the published `latest.json`, and an
//! install the user asks for, which replaces nothing until all three signatures of the download
//! verified (`app_update`). With no updater key compiled in, nothing here is registered and the
//! app never contacts the update endpoint.

use crate::commands::{AppCore, CommandError, ErrorKind};
use helix_installer_core::app_update::AppBundle;
use helix_installer_core::keys::{updater_key, UPDATER_PUBKEY, UPDATE_ENDPOINT};
use std::sync::Mutex;
use tauri::utils::config::BundleType;
use tauri::utils::platform::bundle_type;
use tauri::{AppHandle, Emitter, Manager, Runtime};
use tauri_plugin_updater::{Update, UpdaterExt};

/// Fired with the new version string when a newer release is available.
pub const UPDATE_EVENT: &str = "update-available";

/// The update found by the startup check, held until the user installs it.
#[derive(Default)]
pub struct PendingUpdate(Mutex<Option<Update>>);

/// The updater plugin, or `None` when no key is compiled in.
pub fn plugin<R: Runtime>() -> Option<tauri::plugin::TauriPlugin<R, tauri_plugin_updater::Config>> {
    let key = updater_key(UPDATER_PUBKEY)?;
    Some(tauri_plugin_updater::Builder::new().pubkey(key).build())
}

/// Look for a newer release and announce it. Every failure (offline, no manifest yet, a bad
/// signature) leaves the app as it was: an update check is never worth an error dialog.
pub async fn check<R: Runtime>(app: AppHandle<R>) {
    if updater_key(UPDATER_PUBKEY).is_none() {
        return;
    }
    let Ok(url) = UPDATE_ENDPOINT.parse() else {
        return;
    };
    let Ok(builder) = app.updater_builder().endpoints(vec![url]) else {
        return;
    };
    let Ok(updater) = builder.build() else {
        return;
    };
    let Ok(Some(update)) = updater.check().await else {
        return;
    };
    let version = update.version.clone();
    if let Some(pending) = app.try_state::<PendingUpdate>() {
        if let Ok(mut slot) = pending.0.lock() {
            *slot = Some(update);
        }
    }
    let _ = app.emit(UPDATE_EVENT, version);
}

/// The version the startup check found, for a window that was not yet listening when
/// `UPDATE_EVENT` fired.
pub fn pending_version<R: Runtime>(app: &AppHandle<R>) -> Option<String> {
    let pending = app.try_state::<PendingUpdate>()?;
    let slot = pending.0.lock().ok()?;
    slot.as_ref().map(|u| u.version.clone())
}

/// The published bundle that replaces this copy, by the package it was installed from.
fn own_bundle() -> Option<AppBundle> {
    let package = bundle_type().map(|t| match t {
        BundleType::Deb => "deb",
        BundleType::Rpm => "rpm",
        BundleType::AppImage => "appimage",
        BundleType::Msi => "msi",
        BundleType::Nsis => "nsis",
        BundleType::App | BundleType::Dmg => "app",
    });
    AppBundle::for_copy(std::env::consts::OS, std::env::consts::ARCH, package)
}

/// Download, check and install the update the startup check found, then restart into it. The
/// update stays on offer when this fails.
pub async fn install<R: Runtime>(app: AppHandle<R>, core: &AppCore) -> Result<(), CommandError> {
    install_pending(&app, core).await?;
    app.restart()
}

async fn install_pending<R: Runtime>(
    app: &AppHandle<R>,
    core: &AppCore,
) -> Result<(), CommandError> {
    let update = app
        .try_state::<PendingUpdate>()
        .and_then(|p| p.0.lock().ok().and_then(|s| s.clone()))
        .ok_or_else(|| CommandError::new(ErrorKind::UpdateNotDownloaded, "no update is waiting"))?;
    let bundle = own_bundle().ok_or_else(|| {
        let copy = format!("{:?} on {}", bundle_type(), std::env::consts::OS);
        CommandError::new(ErrorKind::UpdateByHand, format!("no update for {copy}"))
    })?;
    let url = &update.download_url;
    if url.scheme() != "https" {
        let e = format!("{url} is not an https address");
        return Err(CommandError::new(ErrorKind::UpdateRefused, e));
    }
    replace_app(&update, bundle, core).await
}

/// Puts `update` in the place of the running app. The plugin checks its own signature when it
/// downloads and again when it installs; between the two, `verify_app_update` takes the bytes and
/// gives them back only once all three signatures verified, so nothing else can be installed.
async fn replace_app(
    update: &Update,
    bundle: AppBundle,
    core: &AppCore,
) -> Result<(), CommandError> {
    use tauri_plugin_updater::Error;
    let failed = |kind, e: Error| {
        core.log(&format!("update to {}: {e}", update.version), &[]);
        CommandError::new(kind, e.to_string())
    };
    let bytes = update
        .download(|_, _| {}, || {})
        .await
        .map_err(|e| match e {
            Error::Network(_) | Error::Reqwest(_) => failed(ErrorKind::UpdateNotDownloaded, e),
            _ => failed(ErrorKind::UpdateRefused, e),
        })?;
    let verified = core
        .verify_app_update(update.download_url.as_str(), bytes, &update.version, bundle)
        .await?;
    update
        .install(verified.bytes())
        .map_err(|e| failed(ErrorKind::UpdateFailed, e))
}

#[cfg(all(test, target_os = "linux"))]
#[path = "../../core/tests/support/printer_list.rs"]
mod printer_list;

// The whole path on the one platform whose update is a plain file: the plugin's own download and
// install around our check.
#[cfg(all(test, target_os = "linux"))]
mod install_tests {
    use super::*;
    use crate::commands::{AppConfig, LanDiscovery};
    use helix_installer_core::keys::RELEASE_KEYS;
    use helix_installer_core::manifest_sig::signatures_location;
    use std::collections::HashMap;
    use std::io::{BufRead, BufReader, Write};
    use std::sync::Arc;
    use tauri::test::{mock_builder, mock_context, noop_assets};

    use super::printer_list::{base64_text, list_keys, minisig, minisign_pub, sign_app, sign_list};

    const OLD: &[u8] = b"the running app";
    const PATH: &str = "/app.AppImage";

    /// Serves `files` by path on this computer for the rest of the test run.
    fn serve(listener: std::net::TcpListener, files: HashMap<String, Vec<u8>>) {
        std::thread::spawn(move || {
            for conn in listener.incoming() {
                let mut conn = conn.unwrap();
                let mut lines = BufReader::new(conn.try_clone().unwrap()).lines();
                let request = lines.next().unwrap().unwrap();
                while !lines.next().unwrap().unwrap().is_empty() {}
                let body = files.get(request.split(' ').nth(1).unwrap());
                let status = if body.is_some() {
                    "200 OK"
                } else {
                    "404 Not Found"
                };
                let body = body.map_or(&[][..], |b| b);
                let head = format!(
                    "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                );
                let _ = conn.write_all(&[head.as_bytes(), body].concat());
            }
        });
    }

    /// Offers `bundle` as version `offered` with `sig` published beside it, installs it over a
    /// file holding `OLD`, and returns the outcome and what the file then holds.
    async fn update(
        bundle: &[u8],
        offered: &str,
        sig: Option<String>,
    ) -> (Result<(), ErrorKind>, Vec<u8>) {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let platform = serde_json::json!({
            "url": format!("{base}{PATH}"),
            "signature": base64_text(&minisig(bundle, "timestamp:0\tfile:app")),
        });
        let latest = serde_json::json!({
            "version": offered,
            "platforms": { "linux-x86_64": platform, "linux-aarch64": platform },
        });
        let mut files = HashMap::from([
            (PATH.to_string(), bundle.to_vec()),
            ("/latest.json".to_string(), latest.to_string().into_bytes()),
        ]);
        if let Some(sig) = sig {
            files.insert(signatures_location(PATH, bundle), sig.into_bytes());
        }
        serve(listener, files);

        let dir = tempfile::tempdir().unwrap();
        let installed = dir.path().join("installed.AppImage");
        std::fs::write(&installed, OLD).unwrap();
        let mut context = mock_context(noop_assets());
        context.package_info_mut().version = "0.2.0".parse().unwrap();
        let config = serde_json::json!({ "pubkey": "", "endpoints": [] });
        context
            .config_mut()
            .plugins
            .0
            .insert("updater".into(), config);
        let plugin = tauri_plugin_updater::Builder::new().pubkey(base64_text(&minisign_pub()));
        let app = mock_builder()
            .plugin(plugin.build())
            .build(context)
            .unwrap();
        let updater = app
            .updater_builder()
            .endpoints(vec![format!("{base}/latest.json").parse().unwrap()])
            .unwrap()
            .executable_path(&installed)
            .build()
            .unwrap();
        let found = updater.check().await.unwrap().expect("no update offered");

        let core = AppCore::new(AppConfig {
            env: crate::real_env(dir.path()),
            data_dir: dir.path().to_path_buf(),
            discovery: Arc::new(LanDiscovery),
            list_keys: list_keys(),
            manifest_location: None,
            channel_override: None,
            release_keys: RELEASE_KEYS.clone(),
            app_version: "0.2.0".to_string(),
            log: None,
        });
        let own = own_bundle().expect("no bundle for this computer");
        // The offer names a plain http address: refused as it stands, and still on offer.
        app.manage(PendingUpdate(Mutex::new(Some(found.clone()))));
        let http = install_pending(app.handle(), &core).await;
        assert_eq!(http.map_err(|e| e.kind), Err(ErrorKind::UpdateRefused));
        assert_eq!(pending_version(app.handle()).as_deref(), Some(offered));
        assert_eq!(std::fs::read(&installed).unwrap(), OLD);
        let done = replace_app(&found, own, &core).await.map_err(|e| e.kind);
        (done, std::fs::read(&installed).unwrap())
    }

    /// What passes the plugin's own checks as an AppImage.
    fn appimage() -> Vec<u8> {
        [b"\x7fELF".as_slice(), &[7; 100]].concat()
    }

    #[tokio::test]
    async fn the_running_app_is_replaced_only_by_a_bundle_whose_three_signatures_verify() {
        let new = appimage();
        let own = own_bundle().unwrap();
        let signed = |version| sign_app(&new, version, own.target(), own.kind());
        assert_eq!(
            update(&new, "0.3.0", Some(signed("0.3.0"))).await,
            (Ok(()), new.clone())
        );
        let ed25519_only = signed("0.3.0")
            .lines()
            .take(4)
            .collect::<Vec<_>>()
            .join("\n");
        for (what, offered, sig) in [
            ("no signatures", "0.3.0", None),
            ("Ed25519 alone", "0.3.0", Some(ed25519_only)),
            (
                "an older bundle offered as 9.0.0",
                "9.0.0",
                Some(signed("0.3.0")),
            ),
            (
                "a printer list's signatures",
                "0.3.0",
                Some(sign_list(&new)),
            ),
        ] {
            assert_eq!(
                update(&new, offered, sig).await,
                (Err(ErrorKind::UpdateRefused), OLD.to_vec()),
                "{what}"
            );
        }
    }
}

// Not on Windows: a test binary that links the updater plugin cannot load there without the
// app manifest the shipped binary embeds.
#[cfg(all(test, not(windows)))]
mod tests {
    /// Tauri hands the plugin its `plugins.updater` section of the shipped config, and the
    /// plugin refuses to start (aborting the app) unless that section parses, whatever key the
    /// builder sets afterwards.
    #[test]
    fn the_shipped_config_gives_the_updater_a_section_it_accepts() {
        let text = include_str!("../tauri.conf.json");
        let conf: serde_json::Value = serde_json::from_str(text).unwrap();
        let section = conf["plugins"]["updater"].clone();
        let parsed: Result<tauri_plugin_updater::Config, _> = serde_json::from_value(section);
        let parsed = parsed.unwrap_or_else(|e| panic!("plugins.updater: {e}"));
        assert!(
            parsed.pubkey.is_empty(),
            "the key is compiled in through UPDATER_PUBKEY, not the config"
        );
    }
}
