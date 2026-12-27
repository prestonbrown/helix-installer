// SPDX-License-Identifier: GPL-3.0-or-later

use async_trait::async_trait;
use helix_installer_core::facts::Facts;
use helix_installer_core::manifest::{Login, Manifest, Step};
use helix_installer_core::run_state::{recipe_sha256, DoneKind, RunState, RunStatus};
use helix_installer_core::runner::{Event, Input, Prompt, Runner};
use helix_installer_core::steps::wait_for::HELIX_RUNNING;
use helix_installer_core::steps::{StepCtx, StepHandler, StepOutcome};
use helix_installer_core::transport::fake::FakeSerial;
use helix_installer_core::transport::fake::{
    FakeClock, FakeDrives, FakeFetch, FakeMoonraker, FakeNet, FakeSsh,
};
use helix_installer_core::transport::{Clock, Env, ExecOutput, Host, TransportError};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::sync::Arc;
use std::time::Duration;

const ADDR: &str = "192.168.1.50";
const PRINTER_DOC: &str = "https://helixscreen.org/guide/install-k1/";
const PASSWORD: &str = "s3cret-pw";

struct Fakes {
    moonraker: Arc<FakeMoonraker>,
    ssh: FakeSsh,
    fetch: Arc<FakeFetch>,
    clock: Arc<FakeClock>,
    net: Arc<FakeNet>,
}

impl Fakes {
    fn new() -> Self {
        Fakes {
            moonraker: Arc::new(FakeMoonraker::new()),
            ssh: FakeSsh::new(),
            fetch: Arc::new(FakeFetch::new()),
            clock: Arc::new(FakeClock::new()),
            net: Arc::new(FakeNet::new()),
        }
    }
    fn env(&self) -> Env {
        Env {
            moonraker: self.moonraker.clone(),
            ssh: Arc::new(self.ssh.clone()),
            drives: Arc::new(FakeDrives::new()),
            fetch: self.fetch.clone(),
            clock: self.clock.clone(),
            net: self.net.clone(),
            serial: Arc::new(FakeSerial::new()),
        }
    }
}

fn manifest_with(steps: Value, artifacts: Value) -> Arc<Manifest> {
    let m: Manifest = serde_json::from_value(json!({
        "manifest_version": 1,
        "min_app_version": "0.1.0",
        "printers": [{
            "id": "k1",
            "name": "Creality K1",
            "identify": [{ "model": "K1" }],
            "recipes": [
                { "when": { "state": "stock" }, "recipe": "r" },
                { "when": { "state": "modded:moonraker" }, "recipe": "r" }
            ],
            "restore": "r",
            "fallback": { "refuse": true, "doc": PRINTER_DOC }
        }],
        "artifacts": artifacts,
        "recipes": { "r": steps }
    }))
    .unwrap();
    Arc::new(m)
}

fn manifest(steps: Value) -> Arc<Manifest> {
    manifest_with(steps, json!({}))
}

fn state(run_id: &str, facts: Value) -> RunState {
    let facts: Facts = serde_json::from_value(facts).unwrap();
    RunState::new(run_id, "k1", "r", Host::new(ADDR), facts)
}

/// Advances past every `Progress` event, returning the first event that needs the user or ends
/// the run.
async fn settle(r: &mut Runner, input: Option<Input>) -> Event {
    let mut ev = r.advance(input).await;
    for _ in 0..100 {
        match ev {
            Event::Progress { .. } => ev = r.advance(None).await,
            other => return other,
        }
    }
    panic!("runner kept reporting progress");
}

fn out(stdout: &str) -> ExecOutput {
    ExecOutput {
        stdout: stdout.into(),
        stderr: String::new(),
        exit: 0,
    }
}

/// Stands in for the real `ssh_login` step: holds a fixed login in the runner's memory.
struct TestLogin;

#[async_trait]
impl StepHandler for TestLogin {
    async fn run(&self, ctx: &mut StepCtx<'_>, _step: &Step, _input: Option<Input>) -> StepOutcome {
        ctx.set_login(Login::new("root", PASSWORD));
        ctx.facts.insert("ssh_user".into(), json!("root"));
        StepOutcome::Done
    }
}

#[tokio::test]
async fn info_require_wait_for_reaches_done() {
    let f = Fakes::new();
    f.moonraker
        .set_printer_info(ADDR, json!({ "state": "ready" }));
    let m = manifest(json!([
        { "type": "info", "text": "Welcome" },
        { "type": "require", "fact": "fw_version", "range": ">=1.3.3.5", "doc": "https://doc/fw" },
        { "type": "wait_for", "target": "moonraker", "timeout_s": 60, "message": "Waiting" }
    ]));
    let mut r = Runner::new(
        f.env(),
        m,
        state("run1", json!({ "fw_version": "1.3.3.46" })),
    );

    match r.advance(None).await {
        Event::NeedInput(Prompt::Info { text, .. }) => assert_eq!(text, "Welcome"),
        e => panic!("expected the info prompt, got {e:?}"),
    }
    assert!(matches!(
        settle(&mut r, Some(Input::Next)).await,
        Event::Done
    ));
    assert_eq!(r.state().step_index, 3);
    assert_eq!(r.state().status, RunStatus::Done);
    assert!(matches!(r.advance(None).await, Event::Done));
}

#[tokio::test]
async fn info_waits_for_next_and_reprompts_on_other_input() {
    let f = Fakes::new();
    let m = manifest(json!([{ "type": "info", "text": "Read this" }]));
    let mut r = Runner::new(f.env(), m, state("run1", json!({})));
    assert!(matches!(
        r.advance(None).await,
        Event::NeedInput(Prompt::Info { .. })
    ));
    assert!(matches!(
        r.advance(Some(Input::Choice("x".into()))).await,
        Event::NeedInput(Prompt::Info { .. })
    ));
    assert_eq!(r.state().step_index, 0);
    assert!(matches!(r.advance(Some(Input::Next)).await, Event::Done));
}

#[tokio::test]
async fn failing_require_before_commit_refuses_with_doc() {
    let f = Fakes::new();
    let m = manifest(json!([
        { "type": "require", "fact": "fw_version", "range": ">=1.3.3.5", "doc": "https://doc/fw" },
        { "type": "info", "text": "never reached" }
    ]));
    let mut r = Runner::new(f.env(), m, state("run1", json!({ "fw_version": "1.2.0" })));
    match r.advance(None).await {
        Event::Refused {
            doc,
            reason,
            cancelled,
        } => {
            assert!(!cancelled, "a refusal the recipe made is not a cancel");
            assert_eq!(doc, "https://doc/fw");
            assert!(reason.contains("1.2.0"), "{reason}");
        }
        e => panic!("expected Refused, got {e:?}"),
    }
    assert!(!r.state().committed);
    assert!(matches!(r.state().status, RunStatus::Refused { .. }));
    // A refused run stays refused.
    assert!(matches!(r.advance(None).await, Event::Refused { .. }));
}

#[tokio::test]
async fn require_refuses_a_missing_or_unparseable_fact() {
    for facts in [json!({}), json!({ "fw_version": "unknown" })] {
        let f = Fakes::new();
        let m = manifest(json!([
            { "type": "require", "fact": "fw_version", "range": ">=1.0", "doc": "https://doc/fw" }
        ]));
        let mut r = Runner::new(f.env(), m, state("run1", facts));
        assert!(matches!(r.advance(None).await, Event::Refused { .. }));
    }
}

#[tokio::test]
async fn require_equals_compares_text_and_yes_no_facts() {
    let step =
        json!({ "type": "require", "fact": "clean", "equals": "true", "doc": "https://doc/x" });
    for (facts, passes) in [
        (json!({ "clean": true }), true),
        (json!({ "clean": "true" }), true),
        (json!({ "clean": false }), false),
        (json!({ "clean": "yes" }), false),
        (json!({}), false),
    ] {
        let f = Fakes::new();
        let mut r = Runner::new(
            f.env(),
            manifest(json!([step])),
            state("run1", facts.clone()),
        );
        let ev = r.advance(None).await;
        assert_eq!(matches!(ev, Event::Done), passes, "{facts}: {ev:?}");
    }
}

#[tokio::test]
async fn require_with_a_reason_refuses_in_those_words() {
    let f = Fakes::new();
    let m = manifest(json!([{
        "type": "require", "fact": "root_menu", "equals": "yes",
        "reason": "This printer has no root option.", "doc": "https://doc/root"
    }]));
    let mut r = Runner::new(f.env(), m, state("run1", json!({ "root_menu": "no" })));
    match r.advance(None).await {
        Event::Refused { reason, doc, .. } => {
            assert_eq!(reason, "This printer has no root option.");
            assert_eq!(doc, "https://doc/root");
        }
        other => panic!("expected Refused, got {other:?}"),
    }
}

#[tokio::test]
async fn refusal_after_commit_is_a_failure() {
    let f = Fakes::new();
    let m = manifest(json!([
        { "type": "info", "text": "Flash it", "commits": true },
        { "type": "require", "fact": "fw_version", "range": ">=2", "doc": "https://doc/fw" }
    ]));
    let mut r = Runner::new(f.env(), m, state("run1", json!({ "fw_version": "1.0" })));
    r.advance(None).await;
    match r.advance(Some(Input::Next)).await {
        Event::Failed {
            committed, help, ..
        } => {
            assert!(committed);
            assert_eq!(help.as_deref(), Some("https://doc/fw"));
        }
        e => panic!("expected Failed, got {e:?}"),
    }
}

#[tokio::test]
async fn wait_for_timeout_after_commit_fails_with_help() {
    let f = Fakes::new();
    let m = manifest(json!([
        { "type": "info", "text": "Flash it", "commits": true },
        { "type": "wait_for", "target": "moonraker", "timeout_s": 10, "message": "Waiting",
          "help": "What does the printer screen show?" }
    ]));
    let mut r = Runner::new(f.env(), m, state("run1", json!({})));
    let start = f.clock.now();
    r.advance(None).await;
    match settle(&mut r, Some(Input::Next)).await {
        Event::Failed {
            committed,
            step,
            help,
            ..
        } => {
            assert!(committed);
            assert_eq!(step, 1);
            assert_eq!(help.as_deref(), Some("What does the printer screen show?"));
        }
        e => panic!("expected Failed, got {e:?}"),
    }
    let waited = f.clock.now().duration_since(start).unwrap();
    assert!(
        waited >= Duration::from_secs(10) && waited <= Duration::from_secs(12),
        "waited {waited:?}"
    );
    assert!(matches!(r.state().status, RunStatus::Failed { .. }));
}

#[tokio::test]
async fn wait_for_announces_its_message_before_waiting() {
    let f = Fakes::new();
    f.moonraker.set_printer_info(ADDR, json!({}));
    let m = manifest(json!([
        { "type": "wait_for", "target": "moonraker", "timeout_s": 10, "message": "Do not power off" }
    ]));
    let mut r = Runner::new(f.env(), m, state("run1", json!({})));
    match r.advance(None).await {
        Event::Progress {
            step, total, title, ..
        } => {
            assert_eq!((step, total), (0, 1));
            assert_eq!(title, "Do not power off");
        }
        e => panic!("expected Progress, got {e:?}"),
    }
    assert!(matches!(r.advance(None).await, Event::Done));
}

#[tokio::test]
async fn wait_for_klipper_ready_waits_past_a_moonraker_that_answers_early() {
    let f = Fakes::new();
    f.moonraker
        .set_printer_info(ADDR, json!({ "state": "startup" }));
    let m = manifest(json!([
        { "type": "wait_for", "target": "klipper_ready", "timeout_s": 6, "message": "Waiting" }
    ]));
    let mut r = Runner::new(f.env(), m, state("run1", json!({})));
    assert!(matches!(
        settle(&mut r, None).await,
        Event::Failed {
            committed: false,
            ..
        }
    ));
    f.moonraker
        .set_printer_info(ADDR, json!({ "state": "ready" }));
    assert!(matches!(settle(&mut r, None).await, Event::Done));
}

#[tokio::test]
async fn wait_for_klipper_restart_ignores_the_moonraker_from_before_the_restart() {
    let f = Fakes::new();
    // Up and ready (the old boot), then gone, then booting, then ready again.
    f.moonraker.script_printer_info(
        ADDR,
        vec![
            Some(json!({ "state": "ready" })),
            Some(json!({ "state": "ready" })),
            None,
            None,
            Some(json!({ "state": "startup" })),
            Some(json!({ "state": "ready" })),
        ],
    );
    let m = manifest(json!([
        { "type": "wait_for", "target": "klipper_restart", "timeout_s": 600, "message": "Waiting" }
    ]));
    let mut r = Runner::new(f.env(), m, state("run1", json!({})));
    assert!(matches!(settle(&mut r, None).await, Event::Done));
    assert_eq!(
        f.moonraker.printer_info_calls(ADDR),
        6,
        "it waited for the second ready"
    );
}

#[tokio::test]
async fn wait_for_klipper_restart_that_never_sees_moonraker_go_fails_the_step() {
    let f = Fakes::new();
    f.moonraker
        .set_printer_info(ADDR, json!({ "state": "ready" }));
    let m = manifest(json!([
        { "type": "wait_for", "target": "klipper_restart", "timeout_s": 600, "message": "Waiting" }
    ]));
    let mut r = Runner::new(f.env(), m, state("run1", json!({})));
    let start = f.clock.now();
    match settle(&mut r, None).await {
        Event::Failed { reason, .. } => assert!(reason.contains("did not restart"), "{reason}"),
        e => panic!("expected the step to fail, got {e:?}"),
    }
    let waited = f.clock.now().duration_since(start).unwrap();
    assert!(
        waited >= Duration::from_secs(120) && waited < Duration::from_secs(130),
        "{waited:?}"
    );
}

fn restart_step() -> Arc<Manifest> {
    manifest(json!([
        { "type": "wait_for", "target": "klipper_restart", "timeout_s": 600, "message": "Waiting" }
    ]))
}

#[tokio::test]
async fn a_restart_that_was_not_seen_asks_the_user_to_restart_the_printer() {
    let f = Fakes::new();
    f.moonraker
        .set_printer_info(ADDR, json!({ "state": "ready" }));
    f.moonraker
        .set_proc_stats(ADDR, json!({ "system_uptime": 4.0 * 86400.0 }));
    let mut r = Runner::new(f.env(), restart_step(), state("run1", json!({})));
    match settle(&mut r, None).await {
        Event::Failed { reason, help, .. } => {
            assert!(reason.contains("did not restart"), "{reason}");
            assert_eq!(
                help.as_deref(),
                Some("Restart the printer, then press Try this step again.")
            );
        }
        e => panic!("expected the step to fail, got {e:?}"),
    }
}

#[tokio::test]
async fn a_retry_without_a_restart_still_fails() {
    // The user pressed Try again without restarting anything: the printer has been up for days.
    let f = Fakes::new();
    f.moonraker
        .set_printer_info(ADDR, json!({ "state": "ready" }));
    f.moonraker
        .set_proc_stats(ADDR, json!({ "system_uptime": 4.0 * 86400.0 }));
    let mut r = Runner::new(f.env(), restart_step(), state("run1", json!({})));
    assert!(matches!(settle(&mut r, None).await, Event::Failed { .. }));
    match settle(&mut r, None).await {
        Event::Failed { reason, .. } => assert!(reason.contains("did not restart"), "{reason}"),
        e => panic!("expected the retry to fail too, got {e:?}"),
    }
}

#[tokio::test]
async fn a_retry_after_the_user_restarted_the_printer_passes_on_its_boot_time() {
    let f = Fakes::new();
    f.moonraker
        .set_printer_info(ADDR, json!({ "state": "ready" }));
    f.moonraker
        .set_proc_stats(ADDR, json!({ "system_uptime": 4.0 * 86400.0 }));
    let mut r = Runner::new(f.env(), restart_step(), state("run1", json!({})));
    assert!(matches!(settle(&mut r, None).await, Event::Failed { .. }));
    // Restarted by hand: up for 20 seconds, so it booted after the wait began.
    f.moonraker
        .set_proc_stats(ADDR, json!({ "system_uptime": 20.0 }));
    let start = f.clock.now();
    assert!(matches!(settle(&mut r, None).await, Event::Done));
    let waited = f.clock.now().duration_since(start).unwrap();
    assert!(
        waited < Duration::from_secs(10),
        "no second window: {waited:?}"
    );
}

#[tokio::test]
async fn a_restart_too_quick_to_see_counts_by_the_boot_time() {
    // Moonraker was back between two polls; its uptime shows the boot.
    let f = Fakes::new();
    f.moonraker
        .set_printer_info(ADDR, json!({ "state": "ready" }));
    f.moonraker
        .set_proc_stats(ADDR, json!({ "system_uptime": 4.0 * 86400.0 }));
    let mut r = Runner::new(f.env(), restart_step(), state("run1", json!({})));
    assert!(matches!(r.advance(None).await, Event::Progress { .. }));
    // Up for 10 seconds by the time the window ends, so it booted after the wait began.
    f.moonraker
        .set_proc_stats(ADDR, json!({ "system_uptime": 10.0 }));
    assert!(matches!(settle(&mut r, None).await, Event::Done));
}

#[tokio::test]
async fn a_failed_step_is_retried_by_the_next_advance() {
    let f = Fakes::new();
    let m = manifest(json!([
        { "type": "wait_for", "target": "moonraker", "timeout_s": 4, "message": "Waiting" }
    ]));
    let mut r = Runner::new(f.env(), m, state("run1", json!({})));
    assert!(matches!(
        settle(&mut r, None).await,
        Event::Failed {
            committed: false,
            ..
        }
    ));
    f.moonraker.set_printer_info(ADDR, json!({}));
    assert!(matches!(settle(&mut r, None).await, Event::Done));
}

#[tokio::test]
async fn saved_state_resumes_in_a_new_runner_and_lists_as_unfinished() {
    let f = Fakes::new();
    let dir = tempfile::tempdir().unwrap();
    let m = manifest(json!([
        { "type": "info", "text": "one" },
        { "type": "require", "fact": "fw_version", "range": ">=1", "doc": "https://doc/fw" },
        { "type": "info", "text": "three" }
    ]));
    let mut r = Runner::new(
        f.env(),
        m.clone(),
        state("run-42", json!({ "fw_version": "1.5" })),
    );
    r.advance(None).await;
    assert!(matches!(
        r.advance(Some(Input::Next)).await,
        Event::NeedInput(Prompt::Info { .. })
    ));
    assert_eq!(r.state().step_index, 2);
    r.save(dir.path()).unwrap();
    drop(r);

    let unfinished = Runner::list_unfinished(dir.path());
    assert_eq!(unfinished.len(), 1);
    assert_eq!(unfinished[0].run_id, "run-42");

    let loaded = Runner::load(dir.path(), "run-42").unwrap();
    assert_eq!(loaded.step_index, 2);
    assert_eq!(loaded.host, Host::new(ADDR));
    let mut r = Runner::new(f.env(), m, loaded);
    match r.advance(None).await {
        Event::NeedInput(Prompt::Info { text, .. }) => assert_eq!(text, "three"),
        e => panic!("expected step 3's prompt, got {e:?}"),
    }
    assert!(matches!(r.advance(Some(Input::Next)).await, Event::Done));
    r.save(dir.path()).unwrap();
    assert!(Runner::list_unfinished(dir.path()).is_empty());
}

#[tokio::test]
async fn autosave_records_every_step_without_an_explicit_save() {
    let f = Fakes::new();
    let dir = tempfile::tempdir().unwrap();
    let m = manifest(json!([
        { "type": "info", "text": "one" },
        { "type": "require", "fact": "fw_version", "range": ">=1", "doc": "https://doc/fw" },
        { "type": "info", "text": "three" }
    ]));
    let mut r = Runner::new(f.env(), m, state("auto", json!({ "fw_version": "1.5" })))
        .with_autosave(dir.path().to_path_buf());
    r.advance(None).await;
    r.advance(Some(Input::Next)).await;
    assert_eq!(Runner::load(dir.path(), "auto").unwrap().step_index, 2);
    let names: Vec<_> = std::fs::read_dir(dir.path())
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    assert_eq!(names, vec!["auto.json".to_string()]);
}

#[tokio::test]
async fn list_unfinished_skips_done_and_refused_runs() {
    let f = Fakes::new();
    let dir = tempfile::tempdir().unwrap();
    let m = manifest(json!([{ "type": "info", "text": "x" }]));
    let statuses = [
        ("a-running", RunStatus::Running),
        ("b-done", RunStatus::Done),
        (
            "c-refused",
            RunStatus::Refused {
                doc: "d".into(),
                reason: "r".into(),
                cancelled: false,
            },
        ),
        (
            "d-failed",
            RunStatus::Failed {
                reason: "r".into(),
                help: None,
            },
        ),
    ];
    for (id, status) in statuses {
        let mut s = state(id, json!({}));
        s.status = status;
        s.host = Host::new(format!("{id}.lan"));
        Runner::new(f.env(), m.clone(), s).save(dir.path()).unwrap();
    }
    std::fs::write(dir.path().join("junk.json"), "not json").unwrap();
    let ids: Vec<String> = Runner::list_unfinished(dir.path())
        .into_iter()
        .map(|s| s.run_id)
        .collect();
    assert_eq!(ids, vec!["a-running".to_string(), "d-failed".to_string()]);
}

/// What is offered again after `runs` on one printer: (id, status, committed), oldest first.
fn offered(runs: &[(&str, RunStatus, bool)]) -> Vec<String> {
    let f = Fakes::new();
    let dir = tempfile::tempdir().unwrap();
    let m = manifest(json!([{ "type": "info", "text": "x" }]));
    for (id, status, committed) in runs {
        let mut s = state(id, json!({}));
        s.status = status.clone();
        s.committed = *committed;
        Runner::new(f.env(), m.clone(), s).save(dir.path()).unwrap();
    }
    Runner::list_unfinished(dir.path())
        .into_iter()
        .map(|s| s.run_id)
        .collect()
}

#[test]
fn only_the_runs_a_printer_still_needs_are_offered_again() {
    use RunStatus::{Done, Running};
    // Of the runs that changed nothing, the newest.
    assert_eq!(
        offered(&[("a", Running, false), ("b", Running, false)]),
        ["b"]
    );
    // A run that changed the printer stays, whatever was tried after it, until one that also
    // changed it finishes.
    let stuck = ("a", Running, true);
    assert_eq!(offered(&[stuck.clone(), ("b", Running, false)]), ["a", "b"]);
    assert_eq!(offered(&[stuck.clone(), ("b", Done, false)]), ["a"]);
    assert!(offered(&[stuck, ("b", Done, true)]).is_empty());
    assert!(offered(&[("a", Running, false), ("b", Done, false)]).is_empty());
    assert_eq!(offered(&[("a", Done, true), ("b", Running, false)]), ["b"]);
}

/// Whether run "a", which stopped after it changed the printer, is still offered once "b"
/// finished. `change` edits "a" and "b" from two installs by one recipe on one printer.
fn still_offered(change: impl Fn(&mut RunState, &mut RunState)) -> bool {
    let f = Fakes::new();
    let dir = tempfile::tempdir().unwrap();
    let m = manifest(json!([{ "type": "info", "text": "x" }]));
    let facts = json!({ "serial": "A1" });
    let (mut a, mut b) = (state("a", facts.clone()), state("b", facts));
    b.status = RunStatus::Done;
    for s in [&mut a, &mut b] {
        s.committed = true;
        s.changes_helixscreen = true;
    }
    change(&mut a, &mut b);
    for s in [a, b] {
        Runner::new(f.env(), m.clone(), s).save(dir.path()).unwrap();
    }
    !Runner::list_unfinished(dir.path()).is_empty()
}

#[test]
fn a_part_way_run_goes_only_when_a_finished_one_settles_it_on_the_same_printer() {
    assert!(!still_offered(|_, _| ()));
    assert!(!still_offered(|_, b| b.recipe_id = "update".into()));
    // Another K-Touch on the same USB port, or another printer given the same address.
    assert!(still_offered(|_, b| {
        b.facts.insert("serial".into(), json!("B2"));
    }));
    assert!(still_offered(|_, b| b.printer_id = "other".into()));
    // A restore or a screen switch, which leaves a part-way install as it was.
    assert!(still_offered(|_, b| {
        b.recipe_id = "put_back".into();
        b.changes_helixscreen = false;
    }));
}

#[tokio::test]
async fn a_stop_asked_of_work_that_failed_does_not_end_the_retry() {
    let f = Fakes::new();
    let m = manifest(json!([{ "type": "info", "text": "x" }]));
    let mut s = state("run1", json!({}));
    s.status = RunStatus::Failed {
        reason: "r".into(),
        help: None,
    };
    let mut r = Runner::new(f.env(), m, s);
    r.live().ask_stop();
    assert_eq!(info_text(&r.advance(None).await), "x");
}

/// A clock whose first sleep is when the user presses Stop.
struct StopAtFirstSleep {
    clock: FakeClock,
    live: std::sync::Mutex<Option<Arc<helix_installer_core::busy::Live>>>,
    sleeps: std::sync::atomic::AtomicU32,
}

#[async_trait::async_trait]
impl Clock for StopAtFirstSleep {
    fn now(&self) -> std::time::SystemTime {
        self.clock.now()
    }
    async fn sleep(&self, d: std::time::Duration) {
        self.sleeps
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        if let Some(live) = self.live.lock().unwrap().take() {
            live.ask_stop();
        }
        self.clock.sleep(d).await
    }
}

#[tokio::test]
async fn a_stop_ends_a_wait_at_its_next_look() {
    let f = Fakes::new();
    let clock = Arc::new(StopAtFirstSleep {
        clock: FakeClock::new(),
        live: Default::default(),
        sleeps: Default::default(),
    });
    let env = Env {
        clock: clock.clone(),
        ..f.env()
    };
    let m = manifest(json!([
        { "type": "wait_for", "target": "moonraker", "timeout_s": 600, "message": "Waiting" }
    ]));
    let mut r = Runner::new(env, m, state("run1", json!({})));
    *clock.live.lock().unwrap() = Some(r.live());
    let ev = settle(&mut r, None).await;
    assert!(
        matches!(
            ev,
            Event::Refused {
                cancelled: true,
                ..
            }
        ),
        "{ev:?}"
    );
    assert_eq!(clock.sleeps.load(std::sync::atomic::Ordering::Relaxed), 1);
}

#[tokio::test]
async fn a_stop_asked_while_working_ends_the_run_only_before_it_changed_the_printer() {
    for committed in [false, true] {
        let f = Fakes::new();
        let m = manifest(json!([{ "type": "info", "text": "x" }]));
        let mut s = state("run1", json!({}));
        s.committed = committed;
        s.manifest_sha256 = Some(m.sha256.clone());
        s.recipe_sha256 = Some(recipe_sha256(&m.recipes["r"]));
        let mut r = Runner::new(f.env(), m, s);
        r.live().ask_stop();
        let ev = r.advance(None).await;
        if committed {
            assert_eq!(info_text(&ev), "x");
        } else {
            assert!(
                matches!(
                    ev,
                    Event::Refused {
                        cancelled: true,
                        ..
                    }
                ),
                "{ev:?}"
            );
        }
        assert!(!r.live().must_not_close(), "nothing runs now");
    }
}

#[tokio::test]
async fn an_info_that_finishes_the_run_is_its_finish_text() {
    let f = Fakes::new();
    let m = manifest(json!([{ "type": "info", "text": "One thing is left", "finish": true }]));
    let mut r = Runner::new(f.env(), m, state("run1", json!({})));
    assert!(matches!(r.advance(None).await, Event::Done));
    assert_eq!(r.state().done_note.as_deref(), Some("One thing is left"));
}

#[tokio::test]
async fn save_rejects_a_run_id_that_is_not_a_plain_name() {
    let f = Fakes::new();
    let dir = tempfile::tempdir().unwrap();
    let m = manifest(json!([]));
    for id in ["../escape", "a/b", ""] {
        let r = Runner::new(f.env(), m.clone(), state(id, json!({})));
        assert!(r.save(dir.path()).is_err(), "{id:?} was accepted");
    }
}

#[tokio::test]
async fn the_ssh_password_never_reaches_saved_state() {
    let f = Fakes::new();
    f.ssh.accept(ADDR, "root", PASSWORD);
    f.ssh.on_command("cat /etc/model", out("K1\n"));
    let dir = tempfile::tempdir().unwrap();
    let m = manifest(json!([
        { "type": "ssh_login", "logins": [{ "user": "root", "password": PASSWORD }] },
        { "type": "probe", "ssh": "cat /etc/model", "fact": "model" },
        { "type": "info", "text": "pause" }
    ]));
    let mut r = Runner::new(f.env(), m, state("pw", json!({})))
        .with_handler("ssh_login", Arc::new(TestLogin));
    assert!(matches!(
        r.advance(None).await,
        Event::NeedInput(Prompt::Info { .. })
    ));
    // The probe could only have logged in with the password the runner holds in memory.
    assert_eq!(r.state().facts.get("model"), Some(&json!("K1")));
    r.save(dir.path()).unwrap();
    let saved = std::fs::read_to_string(dir.path().join("pw.json")).unwrap();
    assert!(!saved.to_lowercase().contains("password"), "{saved}");
    assert!(!saved.contains(PASSWORD), "{saved}");
}

async fn model_check(after_commit: &str) -> Event {
    let f = Fakes::new();
    f.ssh.accept(ADDR, "root", PASSWORD);
    f.ssh.on_command("cat /etc/model", out("K1\n"));
    let m = manifest(json!([
        { "type": "ssh_login", "logins": [{ "user": "root", "password": PASSWORD }] },
        { "type": "probe", "ssh": "cat /etc/model", "fact": "model" },
        { "type": "info", "text": "Flash it", "commits": true },
        { "type": "probe", "ssh": "cat /etc/model", "fact": "model" }
    ]));
    let mut r = Runner::new(f.env(), m, state("run1", json!({})))
        .with_handler("ssh_login", Arc::new(TestLogin));
    assert!(matches!(
        r.advance(None).await,
        Event::NeedInput(Prompt::Info { .. })
    ));
    f.ssh.on_command("cat /etc/model", out(after_commit));
    r.advance(Some(Input::Next)).await
}

#[tokio::test]
async fn a_model_change_after_commit_stops_the_recipe() {
    match model_check("K2\n").await {
        Event::Failed {
            committed, reason, ..
        } => {
            assert!(committed);
            assert!(
                reason.contains("this is not the printer the install started on"),
                "{reason}"
            );
        }
        e => panic!("expected Failed, got {e:?}"),
    }
    assert!(matches!(model_check("K1\n").await, Event::Done));
}

#[tokio::test]
async fn a_model_change_before_commit_is_not_checked() {
    let f = Fakes::new();
    f.ssh.accept(ADDR, "root", PASSWORD);
    f.ssh.on_command("cat /etc/model", out("K2\n"));
    let m = manifest(json!([
        { "type": "ssh_login", "logins": [{ "user": "root", "password": PASSWORD }] },
        { "type": "probe", "ssh": "cat /etc/model", "fact": "model" }
    ]));
    let mut r = Runner::new(f.env(), m, state("run1", json!({ "model": "K1" })))
        .with_handler("ssh_login", Arc::new(TestLogin));
    assert!(matches!(r.advance(None).await, Event::Done));
    assert_eq!(r.state().facts.get("model"), Some(&json!("K2")));
}

#[tokio::test]
async fn a_serial_change_after_a_resume_still_stops_the_recipe() {
    let f = Fakes::new();
    f.ssh.accept(ADDR, "root", PASSWORD);
    f.ssh.on_command("cat /etc/serial", out("AAA\n"));
    let dir = tempfile::tempdir().unwrap();
    let m = manifest(json!([
        { "type": "info", "text": "Flash it", "commits": true },
        { "type": "info", "text": "pause" },
        { "type": "ssh_login", "logins": [{ "user": "root", "password": PASSWORD }] },
        { "type": "probe", "ssh": "cat /etc/serial", "fact": "serial" }
    ]));
    let mut r = Runner::new(
        f.env(),
        m.clone(),
        state("run1", json!({ "serial": "BBB" })),
    );
    r.advance(None).await;
    r.advance(Some(Input::Next)).await;
    r.save(dir.path()).unwrap();
    let mut r = Runner::new(f.env(), m, Runner::load(dir.path(), "run1").unwrap())
        .with_handler("ssh_login", Arc::new(TestLogin));
    match r.advance(Some(Input::Next)).await {
        Event::Failed {
            committed, reason, ..
        } => {
            assert!(committed);
            assert!(reason.contains("not the printer"), "{reason}");
        }
        e => panic!("expected Failed, got {e:?}"),
    }
}

/// A K1C and an AD5M as the manifest would know them: neither answers with a model or serial,
/// so only the identify rules can tell them apart.
fn k1c_and_ad5m(steps: Value) -> Arc<Manifest> {
    let m: Manifest = serde_json::from_value(json!({
        "manifest_version": 1,
        "min_app_version": "0.1.0",
        "printers": [
            {
                "id": "k1c",
                "name": "Creality K1C",
                "identify": [{
                    "cpu_arch": "mips",
                    "klipper_objects": { "contains": "mcu leveling_mcu" }
                }],
                "recipes": [{ "when": { "state": "helix" }, "recipe": "r" }],
                "restore": "r",
                "fallback": { "refuse": true, "doc": PRINTER_DOC }
            },
            {
                "id": "ad5m",
                "name": "Flashforge Adventurer 5M",
                "identify": [{ "os_distribution": "Forge-X 1.4.2" }],
                "recipes": [{ "when": { "state": "modded:moonraker" }, "recipe": "r" }],
                "restore": "r",
                "fallback": { "refuse": true, "doc": PRINTER_DOC }
            }
        ],
        "artifacts": {},
        "recipes": { "r": steps }
    }))
    .unwrap();
    Arc::new(m)
}

/// Moonraker's answers, shaped like the fleet's K1C (192.168.30.182) and AD5M (192.168.1.67).
fn answer_as(f: &Fakes, printer: &str) {
    let (arch, os, services, objects) = match printer {
        "k1c" => (
            "mips",
            "Buildroot 2020.02.1",
            json!(["klipper", "moonraker", "klipper_mcu", "helixscreen"]),
            json!([
                "webhooks",
                "mcu",
                "mcu nozzle_mcu",
                "mcu leveling_mcu",
                "toolhead"
            ]),
        ),
        _ => (
            "armv7l",
            "Forge-X 1.4.2",
            json!([]),
            json!(["webhooks", "mcu", "mcu eboard", "toolhead"]),
        ),
    };
    f.moonraker.set_system_info(
        ADDR,
        json!({ "system_info": {
            "cpu_info": { "processor": arch },
            "distribution": { "name": os },
            "available_services": services
        }}),
    );
    f.moonraker
        .set_objects_list(ADDR, json!({ "objects": objects }));
}

/// A K1C run that commits, then probes Moonraker again answering as `after_commit`.
async fn k1c_rechecked_as(after_commit: &str) -> Event {
    let f = Fakes::new();
    answer_as(&f, "k1c");
    let m = k1c_and_ad5m(json!([
        { "type": "probe", "moonraker": "system_info" },
        { "type": "probe", "moonraker": "objects_list" },
        { "type": "info", "text": "Install", "commits": true },
        { "type": "probe", "moonraker": "system_info" },
        { "type": "info", "text": "Installed" }
    ]));
    let facts: Facts = serde_json::from_value(json!({
        "has_moonraker": true,
        "cpu_arch": "mips",
        "klipper_hostname": "K1C-1839",
        "klipper_objects": ["webhooks", "mcu", "mcu nozzle_mcu", "mcu leveling_mcu", "toolhead"]
    }))
    .unwrap();
    let state = RunState::new("run1", "k1c", "r", Host::new(ADDR), facts);
    let mut r = Runner::new(f.env(), m, state);
    assert!(matches!(
        r.advance(None).await,
        Event::NeedInput(Prompt::Info { .. })
    ));
    answer_as(&f, after_commit);
    match r.advance(Some(Input::Next)).await {
        Event::NeedInput(Prompt::Info { .. }) => r.advance(Some(Input::Next)).await,
        other => other,
    }
}

#[tokio::test]
async fn a_moonraker_printer_answering_as_another_model_after_commit_stops() {
    match k1c_rechecked_as("ad5m").await {
        Event::Failed {
            committed, reason, ..
        } => {
            assert!(committed);
            assert!(
                reason.contains("this is not the printer the install started on"),
                "{reason}"
            );
            assert!(reason.contains("Creality K1C"), "{reason}");
        }
        e => panic!("expected Failed, got {e:?}"),
    }
}

#[tokio::test]
async fn a_moonraker_printer_answering_as_itself_after_commit_continues() {
    assert!(matches!(k1c_rechecked_as("k1c").await, Event::Done));
}

const HELIX_INIT_PROBE: &str = "test -e /etc/init.d/S99helixscreen && echo yes || echo no";

/// A K2 Plus as the manifest would know it, with a fresh-install and an update recipe chosen
/// by the start state.
fn k2_manifest(install: Value, update: Value) -> Arc<Manifest> {
    let m: Manifest = serde_json::from_value(json!({
        "manifest_version": 1,
        "min_app_version": "0.1.0",
        "printers": [{
            "id": "k2plus",
            "name": "Creality K2 Plus",
            "identify": [{
                "os_distribution": "OpenWrt 21.02-SNAPSHOT",
                "klipper_objects": { "contains": "prtouch_v3" }
            }],
            "recipes": [
                { "when": { "state": "helix" }, "recipe": "k2_update" },
                { "when": { "state": "modded:moonraker" }, "recipe": "k2_install" }
            ],
            "restore": "k2_install",
            "fallback": { "refuse": true, "doc": PRINTER_DOC }
        }],
        "artifacts": {},
        "recipes": { "k2_install": install, "k2_update": update }
    }))
    .unwrap();
    Arc::new(m)
}

/// The K2 Plus at 192.168.30.196 as discovery found it: Moonraker answers, no service list.
fn k2_run(m: Arc<Manifest>, f: &Fakes) -> Runner {
    let facts: Facts = serde_json::from_value(json!({
        "has_moonraker": true,
        "cpu_arch": "armv7l",
        "klipper_hostname": "K2Plus-50C1",
        "klipper_state": "ready",
        "os_distribution": "OpenWrt 21.02-SNAPSHOT",
        "services": [],
        "klipper_objects": ["webhooks", "mcu", "mcu nozzle_mcu", "box", "prtouch_v3", "toolhead"]
    }))
    .unwrap();
    let state = RunState::new("run1", "k2plus", "k2_install", Host::new(ADDR), facts);
    Runner::new(f.env(), m, state).with_handler("ssh_login", Arc::new(TestLogin))
}

fn k2_fakes(init_script: bool) -> Fakes {
    let f = Fakes::new();
    f.ssh.accept(ADDR, "root", PASSWORD);
    f.ssh.on_command(
        HELIX_INIT_PROBE,
        out(if init_script { "yes\n" } else { "no\n" }),
    );
    f
}

fn info_text(ev: &Event) -> &str {
    match ev {
        Event::NeedInput(Prompt::Info { text, .. }) => text,
        e => panic!("expected an info prompt, got {e:?}"),
    }
}

#[tokio::test]
async fn an_installed_helixscreen_found_before_commit_switches_to_the_update_recipe() {
    let f = k2_fakes(true);
    let login_and_probe = json!([
        { "type": "ssh_login", "logins": [{ "user": "root", "password": PASSWORD }] },
        { "type": "probe", "ssh": HELIX_INIT_PROBE, "fact": "helix_installed" }
    ]);
    let with = |text: &str| {
        let mut steps = login_and_probe.as_array().unwrap().clone();
        steps.push(json!({ "type": "info", "text": text, "commits": true }));
        Value::Array(steps)
    };
    let mut r = k2_run(k2_manifest(with("Fresh install"), with("Update")), &f);

    match r.advance(None).await {
        Event::Progress { title, .. } => {
            assert!(
                title.contains("HelixScreen is already installed"),
                "{title}"
            );
        }
        e => panic!("expected the switch to be reported, got {e:?}"),
    }
    let ev = r.advance(None).await;
    assert_eq!(info_text(&ev), "Update");
    assert_eq!(r.state().recipe_id, "k2_update");
    assert_eq!(r.state().facts.get("helix_installed"), Some(&json!(true)));
    let probes = f
        .ssh
        .commands()
        .iter()
        .filter(|c| c.as_str() == HELIX_INIT_PROBE)
        .count();
    assert_eq!(probes, 1, "steps both recipes share are not run again");
    assert!(
        r.state()
            .log
            .iter()
            .any(|e| e.text.contains("k2_install") && e.text.contains("k2_update")),
        "{:?}",
        r.state().log
    );
    assert!(matches!(r.advance(Some(Input::Next)).await, Event::Done));
}

#[tokio::test]
async fn no_init_script_keeps_the_fresh_install_recipe() {
    let f = k2_fakes(false);
    let steps = json!([
        { "type": "ssh_login", "logins": [{ "user": "root", "password": PASSWORD }] },
        { "type": "probe", "ssh": HELIX_INIT_PROBE, "fact": "helix_installed" },
        { "type": "info", "text": "Fresh install", "commits": true }
    ]);
    let mut r = k2_run(k2_manifest(steps.clone(), steps), &f);
    let ev = r.advance(None).await;
    assert_eq!(info_text(&ev), "Fresh install");
    assert_eq!(r.state().recipe_id, "k2_install");
    assert_eq!(r.state().facts.get("helix_installed"), Some(&json!(false)));
}

#[tokio::test]
async fn a_switch_resumes_the_new_recipe_where_it_stops_matching_the_old() {
    let f = k2_fakes(true);
    let install = json!([
        { "type": "ssh_login", "logins": [{ "user": "root", "password": PASSWORD }] },
        { "type": "probe", "ssh": HELIX_INIT_PROBE, "fact": "helix_installed" },
        { "type": "info", "text": "Fresh install", "commits": true }
    ]);
    let update = json!([
        { "type": "ssh_login", "logins": [{ "user": "root", "password": PASSWORD }] },
        { "type": "info", "text": "Updating" },
        { "type": "probe", "ssh": HELIX_INIT_PROBE, "fact": "helix_installed" },
        { "type": "info", "text": "Update", "commits": true }
    ]);
    let mut r = k2_run(k2_manifest(install, update), &f);
    assert!(matches!(r.advance(None).await, Event::Progress { .. }));
    let ev = r.advance(None).await;
    assert_eq!(info_text(&ev), "Updating");
    assert_eq!(r.state().step_index, 1);
}

#[tokio::test]
async fn a_probe_after_commit_never_switches_the_recipe() {
    let f = k2_fakes(true);
    let install = json!([
        { "type": "ssh_login", "logins": [{ "user": "root", "password": PASSWORD }] },
        { "type": "info", "text": "Fresh install", "commits": true },
        { "type": "probe", "ssh": HELIX_INIT_PROBE, "fact": "helix_installed" },
        { "type": "info", "text": "Installed" }
    ]);
    let update = json!([{ "type": "info", "text": "Update", "commits": true }]);
    let mut r = k2_run(k2_manifest(install, update), &f);
    assert_eq!(info_text(&r.advance(None).await), "Fresh install");
    let ev = r.advance(Some(Input::Next)).await;
    assert_eq!(info_text(&ev), "Installed");
    assert_eq!(r.state().recipe_id, "k2_install");
    assert_eq!(r.state().facts.get("helix_installed"), Some(&json!(true)));
}

#[tokio::test]
async fn cancel_before_commit_refuses_with_the_printer_guide() {
    let f = Fakes::new();
    let m = manifest(json!([{ "type": "info", "text": "x" }]));
    let mut r = Runner::new(f.env(), m, state("run1", json!({})));
    r.advance(None).await;
    match r.advance(Some(Input::Cancel)).await {
        Event::Refused { doc, cancelled, .. } => {
            assert_eq!(doc, PRINTER_DOC);
            assert!(cancelled);
        }
        e => panic!("expected Refused, got {e:?}"),
    }
    assert!(matches!(
        r.state().status,
        RunStatus::Refused {
            cancelled: true,
            ..
        }
    ));
    // The saved run still says it was cancelled when it is opened again.
    assert!(matches!(
        r.advance(None).await,
        Event::Refused {
            cancelled: true,
            ..
        }
    ));
}

#[test]
fn a_saved_refusal_without_the_cancelled_flag_is_not_a_cancel() {
    let s: RunStatus =
        serde_json::from_value(json!({ "status": "refused", "doc": "d", "reason": "r" })).unwrap();
    assert_eq!(
        s,
        RunStatus::Refused {
            doc: "d".into(),
            reason: "r".into(),
            cancelled: false,
        }
    );
}

#[tokio::test]
async fn cancel_after_commit_is_a_committed_failure() {
    let f = Fakes::new();
    let m = manifest(json!([
        { "type": "info", "text": "x", "commits": true },
        { "type": "info", "text": "y" }
    ]));
    let mut r = Runner::new(f.env(), m, state("run1", json!({})));
    r.advance(None).await;
    r.advance(Some(Input::Next)).await;
    assert!(matches!(
        r.advance(Some(Input::Cancel)).await,
        Event::Failed {
            committed: true,
            step: 1,
            ..
        }
    ));
}

#[tokio::test]
async fn a_prompt_alone_does_not_commit() {
    let f = Fakes::new();
    let m = manifest(json!([{ "type": "user_action", "text": "Flash", "commits": true }]));
    let mut r = Runner::new(f.env(), m, state("run1", json!({})));
    assert!(matches!(
        r.advance(None).await,
        Event::NeedInput(Prompt::UserAction { .. })
    ));
    assert!(!r.state().committed);
    assert!(matches!(r.advance(Some(Input::Next)).await, Event::Done));
    assert!(r.state().committed);
}

#[tokio::test]
async fn ask_sets_the_fact_and_rejects_unknown_choices() {
    let f = Fakes::new();
    let m = manifest(json!([{
        "type": "ask", "fact": "is_pro", "question": "Pro?",
        "choices": [{ "value": "yes", "label": "Yes" }, { "value": "no", "label": "No" }]
    }]));
    let mut r = Runner::new(f.env(), m, state("run1", json!({})));
    match r.advance(None).await {
        Event::NeedInput(Prompt::Ask {
            question, choices, ..
        }) => {
            assert_eq!(question, "Pro?");
            assert_eq!(choices.len(), 2);
        }
        e => panic!("expected Ask, got {e:?}"),
    }
    assert!(matches!(
        r.advance(Some(Input::Choice("maybe".into()))).await,
        Event::NeedInput(Prompt::Ask { .. })
    ));
    assert!(matches!(
        r.advance(Some(Input::Choice("yes".into()))).await,
        Event::Done
    ));
    assert_eq!(r.state().facts.get("is_pro"), Some(&json!("yes")));
}

#[tokio::test]
async fn user_action_verify_failure_fails_then_reprompts() {
    let f = Fakes::new();
    let m = manifest(json!([{
        "type": "user_action", "text": "Enable root",
        "verify": { "moonraker": "printer_info" }
    }]));
    let mut r = Runner::new(f.env(), m, state("run1", json!({})));
    r.advance(None).await;
    assert!(matches!(
        r.advance(Some(Input::Next)).await,
        Event::Failed {
            committed: false,
            ..
        }
    ));
    assert!(matches!(
        r.advance(None).await,
        Event::NeedInput(Prompt::UserAction { .. })
    ));
    f.moonraker
        .set_printer_info(ADDR, json!({ "hostname": "k1" }));
    assert!(matches!(r.advance(Some(Input::Next)).await, Event::Done));
    assert_eq!(r.state().facts.get("has_moonraker"), Some(&json!(true)));
}

#[tokio::test]
async fn moonraker_probe_records_system_facts() {
    let f = Fakes::new();
    f.moonraker.set_system_info(
        ADDR,
        json!({ "system_info": {
            "cpu_info": { "processor": "aarch64" },
            "distribution": { "name": "Debian GNU/Linux 12" },
            "available_services": ["klipper", "moonraker"]
        }}),
    );
    let m = manifest(json!([{ "type": "probe", "moonraker": "system_info" }]));
    let mut r = Runner::new(f.env(), m, state("run1", json!({})));
    assert!(matches!(r.advance(None).await, Event::Done));
    let facts = &r.state().facts;
    assert_eq!(facts.get("cpu_arch"), Some(&json!("aarch64")));
    assert_eq!(
        facts.get("os_distribution"),
        Some(&json!("Debian GNU/Linux 12"))
    );
    assert_eq!(
        facts.get("services"),
        Some(&json!(["klipper", "moonraker"]))
    );
}

#[tokio::test]
async fn an_unreachable_probe_fails() {
    let f = Fakes::new();
    let m = manifest(json!([{ "type": "probe", "moonraker": "printer_info" }]));
    let mut r = Runner::new(f.env(), m, state("run1", json!({})));
    assert!(matches!(r.advance(None).await, Event::Failed { .. }));
}

#[tokio::test]
async fn moonraker_steps_send_gcode_and_upgrades_to_the_pinned_host() {
    let f = Fakes::new();
    f.moonraker.set_json(
        ADDR,
        "/printer/objects/query?print_stats",
        json!({"status": {"print_stats": {"state": "standby"}}}),
    );
    let m = manifest(json!([
        { "type": "moonraker_gcode", "script": "DISPLAY_OFF HELIX=1" },
        { "type": "moonraker_update", "name": "helixscreen" }
    ]));
    let mut r = Runner::new(f.env(), m, state("run1", json!({})));
    assert!(matches!(r.advance(None).await, Event::Done));
    assert_eq!(
        f.moonraker.gcodes(),
        vec![(ADDR.to_string(), "DISPLAY_OFF HELIX=1".to_string())]
    );
    assert_eq!(f.moonraker.upgrades(), vec!["helixscreen".to_string()]);
}

/// The AD5X's stale entry: Moonraker would install v1.0.8 over the v1.1.0-rc.3 that runs.
#[tokio::test]
async fn a_moonraker_update_to_an_older_or_equal_version_ends_up_to_date_and_upgrades_nothing() {
    for (offered, upgrades) in [("v1.0.8", false), ("v1.1.0-rc.3", false), ("v1.1.0", true)] {
        let f = Fakes::new();
        f.moonraker.set_json(
            ADDR,
            "/printer/objects/query?print_stats",
            json!({"status": {"print_stats": {"state": "standby"}}}),
        );
        f.moonraker.set_update_status(
            ADDR,
            json!({"version_info": {"helixscreen": {"version": "v1.0.0", "remote_version": offered}}}),
        );
        let m = manifest(json!([{ "type": "moonraker_update", "name": "helixscreen" }]));
        let mut r = Runner::new(
            f.env(),
            m,
            state(
                "run1",
                json!({"helix_installed": true, "helix_version": "1.1.0-rc.3"}),
            ),
        );
        assert!(matches!(r.advance(None).await, Event::Done));
        assert_eq!(!f.moonraker.upgrades().is_empty(), upgrades, "{offered}");
        assert_eq!(
            r.state().done_kind == Some(DoneKind::UpToDate),
            !upgrades,
            "{offered}"
        );
    }
}

fn hex(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

#[tokio::test]
async fn download_fetches_into_the_cache_and_fails_on_a_bad_hash() {
    let body = b"forge-x image".to_vec();
    for (sha, ok) in [(hex(&body), true), (hex(b"other"), false)] {
        let f = Fakes::new();
        f.fetch.add("https://example.test/fx.tgz", body.clone());
        let cache = tempfile::tempdir().unwrap();
        let m = manifest_with(
            json!([{ "type": "download", "artifact": "fx" }]),
            json!({ "fx": { "url": "https://example.test/fx.tgz", "sha256": sha } }),
        );
        let mut r = Runner::new(f.env(), m, state("run1", json!({})))
            .with_cache_dir(cache.path().to_path_buf());
        let ev = settle(&mut r, None).await;
        if ok {
            assert!(matches!(ev, Event::Done), "{ev:?}");
            assert!(cache.path().join(&sha).exists());
        } else {
            assert!(matches!(ev, Event::Failed { .. }), "{ev:?}");
        }
    }
}

#[tokio::test]
async fn download_of_an_artifact_missing_from_the_manifest_fails() {
    let f = Fakes::new();
    let cache = tempfile::tempdir().unwrap();
    let m = manifest(json!([{ "type": "download", "artifact": "nope" }]));
    let mut r = Runner::new(f.env(), m, state("run1", json!({})))
        .with_cache_dir(cache.path().to_path_buf());
    assert!(matches!(settle(&mut r, None).await, Event::Failed { .. }));
}

#[tokio::test]
async fn events_serialize_with_a_kind_tag() {
    let ev = Event::NeedInput(Prompt::Info {
        text: "hi".into(),
        image: None,
    });
    let v = serde_json::to_value(&ev).unwrap();
    assert_eq!(v["event"], "need_input");
    assert_eq!(v["prompt"], "info");
    assert_eq!(v["text"], "hi");
    let input: Input =
        serde_json::from_value(json!({ "input": "choice", "value": "yes" })).unwrap();
    assert!(matches!(input, Input::Choice(c) if c == "yes"));
}

/// A step handler that never finishes, standing in for the app dying mid-step.
struct Hang;

#[async_trait]
impl StepHandler for Hang {
    async fn run(&self, _: &mut StepCtx<'_>, _: &Step, _: Option<Input>) -> StepOutcome {
        std::future::pending().await
    }
}

/// Fails its first `fail_first` runs, then succeeds; counts every run.
struct Flaky {
    fail_first: usize,
    runs: std::sync::Mutex<usize>,
}

impl Flaky {
    fn new(fail_first: usize) -> Arc<Flaky> {
        Arc::new(Flaky {
            fail_first,
            runs: std::sync::Mutex::new(0),
        })
    }
    fn runs(&self) -> usize {
        *self.runs.lock().unwrap()
    }
}

#[async_trait]
impl StepHandler for Flaky {
    async fn run(&self, _: &mut StepCtx<'_>, _: &Step, _: Option<Input>) -> StepOutcome {
        let mut n = self.runs.lock().unwrap();
        *n += 1;
        if *n <= self.fail_first {
            StepOutcome::failed("printer said no")
        } else {
            StepOutcome::Done
        }
    }
}

fn is_rerun_question(ev: &Event) -> bool {
    matches!(ev, Event::NeedInput(Prompt::Ask { question, choices, .. })
        if question.contains("may already have run")
            && choices.iter().map(|c| c.value.as_str()).collect::<Vec<_>>() == ["retry", "stop"])
}

#[tokio::test]
async fn a_crash_inside_a_committing_step_resumes_as_committed() {
    let f = Fakes::new();
    let dir = tempfile::tempdir().unwrap();
    let m = manifest(json!([
        { "type": "moonraker_gcode", "script": "FLASH", "commits": true }
    ]));
    let mut r = Runner::new(f.env(), m.clone(), state("crash", json!({})))
        .with_handler("moonraker_gcode", Arc::new(Hang))
        .with_autosave(dir.path().to_path_buf());
    let timed_out = tokio::time::timeout(Duration::from_millis(100), r.advance(None)).await;
    assert!(timed_out.is_err());
    drop(r);

    let saved = Runner::load(dir.path(), "crash").unwrap();
    assert!(saved.committed);
    assert_eq!(saved.started_step, Some(0));
    let mut r = Runner::new(f.env(), m, saved).with_autosave(dir.path().to_path_buf());
    let ev = r.advance(None).await;
    assert!(is_rerun_question(&ev), "{ev:?}");
    assert!(matches!(
        r.advance(Some(Input::Cancel)).await,
        Event::Failed {
            committed: true,
            ..
        }
    ));
    let ids: Vec<_> = Runner::list_unfinished(dir.path())
        .into_iter()
        .map(|s| s.run_id)
        .collect();
    assert_eq!(ids, vec!["crash".to_string()]);
    assert!(f.moonraker.gcodes().is_empty());
}

#[tokio::test]
async fn a_committing_user_action_commits_on_confirm_even_if_verify_fails() {
    let f = Fakes::new();
    let m = manifest(json!([{
        "type": "user_action", "text": "Flash", "commits": true,
        "verify": { "moonraker": "printer_info" }
    }]));
    let mut r = Runner::new(f.env(), m, state("run1", json!({})));
    r.advance(None).await;
    assert!(!r.state().committed);
    assert!(matches!(
        r.advance(Some(Input::Next)).await,
        Event::Failed {
            committed: true,
            ..
        }
    ));
}

#[tokio::test]
async fn retrying_a_non_idempotent_step_asks_first_and_retry_runs_it() {
    let f = Fakes::new();
    let flaky = Flaky::new(1);
    let m = manifest(json!([{ "type": "moonraker_gcode", "script": "X" }]));
    let mut r = Runner::new(f.env(), m, state("run1", json!({})))
        .with_handler("moonraker_gcode", flaky.clone());
    assert!(matches!(r.advance(None).await, Event::Failed { .. }));
    let ev = r.advance(None).await;
    assert!(is_rerun_question(&ev), "{ev:?}");
    assert_eq!(flaky.runs(), 1);
    // Any other answer asks again.
    assert!(is_rerun_question(&r.advance(Some(Input::Next)).await));
    assert!(matches!(
        r.advance(Some(Input::Choice("retry".into()))).await,
        Event::Done
    ));
    assert_eq!(flaky.runs(), 2);
    assert_eq!(r.state().started_step, None);
}

#[tokio::test]
async fn retrying_a_non_idempotent_step_can_stop_instead() {
    let f = Fakes::new();
    let flaky = Flaky::new(1);
    let m = manifest(json!([
        { "type": "ssh_run", "command": "x", "timeout_s": 5, "commits": true }
    ]));
    let mut r =
        Runner::new(f.env(), m, state("run1", json!({}))).with_handler("ssh_run", flaky.clone());
    assert!(matches!(r.advance(None).await, Event::Failed { .. }));
    assert!(is_rerun_question(&r.advance(None).await));
    assert!(matches!(
        r.advance(Some(Input::Choice("stop".into()))).await,
        Event::Failed {
            committed: true,
            step: 0,
            ..
        }
    ));
    assert_eq!(flaky.runs(), 1);
}

#[tokio::test]
async fn an_idempotent_step_is_not_questioned_on_retry() {
    let f = Fakes::new();
    let m = manifest(json!([
        { "type": "probe", "moonraker": "printer_info" }
    ]));
    let mut r = Runner::new(f.env(), m, state("run1", json!({})));
    assert!(matches!(r.advance(None).await, Event::Failed { .. }));
    f.moonraker.set_printer_info(ADDR, json!({}));
    assert!(matches!(r.advance(None).await, Event::Done));
}

async fn resume_with_changed_manifest(commit: bool, change_recipe: bool) -> Event {
    let f = Fakes::new();
    let dir = tempfile::tempdir().unwrap();
    let steps = json!([
        { "type": "info", "text": "one", "commits": commit },
        { "type": "info", "text": "two" }
    ]);
    let m = manifest(steps);
    let mut r = Runner::new(f.env(), m.clone(), state("run1", json!({})));
    r.advance(None).await;
    r.advance(Some(Input::Next)).await;
    r.save(dir.path()).unwrap();
    let changed = if change_recipe {
        manifest(json!([
            { "type": "info", "text": "one", "commits": commit },
            { "type": "info", "text": "two, reworded" }
        ]))
    } else {
        let mut other = (*m).clone();
        other.sha256 = "0".repeat(64);
        Arc::new(other)
    };
    let mut r = Runner::new(f.env(), changed, Runner::load(dir.path(), "run1").unwrap());
    r.advance(Some(Input::Next)).await
}

#[tokio::test]
async fn a_changed_recipe_or_manifest_refuses_a_resume_before_commit() {
    for change_recipe in [true, false] {
        match resume_with_changed_manifest(false, change_recipe).await {
            Event::Refused { doc, reason, .. } => {
                assert_eq!(doc, PRINTER_DOC);
                assert!(reason.contains("start again"), "{reason}");
            }
            e => panic!("expected Refused, got {e:?}"),
        }
    }
}

#[tokio::test]
async fn a_changed_recipe_or_manifest_fails_a_resume_after_commit() {
    for change_recipe in [true, false] {
        match resume_with_changed_manifest(true, change_recipe).await {
            Event::Failed {
                committed, help, ..
            } => {
                assert!(committed);
                assert!(help.unwrap_or_default().contains("recovery guide"));
            }
            e => panic!("expected Failed, got {e:?}"),
        }
    }
}

#[tokio::test]
async fn a_step_index_past_the_end_is_never_done() {
    let f = Fakes::new();
    let m = manifest(json!([{ "type": "info", "text": "one" }]));
    let mut s = state("run1", json!({}));
    s.manifest_sha256 = Some(m.sha256.clone());
    s.recipe_sha256 = Some(recipe_sha256(&m.recipes["r"]));
    s.step_index = 5;
    let mut r = Runner::new(f.env(), m, s);
    assert!(matches!(r.advance(None).await, Event::Failed { .. }));
}

#[tokio::test]
async fn an_unpinned_state_part_way_through_is_not_trusted() {
    let f = Fakes::new();
    let m = manifest(json!([
        { "type": "info", "text": "one" },
        { "type": "info", "text": "two" }
    ]));
    let mut s = state("run1", json!({}));
    s.step_index = 1;
    let mut r = Runner::new(f.env(), m, s);
    assert!(matches!(r.advance(None).await, Event::Refused { .. }));
}

#[tokio::test]
async fn wait_for_ssh_reads_the_banner_without_logging_in() {
    let f = Fakes::new();
    f.net.answer(ADDR, 22, Some("SSH-2.0-dropbear_2022.83"));
    let m = manifest(json!([
        { "type": "wait_for", "target": "ssh", "timeout_s": 10, "message": "w" }
    ]));
    let mut r = Runner::new(f.env(), m.clone(), state("run1", json!({})));
    assert!(matches!(settle(&mut r, None).await, Event::Done));

    let f = Fakes::new();
    f.net.answer(ADDR, 22, Some("HTTP/1.1 400 Bad Request"));
    let mut r = Runner::new(f.env(), m, state("run1", json!({})));
    assert!(matches!(settle(&mut r, None).await, Event::Failed { .. }));
}

#[tokio::test]
async fn wait_for_port_needs_only_a_connection() {
    let m = manifest(json!([
        { "type": "wait_for", "target": { "port": 8080 }, "timeout_s": 10, "message": "w" }
    ]));
    let f = Fakes::new();
    f.net.answer(ADDR, 8080, None);
    let mut r = Runner::new(f.env(), m.clone(), state("run1", json!({})));
    assert!(matches!(settle(&mut r, None).await, Event::Done));

    let f = Fakes::new();
    let mut r = Runner::new(f.env(), m, state("run1", json!({})));
    assert!(matches!(settle(&mut r, None).await, Event::Failed { .. }));
}

#[tokio::test]
async fn tcp_port_probe_records_whether_the_port_answers() {
    let m = manifest(json!([
        { "type": "probe", "tcp_port": 4408, "fact": "fluidd_open" }
    ]));
    for open in [true, false] {
        let f = Fakes::new();
        if open {
            f.net.answer(ADDR, 4408, None);
        }
        let mut r = Runner::new(f.env(), m.clone(), state("run1", json!({})));
        assert!(matches!(r.advance(None).await, Event::Done));
        assert_eq!(r.state().facts.get("fluidd_open"), Some(&json!(open)));
    }
}

fn helix_wait() -> Arc<Manifest> {
    manifest(json!([
        { "type": "wait_for", "target": "helix_service", "timeout_s": 10, "message": "w",
          "help": "Power-cycle the printer" }
    ]))
}

#[tokio::test]
async fn wait_for_helix_service_reads_moonraker_service_state() {
    let f = Fakes::new();
    f.moonraker.set_system_info(
        ADDR,
        json!({ "system_info": { "service_state": {
            "helixscreen": { "active_state": "active", "sub_state": "running" }
        }}}),
    );
    let mut r = Runner::new(f.env(), helix_wait(), state("run1", json!({})));
    assert!(matches!(settle(&mut r, None).await, Event::Done));
}

#[tokio::test]
async fn wait_for_helix_service_falls_back_to_pidof_over_a_held_login() {
    let f = Fakes::new();
    f.moonraker
        .set_system_info(ADDR, json!({ "system_info": { "service_state": {} } }));
    f.ssh.accept(ADDR, "root", PASSWORD);
    f.ssh.on_command(HELIX_RUNNING, out("1234\n"));
    let m = manifest(json!([
        { "type": "ssh_login", "logins": [{ "user": "root", "password": PASSWORD }] },
        { "type": "wait_for", "target": "helix_service", "timeout_s": 10, "message": "w" }
    ]));
    let mut r = Runner::new(f.env(), m, state("run1", json!({})))
        .with_handler("ssh_login", Arc::new(TestLogin));
    assert!(matches!(settle(&mut r, None).await, Event::Done));
    assert!(f.ssh.commands().contains(&HELIX_RUNNING.to_string()));
}

#[tokio::test]
async fn wait_for_helix_service_asks_the_user_when_nothing_can_tell() {
    for (answer, done) in [("yes", true), ("no", false)] {
        let f = Fakes::new();
        f.moonraker
            .set_system_info(ADDR, json!({ "system_info": { "service_state": {} } }));
        let mut r = Runner::new(f.env(), helix_wait(), state("run1", json!({})));
        match settle(&mut r, None).await {
            Event::NeedInput(Prompt::Ask {
                question, choices, ..
            }) => {
                assert!(question.contains("Is HelixScreen showing"), "{question}");
                let values: Vec<_> = choices.iter().map(|c| c.value.as_str()).collect();
                assert_eq!(values, ["yes", "no"]);
            }
            e => panic!("expected Ask, got {e:?}"),
        }
        let ev = r.advance(Some(Input::Choice(answer.into()))).await;
        if done {
            assert!(matches!(ev, Event::Done), "{ev:?}");
        } else {
            match ev {
                Event::Failed { help, .. } => {
                    assert_eq!(help.as_deref(), Some("Power-cycle the printer"))
                }
                e => panic!("expected Failed, got {e:?}"),
            }
        }
    }
}

#[test]
fn a_login_never_prints_its_password() {
    let l = Login::new("root", PASSWORD);
    let shown = format!("{l:?} {:?}", Input::Login(l.clone()));
    assert!(shown.contains("root"));
    assert!(!shown.contains(PASSWORD), "{shown}");
}

/// Refuses after replacing the autosave directory with a file, so the save that records the
/// refusal fails.
struct RefuseAndBreakSaves(std::path::PathBuf);

#[async_trait]
impl StepHandler for RefuseAndBreakSaves {
    async fn run(&self, _: &mut StepCtx<'_>, _: &Step, _: Option<Input>) -> StepOutcome {
        std::fs::remove_dir_all(&self.0).unwrap();
        std::fs::write(&self.0, "not a directory").unwrap();
        StepOutcome::Refused {
            doc: "https://doc/fw".into(),
            reason: "too old".into(),
        }
    }
}

#[tokio::test]
async fn a_save_error_does_not_turn_a_refusal_into_a_failure() {
    let f = Fakes::new();
    let tmp = tempfile::tempdir().unwrap();
    let runs = tmp.path().join("runs");
    let m = manifest(json!([
        { "type": "require", "fact": "fw_version", "range": ">=2", "doc": "https://doc/fw" }
    ]));
    let mut r = Runner::new(f.env(), m, state("run1", json!({ "fw_version": "1" })))
        .with_handler("require", Arc::new(RefuseAndBreakSaves(runs.clone())))
        .with_autosave(runs);
    let ev = r.advance(None).await;
    assert!(
        matches!(ev, Event::Failed { ref reason, .. } if reason.contains("save")),
        "{ev:?}"
    );
    assert!(matches!(r.state().status, RunStatus::Refused { .. }));
}

#[tokio::test]
async fn committing_without_a_model_or_serial_is_logged() {
    let f = Fakes::new();
    let m = manifest(json!([{ "type": "info", "text": "go", "commits": true }]));
    let mut r = Runner::new(f.env(), m, state("run1", json!({})));
    r.advance(None).await;
    r.advance(Some(Input::Next)).await;
    assert!(
        r.state()
            .log
            .iter()
            .any(|e| e.text.contains("cannot be re-identified")),
        "{:?}",
        r.state().log
    );
}

#[path = "support/printer_list.rs"]
mod printer_list;
use printer_list::{list_keys, sign_list};

const APP: &str = "0.1.0";

fn signed_manifest(second_text: &str, commit: bool) -> Vec<u8> {
    serde_json::to_vec(&json!({
        "manifest_version": 1,
        "min_app_version": APP,
        "printers": [{
            "id": "k1",
            "name": "Creality K1",
            "identify": [{ "model": "K1" }],
            "recipes": [{ "when": { "state": "stock" }, "recipe": "r" }],
            "restore": "r",
            "fallback": { "refuse": true, "doc": PRINTER_DOC }
        }],
        "artifacts": {},
        "recipes": { "r": [
            { "type": "info", "text": "one", "commits": commit },
            { "type": "info", "text": second_text }
        ]}
    }))
    .unwrap()
}

/// Starts a run on manifest A and leaves it saved at its second step.
async fn started_run(f: &Fakes, dir: &std::path::Path, commit: bool) {
    let a = signed_manifest("two", commit);
    let mut r = Runner::start(
        f.env(),
        dir,
        &a,
        &sign_list(&a),
        &list_keys(),
        APP,
        state("run1", json!({})),
    )
    .unwrap();
    r.advance(None).await;
    assert!(matches!(
        r.advance(Some(Input::Next)).await,
        Event::NeedInput(Prompt::Info { .. })
    ));
}

#[tokio::test]
async fn a_resumed_run_uses_its_own_manifest_copy_not_the_newest() {
    let f = Fakes::new();
    let dir = tempfile::tempdir().unwrap();
    started_run(&f, dir.path(), true).await;
    assert!(dir.path().join("run1.manifest.json").exists());
    assert!(dir.path().join("run1.manifest.json.sig").exists());

    // A newer manifest is published to the shared cache.
    let cache_dir = tempfile::tempdir().unwrap();
    let b = signed_manifest("two, reworded", true);
    helix_installer_core::manifest::ManifestCache::new(
        cache_dir.path().to_path_buf(),
        &list_keys(),
        APP,
    )
    .store(&b, &sign_list(&b), std::time::SystemTime::now())
    .unwrap();

    let ids: Vec<_> = Runner::list_unfinished(dir.path())
        .into_iter()
        .map(|s| s.run_id)
        .collect();
    assert_eq!(ids, vec!["run1".to_string()]);

    let mut r = Runner::resume(f.env(), dir.path(), "run1", &list_keys(), APP).unwrap();
    match r.advance(None).await {
        Event::NeedInput(Prompt::Info { text, .. }) => assert_eq!(text, "two"),
        e => panic!("expected step two, got {e:?}"),
    }
    assert!(matches!(r.advance(Some(Input::Next)).await, Event::Done));
}

enum Tamper {
    Corrupt,
    SwapForAnotherSigned,
}

async fn resume_tampered(commit: bool, how: Tamper) -> Event {
    let f = Fakes::new();
    let dir = tempfile::tempdir().unwrap();
    started_run(&f, dir.path(), commit).await;
    let copy = dir.path().join("run1.manifest.json");
    match how {
        Tamper::Corrupt => {
            let mut bytes = std::fs::read(&copy).unwrap();
            bytes[10] ^= 1;
            std::fs::write(&copy, bytes).unwrap();
        }
        Tamper::SwapForAnotherSigned => {
            let b = signed_manifest("two, reworded", commit);
            std::fs::write(&copy, &b).unwrap();
            std::fs::write(dir.path().join("run1.manifest.json.sig"), sign_list(&b)).unwrap();
        }
    }
    let mut r = Runner::resume(f.env(), dir.path(), "run1", &list_keys(), APP).unwrap();
    r.advance(Some(Input::Next)).await
}

#[tokio::test]
async fn a_tampered_manifest_copy_refuses_before_commit() {
    for how in [Tamper::Corrupt, Tamper::SwapForAnotherSigned] {
        assert!(matches!(
            resume_tampered(false, how).await,
            Event::Refused { .. }
        ));
    }
}

#[tokio::test]
async fn a_tampered_manifest_copy_fails_committed_after_commit() {
    for how in [Tamper::Corrupt, Tamper::SwapForAnotherSigned] {
        match resume_tampered(true, how).await {
            Event::Failed {
                committed, help, ..
            } => {
                assert!(committed);
                assert!(help.unwrap_or_default().contains("recovery guide"));
            }
            e => panic!("expected Failed, got {e:?}"),
        }
    }
}

#[tokio::test]
async fn wait_for_helix_service_asks_after_a_silent_timeout() {
    let f = Fakes::new();
    let mut r = Runner::new(f.env(), helix_wait(), state("run1", json!({})));
    let start = f.clock.now();
    match settle(&mut r, None).await {
        Event::NeedInput(Prompt::Ask { question, .. }) => {
            assert!(question.contains("Is HelixScreen showing"), "{question}")
        }
        e => panic!("expected Ask, got {e:?}"),
    }
    assert!(f.clock.now().duration_since(start).unwrap() >= Duration::from_secs(10));
    assert!(matches!(
        r.advance(Some(Input::Choice("yes".into()))).await,
        Event::Done
    ));
}

#[tokio::test]
async fn a_committing_ask_commits_only_on_a_listed_choice() {
    let f = Fakes::new();
    let m = manifest(json!([{
        "type": "ask", "fact": "go", "question": "Flash now?", "commits": true,
        "choices": [{ "value": "yes", "label": "Yes" }]
    }]));
    let mut r = Runner::new(f.env(), m, state("run1", json!({})));
    r.advance(None).await;
    assert!(matches!(
        r.advance(Some(Input::Choice("maybe".into()))).await,
        Event::NeedInput(Prompt::Ask { .. })
    ));
    assert!(!r.state().committed);
    assert!(matches!(
        r.advance(Some(Input::Choice("yes".into()))).await,
        Event::Done
    ));
    assert!(r.state().committed);
}

#[tokio::test]
async fn secrets_are_the_login_held_in_memory() {
    let f = Fakes::new();
    let m = manifest(json!([
        { "type": "info", "text": "before" },
        { "type": "ssh_login", "logins": [{ "user": "root", "password": PASSWORD }] },
        { "type": "info", "text": "after" }
    ]));
    let mut r = Runner::new(f.env(), m, state("sec", json!({})))
        .with_handler("ssh_login", Arc::new(TestLogin));
    r.advance(None).await;
    assert!(r.secrets().is_empty());
    assert!(matches!(
        r.advance(Some(Input::Next)).await,
        Event::NeedInput(Prompt::Info { .. })
    ));
    assert_eq!(r.secrets(), vec![PASSWORD.to_string()]);
}

/// The app runs `advance` on a multi-threaded runtime, so its future must be `Send`.
#[test]
fn advance_can_run_on_another_thread() {
    fn assert_send<T: Send>(_: &T) {}
    let f = Fakes::new();
    let mut r = Runner::new(f.env(), manifest(json!([])), state("send", json!({})));
    let fut = r.advance(None);
    assert_send(&fut);
}

/// The K1C facts identification found before the run started.
fn k1c_facts() -> Facts {
    serde_json::from_value(json!({
        "has_moonraker": true,
        "cpu_arch": "mips",
        "klipper_objects": ["webhooks", "mcu", "mcu nozzle_mcu", "mcu leveling_mcu", "toolhead"]
    }))
    .unwrap()
}

/// Runs a committed K1C recipe to its end against a Moonraker answering as a K1C.
async fn k1c_after_commit(steps: Value) -> (Event, Fakes) {
    let f = Fakes::new();
    answer_as(&f, "k1c");
    f.moonraker
        .set_printer_info(ADDR, json!({ "state": "ready" }));
    f.moonraker.set_update_status(
        ADDR,
        json!({ "version_info": { "helixscreen": { "version": "v1.0.0" } } }),
    );
    let state = RunState::new("run1", "k1c", "r", Host::new(ADDR), k1c_facts());
    let mut r = Runner::new(f.env(), k1c_and_ad5m(steps), state);
    assert!(matches!(
        r.advance(None).await,
        Event::NeedInput(Prompt::Info { .. })
    ));
    let ev = settle(&mut r, Some(Input::Next)).await;
    (ev, f)
}

fn not_reidentified(ev: &Event) -> bool {
    matches!(ev, Event::Failed { committed: true, reason, .. }
        if reason.contains("cannot confirm") && reason.contains("Creality K1C"))
}

const COMMIT: &str = r#"{ "type": "info", "text": "Install", "commits": true }"#;
const WAIT: &str =
    r#"{ "type": "wait_for", "target": "moonraker", "timeout_s": 60, "message": "Waiting" }"#;
const GCODE: &str = r#"{ "type": "moonraker_gcode", "script": "DISPLAY_OFF HELIX=1" }"#;

fn steps(list: &[&str]) -> Value {
    Value::Array(
        list.iter()
            .map(|s| serde_json::from_str(s).unwrap())
            .collect(),
    )
}

#[tokio::test]
async fn after_the_commit_the_facts_from_before_it_do_not_let_a_step_act() {
    let (ev, f) = k1c_after_commit(steps(&[COMMIT, WAIT, GCODE])).await;
    assert!(not_reidentified(&ev), "{ev:?}");
    assert!(f.moonraker.gcodes().is_empty());
}

#[tokio::test]
async fn a_probe_without_identifying_facts_does_not_reidentify_the_printer() {
    let update_status = r#"{ "type": "probe", "moonraker": "update_status" }"#;
    let (ev, f) = k1c_after_commit(steps(&[COMMIT, WAIT, update_status, GCODE])).await;
    assert!(not_reidentified(&ev), "{ev:?}");
    assert!(f.moonraker.gcodes().is_empty());
}

#[tokio::test]
async fn a_probe_that_finds_only_part_of_a_rule_does_not_reidentify_the_printer() {
    // The objects match, but the CPU half of the rule has only its pre-commit value.
    let objects = r#"{ "type": "probe", "moonraker": "objects_list" }"#;
    let (ev, f) = k1c_after_commit(steps(&[COMMIT, WAIT, objects, GCODE])).await;
    assert!(not_reidentified(&ev), "{ev:?}");
    assert!(f.moonraker.gcodes().is_empty());
}

#[tokio::test]
async fn fresh_probes_that_identify_the_printer_let_the_next_step_act() {
    let system = r#"{ "type": "probe", "moonraker": "system_info" }"#;
    let objects = r#"{ "type": "probe", "moonraker": "objects_list" }"#;
    let (ev, f) = k1c_after_commit(steps(&[COMMIT, WAIT, system, objects, GCODE])).await;
    assert!(matches!(ev, Event::Done), "{ev:?}");
    assert_eq!(f.moonraker.gcodes().len(), 1);
}

#[tokio::test]
async fn a_wait_after_the_probes_makes_their_facts_stale_again() {
    let system = r#"{ "type": "probe", "moonraker": "system_info" }"#;
    let objects = r#"{ "type": "probe", "moonraker": "objects_list" }"#;
    let (ev, f) = k1c_after_commit(steps(&[COMMIT, system, objects, WAIT, GCODE])).await;
    assert!(not_reidentified(&ev), "{ev:?}");
    assert!(f.moonraker.gcodes().is_empty());
}

#[tokio::test]
async fn the_committing_step_acts_on_the_identification_made_before_it() {
    let f = Fakes::new();
    f.moonraker.set_json(
        ADDR,
        "/printer/objects/query?print_stats",
        json!({"status": {"print_stats": {"state": "standby"}}}),
    );
    let m = k1c_and_ad5m(json!([
        { "type": "moonraker_gcode", "script": "DISPLAY_OFF HELIX=1", "commits": true }
    ]));
    let state = RunState::new("run1", "k1c", "r", Host::new(ADDR), k1c_facts());
    let mut r = Runner::new(f.env(), m, state);
    assert!(matches!(settle(&mut r, None).await, Event::Done));
    assert_eq!(f.moonraker.gcodes().len(), 1);
}

async fn screen_switch_unanswered(error: TransportError, uptime: f64) -> Event {
    let f = Fakes::new();
    f.moonraker.set_json(
        ADDR,
        "/printer/objects/query?print_stats",
        json!({"status": {"print_stats": {"state": "standby"}}}),
    );
    f.moonraker
        .no_answer_to_gcode("DISPLAY_OFF HELIX=1", error, uptime);
    let m = manifest(steps(&[GCODE]));
    let mut r = Runner::new(f.env(), m, state("run1", json!({})));
    let ev = settle(&mut r, None).await;
    assert_eq!(f.moonraker.gcodes().len(), 1);
    ev
}

#[tokio::test]
async fn an_unanswered_command_ran_when_the_printer_has_restarted_since() {
    for error in [
        TransportError::Timeout,
        TransportError::Protocol("connection closed".into()),
        TransportError::Http(503),
    ] {
        let ev = screen_switch_unanswered(error.clone(), 1.0).await;
        assert!(matches!(ev, Event::Done), "{error}: {ev:?}");
    }
}

#[tokio::test]
async fn an_unanswered_command_fails_when_the_printer_has_been_on_all_along() {
    let ev = screen_switch_unanswered(TransportError::Timeout, 4.0 * 86400.0).await;
    assert!(matches!(&ev, Event::Failed { .. }), "{ev:?}");
}

/// A printer with an install, an update and a separate restore recipe, each a probe of
/// `probe_fact` over SSH, then a committing info naming the recipe.
fn switching_manifest(probe_fact: &str) -> Arc<Manifest> {
    let recipe = |text: &str| {
        json!([
            { "type": "ssh_login", "logins": [{ "user": "root", "password": PASSWORD }] },
            { "type": "probe", "ssh": "probe", "fact": probe_fact },
            { "type": "info", "text": text, "commits": true }
        ])
    };
    let m: Manifest = serde_json::from_value(json!({
        "manifest_version": 1,
        "min_app_version": "0.1.0",
        "printers": [{
            "id": "k1", "name": "Creality K1",
            "identify": [{ "model": "K1" }],
            "recipes": [
                { "when": { "state": "helix" }, "recipe": "update" },
                { "when": { "state": "modded:moonraker" }, "recipe": "install" }
            ],
            "restore": "restore",
            "fallback": { "refuse": true, "doc": PRINTER_DOC }
        }],
        "artifacts": {},
        "recipes": {
            "install": recipe("Install"), "update": recipe("Update"), "restore": recipe("Restore")
        }
    }))
    .unwrap();
    Arc::new(m)
}

fn switching_run(probe_fact: &str, recipe: &str, answer: &str) -> Runner {
    let f = Fakes::new();
    f.ssh.accept(ADDR, "root", PASSWORD);
    f.ssh.on_command("probe", out(answer));
    let facts = json!({ "model": "K1", "has_moonraker": true });
    let state = RunState::new(
        "run1",
        "k1",
        recipe,
        Host::new(ADDR),
        serde_json::from_value(facts).unwrap(),
    );
    Runner::new(f.env(), switching_manifest(probe_fact), state)
        .with_handler("ssh_login", Arc::new(TestLogin))
}

#[tokio::test]
async fn a_restore_that_finds_helixscreen_stays_a_restore() {
    let mut r = switching_run("helix_installed", "restore", "yes\n");
    assert_eq!(info_text(&settle(&mut r, None).await), "Restore");
    assert_eq!(r.state().recipe_id, "restore");
}

#[tokio::test]
async fn a_probe_that_leaves_the_printer_no_recipe_refuses_before_the_commit() {
    let mut r = switching_run("has_moonraker", "install", "no\n");
    match settle(&mut r, None).await {
        Event::Refused { doc, reason, .. } => {
            assert_eq!(doc, PRINTER_DOC);
            assert!(reason.starts_with("the installer can"), "{reason}");
        }
        e => panic!("expected a refusal, got {e:?}"),
    }
    assert!(!r.state().committed);
}

/// A K1C run past its commit whose `moonraker_gcode` (a `Flaky` handler) failed once after the
/// fresh probes identified the printer.
async fn k1c_gcode_failed(f: &Fakes, flaky: Arc<Flaky>) -> Runner {
    answer_as(f, "k1c");
    f.moonraker
        .set_printer_info(ADDR, json!({ "state": "ready" }));
    let system = r#"{ "type": "probe", "moonraker": "system_info" }"#;
    let objects = r#"{ "type": "probe", "moonraker": "objects_list" }"#;
    let m = k1c_and_ad5m(steps(&[COMMIT, WAIT, system, objects, GCODE]));
    let state = RunState::new("run1", "k1c", "r", Host::new(ADDR), k1c_facts());
    let mut r = Runner::new(f.env(), m, state).with_handler("moonraker_gcode", flaky.clone());
    assert!(matches!(
        r.advance(None).await,
        Event::NeedInput(Prompt::Info { .. })
    ));
    let ev = settle(&mut r, Some(Input::Next)).await;
    assert!(
        matches!(
            ev,
            Event::Failed {
                committed: true,
                step: 4,
                ..
            }
        ),
        "{ev:?}"
    );
    assert_eq!(flaky.runs(), 1);
    r
}

/// Retries the failed step, answering the "run it again?" question with yes.
async fn retry(r: &mut Runner) -> Event {
    let ev = settle(r, None).await;
    assert!(is_rerun_question(&ev), "{ev:?}");
    settle(r, Some(Input::Choice("retry".into()))).await
}

#[tokio::test]
async fn retrying_an_acting_step_probes_the_printer_again_and_stops_on_another_one() {
    let f = Fakes::new();
    let flaky = Flaky::new(1);
    let mut r = k1c_gcode_failed(&f, flaky.clone()).await;
    answer_as(&f, "ad5m");
    match retry(&mut r).await {
        Event::Failed {
            committed: true,
            reason,
            ..
        } => assert!(reason.contains("not the printer"), "{reason}"),
        e => panic!("expected a committed failure, got {e:?}"),
    }
    assert_eq!(flaky.runs(), 1, "nothing more was sent");
}

#[tokio::test]
async fn retrying_an_acting_step_on_the_same_printer_reprobes_then_runs_it() {
    let f = Fakes::new();
    let flaky = Flaky::new(1);
    let mut r = k1c_gcode_failed(&f, flaky.clone()).await;
    assert!(matches!(retry(&mut r).await, Event::Done));
    assert_eq!(flaky.runs(), 2);
    assert_eq!(r.state().step_index, 5);
}

#[tokio::test]
async fn a_reopened_run_probes_the_printer_again_before_it_acts() {
    let f = Fakes::new();
    let flaky = Flaky::new(1);
    let r = k1c_gcode_failed(&f, flaky.clone()).await;
    let dir = tempfile::tempdir().unwrap();
    r.save(dir.path()).unwrap();
    let m = r.manifest().clone();
    drop(r);

    answer_as(&f, "ad5m");
    let mut r = Runner::new(
        f.env(),
        Arc::new(m),
        Runner::load(dir.path(), "run1").unwrap(),
    )
    .with_handler("moonraker_gcode", flaky.clone());
    match retry(&mut r).await {
        Event::Failed {
            committed: true,
            reason,
            ..
        } => assert!(reason.contains("not the printer"), "{reason}"),
        e => panic!("expected a committed failure, got {e:?}"),
    }
    assert_eq!(flaky.runs(), 1, "nothing more was sent");
}

/// A power cycle the user is asked for, then the wait for the printer to come back from it.
fn power_cycle_steps() -> Arc<Manifest> {
    manifest(json!([
        { "type": "user_action", "text": "Turn the printer off and on again." },
        { "type": "wait_for", "target": "klipper_restart", "timeout_s": 900, "message": "Waiting" }
    ]))
}

#[tokio::test]
async fn a_power_cycle_done_before_the_user_presses_counts_from_when_it_was_asked_for() {
    let f = Fakes::new();
    f.moonraker
        .set_printer_info(ADDR, json!({ "state": "ready" }));
    f.moonraker
        .set_proc_stats(ADDR, json!({ "system_uptime": 4.0 * 86400.0 }));
    let mut r = Runner::new(f.env(), power_cycle_steps(), state("run1", json!({})));
    assert!(matches!(
        settle(&mut r, None).await,
        Event::NeedInput(Prompt::UserAction { .. })
    ));
    // The user switches off and on and presses only once the printer is fully back: it has
    // been up 20 seconds, 60 seconds after the prompt appeared.
    f.clock.sleep(Duration::from_secs(60)).await;
    f.moonraker
        .set_proc_stats(ADDR, json!({ "system_uptime": 20.0 }));
    let start = f.clock.now();
    assert!(matches!(
        settle(&mut r, Some(Input::Next)).await,
        Event::Done
    ));
    let waited = f.clock.now().duration_since(start).unwrap();
    assert!(waited < Duration::from_secs(10), "{waited:?}");
}

#[tokio::test]
async fn pressing_on_without_a_power_cycle_does_not_pass() {
    let f = Fakes::new();
    f.moonraker
        .set_printer_info(ADDR, json!({ "state": "ready" }));
    f.moonraker
        .set_proc_stats(ADDR, json!({ "system_uptime": 4.0 * 86400.0 }));
    let mut r = Runner::new(f.env(), power_cycle_steps(), state("run1", json!({})));
    let _ = settle(&mut r, None).await;
    match settle(&mut r, Some(Input::Next)).await {
        Event::Failed { reason, .. } => assert!(reason.contains("did not restart"), "{reason}"),
        e => panic!("{e:?}"),
    }
}

#[tokio::test]
async fn klipper_stuck_in_an_error_ends_the_wait_early_with_its_message() {
    let f = Fakes::new();
    f.moonraker.set_printer_info(
        ADDR,
        json!({ "state": "error", "state_message": "MCU Protocol error, older firmware on the MCU" }),
    );
    f.moonraker
        .set_proc_stats(ADDR, json!({ "system_uptime": 20.0 }));
    let mut r = Runner::new(f.env(), power_cycle_steps(), state("run1", json!({})));
    let _ = settle(&mut r, None).await;
    let start = f.clock.now();
    match settle(&mut r, Some(Input::Next)).await {
        Event::Failed { reason, .. } => {
            assert!(reason.contains("MCU Protocol error"), "{reason}")
        }
        e => panic!("{e:?}"),
    }
    let waited = f.clock.now().duration_since(start).unwrap();
    assert!(
        waited >= Duration::from_secs(60) && waited < Duration::from_secs(400),
        "{waited:?}"
    );
}

#[tokio::test]
async fn klipper_in_an_error_only_for_a_moment_is_waited_out() {
    let f = Fakes::new();
    let mut answers = vec![Some(json!({ "state": "error", "state_message": "starting" })); 10];
    answers.push(Some(json!({ "state": "ready" })));
    f.moonraker.script_printer_info(ADDR, answers);
    f.moonraker
        .set_proc_stats(ADDR, json!({ "system_uptime": 20.0 }));
    let mut r = Runner::new(f.env(), power_cycle_steps(), state("run1", json!({})));
    let _ = settle(&mut r, None).await;
    assert!(matches!(
        settle(&mut r, Some(Input::Next)).await,
        Event::Done
    ));
}

#[tokio::test]
async fn a_self_committing_step_that_stopped_before_its_commit_is_not_called_maybe_run() {
    // A helix_install whose release list cannot be read stops before it commits.
    let f = Fakes::new();
    let m = manifest(json!([
        { "type": "ssh_login", "logins": [{ "user": "root", "password": "pw" }] },
        { "type": "helix_install", "platform": "pi", "commits": true }
    ]));
    f.ssh.accept(ADDR, "root", "pw");
    f.ssh.on_command("id -u", out("0\n"));
    let mut r = Runner::new(f.env(), m.clone(), state("run1", json!({})));
    match settle(&mut r, None).await {
        Event::Failed {
            committed: false,
            step: 1,
            ..
        } => {}
        e => panic!("{e:?}"),
    }
    // Reopened from its saved state, as after the app closed.
    let mut r = Runner::new(f.env(), m, r.state().clone());
    match settle(&mut r, None).await {
        Event::Failed {
            committed: false,
            step: 1,
            ..
        } => {}
        e => panic!("a retry should run the step again, not ask: {e:?}"),
    }
}

// ---------------------------------------------------------------- busy view

fn busy_of(ev: &Event) -> &helix_installer_core::busy::Busy {
    match ev {
        Event::Progress { busy: Some(b), .. } => b,
        e => panic!("expected Progress with a busy view, got {e:?}"),
    }
}

fn current_stage(b: &helix_installer_core::busy::Busy) -> helix_installer_core::busy::StageKind {
    use helix_installer_core::busy::StageState;
    let current: Vec<_> = b
        .stages
        .iter()
        .filter(|s| s.state == StageState::Current)
        .collect();
    assert_eq!(current.len(), 1, "{b:?}");
    current[0].kind
}

const WAIT_BACK: &str = "Waiting for the printer to come back";

fn wait_back() -> Value {
    json!({ "type": "wait_for", "target": "moonraker", "timeout_s": 600, "expected_s": 70,
            "message": WAIT_BACK })
}

fn signed_in(f: &Fakes, steps: Value, st: RunState) -> Runner {
    Runner::new(f.env(), manifest(steps), st).with_handler("ssh_login", Arc::new(TestLogin))
}

#[tokio::test]
async fn a_wait_shows_its_stage_with_the_stages_before_it_done_and_its_usual_time() {
    use helix_installer_core::busy::{StageKind, StageState};
    let f = Fakes::new();
    let steps = json!([{ "type": "ssh_login", "logins": [] }, wait_back()]);
    let mut r = signed_in(&f, steps, state("run1", json!({})));
    let ev = r.advance(None).await;
    let b = busy_of(&ev);
    assert_eq!(current_stage(b), StageKind::Wait);
    assert_eq!(b.stages[0].kind, StageKind::Connect);
    assert_eq!(b.stages[0].state, StageState::Done);
    assert_eq!(b.doing, None, "the heading is the stage's own name");
    assert_eq!(
        b.why.as_deref(),
        Some(WAIT_BACK),
        "the recipe's words go under it"
    );
    assert_eq!(b.usually_s, Some(70));
    assert_eq!(b.amount, None, "a wait has nothing to measure");
    let now = f
        .clock
        .now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs();
    assert_eq!(b.since_unix, now);
}

#[tokio::test]
async fn a_reopened_run_keeps_counting_from_when_its_stage_began() {
    let f = Fakes::new();
    let steps = json!([{ "type": "ssh_login", "logins": [] }, wait_back()]);
    let mut r = signed_in(&f, steps.clone(), state("run1", json!({})));
    let began = busy_of(&r.advance(None).await).since_unix;

    f.clock.sleep(Duration::from_secs(30)).await;
    let saved: RunState = serde_json::from_str(&serde_json::to_string(r.state()).unwrap()).unwrap();
    let mut reopened = signed_in(&f, steps, saved);
    let ev = reopened.advance(None).await;
    assert_eq!(busy_of(&ev).since_unix, began);
}

#[tokio::test]
async fn a_labelled_command_says_what_it_does_in_the_stage_after_it() {
    use helix_installer_core::busy::StageKind;
    let f = Fakes::new();
    let steps = json!([
        { "type": "ssh_login", "logins": [] },
        { "type": "ssh_run", "command": "reboot", "timeout_s": 30, "label": "Restarting the printer" },
        wait_back()
    ]);
    let mut r = signed_in(&f, steps, state("run1", json!({})));
    let ev = r.advance(None).await;
    let b = busy_of(&ev);
    assert_eq!(current_stage(b), StageKind::Wait, "{b:?}");
    assert_eq!(b.doing.as_deref(), Some("Restarting the printer"));
    assert_eq!(
        b.usually_s, None,
        "the wait's usual time is not the command's"
    );
}

/// A run on `recipe` of `switching_manifest("helix_installed")` whose discovery saw HelixScreen
/// in Moonraker's service list, and whose SSH probe answers `answer`.
fn listed_as_installed_run(recipe: &str, answer: &str) -> Runner {
    let f = Fakes::new();
    f.ssh.accept(ADDR, "root", PASSWORD);
    f.ssh.on_command("probe", out(answer));
    let facts = json!({
        "model": "K1",
        "has_moonraker": true,
        "helix_installed": true,
        "services": ["klipper", "moonraker", "helixscreen"]
    });
    let state = RunState::new(
        "run1",
        "k1",
        recipe,
        Host::new(ADDR),
        serde_json::from_value(facts).unwrap(),
    );
    Runner::new(f.env(), switching_manifest("helix_installed"), state)
        .with_handler("ssh_login", Arc::new(TestLogin))
}

#[tokio::test]
async fn a_probe_that_cannot_find_a_listed_install_refuses_without_claiming_it_is_missing() {
    let mut r = listed_as_installed_run("update", "no\n");
    match settle(&mut r, None).await {
        Event::Refused { doc, reason, .. } => {
            assert_eq!(doc, PRINTER_DOC);
            assert!(
                reason.contains("reported HelixScreen as installed when it was found")
                    && reason.contains("Creality K1"),
                "{reason}"
            );
            assert!(!reason.contains("not installed"), "{reason}");
        }
        e => panic!("expected a refusal, got {e:?}"),
    }
    assert_eq!(
        r.state().recipe_id,
        "update",
        "no switch to the install recipe"
    );
    assert!(!r.state().committed);
    let log = &r.state().log;
    assert!(
        log.iter().any(|e| e.text.contains("service list")
            && e.text.contains("probe")
            && e.text.contains("true")
            && e.text.contains("false")),
        "{log:?}"
    );
}

#[tokio::test]
async fn a_probe_that_finds_a_listed_install_goes_on() {
    let mut r = listed_as_installed_run("update", "yes\n");
    assert_eq!(info_text(&settle(&mut r, None).await), "Update");
}

#[tokio::test]
async fn a_restore_of_a_listed_install_is_not_held_to_the_probe() {
    let mut r = listed_as_installed_run("restore", "no\n");
    assert_eq!(info_text(&settle(&mut r, None).await), "Restore");
}
