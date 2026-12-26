// SPDX-License-Identifier: GPL-3.0-or-later

//! Walks a recipe one step at a time, pausing whenever the user must act, and enforces the
//! point of no return: before it a stop is a refusal (nothing changed), after it every stop is a
//! committed failure the UI must turn into recovery.

use crate::busy::{self, Busy, Live};
use crate::facts::Facts;
use crate::identify::{self, Identified, StartState, GENERIC_REFUSE_DOC};
use crate::keys::{ListKeys, ReleaseKeys};
use crate::manifest::{verify_and_parse, Channel, Choice, Login, Manifest, Probe, Secret, Step};
use crate::run_state::{self, recipe_sha256, LogEntry, RunState, RunStatus, IDENTITY_KEYS};
use crate::steps::{self, Session, StepCtx, StepHandler, StepOutcome};
use crate::transport::{Drive, Env};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::HashMap;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::UNIX_EPOCH;

#[derive(Debug, Clone, Serialize)]
#[serde(tag = "prompt", rename_all = "snake_case")]
pub enum Prompt {
    Info {
        text: String,
        image: Option<String>,
    },
    UserAction {
        text: String,
        image: Option<String>,
    },
    /// The installer is about to do what `text` says; `button` (answered with `Input::Next`) lets
    /// it go ahead. `doc` is a page that explains the choice, when there is one.
    Confirm {
        text: String,
        button: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        doc: Option<String>,
        /// A caution the user may continue past (a `require` with `warn`), not a routine step.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        warn: bool,
        /// What the caution is about; the app words one when there is none.
        #[serde(skip_serializing_if = "Option::is_none")]
        heading: Option<String>,
    },
    Ask {
        question: String,
        /// What the question is about (the files it means), in smaller type.
        #[serde(skip_serializing_if = "Option::is_none")]
        detail: Option<String>,
        choices: Vec<Choice>,
    },
    /// `password_hint` says where this printer shows its password, when the recipe knows, and
    /// `login_help` which login it means.
    /// `has_ssh_key` says this computer has an SSH key or agent to sign in with instead, and
    /// `key_locked` that a key file needs its passphrase typed before it can be used.
    Login {
        user_hint: Option<String>,
        password_hint: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        login_help: Option<String>,
        has_ssh_key: bool,
        key_locked: bool,
    },
    /// sudo on the printer needs `user`'s password, which a key login does not carry.
    /// `refused` says sudo turned down the one typed last.
    SudoPassword {
        user: String,
        refused: bool,
    },
    /// `message` says why `drives` is empty, when it is.
    ChooseDrive {
        drives: Vec<Drive>,
        needed_bytes: u64,
        message: Option<String>,
    },
    Ambiguous {
        candidates: Vec<String>,
    },
    /// Where to back up the printer before a step that may lose its data. `computer` is the
    /// folder on this computer; `printer` is offered only when the recipe allows a copy on the
    /// printer and it has room (else `printer_note` says why not, when it was allowed).
    /// `short` says why the last answer was refused, with the numbers.
    Backup(Box<steps::backup::BackupPrompt>),
    /// Which backup a restore writes back, newest first; answered with `Input::Choice` and the
    /// option's `value`.
    ChooseBackup {
        backups: Vec<steps::backup::BackupOption>,
    },
}

/// What the user answered. Deserialize-only: a `Login` carries a password, so an input is never
/// written anywhere.
#[derive(Debug, Clone, Deserialize)]
#[serde(tag = "input", content = "value", rename_all = "snake_case")]
pub enum Input {
    Next,
    Choice(String),
    Login(Login),
    /// Answers `Prompt::SudoPassword`.
    SudoPassword(Secret),
    Drive(String),
    /// Answers `Prompt::Backup`.
    Backup(steps::backup::BackupAnswer),
    Cancel,
}

/// `step` is the 0-based index into the recipe; `total` is its length.
#[derive(Debug, Clone, Serialize)]
#[serde(tag = "event", rename_all = "snake_case")]
pub enum Event {
    NeedInput(Prompt),
    Progress {
        step: usize,
        total: usize,
        title: String,
        detail: Option<String>,
        fraction: Option<f32>,
        /// What the run is busy with, as the run screen shows it.
        #[serde(skip_serializing_if = "Option::is_none")]
        busy: Option<Busy>,
    },
    Done,
    Refused {
        doc: String,
        reason: String,
        /// The user stopped the run before it changed the printer; the UI says so rather
        /// than showing a refusal.
        cancelled: bool,
    },
    Failed {
        committed: bool,
        step: usize,
        reason: String,
        help: Option<String>,
    },
}

pub struct Runner {
    env: Env,
    manifest: Arc<Manifest>,
    state: RunState,
    handlers: HashMap<String, Arc<dyn StepHandler>>,
    session: Session,
    cache_dir: Option<PathBuf>,
    backups: Option<steps::backup::BackupHost>,
    channel_override: Option<Channel>,
    /// The keys every HelixScreen release list must be signed with.
    release_keys: ReleaseKeys,
    autosave: Option<PathBuf>,
    /// Times the current step has run since it became current.
    calls: u32,
    /// Why the run's own manifest copy could not be verified on resume; the run cannot go on.
    manifest_error: Option<String>,
    /// The step the probes before it were last re-run for, so a printer they do not identify
    /// stops the run instead of being probed again and again.
    replayed_for: Option<usize>,
    /// The step this runner is the first to run: no earlier attempt of it can have acted.
    first_attempt: Option<usize>,
    /// The step reporting progress and the largest fraction it has reported, so its bar never
    /// moves backwards: install.sh reuses a step number after a skip.
    progress_floor: Option<(usize, f32)>,
    live: Arc<Live>,
}

impl Runner {
    /// A run loaded from disk trusts none of its `fresh` facts: the address may answer for
    /// another printer by now.
    pub fn new(env: Env, manifest: Arc<Manifest>, mut state: RunState) -> Runner {
        state.fresh.clear();
        let live = Arc::new(Live::new(env.clock.clone()));
        live.restore_since(state.stage_since);
        Runner {
            env,
            manifest,
            state,
            handlers: HashMap::new(),
            session: Session::default(),
            cache_dir: None,
            backups: None,
            channel_override: None,
            release_keys: crate::keys::RELEASE_KEYS.clone(),
            autosave: None,
            calls: 0,
            manifest_error: None,
            replayed_for: None,
            first_attempt: None,
            progress_floor: None,
            live,
        }
    }

    /// The run's busy view, readable while `advance` is still running a long step.
    pub fn live(&self) -> Arc<Live> {
        self.live.clone()
    }

    /// Starts a run in `dir`: verifies the manifest, keeps a copy of its bytes and signatures
    /// beside the run's state so a later resume runs against the same recipe even after a newer
    /// manifest is published, and saves the state after every step.
    pub fn start(
        env: Env,
        dir: &Path,
        manifest_bytes: &[u8],
        sig: &str,
        keys: &ListKeys,
        app_version: &str,
        mut state: RunState,
    ) -> io::Result<Runner> {
        let manifest = verify_and_parse(manifest_bytes, sig, keys, app_version)
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
        state.changes_helixscreen = manifest
            .recipes
            .get(&state.recipe_id)
            .is_some_and(|steps| steps.iter().any(Step::changes_helixscreen));
        run_state::save_manifest(dir, &state.run_id, manifest_bytes, sig)?;
        let runner = Runner::new(env, Arc::new(manifest), state).with_autosave(dir.to_path_buf());
        runner.save(dir)?;
        Ok(runner)
    }

    /// Reopens a run saved in `dir` against its own manifest copy, re-verified. A copy that no
    /// longer verifies is reported by the first `advance`, as a refusal before the point of no
    /// return and a committed failure after it.
    pub fn resume(
        env: Env,
        dir: &Path,
        run_id: &str,
        keys: &ListKeys,
        app_version: &str,
    ) -> io::Result<Runner> {
        let state = run_state::load(dir, run_id)?;
        let (manifest, error) = match run_state::load_manifest(dir, run_id, keys, app_version) {
            Ok(m) => (m, None),
            Err(e) => (Manifest::default(), Some(e)),
        };
        let mut runner =
            Runner::new(env, Arc::new(manifest), state).with_autosave(dir.to_path_buf());
        runner.manifest_error = error;
        Ok(runner)
    }

    /// Runs every step of `step_type` (its manifest `type` tag) through `handler`.
    pub fn with_handler(mut self, step_type: &str, handler: Arc<dyn StepHandler>) -> Runner {
        self.handlers.insert(step_type.to_string(), handler);
        self
    }

    /// Where `download` keeps verified artifacts.
    pub fn with_cache_dir(mut self, dir: PathBuf) -> Runner {
        self.cache_dir = Some(dir);
        self
    }

    /// Where `backup` keeps backups on this computer, and how it reads the free space there.
    pub fn with_backups(mut self, host: steps::backup::BackupHost) -> Runner {
        self.backups = Some(host);
        self
    }

    /// Makes every `helix_install` step read `channel`'s release list, whatever its recipe says.
    pub fn with_channel_override(mut self, channel: Channel) -> Runner {
        self.channel_override = Some(channel);
        self
    }

    /// Replaces the compiled-in release list keys (`keys::RELEASE_KEYS`).
    pub fn with_release_keys(mut self, keys: ReleaseKeys) -> Runner {
        self.release_keys = keys;
        self
    }

    /// Saves the state to `dir` after every completed step and before every event, so closing
    /// the app at any moment loses at most the step in flight.
    pub fn with_autosave(mut self, dir: PathBuf) -> Runner {
        self.autosave = Some(dir);
        self
    }

    pub fn state(&self) -> &RunState {
        &self.state
    }

    /// The passwords this run holds in memory, for `bundle::support_bundle` to strip.
    pub fn secrets(&self) -> Vec<String> {
        self.session.secrets()
    }

    /// What the printer-side jobs this runner followed have printed, held in memory only. A
    /// reopened app has only what it has read since.
    pub fn job_logs(&self) -> Vec<String> {
        self.session.job_logs()
    }

    /// The manifest the run is pinned to: its own verified copy, not the newest one.
    pub fn manifest(&self) -> &Manifest {
        &self.manifest
    }

    /// The printer's install guide from the run's own manifest, else the generic one.
    pub fn guide(&self) -> String {
        self.printer_doc()
    }

    pub fn save(&self, dir: &Path) -> io::Result<()> {
        run_state::save(&self.state, dir)
    }

    pub fn load(dir: &Path, run_id: &str) -> io::Result<RunState> {
        run_state::load(dir, run_id)
    }

    pub fn list_unfinished(dir: &Path) -> Vec<RunState> {
        run_state::list_unfinished(dir)
    }

    /// Runs steps from the current one until one needs the user, reports progress, or the run
    /// ends. `input` answers the prompt the previous call returned. After `Failed`, the next
    /// call retries the failed step.
    pub async fn advance(&mut self, input: Option<Input>) -> Event {
        // A stop asked of work that then failed, or just as it came to ask something, is not
        // about what the user does next.
        let goes_on = input.as_ref().is_some_and(|i| !matches!(i, Input::Cancel));
        if goes_on || matches!(self.state.status, RunStatus::Failed { .. }) {
            self.live.drop_stop();
        }
        self.show_standing();
        self.live.under_way(true);
        let event = self.advance_steps(input).await;
        self.show_standing();
        self.live.under_way(matches!(event, Event::Progress { .. }));
        event
    }

    /// Tells the busy view whether the printer has been changed or has a service stopped.
    fn show_standing(&self) {
        self.live.standing(
            self.state.committed,
            self.state.moonraker_stopped.is_some() || self.state.helix_stopped.is_some(),
        );
    }

    /// The user asked to stop and the printer is still as the run found it. A request made too
    /// late, or while a service is stopped there or the panel is being written, does not end it.
    fn stop_now(&mut self) -> bool {
        if !self.live.stop_asked() {
            return false;
        }
        if self.state.committed {
            self.live.drop_stop();
            self.log(
                self.state.step_index,
                "stop ignored: the printer has already been changed".into(),
            );
            return false;
        }
        self.state.moonraker_stopped.is_none()
            && self.state.helix_stopped.is_none()
            && !self.session.flash_running()
    }

    async fn advance_steps(&mut self, mut input: Option<Input>) -> Event {
        match &self.state.status {
            RunStatus::Done => return Event::Done,
            RunStatus::Refused {
                doc,
                reason,
                cancelled,
            } => {
                return Event::Refused {
                    doc: doc.clone(),
                    reason: reason.clone(),
                    cancelled: *cancelled,
                }
            }
            RunStatus::Running | RunStatus::Failed { .. } => {}
        }
        if let Some(e) = self.manifest_error.clone() {
            self.log(
                self.state.step_index,
                format!("the run's manifest copy did not verify: {e}"),
            );
            return self.manifest_changed();
        }
        let manifest = self.manifest.clone();
        let Some(steps) = manifest.recipes.get(&self.state.recipe_id) else {
            let reason = format!("recipe {} is not in the manifest", self.state.recipe_id);
            return self.fail(reason, None);
        };
        if !self.pinned_to(steps) {
            return self.manifest_changed();
        }
        if matches!(input, Some(Input::Cancel)) {
            // A write stopped part way leaves the panel unbootable and its port held open, so a
            // running one is followed to its end instead. Moonraker a backup or restore stopped
            // is started again before the run may end.
            if self.state.moonraker_stopped.is_some() {
                self.log(
                    self.state.step_index,
                    "cancel ignored: Moonraker is stopped and must be started again first".into(),
                );
                input = None;
            } else if !self.session.flash_running() {
                return self.cancel(&manifest).await;
            } else {
                self.log(
                    self.state.step_index,
                    "cancel ignored: the panel is being written and must finish".into(),
                );
                input = None;
            }
        }
        // A retry may come much later, after the address has moved to another printer.
        if matches!(self.state.status, RunStatus::Failed { .. }) {
            self.state.fresh.clear();
            self.replayed_for = None;
            self.progress_floor = None;
        }
        self.state.status = RunStatus::Running;

        // Moonraker left stopped by a backup or restore that is no longer under way (the app
        // closed, or the step failed) is started again before any step runs.
        if self.state.moonraker_stopped.is_some() && !self.session.backup_holds_moonraker() {
            if let Some(ev) = self
                .restart_held_moonraker(&manifest, steps.len(), input.take())
                .await
            {
                return ev;
            }
        }
        if self.state.helix_stopped.is_some() && !self.session.restore_holds_helix() {
            if let Some(ev) = self
                .restart_held_helix(&manifest, steps.len(), input.take())
                .await
            {
                return ev;
            }
        }

        loop {
            if self.stop_now() {
                return self.cancel(&manifest).await;
            }
            let index = self.state.step_index;
            let Some(step) = steps.get(index) else {
                if index > steps.len() {
                    let reason = format!("the saved run is at step {index} of {}", steps.len());
                    return self.fail(reason, None);
                }
                self.state.status = RunStatus::Done;
                self.log(index, "recipe complete".into());
                self.end_of_run(&manifest).await;
                return self.persist(Event::Done);
            };

            // Re-identifying: only the probes run on the way back to the step that needs them.
            if let Some(until) = self.state.replay_until {
                if index >= until {
                    self.state.replay_until = None;
                } else if !matches!(step, Step::Probe { .. }) {
                    self.state.step_index += 1;
                    continue;
                }
            }

            // A recorded job is followed rather than run again, so there is nothing to ask.
            if self.calls == 0
                && self.state.started_step == Some(index)
                && !step.is_idempotent()
                && self.state.job.is_none()
            {
                match input.take() {
                    Some(Input::Choice(c)) if c == RERUN => self.first_attempt = None,
                    Some(Input::Choice(c)) if c == STOP => {
                        let reason = "stopped: this step may already have run on the printer";
                        return self.fail(reason.into(), None);
                    }
                    _ => return self.persist(Event::NeedInput(rerun_prompt())),
                }
            }

            // The committing step acts on the identification made before it; every later step
            // that acts needs the printer identified again (`RunState::fresh`).
            // When it has not been, the probes since the last commit or wait (idempotent) run
            // again once, then this step is reconsidered.
            if self.state.committed
                && step.acts_on_printer()
                && !step.commits()
                && !identify::answers_as(&manifest, &self.state.printer_id, &self.state.fresh)
            {
                match probes_since_boundary(steps, index) {
                    Some(start) if self.replayed_for != Some(index) => {
                        self.replayed_for = Some(index);
                        self.state.replay_until = Some(index);
                        self.state.fresh.clear();
                        self.state.step_index = start;
                        self.calls = 0;
                        self.log(
                            index,
                            "probing the printer again before acting on it".into(),
                        );
                        continue;
                    }
                    _ => return self.not_reidentified(&manifest),
                }
            }

            // Recorded on disk before the step acts, so a crash inside it resumes as committed.
            let mut changed = false;
            if step.commits() && !self.state.committed && commits_on(step, input.as_ref()) {
                self.state.committed = true;
                self.state.fresh.clear();
                self.log(index, "passed the point of no return".into());
                changed = true;
            }
            if self.state.started_step != Some(index) {
                self.state.started_step = Some(index);
                self.first_attempt = Some(index);
                changed = true;
            }
            if changed {
                if let Err(e) = self.autosave() {
                    return self.fail(format!("could not save install progress: {e}"), None);
                }
            }

            self.show_standing();
            let listed_installed = self.state.facts.get(INSTALLED_FACT) == Some(&Value::Bool(true));
            let outcome = self.run_step(&manifest, step, input.take()).await;
            self.calls += 1;
            if std::mem::take(&mut self.session.nothing_sent) && self.first_attempt == Some(index) {
                self.state.started_step = None;
                if step.commits() && self.state.committed {
                    self.state.committed = false;
                    self.log(index, "nothing was sent: the printer is as it was".into());
                }
            }
            // Everything so far only looked at the printer or prepared the change, so a stop
            // asked meanwhile wins over going on, and over the failure it caused.
            if !matches!(
                outcome,
                StepOutcome::Refused { .. } | StepOutcome::Complete { .. }
            ) && self.stop_now()
            {
                self.session.commit_requested = false;
                self.state.started_step = None;
                return self.cancel(&manifest).await;
            }
            if std::mem::take(&mut self.session.commit_requested) && !self.state.committed {
                self.state.committed = true;
                self.state.fresh.clear();
                self.log(index, "passed the point of no return".into());
                if let Err(e) = self.autosave() {
                    // Nothing was changed yet: the prepared flash lets the panel go unwritten.
                    self.session.release_flash().await;
                    return self.fail(format!("could not save install progress: {e}"), None);
                }
            }
            // A step that commits itself and stopped before it did changed nothing, so running
            // it again needs no "may already have run" question.
            if !self.state.committed
                && matches!(
                    step,
                    Step::SerialFlash { .. }
                        | Step::HelixInstall { .. }
                        | Step::RestoreBackup { .. }
                )
                && matches!(
                    outcome,
                    StepOutcome::Failed { .. } | StepOutcome::Refused { .. }
                )
            {
                self.state.started_step = None;
            }
            match outcome {
                StepOutcome::Done => {
                    if step.commits() && self.state.identity.is_none() {
                        self.record_identity(index);
                    }
                    // The printer may have restarted while the step waited: what was probed
                    // before it may describe another machine now answering at the address.
                    if self.state.committed && matches!(step, Step::WaitFor { .. }) {
                        self.state.fresh.clear();
                    }
                    self.log(index, format!("{}: done", step.type_name()));
                    self.state.step_index += 1;
                    self.state.started_step = None;
                    self.calls = 0;
                    if let Err(e) = self.autosave() {
                        let reason = format!("could not save install progress: {e}");
                        return self.fail(reason, None);
                    }
                    if matches!(step, Step::Probe { .. }) && !self.state.committed {
                        if listed_installed {
                            if let Some(ev) = self.lost_listed_install(&manifest, step, index) {
                                return ev;
                            }
                        }
                        if let Some(ev) = self.switch_recipe(&manifest, &steps[..=index]) {
                            return ev;
                        }
                    }
                }
                StepOutcome::NeedInput(prompt) => return self.persist(Event::NeedInput(prompt)),
                StepOutcome::Progress {
                    title,
                    detail,
                    fraction,
                } => {
                    let fraction = self.never_backwards(index, fraction);
                    return self.persist(Event::Progress {
                        step: index,
                        total: steps.len(),
                        title,
                        detail,
                        fraction,
                        busy: None,
                    });
                }
                StepOutcome::Refused { doc, reason } if !self.state.committed => {
                    return self.refuse(doc, reason)
                }
                StepOutcome::Refused { doc, reason } => return self.fail(reason, Some(doc)),
                StepOutcome::Failed { reason, help } => return self.fail(reason, help),
                StepOutcome::Complete { note, kind } => {
                    self.log(index, format!("{}{note}", kind.label()));
                    self.state.done_note = Some(note);
                    self.state.done_kind = Some(kind);
                    self.state.status = RunStatus::Done;
                    self.state.step_index = steps.len();
                    self.state.started_step = None;
                    self.calls = 0;
                    self.end_of_run(&manifest).await;
                    return self.persist(Event::Done);
                }
            }
        }
    }

    /// True when the run belongs to this manifest and recipe. A run that has not started is
    /// pinned to them here; one part-way through without a pin cannot be trusted.
    fn pinned_to(&mut self, steps: &[Step]) -> bool {
        let manifest = &self.manifest.sha256;
        let recipe = recipe_sha256(steps);
        match (&self.state.manifest_sha256, &self.state.recipe_sha256) {
            (Some(m), Some(r)) => m == manifest && *r == recipe,
            (None, None) if self.state.step_index == 0 && !self.state.committed => {
                self.state.manifest_sha256 = Some(manifest.clone());
                self.state.recipe_sha256 = Some(recipe);
                true
            }
            _ => false,
        }
    }

    fn manifest_changed(&mut self) -> Event {
        let doc = self.printer_doc();
        if self.state.committed {
            let help = format!(
                "The installer's printer data changed mid-install; follow the recovery guide: {doc}"
            );
            self.fail(
                "the installer's printer data changed since this install started".into(),
                Some(help),
            )
        } else {
            self.refuse(
                doc,
                "the installer's printer data changed; start again".into(),
            )
        }
    }

    /// Before the point of no return, facts a probe added can change which recipe the printer
    /// needs (an install that finds HelixScreen already there becomes an update). The run then
    /// moves to that recipe, skipping its leading steps that equal the steps already `done`,
    /// and the switch is reported as progress; facts that leave the printer no recipe refuse
    /// the run. Only a run on one of the printer's own install or update recipes switches, so a
    /// restore stays a restore. After the commit the recipe never changes.
    fn switch_recipe(&mut self, manifest: &Manifest, done: &[Step]) -> Option<Event> {
        let printer = manifest
            .printers
            .iter()
            .find(|p| p.id == self.state.printer_id)?;
        if !printer
            .recipes
            .iter()
            .any(|c| c.recipe == self.state.recipe_id)
        {
            return None;
        }
        let (state, to) = match identify::choose_for(manifest, &printer.id, &self.state.facts)? {
            Identified::Recipe {
                state, recipe_id, ..
            } => (state, recipe_id),
            Identified::Refuse { doc, reason, .. } => return Some(self.refuse(doc, reason)),
            Identified::Ambiguous { .. } => return None,
        };
        if to == self.state.recipe_id {
            return None;
        }
        let steps = manifest.recipes.get(&to)?;
        let resume = done
            .iter()
            .zip(steps)
            .take_while(|(a, b)| same_step(a, b))
            .count();
        let from = std::mem::replace(&mut self.state.recipe_id, to.clone());
        self.state.recipe_sha256 = Some(recipe_sha256(steps));
        self.state.step_index = resume;
        let title = match state {
            StartState::Helix(_) => "HelixScreen is already installed; switching to update",
            _ => {
                "This printer is set up differently than it first looked; switching how to install"
            }
        };
        self.log(resume, format!("{title} (recipe {from} -> {to})"));
        Some(self.persist(Event::Progress {
            step: resume,
            total: steps.len(),
            title: title.into(),
            detail: None,
            fraction: None,
            busy: None,
        }))
    }

    /// A probe before the commit that answers "not installed" for a printer whose earlier
    /// answers said HelixScreen is installed checked a narrower place than they did, so neither
    /// answer is trusted: the run stops with the printer's guide, neither claiming HelixScreen
    /// is missing nor switching to an install recipe. Only a run on one of the printer's own
    /// install or update recipes is held to this; a restore or removal acts either way.
    fn lost_listed_install(
        &mut self,
        manifest: &Manifest,
        step: &Step,
        index: usize,
    ) -> Option<Event> {
        if self.state.facts.get(INSTALLED_FACT) != Some(&Value::Bool(false)) {
            return None;
        }
        let printer = manifest
            .printers
            .iter()
            .find(|p| p.id == self.state.printer_id)?;
        if !printer
            .recipes
            .iter()
            .any(|c| c.recipe == self.state.recipe_id)
        {
            return None;
        }
        let probe = match step.probe() {
            Some(Probe::Ssh { ssh, .. }) => format!("`{ssh}`"),
            Some(other) => format!("{other:?}"),
            None => String::new(),
        };
        self.log(
            index,
            format!(
                "{INSTALLED_FACT}: true from {}; false from probe {probe}",
                installed_sources(&self.state.facts)
            ),
        );
        let name = manifest.run_printer_name(&self.state.printer_id, &self.state.models);
        let reason = format!(
            "This printer reported HelixScreen as installed when it was found, but the update \
             couldn't find it where it looks on {}. If you just removed HelixScreen, restart the \
             printer and try again. Otherwise the guide shows how to update it by hand.",
            identify::a_or_an(&name)
        );
        let doc = self.printer_doc();
        Some(self.refuse(doc, reason))
    }

    /// Stops a committed run whose printer has not been identified again since the commit or
    /// its last restart, before the step sends it anything.
    fn not_reidentified(&mut self, manifest: &Manifest) -> Event {
        let name = manifest.run_printer_name(&self.state.printer_id, &self.state.models);
        let reason = format!(
            "the installer cannot confirm this is still the {name} the install started on: \
             nothing it reported since the point of no return or its last restart identifies it, \
             so nothing more is sent to it"
        );
        let doc = self.printer_doc();
        self.fail(reason, Some(doc))
    }

    /// Captures the facts that name the printer, for re-identification after the commit.
    fn record_identity(&mut self, index: usize) {
        let identity: Facts = IDENTITY_KEYS
            .iter()
            .filter_map(|k| self.state.facts.get(*k).map(|v| (k.to_string(), v.clone())))
            .collect();
        if identity.is_empty() {
            self.log(
                index,
                "no model or serial is known at the point of no return; the printer cannot be re-identified".into(),
            );
        }
        self.state.identity = Some(identity);
    }

    async fn run_step(
        &mut self,
        manifest: &Manifest,
        step: &Step,
        input: Option<Input>,
    ) -> StepOutcome {
        if self.calls == 0 {
            self.session.begin_step();
        }
        let steps = manifest
            .recipes
            .get(&self.state.recipe_id)
            .map_or(&[][..], Vec::as_slice);
        self.live
            .enter_step(busy::plan(steps), self.state.step_index, step.expected_s());
        let handler = self.handlers.get(step.type_name()).cloned();
        let mut ctx = self.step_ctx(manifest);
        match handler {
            Some(h) => h.run(&mut ctx, step, input).await,
            None => steps::run_builtin(&mut ctx, step, input).await,
        }
    }

    fn step_ctx<'a>(&'a mut self, manifest: &'a Manifest) -> StepCtx<'a> {
        StepCtx {
            env: &self.env,
            manifest,
            host: &self.state.host,
            facts: &mut self.state.facts,
            fresh: &mut self.state.fresh,
            job: &mut self.state.job,
            cache_dir: self.cache_dir.as_deref(),
            backups: self.backups.as_ref(),
            channel_override: self.channel_override,
            release_keys: &self.release_keys,
            calls: self.calls,
            committed: self.state.committed,
            identity: self.state.identity.as_ref(),
            log: &mut self.state.log,
            finish_notes: &mut self.state.finish_notes,
            step: self.state.step_index,
            printer_id: &self.state.printer_id,
            models: &self.state.models,
            run_id: &self.state.run_id,
            recipe: manifest
                .recipes
                .get(&self.state.recipe_id)
                .map_or(&[], Vec::as_slice),
            session: &mut self.session,
            moonraker_stopped: &mut self.state.moonraker_stopped,
            helix_stopped: &mut self.state.helix_stopped,
            kept_db: &mut self.state.kept_db,
            live: &self.live,
        }
    }

    /// Starts Moonraker that a backup or restore left stopped, signing in first when the run
    /// holds no login. `None` once it runs again and the run may go on.
    async fn restart_held_moonraker(
        &mut self,
        manifest: &Manifest,
        total: usize,
        input: Option<Input>,
    ) -> Option<Event> {
        let mut ctx = self.step_ctx(manifest);
        let outcome = steps::backup::restart_held_moonraker(&mut ctx, input).await?;
        if matches!(
            outcome,
            StepOutcome::Failed { .. } | StepOutcome::Refused { .. }
        ) {
            self.restart_failed();
        }
        self.restarted(total, outcome)
    }

    /// Starts HelixScreen that a restore left stopped, as `restart_held_moonraker` does.
    async fn restart_held_helix(
        &mut self,
        manifest: &Manifest,
        total: usize,
        input: Option<Input>,
    ) -> Option<Event> {
        let mut ctx = self.step_ctx(manifest);
        let outcome = steps::backup::restart_held_helix(&mut ctx, input).await?;
        self.restarted(total, outcome)
    }

    fn restarted(&mut self, total: usize, outcome: StepOutcome) -> Option<Event> {
        let index = self.state.step_index;
        match outcome {
            StepOutcome::NeedInput(prompt) => Some(self.persist(Event::NeedInput(prompt))),
            StepOutcome::Progress { title, detail, .. } => {
                if let Err(e) = self.autosave() {
                    return Some(self.fail(format!("could not save install progress: {e}"), None));
                }
                Some(self.with_busy(Event::Progress {
                    step: index,
                    total,
                    title,
                    detail,
                    fraction: None,
                    busy: None,
                }))
            }
            StepOutcome::Failed { reason, help } => Some(self.fail(reason, help)),
            StepOutcome::Refused { doc, reason } => Some(self.fail(reason, Some(doc))),
            StepOutcome::Done | StepOutcome::Complete { .. } => None,
        }
    }

    fn restart_failed(&mut self) {
        if let Some(hold) = self.state.moonraker_stopped.as_mut() {
            hold.restart_failed = true;
        }
    }

    /// The user says Moonraker runs again, started by hand after the installer could not start
    /// it: the run no longer holds it. Refused until a start by the installer has failed.
    pub fn forget_moonraker_hold(&mut self) -> Result<(), String> {
        match &self.state.moonraker_stopped {
            None => return Err("this run has not left Moonraker stopped".into()),
            Some(h) if !h.restart_failed => {
                return Err(
                    "the installer has not tried to start Moonraker again yet; continue the run \
                     first"
                        .into(),
                )
            }
            Some(_) => {}
        }
        let hold = self.state.moonraker_stopped.take();
        self.show_standing();
        let start = hold.map(|h| h.start).unwrap_or_default();
        self.log(
            self.state.step_index,
            format!("the user started Moonraker by hand ({start})"),
        );
        self.autosave()
            .map_err(|e| format!("could not save install progress: {e}"))
    }

    /// Removes what the run left on the printer for a later step (see `steps::end_of_run`).
    async fn end_of_run(&mut self, manifest: &Manifest) {
        let mut ctx = self.step_ctx(manifest);
        steps::end_of_run(&mut ctx).await;
    }

    /// `fraction`, raised to the most `step` has reported. A step that has reported a fraction
    /// keeps showing one.
    fn never_backwards(&mut self, step: usize, fraction: Option<f32>) -> Option<f32> {
        let floor = self
            .progress_floor
            .filter(|(s, _)| *s == step)
            .map(|(_, f)| f);
        let shown = match (fraction, floor) {
            (Some(f), Some(m)) => Some(f.max(m)),
            (None, m) => m,
            (f, None) => f,
        };
        if let Some(f) = shown {
            self.progress_floor = Some((step, f));
        }
        shown
    }

    fn printer_doc(&self) -> String {
        self.manifest
            .printers
            .iter()
            .find(|p| p.id == self.state.printer_id)
            .map_or_else(
                || GENERIC_REFUSE_DOC.to_string(),
                |p| p.fallback.doc.clone(),
            )
    }

    /// Ends the run at the user's word, first clearing up what it was in the middle of: a panel
    /// held open, a half-made backup, and a dry run and its files on the printer.
    async fn cancel(&mut self, manifest: &Manifest) -> Event {
        self.live.drop_stop();
        self.session.release_flash().await;
        if !self.state.committed && self.session.backup_on_printer() {
            let mut ctx = self.step_ctx(manifest);
            steps::backup_stopped(&mut ctx).await;
        }
        self.session.drop_step_work();
        if !self.state.committed && self.session.signed_in() {
            let mut ctx = self.step_ctx(manifest);
            steps::stopped_early(&mut ctx).await;
        }
        let doc = self.printer_doc();
        if self.state.committed {
            self.fail("cancelled after the printer was changed".into(), Some(doc))
        } else {
            self.end_refused(
                doc,
                "cancelled; nothing on the printer was changed".into(),
                true,
            )
        }
    }

    fn refuse(&mut self, doc: String, reason: String) -> Event {
        self.end_refused(doc, reason, false)
    }

    fn end_refused(&mut self, doc: String, reason: String, cancelled: bool) -> Event {
        self.log(self.state.step_index, format!("refused: {reason}"));
        self.state.status = RunStatus::Refused {
            doc: doc.clone(),
            reason: reason.clone(),
            cancelled,
        };
        self.persist(Event::Refused {
            doc,
            reason,
            cancelled,
        })
    }

    fn fail(&mut self, reason: String, help: Option<String>) -> Event {
        let step = self.state.step_index;
        self.log(step, format!("failed: {reason}"));
        self.calls = 0;
        self.state.status = RunStatus::Failed {
            reason: reason.clone(),
            help: help.clone(),
        };
        self.persist(Event::Failed {
            committed: self.state.committed,
            step,
            reason,
            help,
        })
    }

    /// Saves if autosave is on. A save error replaces `event`: the UI must not report progress
    /// that would be lost if the app closed now.
    fn persist(&mut self, event: Event) -> Event {
        let event = self.with_busy(event);
        let Err(e) = self.autosave() else {
            return event;
        };
        let reason = format!("could not save install progress: {e}");
        if !self.state.status.is_finished() {
            self.state.status = RunStatus::Failed {
                reason: reason.clone(),
                help: None,
            };
        }
        Event::Failed {
            committed: self.state.committed,
            step: self.state.step_index,
            reason,
            help: None,
        }
    }

    /// Fills in a progress event's busy view, and keeps the current stage's start with the run
    /// so a reopened run counts from it.
    fn with_busy(&mut self, event: Event) -> Event {
        self.state.stage_since = self.live.since();
        match event {
            Event::Progress {
                step,
                total,
                title,
                detail,
                fraction,
                busy: None,
            } => {
                self.live.doing_if_unnamed(&title);
                Event::Progress {
                    step,
                    total,
                    title,
                    detail,
                    fraction,
                    busy: self.live.snapshot(),
                }
            }
            e => e,
        }
    }

    fn autosave(&self) -> io::Result<()> {
        match &self.autosave {
            Some(dir) => run_state::save(&self.state, dir),
            None => Ok(()),
        }
    }

    fn log(&mut self, step: usize, text: String) {
        self.state.log.push(LogEntry {
            at_unix: unix_secs(&self.env),
            step,
            text,
        });
    }
}

const INSTALLED_FACT: &str = "helix_installed";

/// Which of the printer's answers said HelixScreen is installed, for the run log.
fn installed_sources(f: &Facts) -> String {
    let mut from = Vec::new();
    if f.get("services")
        .and_then(Value::as_array)
        .is_some_and(|a| a.iter().any(|s| s == "helixscreen"))
    {
        from.push("Moonraker's service list");
    }
    if f.get(steps::probe::UPDATE_ENTRY_FACT) == Some(&Value::Bool(true)) {
        from.push("Moonraker's update manager");
    }
    if f.contains_key("helix_version") {
        from.push("its reported version");
    }
    if from.is_empty() {
        "the printer's earlier answers".into()
    } else {
        from.join(", ")
    }
}

/// Where re-identifying for the step at `index` starts: just after the last commit or
/// `wait_for` before it, when a probe lies between. `None` when none does.
fn probes_since_boundary(steps: &[Step], index: usize) -> Option<usize> {
    let start = steps[..index]
        .iter()
        .rposition(|s| s.commits() || matches!(s, Step::WaitFor { .. }))
        .map_or(0, |b| b + 1);
    steps[start..index]
        .iter()
        .any(|s| matches!(s, Step::Probe { .. }))
        .then_some(start)
}

const RERUN: &str = "retry";
const STOP: &str = "stop";

fn rerun_prompt() -> Prompt {
    let choice = |value: &str, label: &str| Choice {
        value: value.into(),
        label: label.into(),
        image: None,
        detail: None,
    };
    Prompt::Ask {
        detail: None,
        question: "This step may already have run on the printer. Run it again?".into(),
        choices: vec![choice(RERUN, "Run it again"), choice(STOP, "Stop")],
    }
}

/// When a committing step passes the point of no return: a step that only asks the user
/// commits on the answer that tells the installer to act; `serial_flash` and `helix_install`
/// commit themselves once their checks pass, just before they first change the printer
/// (`StepCtx::commit_before_acting`); every other step as it starts.
fn commits_on(step: &Step, input: Option<&Input>) -> bool {
    match step {
        Step::SerialFlash { .. } | Step::HelixInstall { .. } | Step::RestoreBackup { .. } => false,
        Step::Info { .. } | Step::UserAction { .. } => matches!(input, Some(Input::Next)),
        Step::Ask { choices, .. } => {
            matches!(input, Some(Input::Choice(c)) if choices.iter().any(|x| x.value == *c))
        }
        _ => true,
    }
}

pub(crate) fn unix_secs(env: &Env) -> u64 {
    env.clock
        .now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

/// Two recipe steps that do the same thing: equal type and arguments.
fn same_step(a: &Step, b: &Step) -> bool {
    match (serde_json::to_value(a), serde_json::to_value(b)) {
        (Ok(a), Ok(b)) => a == b,
        _ => false,
    }
}
