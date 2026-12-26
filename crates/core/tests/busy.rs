// SPDX-License-Identifier: GPL-3.0-or-later

use helix_installer_core::busy::{self, Stage, StageKind, StageKind::*};
use helix_installer_core::manifest::Step;
use serde_json::{json, Value};

fn steps(v: Value) -> Vec<Step> {
    serde_json::from_value(v).unwrap()
}

fn kinds(plan: &[Stage]) -> Vec<StageKind> {
    plan.iter().map(|s| s.kind).collect()
}

fn span(plan: &[Stage], kind: StageKind) -> (usize, usize) {
    let s = plan.iter().find(|s| s.kind == kind).unwrap();
    (s.first, s.last)
}

/// The K1 update recipe's shape: sign in, identify, set print files aside, a dry run, the
/// update, the wait for HelixScreen.
fn k1_update() -> Vec<Step> {
    steps(json!([
        { "type": "ssh_login", "logins": [] },
        { "type": "probe", "ssh": "uname -m", "fact": "cpu_arch" },
        { "type": "require", "fact": "cpu_arch", "equals": "mips", "doc": "d" },
        { "type": "probe", "ssh": "cat /etc/os", "fact": "os" },
        { "type": "keep_gcodes", "dir": "/usr/data/printer_data/gcodes", "into": "kept" },
        { "type": "helix_install", "platform": "k1", "update": true, "dry_run": true },
        { "type": "helix_install", "platform": "k1", "update": true, "commits": true },
        { "type": "wait_for", "target": "helix_service", "timeout_s": 120, "message": "Waiting" }
    ]))
}

#[test]
fn an_update_after_a_dry_run_downloads_and_sends_once_then_updates() {
    let plan = busy::plan(&k1_update());
    assert_eq!(
        kinds(&plan),
        vec![Connect, Download, Send, Check, Update, Start]
    );
    // Signing in, the probes and setting files aside are one stage; the dry run's step
    // passes through three.
    assert_eq!(span(&plan, Connect), (0, 4));
    assert_eq!(span(&plan, Download), (5, 5));
    assert_eq!(span(&plan, Check), (5, 5));
    assert_eq!(span(&plan, Update), (6, 6));
}

#[test]
fn an_install_with_no_dry_run_before_it_downloads_and_sends_itself() {
    let plan = busy::plan(&steps(json!([
        { "type": "ssh_login", "logins": [] },
        { "type": "helix_install", "platform": "pi" }
    ])));
    assert_eq!(kinds(&plan), vec![Connect, Download, Send, Install]);
}

#[test]
fn the_reboot_command_belongs_to_the_restart_wait_after_it() {
    let plan = busy::plan(&steps(json!([
        { "type": "ssh_login", "logins": [] },
        { "type": "helix_install", "platform": "ad5m", "uninstall": true },
        { "type": "ssh_run", "command": "reboot", "timeout_s": 30 },
        { "type": "wait_for", "target": "klipper_restart", "timeout_s": 240, "message": "m" }
    ])));
    assert_eq!(kinds(&plan), vec![Connect, Remove, Restart]);
    assert_eq!(span(&plan, Restart), (2, 3));
    assert_eq!(span(&plan, Remove), (1, 1));
}

#[test]
fn a_first_step_with_no_stage_of_its_own_opens_the_next_one() {
    let plan = busy::plan(&steps(json!([
        { "type": "info", "text": "Before you start" },
        { "type": "ssh_login", "logins": [] },
        { "type": "backup", "parts": ["config"], "targets": ["computer"] }
    ])));
    assert_eq!(kinds(&plan), vec![Connect, BackUp]);
    assert_eq!(span(&plan, Connect), (0, 1));
}

#[test]
fn a_step_in_several_stages_is_shown_in_the_one_it_says_it_is_in() {
    let plan = busy::plan(&k1_update());
    let at = |phase| busy::current(&plan, 5, phase).map(|i| plan[i].kind);
    assert_eq!(at(None), Some(Download), "a step starts in its first stage");
    assert_eq!(at(Some(Send)), Some(Send));
    assert_eq!(at(Some(Check)), Some(Check));
    // A phase the step has no stage for leaves it in its first.
    assert_eq!(
        busy::current(&plan, 6, Some(Download)).map(|i| plan[i].kind),
        Some(Update)
    );
    assert_eq!(
        busy::current(&plan, 3, None).map(|i| plan[i].kind),
        Some(Connect)
    );
}

#[test]
fn waits_are_named_for_what_they_wait_for() {
    let plan = busy::plan(&steps(json!([
        { "type": "wait_for", "target": "klipper_restart", "timeout_s": 9, "message": "m" },
        { "type": "wait_for", "target": "helix_service", "timeout_s": 9, "message": "m" },
        { "type": "wait_for", "target": "ssh", "timeout_s": 9, "message": "m" }
    ])));
    assert_eq!(kinds(&plan), vec![Restart, Start, Wait]);
}

#[test]
fn looking_at_the_printer_again_after_the_work_began_is_not_a_second_connect() {
    let plan = busy::plan(&steps(json!([
        { "type": "ssh_login", "logins": [] },
        { "type": "helix_install", "platform": "k1", "uninstall": true, "commits": true },
        { "type": "probe", "moonraker": "objects_list" },
        { "type": "ssh_run", "command": "reboot", "timeout_s": 5 },
        { "type": "wait_for", "target": "klipper_restart", "timeout_s": 9, "message": "m" }
    ])));
    assert_eq!(kinds(&plan), vec![Connect, Remove, Restart]);
    assert_eq!(span(&plan, Remove), (1, 2));
}

#[test]
fn the_installers_steps_never_move_the_bar_back() {
    let live = busy::Live::default();
    let steps = |done| {
        Some(busy::Amount {
            done,
            total: 7,
            unit: busy::Unit::Steps,
        })
    };
    live.amount(steps(2));
    live.amount(steps(1));
    assert_eq!(live.shown_amount(), steps(2));
    live.amount(steps(3));
    assert_eq!(live.shown_amount(), steps(3));
}
