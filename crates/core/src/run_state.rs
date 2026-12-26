// SPDX-License-Identifier: GPL-3.0-or-later

//! What a run has done so far, written to disk after every step so an install outlives the app.
//! Nothing in this tree may hold a secret: the SSH password lives only in the runner's memory.

use crate::cache::sha256_hex;
use crate::facts::Facts;
use crate::fs_atomic::write_atomic;
use crate::keys::ListKeys;
use crate::manifest::{verify_and_parse, Manifest, Step};
use crate::transport::{Host, RemoteJob};
use serde::{Deserialize, Serialize};
use std::io;
use std::path::{Path, PathBuf};

/// Facts that name the physical printer. Once the point of no return is passed, a probe that
/// reports a different value for any of them means the install is talking to another printer.
pub const IDENTITY_KEYS: [&str; 2] = ["model", "serial"];

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum RunStatus {
    #[default]
    Running,
    Done,
    Refused {
        doc: String,
        reason: String,
        /// The user stopped the run before it changed the printer.
        #[serde(default)]
        cancelled: bool,
    },
    /// Stopped at `step_index`; the next advance retries that step.
    Failed {
        reason: String,
        help: Option<String>,
    },
}

impl RunStatus {
    /// Done and Refused runs have nothing left to resume.
    pub fn is_finished(&self) -> bool {
        matches!(self, RunStatus::Done | RunStatus::Refused { .. })
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LogEntry {
    pub at_unix: u64,
    pub step: usize,
    pub text: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RunState {
    pub run_id: String,
    pub printer_id: String,
    pub recipe_id: String,
    /// Every step talks to this host and no other.
    pub host: Host,
    /// The step that runs next.
    pub step_index: usize,
    pub facts: Facts,
    /// Set once the recipe has passed its point of no return.
    pub committed: bool,
    /// The `IDENTITY_KEYS` facts as they stood when the committing step completed.
    #[serde(default)]
    pub identity: Option<Facts>,
    /// After the commit: what probes have returned since the commit or the last `wait_for`.
    /// Every other fact may describe the printer as it was before it changed or restarted, so
    /// re-identification reads only these.
    #[serde(default)]
    pub fresh: Facts,
    /// While the probes since the last commit or wait are re-run to identify the printer again:
    /// the step that needs them, which every non-probe step before it is skipped to reach.
    #[serde(default)]
    pub replay_until: Option<usize>,
    /// sha256 of the manifest and of the recipe's canonical JSON the run started with. A run
    /// only continues against the same recipe it was planned with.
    #[serde(default)]
    pub manifest_sha256: Option<String>,
    #[serde(default)]
    pub recipe_sha256: Option<String>,
    /// The step that was dispatched and has not completed: if it is still current when the run
    /// resumes or retries, it may already have acted on the printer.
    #[serde(default)]
    pub started_step: Option<usize>,
    /// A detached job on the printer that the current step is following.
    pub job: Option<RemoteJob>,
    pub log: Vec<LogEntry>,
    #[serde(default)]
    pub status: RunStatus,
    /// Why a run that ended before its last step is done, for the finish screen
    /// ("1.1.0 is installed, and the newest stable release is 1.1.0").
    #[serde(default)]
    pub done_note: Option<String>,
    /// What kind of ending `done_note` describes.
    #[serde(default)]
    pub done_kind: Option<DoneKind>,
    /// Lines the finish screen adds about what the run kept for the user.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub finish_notes: Vec<FinishNote>,
    /// Set while a backup or restore has Moonraker stopped, or is about to stop it: a run
    /// reopened with this set starts Moonraker again before anything else.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub moonraker_stopped: Option<MoonrakerHold>,
    /// Set while a restore has HelixScreen stopped, or is about to stop it: the command that
    /// starts it again, run before anything else when the run is retried or reopened.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub helix_stopped: Option<String>,
    /// The names this run's restores moved the printer's database files aside under, the first
    /// attempt's first: the user is pointed at those, since a retry moves aside only what the
    /// earlier attempt wrote. A restore that finishes deletes them all.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub kept_db: Vec<String>,
    /// The recipe installs, updates or removes HelixScreen, so finishing it settles what an
    /// earlier such run left part way.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub changes_helixscreen: bool,
    /// Every model the printer could be, when the run started without the user picking one
    /// (a removal or backup shared by all of them); the run is named by them all.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub models: Vec<String>,
    /// The model HelixScreen's printer database named the printer when the run started, as its
    /// card in the printer list did.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// The pictures its card tried, in the order it tried them.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub photos: Vec<String>,
    /// When the stage the run screen shows as current began.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stage_since: Option<crate::busy::StageSince>,
}

/// Moonraker stopped by a backup or restore, and how to start it again.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MoonrakerHold {
    /// The recipe's command that starts Moonraker.
    pub start: String,
    /// The printer's database files a restore moved aside, under the names they are kept as.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub kept_db: Vec<String>,
    /// Set while a restore has not finished writing the database: Moonraker starts only once
    /// the database is put back as it was.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub db_undo: Option<crate::backup::DbUndo>,
    /// Starting it again has failed at least once: the user may say they started it by hand.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub restart_failed: bool,
}

/// One line for the finish screen, from the step that wrote it: a step run again replaces its
/// own line.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FinishNote {
    pub step: usize,
    pub text: String,
    /// Something did not go as planned and the user should look.
    pub warn: bool,
    /// A folder the line is about, shown on its own so it can be selected and copied whole.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    /// `path` is a folder on the printer: the run wrote it there.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub on_printer: bool,
}

/// Why a run ended before its last step.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DoneKind {
    /// HelixScreen was already current; nothing on the printer changed.
    UpToDate,
    /// The install finished with something for the user to check.
    Note,
}

impl DoneKind {
    /// How the run log introduces the note.
    pub fn label(self) -> &'static str {
        match self {
            DoneKind::UpToDate => "HelixScreen is up to date: ",
            DoneKind::Note => "",
        }
    }
}

impl RunState {
    pub fn new(
        run_id: impl Into<String>,
        printer_id: impl Into<String>,
        recipe_id: impl Into<String>,
        host: Host,
        facts: Facts,
    ) -> RunState {
        RunState {
            run_id: run_id.into(),
            printer_id: printer_id.into(),
            recipe_id: recipe_id.into(),
            host,
            step_index: 0,
            facts,
            committed: false,
            identity: None,
            fresh: Facts::new(),
            replay_until: None,
            manifest_sha256: None,
            recipe_sha256: None,
            started_step: None,
            job: None,
            log: Vec::new(),
            status: RunStatus::Running,
            done_note: None,
            finish_notes: Vec::new(),
            done_kind: None,
            moonraker_stopped: None,
            helix_stopped: None,
            kept_db: Vec::new(),
            changes_helixscreen: false,
            models: Vec::new(),
            model: None,
            photos: Vec::new(),
            stage_since: None,
        }
    }
}

/// sha256 of the recipe's JSON. Serialization is deterministic (declared field order, sorted
/// maps), so the same steps always hash the same.
pub fn recipe_sha256(steps: &[Step]) -> String {
    sha256_hex(&serde_json::to_vec(steps).unwrap_or_default())
}

/// The run id becomes a file name, so it may not name a path.
fn state_path(dir: &Path, run_id: &str) -> io::Result<PathBuf> {
    let plain = !run_id.is_empty()
        && run_id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_');
    if !plain {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("run id {run_id:?} is not a plain name"),
        ));
    }
    Ok(dir.join(format!("{run_id}.json")))
}

/// Writes `<dir>/<run_id>.json` atomically, so a crash mid-write leaves the previous state.
pub(crate) fn save(state: &RunState, dir: &Path) -> io::Result<()> {
    let path = state_path(dir, &state.run_id)?;
    let json = serde_json::to_vec_pretty(state).map_err(io::Error::other)?;
    std::fs::create_dir_all(dir)?;
    write_atomic(&path, &json)
}

/// The run's own copy of the signed manifest it started with:
/// `<dir>/<run_id>.manifest.json` and its signatures, `.sig`.
fn manifest_paths(dir: &Path, run_id: &str) -> io::Result<(PathBuf, PathBuf)> {
    state_path(dir, run_id)?;
    Ok((
        dir.join(format!("{run_id}{MANIFEST_SUFFIX}")),
        dir.join(format!("{run_id}{MANIFEST_SUFFIX}.sig")),
    ))
}

const MANIFEST_SUFFIX: &str = ".manifest.json";

pub(crate) fn save_manifest(dir: &Path, run_id: &str, bytes: &[u8], sig: &str) -> io::Result<()> {
    let (manifest, sig_path) = manifest_paths(dir, run_id)?;
    std::fs::create_dir_all(dir)?;
    write_atomic(&manifest, bytes)?;
    write_atomic(&sig_path, sig.as_bytes())
}

/// Re-verifies the run's manifest copy; any problem reading or verifying it is an error.
pub(crate) fn load_manifest(
    dir: &Path,
    run_id: &str,
    keys: &ListKeys,
    app_version: &str,
) -> Result<Manifest, String> {
    let (manifest, sig_path) = manifest_paths(dir, run_id).map_err(|e| e.to_string())?;
    let bytes = std::fs::read(&manifest).map_err(|e| format!("{}: {e}", manifest.display()))?;
    let sig =
        std::fs::read_to_string(&sig_path).map_err(|e| format!("{}: {e}", sig_path.display()))?;
    verify_and_parse(&bytes, &sig, keys, app_version).map_err(|e| e.to_string())
}

pub(crate) fn load(dir: &Path, run_id: &str) -> io::Result<RunState> {
    let bytes = std::fs::read(state_path(dir, run_id)?)?;
    serde_json::from_slice(&bytes).map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))
}

/// Every readable run in `dir` that is not finished, ordered by run id. Unreadable files are
/// skipped: one corrupt run must not hide the others.
pub(crate) fn list_unfinished(dir: &Path) -> Vec<RunState> {
    unfinished_of(list(dir))
}

/// The runs worth offering again, out of every run saved: the newest that changed nothing on each
/// printer and those that changed it, until a later run finished what they left part way. A run
/// that has a service stopped on the printer always stays, and so does one that may be about
/// another printer at the same address or USB port.
fn unfinished_of(runs: Vec<RunState>) -> Vec<RunState> {
    let mut kept: Vec<RunState> = Vec::new();
    for r in runs {
        let holds = |s: &RunState| s.moonraker_stopped.is_some() || s.helix_stopped.is_some();
        let same = |s: &RunState| {
            s.host.addr == r.host.addr
                && s.host.moonraker_port == r.host.moonraker_port
                && s.printer_id == r.printer_id
                && ["serial", "mac"].iter().all(|key| {
                    match (s.facts.get(*key), r.facts.get(*key)) {
                        (Some(a), Some(b)) => a == b,
                        _ => true,
                    }
                })
        };
        // A finished restore or screen switch leaves a part-way install as it was.
        let put_right = |s: &RunState| {
            r.committed
                && (s.recipe_id == r.recipe_id || (s.changes_helixscreen && r.changes_helixscreen))
        };
        match &r.status {
            RunStatus::Refused { .. } => {}
            RunStatus::Done => {
                kept.retain(|s| !same(s) || holds(s) || (s.committed && !put_right(s)))
            }
            _ => {
                kept.retain(|s| !same(s) || s.committed || holds(s));
                kept.push(r);
            }
        }
    }
    kept
}

/// Every run saved in `dir`, oldest first.
fn list(dir: &Path) -> Vec<RunState> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut runs: Vec<RunState> = entries
        .flatten()
        .map(|e| e.path())
        .filter(|p| {
            p.extension().is_some_and(|x| x == "json")
                && !p.to_string_lossy().ends_with(MANIFEST_SUFFIX)
        })
        .filter_map(|p| std::fs::read(p).ok())
        .filter_map(|b| serde_json::from_slice::<RunState>(&b).ok())
        .collect();
    runs.sort_by(|a, b| a.run_id.cmp(&b.run_id));
    runs
}
