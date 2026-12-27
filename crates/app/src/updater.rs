// SPDX-License-Identifier: GPL-3.0-or-later

//! The in-app updater: one check at startup against the published `latest.json`, and an
//! install the user asks for, which replaces nothing until all three signatures of the download
//! verified (`app_update`). With no updater key compiled in, nothing here is registered and the
//! app never contacts the update endpoint.

use crate::commands::{AppCore, CommandError, ErrorKind, PrintersIdle};
use helix_installer_core::app_update::AppBundle;
use helix_installer_core::keys::{updater_key, UPDATER_PUBKEY, UPDATE_ENDPOINT};
use std::future::Future;
use std::pin::pin;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;
use std::task::Poll;
use std::time::Duration;
use tauri::utils::config::BundleType;
use tauri::utils::platform::bundle_type;
use tauri::{AppHandle, Emitter, Manager, Runtime};
use tauri_plugin_updater::{Update, UpdaterBuilder, UpdaterExt};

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

/// How long an update may take and how large it may be.
struct Limits {
    /// The whole startup check.
    check: Duration,
    /// A download that receives nothing for this long has failed; a slow one that keeps moving
    /// has not.
    stall: Duration,
    /// The largest bundle read. The largest published one, an AppImage, is 88 MB.
    bundle: u64,
}

const LIMITS: Limits = Limits {
    check: Duration::from_secs(60),
    stall: Duration::from_secs(30),
    bundle: 256 << 20,
};
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);

/// Look for a newer release and announce it. Every failure (offline, no manifest yet, a bad
/// signature) leaves the app as it was: an update check is never worth an error dialog.
pub async fn check<R: Runtime>(app: AppHandle<R>) {
    if updater_key(UPDATER_PUBKEY).is_none() {
        return;
    }
    let core = app.state::<AppCore>();
    let Some(update) = find(app.updater_builder(), &core, UPDATE_ENDPOINT, &LIMITS).await else {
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

/// The newer release that the update manifest at `endpoint` offers this copy, if any. The app
/// reads the manifest itself, because the plugin's own check puts no limit on its size.
async fn find(
    builder: UpdaterBuilder,
    core: &AppCore,
    endpoint: &str,
    limits: &Limits,
) -> Option<Update> {
    let manifest = core.fetch_update_manifest(endpoint);
    let manifest = tokio::time::timeout(limits.check, manifest).await.ok()??;
    // The plugin's download has no TLS without a process-wide provider, which only its own check
    // sets. An error means there is one already.
    let _ = rustls::crypto::ring::default_provider().install_default();
    let stall = limits.stall;
    builder
        .endpoints(vec![endpoint.parse().ok()?])
        .ok()?
        .configure_client(move |c| c.connect_timeout(CONNECT_TIMEOUT).read_timeout(stall))
        .build()
        .ok()?
        .restore_update(manifest)
        .ok()?
}

/// The version the startup check found, for a window that was not yet listening when
/// `UPDATE_EVENT` fired.
pub fn pending_version<R: Runtime>(app: &AppHandle<R>) -> Option<String> {
    let pending = app.try_state::<PendingUpdate>()?;
    let slot = pending.0.lock().ok()?;
    slot.as_ref().map(|u| u.version.clone())
}

/// The published bundle that replaces this copy.
fn own_bundle() -> Option<AppBundle> {
    bundle_for(std::env::consts::OS, std::env::consts::ARCH, bundle_type())
}

/// The published bundle that replaces a copy installed from `package` on `os` and `arch`.
fn bundle_for(os: &str, arch: &str, package: Option<BundleType>) -> Option<AppBundle> {
    let package = package.map(|t| match t {
        BundleType::Deb => "deb",
        BundleType::Rpm => "rpm",
        BundleType::AppImage => "appimage",
        BundleType::Msi => "msi",
        BundleType::Nsis => "nsis",
        BundleType::App | BundleType::Dmg => "app",
    });
    AppBundle::for_copy(os, arch, package)
}

/// Download, check and install the update the startup check found, then restart into it. The
/// update stays on offer when this fails.
pub async fn install<R: Runtime>(app: AppHandle<R>, core: &AppCore) -> Result<(), CommandError> {
    // Held until the app is gone, so no work on a printer starts in between.
    let _idle = install_pending(&app, core).await?;
    #[cfg(target_os = "linux")]
    if let Some(image) = app.env().appimage {
        match crate::host_env::start_image(&image) {
            Ok(()) => {
                app.exit(0);
                return std::future::pending().await;
            }
            Err(e) => core.log(&format!("the updated app did not start: {e}"), &[]),
        }
    }
    app.restart()
}

async fn install_pending<'a, R: Runtime>(
    app: &AppHandle<R>,
    core: &'a AppCore,
) -> Result<PrintersIdle<'a>, CommandError> {
    // Asked again after the download, during which the user can start something.
    drop(core.printers_idle().await?);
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
    replace_app(&update, bundle, core, &LIMITS).await
}

/// Puts `update` in the place of the running app. The plugin checks its own signature when it
/// downloads and again when it installs; between the two, `verify_app_update` takes the bytes and
/// gives them back only once all three signatures verified, so nothing else can be installed.
/// Work on printers stays held back until the caller drops what this returns.
async fn replace_app<'a>(
    update: &Update,
    bundle: AppBundle,
    core: &'a AppCore,
    limits: &Limits,
) -> Result<PrintersIdle<'a>, CommandError> {
    use tauri_plugin_updater::Error;
    let failed = |kind, why: String| {
        core.log(&format!("update to {}: {why}", update.version), &[]);
        CommandError::new(kind, why)
    };
    let bytes = match download(update, limits.bundle).await {
        Some(Ok(bytes)) => bytes,
        Some(Err(e @ (Error::Network(_) | Error::Reqwest(_)))) => {
            return Err(failed(ErrorKind::UpdateNotDownloaded, e.to_string()))
        }
        Some(Err(e)) => return Err(failed(ErrorKind::UpdateRefused, e.to_string())),
        None => {
            let why = format!("the download is larger than {} bytes", limits.bundle);
            return Err(failed(ErrorKind::UpdateRefused, why));
        }
    };
    let verified = core
        .verify_app_update(update.download_url.as_str(), bytes, &update.version, bundle)
        .await?;
    let idle = core.printers_idle().await?;
    update
        .install(verified.bytes())
        .map_err(|e| failed(ErrorKind::UpdateFailed, e.to_string()))?;
    Ok(idle)
}

/// `update`'s bundle; `None` once more than `max` bytes of it arrived, the rest unread.
async fn download(update: &Update, max: u64) -> Option<tauri_plugin_updater::Result<Vec<u8>>> {
    let over = AtomicBool::new(false);
    let mut got = 0;
    let count = |n: usize, _| {
        got += n as u64;
        if got > max {
            over.store(true, Ordering::Relaxed);
        }
    };
    let mut bundle = pin!(update.download(count, || {}));
    std::future::poll_fn(|cx| {
        let bytes = bundle.as_mut().poll(cx);
        if over.load(Ordering::Relaxed) {
            return Poll::Ready(None);
        }
        bytes.map(Some)
    })
    .await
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
    use helix_installer_core::facts::Facts;
    use helix_installer_core::keys::RELEASE_KEYS;
    use helix_installer_core::manifest_sig::signatures_location;
    use helix_installer_core::run_state::RunState;
    use helix_installer_core::runner::{Event, Runner};
    use helix_installer_core::transport::Host;
    use std::collections::HashMap;
    use std::io::{BufRead, BufReader, Write};
    use std::sync::Arc;
    use tauri::test::{mock_builder, mock_context, noop_assets};
    use tokio::sync::Notify;

    use super::printer_list::{base64_text, list_keys, minisig, minisign_pub, sign_app, sign_list};

    const OLD: &[u8] = b"the running app";
    const PATH: &str = "/app.AppImage";
    const LATEST: &str = "/latest.json";

    /// Serves `files` by path on this computer for the rest of the test run. The file at
    /// `stalled` sends half its body and then nothing, with the connection open. A request for
    /// the bundle is announced on `asked` and answered after `answer`.
    fn serve(
        listener: std::net::TcpListener,
        files: HashMap<String, Vec<u8>>,
        stalled: Option<&'static str>,
        (asked, answer): (Arc<Notify>, std::sync::mpsc::Receiver<()>),
    ) {
        std::thread::spawn(move || {
            let mut held = Vec::new();
            for conn in listener.incoming() {
                let mut conn = conn.unwrap();
                let mut lines = BufReader::new(conn.try_clone().unwrap()).lines();
                let request = lines.next().unwrap().unwrap();
                while !lines.next().unwrap().unwrap().is_empty() {}
                let path = request.split(' ').nth(1).unwrap();
                if path == PATH {
                    asked.notify_one();
                    let _ = answer.recv();
                }
                let (status, body) = match files.get(path) {
                    Some(body) => ("200 OK", &body[..]),
                    None => ("404 Not Found", &[][..]),
                };
                let head = format!(
                    "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                );
                if stalled == Some(path) {
                    let _ = conn.write_all(&[head.as_bytes(), &body[..body.len() / 2]].concat());
                    held.push(conn);
                } else {
                    let _ = conn.write_all(&[head.as_bytes(), body].concat());
                }
            }
        });
    }

    /// Why an update did not happen.
    #[derive(Debug, PartialEq)]
    enum Not {
        Offered,
        Installed(ErrorKind),
    }

    /// When the user starts work on a printer.
    #[derive(Clone, Copy, PartialEq)]
    enum Job {
        Never,
        BeforeAsking,
        DuringDownload,
    }

    const RUN: &str = "run";

    /// Saves a run in `data` that waits for a printer nobody has switched on.
    fn save_run(data: &std::path::Path) {
        let shut = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = shut.local_addr().unwrap().port();
        let list = serde_json::json!({
            "manifest_version": 1, "min_app_version": "0.1.0", "printers": [], "artifacts": {},
            "recipes": { "wait": [{
                "type": "wait_for", "target": { "port": port }, "timeout_s": 60, "message": "Wait"
            }] },
        });
        let list = list.to_string().into_bytes();
        let host = Host::new("127.0.0.1");
        let state = RunState::new(RUN, "k1", "wait", host, Facts::default());
        let (env, runs) = (crate::real_env(data), data.join("runs"));
        Runner::start(
            env,
            &runs,
            &list,
            &sign_list(&list),
            &list_keys(),
            "0.2.0",
            state,
        )
        .unwrap();
    }

    const REFUSED: Result<(), Not> = Err(Not::Installed(ErrorKind::UpdateRefused));
    const NOT_DOWNLOADED: Result<(), Not> = Err(Not::Installed(ErrorKind::UpdateNotDownloaded));
    const WAITS: Result<(), Not> = Err(Not::Installed(ErrorKind::UpdateWaits));

    /// An update published as version `offered`.
    struct Published {
        offered: &'static str,
        bundle: Vec<u8>,
        sig: Option<String>,
        /// Spaces after `latest.json`'s content.
        padding: usize,
        missing: Option<&'static str>,
        stalled: Option<&'static str>,
        limits: Limits,
        job: Job,
    }

    impl Published {
        fn new(offered: &'static str, sig: Option<String>) -> Published {
            Published {
                offered,
                bundle: appimage(),
                sig,
                padding: 0,
                missing: None,
                stalled: None,
                limits: LIMITS,
                job: Job::Never,
            }
        }

        /// Finds and installs it over a file holding `OLD`, and returns the outcome. The file
        /// must hold the bundle after a success and `OLD` after anything else.
        async fn update(self) -> Result<(), Not> {
            let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            let base = format!("http://{}", listener.local_addr().unwrap());
            let comment = format!("timestamp:0\tfile:app\tversion:{}", self.offered);
            let platform = serde_json::json!({
                "url": format!("{base}{PATH}"),
                "signature": base64_text(&minisig(&self.bundle, &comment)),
            });
            let latest = serde_json::json!({
                "version": self.offered,
                "platforms": { "linux-x86_64": platform, "linux-aarch64": platform },
            });
            let latest = latest.to_string() + &" ".repeat(self.padding);
            let mut files = HashMap::from([
                (PATH.to_string(), self.bundle.clone()),
                (LATEST.to_string(), latest.into_bytes()),
            ]);
            if let Some(sig) = self.sig {
                files.insert(signatures_location(PATH, &self.bundle), sig.into_bytes());
            }
            if let Some(path) = self.missing {
                files.remove(path).unwrap();
            }
            let asked = Arc::new(Notify::new());
            let (answer, wait) = std::sync::mpsc::channel();
            serve(listener, files, self.stalled, (asked.clone(), wait));

            let dir = tempfile::tempdir().unwrap();
            let installed = dir.path().join("installed.AppImage");
            std::fs::write(&installed, OLD).unwrap();
            let mut context = mock_context(noop_assets());
            context.package_info_mut().version = "0.2.0".parse().unwrap();
            let config = serde_json::json!({ "pubkey": "", "endpoints": [] });
            let plugins = &mut context.config_mut().plugins.0;
            plugins.insert("updater".into(), config);
            let plugin = tauri_plugin_updater::Builder::new().pubkey(base64_text(&minisign_pub()));
            let app = mock_builder()
                .plugin(plugin.build())
                .build(context)
                .unwrap();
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
            let builder = app.updater_builder().executable_path(&installed);
            let endpoint = format!("{base}{LATEST}");
            let Some(found) = find(builder, &core, &endpoint, &self.limits).await else {
                return Err(Not::Offered);
            };
            let own = own_bundle().expect("no bundle for this computer");
            // The offer names a plain http address: refused as it stands, and still on offer.
            app.manage(PendingUpdate(Mutex::new(Some(found.clone()))));
            save_run(dir.path());
            if self.job == Job::BeforeAsking {
                // One step of its work is over and the next has not been asked for.
                let step = core.advance(RUN, None).await.unwrap();
                assert!(matches!(step.event, Event::Progress { .. }));
            }
            let http = install_pending(app.handle(), &core).await;
            let http = http.map(drop).map_err(|e| Not::Installed(e.kind));
            assert_eq!(pending_version(app.handle()).as_deref(), Some(self.offered));
            assert_eq!(std::fs::read(&installed).unwrap(), OLD);
            if self.job == Job::BeforeAsking {
                return http;
            }
            assert_eq!(http, REFUSED);
            let work = async {
                asked.notified().await;
                if self.job == Job::DuringDownload {
                    core.advance(RUN, None).await.unwrap();
                    let mut step = pin!(core.advance(RUN, None));
                    let running = tokio::time::timeout(Duration::from_millis(50), &mut step);
                    assert!(running.await.is_err(), "the step ended");
                    answer.send(()).unwrap();
                    let _ = step.await;
                }
                drop(answer);
                std::future::pending().await
            };
            let done = tokio::select! {
                done = replace_app(&found, own, &core, &self.limits) => done,
                () = work => unreachable!(),
            };
            let holds = if done.is_ok() { &self.bundle } else { OLD };
            assert_eq!(std::fs::read(&installed).unwrap(), holds);
            if done.is_ok() {
                let start =
                    tokio::time::timeout(Duration::from_millis(50), core.advance(RUN, None));
                assert!(start.await.is_err(), "work started on a printer");
            }
            done.map(drop).map_err(|e| Not::Installed(e.kind))
        }
    }

    /// What passes the plugin's own checks as an AppImage.
    fn appimage() -> Vec<u8> {
        [b"\x7fELF".as_slice(), &[7; 100]].concat()
    }

    fn signed(version: &str) -> Option<String> {
        let own = own_bundle().unwrap();
        Some(sign_app(&appimage(), version, own.target(), own.kind()))
    }

    #[tokio::test]
    async fn the_running_app_is_replaced_only_by_a_bundle_whose_three_signatures_verify() {
        let good = Published::new("0.3.0", signed("0.3.0"));
        assert_eq!(good.update().await, Ok(()));
        let ed25519_only = signed("0.3.0").map(|s| s.split_inclusive('\n').take(4).collect());
        for (what, offered, sig) in [
            ("no signatures", "0.3.0", None),
            ("Ed25519 alone", "0.3.0", ed25519_only),
            ("an old bundle as 9.0.0", "9.0.0", signed("0.3.0")),
            ("a list's signatures", "0.3.0", Some(sign_list(&appimage()))),
        ] {
            assert_eq!(
                Published::new(offered, sig).update().await,
                REFUSED,
                "{what}"
            );
        }
    }

    #[tokio::test]
    async fn an_update_waits_for_work_that_runs_on_a_printer() {
        for job in [Job::BeforeAsking, Job::DuringDownload] {
            let update = Published {
                job,
                ..Published::new("0.3.0", signed("0.3.0"))
            };
            assert_eq!(update.update().await, WAITS);
        }
    }

    #[tokio::test]
    async fn an_update_that_is_missing_stalled_or_too_large_leaves_the_app_as_it_is() {
        let good = || Published::new("0.3.0", signed("0.3.0"));
        let short = || Limits {
            check: Duration::from_millis(200),
            stall: Duration::from_millis(200),
            ..LIMITS
        };
        let of_size = |bundle| Published {
            limits: Limits { bundle, ..LIMITS },
            ..good()
        };
        let size = appimage().len() as u64;
        assert_eq!(of_size(size).update().await, Ok(()));
        assert_eq!(of_size(size - 1).update().await, REFUSED);
        let missing = Published {
            missing: Some(PATH),
            ..good()
        };
        assert_eq!(missing.update().await, NOT_DOWNLOADED);
        let stalled = |path| Published {
            stalled: Some(path),
            limits: short(),
            ..good()
        };
        for (path, outcome) in [(PATH, NOT_DOWNLOADED), (LATEST, Err(Not::Offered))] {
            let gave_up = tokio::time::timeout(Duration::from_secs(10), stalled(path).update());
            assert_eq!(gave_up.await, Ok(outcome), "{path}");
        }
        let oversized = Published {
            padding: 64 * 1024,
            ..good()
        };
        assert_eq!(oversized.update().await, Err(Not::Offered));
    }
}

// Not on Windows: a test binary that links the updater plugin cannot load there without the
// app manifest the shipped binary embeds.
#[cfg(all(test, not(windows)))]
mod tests {
    use super::*;

    #[test]
    fn a_copy_installed_from_an_msi_has_no_update_of_its_own() {
        let setup = Some(AppBundle::WindowsX64Setup);
        let of = |package| bundle_for("windows", "x86_64", Some(package));
        assert_eq!(of(BundleType::Nsis), setup);
        assert_eq!(of(BundleType::Msi), None);
    }

    /// Updates are offered by the config's version and compared with the crate's.
    #[test]
    fn the_app_has_one_version() {
        let conf = include_str!("../tauri.conf.json");
        let conf: serde_json::Value = serde_json::from_str(conf).unwrap();
        assert_eq!(conf["version"], env!("CARGO_PKG_VERSION"));
    }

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
