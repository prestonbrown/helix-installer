// SPDX-License-Identifier: GPL-3.0-or-later

use helix_installer_core::lint::{behavior_sha256, lint, lint_for_signing, lint_with, LintError};
use helix_installer_core::manifest::{Manifest, VerifiedRun};
use serde_json::{json, Value};
use std::process::Command;

fn base() -> Value {
    json!({
        "manifest_version": 1,
        "min_app_version": "0.1.0",
        "artifacts": {
            "fw": {"url": "https://example.org/fw.bin", "sha256": "a".repeat(64)}
        },
        "printers": [{
            "id": "p1", "name": "Printer One", "photo": "p1.png",
            "identify": [{"model": "p1"}],
            "recipes": [{"when": {"state": "stock"}, "recipe": "install"}],
            "restore": "restore",
            "fallback": {"refuse": true, "doc": "https://helixscreen.org/guide/supported-printers/"},
            "verified": {"by": "me", "date": "2026-10-01", "firmware": "1.0"}
        }],
        "recipes": {
            "install": [
                {"type": "info", "text": "hi", "image": "step.png"},
                {"type": "download", "artifact": "fw"},
                {"type": "helix_install", "platform": "armv7", "commits": true},
                {"type": "wait_for", "target": "helix_service", "timeout_s": 300, "message": "m"}
            ],
            "restore": [{"type": "ssh_run", "command": "true", "timeout_s": 5, "commits": true}]
        }
    })
}

fn assets() -> tempfile::TempDir {
    let d = tempfile::tempdir().unwrap();
    for f in ["p1.png", "step.png"] {
        std::fs::write(d.path().join(f), b"x").unwrap();
    }
    d
}

/// Parses `v`, giving each verified printer without runs one run per recipe it offers, at the
/// recipe's current digest, so a test changes only what it is about.
fn parse(v: Value) -> Manifest {
    let mut m: Manifest = serde_json::from_value(v).unwrap();
    let recipes = m.recipes.clone();
    for p in &mut m.printers {
        let choices: Vec<String> = p.recipes.iter().map(|c| c.recipe.clone()).collect();
        if let Some(verified) = p.verified.as_mut().filter(|v| v.runs.is_empty()) {
            for r in choices {
                if verified.runs.iter().any(|run| run.recipe == r) {
                    continue;
                }
                let digest = recipes
                    .get(&r)
                    .map(|s| behavior_sha256(s))
                    .unwrap_or_default();
                verified.runs.push(VerifiedRun {
                    date: "2026-10-01".into(),
                    printer: "Printer One".into(),
                    firmware: "1.0".into(),
                    helixscreen: "v1.1.0".into(),
                    recipe: r,
                    behavior_sha256: digest,
                });
            }
        }
    }
    m
}

fn run(v: Value, allow_unverified: bool) -> Vec<LintError> {
    lint_with(&parse(v), assets().path(), allow_unverified)
}

fn only(v: Value, needle: &str) {
    let errs = run(v, false);
    assert_eq!(errs.len(), 1, "{errs:?}");
    assert!(errs[0].message.contains(needle), "{errs:?}");
}

#[test]
fn valid_manifest_is_clean() {
    assert_eq!(lint(&parse(base()), assets().path()), vec![]);
}

#[test]
fn bad_sha_and_url() {
    let mut v = base();
    v["artifacts"]["fw"]["sha256"] = json!("abc");
    only(v, "lowercase hex");
    let mut v = base();
    v["artifacts"]["fw"]["sha256"] = json!("A".repeat(64));
    only(v, "lowercase hex");
    let mut v = base();
    v["artifacts"]["fw"]["sha256"] = json!("g".repeat(64));
    only(v, "lowercase hex");
    let mut v = base();
    v["artifacts"]["fw"]["url"] = json!("http://example.org/fw.bin");
    only(v, "https");
}

#[test]
fn fallback_must_refuse_with_doc() {
    let mut v = base();
    v["printers"][0]["fallback"]["refuse"] = json!(false);
    only(v, "refuse");
    let mut v = base();
    v["printers"][0]["fallback"]["doc"] = json!("");
    only(v, "doc");
}

#[test]
fn unknown_restore_and_recipe() {
    let mut v = base();
    v["printers"][0]["restore"] = json!("nope");
    v["recipes"]["restore"] = json!([
        {"type": "helix_install", "platform": "armv7", "commits": true},
        helix_running()
    ]);
    only(v, "restore");
    let mut v = base();
    v["printers"][0]["recipes"][0]["recipe"] = json!("nope");
    only(v, "unknown recipe");
}

#[test]
fn unknown_artifact() {
    let mut v = base();
    v["recipes"]["install"][1]["artifact"] = json!("nope");
    only(v, "unknown artifact");
}

#[test]
fn missing_images() {
    let mut v = base();
    v["printers"][0]["photo"] = json!("missing.png");
    only(v, "missing.png");
    let mut v = base();
    v["recipes"]["install"][0]["image"] = json!("../etc/passwd");
    only(v, "relative");
}

#[test]
fn terminal_step_rule() {
    let mut v = base();
    v["recipes"]["install"] = json!([{"type": "info", "text": "x"}]);
    only(v, "helix_service");
    // SshRun is only a legal ending for a restore recipe.
    let mut v = base();
    v["recipes"]["install"] =
        json!([{"type": "ssh_run", "command": "true", "timeout_s": 5, "commits": true}]);
    only(v, "helix_service");
    let mut v = base();
    v["recipes"]["install"] =
        json!([{"type": "wait_for", "target": "moonraker", "timeout_s": 5, "message": "m"}]);
    only(v, "helix_service");
    let mut v = base();
    v["recipes"]["install"] =
        json!([{"type": "wait_for", "target": "helix_service", "timeout_s": 5, "message": "m"}]);
    assert_eq!(run(v, false), vec![]);
}

#[test]
fn at_most_one_commit_step() {
    let mut v = base();
    v["recipes"]["install"][1]["commits"] = json!(true);
    let errs = run(v, false);
    assert!(
        errs.iter()
            .any(|e| e.message.contains("more than one step has commits")),
        "{errs:?}"
    );
}

#[test]
fn empty_when_is_an_error() {
    let mut v = base();
    v["printers"][0]["recipes"][0]["when"] = json!({});
    only(v, "empty when");
}

#[test]
fn overlapping_ranges_are_flagged() {
    let mut v = base();
    v["printers"][0]["recipes"] = json!([
        {"when": {"fw_version": ">=1.0 <=2.0"}, "recipe": "install"},
        {"when": {"fw_version": ">=1.5"}, "recipe": "restore"}
    ]);
    only(v, "same facts");
}

#[test]
fn disjoint_choices_pass() {
    let mut v = base();
    v["printers"][0]["recipes"] = json!([
        {"when": {"fw_version": "<1.5"}, "recipe": "install"},
        {"when": {"fw_version": ">=1.5"}, "recipe": "restore"}
    ]);
    assert_eq!(run(v, false), vec![]);
    let mut v = base();
    v["printers"][0]["recipes"] = json!([
        {"when": {"state": "stock"}, "recipe": "install"},
        {"when": {"state": "helix"}, "recipe": "restore"}
    ]);
    assert_eq!(run(v, false), vec![]);
}

#[test]
fn unverified_printer_needs_the_flag() {
    let mut v = base();
    v["printers"][0].as_object_mut().unwrap().remove("verified");
    only(v.clone(), "verified");
    assert_eq!(run(v, true), vec![]);
}

#[test]
fn restore_recipe_may_end_in_gcode() {
    let mut v = base();
    v["recipes"]["restore"] =
        json!([{"type": "moonraker_gcode", "script": "FIRMWARE_RESTART", "commits": true}]);
    assert_eq!(run(v, false), vec![]);
}

#[test]
fn binary_prints_errors_and_exits_nonzero() {
    let dir = assets();
    let mut v = base();
    v["artifacts"]["fw"]["sha256"] = json!("abc");
    let path = dir.path().join("m.json");
    std::fs::write(&path, v.to_string()).unwrap();
    let bin = env!("CARGO_BIN_EXE_manifest-lint");
    let out = Command::new(bin)
        .arg(&path)
        .arg(dir.path())
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(1));
    let stdout = String::from_utf8(out.stdout).unwrap();
    assert!(stdout.starts_with("fw: "), "{stdout}");

    let pinned = with_run(base(), "install", &install_digest(&base()));
    std::fs::write(&path, pinned.to_string()).unwrap();
    let out = Command::new(bin)
        .arg(&path)
        .arg(dir.path())
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(0));
}

fn install_with(step: Value) -> Value {
    let mut v = base();
    v["recipes"]["install"] = json!([step, {"type": "helix_install", "platform": "armv7", "commits": true}, helix_running()]);
    v
}

fn helix_running() -> Value {
    json!({"type": "wait_for", "target": "helix_service", "timeout_s": 300, "message": "m"})
}

#[test]
fn write_stick_artifact_refs() {
    only(
        install_with(json!({"type": "write_stick", "artifacts": ["nope"]})),
        "unknown artifact",
    );
    only(
        install_with(
            json!({"type": "write_stick", "artifacts": ["fw"], "rename": {"nope": "x.bin"}}),
        ),
        "unknown artifact",
    );
    assert_eq!(
        run(
            install_with(
                json!({"type": "write_stick", "artifacts": ["fw"], "rename": {"fw": "x.bin"}})
            ),
            false
        ),
        vec![]
    );
}

#[test]
fn step_images_must_exist() {
    only(
        install_with(json!({"type": "user_action", "text": "t", "image": "gone.png"})),
        "gone.png",
    );
    only(
        install_with(json!({"type": "info", "text": "t", "image": "gone.png"})),
        "gone.png",
    );
    only(
        install_with(json!({"type": "ask", "fact": "f", "question": "q",
            "choices": [{"value": "a", "label": "A", "image": "gone.png"}]})),
        "gone.png",
    );
    only(
        install_with(json!({"type": "info", "text": "t", "image": "/etc/passwd"})),
        "relative",
    );
}

#[test]
fn empty_recipe_is_an_error() {
    let mut v = base();
    v["recipes"]["install"] = json!([]);
    only(v, "no steps");
}

#[test]
fn an_install_or_update_must_end_by_seeing_helixscreen_run() {
    for last in [
        json!({"type": "helix_install", "platform": "armv7", "commits": true}),
        json!({"type": "moonraker_update", "name": "helixscreen", "commits": true}),
        json!({"type": "require", "fact": "fw_version", "range": ">=1.0", "doc": "https://x"}),
        json!({"type": "wait_for", "target": "klipper_restart", "timeout_s": 5, "message": "m"}),
    ] {
        let mut v = base();
        v["recipes"]["install"] = json!([last.clone()]);
        let errs = run(v, false);
        assert_eq!(errs.len(), 1, "{last}: {errs:?}");
        assert!(
            errs[0].message.contains("HelixScreen") && errs[0].message.contains("helix_service"),
            "{errs:?}"
        );
    }
    let mut v = base();
    v["recipes"]["install"] = json!([
        {"type": "moonraker_update", "name": "helixscreen", "commits": true},
        helix_running()
    ]);
    assert_eq!(run(v, false), vec![]);
}

#[test]
fn a_restore_may_end_waiting_for_the_printer_to_restart_and_an_install_may_not() {
    let restart = json!([
        {"type": "ssh_run", "command": "reboot", "timeout_s": 5, "commits": true},
        {"type": "wait_for", "target": "klipper_restart", "timeout_s": 600, "message": "m"}
    ]);
    let mut v = base();
    v["recipes"]["restore"] = restart.clone();
    assert_eq!(run(v, false), vec![]);
    let mut v = base();
    v["recipes"]["install"] = restart;
    only(v, "helix_service");
}

#[test]
fn a_restore_may_end_with_the_uninstall_itself() {
    let mut v = base();
    v["recipes"]["restore"] = json!([
        {"type": "helix_install", "platform": "armv7", "uninstall": true, "commits": true}
    ]);
    assert_eq!(run(v, false), vec![]);
}

#[test]
fn malformed_probe_step() {
    only(
        install_with(json!({"type": "probe", "ssh": "uname"})),
        "probe needs exactly one",
    );
}

#[test]
fn contains_conditions_on_one_key_overlap() {
    let mut v = base();
    v["printers"][0]["recipes"] = json!([
        {"when": {"modules": {"contains": "a"}}, "recipe": "install"},
        {"when": {"modules": {"contains": "b"}}, "recipe": "restore"}
    ]);
    only(v, "same facts");
}

#[test]
fn prefix_and_not_conditions_overlap_only_when_one_fact_can_satisfy_both() {
    let pair = |a: Value, b: Value| {
        let mut v = base();
        v["printers"][0]["recipes"] = json!([
            {"when": {"os": a}, "recipe": "install"},
            {"when": {"os": b}, "recipe": "restore"}
        ]);
        run(v, false)
    };
    let p = |s: &str| json!({"prefix": s});
    let n = |s: &str| json!({"not": s});
    let overlap = |errs: Vec<LintError>| errs.iter().any(|e| e.message.contains("same facts"));
    assert!(overlap(pair(p("Debian"), json!("Debian 13"))));
    assert!(!overlap(pair(p("Debian"), json!("Armbian 26"))));
    assert!(overlap(pair(p("Debian"), p("Debian GNU"))));
    assert!(!overlap(pair(p("Debian"), p("Armbian"))));
    assert!(overlap(pair(n("x"), json!("y"))));
    assert!(!overlap(pair(n("x"), json!("x"))));
    assert!(overlap(pair(n("x"), p("Debian"))));
    assert!(
        overlap(pair(n("Debian"), p("Debian"))),
        "Debian 13 satisfies both"
    );
    let np = |s: &str| json!({"not_prefix": s});
    assert!(!overlap(pair(np("Buildroot"), p("Buildroot"))));
    assert!(!overlap(pair(np("Buildroot"), p("Buildroot 2026"))));
    assert!(overlap(pair(np("Buildroot 2026"), p("Buildroot"))));
    assert!(overlap(pair(np("Buildroot"), p("OpenWrt"))));
    assert!(!overlap(pair(np("Buildroot"), json!("Buildroot 2026.02"))));
    assert!(overlap(pair(np("Buildroot"), json!("OpenWrt 21.02"))));
    assert!(overlap(pair(np("Buildroot"), np("OpenWrt"))));
}

#[test]
fn a_require_without_range_or_equals_is_flagged() {
    let v = install(json!([{"type": "require", "fact": "f", "doc": "https://x"}]));
    let errs = run(v, false);
    assert!(
        errs.iter()
            .any(|e| e.message.contains("exactly one of range and equals")),
        "{errs:?}"
    );
}

#[test]
fn a_refused_printer_needs_no_recipes_restore_or_verified_record() {
    let mut v = base();
    v["printers"].as_array_mut().unwrap().push(json!({
        "id": "u1", "name": "Snapmaker U1", "refused": true,
        "identify": [{"klipper_objects": {"contains": "machine_state_manager"}}],
        "recipes": [], "fallback": {"refuse": true, "doc": "https://helixscreen.org/guide/install-u1/"}
    }));
    assert_eq!(run(v.clone(), false), vec![]);
    v["printers"][1]["recipes"] = json!([{"when": {"state": "stock"}, "recipe": "install"}]);
    assert!(run(v, false)
        .iter()
        .any(|e| e.message.contains("refused printer")));
}

#[test]
fn restore_choices_must_name_known_recipes() {
    let mut v = base();
    v["printers"][0]["restore"] = json!([
        {"when": {"os": "a"}, "recipe": "restore"},
        {"when": {"os": "b"}, "recipe": "missing"}
    ]);
    let errs = run(v, false);
    assert_eq!(errs.len(), 1, "{errs:?}");
    assert!(errs[0].message.contains("missing"), "{errs:?}");
}

#[test]
fn a_dry_run_install_changes_nothing_so_the_commit_may_follow_it() {
    let v = install(json!([
        {"type": "helix_install", "platform": "pi", "dry_run": true},
        {"type": "helix_install", "platform": "pi", "commits": true}
    ]));
    assert_eq!(run(v, false), vec![]);
}

#[test]
fn binary_exits_2_on_unparseable_json() {
    let dir = assets();
    let path = dir.path().join("m.json");
    std::fs::write(&path, "not json").unwrap();
    let out = Command::new(env!("CARGO_BIN_EXE_manifest-lint"))
        .arg(&path)
        .arg(dir.path())
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(2));
    assert!(!out.stderr.is_empty());
}

/// An install recipe of `steps`, ending as every install must, by seeing HelixScreen run.
fn install(steps: Value) -> Value {
    let mut v = base();
    let mut steps = steps.as_array().unwrap().clone();
    steps.push(helix_running());
    v["recipes"]["install"] = Value::Array(steps);
    v
}

const HELIX: &str = r#"{"type": "helix_install", "platform": "armv7"}"#;

fn step(json: &str) -> Value {
    serde_json::from_str(json).unwrap()
}

fn committed(json: &str) -> Value {
    let mut s = step(json);
    s["commits"] = json!(true);
    s
}

#[test]
fn a_recipe_that_changes_the_printer_needs_a_commit() {
    only(install(json!([step(HELIX)])), "no step has commits: true");
    for mutating in [
        r#"{"type": "ssh_run", "command": "true", "timeout_s": 5}"#,
        r#"{"type": "moonraker_gcode", "script": "SAVE_CONFIG"}"#,
        r#"{"type": "moonraker_update", "name": "helixscreen"}"#,
    ] {
        only(
            install(json!([step(mutating), committed(HELIX)])),
            "after the first step that changes the printer",
        );
    }
}

#[test]
fn a_restore_recipe_needs_a_commit_too() {
    let mut v = base();
    v["recipes"]["restore"] = json!([{"type": "ssh_run", "command": "true", "timeout_s": 5}]);
    only(v, "no step has commits: true");
}

#[test]
fn a_commit_before_the_first_change_is_accepted() {
    let v = install(json!([
        step(r#"{"type": "helix_install", "platform": "armv7", "check": true}"#),
        committed(r#"{"type": "info", "text": "Do not turn the printer off"}"#),
        step(PROBE),
        step(r#"{"type": "ssh_run", "command": "true", "timeout_s": 5}"#),
        step(HELIX)
    ]));
    assert_eq!(run(v, false), vec![]);
}

#[test]
fn a_recipe_that_changes_nothing_needs_no_commit() {
    let v = install(json!([
        {"type": "download", "artifact": "fw"},
        {"type": "require", "fact": "fw_version", "range": ">=1.0", "doc": "https://x"}
    ]));
    assert_eq!(run(v, false), vec![]);
}

const STICK: &str = r#"{"type": "write_stick", "artifacts": ["fw"]}"#;
const FLASH: &str = r#"{"type": "user_action", "text": "Insert the stick and power on"}"#;
const DONE: &str =
    r#"{"type": "wait_for", "target": "helix_service", "timeout_s": 5, "message": "m"}"#;

#[test]
fn flashing_from_a_stick_commits_at_the_flash_not_after() {
    // Writing the stick leaves the printer alone; the user action after it flashes the printer.
    only(
        install(json!([step(STICK), step(FLASH), step(DONE)])),
        "no step has commits: true",
    );
    only(
        install(json!([step(STICK), step(FLASH), committed(DONE)])),
        "after the first step that changes the printer",
    );
    assert_eq!(
        run(
            install(json!([step(STICK), committed(FLASH), step(DONE)])),
            false
        ),
        vec![]
    );
    assert_eq!(
        run(
            install(json!([committed(STICK), step(FLASH), step(DONE)])),
            false
        ),
        vec![]
    );
}

#[test]
fn a_user_action_before_any_stick_changes_nothing() {
    let v = install(json!([
        step(r#"{"type": "user_action", "text": "Turn the printer on"}"#),
        committed(HELIX)
    ]));
    assert_eq!(run(v, false), vec![]);
}

const PROBE: &str = r#"{"type": "probe", "moonraker": "objects_list"}"#;
const WAIT: &str = r#"{"type": "wait_for", "target": "moonraker", "timeout_s": 5, "message": "m"}"#;
const GCODE: &str = r#"{"type": "moonraker_gcode", "script": "X"}"#;

fn reidentify_errors(steps: Value) -> Vec<String> {
    run(install(steps), false)
        .into_iter()
        .map(|e| e.message)
        .filter(|m| m.contains("re-identif"))
        .collect()
}

#[test]
fn a_step_acting_after_the_commit_needs_a_probe_since_the_commit_or_the_last_wait() {
    // The committing step acts on the identification made before it.
    assert_eq!(
        reidentify_errors(json!([committed(GCODE), step(PROBE), step(HELIX)])),
        Vec::<String>::new()
    );
    let errs = reidentify_errors(json!([committed(GCODE), step(GCODE), step(HELIX)]));
    assert_eq!(errs.len(), 2, "{errs:?}");
    assert!(errs[0].contains("step 1"), "{errs:?}");
    // A wait is a restart: what was probed before it no longer counts.
    let errs = reidentify_errors(json!([
        committed(GCODE),
        step(PROBE),
        step(WAIT),
        step(HELIX)
    ]));
    assert_eq!(errs.len(), 1, "{errs:?}");
    assert!(errs[0].contains("step 3"), "{errs:?}");
    assert_eq!(
        reidentify_errors(json!([
            committed(GCODE),
            step(WAIT),
            step(PROBE),
            step(HELIX)
        ])),
        Vec::<String>::new()
    );
    // Before the commit nothing is stale.
    assert_eq!(
        reidentify_errors(json!([step(WAIT), committed(HELIX)])),
        Vec::<String>::new()
    );
}

#[test]
fn a_manifest_login_carries_no_typed_secret() {
    let mut v = base();
    v["recipes"]["install"] = json!([
        {"type": "ssh_login", "logins": [{"user": "pi", "password": "x", "sudo_password": "y"}]},
        {"type": "helix_install", "platform": "armv7", "commits": true},
        helix_running()
    ]);
    only(v, "sudo_password");
}

fn flash_step(extra: Value) -> Value {
    let mut s = json!({
        "type": "serial_flash", "asset": "panel-{tag}.zip", "chip": "esp32s3", "flash_mb": 16,
        "keep": ["nvs"], "commits": true
    });
    for (k, v) in extra.as_object().unwrap() {
        s[k] = v.clone();
    }
    s
}

fn with_install(steps: Value) -> Value {
    let mut v = base();
    v["recipes"]["install"] = steps;
    v
}

#[test]
fn a_usb_flash_may_end_with_the_flash_or_an_info_after_it() {
    let probe = json!({"type": "probe", "serial": "esp32"});
    let warn = json!({"type": "info", "text": "this removes what is on it"});
    assert_eq!(
        run(
            with_install(json!([probe, warn, flash_step(json!({}))])),
            false
        ),
        vec![]
    );
    let info = json!({"type": "info", "text": "set it up on its screen"});
    assert_eq!(
        run(
            with_install(json!([probe, warn, flash_step(json!({})), info])),
            false
        ),
        vec![]
    );
    // An update never erases, so it needs no warning.
    assert_eq!(
        run(
            with_install(json!([probe, flash_step(json!({"update": true}))])),
            false
        ),
        vec![]
    );
}

#[test]
fn an_info_with_no_flash_before_it_still_does_not_end_an_install() {
    only(
        with_install(json!([{"type": "info", "text": "done?"}])),
        "wait_for helix_service",
    );
}

#[test]
fn a_usb_flash_changes_the_panel_so_it_needs_the_commit() {
    only(
        with_install(json!([flash_step(
            json!({"commits": false, "update": true})
        )])),
        "no step has commits",
    );
}

#[test]
fn a_usb_install_that_may_erase_the_panel_must_say_so_first() {
    only(
        with_install(json!([{"type": "probe", "serial": "esp32"}, flash_step(json!({}))])),
        "erase",
    );
}

#[test]
fn a_usb_flash_needs_a_chip_and_its_flash_size() {
    only(
        with_install(json!([flash_step(json!({"flash_mb": 0, "update": true}))])),
        "chip and a flash_mb",
    );
}

/// An install whose HelixScreen step comes after another step's point of no return.
fn install_after_commit(before: Value) -> Value {
    let mut v = base();
    let mut steps = vec![];
    if !before.is_null() {
        steps.push(before);
    }
    steps.push(json!({"type": "ssh_run", "command": "true", "timeout_s": 5, "commits": true}));
    steps.push(json!({"type": "probe", "moonraker": "objects_list"}));
    steps.push(json!({"type": "helix_install", "platform": "armv7"}));
    steps.push(helix_running());
    v["recipes"]["install"] = json!(steps);
    v
}

#[test]
fn a_helix_install_after_the_commit_needs_its_release_checked_before_it() {
    only(install_after_commit(Value::Null), "release");
    assert_eq!(
        run(
            install_after_commit(
                json!({"type": "helix_install", "platform": "armv7", "check": true})
            ),
            false
        ),
        vec![]
    );
}

#[test]
fn a_release_check_is_neither_an_update_nor_a_dry_run_nor_a_commit() {
    for extra in [
        json!({"update": true}),
        json!({"dry_run": true}),
        json!({"uninstall": true}),
        json!({"commits": true}),
    ] {
        let mut step = json!({"type": "helix_install", "platform": "armv7", "check": true});
        for (k, v) in extra.as_object().unwrap() {
            step[k] = v.clone();
        }
        let errs = run(install_after_commit(step), false);
        assert!(
            errs.iter().any(|e| e.message.contains("check")),
            "{extra}: {errs:?}"
        );
    }
}

#[test]
fn a_published_image_must_not_be_an_empty_placeholder() {
    let d = assets();
    std::fs::write(d.path().join("blank.png"), b"").unwrap();
    let m = parse(install_with(
        json!({"type": "info", "text": "t", "image": "blank.png"}),
    ));
    let errs = lint_with(&m, d.path(), false);
    assert_eq!(errs.len(), 1, "{errs:?}");
    assert!(errs[0].message.contains("blank.png"), "{errs:?}");
    assert!(errs[0].message.contains("empty"), "{errs:?}");
    // Staging keeps placeholders until the pictures are drawn.
    assert_eq!(lint_with(&m, d.path(), true), vec![]);

    let mut v = base();
    v["printers"][0]["photo"] = json!("blank.png");
    let m = parse(v);
    assert_eq!(lint_with(&m, d.path(), false).len(), 1);
}

fn install_digest(v: &Value) -> String {
    behavior_sha256(&serde_json::from_value::<Vec<_>>(v["recipes"]["install"].clone()).unwrap())
}

fn with_run(mut v: Value, recipe: &str, digest: &str) -> Value {
    v["printers"][0]["verified"]["runs"] = json!([{
        "date": "2026-10-19", "printer": "K1C", "firmware": "1.3.3.46",
        "helixscreen": "v1.1.0-beta.9 -> v1.1.0-beta.10", "recipe": recipe,
        "behavior_sha256": digest
    }]);
    v
}

#[test]
fn a_verified_run_names_a_recipe_the_printer_offers() {
    let v = base();
    let digest = install_digest(&v);
    let m = parse(with_run(v.clone(), "install", &digest));
    assert_eq!(lint(&m, assets().path()), vec![]);
    assert_eq!(
        m.printers[0].verified.as_ref().unwrap().runs[0].printer,
        "K1C"
    );
    let m = parse(with_run(v, "restore", &digest));
    let errs = lint(&m, assets().path());
    assert!(
        errs.iter().any(|e| e.message.contains("\"restore\"")),
        "{errs:?}"
    );
}

#[test]
fn a_published_recipe_changed_since_its_verified_run_fails_the_lint() {
    let v = base();
    let ran = install_digest(&v);
    let mut changed = with_run(v, "install", &ran);
    changed["recipes"]["install"][3]["timeout_s"] = json!(60);
    let errs = lint(&parse(changed.clone()), assets().path());
    assert_eq!(errs.len(), 1, "{errs:?}");
    assert!(errs[0].message.contains("install"), "{errs:?}");
    assert!(
        errs[0].message.contains(&install_digest(&changed)),
        "{errs:?}"
    );
    // Staging is not held to hardware runs.
    assert_eq!(lint_with(&parse(changed), assets().path(), true), vec![]);
}

#[test]
fn a_printer_whose_recipe_has_no_run_at_all_fails_the_lint() {
    let v = base();
    let digest = install_digest(&v);
    let mut v = with_run(v, "install", &digest);
    v["printers"][0]["recipes"]
        .as_array_mut()
        .unwrap()
        .push(json!({"when": {"state": "helix"}, "recipe": "restore"}));
    let errs = lint(&parse(v), assets().path());
    assert!(
        errs.iter()
            .any(|e| e.message.contains("\"restore\"") && e.message.contains("no verified run")),
        "{errs:?}"
    );
}

#[test]
fn a_recipe_awaiting_its_rerun_passes_ci_but_blocks_signing() {
    let v = base();
    let ran = install_digest(&v);
    let mut v = with_run(v, "install", &ran);
    v["recipes"]["install"][3]["timeout_s"] = json!(60);
    v["printers"][0]["verified"]["awaiting_rerun"] = json!(["install"]);
    let m = parse(v.clone());
    assert_eq!(lint(&m, assets().path()), vec![]);
    let errs = lint_for_signing(&m, assets().path());
    assert_eq!(errs.len(), 1, "{errs:?}");
    assert!(errs[0].message.contains("awaiting"), "{errs:?}");

    // A marker on a recipe whose current digest has a run is stale.
    let mut stale = with_run(base(), "install", &ran);
    stale["printers"][0]["verified"]["awaiting_rerun"] = json!(["install"]);
    let errs = lint(&parse(stale), assets().path());
    assert_eq!(errs.len(), 1, "{errs:?}");
    assert!(errs[0].message.contains("awaiting"), "{errs:?}");
}

#[test]
fn the_binary_prints_recipe_digests_and_lints_for_signing() {
    let dir = assets();
    let v = base();
    let digest = install_digest(&v);
    let mut v = with_run(v, "install", &digest);
    v["recipes"]["install"][3]["timeout_s"] = json!(60);
    v["printers"][0]["verified"]["awaiting_rerun"] = json!(["install"]);
    let path = dir.path().join("m.json");
    std::fs::write(&path, v.to_string()).unwrap();
    let bin = env!("CARGO_BIN_EXE_manifest-lint");

    let out = Command::new(bin)
        .arg("--digests")
        .arg(&path)
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(0));
    let stdout = String::from_utf8(out.stdout).unwrap();
    assert!(
        stdout
            .lines()
            .any(|l| l == format!("install {}", install_digest(&v))),
        "{stdout}"
    );

    let lint_out = |extra: &[&str]| {
        Command::new(bin)
            .arg(&path)
            .arg(dir.path())
            .args(extra)
            .output()
            .unwrap()
            .status
            .code()
    };
    assert_eq!(lint_out(&[]), Some(0));
    assert_eq!(lint_out(&["--signing"]), Some(1));
}

#[test]
fn rewording_a_step_keeps_its_verified_run_but_changing_what_it_does_does_not() {
    let v = base();
    let ran = install_digest(&v);
    let mut reworded = with_run(v.clone(), "install", &ran);
    reworded["recipes"]["install"][0]["text"] = json!("new words");
    reworded["recipes"]["install"][3]["message"] = json!("new message");
    reworded["recipes"]["install"][3]["help"] = json!("https://example.org/other-help/");
    assert_eq!(install_digest(&reworded), ran);
    assert_eq!(lint(&parse(reworded), assets().path()), vec![]);

    for (step, key, value) in [
        (1, "artifact", json!("fw2")),
        (2, "platform", json!("arm64")),
        (3, "target", json!("klipper_ready")),
    ] {
        let mut changed = v.clone();
        changed["recipes"]["install"][step][key] = value;
        assert_ne!(install_digest(&changed), ran, "{key}");
    }
}

#[test]
fn the_check_before_the_commit_must_be_for_the_install_after_it() {
    // install_after_commit installs armv7, unpinned, as a new install.
    for (check, why) in [
        (
            json!({"type": "helix_install", "platform": "k1", "check": true}),
            "another platform",
        ),
        (
            json!({"type": "helix_install", "platform": "armv7", "channel": "stable", "check": true}),
            "another channel",
        ),
        (
            json!({"type": "helix_install", "platform": "armv7", "update": true, "dry_run": true}),
            "an update's dry run",
        ),
    ] {
        let errs = run(install_after_commit(check), false);
        assert!(
            errs.iter().any(|e| e.message.contains("release")),
            "{why}: {errs:?}"
        );
    }
    // A dry run of the same install covers it as well as a check does.
    assert_eq!(
        run(
            install_after_commit(
                json!({"type": "helix_install", "platform": "armv7", "dry_run": true})
            ),
            false
        ),
        vec![]
    );
}

#[test]
fn every_install_after_the_commit_needs_its_own_check() {
    let mut v =
        install_after_commit(json!({"type": "helix_install", "platform": "armv7", "check": true}));
    let steps = v["recipes"]["install"].as_array_mut().unwrap();
    let last = steps.len() - 1;
    steps.insert(last, json!({"type": "helix_install", "platform": "k1"}));
    let errs = run(v, false);
    assert!(
        errs.iter().any(|e| e.message.contains("release")),
        "{errs:?}"
    );
}

#[test]
fn a_field_left_at_its_default_does_not_change_the_behavior_digest() {
    let steps = |extra: Value| {
        let mut step = json!({"type": "helix_install", "platform": "armv7"});
        step.as_object_mut()
            .unwrap()
            .extend(extra.as_object().unwrap().clone());
        behavior_sha256(&serde_json::from_value::<Vec<_>>(json!([step])).unwrap())
    };
    // The struct serializes every defaulted field, so a field added later with its default
    // would otherwise change the digest of every recipe a run already covered.
    assert_eq!(
        steps(json!({})),
        steps(json!({"commits": false, "dry_run": false}))
    );
    assert_ne!(steps(json!({})), steps(json!({"commits": true})));
    assert_ne!(steps(json!({})), steps(json!({"channel": "beta"})));
}

#[test]
fn a_wait_s_usual_duration_is_display_only_and_keeps_the_behavior_digest() {
    let steps = |extra: Value| {
        let mut step =
            json!({"type": "wait_for", "target": "moonraker", "timeout_s": 300, "message": "w"});
        step.as_object_mut()
            .unwrap()
            .extend(extra.as_object().unwrap().clone());
        behavior_sha256(&serde_json::from_value::<Vec<_>>(json!([step])).unwrap())
    };
    assert_eq!(steps(json!({})), steps(json!({"expected_s": 240})));
    assert_ne!(steps(json!({})), steps(json!({"timeout_s": 600})));
}

fn keep(restore: bool) -> Value {
    json!({"type": "keep_gcodes", "dir": "/g", "into": "Kept", "restore": restore})
}

/// install with a set-aside before its commit (step 2), and a probe and a restore after the
/// commit: the restore acts on the printer, so the probe re-identifies it first.
fn keeping() -> Value {
    let mut v = base();
    let steps = v["recipes"]["install"].as_array_mut().unwrap();
    steps.insert(2, keep(false));
    let at = steps.len() - 1;
    steps.insert(at, json!({"type": "probe", "moonraker": "objects_list"}));
    steps.insert(at + 1, keep(true));
    v
}

#[test]
fn a_set_aside_before_the_commit_with_a_restore_after_it_is_clean() {
    assert_eq!(run(keeping(), false), vec![]);
}

#[test]
fn a_set_aside_with_no_restore_after_it_is_refused() {
    let mut v = keeping();
    let steps = v["recipes"]["install"].as_array_mut().unwrap();
    let restore = steps.len() - 2;
    steps.remove(restore);
    only(v, "puts them back");
}

#[test]
fn a_set_aside_after_the_commit_is_refused() {
    let mut v = base();
    let steps = v["recipes"]["install"].as_array_mut().unwrap();
    steps.insert(3, json!({"type": "probe", "moonraker": "objects_list"}));
    steps.insert(4, keep(false));
    steps.insert(5, keep(true));
    only(v, "after the commit");
}

#[test]
fn keep_gcodes_needs_an_absolute_dir_and_a_plain_folder_name() {
    for (dir, into) in [("g", "Kept"), ("/g", "a/b"), ("/g", ".hidden"), ("/g", "")] {
        let mut v = keeping();
        let steps = v["recipes"]["install"].as_array_mut().unwrap();
        let n = steps.len();
        for i in [2, n - 2] {
            steps[i]["dir"] = json!(dir);
            steps[i]["into"] = json!(into);
        }
        let errs = run(v, false);
        assert!(
            errs.iter().any(|e| e.message.contains("absolute dir")),
            "{dir} {into}: {errs:?}"
        );
    }
}

fn service() -> Value {
    json!({"stop": "systemctl stop moonraker", "start": "systemctl start moonraker"})
}

fn backup_step() -> Value {
    json!({"type": "backup", "parts": ["database", "config"], "targets": ["computer"],
           "moonraker": service()})
}

/// `base()` with a removal recipe (backup, then the uninstall) and a restore-from-backup
/// recipe, at app version `version`.
fn with_backups(version: &str) -> Value {
    let mut v = base();
    v["min_app_version"] = json!(version);
    v["printers"][0]["remove"] = json!("remove");
    v["printers"][0]["restores_to"] = json!({"remove": "the stock screen"});
    v["printers"][0]["restore_backup"] = json!("put_back");
    v["recipes"]["remove"] = json!([
        backup_step(),
        {"type": "ssh_run", "command": "true", "timeout_s": 5, "commits": true}
    ]);
    v["recipes"]["put_back"] = json!([
        {"type": "restore_backup", "moonraker": service(), "commits": true,
         "helix": {"installed": ["/etc/init.d/S99helixscreen"], "service": service()}}
    ]);
    v
}

#[test]
fn a_restore_says_how_to_tell_whether_helixscreen_is_installed() {
    let mut v = with_backups("0.2.0");
    let restore = v["recipes"]["put_back"][0].as_object_mut().unwrap();
    restore.remove("helix");
    only(v, "no helix.installed");
}

#[test]
fn a_restore_says_how_to_stop_helixscreen_while_it_writes() {
    let mut v = with_backups("0.2.0");
    let helix = &mut v["recipes"]["put_back"][0]["helix"];
    helix.as_object_mut().unwrap().remove("service");
    only(v, "no helix.service");
}

/// `with_backups` plus a "Back up this printer" recipe made of `steps`.
fn with_backup_task(steps: Value) -> Value {
    let mut v = with_backups("0.2.0");
    v["printers"][0]["backup"] = json!("back_up");
    v["recipes"]["back_up"] = steps;
    v
}

#[test]
fn a_backup_task_takes_its_backup_and_changes_nothing() {
    let login = json!({"type": "ssh_login", "logins": [], "ask_if_failed": true});
    assert_eq!(
        run(
            with_backup_task(json!([login.clone(), backup_step()])),
            false
        ),
        []
    );
    only(
        with_backup_task(json!([backup_step(), login.clone()])),
        "last step does not leave the run done",
    );
    let errs = run(with_backup_task(json!([login.clone()])), false);
    assert!(
        errs.iter().any(|e| e.message.contains("has a backup step")),
        "{errs:?}"
    );
    let errs = run(
        with_backup_task(json!([
            {"type": "ssh_run", "command": "true", "timeout_s": 5, "commits": true},
            backup_step()
        ])),
        false,
    );
    assert!(
        errs.iter().any(|e| e.message.contains("changes nothing")),
        "{errs:?}"
    );
    assert!(
        errs.iter()
            .any(|e| e.message.contains("no point of no return")),
        "{errs:?}"
    );
    let mut v = with_backup_task(json!([backup_step()]));
    v["min_app_version"] = json!("0.1.0");
    v["printers"][0].as_object_mut().unwrap().remove("remove");
    v["printers"][0]
        .as_object_mut()
        .unwrap()
        .remove("restores_to");
    v["printers"][0]
        .as_object_mut()
        .unwrap()
        .remove("restore_backup");
    let errs = run(v, false);
    assert!(
        errs.iter()
            .any(|e| e.message.contains("raise min_app_version")),
        "{errs:?}"
    );
}

#[test]
fn backup_recipes_lint_clean_at_the_app_version_that_runs_them() {
    assert_eq!(run(with_backups("0.2.0"), false), []);
}

#[test]
fn a_list_using_backup_steps_must_raise_min_app_version() {
    let errs = run(with_backups("0.1.0"), false);
    let subjects: Vec<&str> = errs.iter().map(|e| e.subject.as_str()).collect();
    assert!(subjects.contains(&"remove"), "{errs:?}");
    assert!(subjects.contains(&"put_back"), "{errs:?}");
    assert!(subjects.contains(&"p1"), "{errs:?}");
    assert!(
        errs.iter()
            .all(|e| e.message.contains("raise min_app_version from 0.1.0")),
        "{errs:?}"
    );
}

#[test]
fn printer_fields_alone_need_the_new_app() {
    let mut v = base();
    v["printers"][0]["restores_to"] = json!({"restore": "the stock screen"});
    only(v, "needs installer 0.2.0");
}

#[test]
fn an_address_hint_or_an_expected_wait_needs_the_new_app() {
    let mut hint = base();
    hint["printers"][0]["address_hint"] = json!("Settings, then Network");
    only(hint.clone(), "needs installer 0.2.0");
    hint["min_app_version"] = json!("0.2.0");
    assert_eq!(run(hint, false), []);

    let mut wait = base();
    let steps = wait["recipes"]["install"].as_array_mut().unwrap();
    let at = steps.len() - 1;
    steps.insert(
        at,
        json!({"type": "wait_for", "target": "klipper_ready", "timeout_s": 60,
               "message": "Waiting.", "expected_s": 30}),
    );
    only(wait, "needs installer 0.2.0");
}

#[test]
fn negative_identify_conditions_need_the_new_app() {
    let mut lacks = base();
    lacks["printers"][0]["identify"] = json!([{"model": "p1", "objects": {"lacks": "zmod"}}]);
    only(lacks.clone(), "needs installer 0.2.0");
    lacks["min_app_version"] = json!("0.2.0");
    assert_eq!(run(lacks, false), []);
    let mut not_prefix = base();
    not_prefix["printers"][0]["identify"] =
        json!([{"model": "p1", "os": {"not_prefix": "Buildroot"}}]);
    only(not_prefix.clone(), "needs installer 0.2.0");
    not_prefix["min_app_version"] = json!("0.2.0");
    assert_eq!(run(not_prefix, false), []);

    let mut without = base();
    without["printers"][0]["recipes"] = json!([{
        "when": {"state": "stock", "objects": {"contains": "a", "without": ["b"]}},
        "recipe": "install"
    }]);
    only(without, "needs installer 0.2.0");

    let mut plain = base();
    plain["printers"][0]["identify"] = json!([{"model": "p1", "objects": {"contains": "a"}}]);
    assert_eq!(run(plain, false), []);
}

#[test]
fn a_removal_recipe_backs_up_before_it_changes_anything() {
    let mut v = with_backups("0.2.0");
    v["recipes"]["remove"] = json!([
        {"type": "ssh_run", "command": "true", "timeout_s": 5, "commits": true},
        backup_step()
    ]);
    let errs = run(v, false);
    assert!(
        errs.iter()
            .any(|e| e.subject == "remove" && e.message.contains("takes a backup step before")),
        "{errs:?}"
    );
    assert!(
        errs.iter()
            .any(|e| e.subject == "remove"
                && e.message.contains("at or after the point of no return")),
        "{errs:?}"
    );
}

#[test]
fn restore_backup_names_a_recipe_that_writes_one_back() {
    let mut v = with_backups("0.2.0");
    v["printers"][0]["restore_backup"] = json!("restore");
    v["recipes"].as_object_mut().unwrap().remove("put_back");
    only(v, "has no restore_backup step");
}

#[test]
fn backups_kept_on_the_printer_are_where_its_restore_looks() {
    let mut v = with_backups("0.2.0");
    v["recipes"]["remove"][0]["targets"] = json!(["computer", "printer"]);
    v["recipes"]["remove"][0]["printer_dir"] = json!(".helix_backups");
    only(
        v.clone(),
        "restore_backup recipe \"put_back\" does not look in",
    );
    v["recipes"]["put_back"][0]["printer_dir"] = json!(".other");
    only(
        v.clone(),
        "restore_backup recipe \"put_back\" does not look in",
    );
    v["recipes"]["put_back"][0]["printer_dir"] = json!(".helix_backups");
    assert_eq!(run(v.clone(), false), []);
    v["printers"][0]
        .as_object_mut()
        .unwrap()
        .remove("restore_backup");
    v["recipes"].as_object_mut().unwrap().remove("put_back");
    only(v, "has no restore_backup recipe to put them back");
}

#[test]
fn restores_to_names_only_removal_recipes() {
    let mut v = with_backups("0.2.0");
    v["printers"][0]["restores_to"] = json!({"install": "the stock screen"});
    only(v, "not its restore or remove recipe");
}

#[test]
fn writing_a_backup_back_is_a_change_that_needs_the_commit() {
    let mut v = with_backups("0.2.0");
    v["recipes"]["put_back"] = json!([{"type": "restore_backup", "moonraker": service(), "helix": {"installed": ["/etc/init.d/S99helixscreen"], "service": service()}}]);
    only(v, "changes the printer but no step has commits: true");
}

#[test]
fn backup_shapes_are_checked() {
    for (step, needle) in [
        (
            json!({"type": "backup", "parts": [], "targets": ["computer"], "moonraker": service()}),
            "at least one part",
        ),
        (
            json!({"type": "backup", "parts": ["config"], "targets": ["printer"]}),
            "printer_dir exactly when printer is a target",
        ),
        (
            json!({"type": "backup", "parts": ["config"], "targets": ["printer"],
                   "printer_dir": "backups"}),
            "one hidden folder name",
        ),
        (
            json!({"type": "backup", "parts": ["database"], "targets": ["computer"]}),
            "moonraker stop and start",
        ),
        (
            json!({"type": "backup", "parts": ["database"], "targets": ["computer"],
                   "moonraker": service(), "db_dir": "rel/db"}),
            "absolute path",
        ),
        (
            json!({"type": "backup", "parts": ["database"], "targets": ["computer"],
                   "moonraker": {"stop": "chroot /m /s stop", "start": "chroot /m /s start"}}),
            "names its db_dir",
        ),
        (
            json!({"type": "restore_backup", "commits": true,
                   "moonraker": {"stop": "chroot /m /s stop", "start": "chroot /m /s start"}}),
            "names its db_dir",
        ),
        (
            json!({"type": "restore_backup", "commits": true, "moonraker": service(),
                   "helix": {"installed": [], "service": service()}}),
            "show HelixScreen installed",
        ),
    ] {
        let mut v = with_backups("0.2.0");
        v["recipes"]["remove"][0] = step;
        let errs = run(v, false);
        assert!(
            errs.iter().any(|e| e.message.contains(needle)),
            "{needle}: {errs:?}"
        );
    }
}

#[test]
fn only_a_checked_step_may_restart_the_printer() {
    for command in [
        "reboot",
        "( sleep 5 ; /sbin/reboot ) &",
        "busybox reboot -f",
        "/sbin/init 6",
        "echo b > /proc/sysrq-trigger",
    ] {
        let mut v = with_backups("0.2.0");
        let steps = v["recipes"]["remove"].as_array_mut().unwrap();
        steps.insert(0, json!({"type": "probe", "ssh": command, "fact": "x"}));
        only(v, "(probe) restarts the printer");

        let mut v = with_backups("0.2.0");
        v["recipes"]["remove"][0]["moonraker"]["start"] = json!(command);
        only(v, "(backup) restarts the printer");
    }
    let mut v = with_backups("0.2.0");
    let steps = v["recipes"]["remove"].as_array_mut().unwrap();
    let probe = "test -e /tmp/reboot_pending && /etc/init.d/S99x status 6; echo no";
    steps.insert(0, json!({"type": "probe", "ssh": probe, "fact": "x"}));
    assert!(run(v, false).is_empty(), "a path or a name is no restart");
}

#[test]
fn a_backup_must_name_the_firmware_its_only_restore_names() {
    let mut v = with_backups("0.2.0");
    for s in v["recipes"]["put_back"].as_array_mut().unwrap() {
        if s["type"] == "restore_backup" {
            s["firmware"] = json!("A");
        }
    }
    let errs = run(v, false);
    assert!(
        errs.iter()
            .any(|e| e.message.contains("names its firmware") && e.message.contains("\"remove\"")),
        "{errs:?}"
    );
}

#[test]
fn a_printer_with_two_firmwares_names_one_in_every_backup_and_restore() {
    let mut v = with_backups("0.2.0");
    v["recipes"]["put_back_b"] = v["recipes"]["put_back"].clone();
    v["printers"][0]["restore_backup"] = json!([
        {"when": {"os_distribution": "A"}, "recipe": "put_back"},
        {"when": {"os_distribution": "B"}, "recipe": "put_back_b"},
    ]);
    let errs = run(v.clone(), false);
    for recipe in ["remove", "put_back", "put_back_b"] {
        assert!(
            errs.iter().any(|e| e.message.contains("names its firmware")
                && e.message.contains(&format!("{recipe:?}"))),
            "{recipe}: {errs:?}"
        );
    }
    for (recipe, steps) in v["recipes"].as_object_mut().unwrap() {
        for s in steps.as_array_mut().unwrap() {
            if s["type"] == "backup" || s["type"] == "restore_backup" {
                s["firmware"] = json!(if recipe == "put_back_b" { "B" } else { "A" });
            }
        }
    }
    assert!(!run(v, false)
        .iter()
        .any(|e| e.message.contains("names its firmware")));
}

/// A restore puts back what an install replaced. A printer whose every recipe updates the
/// HelixScreen already on it (its firmware ships one) installs nothing over the printer's own
/// screen, so it needs none; one that installs still does.
#[test]
fn only_a_printer_that_installs_needs_a_restore_recipe() {
    let mut v = base();
    v["printers"][0].as_object_mut().unwrap().remove("restore");
    v["recipes"].as_object_mut().unwrap().remove("restore");
    only(v.clone(), "printer has no restore recipe");
    v["printers"][0]["recipes"] = json!([{"when": {"state": "helix"}, "recipe": "install"}]);
    assert_eq!(run(v.clone(), false), []);
    v["printers"][0]["recipes"] = json!([
        {"when": {"state": "helix"}, "recipe": "install"},
        {"when": {"state": "stock"}, "recipe": "install"}
    ]);
    only(v, "printer has no restore recipe");
}
