// SPDX-License-Identifier: GPL-3.0-or-later

pub mod commands;
#[cfg(target_os = "linux")]
mod host_env;
pub mod updater;

use commands::{ipc, AppConfig, AppCore, LanDiscovery};
use helix_installer_core::app_log::AppLog;
use helix_installer_core::keys::{manifest_location, ListKeys, PRINTER_LIST_KEYS};
use helix_installer_core::manifest::Channel;
use helix_installer_core::transport::drives_sys::SysDrives;
use helix_installer_core::transport::fetch_http::HttpFetch;
use helix_installer_core::transport::moonraker_http::HttpMoonraker;
use helix_installer_core::transport::net_tcp::TcpNet;
use helix_installer_core::transport::serial_espflash::EspflashSerial;
use helix_installer_core::transport::ssh_russh::SshRussh;
use helix_installer_core::transport::{Env, SystemClock};
use std::borrow::Cow;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::SystemTime;
use tauri::menu::{Menu, MenuItem, MenuItemKind};
use tauri::{Emitter, Manager};

#[cfg(not(debug_assertions))]
const _: () = assert!(
    helix_installer_core::keys::PRINTER_LIST_KEYS_SET,
    "crates/core/src/keys/printer-list-pq.pub holds no keys: a release build could read no \
     printer list. Create them with scripts/gen-printer-list-keys.sh (docs/SIGNING.md)."
);

/// Overrides for development: where to fetch the printer list (a URL or path, its signatures at
/// `manifest_sig::signatures_location`), and the minisign and post-quantum public keys it is
/// signed with (key text or a `.pub` path). The key overrides are honored only in debug builds.
const MANIFEST_ENV: &str = "HELIX_INSTALLER_MANIFEST";
const PUBKEY_ENV: &str = "HELIX_INSTALLER_PUBKEY";
const PQ_PUBKEY_ENV: &str = "HELIX_INSTALLER_PQ_PUBKEY";
/// Sent to the window when the user closes it while a printer is part-way changed.
const CLOSE_ASKED: &str = "close-asked";
/// The Quit item of the macOS app menu.
const QUIT_ID: &str = "quit-when-safe";
/// `stable` or `beta`: the HelixScreen release channel every install reads, over the recipes'.
const CHANNEL_ENV: &str = "HELIX_INSTALLER_CHANNEL";

/// The channel `value` names; an unset or empty variable is no override, an invalid one is
/// reported and ignored.
fn channel_override(value: Option<String>) -> Option<Channel> {
    let value = value.filter(|v| !v.is_empty())?;
    let channel = Channel::parse(&value);
    if channel.is_none() {
        eprintln!("ignoring {CHANNEL_ENV}={value:?}: expected \"stable\" or \"beta\"");
    }
    channel
}

/// The keys the printer list must be signed with. An override (key text or a `.pub` path)
/// replaces its half only when `allow_override`: a release build trusts the compiled-in keys
/// alone.
fn list_keys(minisign: Option<String>, pq: Option<String>, allow_override: bool) -> ListKeys {
    let pick = |value: Option<String>, built_in: &Cow<'static, str>| match value
        .filter(|_| allow_override)
    {
        Some(v) if Path::new(&v).is_file() => {
            std::fs::read_to_string(&v).unwrap_or_default().into()
        }
        Some(v) => v.into(),
        None => built_in.clone(),
    };
    ListKeys {
        minisign: pick(minisign, &PRINTER_LIST_KEYS.minisign),
        pq: pick(pq, &PRINTER_LIST_KEYS.pq),
    }
}

fn real_env(data_dir: &Path) -> Env {
    Env {
        moonraker: Arc::new(HttpMoonraker::new()),
        ssh: Arc::new(SshRussh::new(data_dir.join("known_hosts.json"))),
        drives: Arc::new(SysDrives::new()),
        fetch: Arc::new(HttpFetch::new()),
        clock: Arc::new(SystemClock),
        net: Arc::new(TcpNet),
        serial: Arc::new(EspflashSerial),
    }
}

fn app_core(data_dir: PathBuf, log: Option<Arc<AppLog>>) -> AppCore {
    AppCore::new(AppConfig {
        env: real_env(&data_dir),
        data_dir,
        discovery: Arc::new(LanDiscovery),
        list_keys: list_keys(
            std::env::var(PUBKEY_ENV).ok(),
            std::env::var(PQ_PUBKEY_ENV).ok(),
            cfg!(debug_assertions),
        ),
        manifest_location: Some(manifest_location(std::env::var(MANIFEST_ENV).ok())),
        channel_override: channel_override(std::env::var(CHANNEL_ENV).ok()),
        release_keys: helix_installer_core::keys::RELEASE_KEYS.clone(),
        app_version: env!("CARGO_PKG_VERSION").to_string(),
        log,
    })
}

/// This launch's log in the platform log directory; the app runs without one if it cannot
/// be opened.
fn open_log(dir: std::io::Result<PathBuf>) -> Option<Arc<AppLog>> {
    let opened = dir.and_then(|d| AppLog::open(&d, SystemTime::now()));
    match opened {
        Ok(log) => Some(Arc::new(log)),
        Err(e) => {
            eprintln!("no app log: {e}");
            None
        }
    }
}

/// Work under way that would leave a printer part-way changed holds the app open; the window
/// then asks the user.
fn held_open(app: &tauri::AppHandle) -> bool {
    let held = app.state::<AppCore>().must_not_close();
    if held {
        let _ = app.emit(CLOSE_ASKED, ());
    }
    held
}

/// Tauri's usual menu with a Quit item of our own: macOS ends the app at once for the built-in
/// one (Cmd+Q), with no event that could hold it open.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
fn menu_with_own_quit(app: &tauri::AppHandle) -> tauri::Result<Menu<tauri::Wry>> {
    let menu = Menu::default(app)?;
    if let Some(MenuItemKind::Submenu(own)) = menu.items()?.first() {
        // Quit is the last item of the app's own menu.
        if let Some(last) = own.items()?.len().checked_sub(1) {
            own.remove_at(last)?;
        }
        let name = format!("Quit {}", app.package_info().name);
        own.append(&MenuItem::with_id(
            app,
            QUIT_ID,
            name,
            true,
            Some("CmdOrCtrl+Q"),
        )?)?;
    }
    Ok(menu)
}

pub fn run() {
    let mut builder = tauri::Builder::default().plugin(tauri_plugin_opener::init());
    if let Some(updater) = updater::plugin() {
        builder = builder.plugin(updater);
    }
    builder
        .setup(|app| {
            let data_dir = app.path().app_data_dir()?;
            let log = open_log(app.path().app_log_dir().map_err(std::io::Error::other));
            let core = app_core(data_dir, log);
            core.log(
                &format!(
                    "HelixScreen Installer {} started ({} {})",
                    env!("CARGO_PKG_VERSION"),
                    std::env::consts::OS,
                    std::env::consts::ARCH
                ),
                &[],
            );
            app.manage(core);
            #[cfg(target_os = "macos")]
            app.set_menu(menu_with_own_quit(app.handle())?)?;
            app.manage(updater::PendingUpdate::default());
            tauri::async_runtime::spawn(updater::check(app.handle().clone()));
            Ok(())
        })
        .on_window_event(|window, event| {
            if let tauri::WindowEvent::CloseRequested { api, .. } = event {
                if held_open(window.app_handle()) {
                    api.prevent_close();
                }
            }
        })
        .on_menu_event(|app, event| {
            if event.id() == QUIT_ID && !held_open(app) {
                app.exit(0);
            }
        })
        .invoke_handler(tauri::generate_handler![
            ipc::app_info,
            ipc::printers,
            ipc::discover,
            ipc::add_manual_host,
            ipc::search_network,
            ipc::start_run,
            ipc::start_task,
            ipc::advance,
            ipc::run_busy,
            ipc::stop_run,
            ipc::start_again,
            ipc::close_anyway,
            ipc::search_progress,
            ipc::unfinished_runs,
            ipc::dismiss_run,
            ipc::forget_moonraker,
            ipc::export_bundle,
            ipc::record_printer,
            ipc::printer_backups,
            ipc::delete_printer_backup,
            ipc::install_update,
            ipc::pending_update,
            ipc::open_page,
        ])
        .run(tauri::generate_context!())
        .expect("error while running HelixScreen Installer");
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_channel_variable_overrides_only_when_valid() {
        assert_eq!(channel_override(Some("beta".into())), Some(Channel::Beta));
        assert_eq!(
            channel_override(Some("stable".into())),
            Some(Channel::Stable)
        );
        assert_eq!(channel_override(Some("nightly".into())), None);
        assert_eq!(channel_override(Some(String::new())), None);
        assert_eq!(channel_override(None), None);
    }

    #[test]
    fn only_a_development_build_takes_the_keys_from_the_environment() {
        let built_in = (&*PRINTER_LIST_KEYS.minisign, &*PRINTER_LIST_KEYS.pq);
        let pair = |k: &ListKeys| (k.minisign.to_string(), k.pq.to_string());
        let dev = || Some("dev".to_string());
        let own = |(m, p): (&str, &str)| (m.to_string(), p.to_string());
        assert_eq!(pair(&list_keys(dev(), dev(), true)), own(("dev", "dev")));
        assert_eq!(pair(&list_keys(dev(), dev(), false)), own(built_in));
        assert_eq!(pair(&list_keys(None, None, true)), own(built_in));
    }
}
