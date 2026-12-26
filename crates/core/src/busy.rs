// SPDX-License-Identifier: GPL-3.0-or-later

//! What a running step shows the user: the run's stages with the current one marked, a line
//! saying what is happening, a measured amount when there is one, and how long the stage has
//! been running. The engine decides all of it; the app only words the stage kinds.
//!
//! A step that blocks for a long time (a download, an upload) reports into a shared `Live`
//! while it runs, so the app can read it without waiting for the step to return.

use crate::manifest::{Step, WaitTarget};
use crate::transport::Clock;
use serde::{Deserialize, Serialize};
use std::sync::{Arc, Mutex};
use std::time::UNIX_EPOCH;

/// A stage of a run as the user sees it. Several steps can make up one stage (signing in and
/// the probes are all `Connect`), and one step can pass through several (`helix_install`
/// downloads, sends, then installs).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StageKind {
    Connect,
    BackUp,
    Restore,
    Download,
    Send,
    /// install.sh's dry run, or a check of the release with no printer.
    Check,
    Install,
    Update,
    Remove,
    /// Waiting for the printer to restart.
    Restart,
    /// Waiting for HelixScreen to start on the printer.
    Start,
    /// Waiting for the printer to answer again.
    Wait,
    Stick,
    Flash,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum StageState {
    Done,
    Current,
    ToCome,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct StageView {
    pub kind: StageKind,
    pub state: StageState,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Unit {
    Bytes,
    Files,
    /// install.sh's own steps.
    Steps,
}

/// A measured amount of work: the only thing a progress bar is drawn from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct Amount {
    pub done: u64,
    pub total: u64,
    pub unit: Unit,
}

impl Amount {
    pub fn bytes(done: u64, total: u64) -> Amount {
        Amount {
            done: done.min(total),
            total,
            unit: Unit::Bytes,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Busy {
    pub stages: Vec<StageView>,
    /// What is happening now, in a sentence; `None` when the step has not said, and the stage
    /// name is all there is.
    pub doing: Option<String>,
    /// Why the stage takes as long as it does, in the recipe's words, for small text under a
    /// heading that is only the stage's name.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub why: Option<String>,
    /// The latest thing the printer reported doing, for work with no amount to show.
    pub activity: Option<String>,
    pub amount: Option<Amount>,
    /// When the current stage began, in seconds since the epoch on the engine's clock. Saved
    /// with the run, so a reopened run keeps counting from the same moment.
    pub since_unix: u64,
    /// How long the current stage usually takes, from timed runs on real printers.
    pub usually_s: Option<u64>,
    /// The printer is as the run found it, so the user may still stop the run.
    pub can_stop: bool,
    /// The user asked to stop, and the run ends at the next point where it can.
    pub stopping: bool,
}

/// A stage of a recipe and the steps it spans, `first..=last`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Stage {
    pub kind: StageKind,
    pub first: usize,
    pub last: usize,
}

/// Where a step's time is shown.
enum Attach {
    Own(Vec<StageKind>),
    /// Part of the stage before it (a question, setting files aside).
    Previous,
    /// Part of the stage after it (the command that reboots the printer before the wait).
    Next,
}

fn attach(step: &Step, before: &[Step]) -> Attach {
    use StageKind::*;
    // Looking at the printer again once other work has begun is part of that work.
    let begun = |s: &Step| {
        !matches!(
            s,
            Step::SshLogin { .. } | Step::Probe { .. } | Step::Require { .. }
        ) && matches!(attach(s, &[]), Attach::Own(_))
    };
    match step {
        Step::Probe { .. } | Step::Require { .. } if before.iter().any(begun) => Attach::Previous,
        Step::SshLogin { .. } | Step::Probe { .. } | Step::Require { .. } => {
            Attach::Own(vec![Connect])
        }
        Step::Info { .. }
        | Step::UserAction { .. }
        | Step::Ask { .. }
        | Step::KeepGcodes { .. }
        | Step::MoonrakerGcode { .. } => Attach::Previous,
        Step::SshRun { .. } => Attach::Next,
        Step::Download { .. } => Attach::Own(vec![Download]),
        Step::WriteStick { .. } => Attach::Own(vec![Stick]),
        Step::WaitFor { target, .. } => Attach::Own(vec![match target {
            WaitTarget::HelixService => Start,
            WaitTarget::KlipperRestart => Restart,
            WaitTarget::Port(_)
            | WaitTarget::Moonraker
            | WaitTarget::KlipperReady
            | WaitTarget::Ssh => Wait,
        }]),
        Step::Backup { .. } => Attach::Own(vec![BackUp]),
        Step::RestoreBackup { .. } => Attach::Own(vec![Restore]),
        Step::MoonrakerUpdate { .. } => Attach::Own(vec![Update]),
        Step::SerialFlash { .. } => Attach::Own(vec![Download, Flash]),
        Step::HelixInstall {
            check,
            dry_run,
            uninstall,
            update,
            ..
        } => {
            if *check {
                return Attach::Own(vec![Check]);
            }
            let last = match (*dry_run, *uninstall, *update) {
                (true, _, _) => Check,
                (false, true, _) => Remove,
                (false, false, true) => Update,
                (false, false, false) => Install,
            };
            // A removal sends only the small installer script; a launch after the dry run
            // reuses the files the dry run sent.
            let sent_before = before.iter().any(|s| {
                matches!(
                    s,
                    Step::HelixInstall {
                        dry_run: true,
                        check: false,
                        ..
                    }
                )
            });
            if last == Remove || sent_before {
                Attach::Own(vec![last])
            } else {
                Attach::Own(vec![Download, Send, last])
            }
        }
    }
}

/// The stages a recipe passes through, in order. A stage the step before it already shows
/// continues it rather than appearing twice in a row.
pub fn plan(steps: &[Step]) -> Vec<Stage> {
    let mut out: Vec<Stage> = Vec::new();
    let mut pending: Option<usize> = None;
    for (i, step) in steps.iter().enumerate() {
        match attach(step, &steps[..i]) {
            Attach::Previous => match out.last_mut() {
                Some(last) if pending.is_none() => last.last = i,
                _ => {
                    pending.get_or_insert(i);
                }
            },
            Attach::Next => {
                pending.get_or_insert(i);
            }
            Attach::Own(kinds) => {
                let start = pending.take().unwrap_or(i);
                for (j, kind) in kinds.into_iter().enumerate() {
                    if j == 0 {
                        if let Some(last) = out.last_mut().filter(|l| l.kind == kind) {
                            last.last = i;
                            continue;
                        }
                    }
                    let first = if j == 0 { start } else { i };
                    out.push(Stage {
                        kind,
                        first,
                        last: i,
                    });
                }
            }
        }
    }
    if let (Some(_), Some(last)) = (pending, out.last_mut()) {
        last.last = steps.len() - 1;
    }
    out
}

/// The stage step `step` is in: the one of `phase`'s kind when the step passes through
/// several, else the first that spans it.
pub fn current(plan: &[Stage], step: usize, phase: Option<StageKind>) -> Option<usize> {
    let spans = |s: &&Stage| s.first <= step && step <= s.last;
    let mut found = plan.iter().enumerate().filter(|(_, s)| spans(s));
    let first = found.clone().next().map(|(i, _)| i);
    phase
        .and_then(|p| found.find(|(_, s)| s.kind == p).map(|(i, _)| i))
        .or(first)
}

/// When the current stage began, kept with the run.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct StageSince {
    pub stage: usize,
    pub kind: StageKind,
    pub unix: u64,
}

#[derive(Default)]
struct Frame {
    plan: Vec<Stage>,
    step: Option<usize>,
    phase: Option<StageKind>,
    doing: Option<String>,
    why: Option<String>,
    amount: Option<Amount>,
    activity: Option<String>,
    usually_s: Option<u64>,
    since: Option<StageSince>,
    /// The run has passed its point of no return.
    committed: bool,
    /// The run has a service stopped on the printer that it must start again.
    held: bool,
    /// A step runs, or the next one runs without waiting for the user.
    under_way: bool,
    stop_asked: bool,
}

impl Frame {
    /// The current step passes through a stage of `kind`.
    fn has_stage(&self, kind: StageKind) -> bool {
        self.step.is_some_and(|step| {
            self.plan
                .iter()
                .any(|s| s.kind == kind && s.first <= step && step <= s.last)
        })
    }

    fn current(&self) -> Option<usize> {
        current(&self.plan, self.step?, self.phase)
    }

    fn touch(&mut self, now: u64) {
        let Some(cur) = self.current() else {
            return;
        };
        let kind = self.plan[cur].kind;
        if self.since.is_none_or(|s| s.stage != cur || s.kind != kind) {
            self.since = Some(StageSince {
                stage: cur,
                kind,
                unix: now,
            });
        }
    }
}

/// The busy view of a run, shared between the runner and whoever shows it.
pub struct Live {
    frame: Mutex<Frame>,
    clock: Arc<dyn Clock>,
    /// Woken when the user asks to stop.
    stop: tokio::sync::Notify,
}

/// A view nobody reads, for printer commands outside any run.
impl Default for Live {
    fn default() -> Live {
        Live::new(Arc::new(crate::transport::SystemClock))
    }
}

impl Live {
    pub fn new(clock: Arc<dyn Clock>) -> Live {
        Live {
            frame: Mutex::new(Frame::default()),
            clock,
            stop: tokio::sync::Notify::new(),
        }
    }

    fn now(&self) -> u64 {
        self.clock
            .now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_secs())
    }

    fn with<T>(&self, f: impl FnOnce(&mut Frame) -> T) -> T {
        f(&mut self.frame.lock().unwrap_or_else(|e| e.into_inner()))
    }

    /// The runner is about to run step `step` of a recipe with stages `plan`. Moving to another
    /// step forgets what the last one said.
    pub(crate) fn enter_step(&self, plan: Vec<Stage>, step: usize, usually_s: Option<u64>) {
        let now = self.now();
        self.with(|f| {
            if f.step != Some(step) || f.plan != plan {
                f.phase = None;
                f.doing = None;
                f.why = None;
                f.amount = None;
                f.activity = None;
            }
            f.plan = plan;
            f.step = Some(step);
            f.usually_s = usually_s;
            f.touch(now);
        });
    }

    /// The step moved on to the part of its work shown as `kind`, doing `doing`. A download the
    /// recipe has no stage for only checks or fetches what an earlier step or a small script
    /// needs, so it does not say HelixScreen is downloaded again.
    pub fn phase(&self, kind: StageKind, doing: impl Into<String>) {
        let now = self.now();
        let doing = doing.into();
        self.with(|f| {
            let doing = if kind == StageKind::Download && !f.has_stage(kind) {
                "Getting the files ready".into()
            } else {
                doing
            };
            f.phase = Some(kind);
            f.doing = Some(doing);
            f.amount = None;
            f.activity = None;
            f.touch(now);
        });
    }

    /// Like `phase`, but leaves a part the step already named as it is: for a step reopened
    /// part way, which says what it is doing only when it starts.
    pub fn phase_if_unnamed(&self, kind: StageKind, doing: impl Into<String>) {
        if self.with(|f| f.doing.is_none()) {
            self.phase(kind, doing);
        }
    }

    pub fn doing(&self, doing: impl Into<String>) {
        let doing = doing.into();
        self.with(|f| f.doing = Some(doing));
    }

    /// Leaves the heading to the stage's name and keeps the step's own longer words as the
    /// reason under it.
    pub(crate) fn why(&self, why: &str) {
        let why = why.to_string();
        self.with(|f| {
            f.doing = None;
            f.why = Some(why);
        });
    }

    /// Names what the step is doing unless it already said, or gave a reason instead.
    pub(crate) fn doing_if_unnamed(&self, doing: &str) {
        self.with(|f| {
            if f.doing.is_none() && f.why.is_none() {
                f.doing = Some(doing.to_string());
            }
        });
    }

    /// install.sh reuses a step number after a skip, so its steps never move the bar back.
    pub fn amount(&self, amount: Option<Amount>) {
        self.with(|f| {
            let behind = |new: &Amount, old: &Amount| {
                new.unit == Unit::Steps
                    && old.unit == Unit::Steps
                    && new.done * old.total < old.done * new.total
            };
            match (&amount, &f.amount) {
                (Some(new), Some(old)) if behind(new, old) => {}
                _ => f.amount = amount,
            }
        });
    }

    pub fn shown_amount(&self) -> Option<Amount> {
        self.with(|f| f.amount)
    }

    /// Where the run stands on the printer: `committed` past its point of no return, `held` with
    /// a service stopped there.
    pub(crate) fn standing(&self, committed: bool, held: bool) {
        self.with(|f| {
            f.committed = committed;
            f.held = held;
        });
    }

    /// A step is about to stop a service on the printer.
    pub(crate) fn holding(&self) {
        self.with(|f| f.held = true);
    }

    pub(crate) fn under_way(&self, under_way: bool) {
        self.with(|f| f.under_way = under_way);
    }

    /// Asks the run to stop. It does at the next point where the printer is still as the run
    /// found it; past the point of no return the request is dropped.
    pub fn ask_stop(&self) {
        self.with(|f| f.stop_asked = true);
        self.stop.notify_waiters();
    }

    /// The user asked to stop, and the printer is still as the run found it.
    pub(crate) fn stopping_now(&self) -> bool {
        self.with(|f| f.stop_asked && !f.committed && !f.held)
    }

    /// `work`, or `None` when the user stops the run first. For work that leaves nothing on the
    /// printer when it is dropped, such as a download to this computer.
    pub(crate) async fn unless_stopped<T>(
        &self,
        work: impl std::future::Future<Output = T>,
    ) -> Option<T> {
        let stopped = async {
            loop {
                let asked = self.stop.notified();
                if self.stopping_now() {
                    return;
                }
                asked.await;
            }
        };
        tokio::select! {
            biased;
            () = stopped => None,
            done = work => Some(done),
        }
    }

    pub(crate) fn stop_asked(&self) -> bool {
        self.with(|f| f.stop_asked)
    }

    pub(crate) fn drop_stop(&self) {
        self.with(|f| f.stop_asked = false);
    }

    /// Work is under way that leaves the printer part way if the app closes now.
    pub fn must_not_close(&self) -> bool {
        self.with(|f| f.under_way && (f.committed || f.held))
    }

    pub fn activity(&self, activity: Option<String>) {
        self.with(|f| f.activity = activity);
    }

    /// A callback for `Fetch::get` and uploads that reports bytes as they move.
    pub fn bytes_of(&self, total: u64) -> impl Fn(u64) + Sync + '_ {
        move |done| self.amount(Some(Amount::bytes(done, total)))
    }

    pub fn since(&self) -> Option<StageSince> {
        self.with(|f| f.since)
    }

    /// Carries a saved run's stage start over to the runner that reopens it.
    pub(crate) fn restore_since(&self, since: Option<StageSince>) {
        self.with(|f| f.since = since);
    }

    /// What the user sees now; `None` before the first step or for a recipe with no stages.
    pub fn snapshot(&self) -> Option<Busy> {
        self.with(|f| {
            let cur = f.current()?;
            let step = f.step?;
            // The usual time is the step's own work, which comes in its last stage: a
            // download before it depends on the user's connection.
            let last_of_step = f.plan[cur + 1..]
                .iter()
                .all(|s| s.first > step || s.last < step);
            Some(Busy {
                stages: f
                    .plan
                    .iter()
                    .enumerate()
                    .map(|(i, s)| StageView {
                        kind: s.kind,
                        state: match i.cmp(&cur) {
                            std::cmp::Ordering::Less => StageState::Done,
                            std::cmp::Ordering::Equal => StageState::Current,
                            std::cmp::Ordering::Greater => StageState::ToCome,
                        },
                    })
                    .collect(),
                doing: f.doing.clone(),
                why: f.why.clone(),
                activity: f.activity.clone(),
                amount: f.amount,
                since_unix: f.since.map_or(0, |s| s.unix),
                usually_s: f.usually_s.filter(|_| last_of_step),
                can_stop: !f.committed,
                stopping: f.stop_asked && !f.committed,
            })
        })
    }
}
