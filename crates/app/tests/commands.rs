// SPDX-License-Identifier: GPL-3.0-or-later

use async_trait::async_trait;
use helix_installer_app_lib::commands::{
    printer_view, restores_to, updated_to, AppConfig, AppCore, CandidateStatus, CommandError,
    Connection, Discovery, ErrorKind,
};
use helix_installer_core::app_log::AppLog;
use helix_installer_core::app_update::AppBundle;
use helix_installer_core::discovery::{Candidate, SearchProgress};
use helix_installer_core::facts::Facts;
use helix_installer_core::manifest::{Channel, Login};
use helix_installer_core::manifest_sig::signatures_location;
use helix_installer_core::run_state::{DoneKind, RunState, RunStatus};
use helix_installer_core::runner::{Event, Input, Prompt};
use helix_installer_core::transport::fake::{
    FakeClock, FakeDrives, FakeFetch, FakeMoonraker, FakeNet, FakeSerial, FakeSsh,
};
use helix_installer_core::transport::{Env, ExecOutput, Host, TransportError};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::sync::Arc;

#[path = "../../core/tests/support/release_list.rs"]
mod release_list;
use release_list::{channel_comment, publish_with_comment};
#[path = "../../core/tests/support/printer_list.rs"]
mod printer_list;
use printer_list::{
    list_keys, sign_app, sign_db, sign_list, sign_list_at, write_signed, SIGNED_AT,
};

const ADDR: &str = "192.168.1.50";
const OTHER: &str = "192.168.1.51";
const PASSWORD: &str = "typed-s3cret";
const K1_DOC: &str = "https://helixscreen.org/guide/install-k1/";

fn fixture(name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../core/tests/fixtures")
        .join(name)
}

fn manifest_json() -> Value {
    json!({
        "manifest_version": 1,
        "min_app_version": "0.1.0",
        "printers": [
            {
                "id": "k1",
                "name": "Creality K1",
                "photo": "img/k1.jpg",
                "identify": [{ "klipper_hostname": "k1-printer" }, { "model": "shared" }],
                "recipes": [
                    { "when": { "state": "modded:moonraker" }, "recipe": "install" },
                    { "when": { "state": "stock" }, "recipe": "stock" }
                ],
                "restore": "install",
                "fallback": { "refuse": true, "doc": K1_DOC },
                "verified": { "by": "helixscreen", "date": "2026-10-01", "firmware": "1.3.3.46" }
            },
            {
                "id": "k2",
                "name": "Creality K2",
                "identify": [{ "model": "shared" }],
                "recipes": [{ "when": { "state": "stock" }, "recipe": "stock" }],
                "restore": "stock",
                "fallback": { "refuse": true, "doc": "https://helixscreen.org/guide/install-k2/" }
            },
            {
                "id": "pi",
                "name": "Raspberry Pi",
                "photo": "printers/generic-corexy.png",
                "identify": [{ "klipper_hostname": "pi-box" }],
                "recipes": [{ "when": { "state": "modded:moonraker" }, "recipe": "shell" }],
                "restore": "shell",
                "fallback": { "refuse": true, "doc": "https://helixscreen.org/guide/install-generic/" }
            }
        ],
        "artifacts": {},
        "recipes": {
            "install": [
                { "type": "info", "text": "Welcome", "image": "img/welcome.png" },
                { "type": "ask", "fact": "screen", "question": "What does the screen show?",
                  "choices": [{ "value": "home", "label": "Home", "image": "img/home.png" },
                              { "value": "error", "label": "An error" }] },
                { "type": "ssh_login", "logins": [{ "user": "root", "password": "wrong-default" }],
                  "ask_if_failed": true },
                { "type": "moonraker_gcode", "script": "DISPLAY_OFF HELIX=1", "commits": true }
            ],
            "shell": [
                { "type": "ssh_login", "logins": [{ "user": "root", "password": PASSWORD }],
                  "ask_if_failed": true },
                { "type": "ssh_run", "command": "sh /tmp/setup.sh", "timeout_s": 60, "commits": true }
            ],
            "stock": [
                { "type": "info", "text": "Changing the printer", "commits": true },
                { "type": "require", "fact": "stock_version", "range": ">=2",
                  "doc": "https://helixscreen.org/guide/supported-printers/" }
            ]
        }
    })
}

/// Writes the signed manifest into `dir` and returns its path.
fn write_manifest(dir: &Path, tamper: bool) -> String {
    let bytes = serde_json::to_vec(&manifest_json()).unwrap();
    let sig = sign_list(&bytes);
    let mut on_disk = bytes.clone();
    if tamper {
        on_disk[10] ^= 0x01;
    }
    let path = dir.join("manifest.json");
    write_signed(&path, &on_disk, sig);
    path.to_string_lossy().into_owned()
}

fn facts(v: Value) -> Facts {
    serde_json::from_value(v).unwrap()
}

struct Fixed(Vec<Candidate>);

#[async_trait]
impl Discovery for Fixed {
    async fn discover(&self, _env: &Env, _progress: &SearchProgress) -> Vec<Candidate> {
        self.0.clone()
    }
}

fn found() -> Vec<Candidate> {
    vec![
        Candidate::new(
            Host::new(ADDR),
            facts(
                json!({ "has_moonraker": true, "klipper_hostname": "k1-printer", "serial": "SN42" }),
            ),
        ),
        Candidate::new(Host::new(OTHER), facts(json!({ "model": "shared" }))),
        Candidate::new(
            Host::new("192.168.1.52"),
            facts(json!({ "model": "toaster" })),
        ),
    ]
}

struct Fakes {
    moonraker: Arc<FakeMoonraker>,
    net: Arc<FakeNet>,
    ssh: FakeSsh,
    fetch: Arc<FakeFetch>,
}

impl Fakes {
    fn new() -> Self {
        let moonraker = FakeMoonraker::new();
        moonraker.set_json(
            ADDR,
            "/printer/objects/query?print_stats",
            json!({"status": {"print_stats": {"state": "standby"}}}),
        );
        Fakes {
            moonraker: Arc::new(moonraker),
            net: Arc::new(FakeNet::new()),
            ssh: FakeSsh::new(),
            fetch: Arc::new(FakeFetch::new()),
        }
    }
    fn env(&self) -> Env {
        Env {
            moonraker: self.moonraker.clone(),
            ssh: Arc::new(self.ssh.clone()),
            drives: Arc::new(FakeDrives::new()),
            fetch: self.fetch.clone(),
            clock: Arc::new(FakeClock::new()),
            net: self.net.clone(),
            serial: Arc::new(FakeSerial::new()),
        }
    }
}

fn core(f: &Fakes, data: &Path, manifest: Option<String>) -> AppCore {
    AppCore::new(config(f, data, manifest))
}

fn config(f: &Fakes, data: &Path, manifest: Option<String>) -> AppConfig {
    AppConfig {
        data_dir: data.to_path_buf(),
        env: f.env(),
        discovery: Arc::new(Fixed(found())),
        list_keys: list_keys(),
        manifest_location: manifest,
        channel_override: None,
        release_keys: helix_installer_core::keys::RELEASE_KEYS.clone(),
        app_version: "0.1.0".into(),
        log: None,
    }
}

fn core_with_log(f: &Fakes, data: &Path, manifest: Option<String>, log: Arc<AppLog>) -> AppCore {
    AppCore::new(AppConfig {
        log: Some(log),
        ..config(f, data, manifest)
    })
}

fn kind<T: std::fmt::Debug>(r: Result<T, CommandError>) -> ErrorKind {
    r.expect_err("expected an error").kind
}

/// Advances past every `Progress` event.
async fn settle(c: &AppCore, run: &str, input: Option<Input>) -> Event {
    let mut ev = c.advance(run, input).await.unwrap().event;
    for _ in 0..100 {
        match ev {
            Event::Progress { .. } => ev = c.advance(run, None).await.unwrap().event,
            other => return other,
        }
    }
    panic!("the run kept reporting progress");
}

#[tokio::test]
async fn without_a_verified_manifest_every_printer_command_says_so() {
    let f = Fakes::new();
    let data = tempfile::tempdir().unwrap();
    let c = core(&f, data.path(), None);
    assert_eq!(kind(c.printers().await), ErrorKind::NoPrinterList);
    assert_eq!(kind(c.discover().await), ErrorKind::NoPrinterList);
    assert_eq!(
        kind(c.add_manual_host(ADDR).await),
        ErrorKind::NoPrinterList
    );

    let src = tempfile::tempdir().unwrap();
    let tampered = core(&f, data.path(), Some(write_manifest(src.path(), true)));
    let err = tampered
        .printers()
        .await
        .expect_err("a tampered manifest loaded");
    assert_eq!(err.kind, ErrorKind::NoPrinterList);
    assert!(err.message.contains("signature"), "{}", err.message);
}

const LIST_URL: &str = "https://releases.example.test/installer/manifest.json";

/// Serves `bytes` at `LIST_URL` with its signatures, made at `signed_at`.
fn serve_list(f: &Fakes, bytes: Vec<u8>, signed_at: u64) {
    let sig = sign_list_at(&bytes, signed_at).into_bytes();
    f.fetch.add(&signatures_location(LIST_URL, &bytes), sig);
    f.fetch.add(LIST_URL, bytes);
}

/// The printer list served at `LIST_URL`, its first requests failing with `failures`, and an
/// app that logs.
fn served_list(f: &Fakes, data: &Path, logs: &Path, failures: Vec<TransportError>) -> AppCore {
    let bytes = serde_json::to_vec(&manifest_json()).unwrap();
    serve_list(f, bytes, SIGNED_AT);
    f.fetch.fail(LIST_URL, failures);
    let log = Arc::new(AppLog::open(logs, std::time::SystemTime::now()).unwrap());
    core_with_log(f, data, Some(LIST_URL.into()), log)
}

fn list_requests(f: &Fakes) -> usize {
    f.fetch.requests().iter().filter(|u| *u == LIST_URL).count()
}

#[tokio::test]
async fn a_printer_list_that_cannot_be_reached_is_tried_once_more() {
    let why = || TransportError::Unreachable(Some("dns error: no such host".into()));
    let (data, logs) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let f = Fakes::new();
    let c = served_list(&f, data.path(), logs.path(), vec![why()]);
    assert_eq!(c.printers().await.unwrap().len(), 3);
    assert_eq!(list_requests(&f), 2);

    // Twice: the list is not there, and the message and the log both say why.
    let (data, logs) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let f = Fakes::new();
    let c = served_list(&f, data.path(), logs.path(), vec![why(), why()]);
    let err = c.printers().await.unwrap_err();
    assert_eq!(err.kind, ErrorKind::NoPrinterList);
    assert!(
        err.message.contains("dns error: no such host"),
        "{}",
        err.message
    );
    assert_eq!(list_requests(&f), 2);
    let log = std::fs::read_dir(logs.path())
        .unwrap()
        .map(|e| std::fs::read_to_string(e.unwrap().path()).unwrap())
        .collect::<String>();
    assert_eq!(
        log.lines()
            .filter(|l| l.contains(&format!("could not fetch {LIST_URL}"))
                && l.contains("dns error: no such host"))
            .count(),
        2,
        "{log}"
    );

    // An answer from the server is not a network failure: it is not asked again.
    let (data, logs) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let f = Fakes::new();
    let c = served_list(
        &f,
        data.path(),
        logs.path(),
        vec![TransportError::Http(503)],
    );
    assert_eq!(kind(c.printers().await), ErrorKind::NoPrinterList);
    assert_eq!(list_requests(&f), 1);
}

#[tokio::test]
async fn an_oversized_printer_list_or_signatures_file_is_refused() {
    let mut bytes = serde_json::to_vec(&manifest_json()).unwrap();
    bytes.resize(4 << 20, b' ');
    let mut over = bytes.clone();
    over.push(b' ');
    for (list, loads) in [(bytes, true), (over, false)] {
        let f = Fakes::new();
        serve_list(&f, list, SIGNED_AT);
        let data = tempfile::tempdir().unwrap();
        let read = core(&f, data.path(), Some(LIST_URL.into()))
            .printers()
            .await;
        assert_eq!(read.is_ok(), loads, "{read:?}");
    }

    // A line with an unknown algorithm tag is allowed, so only its size refuses this file.
    let bytes = serde_json::to_vec(&manifest_json()).unwrap();
    let good = sign_list(&bytes);
    let room = (64 * 1024 - good.len()) / 4 * 4;
    for (filler, loads) in [(room, true), (room + 4, false)] {
        let f = Fakes::new();
        let sig = format!("{good}{}", "A".repeat(filler));
        f.fetch
            .add(&signatures_location(LIST_URL, &bytes), sig.into_bytes());
        f.fetch.add(LIST_URL, bytes.clone());
        let data = tempfile::tempdir().unwrap();
        let read = core(&f, data.path(), Some(LIST_URL.into()))
            .printers()
            .await;
        assert_eq!(read.is_ok(), loads, "{read:?}");
    }
}

#[tokio::test]
async fn an_app_update_needs_a_readable_signatures_file_and_a_version_newer_than_the_app() {
    let url = "https://releases.example.test/installer/app/9.0.0/app.AppImage";
    let bundle = AppBundle::LinuxX64AppImage;
    let bytes = b"an app bundle".to_vec();
    let signed = |version| sign_app(&bytes, version, bundle.target(), bundle.kind());
    let good = signed("9.0.0");
    let room = (64 * 1024 - good.len()) / 4 * 4;
    let filled = |n| Some(format!("{good}{}", "A".repeat(n)));
    // The app these offers reach is 0.1.0.
    for (offered, sig, passes) in [
        ("9.0.0", Some(good.clone()), true),
        ("9.0.0", filled(room), true),
        ("9.0.0", filled(room + 4), false),
        ("9.0.0", None, false),
        ("0.1.0", Some(signed("0.1.0")), false),
    ] {
        let f = Fakes::new();
        if let Some(sig) = sig {
            f.fetch
                .add(&signatures_location(url, &bytes), sig.into_bytes());
        }
        let data = tempfile::tempdir().unwrap();
        let read = core(&f, data.path(), None)
            .verify_app_update(url, bytes.clone(), offered, bundle)
            .await;
        match read {
            Ok(app) => assert!(passes && app.bytes() == bytes),
            Err(e) => assert!(!passes && e.kind == ErrorKind::UpdateRefused, "{e:?}"),
        }
    }
}

#[tokio::test]
async fn a_withdrawn_list_served_again_is_refused_and_the_newer_cached_one_serves() {
    let f = Fakes::new();
    let data = tempfile::tempdir().unwrap();
    let mut newer = manifest_json();
    newer["printers"].as_array_mut().unwrap().truncate(1);
    serve_list(&f, serde_json::to_vec(&newer).unwrap(), SIGNED_AT + 1);
    let url = || Some(LIST_URL.to_string());
    let printers = core(&f, data.path(), url()).printers().await.unwrap();
    assert_eq!(printers.len(), 1);

    serve_list(&f, serde_json::to_vec(&manifest_json()).unwrap(), SIGNED_AT);
    let printers = core(&f, data.path(), url()).printers().await.unwrap();
    assert_eq!(printers.len(), 1);
}

#[tokio::test]
async fn a_verified_manifest_is_cached_for_the_next_launch() {
    let f = Fakes::new();
    let data = tempfile::tempdir().unwrap();
    let src = tempfile::tempdir().unwrap();
    let c = core(&f, data.path(), Some(write_manifest(src.path(), false)));
    let printers = c.printers().await.unwrap();
    assert_eq!(
        printers.iter().map(|p| p.id.as_str()).collect::<Vec<_>>(),
        ["k1", "k2", "pi"]
    );
    assert_eq!(printers[0].photo.as_deref(), Some("img/k1.jpg"));
    assert_eq!(printers[0].verified.as_ref().unwrap().firmware, "1.3.3.46");

    let offline = core(&f, data.path(), None);
    assert_eq!(offline.printers().await.unwrap().len(), 3);
}

#[tokio::test]
async fn a_list_for_a_newer_installer_says_so_and_never_falls_back_to_the_cache() {
    let f = Fakes::new();
    let data = tempfile::tempdir().unwrap();
    let src = tempfile::tempdir().unwrap();
    let cached = core(&f, data.path(), Some(write_manifest(src.path(), false)));
    assert_eq!(cached.printers().await.unwrap().len(), 3);

    let mut v = manifest_json();
    v["min_app_version"] = json!("0.2.0");
    let bytes = serde_json::to_vec(&v).unwrap();
    let newer = tempfile::tempdir().unwrap();
    write_signed(
        &newer.path().join("manifest.json"),
        &bytes,
        sign_list(&bytes),
    );
    let location = newer
        .path()
        .join("manifest.json")
        .to_string_lossy()
        .into_owned();

    let c = core(&f, data.path(), Some(location));
    let err = c.printers().await.unwrap_err();
    assert_eq!(err.kind, ErrorKind::TooNew);
    assert!(err.message.contains("0.2.0"), "{}", err.message);
    assert_eq!(kind(c.discover().await), ErrorKind::TooNew);
}

#[tokio::test]
async fn discover_names_each_printer_and_what_can_be_done_with_it() {
    let f = Fakes::new();
    let data = tempfile::tempdir().unwrap();
    let src = tempfile::tempdir().unwrap();
    let c = core(&f, data.path(), Some(write_manifest(src.path(), false)));
    let found = c.discover().await.unwrap();
    assert_eq!(found.len(), 3);

    assert_eq!(found[0].key, "SN42");
    assert_eq!(found[0].address, ADDR);
    assert_eq!(found[0].name, "Creality K1");
    assert_eq!(found[0].status, CandidateStatus::Ready);
    assert_eq!(found[0].printer_id.as_deref(), Some("k1"));
    assert_eq!(found[0].host_name.as_deref(), Some("k1-printer"));
    assert_eq!(found[1].host_name, None);

    assert_eq!(found[1].status, CandidateStatus::Choose);
    assert_eq!(
        found[1]
            .choices
            .iter()
            .map(|p| p.id.as_str())
            .collect::<Vec<_>>(),
        ["k1", "k2"]
    );

    assert_eq!(found[2].status, CandidateStatus::Unsupported);
    assert_eq!(found[2].name, "toaster");
    assert!(found[2].doc.is_some());
}

/// A Klipper host the manifest knows only as a Raspberry Pi, whose objects are a Voron 2.4's.
fn voron_on_a_pi() -> Candidate {
    let raw: Value =
        serde_json::from_slice(&std::fs::read(fixture("detect/voron24_afc.json")).unwrap())
            .unwrap();
    Candidate::new(
        Host::new("192.168.1.60"),
        facts(json!({
            "has_moonraker": true,
            "klipper_hostname": "pi-box",
            "klipper_objects": raw["objects_list"]["objects"],
            "klipper_kinematics": "corexy",
        })),
    )
}

fn core_finding(
    f: &Fakes,
    data: &Path,
    manifest: Option<String>,
    found: Vec<Candidate>,
) -> AppCore {
    AppCore::new(AppConfig {
        discovery: Arc::new(Fixed(found)),
        ..config(f, data, manifest)
    })
}

/// Database versions synced before and after the built-in copy.
const OLDER_DB: &str = "2.0.20200101000000";
const NEWER_DB: &str = "2.0.99991231235959";

/// Writes a signed printer database beside the manifest in `dir`, naming any host called
/// `pi-box` a "Toaster 3000".
fn write_printer_db(dir: &Path, version: &str, tamper: bool) {
    let bytes = serde_json::to_vec(&json!({"version": version, "printers": [{
        "id": "toaster", "name": "Toaster 3000", "image": "generic-corexy.png",
        "heuristics": [{"type": "hostname_match", "field": "hostname", "pattern": "pi-box",
                        "confidence": 90}],
    }]}))
    .unwrap();
    let sig = sign_db(&bytes);
    let mut on_disk = bytes;
    if tamper {
        on_disk.push(b' ');
    }
    write_signed(&dir.join("printer_database.json"), &on_disk, sig);
}

#[tokio::test]
async fn a_found_printer_is_named_by_the_built_in_database_and_shows_its_picture_first() {
    let f = Fakes::new();
    let data = tempfile::tempdir().unwrap();
    let src = tempfile::tempdir().unwrap();
    let c = core_finding(
        &f,
        data.path(),
        Some(write_manifest(src.path(), false)),
        vec![
            voron_on_a_pi(),
            Candidate::new(
                Host::new("192.168.1.61"),
                facts(json!({ "has_moonraker": true, "klipper_hostname": "pi-box" })),
            ),
        ],
    );
    let found = c.discover().await.unwrap();
    assert_eq!(found[0].printer_id.as_deref(), Some("pi"));
    assert_eq!(found[0].model.as_deref(), Some("Voron 2.4"));
    assert_eq!(
        found[0].photos,
        ["printers/voron-v2.png", "printers/generic-corexy.png"]
    );
    assert_eq!(found[0].photo.as_deref(), Some("printers/voron-v2.png"));
    // Nothing in the database matches a bare host name, so it keeps the manifest's picture.
    assert_eq!(found[1].printer_id.as_deref(), Some("pi"));
    assert_eq!(found[1].model, None);
    assert_eq!(found[1].photos, ["printers/generic-corexy.png"]);
}

#[tokio::test]
async fn a_run_shows_its_card_picture_and_model_and_keeps_them_after_a_restart() {
    let f = Fakes::new();
    let data = tempfile::tempdir().unwrap();
    let src = tempfile::tempdir().unwrap();
    let manifest = write_manifest(src.path(), false);
    let c = core_finding(
        &f,
        data.path(),
        Some(manifest.clone()),
        vec![voron_on_a_pi()],
    );
    let card = c.discover().await.unwrap().remove(0);
    assert_eq!(card.model.as_deref(), Some("Voron 2.4"));
    let run = c.start_run(&card.key, None).await.unwrap();
    let shown = c.advance(&run, None).await.unwrap().run;
    assert_eq!(shown.model, card.model);
    assert_eq!(shown.photos, card.photos);

    let reopened = core(&f, data.path(), Some(manifest));
    let shown = reopened.advance(&run, None).await.unwrap().run;
    assert_eq!(shown.model, card.model);
    assert_eq!(shown.photos, card.photos);
}

#[tokio::test]
async fn a_run_saved_before_runs_kept_pictures_opens_with_its_printer_picture() {
    let f = Fakes::new();
    let data = tempfile::tempdir().unwrap();
    let src = tempfile::tempdir().unwrap();
    let manifest = write_manifest(src.path(), false);
    let c = core_finding(
        &f,
        data.path(),
        Some(manifest.clone()),
        vec![voron_on_a_pi()],
    );
    let card = c.discover().await.unwrap().remove(0);
    let run = c.start_run(&card.key, None).await.unwrap();
    c.advance(&run, None).await.unwrap();
    // The run as an older installer saved it: no model and no pictures.
    let path = data.path().join("runs").join(format!("{run}.json"));
    let mut saved: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    let fields = saved.as_object_mut().unwrap();
    assert!(fields.remove("model").is_some() && fields.remove("photos").is_some());
    std::fs::write(&path, serde_json::to_vec(&saved).unwrap()).unwrap();

    let reopened = core(&f, data.path(), Some(manifest));
    let shown = reopened.advance(&run, None).await.unwrap().run;
    assert_eq!(shown.model, None);
    assert_eq!(shown.photos, ["printers/generic-corexy.png"]);
}

#[tokio::test]
async fn a_run_on_a_model_the_user_picked_shows_that_model_picture() {
    let f = Fakes::new();
    let data = tempfile::tempdir().unwrap();
    let src = tempfile::tempdir().unwrap();
    let c = core(&f, data.path(), Some(write_manifest(src.path(), false)));
    let silent = c.add_manual_host("10.0.0.10").await.unwrap();
    assert!(silent.photos.is_empty());
    let run = c.start_run(&silent.key, Some("k1")).await.unwrap();
    let shown = c.advance(&run, None).await.unwrap().run;
    assert_eq!(shown.model, None);
    assert_eq!(shown.photos, ["img/k1.jpg"]);
}

#[tokio::test]
async fn the_published_database_wins_and_is_kept_for_offline_use() {
    let f = Fakes::new();
    let data = tempfile::tempdir().unwrap();
    let src = tempfile::tempdir().unwrap();
    let manifest = write_manifest(src.path(), false);
    write_printer_db(src.path(), NEWER_DB, false);
    let c = core_finding(&f, data.path(), Some(manifest), vec![voron_on_a_pi()]);
    let found = c.discover().await.unwrap();
    assert_eq!(found[0].model.as_deref(), Some("Toaster 3000"));
    // Its picture is the manifest's for this printer too, so it is tried once.
    assert_eq!(found[0].photos, ["printers/generic-corexy.png"]);

    let offline = core_finding(&f, data.path(), None, vec![voron_on_a_pi()]);
    assert_eq!(
        offline.discover().await.unwrap()[0].model.as_deref(),
        Some("Toaster 3000")
    );
}

#[tokio::test]
async fn a_published_database_older_than_the_built_in_one_is_not_used() {
    let f = Fakes::new();
    let data = tempfile::tempdir().unwrap();
    let src = tempfile::tempdir().unwrap();
    let manifest = write_manifest(src.path(), false);
    write_printer_db(src.path(), OLDER_DB, false);
    let c = core_finding(&f, data.path(), Some(manifest), vec![voron_on_a_pi()]);
    assert_eq!(
        c.discover().await.unwrap()[0].model.as_deref(),
        Some("Voron 2.4")
    );
}

#[tokio::test]
async fn a_published_database_that_fails_its_signature_is_not_used() {
    let f = Fakes::new();
    let data = tempfile::tempdir().unwrap();
    let src = tempfile::tempdir().unwrap();
    let manifest = write_manifest(src.path(), false);
    write_printer_db(src.path(), NEWER_DB, true);
    let c = core_finding(&f, data.path(), Some(manifest), vec![voron_on_a_pi()]);
    assert_eq!(
        c.discover().await.unwrap()[0].model.as_deref(),
        Some("Voron 2.4")
    );
}

#[tokio::test]
async fn start_run_refuses_what_it_cannot_start() {
    let f = Fakes::new();
    let data = tempfile::tempdir().unwrap();
    let src = tempfile::tempdir().unwrap();
    let c = core(&f, data.path(), Some(write_manifest(src.path(), false)));
    assert_eq!(
        kind(c.start_run("nobody", None).await),
        ErrorKind::UnknownPrinter
    );
    c.discover().await.unwrap();
    assert_eq!(kind(c.start_run(OTHER, None).await), ErrorKind::ChooseModel);
    let err = c.start_run("192.168.1.52", None).await.unwrap_err();
    assert_eq!(err.kind, ErrorKind::Unsupported);
    assert!(err.doc.is_some());
    // The printer answers as a K1, so picking a K2 for it is refused.
    let err = c.start_run("SN42", Some("k2")).await.unwrap_err();
    assert_eq!(err.kind, ErrorKind::Unsupported);
    assert_eq!(
        kind(c.advance("no-such-run", None).await),
        ErrorKind::UnknownRun
    );
    assert_eq!(
        kind(c.export_bundle("no-such-run", true).await),
        ErrorKind::UnknownRun
    );
}

#[tokio::test]
async fn a_typed_address_finds_moonraker_on_the_web_port_when_7125_is_shut() {
    let f = Fakes::new();
    f.moonraker.set_printer_info(
        "10.0.0.9",
        json!({ "hostname": "k1-printer", "state": "ready" }),
    );
    f.moonraker.serve_on_port("10.0.0.9", 80);
    let data = tempfile::tempdir().unwrap();
    let src = tempfile::tempdir().unwrap();
    let c = core(&f, data.path(), Some(write_manifest(src.path(), false)));

    let found = c.add_manual_host("10.0.0.9").await.unwrap();
    assert!(found.answered);
    assert_eq!(found.status, CandidateStatus::Ready);
}

#[tokio::test]
async fn a_typed_address_is_probed_and_can_be_started_as_a_picked_model() {
    let f = Fakes::new();
    f.moonraker.set_printer_info(
        "10.0.0.9",
        json!({ "hostname": "k1-printer", "state": "ready" }),
    );
    let data = tempfile::tempdir().unwrap();
    let src = tempfile::tempdir().unwrap();
    let c = core(&f, data.path(), Some(write_manifest(src.path(), false)));

    assert_eq!(
        kind(c.add_manual_host("printer.local!").await),
        ErrorKind::NotAnAddress
    );

    let answering = c.add_manual_host(" 10.0.0.9 ").await.unwrap();
    assert!(answering.answered);
    assert_eq!(answering.status, CandidateStatus::Ready);
    assert_eq!(answering.name, "Creality K1");

    let silent = c.add_manual_host("10.0.0.10").await.unwrap();
    assert!(!silent.answered);
    assert_eq!(silent.status, CandidateStatus::NoAnswer);
    assert_eq!(
        kind(c.start_run(&silent.key, None).await),
        ErrorKind::ChooseModel
    );
    let run = c.start_run(&silent.key, Some("k1")).await.unwrap();
    let view = c.advance(&run, None).await.unwrap();
    assert_eq!(view.run.printer_name, "Creality K1");
    assert!(matches!(view.event, Event::NeedInput(Prompt::Info { .. })));
}

#[tokio::test]
async fn a_runs_busy_view_is_readable_once_it_has_run_a_step() {
    let f = Fakes::new();
    let data = tempfile::tempdir().unwrap();
    let src = tempfile::tempdir().unwrap();
    let c = core(&f, data.path(), Some(write_manifest(src.path(), false)));
    c.discover().await.unwrap();
    let run = c.start_run("SN42", None).await.unwrap();
    assert_eq!(c.run_busy("no-such-run"), None);

    c.advance(&run, None).await.unwrap();
    let busy = c.run_busy(&run).expect("the run's busy view");
    assert!(!busy.stages.is_empty(), "{busy:?}");
}

#[tokio::test]
async fn a_full_run_through_the_commands_reaches_done_and_keeps_the_password_out() {
    let f = Fakes::new();
    f.ssh.accept(ADDR, "root", PASSWORD);
    f.ssh.on_command(
        "id -u",
        ExecOutput {
            stdout: "0\n".into(),
            stderr: String::new(),
            exit: 0,
        },
    );
    let data = tempfile::tempdir().unwrap();
    let src = tempfile::tempdir().unwrap();
    let c = core(&f, data.path(), Some(write_manifest(src.path(), false)));
    c.discover().await.unwrap();
    let run = c.start_run("SN42", None).await.unwrap();

    let view = c.advance(&run, None).await.unwrap();
    assert_eq!(view.run.step, 0);
    assert_eq!(view.run.total_steps, 4);
    assert_eq!(view.run.step_kind.as_deref(), Some("info"));
    assert!(!view.run.committed);
    assert_eq!(view.run.guide, K1_DOC);
    let wire = serde_json::to_value(&view).unwrap();
    assert_eq!(wire["event"]["event"], "need_input");
    assert_eq!(wire["event"]["prompt"], "info");
    assert_eq!(wire["event"]["image"], "img/welcome.png");

    match settle(&c, &run, Some(Input::Next)).await {
        Event::NeedInput(Prompt::Ask { choices, .. }) => assert_eq!(choices.len(), 2),
        other => panic!("expected the question, got {other:?}"),
    }
    let login = |password: &str| Input::Login(Login::new("root", password));
    assert!(matches!(
        settle(&c, &run, Some(Input::Choice("home".into()))).await,
        Event::NeedInput(Prompt::Login { .. })
    ));
    assert!(matches!(
        settle(&c, &run, Some(login("not-it"))).await,
        Event::NeedInput(Prompt::Login { .. })
    ));
    assert!(matches!(
        settle(&c, &run, Some(login(PASSWORD))).await,
        Event::Done
    ));
    assert_eq!(
        f.moonraker.gcodes(),
        vec![(ADDR.to_string(), "DISPLAY_OFF HELIX=1".to_string())]
    );

    let bundle = c.export_bundle(&run, false).await.unwrap();
    assert!(
        bundle.contains("DISPLAY_OFF") || bundle.contains("moonraker_gcode"),
        "{bundle}"
    );
    assert!(!bundle.contains(PASSWORD), "{bundle}");
    assert!(bundle.contains(ADDR), "{bundle}");
    let masked = c.export_bundle(&run, true).await.unwrap();
    assert!(!masked.contains(ADDR), "{masked}");
    assert!(!masked.contains("SN42"), "{masked}");
    assert!(c.unfinished_runs().await.is_empty());
}

#[tokio::test]
async fn a_committed_failure_is_listed_and_resumes_in_a_new_app() {
    let f = Fakes::new();
    let data = tempfile::tempdir().unwrap();
    let src = tempfile::tempdir().unwrap();
    let manifest = write_manifest(src.path(), false);
    let c = core(&f, data.path(), Some(manifest.clone()));
    let silent = c.add_manual_host("10.0.0.10").await.unwrap();
    let run = c.start_run(&silent.key, Some("k1")).await.unwrap();
    c.advance(&run, None).await.unwrap();
    let view = c.advance(&run, Some(Input::Next)).await.unwrap();
    match &view.event {
        Event::Failed {
            committed: true,
            step: 1,
            help: Some(help),
            ..
        } => assert_eq!(help, "https://helixscreen.org/guide/supported-printers/"),
        other => panic!("expected a committed failure, got {other:?}"),
    }
    assert!(view.run.committed);
    assert_eq!(view.run.step_kind.as_deref(), Some("require"));

    let listed = c.unfinished_runs().await;
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].run_id, run);
    assert_eq!(listed[0].printer_name, "Creality K1");
    assert_eq!(listed[0].step, 1);
    assert_eq!(listed[0].total_steps, Some(2));
    assert!(listed[0].committed);
    assert!(listed[0].reason.is_some());

    let reopened = core(&f, data.path(), Some(manifest));
    assert!(matches!(
        reopened.advance(&run, None).await.unwrap().event,
        Event::Failed {
            committed: true,
            ..
        }
    ));
    let bundle = reopened.export_bundle(&run, true).await.unwrap();
    assert!(bundle.contains("passed the point of no return"), "{bundle}");
}

#[tokio::test]
async fn record_mode_masks_the_serial_and_unknown_keys_are_errors() {
    let f = Fakes::new();
    let data = tempfile::tempdir().unwrap();
    let src = tempfile::tempdir().unwrap();
    let c = core(&f, data.path(), Some(write_manifest(src.path(), false)));
    c.discover().await.unwrap();
    let json = c.record_printer("SN42").await.unwrap();
    assert!(!json.contains("SN42"), "{json}");
    assert!(json.contains("k1-printer"), "{json}");
    assert_eq!(
        kind(c.record_printer("nobody").await),
        ErrorKind::UnknownPrinter
    );
}

#[test]
fn errors_cross_to_the_ui_as_a_kind_and_a_message() {
    let e = CommandError::new(ErrorKind::UnknownRun, "gone");
    assert_eq!(
        serde_json::to_value(&e).unwrap(),
        json!({ "kind": "unknown_run", "message": "gone", "doc": null })
    );
}

#[test]
fn pictures_are_relative_to_the_img_directory_beside_the_printer_list() {
    let f = Fakes::new();
    let data = tempfile::tempdir().unwrap();
    let remote = core(
        &f,
        data.path(),
        Some("https://helixscreen.org/installer/v1/manifest.json".into()),
    );
    assert_eq!(
        remote.app_info().image_base.as_deref(),
        Some("https://helixscreen.org/installer/v1/img/")
    );
    assert_eq!(remote.app_info().version, "0.1.0");
    let local = core(&f, data.path(), Some("/tmp/manifest.json".into()));
    assert_eq!(local.app_info().image_base, None);
}

#[tokio::test]
async fn the_support_bundle_carries_what_the_printer_printed() {
    let f = Fakes::new();
    f.ssh.accept("10.0.0.9", "root", PASSWORD);
    f.ssh.on_command(
        "id -u",
        ExecOutput {
            stdout: "0\n".into(),
            stderr: String::new(),
            exit: 0,
        },
    );
    f.moonraker.set_printer_info(
        "10.0.0.9",
        json!({ "hostname": "pi-box", "state": "ready" }),
    );
    let echoed = format!("setup: logging in with {PASSWORD}\n");
    f.ssh.script_job(vec![
        ("setup: unpacking the screen\n", None),
        (&echoed, None),
        ("setup: no space left on /home/pi\n", Some(1)),
    ]);
    let data = tempfile::tempdir().unwrap();
    let src = tempfile::tempdir().unwrap();
    let c = core(&f, data.path(), Some(write_manifest(src.path(), false)));
    let host = c.add_manual_host("10.0.0.9").await.unwrap();
    let run = c.start_run(&host.key, None).await.unwrap();
    let ev = settle(&c, &run, None).await;
    assert!(
        matches!(
            ev,
            Event::Failed {
                committed: true,
                ..
            }
        ),
        "{ev:?}"
    );
    let bundle = c.export_bundle(&run, false).await.unwrap();
    let (_, printer_side) = bundle
        .split_once("printer-side job log:\n")
        .expect("the bundle has a job log section");
    assert!(
        printer_side.contains("setup: unpacking the screen"),
        "{bundle}"
    );
    assert!(
        printer_side.contains("setup: no space left on /home/pi"),
        "{bundle}"
    );
    assert!(!bundle.contains(PASSWORD), "{bundle}");
}

/// A K1 run started on a printer that answers nothing, stopped at its first prompt: nothing
/// on the printer has changed.
async fn run_before_commit(c: &AppCore) -> String {
    let silent = c.add_manual_host("10.0.0.10").await.unwrap();
    let run = c.start_run(&silent.key, Some("k1")).await.unwrap();
    c.advance(&run, None).await.unwrap();
    run
}

#[tokio::test]
async fn a_run_that_changed_nothing_can_be_dismissed_for_good() {
    let f = Fakes::new();
    let data = tempfile::tempdir().unwrap();
    let src = tempfile::tempdir().unwrap();
    let manifest = write_manifest(src.path(), false);
    let c = core(&f, data.path(), Some(manifest.clone()));
    let run = run_before_commit(&c).await;
    assert_eq!(c.unfinished_runs().await.len(), 1);

    c.dismiss_run(&run).await.unwrap();
    assert!(c.unfinished_runs().await.is_empty());
    assert!(matches!(
        c.advance(&run, None).await.unwrap().event,
        Event::Refused {
            cancelled: true,
            ..
        }
    ));
    let reopened = core(&f, data.path(), Some(manifest));
    assert!(reopened.unfinished_runs().await.is_empty());
    assert_eq!(
        kind(c.dismiss_run("no-such-run").await),
        ErrorKind::UnknownRun
    );
}

#[tokio::test]
async fn a_run_that_changed_the_printer_cannot_be_dismissed() {
    let f = Fakes::new();
    let data = tempfile::tempdir().unwrap();
    let src = tempfile::tempdir().unwrap();
    let manifest = write_manifest(src.path(), false);
    let c = core(&f, data.path(), Some(manifest.clone()));
    let run = run_before_commit(&c).await;
    c.advance(&run, Some(Input::Next)).await.unwrap();

    assert_eq!(kind(c.dismiss_run(&run).await), ErrorKind::RunCommitted);
    // Not even from an app that has not opened the run yet.
    let reopened = core(&f, data.path(), Some(manifest));
    assert_eq!(
        kind(reopened.dismiss_run(&run).await),
        ErrorKind::RunCommitted
    );
    let listed = reopened.unfinished_runs().await;
    assert_eq!(listed.len(), 1);
    assert!(listed[0].committed);
}

#[tokio::test]
async fn a_run_holding_moonraker_on_an_unreachable_printer_can_be_forgotten_after_a_failed_start() {
    const START: &str = "/etc/init.d/S56moonraker_service start";
    let f = Fakes::new();
    let data = tempfile::tempdir().unwrap();
    let src = tempfile::tempdir().unwrap();
    let manifest = write_manifest(src.path(), false);
    let c = core(&f, data.path(), Some(manifest.clone()));
    let run = run_before_commit(&c).await;
    // The app closed while a backup held Moonraker.
    let file = data.path().join("runs").join(format!("{run}.json"));
    let mut saved: Value = serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap();
    saved["moonraker_stopped"] = json!({ "start": START });
    std::fs::write(&file, serde_json::to_vec(&saved).unwrap()).unwrap();

    let c = core(&f, data.path(), Some(manifest));
    assert_eq!(kind(c.dismiss_run(&run).await), ErrorKind::MoonrakerStopped);
    assert_eq!(
        kind(c.forget_moonraker(&run).await),
        ErrorKind::MoonrakerStopped,
        "not before the installer has tried to start it"
    );
    assert_eq!(c.unfinished_runs().await[0].moonraker_start_by_hand, None);

    // The printer does not answer, so the start fails.
    let mut ev = c.advance(&run, None).await.unwrap().event;
    if let Event::NeedInput(Prompt::Login { .. }) = ev {
        ev = c
            .advance(&run, Some(Input::Login(Login::new("root", "pw"))))
            .await
            .unwrap()
            .event;
    }
    assert!(matches!(ev, Event::Failed { .. }), "{ev:?}");
    assert_eq!(
        c.unfinished_runs().await[0]
            .moonraker_start_by_hand
            .as_deref(),
        Some(START)
    );

    assert!(c.forget_moonraker(&run).await.unwrap(), "dismissed too");
    assert!(c.unfinished_runs().await.is_empty());
}

#[tokio::test]
async fn a_k_touch_on_usb_is_listed_as_connected_by_usb() {
    let mut m = manifest_json();
    m["printers"].as_array_mut().unwrap().push(json!({
        "id": "ktouch",
        "name": "BTT K-Touch",
        "identify": [{ "usb": "1a86:7522" }],
        "recipes": [{ "when": { "state": "stock" }, "recipe": "stock" }],
        "restore": "stock",
        "fallback": { "refuse": true, "doc": "https://helixscreen.org/1.1/guide/install-esp32/" }
    }));
    let src = tempfile::tempdir().unwrap();
    let bytes = serde_json::to_vec(&m).unwrap();
    let path = src.path().join("manifest.json");
    write_signed(&path, &bytes, sign_list(&bytes));
    let mut usb = found();
    usb.push(Candidate::new(
        Host::new("/dev/ttyUSB0"),
        facts(json!({ "usb": "1a86:7522" })),
    ));
    let f = Fakes::new();
    let data = tempfile::tempdir().unwrap();
    let c = AppCore::new(AppConfig {
        data_dir: data.path().to_path_buf(),
        env: f.env(),
        discovery: Arc::new(Fixed(usb)),
        list_keys: list_keys(),
        manifest_location: Some(path.to_string_lossy().into_owned()),
        channel_override: None,
        release_keys: helix_installer_core::keys::RELEASE_KEYS.clone(),
        app_version: "0.1.0".into(),
        log: None,
    });
    let views = c.discover().await.unwrap();
    let panel = views.iter().find(|v| v.address == "/dev/ttyUSB0").unwrap();
    assert_eq!(panel.connection, Connection::Usb);
    assert_eq!(panel.name, "BTT K-Touch");
    assert_eq!(panel.status, CandidateStatus::Ready);
    assert_eq!(
        serde_json::to_value(panel).unwrap()["connection"],
        json!("usb")
    );
    assert!(views
        .iter()
        .filter(|v| v.address != "/dev/ttyUSB0")
        .all(|v| v.connection == Connection::Network));
}

#[tokio::test]
async fn the_app_log_follows_a_run_with_timestamps_and_never_the_password() {
    let f = Fakes::new();
    f.ssh.accept(ADDR, "root", PASSWORD);
    f.ssh.on_command(
        "id -u",
        ExecOutput {
            stdout: "0\n".into(),
            stderr: String::new(),
            exit: 0,
        },
    );
    let data = tempfile::tempdir().unwrap();
    let src = tempfile::tempdir().unwrap();
    let logs = tempfile::tempdir().unwrap();
    let log = Arc::new(AppLog::open(logs.path(), std::time::SystemTime::now()).unwrap());
    let c = core_with_log(
        &f,
        data.path(),
        Some(write_manifest(src.path(), false)),
        log.clone(),
    );
    c.discover().await.unwrap();
    let run = c.start_run("SN42", None).await.unwrap();
    settle(&c, &run, None).await;
    settle(&c, &run, Some(Input::Next)).await;
    settle(&c, &run, Some(Input::Choice("home".into()))).await;
    let login = |password: &str| Input::Login(Login::new("root", password));
    settle(&c, &run, Some(login("not-it"))).await;
    assert!(matches!(
        settle(&c, &run, Some(login(PASSWORD))).await,
        Event::Done
    ));

    let text = log.contents();
    assert!(!text.contains(PASSWORD), "{text}");
    assert!(!text.contains("not-it"), "{text}");
    for line in text.lines() {
        let (stamp, _) = line.split_once(' ').unwrap_or_default();
        assert!(
            stamp.len() == 24 && stamp.ends_with('Z') && stamp.as_bytes()[10] == b'T',
            "an untimed line: {line:?}"
        );
    }
    assert!(text.contains(ADDR), "discovery is logged: {text}");
    assert!(text.contains(&run), "the run is logged: {text}");
    assert!(
        text.contains("moonraker_gcode"),
        "its steps are logged: {text}"
    );
    assert!(text.lines().last().unwrap().contains("done"), "{text}");

    let bundle = c.export_bundle(&run, true).await.unwrap();
    let (_, section) = bundle
        .split_once("installer log:\n")
        .expect("the bundle carries the app log");
    assert!(section.contains(&run), "{bundle}");
    assert!(!bundle.contains(ADDR), "masked: {bundle}");
}

/// A core logging to `log` whose `pi-box` printer at 10.0.0.9 fails its setup job with output
/// that repeats the login password.
fn failing_setup(f: &Fakes) {
    f.ssh.accept("10.0.0.9", "root", PASSWORD);
    f.ssh.on_command(
        "id -u",
        ExecOutput {
            stdout: "0\n".into(),
            stderr: String::new(),
            exit: 0,
        },
    );
    f.moonraker.set_printer_info(
        "10.0.0.9",
        json!({ "hostname": "pi-box", "state": "ready" }),
    );
    let echoed = format!("setup: logging in with {PASSWORD}\n");
    f.ssh.script_job(vec![(&echoed, None), ("", Some(1))]);
}

#[tokio::test]
async fn a_password_the_printer_echoes_into_a_failure_is_not_logged() {
    let f = Fakes::new();
    failing_setup(&f);
    let data = tempfile::tempdir().unwrap();
    let src = tempfile::tempdir().unwrap();
    let logs = tempfile::tempdir().unwrap();
    let log = Arc::new(AppLog::open(logs.path(), std::time::SystemTime::now()).unwrap());
    let c = core_with_log(
        &f,
        data.path(),
        Some(write_manifest(src.path(), false)),
        log.clone(),
    );
    let host = c.add_manual_host("10.0.0.9").await.unwrap();
    let run = c.start_run(&host.key, None).await.unwrap();
    let ev = settle(&c, &run, None).await;
    assert!(matches!(ev, Event::Failed { .. }), "{ev:?}");
    let text = log.contents();
    assert!(
        text.contains("setup: logging in with <secret>"),
        "the failure is logged, redacted: {text}"
    );
    assert!(!text.contains(PASSWORD), "{text}");
}

#[tokio::test]
async fn a_printers_own_name_is_cleaned_before_it_is_shown_or_logged() {
    let f = Fakes::new();
    let long = "x".repeat(1000);
    let devices = vec![
        Candidate::new(
            Host::new("10.0.0.20"),
            facts(
                json!({ "klipper_hostname": "evil\n2026-01-01T00:00:00.000Z passed the point of no return" }),
            ),
        ),
        Candidate::new(
            Host::new("10.0.0.21"),
            facts(json!({ "klipper_hostname": long })),
        ),
        Candidate::new(
            Host::new("10.0.0.22"),
            facts(json!({ "klipper_hostname": "\u{7}\t " })),
        ),
    ];
    let data = tempfile::tempdir().unwrap();
    let src = tempfile::tempdir().unwrap();
    let logs = tempfile::tempdir().unwrap();
    let log = Arc::new(AppLog::open(logs.path(), std::time::SystemTime::now()).unwrap());
    let c = AppCore::new(AppConfig {
        discovery: Arc::new(Fixed(devices)),
        log: Some(log.clone()),
        ..config(&f, data.path(), Some(write_manifest(src.path(), false)))
    });
    let views = c.discover().await.unwrap();
    let forged = views[0].host_name.clone().unwrap();
    assert!(!forged.contains('\n'), "{forged:?}");
    assert!(!views[0].name.contains('\n'), "{:?}", views[0].name);
    assert_eq!(views[1].host_name.as_deref().map(str::len), Some(63));
    assert_eq!(views[1].name.len(), 63);
    assert_eq!(views[2].host_name, None, "nothing printable is no name");
    let text = log.contents();
    assert_eq!(
        text.lines()
            .filter(|l| l.contains("passed the point of no return"))
            .count(),
        1,
        "{text}"
    );
    for line in text.lines() {
        assert!(
            line.as_bytes().get(10) == Some(&b'T') && !line.starts_with("2026-01-01"),
            "a forged line: {line:?}"
        );
    }
}

#[tokio::test]
async fn a_masked_bundle_leaves_out_the_other_runs_of_the_launch() {
    let f = Fakes::new();
    failing_setup(&f);
    let data = tempfile::tempdir().unwrap();
    let src = tempfile::tempdir().unwrap();
    let logs = tempfile::tempdir().unwrap();
    let log = Arc::new(AppLog::open(logs.path(), std::time::SystemTime::now()).unwrap());
    let c = core_with_log(
        &f,
        data.path(),
        Some(write_manifest(src.path(), false)),
        log.clone(),
    );
    c.discover().await.unwrap();
    let other = c.start_run("SN42", None).await.unwrap();
    settle(&c, &other, None).await;
    let host = c.add_manual_host("10.0.0.9").await.unwrap();
    let run = c.start_run(&host.key, None).await.unwrap();
    settle(&c, &run, None).await;
    assert!(log.contents().contains("SN42"), "the launch log names it");

    let masked = c.export_bundle(&run, true).await.unwrap();
    assert!(!masked.contains("SN42"), "{masked}");
    assert!(!masked.contains(&other), "{masked}");
    assert!(!masked.contains("k1-printer"), "{masked}");
    assert!(
        !masked.contains("pi-box"),
        "its own host name is masked: {masked}"
    );
    let (_, section) = masked.split_once("installer log:\n").unwrap();
    assert!(section.contains(&run), "{masked}");
}

#[tokio::test]
async fn the_run_carries_the_printers_own_name() {
    let f = Fakes::new();
    let data = tempfile::tempdir().unwrap();
    let src = tempfile::tempdir().unwrap();
    let c = core(&f, data.path(), Some(write_manifest(src.path(), false)));
    c.discover().await.unwrap();
    let run = c.start_run("SN42", None).await.unwrap();
    let view = c.advance(&run, None).await.unwrap();
    assert_eq!(view.run.host_name.as_deref(), Some("k1-printer"));
    assert_eq!(view.run.printer_name, "Creality K1");
}

fn printer(identify: Value) -> helix_installer_core::manifest::Printer {
    serde_json::from_value(json!({
        "id": "p", "name": "P", "identify": identify, "recipes": [],
        "fallback": { "refuse": true, "doc": "https://example.invalid/" }
    }))
    .unwrap()
}

#[test]
fn a_printer_view_carries_where_the_model_shows_its_address() {
    let mut p = printer(json!([]));
    assert_eq!(printer_view(&p).address_hint, None);
    p.address_hint = Some("Settings, then About".into());
    assert_eq!(
        printer_view(&p).address_hint.as_deref(),
        Some("Settings, then About")
    );
}

#[test]
fn a_printer_found_only_by_its_usb_id_is_marked_usb_only() {
    assert!(printer_view(&printer(json!([{ "usb": "1a86:7522" }]))).usb_only);
    assert!(!printer_view(&printer(json!([{ "cpu_arch": "mips" }]))).usb_only);
    assert!(
        !printer_view(&printer(
            json!([{ "usb": "1a86:7522" }, { "cpu_arch": "mips" }])
        ))
        .usb_only
    );
    assert!(!printer_view(&printer(json!([]))).usb_only);
}

#[test]
fn a_finished_update_names_the_version_it_installed() {
    let mut s = RunState::new("r", "p", "u", Host::new("h"), Facts::new());
    s.facts
        .insert("helix_updated_to".into(), json!("v1.1.0-beta.10"));
    assert_eq!(updated_to(&s), None, "not while the run is going");
    s.status = RunStatus::Done;
    assert_eq!(updated_to(&s).as_deref(), Some("v1.1.0-beta.10"));
    s.done_kind = Some(DoneKind::UpToDate);
    assert_eq!(updated_to(&s), None, "an up-to-date check updated nothing");
    s.done_kind = Some(DoneKind::Note);
    assert_eq!(updated_to(&s).as_deref(), Some("v1.1.0-beta.10"));
    s.facts.clear();
    assert_eq!(updated_to(&s), None, "a first install");
}

#[tokio::test]
async fn a_typed_network_is_searched_and_its_printers_can_be_started() {
    let f = Fakes::new();
    f.net.answer("10.0.0.9", 7125, None);
    f.net.answer("10.0.0.40", 7125, None);
    f.moonraker.set_printer_info(
        "10.0.0.9",
        json!({ "hostname": "k1-printer", "state": "ready" }),
    );
    let data = tempfile::tempdir().unwrap();
    let src = tempfile::tempdir().unwrap();
    let c = core(&f, data.path(), Some(write_manifest(src.path(), false)));

    let views = c.search_network(" 10.0.0.x ").await.unwrap();
    assert_eq!(views.len(), 1, "10.0.0.40 listens but is no Moonraker");
    assert_eq!(views[0].name, "Creality K1");
    assert_eq!(views[0].status, CandidateStatus::Ready);
    c.start_run(&views[0].key, None).await.unwrap();

    // Only the typed network was asked, and only on Moonraker's two ports.
    let asked = f.net.asked();
    assert_eq!(asked.len(), 2 * 254);
    assert!(asked
        .iter()
        .all(|(a, p)| a.starts_with("10.0.0.") && (*p == 7125 || *p == 80)));
}

#[tokio::test]
async fn a_network_the_installer_refuses_sends_nothing() {
    let f = Fakes::new();
    let data = tempfile::tempdir().unwrap();
    let src = tempfile::tempdir().unwrap();
    let c = core(&f, data.path(), Some(write_manifest(src.path(), false)));
    for text in ["8.8.8.0/24", "192.168.0.0/16", "10.0.0.0/8"] {
        assert_eq!(
            kind(c.search_network(text).await),
            ErrorKind::NetworkRefused,
            "{text}"
        );
    }
    for text in ["192.168.1.5", "printer.local", ""] {
        assert_eq!(
            kind(c.search_network(text).await),
            ErrorKind::NotAnAddress,
            "{text:?}"
        );
    }
    assert!(f.net.asked().is_empty());
}

/// The signed list `manifest_json()` with a removal and a restore-from-backup recipe on the
/// Pi, written into `dir`.
fn write_manifest_with_tasks(dir: &Path) -> String {
    let mut v = manifest_json();
    v["min_app_version"] = json!("0.2.0");
    let pi = &mut v["printers"][2];
    pi["recipes"] = json!([
        { "when": { "state": "modded:moonraker" }, "recipe": "shell" },
        { "when": { "state": { "prefix": "helix" } }, "recipe": "shell" }
    ]);
    pi["remove"] = json!("remove");
    pi["restores_to"] = json!({ "remove": "the screen it had before" });
    pi["restore_backup"] = json!("put_back");
    let service = json!({ "stop": "true", "start": "true" });
    v["recipes"]["remove"] = json!([
        { "type": "backup", "parts": ["config"], "targets": ["computer"] },
        { "type": "helix_install", "platform": "pi", "uninstall": true, "commits": true }
    ]);
    v["recipes"]["put_back"] = json!([
        { "type": "restore_backup", "moonraker": service, "commits": true }
    ]);
    let bytes = serde_json::to_vec(&v).unwrap();
    write_signed(&dir.join("manifest.json"), &bytes, sign_list(&bytes));
    dir.join("manifest.json").to_string_lossy().into_owned()
}

/// Publishes `version` as `channel`'s release list, signed with the test release keys under
/// `signed_for`'s channel comment.
fn publish_release(f: &Fakes, channel: Channel, version: &str, signed_for: Channel) {
    let bytes = serde_json::to_vec(&json!({ "version": version, "tag": format!("v{version}"),
                                            "assets": {} }))
    .unwrap();
    publish_with_comment(&f.fetch, channel, bytes, &channel_comment(signed_for));
}

/// The `pi` printer running HelixScreen `installed`, whose update recipe reads the unpinned
/// channels, with the release lists checked against the test release key.
fn update_core(f: &Fakes, data: &Path, src: &Path, installed: &str) -> AppCore {
    let path = write_manifest_with_tasks(src);
    let mut v: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    v["printers"][2]["recipes"][1]["recipe"] = json!("update");
    v["recipes"]["update"] = json!([
        { "type": "helix_install", "platform": "pi", "update": true, "commits": true }
    ]);
    let bytes = serde_json::to_vec(&v).unwrap();
    write_signed(Path::new(&path), &bytes, sign_list(&bytes));
    AppCore::new(AppConfig {
        discovery: Arc::new(Fixed(vec![Candidate::new(
            Host::new(ADDR),
            facts(json!({ "has_moonraker": true, "klipper_hostname": "pi-box",
                          "helix_installed": true, "helix_version": installed })),
        )])),
        app_version: "0.2.0".into(),
        release_keys: release_list::release_keys(),
        ..config(f, data, Some(path))
    })
}

/// Release lists to publish: (channel, version, channel the signature is made for).
type Published = Vec<(Channel, &'static str, Channel)>;

async fn offer_after_discovery(c: &AppCore) -> Value {
    let views = c.discover().await.unwrap();
    serde_json::to_value(&views[0]).unwrap()["helix_offer"].clone()
}

#[tokio::test]
async fn the_list_says_whether_an_installed_helixscreen_has_a_newer_release() {
    use Channel::{Beta, Stable};
    // (installed, published (channel, version, signed for), expected offer)
    let cases: Vec<(&str, Published, Value)> = vec![
        (
            "1.1.0",
            vec![(Stable, "1.1.0", Stable)],
            json!({ "newest": "1.1.0", "newer": false }),
        ),
        (
            "1.1.0",
            vec![(Stable, "1.1.2", Stable)],
            json!({ "newest": "1.1.2", "newer": true }),
        ),
        // A printer ahead of the newest release has nothing to update to.
        (
            "1.1.3",
            vec![(Stable, "1.1.2", Stable)],
            json!({ "newest": "1.1.2", "newer": false }),
        ),
        // A stable install reads only the stable list, whatever the beta offers.
        (
            "1.1.0",
            vec![(Stable, "1.1.0", Stable), (Beta, "1.2.0-beta.3", Beta)],
            json!({ "newest": "1.1.0", "newer": false }),
        ),
        // A prerelease reads the beta and the stable lists, and the newest wins.
        (
            "1.2.0-beta.1",
            vec![(Stable, "1.1.2", Stable), (Beta, "1.2.0-beta.3", Beta)],
            json!({ "newest": "1.2.0-beta.3", "newer": true }),
        ),
        // Unreachable lists, one of the lists it reads missing, or a list signed for another
        // channel: the card says only what is installed.
        ("1.1.0", vec![], Value::Null),
        (
            "1.2.0-beta.1",
            vec![(Beta, "1.2.0-beta.3", Beta)],
            Value::Null,
        ),
        ("1.1.0", vec![(Stable, "1.1.2", Beta)], Value::Null),
    ];
    for (installed, published, expected) in cases {
        let f = Fakes::new();
        for &(channel, version, signed_for) in &published {
            publish_release(&f, channel, version, signed_for);
        }
        let (data, src) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let c = update_core(&f, data.path(), src.path(), installed);
        assert_eq!(
            offer_after_discovery(&c).await,
            expected,
            "{installed} with {published:?}"
        );
    }
}

#[tokio::test]
async fn a_list_published_later_is_read_at_the_next_discovery() {
    let f = Fakes::new();
    let (data, src) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let c = update_core(&f, data.path(), src.path(), "1.1.0");
    assert_eq!(offer_after_discovery(&c).await, Value::Null);
    publish_release(&f, Channel::Stable, "1.1.2", Channel::Stable);
    assert_eq!(
        offer_after_discovery(&c).await,
        json!({ "newest": "1.1.2", "newer": true })
    );
}

fn tasks_core(f: &Fakes, data: &Path, src: &Path, pi_facts: Value) -> AppCore {
    AppCore::new(AppConfig {
        discovery: Arc::new(Fixed(vec![Candidate::new(
            Host::new(ADDR),
            facts(pi_facts),
        )])),
        app_version: "0.2.0".into(),
        ..config(f, data, Some(write_manifest_with_tasks(src)))
    })
}

#[tokio::test]
async fn a_printer_running_helixscreen_offers_its_removal_and_says_what_comes_back() {
    let f = Fakes::new();
    let (data, src) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let c = tasks_core(
        &f,
        data.path(),
        src.path(),
        json!({ "has_moonraker": true, "klipper_hostname": "pi-box",
                "helix_installed": true, "helix_version": "1.1.0" }),
    );
    let views = c.discover().await.unwrap();
    let v = serde_json::to_value(&views[0]).unwrap();
    assert_eq!(v["remove"]["restores_to"], "the screen it had before");
    assert_eq!(v["restore_backup"], true);

    let run = c
        .start_task(
            &views[0].key,
            None,
            serde_json::from_value(json!("remove")).unwrap(),
        )
        .await
        .unwrap();
    let view = c.advance(&run, None).await.unwrap();
    assert_eq!(view.run.step_kind.as_deref(), Some("backup"));
    assert_eq!(serde_json::to_value(view.run.task).unwrap(), "remove");
    let listed = serde_json::to_value(c.unfinished_runs().await).unwrap();
    assert_eq!(
        listed[0]["task"], "remove",
        "the resume banner names the run"
    );
    assert_eq!(
        view.run.restores_to.as_deref(),
        Some("the screen it had before")
    );
}

#[tokio::test]
async fn a_removal_that_keeps_helixscreen_is_a_switch_back() {
    let f = Fakes::new();
    let (data, src) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let path = write_manifest_with_tasks(src.path());
    let mut v: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    v["recipes"]["remove"] = json!([
        { "type": "info", "text": "x" },
        { "type": "moonraker_gcode", "script": "DISPLAY_ON", "commits": true }
    ]);
    let bytes = serde_json::to_vec(&v).unwrap();
    write_signed(Path::new(&path), &bytes, sign_list(&bytes));
    let c = AppCore::new(AppConfig {
        discovery: Arc::new(Fixed(vec![Candidate::new(
            Host::new(ADDR),
            facts(json!({ "has_moonraker": true, "klipper_hostname": "pi-box",
                          "helix_installed": true, "helix_version": "1.1.0" })),
        )])),
        app_version: "0.2.0".into(),
        ..config(&f, data.path(), Some(path))
    });
    let views = c.discover().await.unwrap();
    let card = serde_json::to_value(&views[0]).unwrap();
    assert_eq!(card["remove"]["keeps_installed"], true);
    let remove = serde_json::from_value(json!("remove")).unwrap();
    let run = c.start_task(&views[0].key, None, remove).await.unwrap();
    let view = c.advance(&run, None).await.unwrap();
    assert_eq!(serde_json::to_value(view.run.task).unwrap(), "switch_back");
}

#[tokio::test]
async fn a_printer_with_a_backup_recipe_offers_a_backup_that_runs_only_the_backup() {
    for installed in [true, false] {
        let f = Fakes::new();
        let (data, src) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let path = write_manifest_with_tasks(src.path());
        let mut v: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        v["printers"][2]["backup"] = json!("back_up");
        v["recipes"]["back_up"] = json!([
            { "type": "backup", "parts": ["config"], "targets": ["computer"] }
        ]);
        let bytes = serde_json::to_vec(&v).unwrap();
        write_signed(Path::new(&path), &bytes, sign_list(&bytes));
        let mut pi = json!({ "has_moonraker": true, "klipper_hostname": "pi-box" });
        if installed {
            pi["helix_installed"] = json!(true);
            pi["helix_version"] = json!("1.1.0");
        }
        let c = AppCore::new(AppConfig {
            discovery: Arc::new(Fixed(vec![Candidate::new(Host::new(ADDR), facts(pi))])),
            app_version: "0.2.0".into(),
            ..config(&f, data.path(), Some(path))
        });
        let views = c.discover().await.unwrap();
        let card = serde_json::to_value(&views[0]).unwrap();
        assert_eq!(card["backup"], true, "{card}");
        let run = c
            .start_task(
                &views[0].key,
                None,
                serde_json::from_value(json!("backup")).unwrap(),
            )
            .await
            .unwrap();
        let view = c.advance(&run, None).await.unwrap();
        assert_eq!(view.run.step_kind.as_deref(), Some("backup"));
        assert_eq!(view.run.total_steps, 1);
        assert_eq!(serde_json::to_value(view.run.task).unwrap(), "backup");
    }

    // Without a backup recipe the card offers none.
    let f = Fakes::new();
    let (data, src) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let c = tasks_core(
        &f,
        data.path(),
        src.path(),
        json!({ "has_moonraker": true, "klipper_hostname": "pi-box" }),
    );
    let views = c.discover().await.unwrap();
    assert_eq!(serde_json::to_value(&views[0]).unwrap()["backup"], false);
}

/// `write_manifest_with_tasks` with the restore-from-backup recipe chosen by the OS: Debian
/// gets `put_back`, anything named Forge-X gets `put_back_forgex`, which starts with a note.
fn tasks_core_restore_by_facts(f: &Fakes, data: &Path, src: &Path, os: &str) -> AppCore {
    let path = write_manifest_with_tasks(src);
    let mut v: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    v["printers"][2]["restore_backup"] = json!([
        { "when": { "os_distribution": { "prefix": "Forge-X" } }, "recipe": "put_back_forgex" },
        { "when": { "os_distribution": { "prefix": "Debian" } }, "recipe": "put_back" }
    ]);
    let mut forgex = v["recipes"]["put_back"].clone();
    forgex
        .as_array_mut()
        .unwrap()
        .insert(0, json!({ "type": "info", "text": "Forge-X" }));
    v["recipes"]["put_back_forgex"] = forgex;
    let bytes = serde_json::to_vec(&v).unwrap();
    write_signed(Path::new(&path), &bytes, sign_list(&bytes));
    AppCore::new(AppConfig {
        discovery: Arc::new(Fixed(vec![Candidate::new(
            Host::new(ADDR),
            facts(json!({ "has_moonraker": true, "klipper_hostname": "pi-box",
                          "os_distribution": os,
                          "helix_installed": true, "helix_version": "1.1.0" })),
        )])),
        app_version: "0.2.0".into(),
        ..config(f, data, Some(path))
    })
}

#[tokio::test]
async fn restore_from_a_backup_runs_the_recipe_the_printers_facts_choose() {
    for (os, first_step) in [
        ("Forge-X 1.4.2", Some("info")),
        ("Debian GNU/Linux 12", Some("restore_backup")),
        ("Buildroot", None),
    ] {
        let f = Fakes::new();
        let (data, src) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let c = tasks_core_restore_by_facts(&f, data.path(), src.path(), os);
        let views = c.discover().await.unwrap();
        let v = serde_json::to_value(&views[0]).unwrap();
        assert_eq!(v["restore_backup"], first_step.is_some(), "{os}: {v}");
        let started = c
            .start_task(
                &views[0].key,
                None,
                serde_json::from_value(json!("restore_backup")).unwrap(),
            )
            .await;
        let Some(kind) = first_step else {
            assert!(started.is_err(), "{os}");
            continue;
        };
        let run = started.unwrap();
        let view = c.advance(&run, None).await.unwrap();
        assert_eq!(view.run.step_kind.as_deref(), Some(kind), "{os}");
        assert_eq!(
            serde_json::to_value(view.run.task).unwrap(),
            "restore_backup",
            "{os}"
        );
    }
}

/// `write_manifest_with_tasks` plus a second model, `pi_pro`, that identifies like `pi`, with
/// `remove` as its removal recipe.
fn tasks_core_two_models(f: &Fakes, data: &Path, src: &Path, remove: &str) -> AppCore {
    let path = write_manifest_with_tasks(src);
    let mut v: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    let mut pro = v["printers"][2].clone();
    pro["id"] = json!("pi_pro");
    pro["name"] = json!("Raspberry Pi Pro");
    pro["remove"] = json!(remove);
    pro["restores_to"] = json!({ remove: "the screen it had before" });
    v["printers"].as_array_mut().unwrap().push(pro);
    v["recipes"]["remove_other"] = v["recipes"]["remove"].clone();
    let bytes = serde_json::to_vec(&v).unwrap();
    write_signed(Path::new(&path), &bytes, sign_list(&bytes));
    AppCore::new(AppConfig {
        discovery: Arc::new(Fixed(vec![Candidate::new(
            Host::new(ADDR),
            facts(json!({ "has_moonraker": true, "klipper_hostname": "pi-box",
                          "helix_installed": true, "helix_version": "1.1.0" })),
        )])),
        app_version: "0.2.0".into(),
        ..config(f, data, Some(path))
    })
}

#[tokio::test]
async fn a_printer_of_either_model_shows_helixscreen_and_offers_the_removal_both_share() {
    let f = Fakes::new();
    let (data, src) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let c = tasks_core_two_models(&f, data.path(), src.path(), "remove");
    let views = c.discover().await.unwrap();
    let v = serde_json::to_value(&views[0]).unwrap();
    assert_eq!(v["status"], "choose", "{v}");
    assert_eq!(v["helix_version"], "1.1.0", "{v}");
    assert_eq!(
        v["remove"]["restores_to"], "the screen it had before",
        "{v}"
    );
    assert_eq!(v["restore_backup"], true, "{v}");
    let run = c
        .start_task(
            &views[0].key,
            None,
            serde_json::from_value(json!("remove")).unwrap(),
        )
        .await
        .unwrap();
    let view = c.advance(&run, None).await.unwrap();
    assert_eq!(view.run.step_kind.as_deref(), Some("backup"));
    // No model was picked: the card and the run name every model it could be.
    assert_eq!(v["name"], "Raspberry Pi or Pi Pro", "{v}");
    assert_eq!(view.run.printer_name, "Raspberry Pi or Pi Pro");

    // Models that remove it differently: the card cannot pick one for the user.
    let (data, src) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let c = tasks_core_two_models(&f, data.path(), src.path(), "remove_other");
    let views = c.discover().await.unwrap();
    let v = serde_json::to_value(&views[0]).unwrap();
    assert_eq!(v["helix_version"], "1.1.0", "{v}");
    assert!(v["remove"].is_null(), "{v}");
    let err = c
        .start_task(
            &views[0].key,
            None,
            serde_json::from_value(json!("remove")).unwrap(),
        )
        .await
        .unwrap_err();
    assert_eq!(err.kind, ErrorKind::ChooseModel);
}

#[tokio::test]
async fn a_printer_with_only_a_restore_recipe_offers_no_removal_and_refuses_one() {
    let f = Fakes::new();
    let (data, src) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let mut v = manifest_json();
    v["min_app_version"] = json!("0.2.0");
    let pi = &mut v["printers"][2];
    pi["recipes"] = json!([
        { "when": { "state": "modded:moonraker" }, "recipe": "shell" },
        { "when": { "state": { "prefix": "helix" } }, "recipe": "shell" }
    ]);
    pi["restore"] = json!("reflash");
    v["recipes"]["reflash"] = json!([
        { "type": "helix_install", "platform": "pi", "uninstall": true, "commits": true }
    ]);
    let bytes = serde_json::to_vec(&v).unwrap();
    write_signed(&src.path().join("manifest.json"), &bytes, sign_list(&bytes));
    let c = AppCore::new(AppConfig {
        discovery: Arc::new(Fixed(vec![Candidate::new(
            Host::new(ADDR),
            facts(json!({ "has_moonraker": true, "klipper_hostname": "pi-box",
                          "helix_installed": true, "helix_version": "1.1.0" })),
        )])),
        app_version: "0.2.0".into(),
        ..config(
            &f,
            data.path(),
            Some(
                src.path()
                    .join("manifest.json")
                    .to_string_lossy()
                    .into_owned(),
            ),
        )
    });
    let views = c.discover().await.unwrap();
    let view = serde_json::to_value(&views[0]).unwrap();
    assert_eq!(view["status"], "ready", "{view}");
    assert!(view["remove"].is_null(), "{view}");
    let err = c
        .start_task(
            &views[0].key,
            None,
            serde_json::from_value(json!("remove")).unwrap(),
        )
        .await
        .unwrap_err();
    assert_eq!(err.kind, ErrorKind::Unsupported);
}

#[tokio::test]
async fn without_helixscreen_nothing_is_offered_for_removal() {
    let f = Fakes::new();
    let (data, src) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let c = tasks_core(
        &f,
        data.path(),
        src.path(),
        json!({ "has_moonraker": true, "klipper_hostname": "pi-box" }),
    );
    let views = c.discover().await.unwrap();
    let v = serde_json::to_value(&views[0]).unwrap();
    assert!(v["remove"].is_null(), "{v}");
    assert_eq!(v["restore_backup"], true);
}

#[tokio::test]
async fn restore_from_a_backup_starts_the_printers_own_recipe_and_finds_none_yet() {
    let f = Fakes::new();
    f.ssh.accept(ADDR, "root", PASSWORD);
    f.moonraker.set_json(
        ADDR,
        "/printer/objects/query?print_stats",
        json!({ "status": { "print_stats": { "state": "standby" } } }),
    );
    let (data, src) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let c = tasks_core(
        &f,
        data.path(),
        src.path(),
        json!({ "has_moonraker": true, "klipper_hostname": "pi-box" }),
    );
    let views = c.discover().await.unwrap();
    let run = c
        .start_task(
            &views[0].key,
            None,
            serde_json::from_value(json!("restore_backup")).unwrap(),
        )
        .await
        .unwrap();
    let view = c.advance(&run, None).await.unwrap();
    assert_eq!(
        serde_json::to_value(view.run.task).unwrap(),
        "restore_backup"
    );
    assert_eq!(
        view.run.restores_to, None,
        "a restore names nothing it puts back"
    );
    let ev = view.event;
    let Event::NeedInput(Prompt::Login { .. }) = ev else {
        panic!("{ev:?}")
    };
    let login = Input::Login(Login::new("root", PASSWORD));
    let ev = settle(&c, &run, Some(login)).await;
    assert!(
        matches!(&ev, Event::Refused { reason, .. } if reason.contains("no backup")),
        "{ev:?}"
    );
}

#[tokio::test]
async fn a_task_the_printer_list_does_not_give_is_refused() {
    let f = Fakes::new();
    let data = tempfile::tempdir().unwrap();
    let src = tempfile::tempdir().unwrap();
    let c = core(&f, data.path(), Some(write_manifest(src.path(), false)));
    let views = c.discover().await.unwrap();
    let err = c
        .start_task(
            &views[0].key,
            None,
            serde_json::from_value(json!("restore_backup")).unwrap(),
        )
        .await
        .unwrap_err();
    assert_eq!(err.kind, ErrorKind::Unsupported);
}

/// `tasks_core` whose restore-from-backup recipe keeps backups on the printer, which holds one
/// finished backup (`q2-1`, 3 MB in two files), an older one, an unfinished one and a hidden
/// folder.
fn kept_core(f: &Fakes, data: &Path, src: &Path) -> AppCore {
    AppCore::new(kept_config(f, data, src))
}

fn kept_config(f: &Fakes, data: &Path, src: &Path) -> AppConfig {
    let path = write_manifest_with_tasks(src);
    let mut v: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    v["recipes"]["put_back"][0]["printer_dir"] = json!(".helix_backups");
    v["recipes"]["put_back"].as_array_mut().unwrap().insert(
        0,
        json!({ "type": "ssh_login", "logins": [{ "user": "root", "password": PASSWORD }] }),
    );
    let bytes = serde_json::to_vec(&v).unwrap();
    write_signed(Path::new(&path), &bytes, sign_list(&bytes));
    f.moonraker.set_json(
        ADDR,
        "/server/files/roots",
        json!([{"name": "gcodes", "path": "/home/pi/printer_data/gcodes"}]),
    );
    f.moonraker.set_json(
        ADDR,
        "/server/files/directory?path=gcodes/.helix_backups",
        json!({"dirs": [
            {"dirname": "pi-20261211T144000Z"}, {"dirname": "pi-20261130T005320Z"},
            {"dirname": "pi-20261215T000000Z"}, {"dirname": "pi-20261211T144000Z-run.partial"},
            {"dirname": ".trash"}
        ], "files": []}),
    );
    let record = |created: u64, sizes: [u64; 2]| {
        json!({
            "format": 1, "printer_id": "pi", "printer_name": "Raspberry Pi",
            "address": ADDR, "created_unix": created, "parts": ["database", "config"],
            "roots": {}, "complete": true,
            "files": sizes.iter().enumerate().map(|(i, s)| json!({
                "part": "config", "path": format!("f{i}.cfg"), "size": s,
                "sha256": "00", "modified": 1
            })).collect::<Vec<_>>()
        })
    };
    for (name, r) in [
        (
            "pi-20261211T144000Z",
            record(1_797_000_000, [1_000_000, 2_000_000]),
        ),
        ("pi-20261130T005320Z", record(1_796_000_000, [5, 5])),
        // A link to a copy of the first one's record: its name is not the record's own time.
        (
            "pi-20261215T000000Z",
            record(1_797_000_000, [1_000_000, 2_000_000]),
        ),
        (
            "pi-20261211T144000Z-run.partial",
            record(1_798_000_000, [1, 1]),
        ),
    ] {
        f.moonraker.set_json_file(
            ADDR,
            &format!("gcodes/.helix_backups/{name}"),
            "backup.json",
            r,
        );
    }
    AppConfig {
        discovery: Arc::new(Fixed(vec![Candidate::new(
            Host::new(ADDR),
            facts(json!({ "has_moonraker": true, "klipper_hostname": "pi-box" })),
        )])),
        app_version: "0.2.0".into(),
        ..config(f, data, Some(path))
    }
}

const KEPT_DIR: &str = "/home/pi/printer_data/gcodes/.helix_backups";
const KEPT: &str = "/home/pi/printer_data/gcodes/.helix_backups/pi-20261211T144000Z";

fn kept_ssh(f: &Fakes) {
    f.ssh.accept(ADDR, "root", PASSWORD);
    f.ssh.set_fallback(|_| ExecOutput {
        stdout: String::new(),
        stderr: String::new(),
        exit: 0,
    });
}

#[tokio::test]
async fn a_printers_card_lists_the_finished_backups_kept_on_it_and_deletes_one_over_ssh() {
    let f = Fakes::new();
    kept_ssh(&f);
    let (data, src) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let c = kept_core(&f, data.path(), src.path());
    let key = c.discover().await.unwrap()[0].key.clone();
    let listed = serde_json::to_value(c.printer_backups(&key).await.unwrap()).unwrap();
    assert_eq!(
        listed,
        json!([
            {"path": KEPT, "bytes": 3_000_000, "created_unix": 1_797_000_000,
             "parts": ["database", "config"], "can_delete": true},
            {"path": format!("{KEPT_DIR}/pi-20261130T005320Z"), "bytes": 10,
             "created_unix": 1_796_000_000, "parts": ["database", "config"],
             "can_delete": true}
        ]),
        "the entry whose name is not its record's own time is not listed"
    );
    c.delete_printer_backup(&key, KEPT).await.unwrap();
    assert_eq!(f.moonraker.deleted_dirs(), []);
    let ran = f.ssh.commands();
    let script = ran.last().expect("the delete ran over SSH");
    assert!(
        script.contains(KEPT_DIR)
            && script.contains("pi-20261211T144000Z")
            && script.contains("rm -rf"),
        "{ran:?}"
    );
}

#[tokio::test]
async fn a_card_cannot_delete_when_the_app_holds_no_ssh_login() {
    let f = Fakes::new();
    f.ssh.accept(ADDR, "root", "not-the-default");
    f.ssh.set_fallback(|_| ExecOutput {
        stdout: String::new(),
        stderr: String::new(),
        exit: 0,
    });
    let (data, src) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let c = kept_core(&f, data.path(), src.path());
    let key = c.discover().await.unwrap()[0].key.clone();
    let listed = c.printer_backups(&key).await.unwrap();
    assert_eq!(listed.len(), 2);
    assert!(listed.iter().all(|k| !k.can_delete), "{listed:?}");
    let e = c.delete_printer_backup(&key, KEPT).await.unwrap_err();
    assert_eq!(e.kind, ErrorKind::NotDeleted);
    assert_eq!(f.moonraker.deleted_dirs(), []);
    assert!(f.ssh.commands().iter().all(|c| !c.contains("rm -rf")));
}

#[tokio::test]
async fn a_card_deletes_nothing_while_the_printer_prints_or_outside_its_backup_folder() {
    let f = Fakes::new();
    kept_ssh(&f);
    let (data, src) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let c = kept_core(&f, data.path(), src.path());
    let key = c.discover().await.unwrap()[0].key.clone();
    for path in [
        "",
        KEPT_DIR,
        "/home/pi/printer_data/gcodes/.helix_backups/../../config",
        "/home/pi/printer_data/gcodes/.helix_backups/pi-20261211T144000Z-run.partial",
        "/home/pi/printer_data/gcodes/pi-20261211T144000Z",
    ] {
        let e = c.delete_printer_backup(&key, path).await.unwrap_err();
        assert_eq!(e.kind, ErrorKind::NotDeleted, "{path}");
    }
    f.moonraker.set_json(
        ADDR,
        "/printer/objects/query?print_stats",
        json!({"status": {"print_stats": {"state": "printing"}}}),
    );
    let e = c.delete_printer_backup(&key, KEPT).await.unwrap_err();
    assert!(e.message.contains("printing"), "{}", e.message);
    assert!(f.ssh.commands().iter().all(|c| !c.contains("rm -rf")));
}

/// The finish screen names the screen the run read from the printer over the printer list's
/// guess, which is all it has when the run read none.
#[test]
fn a_removal_names_the_screen_it_read_from_the_printer_over_the_lists_guess() {
    let mut v = manifest_json();
    v["printers"][2]["restores_to"] = json!({ "shell": "the screen Forge-X is set to show" });
    let m: helix_installer_core::manifest::Manifest = serde_json::from_value(v).unwrap();
    let mut state = RunState::new("run1", "pi", "shell", Host::new(ADDR), Facts::new());
    assert_eq!(
        restores_to(&m, &state).as_deref(),
        Some("the screen Forge-X is set to show")
    );
    state
        .facts
        .insert("restores_to".into(), json!("FlashForge's own screen"));
    assert_eq!(
        restores_to(&m, &state).as_deref(),
        Some("FlashForge's own screen")
    );
}

#[tokio::test]
async fn a_printer_without_a_backup_folder_logs_nothing_about_backups() {
    for status in [400, 404] {
        let f = Fakes::new();
        kept_ssh(&f);
        let (data, src) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let logs = tempfile::tempdir().unwrap();
        let log = Arc::new(AppLog::open(logs.path(), std::time::SystemTime::now()).unwrap());
        let c = AppCore::new(AppConfig {
            log: Some(log.clone()),
            ..kept_config(&f, data.path(), src.path())
        });
        f.moonraker.set_json_status(
            ADDR,
            "/server/files/directory?path=gcodes/.helix_backups",
            status,
        );
        let key = c.discover().await.unwrap()[0].key.clone();
        assert!(c.printer_backups(&key).await.unwrap().is_empty());
        let text = log.contents();
        assert!(!text.contains("not listed"), "status {status}: {text}");
    }
}

#[tokio::test]
async fn another_listing_error_is_still_logged() {
    let f = Fakes::new();
    kept_ssh(&f);
    let (data, src) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let logs = tempfile::tempdir().unwrap();
    let log = Arc::new(AppLog::open(logs.path(), std::time::SystemTime::now()).unwrap());
    let c = AppCore::new(AppConfig {
        log: Some(log.clone()),
        ..kept_config(&f, data.path(), src.path())
    });
    f.moonraker.set_json_status(
        ADDR,
        "/server/files/directory?path=gcodes/.helix_backups",
        500,
    );
    let key = c.discover().await.unwrap()[0].key.clone();
    assert!(c.printer_backups(&key).await.unwrap().is_empty());
    assert!(log.contents().contains("not listed"), "{}", log.contents());
}

/// Two printers run by one computer differ only in Moonraker's port.
#[tokio::test]
async fn trying_a_refused_run_again_asks_the_same_printer_on_its_own_port() {
    let f = Fakes::new();
    f.ssh.accept(ADDR, "root", PASSWORD);
    let (data, src) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let path = write_manifest_with_tasks(src.path());
    let mut host = Host::new(ADDR);
    host.moonraker_port = 7126;
    let c = AppCore::new(AppConfig {
        discovery: Arc::new(Fixed(vec![Candidate::new(
            host,
            facts(json!({ "has_moonraker": true, "klipper_hostname": "pi-box" })),
        )])),
        app_version: "0.2.0".into(),
        ..config(&f, data.path(), Some(path))
    });
    let key = c.discover().await.unwrap()[0].key.clone();
    let restore = || serde_json::from_value(json!("restore_backup")).unwrap();
    let err = c.start_task(&key, Some("k1"), restore()).await.unwrap_err();
    assert_eq!(
        err.kind,
        ErrorKind::Unsupported,
        "another model's steps never run on it"
    );
    let run = c.start_task(&key, None, restore()).await.unwrap();
    settle(&c, &run, None).await;
    let login = Input::Login(Login::new("root", PASSWORD));
    let ev = settle(&c, &run, Some(login)).await;
    assert!(matches!(ev, Event::Refused { .. }), "{ev:?}");

    let again = c.start_again(&run).await.unwrap();
    assert_ne!(again, run);
    let view = c.advance(&again, None).await.unwrap();
    assert_eq!(
        serde_json::to_value(view.run.task).unwrap(),
        "restore_backup"
    );
    let saved = std::fs::read_dir(data.path().join("runs"))
        .unwrap()
        .map(|e| e.unwrap().path())
        .find(|p| p.file_name().unwrap().to_string_lossy() == format!("{again}.json"))
        .unwrap();
    let saved: Value = serde_json::from_slice(&std::fs::read(saved).unwrap()).unwrap();
    assert_eq!(saved["host"]["moonraker_port"], 7126);
}
