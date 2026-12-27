// SPDX-License-Identifier: GPL-3.0-or-later

//! The recipes in `manifest/staging.json` run end to end against the fakes, starting from facts
//! recorded on real printers (`tests/fixtures/fleet`).

#[path = "support/release_list.rs"]
mod release_list;
use helix_installer_core::backup::ConfigLeaveOut;
use helix_installer_core::facts::Facts;
use helix_installer_core::identify::{
    answers_as, backup_for, identify, identify_as, remove_for, restore_backup_for, restore_for,
    Identified, StartState, GENERIC_REFUSE_DOC,
};
use helix_installer_core::lint::lint_with;
use helix_installer_core::manifest::{
    restarted_before, Channel, Login, Manifest, Step, WaitTarget,
};
use helix_installer_core::run_state::RunState;
use helix_installer_core::runner::{Event, Input, Prompt, Runner};
use helix_installer_core::steps::helix_install::INSTALLED_VERSION_PROBE;
use helix_installer_core::steps::keep_gcodes::{
    restore_script, set_aside_pending, set_aside_script,
};
use helix_installer_core::steps::wait_for::HELIX_RUNNING;
#[cfg(target_os = "linux")]
use helix_installer_core::steps::RESTORES_TO_FACT;
use helix_installer_core::transport::fake::FakeSerial;
use helix_installer_core::transport::fake::{
    FakeClock, FakeDrives, FakeFetch, FakeMoonraker, FakeNet, FakeSsh,
};
use helix_installer_core::transport::{Env, ExecOutput, Host};
use helix_installer_core::version::FwVersion;
use release_list::{publish_release_list, release_keys};
use serde_json::json;
use sha2::{Digest, Sha256};
use std::path::PathBuf;
use std::sync::Arc;

const ADDR: &str = "192.168.1.50";
const TARBALL: &[u8] = b"helixscreen tarball bytes";
const INSTALL_SH: &[u8] = b"#!/bin/sh\ncase \"$1\" in\n  --progress) ;;\nesac\n";

fn repo() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn staging() -> Manifest {
    let bytes = std::fs::read(repo().join("manifest/staging.json")).unwrap();
    serde_json::from_slice(&bytes).unwrap()
}

fn fleet(name: &str) -> Facts {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/fleet")
        .join(format!("{name}.json"));
    serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap()
}

fn sha(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

fn out(stdout: &str, exit: i32) -> ExecOutput {
    ExecOutput {
        stdout: stdout.into(),
        stderr: String::new(),
        exit,
    }
}

fn pl(fields: &[&str]) -> String {
    format!("HELIX-PROGRESS\t{}\n", fields.join("\t"))
}

fn recipe(printer: &str, state: StartState, recipe_id: &str) -> Identified {
    Identified::Recipe {
        printer_id: printer.into(),
        state,
        recipe_id: recipe_id.into(),
    }
}

fn modded() -> StartState {
    StartState::Modded("moonraker".into())
}

/// Every fake a recipe can touch, with a HelixScreen release published for each platform.
struct Rig {
    moonraker: Arc<FakeMoonraker>,
    ssh: FakeSsh,
    fetch: Arc<FakeFetch>,
    drives: Arc<FakeDrives>,
    net: Arc<FakeNet>,
    clock: Arc<FakeClock>,
    cache: tempfile::TempDir,
}

impl Rig {
    fn new() -> Rig {
        let ssh = FakeSsh::new();
        ssh.set_fallback(|cmd| match cmd {
            "id -u" => out("0\n", 0),
            HELIX_RUNNING => out("1234\n", 0),
            _ => out("", 127),
        });
        let rig = Rig {
            moonraker: Arc::new(FakeMoonraker::new()),
            ssh,
            fetch: Arc::new(FakeFetch::new()),
            drives: Arc::new(FakeDrives::new()),
            net: Arc::new(FakeNet::new()),
            clock: Arc::new(FakeClock::new()),
            cache: tempfile::tempdir().unwrap(),
        };
        for channel in [Channel::Stable, Channel::Beta] {
            rig.publish(channel, "1.1.0");
        }
        rig.moonraker.set_json(
            ADDR,
            "/printer/objects/query?print_stats",
            json!({"status": {"print_stats": {"state": "standby"}}}),
        );
        // ZMOD restarts the printer to load its plugin list.
        rig.moonraker.restart_on_gcode("ENABLE_EXTRA_PLUGINS", 3);
        rig
    }

    /// Makes `version` the newest release on `channel`, with a build for every platform and
    /// its `install.sh` as the list's `installer` entry.
    fn publish(&self, channel: Channel, version: &str) {
        self.publish_with(
            channel,
            version,
            INSTALL_SH,
            &["pi", "pi32", "k1", "k2", "ad5m", "ad5x"],
        );
    }

    /// As `publish`, with `script` as the release's `install.sh` and builds for `platforms` only.
    fn publish_with(&self, channel: Channel, version: &str, script: &[u8], platforms: &[&str]) {
        let tag = format!("v{version}");
        let mut assets = serde_json::Map::new();
        for &p in platforms {
            let url = format!(
                "https://releases.helixscreen.org/releases/{tag}/helixscreen-{p}-{tag}.tar.gz"
            );
            assets.insert(
                p.into(),
                json!({ "url": url, "sha256": sha(TARBALL), "size": TARBALL.len() }),
            );
            self.fetch.add(&url, TARBALL.to_vec());
        }
        let script_url = format!("https://releases.helixscreen.org/releases/{tag}/install.sh");
        let release = json!({ "version": version, "tag": tag, "assets": assets,
            "installer": { "url": script_url, "sha256": sha(script), "size": script.len() } });
        publish_release_list(&self.fetch, channel, release.to_string().into_bytes());
        self.fetch.add(&script_url, script.to_vec());
    }

    fn env(&self) -> Env {
        Env {
            moonraker: self.moonraker.clone(),
            ssh: Arc::new(self.ssh.clone()),
            drives: self.drives.clone(),
            fetch: self.fetch.clone(),
            clock: self.clock.clone(),
            net: self.net.clone(),
            serial: Arc::new(FakeSerial::new()),
        }
    }

    /// The installer on the printer reports `platform` and succeeds.
    /// The installer on the printer reports `platform` and succeeds: once for the dry run
    /// that comes before an install, once for the install (an uninstall uses the first).
    fn installer_succeeds(&self, platform: &str) {
        for _ in 0..2 {
            self.ssh.script_job(vec![
                (&pl(&["platform", platform]), None),
                (&pl(&["result", "ok"]), Some(0)),
            ]);
        }
    }

    fn runner(&self, m: &Manifest, picked: &Identified, facts: Facts) -> Runner {
        let Identified::Recipe {
            printer_id,
            recipe_id,
            ..
        } = picked
        else {
            panic!("expected a recipe, got {picked:?}");
        };
        let state = RunState::new("run", printer_id, recipe_id, Host::new(ADDR), facts);
        Runner::new(self.env(), Arc::new(m.clone()), state)
            .with_release_keys(release_keys())
            .with_cache_dir(self.cache.path().to_path_buf())
    }

    /// The `sh … install.sh …` commands the installer was started with.
    fn installs(&self) -> Vec<(String, Option<Vec<u8>>)> {
        self.installer_runs()
            .into_iter()
            .filter(|(c, _)| !c.contains("--dry-run"))
            .collect()
    }

    /// Every `install.sh` started, dry runs included, in order.
    fn installer_runs(&self) -> Vec<(String, Option<Vec<u8>>)> {
        self.ssh
            .calls()
            .into_iter()
            .filter(|(c, _)| c.starts_with("sh ") && c.contains("install.sh"))
            .collect()
    }
}

/// What a run did, in order: every prompt it showed and how it ended.
struct Trace {
    prompts: Vec<Prompt>,
    end: Event,
}

impl Trace {
    fn texts(&self) -> Vec<String> {
        self.prompts
            .iter()
            .map(|p| match p {
                Prompt::Info { text, .. }
                | Prompt::UserAction { text, .. }
                | Prompt::Confirm { text, .. } => text.clone(),
                Prompt::Ask { question, .. } => question.clone(),
                Prompt::Login { user_hint, .. } => format!("login {user_hint:?}"),
                Prompt::ChooseDrive { .. } => "choose drive".into(),
                Prompt::Ambiguous { .. } => "ambiguous".into(),
                Prompt::SudoPassword { user, .. } => format!("sudo password {user}"),
                Prompt::Backup(_) => "backup".into(),
                Prompt::ChooseBackup { .. } => "choose backup".into(),
            })
            .collect()
    }

    fn done(&self) -> bool {
        matches!(self.end, Event::Done)
    }
}

/// Runs to the end, answering each prompt with `answer` (which sees the prompt and how many
/// came before it).
async fn drive(r: &mut Runner, mut answer: impl FnMut(&Prompt, usize) -> Input) -> Trace {
    let mut prompts = Vec::new();
    let mut input = None;
    for _ in 0..500 {
        match r.advance(input.take()).await {
            Event::Progress { .. } => {}
            Event::NeedInput(p) => {
                input = Some(answer(&p, prompts.len()));
                prompts.push(p);
            }
            end => return Trace { prompts, end },
        }
    }
    panic!("the run never ended");
}

/// Next for every screen; never answers a question or a login.
fn next_only(p: &Prompt, _: usize) -> Input {
    match p {
        Prompt::Info { .. } | Prompt::UserAction { .. } => Input::Next,
        other => panic!("unexpected prompt {other:?}"),
    }
}

fn login(user: &str, password: &str) -> Input {
    Input::Login(Login::new(user, password))
}

// ---------------------------------------------------------------- the staging manifest

#[test]
fn staging_passes_the_lint_with_unverified_printers() {
    let m = staging();
    let errs = lint_with(&m, &repo().join("manifest/img"), true);
    assert_eq!(errs, vec![], "{errs:?}");
    assert!(
        m.printers.iter().all(|p| p.verified.is_none()),
        "a printer with a hardware run belongs in manifest.json"
    );
}

#[test]
fn staging_is_what_the_manifest_workflow_lints() {
    let wf = std::fs::read_to_string(repo().join(".github/workflows/manifest.yml")).unwrap();
    assert!(
        wf.contains("manifest-lint manifest/staging.json manifest/img --allow-unverified"),
        "{wf}"
    );
    assert!(
        !wf.contains("cp manifest/staging.json") && !wf.contains("staging.json \"$dest"),
        "staging is never published"
    );
}

// ---------------------------------------------------------------- generic Klipper hosts

#[test]
fn the_voron_and_the_pi_are_generic_hosts_with_helix_installed() {
    let m = staging();
    for (host, recipe_id) in [
        ("pi3_mainsailos", "generic_update"),
        ("cb1_voron", "generic_update_board"),
    ] {
        assert_eq!(
            identify(&m, &fleet(host)),
            recipe(
                "generic_klipper",
                StartState::Helix("v1.0.0".into()),
                recipe_id
            ),
            "{host}"
        );
    }
}

#[test]
fn a_generic_host_without_helix_gets_the_install_recipe() {
    let mut f = fleet("pi3_mainsailos");
    f.remove("helix_installed");
    f.remove("helix_version");
    assert_eq!(
        identify(&staging(), &f),
        recipe("generic_klipper", modded(), "generic_install")
    );
}

#[test]
fn a_generic_host_on_a_cpu_without_a_build_is_refused() {
    let mut f = fleet("cb1_voron");
    f.insert("cpu_arch".into(), "x86_64".into());
    assert!(matches!(
        identify(&staging(), &f),
        Identified::Refuse { printer_id: Some(ref p), .. } if p == "generic_klipper"
    ));
}

#[tokio::test]
async fn generic_install_asks_for_the_login_and_installs_for_the_cpu() {
    let rig = Rig::new();
    rig.ssh.accept(ADDR, "pi", "raspberry");
    rig.ssh.set_fallback(|cmd| match cmd {
        HELIX_RUNNING => out("1234\n", 0),
        "id -u" => out("1000\n", 0),
        "sudo -n true" => out("", 1),
        _ => out("", 127),
    });
    rig.installer_succeeds("pi");
    let m = staging();
    let mut f = fleet("pi3_mainsailos");
    f.remove("helix_installed");
    let picked = identify(&m, &f);
    let mut r = rig.runner(&m, &picked, f);

    let trace = drive(&mut r, |p, _| match p {
        Prompt::Login { .. } => login("pi", "raspberry"),
        other => panic!("unexpected prompt {other:?}"),
    })
    .await;
    assert!(trace.done(), "{:?}", trace.end);
    assert_eq!(
        rig.installs(),
        vec![(
            "sh '/tmp/install.sh' --local '/tmp/helixscreen-pi-v1.1.0.tar.gz' --progress".into(),
            Some(b"raspberry".to_vec())
        )],
        "a login without passwordless sudo runs the installer through sudo -S"
    );
}

#[tokio::test]
async fn generic_update_on_the_voron_passes_update_and_stays_on_stable() {
    let rig = Rig::new();
    // The Voron runs a stable release: a newer beta is not for it.
    rig.publish(Channel::Beta, "1.1.0-beta.10");
    rig.ssh.accept(ADDR, "biqu", "biqu");
    rig.ssh.set_fallback(|cmd| match cmd {
        HELIX_RUNNING => out("1234\n", 0),
        "id -u" => out("1000\n", 0),
        "sudo -n true" => out("", 0),
        c if c == board_probe() => out("yes\n", 0),
        _ => out("", 127),
    });
    rig.installer_succeeds("pi");
    let m = staging();
    let picked = identify(&m, &fleet("cb1_voron"));
    assert_eq!(
        picked,
        recipe(
            "generic_klipper",
            StartState::Helix("v1.0.0".into()),
            "generic_update_board"
        ),
        "Moonraker names no board on the CB1, so the board is checked over SSH"
    );
    let mut r = rig.runner(&m, &picked, fleet("cb1_voron"));

    let trace = drive(&mut r, |p, _| match p {
        Prompt::Login { .. } => login("biqu", "biqu"),
        other => panic!("unexpected prompt {other:?}"),
    })
    .await;
    assert!(trace.done(), "{:?}", trace.end);
    let installs = rig.installs();
    assert_eq!(installs.len(), 1);
    assert!(
        installs[0].0.ends_with("--progress --update"),
        "{installs:?}"
    );
    assert!(
        installs[0].0.contains("helixscreen-pi-v1.1.0.tar.gz"),
        "{installs:?}"
    );
    assert_eq!(
        installs[0].1, None,
        "passwordless sudo needs no password fed"
    );
}

#[tokio::test]
async fn generic_install_stops_after_three_wrong_logins_without_changing_anything() {
    let rig = Rig::new();
    rig.ssh.accept(ADDR, "pi", "raspberry");
    let m = staging();
    let mut f = fleet("pi3_mainsailos");
    f.remove("helix_installed");
    let picked = identify(&m, &f);
    let mut r = rig.runner(&m, &picked, f);

    let trace = drive(&mut r, |_, _| login("pi", "wrong")).await;
    assert!(
        matches!(
            trace.end,
            Event::Failed {
                committed: false,
                ..
            }
        ),
        "{:?}",
        trace.end
    );
    assert!(rig.installs().is_empty());
}

#[tokio::test]
async fn generic_restore_runs_the_uninstaller() {
    let rig = Rig::new();
    rig.ssh.accept(ADDR, "pi", "raspberry");
    rig.installer_succeeds("pi");
    let m = staging();
    let restore = restore_for(&m, "generic_klipper", &fleet("pi3_mainsailos")).unwrap();
    let picked = recipe(
        "generic_klipper",
        StartState::Helix(String::new()),
        &restore,
    );
    let mut r = rig.runner(&m, &picked, fleet("pi3_mainsailos"));

    let trace = drive(&mut r, |p, _| match p {
        Prompt::Login { .. } => login("pi", "raspberry"),
        Prompt::Info { .. } => Input::Next,
        other => panic!("unexpected prompt {other:?}"),
    })
    .await;
    assert!(trace.done(), "{:?}", trace.end);
    assert_eq!(
        rig.installs()[0].0,
        "sh '/tmp/install.sh' --uninstall --progress"
    );
}

// ---------------------------------------------------------------- QIDI

#[test]
fn the_qidi_with_a_box_identifies_as_the_new_qidi_range() {
    assert_eq!(
        identify(&staging(), &fleet("qidi_box")),
        recipe("qidi", modded(), "qidi_install")
    );
}

#[tokio::test]
async fn qidi_install_warns_about_studio_then_falls_back_to_mks_with_sudo() {
    let rig = Rig::new();
    rig.ssh.accept(ADDR, "mks", "makerbase");
    rig.ssh.set_fallback(|cmd| match cmd {
        HELIX_RUNNING => out("1234\n", 0),
        "id -u" => out("1000\n", 0),
        QIDI_HELIX_PROBE => out("no\n", 0),
        "sudo -n true" => out("", 1),
        _ => out("", 127),
    });
    rig.installer_succeeds("pi");
    let m = staging();
    let picked = identify(&m, &fleet("qidi_box"));
    let mut r = rig.runner(&m, &picked, fleet("qidi_box"));

    let trace = drive(&mut r, next_only).await;
    assert!(trace.done(), "{:?}", trace.end);
    let texts = trace.texts();
    assert_eq!(texts.len(), 1, "{texts:?}");
    assert!(
        texts[0].contains("QIDI Studio") && texts[0].contains("cloud"),
        "{texts:?}"
    );
    assert_eq!(
        rig.installs()[0].1.as_deref(),
        Some(&b"makerbase"[..]),
        "mks needs sudo with its password"
    );
}

#[tokio::test]
async fn qidi_install_tries_qidi_first() {
    let rig = Rig::new();
    rig.ssh.accept(ADDR, "qidi", "qiditech");
    rig.ssh.accept(ADDR, "mks", "makerbase");
    rig.ssh.set_fallback(|cmd| match cmd {
        HELIX_RUNNING => out("1234\n", 0),
        "id -u" => out("1000\n", 0),
        QIDI_HELIX_PROBE => out("no\n", 0),
        "sudo -n true" => out("", 0),
        _ => out("", 127),
    });
    rig.installer_succeeds("pi");
    let m = staging();
    let picked = identify(&m, &fleet("qidi_box"));
    let mut r = rig.runner(&m, &picked, fleet("qidi_box"));

    let trace = drive(&mut r, next_only).await;
    assert!(trace.done(), "{:?}", trace.end);
    assert_eq!(r.state().facts["ssh_user"], json!("qidi"));
}

#[tokio::test]
async fn a_qidi_refusing_both_logins_asks_for_one() {
    let rig = Rig::new();
    rig.ssh.accept(ADDR, "root", "secret");
    rig.ssh.on_command(QIDI_HELIX_PROBE, out("no\n", 0));
    rig.installer_succeeds("pi");
    let m = staging();
    let picked = identify(&m, &fleet("qidi_box"));
    let mut r = rig.runner(&m, &picked, fleet("qidi_box"));

    let trace = drive(&mut r, |p, _| match p {
        Prompt::Info { .. } => Input::Next,
        Prompt::Login { user_hint, .. } => {
            assert_eq!(user_hint.as_deref(), Some("qidi"));
            login("root", "secret")
        }
        other => panic!("unexpected prompt {other:?}"),
    })
    .await;
    assert!(trace.done(), "{:?}", trace.end);
}

// ---------------------------------------------------------------- Creality K2

const S99_PROBE: &str = "test -e /etc/init.d/S99helixscreen && echo yes || echo no";

/// A K2 whose root login is `password`, SSH open, and `S99helixscreen` present or not.
fn k2_rig(password: &'static str, helix_there: bool) -> Rig {
    let rig = Rig::new();
    rig.ssh.accept(ADDR, "root", password);
    rig.net.answer(ADDR, 22, Some("SSH-2.0-dropbear"));
    rig.ssh.on_command(
        S99_PROBE,
        out(if helix_there { "yes\n" } else { "no\n" }, 0),
    );
    rig.installer_succeeds("k2");
    rig
}

#[test]
fn the_k2_plus_identifies_as_a_k2_on_stock_moonraker() {
    assert_eq!(
        identify(&staging(), &fleet("k2_plus")),
        recipe("k2", modded(), "k2_install")
    );
}

#[tokio::test]
async fn k2_install_has_root_turned_on_then_installs_with_the_fixed_password() {
    let rig = k2_rig("creality_2024", false);
    let m = staging();
    let picked = identify(&m, &fleet("k2_plus"));
    let mut r = rig.runner(&m, &picked, fleet("k2_plus"));

    let trace = drive(&mut r, next_only).await;
    assert!(trace.done(), "{:?}", trace.end);
    match &trace.prompts[..] {
        [Prompt::UserAction { text, image }] => {
            assert!(text.contains("Root account information"), "{text}");
            assert_eq!(image.as_deref(), Some("k2/root-account.png"));
        }
        other => panic!("{other:?}"),
    }
    assert_eq!(
        rig.installs()[0].0,
        "sh '/mnt/UDISK/install.sh' --local '/mnt/UDISK/helixscreen-k2-v1.1.0.tar.gz' --progress"
    );
}

#[tokio::test]
async fn k2_with_ssh_still_closed_fails_the_root_step_and_retries_it() {
    let rig = k2_rig("creality_2024", false);
    let net_closed = Arc::new(FakeNet::new());
    let mut env = rig.env();
    env.net = net_closed.clone();
    let m = staging();
    let picked = identify(&m, &fleet("k2_plus"));
    let Identified::Recipe { recipe_id, .. } = &picked else {
        unreachable!()
    };
    let state = RunState::new("run", "k2", recipe_id, Host::new(ADDR), fleet("k2_plus"));
    let mut r = Runner::new(env, Arc::new(m), state)
        .with_release_keys(release_keys())
        .with_cache_dir(rig.cache.path().into());

    let ev = r.advance(None).await;
    assert!(
        matches!(ev, Event::NeedInput(Prompt::UserAction { .. })),
        "{ev:?}"
    );
    let ev = r.advance(Some(Input::Next)).await;
    match ev {
        Event::Failed {
            committed: false,
            step: 0,
            ..
        } => {}
        other => panic!("expected a retryable failure at the root step, got {other:?}"),
    }
    net_closed.answer(ADDR, 22, Some("SSH-2.0-dropbear"));
    let ev = r.advance(None).await;
    assert!(
        matches!(ev, Event::NeedInput(Prompt::UserAction { .. })),
        "{ev:?}"
    );
    let trace = drive(&mut r, next_only).await;
    assert!(trace.done(), "{:?}", trace.end);
}

#[tokio::test]
async fn k2_with_a_per_unit_password_asks_for_the_one_on_the_root_screen() {
    let rig = k2_rig("unit-pw-123", false);
    let m = staging();
    let picked = identify(&m, &fleet("k2_plus"));
    let mut r = rig.runner(&m, &picked, fleet("k2_plus"));

    let mut hint = None;
    let trace = drive(&mut r, |p, _| match p {
        Prompt::UserAction { .. } => Input::Next,
        Prompt::Login {
            user_hint,
            password_hint,
            ..
        } => {
            assert_eq!(user_hint.as_deref(), Some("root"));
            hint = password_hint.clone();
            login("root", "unit-pw-123")
        }
        other => panic!("unexpected prompt {other:?}"),
    })
    .await;
    assert!(trace.done(), "{:?}", trace.end);
    assert_eq!(
        hint.as_deref(),
        Some("the password shown on the printer's root screen")
    );
}

#[tokio::test]
async fn a_k2_that_already_runs_helixscreen_switches_to_the_update() {
    let rig = k2_rig("creality_2024", true);
    let m = staging();
    let picked = identify(&m, &fleet("k2_plus"));
    let mut r = rig.runner(&m, &picked, fleet("k2_plus"));

    rig.ssh
        .on_command(INSTALLED_VERSION_PROBE, out("v1.0.4\n", 0));

    let trace = drive(&mut r, next_only).await;
    assert!(trace.done(), "{:?}", trace.end);
    assert_eq!(r.state().recipe_id, "k2_update");
    assert_eq!(trace.prompts.len(), 1, "the root step is not asked twice");
    assert!(rig.installs()[0].0.ends_with("--progress --update"));
}

#[tokio::test]
async fn a_k2_whose_installed_version_cannot_be_read_is_not_updated() {
    let rig = k2_rig("creality_2024", true);
    let m = staging();
    let picked = identify(&m, &fleet("k2_plus"));
    let mut r = rig.runner(&m, &picked, fleet("k2_plus"));

    let trace = drive(&mut r, next_only).await;
    match &trace.end {
        Event::Refused { reason, doc, .. } => {
            assert!(reason.contains("which HelixScreen version"), "{reason}");
            assert!(reason.contains("Reinstall"), "{reason}");
            assert_eq!(doc, "https://helixscreen.org/guide/install-k2/");
        }
        other => panic!("expected a refusal, got {other:?}"),
    }
    assert!(rig.installer_runs().is_empty());
    assert!(rig.ssh.uploads().is_empty());
}

#[tokio::test]
async fn k2_restore_runs_the_uninstaller() {
    let rig = k2_rig("creality_2024", true);
    let m = staging();
    let picked = recipe("k2", StartState::Helix(String::new()), "k2_restore");
    let mut r = rig.runner(&m, &picked, fleet("k2_plus"));

    let trace = drive(&mut r, next_only).await;
    assert!(trace.done(), "{:?}", trace.end);
    assert_eq!(
        rig.installs()[0].0,
        "sh '/mnt/UDISK/install.sh' --uninstall --progress"
    );
}

// ---------------------------------------------------------------- Creality K1

const SIMPLE_AF: &str = "git config --global http.sslVerify false; if [ -d /usr/data/pellcorp/.git ]; then git -C /usr/data/pellcorp remote get-url origin | grep -q 'github.com/pellcorp/creality' || { echo 'FATAL: /usr/data/pellcorp is not a copy of pellcorp/creality; factory reset the printer and start again'; exit 1; }; git -C /usr/data/pellcorp pull || { echo 'FATAL: could not update /usr/data/pellcorp (git pull failed); check the printer can reach github.com, then retry'; exit 1; }; elif [ -e /usr/data/pellcorp ]; then echo 'FATAL: /usr/data/pellcorp is in the way; factory reset the printer and start again'; exit 1; else git clone https://github.com/pellcorp/creality.git /usr/data/pellcorp; fi && sh /usr/data/pellcorp/k1/installer.sh --install loadcells";
const K1_MODEL_PROBE: &str = r#"case "$(/usr/bin/get_sn_mac.sh model 2>/dev/null)" in CR-K1|K1C|"CR-K1 Max") echo yes;; *) echo no;; esac"#;
const OTA_PROBE: &str = r"sed -n 's/^ota_version=\(6\.\)\{0,1\}//p' /etc/ota_info";
const LEFTOVERS_PROBE: &str = r#"if [ -d /usr/data/helper-script ] || [ -f /usr/data/fluidd.sh ] || [ -f /usr/data/mainsail.sh ] || { [ -d /opt ] && [ ! -L /opt ] && [ -n "$(ls -1 /opt)" ]; }; then echo yes; else echo no; fi"#;

struct K1 {
    firmware: &'static str,
    helix_there: bool,
    leftovers: bool,
    is_k1: bool,
}

const STOCK_K1: K1 = K1 {
    firmware: "1.3.3.46",
    helix_there: false,
    leftovers: false,
    is_k1: true,
};

/// A K1 on root/creality_2023 whose Moonraker, once it answers, lists the fleet K1C's objects.
fn k1_rig(k1: K1) -> Rig {
    let rig = Rig::new();
    rig.ssh.accept(ADDR, "root", "creality_2023");
    rig.net.answer(ADDR, 22, Some("SSH-2.0-dropbear"));
    let yes_no = |b: bool| out(if b { "yes\n" } else { "no\n" }, 0);
    rig.ssh.on_command("uname -m", out("mips\n", 0));
    rig.ssh.on_command(S99_PROBE, yes_no(k1.helix_there));
    rig.ssh
        .on_command(OTA_PROBE, out(&format!("{}\n", k1.firmware), 0));
    rig.ssh.on_command(LEFTOVERS_PROBE, yes_no(k1.leftovers));
    rig.ssh.on_command(K1_MODEL_PROBE, yes_no(k1.is_k1));
    rig.ssh.on_command(&k1_set_aside(), out("0\n", 0));
    rig.ssh.on_command(&k1_restore(), out("0 0 0\n", 0));
    let objects = fleet("k1c_helper_script")["klipper_objects"].clone();
    rig.moonraker
        .set_printer_info(ADDR, json!({ "state": "ready", "hostname": "K1C-0000" }));
    rig.moonraker
        .set_objects_list(ADDR, json!({ "objects": objects }));
    // The power cycle Simple AF asks for: Moonraker is gone for a while once it has run.
    let moonraker = rig.moonraker.clone();
    rig.ssh.on_spawn(move |cmd| {
        if cmd == SIMPLE_AF {
            moonraker.restart(ADDR, 3);
        }
    });
    rig
}

const K1_GCODES: &str = "/usr/data/printer_data/gcodes";
const K1_KEPT_FOLDER: &str = "From Creality firmware";

fn k1_set_aside() -> String {
    set_aside_script(K1_GCODES)
}

fn k1_restore() -> String {
    restore_script(K1_GCODES, K1_KEPT_FOLDER)
}

/// Answers a stock K1 run: the root option is there, Next everywhere else.
fn stock_k1_answers(p: &Prompt, _: usize) -> Input {
    match p {
        Prompt::Ask { .. } => Input::Choice("yes".into()),
        _ => next_only(p, 0),
    }
}

fn ran(rig: &Rig, cmd: &str) -> bool {
    rig.ssh.commands().iter().any(|c| c == cmd)
}

#[test]
fn the_k1c_with_helper_script_and_helixscreen_identifies_for_the_update() {
    assert_eq!(
        identify(&staging(), &fleet("k1c_helper_script")),
        recipe("k1", StartState::Helix("v1.1.0-beta.9".into()), "k1_update")
    );
}

/// The fleet K1C (HelixScreen v1.1.0-beta.9) with stable 1.0.5 and `beta` published.
fn k1c_update_rig(beta: &str) -> Rig {
    let rig = k1_rig(K1 {
        helix_there: true,
        leftovers: true,
        ..STOCK_K1
    });
    rig.installer_succeeds("k1");
    rig.publish(Channel::Stable, "1.0.5");
    rig.publish(Channel::Beta, beta);
    rig
}

#[tokio::test]
async fn the_k1c_on_a_beta_updates_to_the_next_beta_over_ssh_without_simple_af() {
    let rig = k1c_update_rig("1.1.0-beta.10");
    let m = staging();
    let picked = identify(&m, &fleet("k1c_helper_script"));
    let mut r = rig.runner(&m, &picked, fleet("k1c_helper_script"));

    let trace = drive(&mut r, next_only).await;
    assert!(trace.done(), "{:?}", trace.end);
    assert!(trace.prompts.is_empty(), "{:?}", trace.texts());
    assert!(!ran(&rig, SIMPLE_AF));
    assert_eq!(
        rig.installs()[0].0,
        "sh '/usr/data/install.sh' --local '/usr/data/helixscreen-k1-v1.1.0-beta.10.tar.gz' --progress --update"
    );
}

#[tokio::test]
async fn the_k1c_on_the_newest_beta_is_up_to_date_and_never_gets_the_older_stable() {
    let rig = k1c_update_rig("1.1.0-beta.9");
    let m = staging();
    let picked = identify(&m, &fleet("k1c_helper_script"));
    let mut r = rig.runner(&m, &picked, fleet("k1c_helper_script"));

    let trace = drive(&mut r, next_only).await;
    assert!(trace.done(), "{:?}", trace.end);
    assert!(
        rig.installer_runs().is_empty(),
        "{:?}",
        rig.installer_runs()
    );
    assert!(rig.ssh.uploads().is_empty());
    assert!(!r.state().committed, "nothing on the printer changed");
    let note = r.state().done_note.clone().unwrap_or_default();
    assert_eq!(
        r.state().done_kind,
        Some(helix_installer_core::run_state::DoneKind::UpToDate)
    );
    assert!(note.contains("1.1.0-beta.9"), "{note:?}");
}

#[tokio::test]
async fn the_k1c_on_a_beta_takes_the_stable_release_once_it_is_newer_than_every_beta() {
    let rig = k1c_update_rig("1.1.0-beta.9");
    rig.publish(Channel::Stable, "1.1.0");
    let m = staging();
    let picked = identify(&m, &fleet("k1c_helper_script"));
    let mut r = rig.runner(&m, &picked, fleet("k1c_helper_script"));

    let trace = drive(&mut r, next_only).await;
    assert!(trace.done(), "{:?}", trace.end);
    assert_eq!(
        rig.installs()[0].0,
        "sh '/usr/data/install.sh' --local '/usr/data/helixscreen-k1-v1.1.0.tar.gz' --progress --update"
    );
}

#[tokio::test]
async fn an_install_without_release_info_is_read_from_its_binarys_version_line() {
    let rig = k2_rig("creality_2024", true);
    rig.ssh.on_command(
        INSTALLED_VERSION_PROBE,
        out("helix-screen 1.0.4 (9ed38c74d5)\n", 0),
    );
    let m = staging();
    let picked = identify(&m, &fleet("k2_plus"));
    let mut r = rig.runner(&m, &picked, fleet("k2_plus"));

    let trace = drive(&mut r, next_only).await;
    assert!(trace.done(), "{:?}", trace.end);
    assert!(rig.installs()[0].0.ends_with("--progress --update"));
}

#[tokio::test]
async fn a_recipe_pinned_to_stable_still_never_installs_below_the_installed_beta() {
    let rig = k1c_update_rig("1.2.0-beta.1");
    rig.publish(Channel::Stable, "1.1.0");
    rig.ssh
        .on_command(INSTALLED_VERSION_PROBE, out("v1.2.0-beta.1\n", 0));
    let mut m = staging();
    for step in m.recipes.get_mut("k1_update").unwrap() {
        if let helix_installer_core::manifest::Step::HelixInstall { channel, .. } = step {
            *channel = Some(Channel::Stable);
        }
    }
    let picked = identify(&m, &fleet("k1c_helper_script"));
    let mut r = rig.runner(&m, &picked, fleet("k1c_helper_script"));

    let trace = drive(&mut r, next_only).await;
    assert!(trace.done(), "{:?}", trace.end);
    assert!(
        rig.installer_runs().is_empty(),
        "{:?}",
        rig.installer_runs()
    );
}

#[tokio::test]
async fn a_stock_k1_picked_from_the_grid_gets_simple_af_then_helixscreen() {
    let rig = k1_rig(STOCK_K1);
    rig.ssh.script_job(vec![("Simple AF installed\n", Some(0))]);
    rig.installer_succeeds("k1");
    let m = staging();
    let picked = identify_as(&m, "k1", &Facts::new());
    assert_eq!(picked, recipe("k1", StartState::Stock, "k1_stock"));
    let mut r = rig.runner(&m, &picked, Facts::new());

    let trace = drive(&mut r, stock_k1_answers).await;
    assert!(trace.done(), "{:?}", trace.end);
    let texts = trace.texts();
    assert_eq!(texts.len(), 5, "{texts:?}");
    assert!(texts[0].contains("tap Cancel"), "{texts:?}");
    assert!(texts[1].contains("Root account information"), "{texts:?}");
    assert!(texts[2].contains("factory reset"), "{texts:?}");
    assert!(texts[3].contains("Root account information"), "{texts:?}");
    assert!(texts[4].contains("wait 10 seconds"), "{texts:?}");
    assert!(ran(&rig, SIMPLE_AF), "{:?}", rig.ssh.commands());
    assert!(r.state().committed);
    assert!(
        rig.installs()[0]
            .0
            .starts_with("sh '/usr/data/install.sh' --local"),
        "{:?}",
        rig.installs()
    );
}

/// A stock K1 run where the set-aside finds `set_aside` files and the restore prints
/// `restored`, ending done.
async fn stock_k1_keeping(set_aside: ExecOutput, restored: ExecOutput) -> (Rig, Trace, RunState) {
    let rig = k1_rig(STOCK_K1);
    rig.ssh.on_command(&k1_set_aside(), set_aside);
    rig.ssh.on_command(&k1_restore(), restored);
    rig.ssh.script_job(vec![("Simple AF installed\n", Some(0))]);
    rig.installer_succeeds("k1");
    let m = staging();
    let picked = identify_as(&m, "k1", &Facts::new());
    let mut r = rig.runner(&m, &picked, Facts::new());
    let trace = drive(&mut r, stock_k1_answers).await;
    let state = r.state().clone();
    (rig, trace, state)
}

#[tokio::test]
async fn a_stock_k1_keeps_its_print_files_through_simple_af_and_says_so() {
    let (rig, trace, state) = stock_k1_keeping(out("3\n", 0), out("1 3 0\n", 0)).await;
    assert!(trace.done(), "{:?}", trace.end);
    let cmds = rig.ssh.commands();
    let at = |c: &str| {
        cmds.iter()
            .position(|x| x == c)
            .unwrap_or_else(|| panic!("{c} not run: {cmds:?}"))
    };
    assert!(at(&k1_set_aside()) < at(SIMPLE_AF), "{cmds:?}");
    assert!(at(SIMPLE_AF) < at(&k1_restore()), "{cmds:?}");
    assert!(!rig.installs().is_empty());
    assert_eq!(state.finish_notes.len(), 1, "{:?}", state.finish_notes);
    let note = &state.finish_notes[0];
    assert!(!note.warn);
    assert!(note.text.contains("3 print files"), "{}", note.text);
    assert!(note.text.contains(K1_KEPT_FOLDER), "{}", note.text);
}

#[tokio::test]
async fn print_files_that_did_not_all_come_back_are_a_warning_on_the_finish_screen() {
    let (_rig, trace, state) = stock_k1_keeping(out("3\n", 0), out("1 2 1\n", 0)).await;
    assert!(trace.done(), "{:?}", trace.end);
    let note = &state.finish_notes[0];
    assert!(note.warn, "{note:?}");
    assert!(
        note.text
            .contains("/usr/data/printer_data/gcodes/.helix-kept"),
        "{}",
        note.text
    );
}

#[tokio::test]
async fn a_restore_that_cannot_run_still_finishes_the_install_with_a_warning() {
    let (rig, trace, state) = stock_k1_keeping(out("3\n", 0), out("", 1)).await;
    assert!(trace.done(), "{:?}", trace.end);
    assert!(!rig.installs().is_empty());
    let note = &state.finish_notes[0];
    assert!(note.warn, "{note:?}");
    assert!(note.text.contains("3 print files"), "{}", note.text);
}

#[tokio::test]
async fn a_stock_k1_with_no_print_files_gets_no_note() {
    let (_rig, trace, state) = stock_k1_keeping(out("0\n", 0), out("0 0 0\n", 0)).await;
    assert!(trace.done(), "{:?}", trace.end);
    assert!(state.finish_notes.is_empty(), "{:?}", state.finish_notes);
}

#[tokio::test]
async fn a_simple_af_that_fails_after_the_set_aside_leaves_the_files_named_for_recovery() {
    let rig = k1_rig(STOCK_K1);
    rig.ssh.on_command(&k1_set_aside(), out("3\n", 0));
    rig.ssh
        .script_job(vec![("FATAL: git pull failed\n", Some(1))]);
    let m = staging();
    let picked = identify_as(&m, "k1", &Facts::new());
    let mut r = rig.runner(&m, &picked, Facts::new());

    let trace = drive(&mut r, stock_k1_answers).await;
    assert!(
        matches!(
            trace.end,
            Event::Failed {
                committed: true,
                ..
            }
        ),
        "{:?}",
        trace.end
    );
    assert_eq!(
        set_aside_pending(&r.state().facts),
        Some((3, format!("{K1_GCODES}/.helix-kept")))
    );
}

/// The fleet K1C update, with the restore answering `restored`.
async fn k1c_update_restoring(restored: ExecOutput) -> (Rig, Trace, RunState) {
    let rig = k1c_update_rig("1.1.0-beta.10");
    rig.ssh.on_command(&k1_restore(), restored);
    let m = staging();
    let picked = identify(&m, &fleet("k1c_helper_script"));
    let mut r = rig.runner(&m, &picked, fleet("k1c_helper_script"));
    let trace = drive(&mut r, next_only).await;
    let state = r.state().clone();
    (rig, trace, state)
}

#[tokio::test]
async fn a_k1_update_puts_back_print_files_an_earlier_run_set_aside() {
    let (rig, trace, state) = k1c_update_restoring(out("1 4 0\n", 0)).await;
    assert!(trace.done(), "{:?}", trace.end);
    let cmds = rig.ssh.commands();
    let restore = cmds
        .iter()
        .position(|c| *c == k1_restore())
        .expect("restore ran");
    assert!(
        cmds.iter().skip(restore).any(|c| c.contains("install.sh")),
        "{cmds:?}"
    );
    assert_eq!(state.finish_notes.len(), 1, "{:?}", state.finish_notes);
    assert!(!state.finish_notes[0].warn);
    assert!(state.finish_notes[0].text.contains("4 print files"));
}

#[tokio::test]
async fn a_k1_update_with_nothing_set_aside_says_nothing_about_print_files() {
    for restored in [out("0 2 0\n", 0), out("", 1)] {
        let (_rig, trace, state) = k1c_update_restoring(restored).await;
        assert!(trace.done(), "{:?}", trace.end);
        assert!(state.finish_notes.is_empty(), "{:?}", state.finish_notes);
    }
}

#[tokio::test]
async fn a_k1_update_that_stops_before_its_commit_still_reports_print_files_it_put_back() {
    // The newest beta is the one installed: the run ends up to date, nothing installed.
    let rig = k1c_update_rig("1.1.0-beta.9");
    rig.ssh.on_command(&k1_restore(), out("1 2 0\n", 0));
    let m = staging();
    let picked = identify(&m, &fleet("k1c_helper_script"));
    let mut r = rig.runner(&m, &picked, fleet("k1c_helper_script"));

    let trace = drive(&mut r, next_only).await;
    assert!(trace.done(), "{:?}", trace.end);
    assert!(!r.state().committed);
    let notes = &r.state().finish_notes;
    assert_eq!(notes.len(), 1, "{notes:?}");
    assert!(
        notes[0]
            .text
            .contains("2 print files from an earlier run were put back"),
        "{notes:?}"
    );
}

#[test]
fn every_k1_recipe_that_installs_puts_set_aside_print_files_back() {
    let m = staging();
    for id in ["k1_stock", "k1_modded", "k1_update"] {
        let steps = &m.recipes[id];
        let restore = steps
            .iter()
            .position(|s| {
                matches!(s, Step::KeepGcodes { dir, into, restore: true, .. }
                    if dir == K1_GCODES && into == K1_KEPT_FOLDER)
            })
            .unwrap_or_else(|| panic!("{id} has no restore"));
        let install = steps
            .iter()
            .rposition(|s| {
                matches!(
                    s,
                    Step::HelixInstall {
                        dry_run: false,
                        check: false,
                        ..
                    }
                )
            })
            .unwrap();
        assert!(restore < install, "{id}");
    }
}

#[tokio::test]
async fn print_files_that_cannot_be_set_aside_stop_the_run_before_simple_af() {
    let rig = k1_rig(STOCK_K1);
    rig.ssh.on_command(&k1_set_aside(), out("", 1));
    let m = staging();
    let picked = identify_as(&m, "k1", &Facts::new());
    let mut r = rig.runner(&m, &picked, Facts::new());

    let trace = drive(&mut r, stock_k1_answers).await;
    match &trace.end {
        Event::Failed {
            committed: false,
            reason,
            ..
        } => assert!(reason.contains("set aside"), "{reason}"),
        other => panic!("expected an uncommitted failure, got {other:?}"),
    }
    assert!(!ran(&rig, SIMPLE_AF));
}

/// An `install.sh` from before `--progress`, as stable 1.0.5 ships it.
const INSTALL_SH_WITHOUT_PROGRESS: &[u8] = b"#!/bin/sh\ncase \"$1\" in\n  --local) ;;\nesac\n";

/// A stock K1 whose stable release is 1.0.5 (an `install.sh` without `--progress`) and whose
/// beta is 1.1.0-beta.10.
fn stock_k1_with_an_old_stable() -> Rig {
    let rig = k1_rig(STOCK_K1);
    rig.publish_with(
        Channel::Stable,
        "1.0.5",
        INSTALL_SH_WITHOUT_PROGRESS,
        &["k1"],
    );
    rig.publish(Channel::Beta, "1.1.0-beta.10");
    rig
}

#[tokio::test]
async fn a_stock_k1_installs_the_beta_while_stable_is_older_than_1_1() {
    let rig = stock_k1_with_an_old_stable();
    rig.ssh.script_job(vec![("Simple AF installed\n", Some(0))]);
    rig.installer_succeeds("k1");
    let m = staging();
    let picked = identify_as(&m, "k1", &Facts::new());
    let mut r = rig.runner(&m, &picked, Facts::new());

    let trace = drive(&mut r, stock_k1_answers).await;
    assert!(trace.done(), "{:?}", trace.end);
    assert!(
        rig.installs()[0]
            .0
            .contains("helixscreen-k1-v1.1.0-beta.10.tar.gz"),
        "{:?}",
        rig.installs()
    );
}

#[tokio::test]
async fn a_stock_k1_whose_release_cannot_be_installed_is_refused_before_simple_af() {
    // The beta has no K1 build: the release check must stop the run before the commit.
    let rig = k1_rig(STOCK_K1);
    rig.publish_with(
        Channel::Stable,
        "1.0.5",
        INSTALL_SH_WITHOUT_PROGRESS,
        &["k1"],
    );
    rig.publish_with(Channel::Beta, "1.1.0-beta.10", INSTALL_SH, &["pi"]);
    rig.ssh.script_job(vec![("Simple AF installed\n", Some(0))]);
    let m = staging();
    let picked = identify_as(&m, "k1", &Facts::new());
    let mut r = rig.runner(&m, &picked, Facts::new());

    let trace = drive(&mut r, stock_k1_answers).await;
    assert!(
        matches!(
            trace.end,
            Event::Failed {
                committed: false,
                ..
            } | Event::Refused { .. }
        ),
        "{:?}",
        trace.end
    );
    assert!(!r.state().committed);
    assert!(!ran(&rig, SIMPLE_AF), "{:?}", rig.ssh.commands());
}

#[tokio::test]
async fn simple_af_is_followed_by_a_power_cycle_and_a_wait_that_sees_the_reboot() {
    let m = staging();
    let steps = &m.recipes["k1_stock"];
    let simple_af = steps
        .iter()
        .position(|s| matches!(s, Step::SshRun { command, .. } if command == SIMPLE_AF))
        .unwrap();
    match &steps[simple_af + 1] {
        Step::UserAction { text, .. } => {
            assert!(text.contains("off"), "{text}");
            assert!(text.contains("10 seconds"), "{text}");
            assert!(text.contains("I've done this"), "{text}");
        }
        other => panic!("{other:?}"),
    }
    assert!(
        matches!(
            steps[simple_af + 2],
            Step::WaitFor {
                target: WaitTarget::KlipperRestart,
                ..
            }
        ),
        "{:?}",
        steps[simple_af + 2]
    );
}

#[tokio::test]
async fn a_k1_without_the_root_option_is_refused_before_anything_runs() {
    let rig = k1_rig(STOCK_K1);
    let m = staging();
    let picked = identify_as(&m, "k1", &Facts::new());
    let mut r = rig.runner(&m, &picked, Facts::new());

    let trace = drive(&mut r, |p, _| match p {
        Prompt::Ask { choices, .. } => {
            assert!(choices.iter().any(|c| c.value == "no"));
            Input::Choice("no".into())
        }
        Prompt::Info { .. } => Input::Next,
        other => panic!("unexpected prompt {other:?}"),
    })
    .await;
    match &trace.end {
        Event::Refused { reason, .. } => assert!(reason.contains("2025"), "{reason}"),
        other => panic!("expected Refused, got {other:?}"),
    }
    assert!(rig.ssh.commands().is_empty());
}

#[tokio::test]
async fn a_k1_on_old_firmware_is_refused_before_simple_af() {
    let rig = k1_rig(K1 {
        firmware: "1.3.2.20",
        ..STOCK_K1
    });
    let m = staging();
    let picked = identify_as(&m, "k1", &Facts::new());
    let mut r = rig.runner(&m, &picked, Facts::new());

    let trace = drive(&mut r, stock_k1_answers).await;
    match &trace.end {
        Event::Refused { reason, .. } => assert!(reason.contains("1.3.3.5"), "{reason}"),
        other => panic!("expected Refused, got {other:?}"),
    }
    assert!(!ran(&rig, SIMPLE_AF));
    assert!(rig.installs().is_empty());
}

#[tokio::test]
async fn a_k1_with_helper_script_leftovers_is_refused_before_simple_af() {
    let rig = k1_rig(K1 {
        leftovers: true,
        ..STOCK_K1
    });
    let m = staging();
    let picked = identify_as(&m, "k1", &Facts::new());
    let mut r = rig.runner(&m, &picked, Facts::new());

    let trace = drive(&mut r, stock_k1_answers).await;
    match &trace.end {
        Event::Refused { reason, .. } => {
            assert!(reason.contains("Helper Script"), "{reason}");
            assert!(reason.contains("factory reset"), "{reason}");
        }
        other => panic!("expected Refused, got {other:?}"),
    }
    assert!(!ran(&rig, SIMPLE_AF));
}

#[tokio::test]
async fn a_grid_picked_k1_that_already_runs_helixscreen_updates_instead_of_simple_af() {
    let rig = k1_rig(K1 {
        helix_there: true,
        leftovers: true,
        ..STOCK_K1
    });
    rig.installer_succeeds("k1");
    rig.ssh
        .on_command(INSTALLED_VERSION_PROBE, out("v1.0.4\n", 0));
    let m = staging();
    let picked = identify_as(&m, "k1", &Facts::new());
    let mut r = rig.runner(&m, &picked, Facts::new());

    let trace = drive(&mut r, stock_k1_answers).await;
    assert!(trace.done(), "{:?}", trace.end);
    assert_eq!(r.state().recipe_id, "k1_update");
    assert!(!ran(&rig, SIMPLE_AF));
    assert!(rig.installs()[0].0.ends_with("--progress --update"));
}

#[tokio::test]
async fn a_printer_that_is_no_k1_after_simple_af_stops_the_run() {
    let rig = k1_rig(STOCK_K1);
    rig.ssh.script_job(vec![("done\n", Some(0))]);
    rig.installer_succeeds("k1");
    rig.moonraker.set_objects_list(
        ADDR,
        json!({ "objects": fleet("ad5m_forgex")["klipper_objects"].clone() }),
    );
    let m = staging();
    let picked = identify_as(&m, "k1", &Facts::new());
    let mut r = rig.runner(&m, &picked, Facts::new());

    let trace = drive(&mut r, stock_k1_answers).await;
    match &trace.end {
        Event::Failed {
            committed: true,
            reason,
            ..
        } => assert!(reason.contains("not the printer"), "{reason}"),
        other => panic!("expected a committed failure, got {other:?}"),
    }
    assert!(rig.installs().is_empty());
}

#[tokio::test]
async fn a_k1_with_moonraker_and_no_helixscreen_installs_without_simple_af() {
    let rig = k1_rig(K1 {
        leftovers: true,
        ..STOCK_K1
    });
    rig.installer_succeeds("k1");
    let mut f = fleet("k1c_helper_script");
    f.remove("helix_installed");
    f.remove("helix_version");
    f.insert(
        "services".into(),
        json!(["klipper", "moonraker", "klipper_mcu"]),
    );
    let m = staging();
    let picked = identify(&m, &f);
    assert_eq!(picked, recipe("k1", modded(), "k1_modded"));
    let mut r = rig.runner(&m, &picked, f);

    let trace = drive(&mut r, next_only).await;
    assert!(trace.done(), "{:?}", trace.end);
    assert!(!ran(&rig, SIMPLE_AF));
    assert!(rig.installs()[0].0.ends_with("--progress"));
}

#[tokio::test]
async fn k1_restore_says_how_far_it_goes_then_uninstalls() {
    let rig = k1_rig(K1 {
        helix_there: true,
        ..STOCK_K1
    });
    rig.installer_succeeds("k1");
    let m = staging();
    let picked = recipe("k1", StartState::Helix(String::new()), "k1_restore");
    let mut r = rig.runner(&m, &picked, fleet("k1c_helper_script"));

    let trace = drive(&mut r, next_only).await;
    assert!(trace.done(), "{:?}", trace.end);
    let texts = trace.texts();
    assert!(
        texts[0].contains("GrumpyScreen") && texts[0].contains("factory reset"),
        "{texts:?}"
    );
    assert_eq!(
        rig.installs()[0].0,
        "sh '/usr/data/install.sh' --uninstall --progress"
    );
}

// ---------------------------------------------------------------- FlashForge AD5X and AD5M

const FIRMWARE: &[u8] = b"mod firmware image bytes";

fn stick_drive() -> helix_installer_core::transport::Drive {
    helix_installer_core::transport::Drive {
        id: "usb1".into(),
        label: "STICK".into(),
        mount: PathBuf::from("/media/stick"),
        fs: "vfat".into(),
        size_bytes: 8_000_000_000,
        free_bytes: 7_000_000_000,
        removable: true,
        system: false,
    }
}

/// The staging manifest with `artifact` pointing at test bytes, served by the rig at its own URL
/// (the real file is far too large for a test), and a FAT32 stick plugged in.
fn with_test_firmware(rig: &Rig, artifact: &str) -> Manifest {
    let mut m = staging();
    let a = m.artifacts.get_mut(artifact).unwrap();
    a.sha256 = sha(FIRMWARE);
    rig.fetch.add(&a.url, FIRMWARE.to_vec());
    rig.drives.add(stick_drive());
    m
}

/// Objects an AD5X on ZMOD 1.7.8 lists while its stock screen is on. `zmod_ifs` joins them only
/// once DISPLAY_OFF turns that screen off, so nothing may identify the printer by it.
fn zmod_ad5x_objects() -> serde_json::Value {
    json!({ "objects": ["webhooks", "configfile", "mcu", "mcu eboard", "zmod", "zmod_color",
        "gcode_macro _PLUGIN_TOGGLE", "filament_switch_sensor head_switch_sensor", "zmod_ifs_switch_sensor head_switch_sensor",
        "extruder"] })
}

/// The same printer with HelixScreen as its screen.
fn zmod_ad5x_on_helixscreen() -> serde_json::Value {
    let mut objects = zmod_ad5x_objects();
    let list = objects["objects"].as_array_mut().unwrap();
    list.push(json!("zmod_ifs"));
    objects
}

fn moonraker_answers(rig: &Rig, objects: serde_json::Value) {
    moonraker_answers_on(rig, objects, "mips");
}

/// Restarts the Moonraker inside the AD5X's ZMOD chroot.
const AD5X_MOONRAKER_RESTART: &str = r#"M=/usr/data/.mod/.zmod; P=$(chroot $M cat /run/moonraker.pid); chroot $M /etc/init.d/S65moonraker stop; N=0; while kill -0 $P 2>/dev/null && [ $N -lt 60 ]; do sleep 1; N=$((N+1)); done; echo Moonraker took $N s to stop; kill -9 $P 2>/dev/null && sleep 1; chroot $M /etc/init.d/S65moonraker start; sleep 2; Q=$(chroot $M cat /run/moonraker.pid); [ "$Q" != "$P" ] && kill -0 $Q"#;

/// What an AD5X is sent to get HelixScreen: its ZMOD plugin manager adds the update manager entry,
/// with `helix` cleared first because the plugin button turns an active plugin off.
fn ad5x_plugin_gcodes() -> Vec<(String, String)> {
    [
        "SAVE_VARIABLE VARIABLE=helix VALUE=0\n_PLUGIN_TOGGLE NAME=helixscreen",
        "DISPLAY_OFF HELIX=1",
    ]
    .map(|g| (ADDR.to_string(), g.to_string()))
    .to_vec()
}

const ZMOD_HELIX_FILES: &str =
    "test -x /usr/data/.mod/.zmod/srv/helixscreen/bin/helix-screen && echo yes || echo no";

fn ad5x_ssh(rig: &Rig) {
    rig.ssh.on_command(ZMOD_HELIX_FILES, out("yes\n", 0));
    rig.ssh.accept(ADDR, "root", "root");
    rig.ssh.script_job(vec![("", Some(0))]);
}

/// Moonraker answers with `objects` on a `cpu` board (the AD5M's is armv7l).
fn moonraker_answers_on(rig: &Rig, objects: serde_json::Value, cpu: &str) {
    rig.moonraker
        .set_printer_info(ADDR, json!({ "state": "ready", "hostname": "printer" }));
    rig.moonraker.set_objects_list(ADDR, objects);
    rig.moonraker.set_system_info(
        ADDR,
        json!({ "system_info": { "cpu_info": { "processor": cpu }, "available_services": [] } }),
    );
}

/// Answers a FlashForge flash: the version `version`, the stick, Next on every screen, and the
/// printer's Moonraker comes up (listing `objects`) once the user says the stick is in.
fn flash_answers<'a>(
    rig: &'a Rig,
    version: &'a str,
    objects: serde_json::Value,
) -> impl FnMut(&Prompt, usize) -> Input + 'a {
    move |p, _| match p {
        Prompt::Ask { question, .. } if question.contains("version") => {
            Input::Choice(version.into())
        }
        Prompt::Ask { question, .. } if question.contains("HelixScreen showing") => {
            Input::Choice("yes".into())
        }
        Prompt::ChooseDrive { drives, .. } => Input::Drive(drives[0].id.clone()),
        Prompt::UserAction { text, .. } if text.contains("USB stick in") => {
            moonraker_answers(rig, objects.clone());
            Input::Next
        }
        Prompt::Info { .. } | Prompt::UserAction { .. } => Input::Next,
        other => panic!("unexpected prompt {other:?}"),
    }
}

#[test]
fn ad5x_zmod_artifact_is_the_upstream_release_file() {
    let m = staging();
    let a = &m.artifacts["zmod_1.7.8_ad5x"];
    assert_eq!(
        a.url,
        "https://github.com/ghzserg/zmod/releases/download/1.7.8/AD5X-zmod-1.7.8.tgz"
    );
    assert_eq!(
        a.sha256,
        "47c432ed09bbe408839642c662e0d494b5c7a174359849be96ae4b45ac5ec438"
    );
}

#[tokio::test]
async fn a_stock_ad5x_picked_from_the_grid_gets_zmod_then_helixscreen() {
    let rig = Rig::new();
    let m = with_test_firmware(&rig, "zmod_1.7.8_ad5x");
    let picked = identify_as(&m, "ad5x", &Facts::new());
    assert_eq!(picked, recipe("ad5x", StartState::Stock, "ad5x_zmod"));
    ad5x_ssh(&rig);
    let mut r = rig.runner(&m, &picked, Facts::new());

    let trace = drive(&mut r, flash_answers(&rig, "1.1.7", zmod_ad5x_objects())).await;
    assert!(trace.done(), "{:?}", trace.end);
    assert_eq!(
        rig.drives.file("usb1", "AD5X-zmod-1.7.8.tgz").as_deref(),
        Some(FIRMWARE)
    );
    assert_eq!(rig.moonraker.gcodes(), ad5x_plugin_gcodes());
    assert!(rig
        .ssh
        .commands()
        .contains(&AD5X_MOONRAKER_RESTART.to_string()));
    assert_eq!(rig.moonraker.upgrades(), vec!["helixscreen".to_string()]);
    let texts = trace.texts();
    assert!(
        texts.iter().any(|t| t.contains("Remove the USB stick")),
        "{texts:?}"
    );
    assert!(r.state().committed);
}

#[tokio::test]
async fn an_ad5x_outside_the_zmod_window_is_refused_before_the_stick() {
    for version in ["0"] {
        let rig = Rig::new();
        let m = with_test_firmware(&rig, "zmod_1.7.8_ad5x");
        let picked = identify_as(&m, "ad5x", &Facts::new());
        let mut r = rig.runner(&m, &picked, Facts::new());

        let trace = drive(&mut r, flash_answers(&rig, version, zmod_ad5x_objects())).await;
        assert!(
            matches!(trace.end, Event::Refused { .. }),
            "{version}: {:?}",
            trace.end
        );
        assert_eq!(rig.drives.file("usb1", "AD5X-zmod-1.7.8.tgz"), None);
    }
}

/// The version each FlashForge stock recipe asks for, and the range its `require` accepts.
fn asked_versions(recipe_id: &str) -> (Vec<String>, helix_installer_core::version::VersionRange) {
    let m = staging();
    let steps = &m.recipes[recipe_id];
    let choices = steps
        .iter()
        .find_map(|s| match s {
            helix_installer_core::manifest::Step::Ask { choices, .. } => {
                Some(choices.iter().map(|c| c.value.clone()).collect())
            }
            _ => None,
        })
        .unwrap();
    let range = steps
        .iter()
        .find_map(|s| match s {
            helix_installer_core::manifest::Step::Require {
                range, warn: false, ..
            } => range.clone(),
            _ => None,
        })
        .unwrap();
    (choices, range)
}

#[test]
fn the_ad5x_window_is_zmods_list_and_nothing_between() {
    use helix_installer_core::version::FwVersion;
    let (choices, range) = asked_versions("ad5x_zmod");
    let ok = |v: &str| range.matches(&FwVersion::parse(v).unwrap());
    for v in [
        "1.1.7", "1.1.9", "1.2.0", "1.2.3", "3.0.3", "3.0.9", "3.1.0",
    ] {
        assert!(ok(v), "{v}");
        assert!(choices.iter().any(|c| c == v), "{v} is offered");
    }
    for v in [
        "1.1.6", "1.1.8", "1.2.4", "3.0.4", "3.1.1", "3.1.4", "3.1.5", "0",
    ] {
        assert!(!ok(v), "{v}");
    }
}

#[test]
fn the_ad5m_window_is_forgexs_own() {
    use helix_installer_core::version::FwVersion;
    for recipe_id in ["ad5m_forgex", "ad5m_pro_forgex"] {
        let (choices, range) = asked_versions(recipe_id);
        let ok = |v: &str| range.matches(&FwVersion::parse(v).unwrap());
        for v in [
            "2.6.5", "2.7.8", "3.1.3", "3.1.4", "3.1.5", "3.1.6", "3.2.3", "5.0.3", "5.1.7",
        ] {
            assert!(ok(v), "{v}");
        }
        for v in ["2.6.4", "5.2", "5.2.1", "6.0"] {
            assert!(!ok(v), "{v}");
        }
        assert!(
            choices.iter().all(|c| FwVersion::parse(c).is_some()),
            "{choices:?}"
        );
    }
}

#[tokio::test]
async fn an_ad5x_that_answers_as_something_else_after_the_flash_stops() {
    let rig = Rig::new();
    let m = with_test_firmware(&rig, "zmod_1.7.8_ad5x");
    let picked = identify_as(&m, "ad5x", &Facts::new());
    let mut r = rig.runner(&m, &picked, Facts::new());

    let other = json!({ "objects": fleet("k1c_helper_script")["klipper_objects"].clone() });
    let trace = drive(&mut r, flash_answers(&rig, "1.2.3", other)).await;
    match &trace.end {
        Event::Failed {
            committed: true,
            reason,
            ..
        } => assert!(
            reason.contains("not the printer") || reason.contains("cannot confirm"),
            "{reason}"
        ),
        other => panic!("expected a committed failure, got {other:?}"),
    }
    assert!(rig.moonraker.gcodes().is_empty());
}

/// Objects a ZMOD AD5M lists: ZMOD's own, but not the AD5X's IFS.
fn zmod_ad5m_objects() -> serde_json::Value {
    json!({ "objects": ["webhooks", "configfile", "mcu", "mcu eboard", "zmod", "extruder"] })
}

#[tokio::test]
async fn an_ad5x_found_by_udp_whose_address_answers_as_another_zmod_printer_after_the_flash_stops()
{
    // After the reboot DHCP hands the AD5X's address to an AD5M on ZMOD. Its object list carries
    // nothing of the AD5X's, and the UDP model from before the flash must not stand in for it.
    let rig = Rig::new();
    let m = with_test_firmware(&rig, "zmod_1.7.8_ad5x");
    let f: Facts = serde_json::from_value(
        json!({ "flashforge_udp.model": "AD5X", "model": "AD5X", "serial": "SERIAL" }),
    )
    .unwrap();
    let picked = identify(&m, &f);
    assert_eq!(picked, recipe("ad5x", StartState::Stock, "ad5x_zmod"));
    let mut r = rig.runner(&m, &picked, f);

    let trace = drive(&mut r, flash_answers(&rig, "1.2.3", zmod_ad5m_objects())).await;
    match &trace.end {
        Event::Failed {
            committed: true,
            reason,
            ..
        } => assert!(reason.contains("FlashForge Adventurer 5X"), "{reason}"),
        other => panic!("expected a committed failure, got {other:?}"),
    }
    assert!(rig.moonraker.gcodes().is_empty());
    assert!(rig.moonraker.upgrades().is_empty());
}

#[tokio::test]
async fn an_ad5x_found_by_its_udp_reply_gets_the_zmod_recipe() {
    let f: Facts = serde_json::from_value(
        json!({ "flashforge_udp.model": "AD5X", "model": "AD5X", "serial": "SERIAL" }),
    )
    .unwrap();
    assert_eq!(
        identify(&staging(), &f),
        recipe("ad5x", StartState::Stock, "ad5x_zmod")
    );
}

#[tokio::test]
async fn an_ad5x_with_zmod_only_switches_the_screen() {
    let rig = Rig::new();
    moonraker_answers(&rig, zmod_ad5x_objects());
    let f: Facts = serde_json::from_value(json!({
        "has_moonraker": true, "cpu_arch": "mips",
        "klipper_objects": zmod_ad5x_objects()["objects"].clone(),
    }))
    .unwrap();
    let m = staging();
    let picked = identify(&m, &f);
    assert_eq!(picked, recipe("ad5x", modded(), "ad5x_enable_helix"));
    ad5x_ssh(&rig);
    let mut r = rig.runner(&m, &picked, f);

    let trace = drive(&mut r, flash_answers(&rig, "", json!(null))).await;
    assert!(trace.done(), "{:?}", trace.end);
    assert_eq!(rig.moonraker.gcodes(), ad5x_plugin_gcodes());
    assert!(rig
        .ssh
        .commands()
        .contains(&AD5X_MOONRAKER_RESTART.to_string()));
    assert_eq!(rig.moonraker.upgrades(), vec!["helixscreen".to_string()]);
}

#[tokio::test]
async fn an_ad5x_with_helixscreen_updates_through_zmods_update_manager() {
    let rig = Rig::new();
    let f: Facts = serde_json::from_value(json!({
        "has_moonraker": true, "helix_installed": true, "helix_version": "v1.0.4",
        "helix_update_entry": true,
        "klipper_objects": zmod_ad5x_on_helixscreen()["objects"].clone(),
    }))
    .unwrap();
    // ZMOD's Moonraker reports HelixScreen's service once the update has restarted it.
    rig.moonraker.set_system_info(
        ADDR,
        json!({ "system_info": { "service_state": { "helixscreen": { "active_state": "active" } } } }),
    );
    let m = staging();
    let picked = identify(&m, &f);
    ad5x_ssh(&rig);
    let mut r = rig.runner(&m, &picked, f);
    let trace = drive(&mut r, next_only).await;
    assert!(trace.done(), "{:?}", trace.end);
    assert_eq!(rig.moonraker.upgrades(), vec!["helixscreen".to_string()]);
}

/// ZMOD's plugin menu can turn HelixScreen's updates off, and a beta install writes its entry
/// commented out: Moonraker then has nothing to update.
#[tokio::test]
async fn an_ad5x_without_an_update_entry_is_refused_before_anything_changes() {
    let rig = Rig::new();
    let f: Facts = serde_json::from_value(json!({
        "has_moonraker": true, "helix_installed": true,
        "klipper_objects": zmod_ad5x_on_helixscreen()["objects"].clone(),
    }))
    .unwrap();
    moonraker_answers(&rig, zmod_ad5x_on_helixscreen());
    let m = staging();
    let picked = identify(&m, &f);
    let mut r = rig.runner(&m, &picked, f);
    let trace = drive(&mut r, next_only).await;
    assert!(
        matches!(&trace.end, Event::Refused { reason, .. } if reason.contains("no update entry")),
        "{:?}",
        trace.end
    );
    assert!(rig.moonraker.upgrades().is_empty());
}

#[tokio::test]
async fn an_ad5x_back_on_its_stock_screen_gets_helixscreen_turned_on_again() {
    let rig = Rig::new();
    let f: Facts = serde_json::from_value(json!({
        "has_moonraker": true, "helix_installed": true, "helix_version": "v1.1.6",
        "helix_update_entry": true,
        "klipper_objects": zmod_ad5x_objects()["objects"].clone(),
    }))
    .unwrap();
    moonraker_answers(&rig, zmod_ad5x_objects());
    let m = staging();
    let picked = identify(&m, &f);
    ad5x_ssh(&rig);
    let mut r = rig.runner(&m, &picked, f);
    let trace = drive(&mut r, next_only).await;
    assert!(trace.done(), "{:?}", trace.end);
    assert_eq!(
        rig.moonraker.gcodes(),
        vec![(ADDR.to_string(), "DISPLAY_OFF HELIX=1".to_string())]
    );
    assert!(rig.moonraker.upgrades().is_empty());
}

/// `zmod_ifs` only says the stock screen is off: ZMOD may be showing GuppyScreen.
#[test]
fn an_ad5x_showing_guppyscreen_gets_helixscreen_turned_on_not_updated() {
    let facts = |on: bool| -> Facts {
        serde_json::from_value(json!({
            "has_moonraker": true, "helix_installed": true, "helix_version": "v1.1.6",
            "helix_update_entry": true, "zmod_helix": on,
            "klipper_objects": zmod_ad5x_on_helixscreen()["objects"].clone(),
        }))
        .unwrap()
    };
    let picks = |on| match identify(&staging(), &facts(on)) {
        Identified::Recipe { recipe_id, .. } => recipe_id,
        other => panic!("{other:?}"),
    };
    assert_eq!(picks(false), "ad5x_show_helix");
    assert_eq!(picks(true), "ad5x_helix_update");
}

#[test]
fn an_ad5x_whose_zmod_has_no_plugin_switch_is_refused_before_anything_runs() {
    let mut objects = zmod_ad5x_objects()["objects"].clone();
    objects
        .as_array_mut()
        .unwrap()
        .retain(|o| o != "gcode_macro _PLUGIN_TOGGLE");
    let f: Facts =
        serde_json::from_value(json!({ "has_moonraker": true, "klipper_objects": objects }))
            .unwrap();
    let picked = identify(&staging(), &f);
    assert!(
        matches!(&picked, Identified::Refuse { printer_id, .. } if printer_id.as_deref() == Some("ad5x")),
        "{picked:?}"
    );
}

#[tokio::test]
async fn ad5x_restore_switches_back_to_the_stock_screen() {
    let rig = Rig::new();
    let m = staging();
    moonraker_answers(&rig, zmod_ad5x_objects());
    let picked = recipe("ad5x", StartState::Helix(String::new()), "ad5x_restore");
    let mut r = rig.runner(&m, &picked, Facts::new());
    let trace = drive(&mut r, next_only).await;
    assert!(trace.done(), "{:?}", trace.end);
    assert!(
        trace.texts()[0].contains("REMOVE_ZMOD"),
        "{:?}",
        trace.texts()
    );
    assert_eq!(
        rig.moonraker.gcodes(),
        vec![(ADDR.to_string(), "DISPLAY_ON".to_string())]
    );
}

#[test]
fn forgex_artifact_is_the_upstream_release_file() {
    let m = staging();
    let a = &m.artifacts["forgex_1.4.1"];
    assert_eq!(
        a.url,
        "https://github.com/DrA1ex/ff5m/releases/download/1.4.1/Adventurer5M-ForgeX-1.4.1.tgz"
    );
    assert_eq!(
        a.sha256,
        "ba9c0745a84f299b52342cadd3ca4146177ecc552ac9ee27157e0ef39aef43b4"
    );
}

fn forgex_objects() -> serde_json::Value {
    json!({ "objects": fleet("ad5m_forgex")["klipper_objects"].clone() })
}

const INIT_SCRIPTS_PROBE: &str = "for f in /etc/init.d/S80helixscreen /etc/init.d/S90helixscreen /etc/init.d/S99helixscreen /etc/init.d/helixscreen /opt/config/mod_data/helixscreen_payload_root; do [ -e \"$f\" ] && { echo yes; exit 0; }; done; echo no";

/// A Forge-X AD5M on root/root after the flash, without HelixScreen. Its installer succeeds,
/// then the restart that starts HelixScreen is launched.
fn forgex_rig() -> Rig {
    let rig = Rig::new();
    rig.ssh.accept(ADDR, "root", "root");
    rig.ssh.on_command(INIT_SCRIPTS_PROBE, out("no\n", 0));
    rig.ssh
        .on_command(&forgex_reboot_probe("ad5m_forgex_install"), out("no\n", 0));
    rig.installer_succeeds("ad5m");
    rig.ssh.script_job(vec![("", Some(0))]);
    moonraker_answers_on(&rig, forgex_objects(), "armv7l");
    // The reboot job takes Moonraker down for a while, as a real restart does.
    let moonraker = rig.moonraker.clone();
    rig.ssh.on_spawn(move |cmd| {
        if cmd.contains("/sbin/reboot") {
            moonraker.restart(ADDR, 3);
        }
    });
    rig
}

#[tokio::test]
async fn a_forgex_printer_that_does_not_restart_fails_at_the_restart() {
    let rig = forgex_rig();
    rig.ssh.on_spawn(|_| {});
    let m = staging();
    let picked = identify_as(&m, "ad5m", &fleet("ad5m_forgex"));
    let mut r = rig.runner(&m, &picked, fleet("ad5m_forgex"));
    let trace = drive(&mut r, next_only).await;
    match &trace.end {
        Event::Failed { reason, .. } => assert!(reason.contains("did not restart"), "{reason}"),
        e => panic!("expected the restart to fail, got {e:?}"),
    }
}

/// The Forge-X installs that check for a pending reboot, each with its printer's config folder.
#[cfg(target_os = "linux")]
const FORGEX_INSTALLS: [(&str, &str); 1] = [("ad5m_forgex_install", "/opt/config")];

/// A Forge-X install's check that the printer is not waiting on a reboot to switch its screen.
fn forgex_reboot_probe(recipe: &str) -> String {
    staging().recipes[recipe]
        .iter()
        .find_map(|s| match s {
            Step::Probe {
                ssh: Some(cmd),
                fact: Some(f),
                ..
            } if f == "forgex_reboot_pending" => Some(cmd.clone()),
            _ => None,
        })
        .unwrap_or_else(|| panic!("{recipe} checks for a pending reboot"))
}

/// Every pairing of the mode variables.cfg asks for and the one printer.cfg runs, with whether
/// install.sh would refuse it until the printer restarts.
#[cfg(target_os = "linux")]
#[test]
fn a_forgex_display_change_waiting_on_a_reboot_is_seen_from_its_two_files() {
    const HEADLESS: &str = "[include ./mod/config/headless.cfg]\n";
    const STOCK: &str = "[include ./mod/config/stock.cfg]\n";
    const FEATHER: &str = "[include ./mod/config/feather.cfg]\n";
    let off = format!("#{HEADLESS}");
    let cases: [(Option<&str>, &str, Option<&str>, &str); 14] = [
        (Some("STOCK"), HEADLESS, None, "yes"),
        (Some("FEATHER"), HEADLESS, None, "yes"),
        (Some("HEADLESS"), HEADLESS, None, "no"),
        (Some("HEADLESS"), STOCK, None, "yes"),
        (Some("FEATHER"), STOCK, None, "yes"),
        (Some("STOCK"), STOCK, None, "no"),
        (Some("STOCK"), &off, None, "no"),
        (Some("HEADLESS"), "", None, "no"),
        (None, HEADLESS, None, "yes"),
        (None, FEATHER, None, "no"),
        (None, "", None, "no"),
        // An earlier HelixScreen install left its record: the two may differ.
        (Some("STOCK"), HEADLESS, Some("STOCK\n"), "no"),
        (Some("HEADLESS"), STOCK, Some("STOCK\n"), "no"),
        (None, HEADLESS, Some("STOCK\n"), "yes"),
    ];
    for (recipe, config) in FORGEX_INSTALLS {
        let probe = forgex_reboot_probe(recipe);
        for (asked, printer_cfg, record, want) in cases {
            let dir = tempfile::tempdir().unwrap();
            let root = dir.path();
            std::fs::create_dir_all(root.join("mod_data")).unwrap();
            let variables = match asked {
                Some(mode) => format!("[Variables]\ndisplay = '{mode}'\n"),
                None => "[Variables]\n".to_string(),
            };
            std::fs::write(root.join("mod_data/variables.cfg"), variables).unwrap();
            std::fs::write(root.join("printer.cfg"), printer_cfg).unwrap();
            if let Some(r) = record {
                std::fs::write(root.join("mod_data/helixscreen_prev_display"), r).unwrap();
            }
            let o = std::process::Command::new("sh")
                .args(["-c", &probe.replace(config, root.to_str().unwrap())])
                .output()
                .unwrap();
            let got = String::from_utf8(o.stdout).unwrap();
            assert_eq!(
                got.trim(),
                want,
                "{recipe}: {asked:?} {printer_cfg:?} {record:?}"
            );
        }
    }
}

/// A Forge-X removal's read of the screen the printer starts after its restart.
#[cfg(target_os = "linux")]
fn forgex_screen_probe(recipe: &str) -> String {
    staging().recipes[recipe]
        .iter()
        .find_map(|s| match s {
            Step::Probe {
                ssh: Some(cmd),
                fact: Some(f),
                ..
            } if f == RESTORES_TO_FACT => Some(cmd.clone()),
            _ => None,
        })
        .unwrap_or_else(|| panic!("{recipe} reads the screen it puts back"))
}

/// A Forge-X removal names the screen its `display` setting starts after the restart: the lab's
/// AD5M was set to STOCK, so FlashForge's own screen came back, not Forge-X's.
#[cfg(target_os = "linux")]
#[test]
fn a_forgex_removal_names_the_screen_its_display_setting_starts() {
    let cases: [(Option<&str>, &str); 7] = [
        (Some("display = 'STOCK'"), "FlashForge's own screen"),
        (Some("display = 'FEATHER'"), "Forge-X's Feather screen"),
        (Some("display = 'GUPPY'"), "GuppyScreen"),
        (
            Some("display = 'HEADLESS'"),
            "Forge-X's headless mode, with no screen",
        ),
        (Some("  display=STOCK"), "FlashForge's own screen"),
        (Some("z_offset = 0.2"), "the printer's own screen"),
        (None, "the printer's own screen"),
    ];
    let (recipe, config) = ("ad5m_remove", "/opt/config");
    let steps = &staging().recipes[recipe];
    let at = |want: fn(&Step) -> bool| steps.iter().position(want).unwrap();
    let read = at(|s| matches!(s, Step::Probe { fact: Some(f), .. } if f == RESTORES_TO_FACT));
    let uninstall = at(|s| {
        matches!(
            s,
            Step::HelixInstall {
                uninstall: true,
                ..
            }
        )
    });
    let reboot = at(|s| matches!(s, Step::SshRun { command, .. } if command.contains("reboot")));
    assert!(
        uninstall < read && read < reboot,
        "{recipe}: read after the uninstall, before the restart"
    );
    let probe = forgex_screen_probe(recipe);
    for (line, want) in cases {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        std::fs::create_dir_all(root.join("mod_data")).unwrap();
        if let Some(l) = line {
            let text = format!("[Variables]\n{l}\n");
            std::fs::write(root.join("mod_data/variables.cfg"), text).unwrap();
        }
        let o = std::process::Command::new("sh")
            .args(["-c", &probe.replace(config, root.to_str().unwrap())])
            .output()
            .unwrap();
        assert!(o.status.success(), "{recipe}: {o:?}");
        let got = String::from_utf8(o.stdout).unwrap();
        assert_eq!(got.trim(), want, "{recipe}: {line:?}");
    }
}

/// The lab's AD5M right after a removal: variables.cfg is back on STOCK, printer.cfg still runs
/// HEADLESS until Forge-X's boot reconciles them, and install.sh would fail past its commit.
#[tokio::test]
async fn an_ad5m_install_waiting_on_a_reboot_is_refused_before_it_changes_anything() {
    let rig = forgex_rig();
    rig.ssh
        .on_command(&forgex_reboot_probe("ad5m_forgex_install"), out("yes\n", 0));
    let m = staging();
    let picked = identify_as(&m, "ad5m", &fleet("ad5m_forgex"));
    let mut r = rig.runner(&m, &picked, fleet("ad5m_forgex"));
    let trace = drive(&mut r, next_only).await;
    match &trace.end {
        Event::Refused { reason, .. } => {
            assert!(
                reason.contains("Reboot the printer, then try again"),
                "{reason}"
            )
        }
        e => panic!("expected a refusal, got {e:?}"),
    }
    assert!(!r.state().committed);
    assert!(
        rig.installer_runs().is_empty(),
        "{:?}",
        rig.installer_runs()
    );
}

/// Removals whose printer starts its own screen only at boot restart the printer after the
/// uninstall and wait until it is back.
#[test]
fn removals_whose_screen_starts_only_at_boot_end_by_restarting_the_printer() {
    let m = staging();
    for id in ["k1_remove", "ad5m_remove", "cc1_remove"] {
        let steps = &m.recipes[id];
        let uninstall = steps
            .iter()
            .position(|s| {
                matches!(
                    s,
                    Step::HelixInstall {
                        uninstall: true,
                        ..
                    }
                )
            })
            .unwrap_or_else(|| panic!("{id} uninstalls"));
        let reboot = steps
            .iter()
            .position(|s| matches!(s, Step::SshRun { command, .. } if command.contains("reboot")))
            .unwrap_or_else(|| panic!("{id} restarts the printer"));
        assert!(uninstall < reboot, "{id}");
        assert!(
            matches!(
                steps.last(),
                Some(Step::WaitFor {
                    target: WaitTarget::KlipperRestart,
                    ..
                })
            ),
            "{id} waits for the printer to come back"
        );
    }
}

#[test]
fn the_forgex_reboot_names_its_binary_and_fails_when_it_is_missing() {
    let m = staging();
    for id in [
        "ad5m_forgex",
        "ad5m_pro_forgex",
        "ad5m_forgex_install",
        "ad5m_forgex_update",
        "k1_remove",
        "ad5m_remove",
        "cc1_remove",
    ] {
        let cmd = m.recipes[id]
            .iter()
            .find_map(|s| match s {
                Step::SshRun { command, .. } if command.contains("reboot") => Some(command.clone()),
                _ => None,
            })
            .unwrap_or_else(|| panic!("{id} has no reboot"));
        assert!(cmd.contains("[ -x /sbin/reboot ]"), "{id}: {cmd}");
        assert!(
            !cmd.replace("/sbin/reboot", "").contains("reboot"),
            "{id}: a bare reboot depends on PATH: {cmd}"
        );
    }
}

/// The detached commands that were not `install.sh`.
fn other_jobs(rig: &Rig) -> Vec<String> {
    let installs: Vec<String> = rig.installer_runs().into_iter().map(|(c, _)| c).collect();
    rig.ssh
        .commands()
        .into_iter()
        .filter(|c| c.contains("reboot") && !installs.contains(c))
        .collect()
}

#[tokio::test]
async fn a_forgex_install_restarts_the_printer_and_ends_only_once_helixscreen_runs() {
    for (recipe_id, installed) in [
        ("ad5m_forgex_install", "no\n"),
        ("ad5m_forgex_update", "yes\n"),
    ] {
        let rig = forgex_rig();
        rig.ssh.on_command(INIT_SCRIPTS_PROBE, out(installed, 0));
        rig.ssh
            .on_command(INSTALLED_VERSION_PROBE, out("v1.0.4\n", 0));
        let m = staging();
        let picked = identify_as(&m, "ad5m", &fleet("ad5m_forgex"));
        let mut r = rig.runner(&m, &picked, fleet("ad5m_forgex"));
        let trace = drive(&mut r, next_only).await;
        assert!(trace.done(), "{recipe_id}: {:?}", trace.end);
        assert_eq!(r.state().recipe_id, recipe_id);

        let cmds = rig.ssh.commands();
        let install = cmds
            .iter()
            .rposition(|c| {
                c.starts_with("sh ") && c.contains("install.sh") && !c.contains("--dry-run")
            })
            .unwrap();
        let reboot = cmds
            .iter()
            .position(|c| c.contains("reboot"))
            .expect("a restart");
        let seen = cmds
            .iter()
            .rposition(|c| c == HELIX_RUNNING)
            .expect("a check");
        assert!(install < reboot && reboot < seen, "{recipe_id}: {cmds:?}");
        assert_eq!(other_jobs(&rig).len(), 1, "{:?}", other_jobs(&rig));
    }
}

#[tokio::test]
async fn a_forgex_install_whose_helixscreen_never_starts_is_not_done() {
    let rig = forgex_rig();
    rig.ssh.on_command(HELIX_RUNNING, out("", 1));
    let m = staging();
    let picked = identify_as(&m, "ad5m", &fleet("ad5m_forgex"));
    let mut r = rig.runner(&m, &picked, fleet("ad5m_forgex"));
    let trace = drive(&mut r, next_only).await;
    match &trace.end {
        Event::Failed { reason, .. } => assert!(reason.contains("HelixScreen"), "{reason}"),
        e => panic!("expected the run to fail, got {e:?}"),
    }
}

#[test]
fn every_install_and_update_recipe_ends_by_seeing_helixscreen_run() {
    let m = staging();
    let restores: Vec<&str> = m
        .printers
        .iter()
        .flat_map(|p| {
            p.restore
                .iter()
                .chain(p.remove.iter())
                .chain(p.restore_backup.iter())
                .chain(p.backup.iter())
        })
        .flat_map(|r| r.recipes())
        .collect();
    for (id, steps) in &m.recipes {
        if restores.contains(&id.as_str()) {
            continue;
        }
        // A panel flashed over USB is seen running by its serial_flash step, which reads the
        // version it boots; an info step may follow it.
        let flashed = steps
            .iter()
            .rev()
            .find(|s| !matches!(s, Step::Info { .. }))
            .is_some_and(|s| matches!(s, Step::SerialFlash { .. }));
        assert!(
            flashed
                || matches!(
                    steps.last(),
                    Some(Step::WaitFor {
                        target: WaitTarget::HelixService,
                        ..
                    })
                ),
            "{id} does not end by waiting for HelixScreen"
        );
    }
}

#[tokio::test]
async fn a_stock_ad5m_gets_forgex_under_its_own_name_then_helixscreen_in_data() {
    for (printer, stick_name) in [
        ("ad5m", "Adventurer5M-ForgeX-1.4.1.tgz"),
        ("ad5m_pro", "Adventurer5MPro-ForgeX-1.4.1.tgz"),
    ] {
        let rig = forgex_rig();
        let m = with_test_firmware(&rig, "forgex_1.4.1");
        let picked = identify_as(&m, printer, &Facts::new());
        let mut r = rig.runner(&m, &picked, Facts::new());

        let trace = drive(&mut r, flash_answers(&rig, "2.6.5", forgex_objects())).await;
        assert!(trace.done(), "{printer}: {:?}", trace.end);
        assert_eq!(
            rig.drives.file("usb1", stick_name).as_deref(),
            Some(FIRMWARE),
            "{printer}"
        );
        assert_eq!(
            rig.installs()[0].0,
            "sh '/data/install.sh' --local '/data/helixscreen-ad5m-v1.1.0.tar.gz' --progress"
        );
    }
}

#[tokio::test]
async fn an_ad5m_on_a_firmware_forgex_cannot_take_is_refused_before_the_stick() {
    for version in ["2.6.4", "5.2"] {
        let rig = forgex_rig();
        let m = with_test_firmware(&rig, "forgex_1.4.1");
        let picked = identify_as(&m, "ad5m", &Facts::new());
        let mut r = rig.runner(&m, &picked, Facts::new());

        let trace = drive(&mut r, flash_answers(&rig, version, forgex_objects())).await;
        assert!(
            matches!(trace.end, Event::Refused { .. }),
            "{version}: {:?}",
            trace.end
        );
        assert!(rig
            .drives
            .file("usb1", "Adventurer5M-ForgeX-1.4.1.tgz")
            .is_none());
    }
}

const FACTORY_IMAGE_DOC: &str =
    "https://github.com/DrA1ex/ff5m/blob/main/docs/UNINSTALL.md#flashing-factory-firmware";

/// A stock AD5M on firmware 3.1.5, answered with `at_warning` at the config-files warning.
async fn forgex_on_3_1_5(printer: &str, at_warning: Input) -> (Rig, Trace, Vec<Prompt>) {
    let rig = forgex_rig();
    let m = with_test_firmware(&rig, "forgex_1.4.1");
    let picked = identify_as(&m, printer, &Facts::new());
    let mut r = rig.runner(&m, &picked, Facts::new());
    let mut warnings = Vec::new();
    let mut answer = flash_answers(&rig, "3.1.5", forgex_objects());
    let trace = drive(&mut r, |p, n| match p {
        Prompt::Confirm { .. } => {
            warnings.push(p.clone());
            at_warning.clone()
        }
        other => answer(other, n),
    })
    .await;
    drop(answer);
    (rig, trace, warnings)
}

#[tokio::test]
async fn an_ad5m_on_3_1_5_is_warned_about_its_config_files_and_may_go_on() {
    for (printer, stick_name) in [
        ("ad5m", "Adventurer5M-ForgeX-1.4.1.tgz"),
        ("ad5m_pro", "Adventurer5MPro-ForgeX-1.4.1.tgz"),
    ] {
        let (rig, trace, warnings) = forgex_on_3_1_5(printer, Input::Next).await;
        assert!(trace.done(), "{printer}: {:?}", trace.end);
        match &warnings[..] {
            [Prompt::Confirm {
                text, doc, warn, ..
            }] => {
                assert!(*warn, "{printer}: a require warning reads as a caution");
                assert!(text.contains("Factory"), "{text}");
                assert!(text.contains("prints normally"), "{text}");
                assert_eq!(doc.as_deref(), Some(FACTORY_IMAGE_DOC));
            }
            other => panic!("{printer}: one warning expected, got {other:?}"),
        }
        assert_eq!(
            rig.drives.file("usb1", stick_name).as_deref(),
            Some(FIRMWARE),
            "{printer}"
        );
    }
}

#[tokio::test]
async fn an_ad5m_on_other_supported_firmware_gets_no_warning() {
    for version in ["2.6.5", "3.1.6"] {
        let rig = forgex_rig();
        let m = with_test_firmware(&rig, "forgex_1.4.1");
        let picked = identify_as(&m, "ad5m", &Facts::new());
        let mut r = rig.runner(&m, &picked, Facts::new());
        // flash_answers panics on any prompt it does not expect, a warning included.
        let trace = drive(&mut r, flash_answers(&rig, version, forgex_objects())).await;
        assert!(trace.done(), "{version}: {:?}", trace.end);
    }
}

#[tokio::test]
async fn stopping_at_the_3_1_5_warning_writes_nothing() {
    let (rig, trace, warnings) = forgex_on_3_1_5("ad5m", Input::Cancel).await;
    assert_eq!(warnings.len(), 1);
    assert!(
        matches!(
            trace.end,
            Event::Refused {
                cancelled: true,
                ..
            }
        ),
        "{:?}",
        trace.end
    );
    assert!(rig
        .drives
        .file("usb1", "Adventurer5M-ForgeX-1.4.1.tgz")
        .is_none());
}

#[tokio::test]
async fn the_forgex_ad5m_picked_as_a_pro_installs_over_ssh() {
    let rig = forgex_rig();
    let m = staging();
    let picked = identify_as(&m, "ad5m_pro", &fleet("ad5m_forgex"));
    assert_eq!(picked, recipe("ad5m_pro", modded(), "ad5m_forgex_install"));
    let mut r = rig.runner(&m, &picked, fleet("ad5m_forgex"));

    let trace = drive(&mut r, next_only).await;
    assert!(trace.done(), "{:?}", trace.end);
    assert!(rig.installs()[0]
        .0
        .starts_with("sh '/data/install.sh' --local"));
}

#[tokio::test]
async fn a_forgex_ad5m_with_helixscreen_switches_to_the_update() {
    let rig = forgex_rig();
    rig.ssh.on_command(INIT_SCRIPTS_PROBE, out("yes\n", 0));
    rig.ssh
        .on_command(INSTALLED_VERSION_PROBE, out("v1.0.4\n", 0));
    let m = staging();
    let picked = identify_as(&m, "ad5m", &fleet("ad5m_forgex"));
    let mut r = rig.runner(&m, &picked, fleet("ad5m_forgex"));

    let trace = drive(&mut r, next_only).await;
    assert!(trace.done(), "{:?}", trace.end);
    assert_eq!(r.state().recipe_id, "ad5m_forgex_update");
    assert!(rig.installs()[0].0.ends_with("--progress --update"));
}

#[tokio::test]
async fn a_zmod_ad5m_takes_the_macro_step() {
    let rig = Rig::new();
    let f: Facts = serde_json::from_value(json!({
        "has_moonraker": true, "cpu_arch": "armv7l",
        "klipper_objects": ["mcu", "mcu eboard", "zmod", "zmod_color", "fan_generic fanM106"],
    }))
    .unwrap();
    moonraker_answers_on(
        &rig,
        json!({ "objects": f["klipper_objects"].clone() }),
        "armv7l",
    );
    let m = staging();
    let picked = identify_as(&m, "ad5m", &f);
    assert_eq!(picked, recipe("ad5m", modded(), "ad5m_zmod_enable"));
    let mut r = rig.runner(&m, &picked, f);

    let trace = drive(&mut r, flash_answers(&rig, "", json!(null))).await;
    assert!(trace.done(), "{:?}", trace.end);
    assert_eq!(
        rig.moonraker.gcodes(),
        vec![
            (ADDR.to_string(), "ENABLE_EXTRA_PLUGINS".to_string()),
            (ADDR.to_string(), "DISPLAY_OFF HELIX=1".to_string())
        ],
        "ZMOD's HelixScreen update_manager entry comes with its extra plugins"
    );
    assert_eq!(rig.moonraker.upgrades(), vec!["helixscreen".to_string()]);
}

#[tokio::test]
async fn ad5m_restore_uninstalls_and_points_at_forgex_for_fully_stock() {
    let rig = forgex_rig();
    let m = staging();
    let picked = recipe("ad5m", StartState::Helix(String::new()), "ad5m_restore");
    let mut r = rig.runner(&m, &picked, fleet("ad5m_forgex"));
    let trace = drive(&mut r, next_only).await;
    assert!(trace.done(), "{:?}", trace.end);
    assert!(
        trace.texts()[0].contains("uninstall image"),
        "{:?}",
        trace.texts()
    );
    assert_eq!(
        rig.installs()[0].0,
        "sh '/data/install.sh' --uninstall --progress"
    );
}

// ---------------------------------------------------------------- dry runs

/// Every recipe that installs HelixScreen asks install.sh for a dry run of the same install
/// first, and that dry run comes before the commit unless the recipe committed earlier.
#[test]
fn every_install_is_preceded_by_its_dry_run() {
    use helix_installer_core::manifest::Step;
    let m = staging();
    let mut checked = 0;
    for (id, steps) in &m.recipes {
        for (i, s) in steps.iter().enumerate() {
            let Step::HelixInstall {
                platform,
                update,
                uninstall: false,
                dry_run: false,
                check: false,
                dir,
                ..
            } = s
            else {
                continue;
            };
            let Some(Step::HelixInstall {
                platform: p,
                update: u,
                dry_run: true,
                dir: d,
                commits: false,
                ..
            }) = i.checked_sub(1).map(|j| &steps[j])
            else {
                panic!("{id}: step {i} installs without a dry run right before it");
            };
            assert_eq!(
                (serde_json::to_value(p).unwrap(), u, d),
                (serde_json::to_value(platform).unwrap(), update, dir),
                "{id}"
            );
            let commit = steps.iter().position(|s| s.commits()).unwrap();
            assert!(commit <= i, "{id}");
            checked += 1;
        }
    }
    assert!(checked >= 10, "{checked}");
}

#[tokio::test]
async fn a_dry_run_naming_another_platform_stops_the_install_before_the_commit() {
    let rig = Rig::new();
    rig.ssh.accept(ADDR, "pi", "raspberry");
    rig.ssh.script_job(vec![
        (&pl(&["platform", "snapmaker-u1"]), None),
        (&pl(&["result", "ok"]), Some(0)),
    ]);
    let m = staging();
    let mut f = fleet("pi3_mainsailos");
    f.remove("helix_installed");
    let picked = identify(&m, &f);
    let mut r = rig.runner(&m, &picked, f);

    let trace = drive(&mut r, |p, _| match p {
        Prompt::Login { .. } => login("pi", "raspberry"),
        other => panic!("unexpected prompt {other:?}"),
    })
    .await;
    match &trace.end {
        Event::Failed {
            committed: false,
            reason,
            ..
        } => assert!(reason.contains("snapmaker-u1"), "{reason}"),
        other => panic!("expected an uncommitted failure, got {other:?}"),
    }
    let runs = rig.installer_runs();
    assert_eq!(runs.len(), 1, "{runs:?}");
    assert_eq!(
        runs[0].0,
        "sh '/tmp/install.sh' --local '/tmp/helixscreen-pi-v1.1.0.tar.gz' --progress --dry-run"
    );
}

#[tokio::test]
async fn a_zmod_printer_whose_extra_plugins_are_on_skips_their_restart() {
    for (printer, objects) in [
        ("ad5x", zmod_ad5x_objects()["objects"].clone()),
        ("ad5m", json!(["mcu", "mcu eboard", "zmod", "zmod_color"])),
    ] {
        let rig = Rig::new();
        let cpu = if printer == "ad5x" { "mips" } else { "armv7l" };
        moonraker_answers_on(&rig, json!({ "objects": objects.clone() }), cpu);
        // ZMOD seeds HelixScreen's update_manager entry at v0.0.1 when the extra plugins go on;
        // nothing has been installed through it yet.
        let f: Facts = serde_json::from_value(json!({
            "has_moonraker": true, "cpu_arch": if printer == "ad5x" { "mips" } else { "armv7l" },
            "helix_installed": true, "helix_version": "v0.0.1", "klipper_objects": objects,
        }))
        .unwrap();
        let m = staging();
        let picked = identify_as(&m, printer, &f);
        let Identified::Recipe { recipe_id, .. } = &picked else {
            panic!("{printer}: {picked:?}")
        };
        assert!(
            recipe_id.ends_with("_switch_screen"),
            "{printer}: {recipe_id}"
        );
        ad5x_ssh(&rig);
        let mut r = rig.runner(&m, &picked, f);
        let trace = drive(&mut r, flash_answers(&rig, "", json!(null))).await;
        assert!(trace.done(), "{printer}: {:?}", trace.end);
        assert_eq!(
            rig.moonraker.gcodes(),
            vec![(ADDR.to_string(), "DISPLAY_OFF HELIX=1".to_string())],
            "{printer}"
        );
        assert_eq!(rig.moonraker.upgrades(), vec!["helixscreen".to_string()]);
    }
}

#[test]
fn the_zmod_restart_is_waited_for_not_confirmed_by_the_user() {
    use helix_installer_core::manifest::{Step, WaitTarget};
    let m = staging();
    let steps = &m.recipes["ad5m_zmod_enable"];
    let at = steps
        .iter()
        .position(|s| matches!(s, Step::MoonrakerGcode { script, .. } if script == "ENABLE_EXTRA_PLUGINS"))
        .unwrap();
    assert!(
        matches!(
            steps[at + 1],
            Step::WaitFor {
                target: WaitTarget::KlipperRestart,
                ..
            }
        ),
        "{:?}",
        steps[at + 1]
    );
}

// ---------------------------------------------------------------- refused printers

fn facts(v: serde_json::Value) -> Facts {
    serde_json::from_value(v).unwrap()
}

fn refused_as(f: &Facts) -> Option<(String, String)> {
    match identify(&staging(), f) {
        Identified::Refuse {
            printer_id: Some(p),
            doc,
            ..
        } => Some((p, doc)),
        _ => None,
    }
}

#[test]
fn a_host_whose_moonraker_gives_no_board_fact_is_refused_with_the_manual_install_guide() {
    for host in ["pi3_mainsailos", "cb1_voron"] {
        let mut f = fleet(host);
        f.remove("cpu_model");
        assert_eq!(
            identify(&staging(), &f),
            Identified::Refuse {
                printer_id: None,
                doc: GENERIC_REFUSE_DOC.into(),
                reason: "printer not recognized".into(),
            },
            "{host}"
        );
    }
}

/// The `ssh` command of the first probe whose fact is `board_ok`.
fn board_probe() -> String {
    staging().recipes["generic_install_board"]
        .iter()
        .find_map(|s| match s {
            helix_installer_core::manifest::Step::Probe {
                ssh: Some(cmd),
                fact: Some(fact),
                ..
            } if fact == "board_ok" => Some(cmd.clone()),
            _ => None,
        })
        .unwrap()
}

/// Runs the board probe with a real `sh`, reading `armbian` and `dt_model` in place of
/// /etc/armbian-release and /proc/device-tree/model.
#[cfg(target_os = "linux")]
fn run_board_probe(armbian: Option<&str>, dt_model: Option<&[u8]>) -> String {
    let dir = tempfile::tempdir().unwrap();
    let rel = dir.path().join("armbian-release");
    let model = dir.path().join("model");
    if let Some(a) = armbian {
        std::fs::write(&rel, a).unwrap();
    }
    if let Some(m) = dt_model {
        std::fs::write(&model, m).unwrap();
    }
    let cmd = board_probe()
        .replace("/etc/armbian-release", rel.to_str().unwrap())
        .replace("/proc/device-tree/model", model.to_str().unwrap());
    let out = std::process::Command::new("sh")
        .arg("-c")
        .arg(&cmd)
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    String::from_utf8(out.stdout).unwrap().trim().to_string()
}

// Runs the probe in the local `sh`: it is written for the printer's Linux userland (GNU or
// BusyBox `timeout`, POSIX paths), which macOS and Windows runners do not have.
#[cfg(target_os = "linux")]
#[test]
fn the_board_probe_accepts_known_sbcs_and_nothing_else() {
    let armbian = |board: &str| format!("BOARD={board}\nBOARD_NAME=\"x\"\nBOARDFAMILY=sun50iw9\n");
    for board in [
        "bigtreetech-cb1",
        "bigtreetech-cb2",
        "orangepi5",
        "orangepizero2",
        "rock-5b",
        "radxa-zero3",
    ] {
        assert_eq!(
            run_board_probe(Some(&armbian(board)), None),
            "yes",
            "{board}"
        );
    }
    for board in ["mkspi", "qidi", "sovol-sv08", ""] {
        assert_eq!(
            run_board_probe(Some(&armbian(board)), None),
            "no",
            "{board:?}"
        );
    }
    assert_eq!(
        run_board_probe(None, Some(b"Raspberry Pi 4 Model B Rev 1.4\0")),
        "yes"
    );
    assert_eq!(run_board_probe(None, Some(b"Rockchip RK3308 EVB\0")), "no");
    assert_eq!(
        run_board_probe(None, None),
        "no",
        "a host that names no board"
    );
}

#[tokio::test]
async fn a_cb1_voron_whose_board_is_not_whitelisted_is_refused_before_any_change() {
    let rig = Rig::new();
    rig.ssh.accept(ADDR, "biqu", "biqu");
    rig.ssh.set_fallback(|cmd| match cmd {
        HELIX_RUNNING => out("1234\n", 0),
        "id -u" => out("1000\n", 0),
        c if c == board_probe() => out("no\n", 0),
        _ => out("", 127),
    });
    rig.installer_succeeds("pi");
    let m = staging();
    let picked = identify(&m, &fleet("cb1_voron"));
    let mut r = rig.runner(&m, &picked, fleet("cb1_voron"));

    let trace = drive(&mut r, |p, _| match p {
        Prompt::Login { .. } => login("biqu", "biqu"),
        other => panic!("unexpected prompt {other:?}"),
    })
    .await;
    match &trace.end {
        Event::Refused { doc, .. } => assert_eq!(doc, GENERIC_REFUSE_DOC),
        other => panic!("expected Refused, got {other:?}"),
    }
    assert!(!r.state().committed);
    assert!(rig.installs().is_empty());
}

#[tokio::test]
async fn the_pi3_installs_without_the_ssh_board_check() {
    let rig = Rig::new();
    rig.ssh.accept(ADDR, "pi", "raspberry");
    rig.installer_succeeds("pi");
    let m = staging();
    let picked = identify(&m, &fleet("pi3_mainsailos"));
    assert_eq!(
        picked,
        recipe(
            "generic_klipper",
            StartState::Helix("v1.0.0".into()),
            "generic_update"
        )
    );
    let mut r = rig.runner(&m, &picked, fleet("pi3_mainsailos"));
    let trace = drive(&mut r, |p, _| match p {
        Prompt::Login { .. } => login("pi", "raspberry"),
        other => panic!("unexpected prompt {other:?}"),
    })
    .await;
    assert!(trace.done(), "{:?}", trace.end);
    assert!(!rig.ssh.commands().contains(&board_probe()));
}

#[test]
fn a_specific_printer_with_no_board_model_is_never_generic() {
    let m = staging();
    for (name, id) in [
        ("qidi_box", "qidi"),
        ("k2_plus", "k2"),
        ("k1c_helper_script", "k1"),
    ] {
        assert!(
            matches!(identify(&m, &fleet(name)), Identified::Recipe { ref printer_id, .. } if printer_id == id),
            "{name}: {:?}",
            identify(&m, &fleet(name))
        );
        assert!(
            matches!(
                identify_as(&m, "generic_klipper", &fleet(name)),
                Identified::Refuse { .. }
            ),
            "{name} picked as generic"
        );
    }
}

#[test]
fn an_unknown_board_on_debian_is_refused_not_given_the_pi_build() {
    let mut f = fleet("pi3_mainsailos");
    f.insert("cpu_model".into(), "Rockchip RK3562 EVB".into());
    assert!(matches!(
        identify(&staging(), &f),
        Identified::Refuse {
            printer_id: None,
            ..
        }
    ));
}

/// Synthetic facts for the printers the spec refuses. Each also carries a board model the
/// generic rule accepts, so the refusal must win over it.
#[test]
fn the_printers_the_spec_refuses_are_refused_with_their_own_guide() {
    let base = |objects: serde_json::Value, hostname: &str| {
        facts(json!({
            "has_moonraker": true, "cpu_arch": "aarch64", "cpu_model": "BigTreeTech CB1",
            "os_distribution": "Debian GNU/Linux 12 (bookworm)", "klipper_hostname": hostname,
            "klipper_objects": objects,
        }))
    };
    let cases = [
        (
            "qidi_tjc",
            base(
                json!([
                    "temperature_sensor Chamber_Thermal_Protection_Sensor",
                    "heater_generic chamber"
                ]),
                "mkspi",
            ),
        ),
        (
            "sovol",
            base(json!(["probe_pressure", "quad_gantry_level"]), "SV08"),
        ),
        (
            "flashforge_creator5_reforge",
            base(json!(["ff_toolchange", "zmod"]), "creator5"),
        ),
        (
            "anycubic_kobra",
            base(json!(["filament_hub", "extruder"]), "kobra"),
        ),
        ("elegoo_neptune4", base(json!(["extruder"]), "neptune4")),
    ];
    let m = staging();
    for (want, f) in cases {
        let (got, doc) = refused_as(&f).unwrap_or_else(|| panic!("{want}: {:?}", identify(&m, &f)));
        assert_eq!(got, want);
        let p = m.printers.iter().find(|p| p.id == want).unwrap();
        assert_eq!(doc, p.fallback.doc);
        assert!(p.refused && p.recipes.is_empty(), "{want}");
    }
    let creator: Facts =
        facts(json!({ "flashforge_udp.model": "Creator5Pro", "model": "Creator5Pro" }));
    assert_eq!(
        refused_as(&creator).map(|r| r.0).as_deref(),
        Some("flashforge_creator5")
    );
}

#[test]
fn no_fleet_printer_is_caught_by_a_refusal() {
    let m = staging();
    let refused: Vec<&str> = m
        .printers
        .iter()
        .filter(|p| p.refused)
        .map(|p| p.id.as_str())
        .collect();
    for name in ["qidi_box", "k2_plus", "k1c_helper_script", "ad5m_forgex"] {
        if let Identified::Refuse {
            printer_id: Some(p),
            ..
        } = identify(&m, &fleet(name))
        {
            assert!(!refused.contains(&p.as_str()), "{name} refused as {p}");
        }
    }
    for name in ["pi3_mainsailos", "cb1_voron"] {
        assert!(
            matches!(identify(&m, &fleet(name)), Identified::Recipe { .. }),
            "{name}"
        );
    }
}

#[test]
fn a_qidi_plus_5_is_a_qidi_by_its_chamber_sensor() {
    let plus5 = facts(json!({
        "has_moonraker": true, "cpu_arch": "aarch64", "klipper_hostname": "qidi-plus5",
        "os_distribution": "Debian GNU/Linux 11 (bullseye)",
        "klipper_objects": ["temperature_sensor Chamber_Thermal_Protection_Sensor", "extruder"],
    }));
    assert_eq!(
        identify(&staging(), &plus5),
        recipe("qidi", modded(), "qidi_install")
    );
}

#[tokio::test]
async fn a_creality_ke_on_helper_script_is_refused_before_anything_changes() {
    let rig = k1_rig(K1 {
        is_k1: false,
        ..STOCK_K1
    });
    rig.installer_succeeds("k1");
    let mut f = fleet("k1c_helper_script");
    f.remove("helix_installed");
    f.remove("helix_version");
    f.insert("services".into(), json!(["klipper", "moonraker"]));
    let m = staging();
    let picked = identify(&m, &f);
    let mut r = rig.runner(&m, &picked, f);

    let trace = drive(&mut r, next_only).await;
    match &trace.end {
        Event::Refused { reason, .. } => assert!(reason.contains("K1C"), "{reason}"),
        other => panic!("expected Refused, got {other:?}"),
    }
    assert!(rig.installs().is_empty());
}

#[tokio::test]
async fn a_grid_picked_stock_creality_that_is_no_k1_is_refused_before_simple_af() {
    let rig = k1_rig(K1 {
        is_k1: false,
        ..STOCK_K1
    });
    let m = staging();
    let picked = identify_as(&m, "k1", &Facts::new());
    let mut r = rig.runner(&m, &picked, Facts::new());

    let trace = drive(&mut r, stock_k1_answers).await;
    assert!(
        matches!(trace.end, Event::Refused { .. }),
        "{:?}",
        trace.end
    );
    assert!(!ran(&rig, SIMPLE_AF));
}

#[test]
fn simple_af_reuses_its_own_checkout_and_refuses_anything_else() {
    let m = staging();
    let cmd = m.recipes["k1_stock"]
        .iter()
        .find_map(|s| match s {
            helix_installer_core::manifest::Step::SshRun { command, .. } => Some(command.clone()),
            _ => None,
        })
        .unwrap();
    assert_eq!(cmd, SIMPLE_AF);
}

#[test]
fn an_ad5m_restores_by_the_mod_it_runs() {
    let m = staging();
    let zmod = facts(json!({ "cpu_arch": "armv7l", "klipper_objects": ["zmod", "mcu eboard"] }));
    for printer in ["ad5m", "ad5m_pro"] {
        assert_eq!(
            restore_for(&m, printer, &fleet("ad5m_forgex")).as_deref(),
            Some("ad5m_restore")
        );
        assert_eq!(
            restore_for(&m, printer, &zmod).as_deref(),
            Some("ad5m_zmod_restore")
        );
        assert_eq!(restore_for(&m, printer, &Facts::new()), None);
    }
}

/// Each printer whose removal backs up to this computer can write that backup back, with the
/// same login, Moonraker service and database folder its removal used; the AD5M picks the
/// Forge-X or ZMOD one by the mod it runs.
#[test]
fn a_backup_a_removal_made_is_restored_by_the_recipe_for_the_same_mod() {
    let m = staging();
    let zmod = facts(json!({ "cpu_arch": "armv7l", "klipper_objects": ["zmod", "mcu eboard"] }));
    let forgex = fleet("ad5m_forgex");
    let cases = [
        ("ad5m", &forgex, "ad5m_remove", "ad5m_restore_backup"),
        ("ad5m_pro", &forgex, "ad5m_remove", "ad5m_restore_backup"),
        (
            "ad5m",
            &zmod,
            "ad5m_zmod_remove",
            "ad5m_zmod_restore_backup",
        ),
        (
            "ad5m_pro",
            &zmod,
            "ad5m_zmod_remove",
            "ad5m_zmod_restore_backup",
        ),
        ("elegoo_cc1", &zmod, "cc1_remove", "cc1_restore_backup"),
        ("ad5x", &zmod, "ad5x_remove", "ad5x_restore_backup"),
        (
            "flashforge_creator5",
            &zmod,
            "creator5_remove",
            "creator5_restore_backup",
        ),
    ];
    for (printer, f, removal, restore) in cases {
        assert_eq!(
            remove_for(&m, printer, f).as_deref(),
            Some(removal),
            "{printer}"
        );
        assert_eq!(
            restore_backup_for(&m, printer, f).as_deref(),
            Some(restore),
            "{printer}"
        );
        let login = |id: &str| {
            m.recipes[id].iter().find_map(|s| match s {
                Step::SshLogin { logins, .. } => Some(serde_json::to_value(logins).unwrap()),
                _ => None,
            })
        };
        assert_eq!(
            login(removal),
            login(restore),
            "{restore} logs in as {removal}"
        );
        let backup = m.recipes[removal].iter().find_map(|s| match s {
            Step::Backup {
                moonraker, db_dir, ..
            } => Some((moonraker.clone(), db_dir.clone())),
            _ => None,
        });
        let put_back = m.recipes[restore].iter().find_map(|s| match s {
            Step::RestoreBackup {
                moonraker, db_dir, ..
            } => Some((Some(moonraker.clone()), db_dir.clone())),
            _ => None,
        });
        let (Some((b_mr, b_db)), Some((r_mr, r_db))) = (backup, put_back) else {
            panic!("{removal} backs up and {restore} writes back");
        };
        if b_mr.is_some() {
            assert_eq!(
                serde_json::to_value(&b_mr).unwrap(),
                serde_json::to_value(&r_mr).unwrap(),
                "{restore} stops Moonraker as {removal} does"
            );
        }
        if b_db.is_some() {
            assert_eq!(b_db, r_db, "{restore} writes the database {removal} read");
        }
    }
}

#[test]
fn an_ad5m_is_removed_by_the_mod_it_runs_and_every_removal_backs_up_first() {
    let m = staging();
    let zmod = facts(json!({ "cpu_arch": "armv7l", "klipper_objects": ["zmod", "mcu eboard"] }));
    for printer in ["ad5m", "ad5m_pro"] {
        assert_eq!(
            remove_for(&m, printer, &fleet("ad5m_forgex")).as_deref(),
            Some("ad5m_remove")
        );
        assert_eq!(
            remove_for(&m, printer, &zmod).as_deref(),
            Some("ad5m_zmod_remove")
        );
    }
    for p in m.printers.iter().filter(|p| p.restore.is_some()) {
        let Some(sel) = &p.remove else { continue };
        for r in sel.recipes() {
            let steps = &m.recipes[r];
            let backup = steps.iter().position(|s| matches!(s, Step::Backup { .. }));
            let login = steps
                .iter()
                .position(|s| matches!(s, Step::SshLogin { .. }));
            assert!(
                matches!((login, backup), (Some(l), Some(b)) if l < b),
                "{r} signs in, then backs up"
            );
            assert!(
                p.restores_to.contains_key(r),
                "{} says what {r} puts back",
                p.id
            );
        }
    }
}

#[test]
fn the_printers_the_recipes_lane_added_offer_a_removal_that_backs_up_to_this_computer() {
    let m = staging();
    for (printer, removal) in [
        ("elegoo_cc1", "cc1_remove"),
        ("flashforge_creator5", "creator5_remove"),
        ("snapmaker_u1", "u1_remove"),
    ] {
        assert_eq!(
            remove_for(&m, printer, &Facts::new()).as_deref(),
            Some(removal)
        );
        let targets: Vec<_> = m.recipes[removal]
            .iter()
            .filter_map(|s| match s {
                Step::Backup { targets, .. } => Some(targets.clone()),
                _ => None,
            })
            .collect();
        assert_eq!(targets.len(), 1, "{removal} backs up once");
        assert_eq!(
            serde_json::to_value(&targets[0]).unwrap(),
            json!(["computer"])
        );
    }
}

#[tokio::test]
async fn a_zmod_ad5m_restore_switches_the_screen_back() {
    let rig = Rig::new();
    let m = staging();
    moonraker_answers(&rig, json!({ "objects": [] }));
    let picked = recipe(
        "ad5m",
        StartState::Helix(String::new()),
        "ad5m_zmod_restore",
    );
    let mut r = rig.runner(&m, &picked, Facts::new());
    let trace = drive(&mut r, next_only).await;
    assert!(trace.done(), "{:?}", trace.end);
    assert_eq!(
        rig.moonraker.gcodes(),
        vec![(ADDR.to_string(), "DISPLAY_ON".to_string())]
    );
    assert!(rig.ssh.commands().is_empty());
}

// ---------------------------------------------------------------- the fleet

/// Each recorded printer identifies as exactly the printer it is.
#[test]
fn every_fleet_printer_identifies_as_itself_and_nothing_else() {
    let m = staging();
    let expect: &[(&str, Option<&str>)] = &[
        ("qidi_box", Some("qidi")),
        ("k2_plus", Some("k2")),
        ("k1c_helper_script", Some("k1")),
    ];
    for host in ["pi3_mainsailos", "cb1_voron"] {
        assert!(
            matches!(identify(&m, &fleet(host)), Identified::Recipe { ref printer_id, .. } if printer_id == "generic_klipper"),
            "{host}"
        );
    }
    for (name, want) in expect {
        let got = identify(&m, &fleet(name));
        match (want, &got) {
            (Some(id), Identified::Recipe { printer_id, .. }) => assert_eq!(printer_id, id),
            (
                None,
                Identified::Refuse {
                    printer_id: None, ..
                },
            ) => {}
            _ => panic!("{name}: {got:?}"),
        }
    }
    // Moonraker cannot tell a 5M from a 5M Pro, so the user is asked; both get one recipe.
    assert_eq!(
        identify(&m, &fleet("ad5m_forgex")),
        Identified::Ambiguous {
            candidates: vec!["ad5m".into(), "ad5m_pro".into()]
        }
    );
}

#[test]
fn a_picked_generic_host_cannot_be_a_qidi() {
    assert!(matches!(
        identify_as(&staging(), "generic_klipper", &fleet("qidi_box")),
        Identified::Refuse { printer_id: Some(ref p), .. } if p == "generic_klipper"
    ));
}

#[test]
fn the_forgex_ad5m_still_installs_as_an_ad5m() {
    let m = staging();
    let f = fleet("ad5m_forgex");
    assert_eq!(
        identify_as(&m, "ad5m", &f),
        recipe("ad5m", modded(), "ad5m_forgex_install")
    );
}

/// The AD5X's facts without `cpu_arch` (its system_info answer lost) and without the objects
/// named in `drop`.
fn ad5x_forgex_without(drop: &[&str]) -> Facts {
    let mut f = fleet("ad5x_forgex");
    f.remove("cpu_arch");
    let objects: Vec<serde_json::Value> = f["klipper_objects"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|o| !drop.contains(&o.as_str().unwrap()))
        .cloned()
        .collect();
    f.insert("klipper_objects".into(), json!(objects));
    f
}

const AD5X_IFS_OBJECTS: [&str; 3] = ["ifs", "ifs_materials", "ifs_toolhead_sensor toolhead"];

const AD5X_GUIDE: &str = "https://helixscreen.org/guide/install-ad5x/";

/// The AD5X is supported on ZMOD only: on Forge-X it is turned away with its guide, installed
/// or not, whichever model was picked, on the staging list and the published one.
#[test]
fn an_ad5x_running_forgex_is_refused_and_never_taken_for_anything_else() {
    let installed = fleet("ad5x_forgex");
    let mut bare = installed.clone();
    bare.insert("helix_installed".into(), json!(false));
    bare.remove("helix_version");
    let mut udp = bare.clone();
    udp.insert("flashforge_udp.model".into(), json!("AD5X"));
    udp.insert("model".into(), json!("AD5X"));
    let mut without_ifs = ad5x_forgex_without(&AD5X_IFS_OBJECTS);
    without_ifs.insert("cpu_arch".into(), json!("mips"));
    for m in [staging(), published()] {
        for f in [&installed, &bare, &udp, &without_ifs] {
            refused_with(&identify(&m, f), "ad5x_forgex", AD5X_GUIDE);
            for picked in ["ad5m", "ad5x", "generic_klipper"] {
                if m.printers.iter().any(|p| p.id == picked) {
                    refused_with(&identify_as(&m, picked, f), "ad5x_forgex", AD5X_GUIDE);
                }
            }
        }
    }
}

#[test]
fn a_forgex_printer_that_does_not_report_its_cpu_is_refused_not_offered_an_ad5m_recipe() {
    let m = staging();
    // A real AD5M whose cpu went unreported cannot be told apart from an AD5X either.
    let mut ad5m = fleet("ad5m_forgex");
    ad5m.remove("cpu_arch");
    let mut named_ad5m = fleet("ad5x_forgex");
    named_ad5m.remove("cpu_arch");
    named_ad5m.insert("flashforge_udp.model".into(), json!("Adventurer5M"));
    for f in [
        ad5x_forgex_without(&AD5X_IFS_OBJECTS),
        ad5x_forgex_without(&[]),
        ad5m,
        named_ad5m,
    ] {
        for picked in ["ad5m", "ad5m_pro"] {
            refused_with(&identify_as(&m, picked, &f), "ad5x_forgex", AD5X_GUIDE);
        }
    }
}

#[test]
fn a_zmod_ad5x_keeps_its_route_with_or_without_its_cpu() {
    let m = staging();
    let mut f = fleet("ad5x_forgex");
    f.insert("helix_installed".into(), json!(false));
    f.insert("os_distribution".into(), json!("Buildroot 2020.02.1"));
    let mut objects = zmod_ad5x_objects()["objects"].as_array().unwrap().clone();
    objects.extend(AD5X_IFS_OBJECTS.iter().map(|o| json!(o)));
    f.insert("klipper_objects".into(), json!(objects));
    let want = recipe("ad5x", modded(), "ad5x_enable_helix");
    assert_eq!(identify(&m, &f), want);
    f.remove("cpu_arch");
    assert_eq!(identify(&m, &f), want);
}

/// With Klipper's object list unread, nothing says which mod an AD5X with Moonraker runs.
#[test]
fn a_running_ad5x_whose_objects_are_unread_gets_no_zmod_recipe() {
    let m = staging();
    let mut f = fleet("ad5x_forgex");
    f.remove("klipper_objects");
    f.insert("flashforge_udp.model".into(), json!("AD5X"));
    refused_with(&identify(&m, &f), "ad5x", AD5X_GUIDE);
    f.insert("helix_installed".into(), json!(false));
    refused_with(&identify(&m, &f), "ad5x", AD5X_GUIDE);
    assert_eq!(remove_for(&m, "ad5x", &f), None);
}

#[test]
fn an_ad5m_whose_flashforge_reply_names_it_is_not_refused_without_its_cpu() {
    let m = staging();
    let mut f = fleet("ad5m_forgex");
    f.remove("cpu_arch");
    f.insert("flashforge_udp.model".into(), json!("Adventurer5M"));
    assert_eq!(
        identify_as(&m, "ad5m", &f),
        recipe("ad5m", modded(), "ad5m_forgex_install")
    );
}

fn not_recognized() -> Identified {
    Identified::Refuse {
        printer_id: None,
        doc: GENERIC_REFUSE_DOC.into(),
        reason: "printer not recognized".into(),
    }
}

#[test]
fn a_k1_whose_object_list_is_lost_is_not_called_an_ad5x() {
    let mut f = fleet("k1c_helper_script");
    f.remove("klipper_objects");
    assert!(
        matches!(identify(&staging(), &f), Identified::Refuse { printer_id: Some(ref p), .. } if p == "generic_klipper"),
        "{:?}",
        identify(&staging(), &f)
    );
}

#[test]
fn facts_that_name_nothing_a_refused_rule_needs_refuse_nothing() {
    let m = staging();
    assert_eq!(identify(&m, &Facts::new()), not_recognized());
    let mut f = Facts::new();
    f.insert("has_moonraker".into(), json!(true));
    assert_eq!(identify(&m, &f), not_recognized());
}

// ---------------------------------------------------------------- stock K1 texts and probes

#[cfg(unix)]
fn k1_stock_ota_probe() -> String {
    staging().recipes["k1_stock"]
        .iter()
        .find_map(|s| match s {
            Step::Probe {
                ssh: Some(cmd),
                fact: Some(fact),
                ..
            } if fact == "k1_firmware_version" => Some(cmd.clone()),
            _ => None,
        })
        .expect("k1_stock reads the firmware version")
}

#[cfg(unix)]
fn busybox() -> Option<PathBuf> {
    std::env::var_os("PATH")?
        .to_str()?
        .split(':')
        .map(|d| std::path::Path::new(d).join("busybox"))
        .find(|p| p.is_file())
}

/// The K1's firmware version probe run against an `/etc/ota_info` holding `ota_info`, by the
/// host's `sh` and `sed`, or with `busybox` by BusyBox's, as the K1 runs it.
#[cfg(unix)]
fn firmware_version_from(ota_info: &str, busybox: Option<&std::path::Path>) -> String {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("ota_info");
    std::fs::write(&file, ota_info).unwrap();
    let probe = k1_stock_ota_probe();
    assert!(probe.contains("/etc/ota_info"), "{probe}");
    let probe = probe.replace("/etc/ota_info", &file.display().to_string());
    let out = match busybox {
        None => std::process::Command::new("sh")
            .args(["-c", &probe])
            .output()
            .unwrap(),
        Some(bb) => {
            let bin = dir.path().join("bin");
            std::fs::create_dir(&bin).unwrap();
            std::os::unix::fs::symlink(bb, bin.join("sed")).unwrap();
            let path = format!(
                "{}:{}",
                bin.display(),
                std::env::var("PATH").unwrap_or_default()
            );
            std::process::Command::new(bb)
                .args(["sh", "-c", &probe])
                .env("PATH", path)
                .output()
                .unwrap()
        }
    };
    String::from_utf8_lossy(&out.stdout).into_owned()
}

#[cfg(unix)]
#[test]
fn the_k1_firmware_version_is_read_with_or_without_the_6_prefix() {
    let bb = busybox();
    if bb.is_none() {
        // CI installs it on Linux, so a missing one there is a broken setup, not a skip.
        assert!(
            !(cfg!(target_os = "linux") && std::env::var_os("CI").is_some()),
            "busybox is not installed on the Linux CI runner"
        );
    }
    // A stock K1C on 1.3.3.46 writes it without the prefix; other units write `6.1.3.3.46`.
    for ota_info in [
        "ota_version=1.3.3.46\nota_board_name=K1C\n",
        "ota_version=6.1.3.3.46\nota_board_name=K1C\n",
    ] {
        assert_eq!(
            firmware_version_from(ota_info, None),
            "1.3.3.46\n",
            "{ota_info}"
        );
        if let Some(bb) = &bb {
            assert_eq!(
                firmware_version_from(ota_info, Some(bb)),
                "1.3.3.46\n",
                "busybox: {ota_info}"
            );
        }
    }
}

#[test]
fn signing_lints_the_published_list_for_signing() {
    let wf = std::fs::read_to_string(repo().join(".github/workflows/manifest.yml")).unwrap();
    assert!(
        wf.contains("manifest-lint manifest/manifest.json manifest/img --signing"),
        "the publish job must refuse a recipe awaiting its hardware run"
    );
}

#[test]
fn the_k1_firmware_floor_compares_numerically() {
    let floor = staging().recipes["k1_stock"]
        .iter()
        .find_map(|s| match s {
            Step::Require {
                fact,
                range: Some(r),
                ..
            } if fact == "k1_firmware_version" => Some(r.clone()),
            _ => None,
        })
        .expect("k1_stock has a firmware floor");
    for (v, ok) in [
        ("1.3.3.46", true),
        ("1.3.3.5", true),
        ("1.3.3.4", false),
        ("1.3.10.1", true),
    ] {
        assert_eq!(
            floor.matches(&FwVersion::parse(v).unwrap()),
            ok,
            "{v} against {floor:?}"
        );
    }
}

/// The button under every `user_action` reads "I've done this" (ui/src/routes/Run.svelte).
#[test]
fn user_action_texts_name_the_button_the_screen_shows() {
    for (id, steps) in &staging().recipes {
        for s in steps {
            if let Step::UserAction { text, .. } = s {
                assert!(!text.contains("ress Next"), "{id}: {text}");
            }
        }
    }
}

#[test]
fn the_stock_k1_is_told_to_cancel_creality_s_update_offer_before_settings() {
    let steps = &staging().recipes["k1_stock"];
    let first_settings = steps
        .iter()
        .position(|s| match s {
            Step::Ask { question: t, .. } | Step::UserAction { text: t, .. } => {
                t.contains("Settings")
            }
            _ => false,
        })
        .expect("k1_stock sends the user into Settings");
    let cancel = steps[..first_settings].iter().find_map(|s| match s {
        Step::Info { text, .. } if text.contains("tap Cancel") => Some(text),
        _ => None,
    });
    let cancel = cancel.expect("the update offer is dealt with before Settings");
    assert!(!cancel.contains('\u{2014}'), "{cancel}");
}

// ---------------------------------------------------------------- the published manifest

fn published() -> Manifest {
    let bytes = std::fs::read(repo().join("manifest/manifest.json")).unwrap();
    serde_json::from_slice(&bytes).unwrap()
}

fn refused_with(id: &Identified, printer: &str, doc: &str) {
    match id {
        Identified::Refuse {
            printer_id, doc: d, ..
        } => {
            assert_eq!(printer_id.as_deref(), Some(printer), "{id:?}");
            assert_eq!(d, doc, "{id:?}");
        }
        other => panic!("expected {printer} refused with {doc}, got {other:?}"),
    }
}

#[test]
fn the_published_list_passes_the_strict_lint() {
    let errs = helix_installer_core::lint::lint(&published(), &repo().join("manifest/img"));
    assert!(errs.is_empty(), "{errs:?}");
}

#[test]
fn every_published_printer_that_installs_carries_its_hardware_runs() {
    let m = published();
    for p in m.printers.iter().filter(|p| !p.refused) {
        let v = p.verified.as_ref().unwrap_or_else(|| panic!("{}", p.id));
        assert!(!v.runs.is_empty(), "{}", p.id);
        assert!(!p.recipes.is_empty(), "{}", p.id);
    }
}

#[test]
fn every_fleet_printer_gets_its_verified_route_or_its_refusal_from_the_published_list() {
    let m = published();
    let helix = |v: &str| StartState::Helix(v.into());
    for (host, want) in [
        (
            "k1c_helper_script",
            recipe("k1", helix("v1.1.0-beta.9"), "k1_update"),
        ),
        (
            "pi3_mainsailos",
            recipe("generic_klipper", helix("v1.0.0"), "generic_update"),
        ),
        (
            "cb1_voron",
            recipe("generic_klipper", helix("v1.0.0"), "generic_update_board"),
        ),
        // Moonraker does not always see HelixScreen on the K2 or the Forge-X AD5M: the update
        // recipe finds it over SSH, or refuses. A QIDI's install finds it and becomes the update.
        ("k2_plus", recipe("k2", modded(), "k2_update")),
        (
            "ad5m_forgex",
            recipe("ad5m", modded(), "ad5m_forgex_update"),
        ),
        ("qidi_box", recipe("qidi", modded(), "qidi_install")),
    ] {
        assert_eq!(identify(&m, &fleet(host)), want, "{host}");
    }
}

#[test]
fn the_published_list_installs_on_a_modded_k1_and_refuses_a_stock_one() {
    let m = published();
    let doc = "https://helixscreen.org/guide/install-k1/";
    refused_with(&identify_as(&m, "k1", &Facts::new()), "k1", doc);
    let mut f = fleet("k1c_helper_script");
    f.remove("helix_installed");
    f.remove("helix_version");
    let got = identify(&m, &f);
    assert!(
        matches!(&got, Identified::Recipe { recipe_id, .. } if recipe_id == "k1_modded"),
        "{got:?}"
    );
}

#[test]
fn the_published_list_installs_on_a_klipper_host_that_has_no_helixscreen() {
    let m = published();
    for (host, want) in [
        ("pi3_mainsailos", "generic_install"),
        ("cb1_voron", "generic_install_board"),
    ] {
        let mut f = fleet(host);
        f.remove("helix_installed");
        f.remove("helix_version");
        assert_eq!(
            identify(&m, &f),
            recipe("generic_klipper", modded(), want),
            "{host}"
        );
    }
}

#[test]
fn a_stock_ad5m_and_zmod_are_refused_with_their_guides_on_the_published_list() {
    let m = published();
    refused_with(
        &identify_as(&m, "ad5m", &Facts::new()),
        "ad5m",
        "https://helixscreen.org/guide/install-ad5m/",
    );
    // ZMOD declares the IFS switch sensor only in its AD5X configs, so a ZMOD AD5M lists zmod
    // without it.
    let zmod_ad5m = Facts::from([
        ("has_moonraker".to_string(), json!(true)),
        ("cpu_arch".to_string(), json!("armv7l")),
        ("klipper_objects".to_string(), json!(["zmod", "mcu"])),
    ]);
    refused_with(
        &identify(&m, &zmod_ad5m),
        "ad5m",
        "https://helixscreen.org/guide/install-ad5m/",
    );
    let zmod_ad5x = Facts::from([("flashforge_udp.model".to_string(), json!("AD5X"))]);
    refused_with(
        &identify(&m, &zmod_ad5x),
        "ad5x",
        "https://helixscreen.org/guide/install-ad5x/",
    );
}

#[tokio::test]
async fn the_published_k1c_update_runs_as_it_did_on_the_printer() {
    let rig = k1c_update_rig("1.1.0-beta.10");
    let m = published();
    let picked = identify(&m, &fleet("k1c_helper_script"));
    let mut r = rig.runner(&m, &picked, fleet("k1c_helper_script"));
    let trace = drive(&mut r, next_only).await;
    assert!(trace.done(), "{:?}", trace.end);
    assert!(rig.installs()[0].0.ends_with("--progress --update"));
}

#[tokio::test]
async fn a_published_k2_update_finds_helixscreen_over_ssh_or_refuses_before_any_change() {
    let rig = k2_rig("creality_2024", true);
    rig.ssh
        .on_command(INSTALLED_VERSION_PROBE, out("v1.0.4\n", 0));
    let m = published();
    let picked = identify(&m, &fleet("k2_plus"));
    let mut r = rig.runner(&m, &picked, fleet("k2_plus"));
    let trace = drive(&mut r, next_only).await;
    assert!(trace.done(), "{:?}", trace.end);
    assert!(rig.installs()[0].0.ends_with("--progress --update"));
    match &trace.prompts[..] {
        [Prompt::UserAction { image, .. }] => {
            assert_eq!(*image, None, "the root-account picture is not drawn yet")
        }
        other => panic!("{other:?}"),
    }

    let rig = k2_rig("creality_2024", false);
    let mut r = rig.runner(&m, &picked, fleet("k2_plus"));
    let trace = drive(&mut r, next_only).await;
    match &trace.end {
        Event::Refused { reason, doc, .. } => {
            assert!(reason.contains("not installed"), "{reason}");
            assert_eq!(doc, "https://helixscreen.org/guide/install-k2/");
        }
        other => panic!("expected a refusal, got {other:?}"),
    }
    assert!(rig.installer_runs().is_empty());
    assert!(rig.ssh.uploads().is_empty());
    assert!(!r.state().committed);
}

#[tokio::test]
async fn a_published_forgex_update_finds_helixscreen_over_ssh_or_refuses_before_any_change() {
    let m = published();
    let picked = identify(&m, &fleet("ad5m_forgex"));

    let rig = forgex_rig();
    rig.ssh.on_command(INIT_SCRIPTS_PROBE, out("yes\n", 0));
    rig.ssh
        .on_command(INSTALLED_VERSION_PROBE, out("v1.0.4\n", 0));
    let mut r = rig.runner(&m, &picked, fleet("ad5m_forgex"));
    let trace = drive(&mut r, next_only).await;
    assert!(trace.done(), "{:?}", trace.end);
    assert_eq!(r.state().recipe_id, "ad5m_forgex_update");

    let rig = forgex_rig();
    let mut r = rig.runner(&m, &picked, fleet("ad5m_forgex"));
    let trace = drive(&mut r, next_only).await;
    match &trace.end {
        Event::Refused { reason, doc, .. } => {
            assert!(reason.contains("not installed"), "{reason}");
            assert_eq!(doc, "https://helixscreen.org/guide/install-ad5m/");
        }
        other => panic!("expected a refusal, got {other:?}"),
    }
    assert!(rig.installer_runs().is_empty());
    assert!(!r.state().committed);
}

const QIDI_HELIX_PROBE: &str =
    "test -e /etc/systemd/system/helixscreen.service && echo yes || echo no";

/// The fleet Q2 on mks/makerbase (sudo with its password), HelixScreen there or not.
fn qidi_rig(helix_there: bool) -> Rig {
    let rig = Rig::new();
    rig.ssh.accept(ADDR, "mks", "makerbase");
    rig.ssh.set_fallback(move |cmd| match cmd {
        HELIX_RUNNING => out("1234\n", 0),
        "id -u" => out("1000\n", 0),
        "sudo -n true" => out("", 1),
        QIDI_HELIX_PROBE => out(if helix_there { "yes\n" } else { "no\n" }, 0),
        _ => out("", 127),
    });
    rig.installer_succeeds("pi");
    rig
}

#[tokio::test]
async fn a_published_qidi_install_becomes_the_update_when_helixscreen_is_there() {
    let m = published();
    let picked = identify(&m, &fleet("qidi_box"));

    let rig = qidi_rig(true);
    rig.ssh
        .on_command(INSTALLED_VERSION_PROBE, out("v1.1.0-beta.9\n", 0));
    let mut r = rig.runner(&m, &picked, fleet("qidi_box"));
    let trace = drive(&mut r, next_only).await;
    assert!(trace.done(), "{:?}", trace.end);
    assert_eq!(r.state().recipe_id, "qidi_update");
    assert!(rig.installs()[0].0.ends_with("--progress --update"));

    let rig = qidi_rig(false);
    let mut r = rig.runner(&m, &picked, fleet("qidi_box"));
    let trace = drive(&mut r, next_only).await;
    assert!(trace.done(), "{:?}", trace.end);
    assert_eq!(r.state().recipe_id, "qidi_install");
    assert!(!rig.installs()[0].0.contains("--update"));
}

#[tokio::test]
async fn a_stable_install_is_refused_before_any_change_until_helixscreen_1_1() {
    let rig = Rig::new();
    rig.publish(Channel::Stable, "1.0.5");
    rig.ssh.accept(ADDR, "pi", "raspberry");
    rig.ssh.set_fallback(|cmd| match cmd {
        HELIX_RUNNING => out("1234\n", 0),
        "id -u" => out("1000\n", 0),
        "sudo -n true" => out("", 1),
        _ => out("", 127),
    });
    rig.ssh
        .on_command(INSTALLED_VERSION_PROBE, out("v1.0.0\n", 0));
    rig.installer_succeeds("pi");
    let m = published();
    let picked = identify(&m, &fleet("pi3_mainsailos"));
    let mut r = rig.runner(&m, &picked, fleet("pi3_mainsailos"));
    let trace = drive(&mut r, |p, _| match p {
        Prompt::Login { .. } => login("pi", "raspberry"),
        other => panic!("unexpected prompt {other:?}"),
    })
    .await;
    match &trace.end {
        Event::Refused { reason, doc, .. } => {
            assert!(reason.contains("HelixScreen 1.1 and newer"), "{reason}");
            assert!(reason.contains("the usual way"), "{reason}");
            assert!(reason.contains("1.0.5"), "{reason}");
            assert_eq!(doc, "https://helixscreen.org/upgrading/");
        }
        other => panic!("expected a refusal, got {other:?}"),
    }
    assert!(
        rig.installer_runs().is_empty(),
        "{:?}",
        rig.installer_runs()
    );
    assert!(rig.ssh.uploads().is_empty());
    assert!(!r.state().committed);
    assert_eq!(r.state().recipe_id, "generic_update");
}

// ---------------------------------------------------------------- CC1, Creator 5, U1

fn cosmos_facts(helix: bool) -> Facts {
    let mut f = facts(json!({
        "has_moonraker": true, "cpu_arch": "armv7l", "klipper_hostname": "cosmos",
        "os_distribution": "OpenCentauri COSMOS",
        "klipper_objects": ["gcode_macro _COSMOS_SETTINGS", "extruder", "heater_bed"],
    }));
    if helix {
        f.insert("helix_installed".into(), json!(true));
        f.insert("helix_version".into(), json!("v1.0.0"));
    }
    f
}

const CC1_PROBE: &str = "test -e /etc/init.d/helixscreen && echo yes || echo no";

fn cc1_rig(helix_there: bool) -> Rig {
    let rig = with_build(Rig::new(), "cc1");
    rig.ssh.accept(ADDR, "root", "cosmos-password");
    rig.ssh.on_command(
        CC1_PROBE,
        out(if helix_there { "yes\n" } else { "no\n" }, 0),
    );
    rig.ssh
        .on_command(INSTALLED_VERSION_PROBE, out("v1.0.4\n", 0));
    rig.installer_succeeds("cc1");
    rig
}

fn cc1_answers(p: &Prompt, _: usize) -> Input {
    match p {
        Prompt::Login { .. } => login("root", "cosmos-password"),
        other => panic!("unexpected prompt {other:?}"),
    }
}

#[test]
fn a_cosmos_centauri_carbon_gets_the_cc1_recipes() {
    let m = staging();
    assert_eq!(
        identify(&m, &cosmos_facts(false)),
        recipe("elegoo_cc1", modded(), "cc1_install")
    );
    assert_eq!(
        identify(&m, &cosmos_facts(true)),
        recipe(
            "elegoo_cc1",
            StartState::Helix("v1.0.0".into()),
            "cc1_update"
        )
    );
}

#[tokio::test]
async fn cc1_install_asks_for_the_login_and_installs_into_user_resource() {
    let rig = cc1_rig(false);
    let m = staging();
    let picked = identify(&m, &cosmos_facts(false));
    let mut r = rig.runner(&m, &picked, cosmos_facts(false));
    let trace = drive(&mut r, cc1_answers).await;
    assert!(trace.done(), "{:?}", trace.end);
    assert_eq!(
        rig.installs()[0].0,
        "sh '/user-resource/install.sh' --local '/user-resource/helixscreen-cc1-v1.1.0.tar.gz' --progress"
    );
}

#[tokio::test]
async fn cc1_update_updates_and_cc1_restore_uninstalls() {
    let rig = cc1_rig(true);
    let m = staging();
    let picked = identify(&m, &cosmos_facts(true));
    let mut r = rig.runner(&m, &picked, cosmos_facts(true));
    let trace = drive(&mut r, cc1_answers).await;
    assert!(trace.done(), "{:?}", trace.end);
    assert!(rig.installs()[0].0.ends_with("--progress --update"));

    let rig = cc1_rig(true);
    let picked = recipe(
        "elegoo_cc1",
        StartState::Helix(String::new()),
        "cc1_restore",
    );
    let mut r = rig.runner(&m, &picked, cosmos_facts(true));
    let trace = drive(&mut r, |p, n| match p {
        Prompt::Info { .. } => Input::Next,
        other => cc1_answers(other, n),
    })
    .await;
    assert!(trace.done(), "{:?}", trace.end);
    assert_eq!(
        rig.installs()[0].0,
        "sh '/user-resource/install.sh' --uninstall --progress"
    );
}

#[tokio::test]
async fn a_cc1_found_without_helixscreen_is_switched_from_the_update_to_the_install() {
    let rig = cc1_rig(false);
    let m = staging();
    let picked = recipe(
        "elegoo_cc1",
        StartState::Helix("v1.0.0".into()),
        "cc1_update",
    );
    let mut r = rig.runner(&m, &picked, cosmos_facts(false));
    let trace = drive(&mut r, cc1_answers).await;
    assert!(trace.done(), "{:?}", trace.end);
    assert_eq!(r.state().recipe_id, "cc1_install");
    assert!(rig.installs()[0].0.ends_with("--progress"));
}

fn creator5_facts(version: Option<&str>) -> Facts {
    let mut f = facts(json!({
        "has_moonraker": true, "cpu_arch": "mips", "klipper_hostname": "creator5",
        "flashforge_udp.model": "Creator5Pro",
        "klipper_objects": ["gcode_button extruder_grab1", "zmod_color", "extruder"],
    }));
    if let Some(v) = version {
        f.insert("helix_installed".into(), json!(true));
        f.insert("helix_version".into(), json!(v));
        f.insert("helix_update_entry".into(), json!(true));
    }
    f
}

/// The lab's Creator 5 Pro: a beta-channel HelixScreen that only Z-Mod's `helix = 1` shows,
/// with no update manager entry to update it through.
fn creator5_beta_facts() -> Facts {
    let mut f = creator5_facts(None);
    f.insert("helix_installed".into(), json!(true));
    f
}

#[tokio::test]
async fn a_creator5_beta_install_without_an_update_entry_is_refused_before_anything_changes() {
    let m = staging();
    let picked = identify(&m, &creator5_beta_facts());
    assert_eq!(
        picked,
        recipe(
            "flashforge_creator5",
            StartState::Helix(String::new()),
            "creator5_beta_update"
        )
    );
    let rig = Rig::new();
    let f = creator5_beta_facts();
    moonraker_answers_on(
        &rig,
        json!({ "objects": f["klipper_objects"].clone() }),
        "mips",
    );
    let mut r = rig.runner(&m, &picked, f);
    let trace = drive(&mut r, showing_answers).await;
    assert!(
        matches!(&trace.end, Event::Refused { reason, .. } if reason.contains("no update entry")),
        "{:?}",
        trace.end
    );
    assert!(rig.moonraker.upgrades().is_empty());
    assert!(rig.moonraker.gcodes().is_empty());
}

#[test]
fn a_zmod_creator5_gets_the_zmod_recipes_and_a_reforge_one_is_refused() {
    let m = staging();
    assert_eq!(
        identify(&m, &creator5_facts(Some("0.0.1"))),
        recipe(
            "flashforge_creator5",
            StartState::Helix("0.0.1".into()),
            "creator5_switch_screen"
        )
    );
    assert_eq!(
        identify(&m, &creator5_facts(Some("v1.1.0"))),
        recipe(
            "flashforge_creator5",
            StartState::Helix("v1.1.0".into()),
            "creator5_zmod_update"
        )
    );
    let mut switched_back = creator5_facts(Some("v1.1.0"));
    switched_back.insert("zmod_helix".into(), json!(false));
    assert_eq!(
        identify(&m, &switched_back),
        recipe(
            "flashforge_creator5",
            StartState::Helix("v1.1.0".into()),
            "creator5_show_helix"
        )
    );
    let mut reforge = creator5_facts(Some("0.0.1"));
    reforge.insert(
        "klipper_objects".into(),
        json!(["ff_toolchange", "toolchanger", "extruder"]),
    );
    assert_eq!(
        refused_as(&reforge).map(|r| r.0).as_deref(),
        Some("flashforge_creator5_reforge")
    );
}

/// Without the plugin command (Z-Mod before 1.7.5) nothing can turn HelixScreen on.
#[tokio::test]
async fn a_creator5_with_z_mod_and_no_helixscreen_gets_it_as_a_plugin() {
    let m = staging();
    let mut f = creator5_facts(None);
    refused_as(&f).expect("no plugin command");
    let objects = json!([
        "gcode_button extruder_grab1",
        "zmod_color",
        "gcode_macro _PLUGIN_TOGGLE"
    ]);
    f.insert("klipper_objects".into(), objects.clone());
    let picked = identify(&m, &f);
    assert_eq!(
        picked,
        recipe("flashforge_creator5", modded(), "creator5_enable_helix")
    );
    let rig = Rig::new();
    moonraker_answers_on(&rig, json!({ "objects": objects }), "mips");
    ad5x_ssh(&rig);
    let mut r = rig.runner(&m, &picked, f);
    let trace = drive(&mut r, next_only).await;
    assert!(trace.done(), "{:?}", trace.end);
    assert_eq!(rig.moonraker.gcodes(), ad5x_plugin_gcodes());
    assert!(rig
        .ssh
        .commands()
        .contains(&AD5X_MOONRAKER_RESTART.to_string()));
    assert_eq!(rig.moonraker.upgrades(), vec!["helixscreen".to_string()]);
}

#[tokio::test]
async fn creator5_switch_screen_updates_through_moonraker_then_turns_the_stock_display_off() {
    let rig = Rig::new();
    let f = creator5_facts(Some("0.0.1"));
    moonraker_answers_on(
        &rig,
        json!({ "objects": f["klipper_objects"].clone() }),
        "mips",
    );
    ad5x_ssh(&rig);
    let m = staging();
    let picked = identify(&m, &f);
    let mut r = rig.runner(&m, &picked, f);
    let trace = drive(&mut r, next_only).await;
    assert!(trace.done(), "{:?}", trace.end);
    assert_eq!(
        rig.moonraker.gcodes(),
        vec![(ADDR.to_string(), "DISPLAY_OFF HELIX=1".to_string())]
    );
    assert_eq!(rig.moonraker.upgrades(), vec!["helixscreen".to_string()]);
}

#[tokio::test]
async fn creator5_update_only_updates_through_moonraker_and_restore_turns_the_display_on() {
    let rig = Rig::new();
    let f = creator5_facts(Some("v1.1.0"));
    moonraker_answers_on(
        &rig,
        json!({ "objects": f["klipper_objects"].clone() }),
        "mips",
    );
    ad5x_ssh(&rig);
    let m = staging();
    let picked = identify(&m, &f);
    let mut r = rig.runner(&m, &picked, f.clone());
    let trace = drive(&mut r, next_only).await;
    assert!(trace.done(), "{:?}", trace.end);
    assert!(rig.moonraker.gcodes().is_empty());
    assert_eq!(rig.moonraker.upgrades(), vec!["helixscreen".to_string()]);

    let rig = Rig::new();
    moonraker_answers_on(
        &rig,
        json!({ "objects": f["klipper_objects"].clone() }),
        "mips",
    );
    let picked = recipe(
        "flashforge_creator5",
        StartState::Helix(String::new()),
        "creator5_restore",
    );
    let mut r = rig.runner(&m, &picked, f);
    let trace = drive(&mut r, showing_answers).await;
    assert!(trace.done(), "{:?}", trace.end);
    assert_eq!(
        rig.moonraker.gcodes(),
        vec![(ADDR.to_string(), "DISPLAY_ON".to_string())]
    );
}

/// A beta install has no update entry; switched back to the stock screen, it is turned on again
/// as it is, never replaced by the stable release.
#[tokio::test]
async fn a_switched_back_creator5_is_turned_on_without_an_update_when_its_files_are_there() {
    let m = staging();
    let mut f = creator5_beta_facts();
    f.insert("zmod_helix".into(), json!(false));
    f.get_mut("klipper_objects")
        .unwrap()
        .as_array_mut()
        .unwrap()
        .push(json!("gcode_macro _PLUGIN_TOGGLE"));
    let picked = identify(&m, &f);
    assert_eq!(
        picked,
        recipe(
            "flashforge_creator5",
            StartState::Helix(String::new()),
            "creator5_show_helix"
        )
    );
    for there in [true, false] {
        let rig = Rig::new();
        moonraker_answers_on(
            &rig,
            json!({ "objects": f["klipper_objects"].clone() }),
            "mips",
        );
        ad5x_ssh(&rig);
        rig.ssh.on_command(
            ZMOD_HELIX_FILES,
            out(if there { "yes\n" } else { "no\n" }, 0),
        );
        let mut r = rig.runner(&m, &picked, f.clone());
        let trace = drive(&mut r, next_only).await;
        assert!(rig.moonraker.upgrades().is_empty());
        if there {
            assert!(trace.done(), "{:?}", trace.end);
            assert_eq!(
                rig.moonraker.gcodes(),
                vec![(ADDR.to_string(), "DISPLAY_OFF HELIX=1".to_string())]
            );
        } else {
            assert!(
                matches!(&trace.end, Event::Refused { .. }),
                "{:?}",
                trace.end
            );
            assert!(rig.moonraker.gcodes().is_empty());
        }
    }
}

fn u1_facts(helix: bool) -> Facts {
    let mut f = facts(json!({
        "has_moonraker": true, "cpu_arch": "aarch64", "klipper_hostname": "lava",
        "klipper_objects": ["machine_state_manager", "homing_precise_corexy", "extruder"],
    }));
    if helix {
        f.insert("helix_installed".into(), json!(true));
        f.insert("helix_version".into(), json!("v1.0.0"));
    }
    f
}

const U1_PROBE: &str =
    "test -e /userdata/helixscreen/config/helixscreen.init && echo yes || echo no";

fn u1_rig(helix_there: bool) -> Rig {
    let rig = with_build(Rig::new(), "snapmaker-u1");
    rig.ssh.accept(ADDR, "root", "snapmaker");
    rig.net.answer(ADDR, 22, Some("SSH-2.0-dropbear"));
    rig.ssh
        .on_command(U1_PROBE, out(if helix_there { "yes\n" } else { "no\n" }, 0));
    rig.ssh
        .on_command(INSTALLED_VERSION_PROBE, out("v1.0.4\n", 0));
    rig.installer_succeeds("snapmaker-u1");
    moonraker_answers_on(
        &rig,
        json!({ "objects": u1_facts(false)["klipper_objects"].clone() }),
        "aarch64",
    );
    rig
}

#[tokio::test]
async fn u1_install_has_root_access_turned_on_then_installs_into_userdata() {
    let rig = u1_rig(false);
    let m = staging();
    let picked = identify(&m, &u1_facts(false));
    assert_eq!(picked, recipe("snapmaker_u1", modded(), "u1_install"));
    let mut r = rig.runner(&m, &picked, u1_facts(false));
    let trace = drive(&mut r, next_only).await;
    assert!(trace.done(), "{:?}", trace.end);
    match &trace.prompts[..] {
        [Prompt::UserAction { text, .. }] => assert!(text.contains("Root access"), "{text}"),
        other => panic!("{other:?}"),
    }
    assert_eq!(
        rig.installs()[0].0,
        "sh '/userdata/install.sh' --local '/userdata/helixscreen-snapmaker-u1-v1.1.0.tar.gz' --progress"
    );
}

#[tokio::test]
async fn u1_update_updates_and_u1_restore_uninstalls_then_restarts_the_printer() {
    let m = staging();
    let rig = u1_rig(true);
    let picked = identify(&m, &u1_facts(true));
    assert_eq!(r_id(&picked), "u1_update");
    let mut r = rig.runner(&m, &picked, u1_facts(true));
    let trace = drive(&mut r, next_only).await;
    assert!(trace.done(), "{:?}", trace.end);
    assert!(rig.installs()[0].0.ends_with("--progress --update"));

    let rig = u1_rig(true);
    let picked = recipe(
        "snapmaker_u1",
        StartState::Helix(String::new()),
        "u1_restore",
    );
    let mut r = rig.runner(&m, &picked, u1_facts(true));
    let trace = drive(&mut r, next_only).await;
    assert!(trace.done(), "{:?}", trace.end);
    assert_eq!(
        rig.installs()[0].0,
        "sh '/userdata/install.sh' --uninstall --progress"
    );
    assert!(
        rig.ssh.commands().iter().any(|c| c.contains("reboot")),
        "the stock screen comes back only after a restart: {:?}",
        rig.ssh.commands()
    );
}

fn r_id(i: &Identified) -> &str {
    match i {
        Identified::Recipe { recipe_id, .. } => recipe_id,
        other => panic!("{other:?}"),
    }
}

/// A rig whose releases also carry a build for `platform`.
fn with_build(rig: Rig, platform: &str) -> Rig {
    for channel in [Channel::Stable, Channel::Beta] {
        rig.publish_with(
            channel,
            "1.1.0",
            INSTALL_SH,
            &["pi", "pi32", "k1", "k2", "ad5m", "ad5x", platform],
        );
    }
    rig
}

/// Answers the "is HelixScreen showing" question a run without SSH ends on.
fn showing_answers(p: &Prompt, _: usize) -> Input {
    match p {
        Prompt::Ask { .. } => Input::Choice("yes".into()),
        other => next_only(other, 0),
    }
}

/// The Moonraker service the zmod and Forge-X removals stop for the database copy: the chroot's
/// own `S65moonraker`, never zmod's `S99moon`, whose stop also takes down the web server and
/// screen and whose start reruns the whole mod boot.
#[test]
fn chroot_printers_stop_only_moonraker_inside_their_chroot() {
    let m = staging();
    for (recipe, chroot, script) in [
        (
            "ad5x_remove",
            "/usr/data/.mod/.zmod",
            "/etc/init.d/S65moonraker",
        ),
        (
            "creator5_remove",
            "/usr/data/.mod/.zmod",
            "/etc/init.d/S65moonraker",
        ),
        (
            "ad5m_zmod_remove",
            "/data/.mod/.zmod",
            "/etc/init.d/S65moonraker",
        ),
        (
            "ad5m_remove",
            "/data/.mod/.forge-x",
            "/opt/config/mod/.root/S65moonraker",
        ),
    ] {
        let service = m.recipes[recipe]
            .iter()
            .find_map(|s| match s {
                Step::Backup { moonraker, .. } => moonraker.clone(),
                _ => None,
            })
            .unwrap_or_else(|| panic!("{recipe} names a Moonraker service"));
        assert_eq!(
            service.stop,
            format!("chroot {chroot} {script} stop"),
            "{recipe}"
        );
        assert_eq!(
            service.start,
            format!("chroot {chroot} {script} start"),
            "{recipe}"
        );
    }
}

/// Every Z-Mod recipe stops and starts Moonraker the way Z-Mod's own `.shell/zmod.sh` does:
/// `chroot ${MOD} /etc/init.d/S65moonraker`, with `MOD` from each board's `.shell/0.sh`
/// (`/usr/data/.mod/.zmod` on the AD5X and Creator 5, `/data/.mod/.zmod` on the AD5M).
#[test]
fn zmod_recipes_run_the_chroots_own_moonraker_init_script() {
    let m = staging();
    let mut seen = Vec::new();
    for (id, steps) in &m.recipes {
        for s in steps {
            let service = match s {
                Step::Backup { moonraker, .. } => moonraker.as_ref(),
                Step::RestoreBackup { moonraker, .. } => Some(moonraker),
                _ => None,
            };
            let Some(service) = service.filter(|v| v.stop.contains(".mod/.zmod")) else {
                continue;
            };
            let chroot = if id.starts_with("ad5m") {
                "/data/.mod/.zmod"
            } else {
                "/usr/data/.mod/.zmod"
            };
            for (cmd, verb) in [(&service.stop, "stop"), (&service.start, "start")] {
                assert_eq!(
                    cmd,
                    &format!("chroot {chroot} /etc/init.d/S65moonraker {verb}"),
                    "{id}"
                );
            }
            seen.push(id.clone());
        }
    }
    seen.sort();
    assert_eq!(
        seen,
        [
            "ad5m_zmod_backup",
            "ad5m_zmod_remove",
            "ad5m_zmod_restore_backup",
            "ad5x_backup",
            "ad5x_remove",
            "ad5x_restore_backup",
            "creator5_backup",
            "creator5_remove",
            "creator5_restore_backup",
        ]
    );
}

/// A removal that reboots the printer has it back once its wait for Klipper's restart is done,
/// and not before; one with no reboot never says it restarted.
#[test]
fn a_run_has_restarted_the_printer_only_after_its_restart_wait() {
    let m = staging();
    let k1 = &m.recipes["k1_remove"];
    let wait = k1
        .iter()
        .position(|s| {
            matches!(
                s,
                Step::WaitFor {
                    target: WaitTarget::KlipperRestart,
                    ..
                }
            )
        })
        .unwrap();
    assert!(!restarted_before(k1, wait));
    assert!(restarted_before(k1, wait + 1));
    assert!(restarted_before(k1, k1.len()));
    let generic = &m.recipes["generic_remove"];
    assert!(!restarted_before(generic, generic.len()));
}

/// The backup's database folder for each removal: a Moonraker whose data path leads to a stale
/// LMDB (the chroot printers) names its live folder, as the printer's own shell sees it; every
/// other one finds it from Moonraker.
#[test]
fn each_removal_backs_up_the_database_folder_its_printer_uses() {
    let m = staging();
    for (id, want) in [
        ("generic_remove", None),
        ("k1_remove", None),
        ("ad5m_remove", Some("/opt/config/mod_data/database")),
        ("ad5m_zmod_remove", Some("/opt/config/mod_data/database")),
        ("ad5x_remove", Some("/usr/data/config/mod_data/database")),
        (
            "creator5_remove",
            Some("/usr/data/config/mod_data/database"),
        ),
    ] {
        let db_dir = m.recipes[id].iter().find_map(|s| match s {
            Step::Backup { db_dir, .. } => Some(db_dir.clone()),
            _ => None,
        });
        assert_eq!(db_dir, Some(want.map(String::from)), "{id}");
    }
}

/// A Forge-X or Z-Mod config folder holds the mod's own tree, and on Forge-X HelixScreen's
/// program: every removal's backup leaves out what its restore never writes back, keeping the
/// HelixScreen settings the restore does. Other printers' config folders hold only config.
#[test]
fn mod_printers_back_up_config_without_the_software_in_it() {
    let m = staging();
    let restore_helix = |id: &str| {
        m.recipes[id]
            .iter()
            .find_map(|s| match s {
                Step::RestoreBackup { helix, .. } => helix.clone(),
                _ => None,
            })
            .unwrap()
    };
    let mut seen = 0;
    for (id, steps) in m.recipes.iter().filter(|(id, _)| id.ends_with("_remove")) {
        let Some(leave_out) = steps.iter().find_map(|s| match s {
            Step::Backup { leave_out, .. } => Some(leave_out.clone()),
            _ => None,
        }) else {
            continue;
        };
        let want = match id.as_str() {
            "ad5m_remove" => {
                let h = restore_helix(&id.replace("_remove", "_restore_backup"));
                let mut paths = vec!["mod".to_string()];
                paths.extend(h.payload);
                Some(ConfigLeaveOut {
                    paths,
                    keep: h.settings,
                })
            }
            "ad5m_zmod_remove" | "ad5x_remove" | "creator5_remove" => Some(ConfigLeaveOut {
                paths: vec!["mod".into()],
                keep: vec![],
            }),
            _ => None,
        };
        seen += usize::from(want.is_some());
        assert_eq!(leave_out, want, "{id}");
    }
    assert_eq!(seen, 4);
}

/// "Back up this printer" takes the backup the printer's removal takes (parts, targets, space
/// checks, Moonraker service, database folder), chosen by the same facts, and stops there.
#[test]
fn every_printer_with_a_removal_can_be_backed_up_alone_as_its_removal_backs_it_up() {
    let m = staging();
    let zmod = facts(json!({ "cpu_arch": "armv7l", "klipper_objects": ["zmod", "mcu eboard"] }));
    let forgex = fleet("ad5m_forgex");
    let mut seen = 0;
    for p in m.printers.iter().filter(|p| p.remove.is_some()) {
        for f in [&forgex, &zmod, &Facts::new()] {
            let Some(removal) = remove_for(&m, &p.id, f) else {
                assert_eq!(backup_for(&m, &p.id, f), None, "{}", p.id);
                continue;
            };
            let backup = backup_for(&m, &p.id, f)
                .unwrap_or_else(|| panic!("{} has no backup for {removal}", p.id));
            let step = |id: &str| {
                m.recipes[id].iter().find_map(|s| match s {
                    Step::Backup { .. } => {
                        let mut v = serde_json::to_value(s).unwrap();
                        v.as_object_mut().unwrap().remove("commits");
                        Some(v)
                    }
                    _ => None,
                })
            };
            assert_eq!(
                step(&backup),
                step(&removal),
                "{backup} backs up as {removal}"
            );
            assert!(
                matches!(m.recipes[&backup].last(), Some(Step::Backup { .. })),
                "{backup} stops after its backup"
            );
            seen += 1;
        }
    }
    assert!(seen >= 11, "{seen}");
}

/// The lab's K2 Plus runs a community systemd image (Buildroot), not Creality's OpenWrt
/// firmware. The image ships HelixScreen and its own units, so an installed copy is updated by
/// its own recipe and one that is missing is refused with the K2 guide; the stock K2 recipes,
/// which stop Moonraker through an init script the image lacks, never reach it, even when K2
/// is picked by hand. A stock K2 still gets its recipes.
#[test]
fn a_k2_on_the_community_systemd_image_gets_its_own_update_or_the_k2_guide() {
    for m in [staging()] {
        let mut community = fleet("k2_plus_community");
        assert!(
            matches!(
                identify(&m, &community),
                Identified::Recipe { ref printer_id, ref recipe_id, state: StartState::Helix(_) }
                    if printer_id == "k2_systemd_image" && recipe_id == "k2_image_update"
            ),
            "{:?}",
            identify(&m, &community)
        );
        for installed in [true, false] {
            if !installed {
                community.remove("helix_installed");
                match identify(&m, &community) {
                    Identified::Refuse {
                        printer_id, doc, ..
                    } => {
                        assert_eq!(printer_id.as_deref(), Some("k2_systemd_image"));
                        assert_eq!(doc, "https://helixscreen.org/guide/install-k2/");
                    }
                    other => panic!("expected a refusal, got {other:?}"),
                }
            }
            assert!(
                matches!(identify_as(&m, "k2", &community), Identified::Refuse { .. }),
                "picking K2 by hand does not get around it"
            );
        }
        assert!(matches!(
            identify(&m, &fleet("k2_plus")),
            Identified::Recipe { ref printer_id, .. } if printer_id == "k2"
        ));
    }
}

const K2_IMAGE_PROBE: &str = "test -e /etc/.k2_custom && test -e /mnt/UDISK/helixscreen/release_info.json && echo yes || echo no";

/// The community K2 image over root SSH, its HelixScreen where the image keeps it or not.
fn k2_image_rig(helix_there: bool) -> Rig {
    let rig = Rig::new();
    rig.ssh.accept(ADDR, "root", "creality_2024");
    rig.ssh.on_command(
        K2_IMAGE_PROBE,
        out(if helix_there { "yes\n" } else { "no\n" }, 0),
    );
    rig.ssh
        .on_command(INSTALLED_VERSION_PROBE, out("v1.0.3\n", 0));
    rig.installer_succeeds("k2");
    rig
}

#[tokio::test]
async fn the_community_k2_image_updates_in_place_without_the_stock_root_step() {
    let rig = k2_image_rig(true);
    let m = staging();
    let facts = fleet("k2_plus_community");
    let picked = identify(&m, &facts);
    let mut r = rig.runner(&m, &picked, facts);
    let trace = drive(&mut r, next_only).await;
    assert!(trace.done(), "{:?}", trace.end);
    assert!(
        !trace
            .prompts
            .iter()
            .any(|p| matches!(p, Prompt::UserAction { .. })),
        "{:?}",
        trace.prompts
    );
    let (cmd, _) = &rig.installs()[0];
    assert!(cmd.starts_with("sh '/mnt/UDISK/install.sh'"), "{cmd}");
    assert!(cmd.ends_with("--progress --update"), "{cmd}");
}

#[tokio::test]
async fn a_listed_community_k2_install_the_probe_cannot_find_is_not_called_missing() {
    let rig = k2_image_rig(false);
    let m = staging();
    let facts = fleet("k2_plus_community");
    let picked = identify(&m, &facts);
    let mut r = rig.runner(&m, &picked, facts);
    let trace = drive(&mut r, next_only).await;
    match &trace.end {
        Event::Refused { reason, doc, .. } => {
            assert!(
                reason.contains("reported HelixScreen as installed"),
                "{reason}"
            );
            assert_eq!(doc, "https://helixscreen.org/guide/install-k2/");
        }
        other => panic!("expected a refusal, got {other:?}"),
    }
    assert!(rig.installer_runs().is_empty());
    assert!(rig.ssh.uploads().is_empty());
    assert!(!r.state().committed);
}

/// One printer, two firmwares, each with its own settings in the same config folder: every
/// AD5M backup and restore names the one it is for.
#[test]
fn the_ad5ms_backups_and_restores_name_their_firmware() {
    let m = staging();
    for (recipes, want) in [
        (
            ["ad5m_backup", "ad5m_remove", "ad5m_restore_backup"],
            "Forge-X",
        ),
        (
            [
                "ad5m_zmod_backup",
                "ad5m_zmod_remove",
                "ad5m_zmod_restore_backup",
            ],
            "ZMOD",
        ),
    ] {
        for id in recipes {
            let named: Vec<_> = m.recipes[id]
                .iter()
                .filter_map(|s| match s {
                    Step::Backup { firmware, .. } | Step::RestoreBackup { firmware, .. } => {
                        Some(firmware.as_deref())
                    }
                    _ => None,
                })
                .collect();
            assert_eq!(named, [Some(want)], "{id}");
        }
    }
}

/// The FlashForge mods keep the choice of screen in the config folder: each restore there names
/// where its printer's HelixScreen is, as its own shell sees it.
#[test]
fn each_flashforge_restore_knows_helixscreens_own_settings() {
    let m = staging();
    for (id, installed) in [
        ("ad5m_restore_backup", "/etc/init.d/S90helixscreen"),
        (
            "ad5m_zmod_restore_backup",
            "/data/.mod/.zmod/srv/helixscreen/bin/helix-screen",
        ),
        (
            "creator5_restore_backup",
            "/usr/data/.mod/.zmod/srv/helixscreen/bin/helix-screen",
        ),
        (
            "ad5x_restore_backup",
            "/usr/data/.mod/.zmod/srv/helixscreen/bin/helix-screen",
        ),
    ] {
        let helix = m.recipes[id]
            .iter()
            .find_map(|s| match s {
                Step::RestoreBackup { helix, .. } => helix.clone(),
                _ => None,
            })
            .unwrap_or_else(|| panic!("{id} names HelixScreen's files"));
        assert!(helix.installed.iter().any(|p| p == installed), "{id}");
        let screen = helix.screen.expect(id);
        assert_eq!(screen.file, "mod_data/variables.cfg", "{id}");
    }
}

/// The facts a recipe's probes gather: what each Moonraker query reports, or an ssh or port
/// probe's own fact.
fn probed_keys(s: &Step) -> Vec<String> {
    use helix_installer_core::manifest::{MoonrakerProbe, Probe};
    use helix_installer_core::steps::probe::moonraker_facts;
    match s.probe() {
        Some(Probe::Moonraker { moonraker }) => {
            let answer = match moonraker {
                MoonrakerProbe::PrinterInfo => json!({"hostname": "h", "state": "ready"}),
                MoonrakerProbe::SystemInfo => json!({"system_info": {
                    "cpu_info": {"processor": "p", "model": "m"},
                    "distribution": {"name": "d"},
                    "available_services": []
                }}),
                MoonrakerProbe::UpdateStatus => {
                    json!({"version_info": {"helixscreen": {"version": "v1"}}})
                }
                MoonrakerProbe::ObjectsList => json!({"objects": []}),
            };
            moonraker_facts(moonraker, &answer).into_keys().collect()
        }
        Some(Probe::Ssh { fact, .. }) | Some(Probe::TcpPort { fact, .. }) => vec![fact],
        _ => vec![],
    }
}

/// After the point of no return the runner sends a step only once the probes since the commit
/// (or the last restart) identify the printer again. For each printer the fleet recorded, every
/// recipe it can run probes enough of those facts before each later step that acts on it.
#[test]
fn every_step_after_the_commit_is_preceded_by_probes_that_identify_the_printer_again() {
    let m = staging();
    let mut checked = 0;
    for name in [
        "k1c_helper_script",
        "ad5m_forgex",
        "ad5x_forgex",
        "pi3_mainsailos",
        "qidi_box",
        "k2_plus",
        "cb1_voron",
    ] {
        let recorded = fleet(name);
        for p in m
            .printers
            .iter()
            .filter(|p| answers_as(&m, &p.id, &recorded))
        {
            let mut ids: Vec<&str> = p.recipes.iter().map(|c| c.recipe.as_str()).collect();
            for sel in [&p.restore, &p.remove, &p.restore_backup, &p.backup]
                .into_iter()
                .flatten()
            {
                ids.extend(sel.recipes());
            }
            for id in ids {
                let steps = &m.recipes[id];
                let Some(commit) = steps.iter().position(Step::commits) else {
                    continue;
                };
                let mut keys: Vec<String> = Vec::new();
                for (i, s) in steps.iter().enumerate().skip(commit + 1) {
                    match s {
                        Step::Probe { .. } => keys.extend(probed_keys(s)),
                        Step::WaitFor { .. } => keys.clear(),
                        _ if s.acts_on_printer() => {
                            let seen: Facts = recorded
                                .iter()
                                .filter(|(k, _)| keys.contains(k))
                                .map(|(k, v)| (k.clone(), v.clone()))
                                .collect();
                            assert!(
                                answers_as(&m, &p.id, &seen),
                                "{name}: {id} step {i} acts on the {} with only {keys:?} probed since the commit",
                                p.id
                            );
                            checked += 1;
                        }
                        _ => {}
                    }
                }
            }
        }
    }
    assert!(checked >= 5, "{checked}");
}

/// A restore that stops Moonraker puts a database back, so the backups the same printer takes
/// under the same facts (its removal's and "Back up this printer") carry the database.
#[test]
fn a_printer_whose_restore_puts_a_database_back_backs_its_database_up() {
    let raw: serde_json::Value =
        serde_json::from_slice(&std::fs::read(repo().join("manifest/staging.json")).unwrap())
            .unwrap();
    let choices = |p: &serde_json::Value, key: &str| -> Vec<(String, String)> {
        match &p[key] {
            serde_json::Value::String(r) => vec![("{}".into(), r.clone())],
            serde_json::Value::Array(a) => a
                .iter()
                .map(|c| {
                    (
                        c["when"].to_string(),
                        c["recipe"].as_str().unwrap().to_string(),
                    )
                })
                .collect(),
            _ => vec![],
        }
    };
    let step_of = |recipe: &str, kind: &str| -> Option<serde_json::Value> {
        raw["recipes"][recipe]
            .as_array()
            .unwrap()
            .iter()
            .find(|s| s["type"] == kind)
            .cloned()
    };
    let mut checked = 0;
    for p in raw["printers"].as_array().unwrap() {
        for (when, restore) in choices(p, "restore_backup") {
            let Some(step) = step_of(&restore, "restore_backup") else {
                continue;
            };
            if step["moonraker"].is_null() {
                continue;
            }
            for key in ["remove", "backup"] {
                for (w, recipe) in choices(p, key) {
                    if w != when {
                        continue;
                    }
                    let backup = step_of(&recipe, "backup").unwrap();
                    assert!(
                        backup["parts"]
                            .as_array()
                            .unwrap()
                            .iter()
                            .any(|x| x == "database"),
                        "{}: {restore} puts a database back, but {recipe} does not back it up",
                        p["id"]
                    );
                    assert!(!backup["moonraker"].is_null(), "{}: {recipe}", p["id"]);
                    checked += 1;
                }
            }
        }
    }
    assert!(checked >= 6, "{checked}");
}

/// A restore leaves out exactly what the backup of the same printer leaves out: one list, said
/// twice, so an old backup never writes the mod's tree back.
#[test]
fn a_restore_leaves_out_what_its_backup_leaves_out() {
    let m = staging();
    let leave_out_of = |id: &str| {
        m.recipes[id].iter().find_map(|s| match s {
            Step::Backup { leave_out, .. } | Step::RestoreBackup { leave_out, .. } => {
                leave_out.clone()
            }
            _ => None,
        })
    };
    for (restore, backup) in [
        ("ad5m_restore_backup", "ad5m_remove"),
        ("ad5m_zmod_restore_backup", "ad5m_zmod_remove"),
        ("creator5_restore_backup", "creator5_remove"),
        ("ad5x_restore_backup", "ad5x_remove"),
    ] {
        let want = leave_out_of(backup);
        assert!(want.is_some(), "{backup}");
        assert_eq!(leave_out_of(restore), want, "{restore}");
    }
}
