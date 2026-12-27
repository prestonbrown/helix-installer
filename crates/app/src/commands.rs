// SPDX-License-Identifier: GPL-3.0-or-later

//! The commands the UI calls, and the state they share.
//!
//! `AppCore` holds everything a command needs and works without Tauri, so the command layer
//! runs end to end against the core fakes in `tests/commands.rs`; the `ipc` module only adapts
//! it to `#[tauri::command]`.
//!
//! Progress is pulled, not pushed: `advance` returns one `Event` per call. A long step reports
//! `Event::Progress` and returns, and the UI calls `advance` again with no input to continue it,
//! so the window stays responsive and no event exists outside a call's answer.
//!
//! Each run's `Runner` sits behind its own `tokio::sync::Mutex` in a map keyed by run id, so a
//! slow step on one run never holds up a command about another. The answers a user types,
//! passwords included, travel as `Input` straight into the runner; nothing here prints,
//! logs or stores one.

use async_trait::async_trait;
use helix_installer_core::app_log::AppLog;
use helix_installer_core::app_update::{verify_app_update, AppBundle, VerifiedApp};
use helix_installer_core::backup::SystemDisk;
use helix_installer_core::bundle::support_bundle_with_app_log;
use helix_installer_core::busy::{Busy, Live};
use helix_installer_core::detect;
use helix_installer_core::discovery::{self, target, Candidate, SearchProgress, SearchView};
use helix_installer_core::facts::Facts;
use helix_installer_core::identify::{
    backup_for, could_be, identify, identify_as, remove_for, restore_backup_for, start_state,
    Identified, StartState,
};
use helix_installer_core::keys::{ListKeys, ReleaseKeys};
use helix_installer_core::manifest::{
    models_name, restarted_before, Channel, Cond, Manifest, ManifestCache, ManifestError, Printer,
    RestoreSel, SignedManifest, Step, Verified, WaitTarget,
};
use helix_installer_core::manifest_sig::{signatures_location, MAX_LIST_BYTES, MAX_LIST_SIG_BYTES};
use helix_installer_core::printer_db::{self, DbCache, PrinterDb};
use helix_installer_core::record::record;
use helix_installer_core::run_state::{DoneKind, FinishNote, RunState, RunStatus};
use helix_installer_core::runner::{Event, Input, Runner};
use helix_installer_core::steps::backup::{self as backup_step, BackupHost, KeptBackup};
use helix_installer_core::steps::keep_gcodes;
use helix_installer_core::steps::release;
use helix_installer_core::steps::{RESTORES_TO_FACT, UPDATED_TO_FACT};
use helix_installer_core::transport::{Env, Host, TransportError};
use helix_installer_core::version::ReleaseVersion;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::HashMap;
use std::io;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, UNIX_EPOCH};
use tokio::sync::{Mutex, MutexGuard, OwnedMutexGuard};

/// How long `discover` listens for printers.
pub const DISCOVERY_TIME: Duration = Duration::from_secs(4);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ErrorKind {
    /// No signed printer list verified, fetched or cached.
    NoPrinterList,
    /// The published printer list needs a newer installer than this one.
    TooNew,
    /// The candidate key is not one `discover` or `add_manual_host` returned.
    UnknownPrinter,
    UnknownRun,
    NotAnAddress,
    /// The network the user typed is public or wider than a /24, so it is not searched.
    NetworkRefused,
    /// The printer cannot be named from what it answers; the user must pick its model.
    ChooseModel,
    /// Identification refused this printer; `doc` is the guide to follow instead.
    Unsupported,
    /// The run's files on this computer could not be read or written.
    Storage,
    /// The run has changed the printer, so it can only be continued, never dismissed.
    RunCommitted,
    /// A backup or restore left Moonraker stopped: the run is continued to start it again.
    MoonrakerStopped,
    /// A backup kept on the printer was not deleted; `message` says why.
    NotDeleted,
    /// The installer's own update could not be downloaded; the app is unchanged.
    UpdateNotDownloaded,
    /// The installer's own update did not pass its signature check; the app is unchanged.
    UpdateRefused,
    /// No update is published for the kind of package this copy was installed from.
    UpdateByHand,
    /// The update passed its check, and putting it in place failed.
    UpdateFailed,
    /// Work on a printer is running, which a restart would cut off; the update stays on offer.
    UpdateWaits,
}

#[derive(Debug, Clone, Serialize)]
pub struct CommandError {
    pub kind: ErrorKind,
    pub message: String,
    pub doc: Option<String>,
}

impl CommandError {
    pub fn new(kind: ErrorKind, message: impl Into<String>) -> CommandError {
        CommandError {
            kind,
            message: message.into(),
            doc: None,
        }
    }
}

fn storage(e: io::Error) -> CommandError {
    CommandError::new(ErrorKind::Storage, e.to_string())
}

/// Finds printers on the network. The app uses `LanDiscovery`; tests give a fixed list.
#[async_trait]
pub trait Discovery: Send + Sync {
    /// `progress` counts the search as it runs.
    async fn discover(&self, env: &Env, progress: &SearchProgress) -> Vec<Candidate>;
}

/// mDNS, a /24 sweep and FlashForge UDP, for `DISCOVERY_TIME`.
pub struct LanDiscovery;

#[async_trait]
impl Discovery for LanDiscovery {
    async fn discover(&self, env: &Env, progress: &SearchProgress) -> Vec<Candidate> {
        discovery::discover(env, DISCOVERY_TIME, progress).await
    }
}

/// The largest update manifest read: with five platforms it is about 3 KB.
const MAX_UPDATE_MANIFEST_BYTES: usize = 64 * 1024;

/// How long a printer list fetch that found no connection waits before its one retry.
const FETCH_RETRY_DELAY: Duration = Duration::from_secs(2);

pub struct AppConfig {
    /// Runs, the download cache, the cached printer list and SSH host keys live under here.
    pub data_dir: PathBuf,
    pub env: Env,
    pub discovery: Arc<dyn Discovery>,
    /// The keys the printer list, its database and an update of this app must be signed with
    /// (`keys::PRINTER_LIST_KEYS`).
    pub list_keys: ListKeys,
    /// Where to fetch the signed printer list: an `http(s)://` URL or a file path, with its
    /// signatures at `signatures_location`. `None` uses only the cached copy.
    pub manifest_location: Option<String>,
    /// Replaces the release channel of every `helix_install` step; `None` keeps the recipes'.
    pub channel_override: Option<Channel>,
    /// The keys release lists must be signed with (`keys::RELEASE_KEYS`).
    pub release_keys: ReleaseKeys,
    pub app_version: String,
    /// The app's own log; `None` writes nothing.
    pub log: Option<Arc<AppLog>>,
}

#[derive(Debug, Clone, Serialize)]
pub struct AppInfo {
    pub version: String,
    /// What relative image paths in the printer list are relative to, when it came from a URL:
    /// the `img/` directory published beside it.
    pub image_base: Option<String>,
    /// The OS the app runs on (`macos`, `windows`, `linux`): what the screens say about
    /// permissions and drivers depends on it.
    pub platform: &'static str,
}

#[derive(Debug, Clone, Serialize)]
pub struct PrinterView {
    pub id: String,
    pub name: String,
    pub photo: Option<String>,
    pub verified: Option<Verified>,
    /// Found only by its USB id: it cannot be reached by typing an address.
    pub usb_only: bool,
    /// Where this model shows its network address, when the printer list says.
    pub address_hint: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum CandidateStatus {
    /// Identified with a recipe: `start_run` with no model starts it.
    Ready,
    /// It answers like more than one model; `choices` lists them.
    Choose,
    /// It answered, and no recipe covers it; `doc` is the guide.
    Unsupported,
    /// Nothing answered at the address; the user must pick the model.
    NoAnswer,
}

/// How the installer reaches a candidate.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Connection {
    Network,
    /// A panel plugged into this computer; `address` is its serial port.
    Usb,
}

#[derive(Debug, Clone, Serialize)]
pub struct CandidateView {
    pub key: String,
    pub address: String,
    pub connection: Connection,
    pub name: String,
    /// The first of `photos`, for callers that show one.
    pub photo: Option<String>,
    /// Pictures to try in turn: the detected model's, then the matched printer's.
    pub photos: Vec<String>,
    /// The model HelixScreen's printer database names it, when detection is sure
    /// (`detect::model`). Only a name: what the installer offers still comes from the recipes.
    pub model: Option<String>,
    pub printer_id: Option<String>,
    pub status: CandidateStatus,
    /// False when nothing at the address answered the installer's questions.
    pub answered: bool,
    /// Set when HelixScreen is already installed: its version, empty when unknown.
    pub helix_version: Option<String>,
    /// What an update of the installed HelixScreen would take, when its release lists could be
    /// read.
    pub helix_offer: Option<OfferView>,
    /// The name the printer's own system goes by (Moonraker's `hostname`), as it reports it.
    pub host_name: Option<String>,
    pub choices: Vec<PrinterView>,
    pub doc: Option<String>,
    pub reason: Option<String>,
    /// "Remove HelixScreen" is offered: HelixScreen is installed and the printer has a way back.
    pub remove: Option<RemoveView>,
    /// "Restore from a backup" is offered.
    pub restore_backup: bool,
    /// "Back up this printer" is offered.
    pub backup: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct OfferView {
    /// The newest release an update reads.
    pub newest: String,
    /// An update would install it: it is newer than the installed version.
    pub newer: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct RemoveView {
    /// What the removal puts back in HelixScreen's place, when the printer list says.
    pub restores_to: Option<String>,
    /// It only switches the printer back to its other screen: HelixScreen stays on the printer.
    pub keeps_installed: bool,
}

/// A run on an identified printer other than its install or update.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Task {
    /// Uninstall HelixScreen, backing up first.
    Remove,
    /// Write a backup this app made back to the printer.
    RestoreBackup,
    /// Back the printer up, changing nothing on it.
    Backup,
}

/// The recipe that does `task` on a printer that is any of `ids`, when they all name the same
/// one, with the first model's id; `None` when one has none or they differ.
fn shared_task(
    m: &Manifest,
    ids: &[String],
    facts: &Facts,
    task: Task,
) -> Option<(String, String)> {
    let recipe = |id: &str| {
        match task {
            Task::Remove => remove_for(m, id, facts),
            Task::RestoreBackup => restore_backup_for(m, id, facts),
            Task::Backup => backup_for(m, id, facts),
        }
        .filter(|r| m.recipes.contains_key(r))
    };
    let first = ids.first()?;
    let r = recipe(first)?;
    ids[1..]
        .iter()
        .all(|id| recipe(id).as_ref() == Some(&r))
        .then(|| (first.clone(), r))
}

/// Where a run stands, sent with every event.
#[derive(Debug, Clone, Serialize)]
pub struct RunInfo {
    pub run_id: String,
    pub printer_name: String,
    pub address: String,
    /// 0-based index of the current step.
    pub step: usize,
    pub total_steps: usize,
    /// The current step's manifest `type`, `None` past the last step.
    pub step_kind: Option<String>,
    /// How long the current step usually takes, in seconds, when the recipe says.
    pub expected_s: Option<u64>,
    pub committed: bool,
    /// The printer's install guide.
    pub guide: String,
    /// Why a run that ended early is done, for the finish screen.
    pub done_note: Option<String>,
    /// What kind of ending `done_note` describes.
    pub done_kind: Option<DoneKind>,
    /// The name the printer's own system goes by, as on its picker card.
    pub host_name: Option<String>,
    /// As `CandidateView::model`, from the card the run started from.
    pub model: Option<String>,
    /// That card's pictures to try in turn, then the run's printer's own.
    pub photos: Vec<String>,
    /// The version a finished update installed (`updated_to`).
    pub updated_to: Option<String>,
    /// Lines the finish screen adds about what the run kept, warnings marked.
    pub finish_notes: Vec<FinishNote>,
    /// Print files this run set aside on the printer and has not put back yet.
    pub set_aside: Option<SetAside>,
    /// What the run does.
    pub task: RunKind,
    /// What a removal or restore recipe puts back in HelixScreen's place, from the printer
    /// list's `restores_to`.
    pub restores_to: Option<String>,
    /// A backup or restore has Moonraker stopped: the run cannot be stopped until it runs again.
    pub moonraker_stopped: bool,
    /// The command that starts Moonraker, once the installer has failed to start it: the user
    /// may run it by hand and then forget the stopped Moonraker.
    pub moonraker_start_by_hand: Option<String>,
    /// The run has seen the printer come back from a restart it made.
    pub restarted: bool,
    /// The run has seen HelixScreen running on the printer.
    pub running: bool,
    /// The step checks something the user can put right, and says how.
    pub fixable: bool,
}

/// What a run does, from the recipe it runs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum RunKind {
    /// Puts HelixScreen on the printer.
    Install,
    /// Updates the HelixScreen on it.
    Update,
    /// Takes HelixScreen off, back to what the printer ran before.
    Remove,
    /// Shows the printer's other screen again and leaves HelixScreen installed.
    SwitchBack,
    /// Writes a backup back to the printer.
    RestoreBackup,
    /// Backs the printer up and changes nothing on it.
    Backup,
}

/// The recipe never takes HelixScreen's files off the printer.
fn keeps_installed(m: &Manifest, recipe_id: &str) -> bool {
    m.recipes
        .get(recipe_id)
        .is_some_and(|steps| !steps.iter().any(Step::uninstalls))
}

/// Every rule that picks the recipe asks for a printer HelixScreen is already on.
fn only_when_installed(p: &Printer, recipe_id: &str) -> bool {
    p.recipes
        .iter()
        .filter(|c| c.recipe == recipe_id)
        .all(|c| match c.when.get("state") {
            Some(Cond::Exact(s)) => s.starts_with("helix"),
            Some(Cond::Prefix { prefix }) => prefix.starts_with("helix"),
            _ => false,
        })
}

fn run_kind(m: &Manifest, printer_id: &str, recipe_id: &str) -> RunKind {
    let Some(p) = m.printers.iter().find(|p| p.id == printer_id) else {
        return RunKind::Install;
    };
    if p.recipes.iter().any(|c| c.recipe == recipe_id) {
        let updates = m.recipes.get(recipe_id).is_some_and(|steps| {
            steps.iter().any(Step::updates)
                    // ZMOD's own updater does the whole job; elsewhere it is one step of an install.
                    || matches!(steps.first(), Some(Step::MoonrakerUpdate { .. }))
                    // Only checks an installed HelixScreen: what it says is about updating it.
                    || (only_when_installed(p, recipe_id) && !steps.iter().any(Step::commits))
        });
        return if updates {
            RunKind::Update
        } else {
            RunKind::Install
        };
    }
    let names =
        |sel: &Option<RestoreSel>| sel.iter().flat_map(|r| r.recipes()).any(|r| r == recipe_id);
    if names(&p.restore_backup) {
        return RunKind::RestoreBackup;
    }
    if names(&p.backup) {
        return RunKind::Backup;
    }
    let removes = p
        .remove
        .iter()
        .chain(p.restore.iter())
        .flat_map(|r| r.recipes())
        .any(|r| r == recipe_id);
    if removes && keeps_installed(m, recipe_id) {
        RunKind::SwitchBack
    } else if removes {
        RunKind::Remove
    } else {
        RunKind::Install
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct SetAside {
    pub count: u64,
    /// The hidden folder on the printer that holds them.
    pub path: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct AdvanceView {
    pub event: Event,
    pub run: RunInfo,
}

#[derive(Debug, Clone, Serialize)]
pub struct RunSummary {
    pub run_id: String,
    pub printer_name: String,
    /// As `RunInfo::model` and `RunInfo::host_name`, to tell two printers of one kind apart.
    pub model: Option<String>,
    pub host_name: Option<String>,
    pub address: String,
    pub step: usize,
    pub total_steps: Option<usize>,
    /// As `RunInfo::task`.
    pub task: RunKind,
    pub committed: bool,
    /// Why it stopped, when it failed.
    pub reason: Option<String>,
    /// A backup or restore left Moonraker stopped on the printer.
    pub moonraker_stopped: bool,
    /// As `RunInfo::moonraker_start_by_hand`.
    pub moonraker_start_by_hand: Option<String>,
}

type SharedRunner = Arc<Mutex<Runner>>;

/// No work on a printer runs, and none can start or go on while this is held.
pub struct PrintersIdle<'a> {
    _runs: MutexGuard<'a, HashMap<String, SharedRunner>>,
    /// A command may already have its runner in hand and be about to lock it.
    _runners: Vec<OwnedMutexGuard<Runner>>,
}

/// What a candidate's card showed of the printer.
struct Shown {
    model: Option<String>,
    photos: Vec<String>,
}

#[derive(Default)]
struct RunLogged {
    /// Entries of the run's own log already copied.
    entries: usize,
    line: String,
}

pub struct AppCore {
    cfg: AppConfig,
    manifest: Mutex<Option<Arc<SignedManifest>>>,
    printer_db: Mutex<Option<Arc<PrinterDb>>>,
    candidates: std::sync::Mutex<Vec<Candidate>>,
    /// The model and pictures each candidate's card showed, by candidate key: a run started
    /// from the card keeps them.
    shown: std::sync::Mutex<HashMap<String, Shown>>,
    /// The release each channel offered at the last discovery; `None` before the first.
    offered: std::sync::Mutex<Option<Vec<(Channel, ReleaseVersion)>>>,
    runs: Mutex<HashMap<String, SharedRunner>>,
    /// Each open run's busy view, read without waiting for the run's lock, which a running
    /// step holds.
    lives: std::sync::Mutex<HashMap<String, Arc<Live>>>,
    /// The search for printers on the user's own networks, and the search of a typed network.
    discovering: SearchProgress,
    searching: SearchProgress,
    /// What each run has written to the app log so far.
    logged: std::sync::Mutex<HashMap<String, RunLogged>>,
}

pub fn printer_view(p: &helix_installer_core::manifest::Printer) -> PrinterView {
    PrinterView {
        id: p.id.clone(),
        name: p.name.clone(),
        photo: p.photo.clone(),
        verified: p.verified.clone(),
        usb_only: !p.identify.is_empty() && p.identify.iter().all(|r| r.contains_key("usb")),
        address_hint: p.address_hint.clone(),
    }
}

/// The HelixScreen version a finished update installed; `None` for a first install, a run that
/// found HelixScreen current, or one still going.
pub fn updated_to(state: &RunState) -> Option<String> {
    if state.status != RunStatus::Done || state.done_kind == Some(DoneKind::UpToDate) {
        return None;
    }
    state
        .facts
        .get(UPDATED_TO_FACT)
        .and_then(|v| v.as_str())
        .map(str::to_string)
}

/// The screen a removal run puts back, for the finish screen: as the run read it from the
/// printer (`RESTORES_TO_FACT`), else as the printer list says.
pub fn restores_to(m: &Manifest, state: &RunState) -> Option<String> {
    let read = state.facts.get(RESTORES_TO_FACT).and_then(Value::as_str);
    if let Some(screen) = read.and_then(clean_name) {
        return Some(screen);
    }
    m.printers
        .iter()
        .find(|p| p.id == state.printer_id)
        .and_then(|p| p.restores_to.get(&state.recipe_id).cloned())
}

/// The longest name shown or logged for a printer: a DNS label's length.
const MAX_NAME_LEN: usize = 63;

/// A name a device reported about itself, made safe to show and log: control characters (a
/// newline would forge app-log lines) are dropped and it is cut to `MAX_NAME_LEN` characters.
/// Nothing printable left is no name.
fn clean_name(raw: &str) -> Option<String> {
    let kept: String = raw.chars().filter(|c| !c.is_control()).collect();
    let name: String = kept.trim().chars().take(MAX_NAME_LEN).collect();
    let name = name.trim_end().to_string();
    (!name.is_empty()).then_some(name)
}

/// What the printer calls itself, for one the manifest does not name.
fn reported_name(facts: &Facts) -> Option<String> {
    ["model", "flashforge_udp.model", "klipper_hostname"]
        .iter()
        .find_map(|k| facts.get(*k).and_then(Value::as_str).and_then(clean_name))
}

/// One picker card for the log: where, what it was taken for, and what it runs.
fn describe(v: &CandidateView) -> String {
    format!(
        "{} {:?} {} (host name {}, printer {}, model {}, HelixScreen {})",
        v.address,
        v.status,
        v.name,
        v.host_name.as_deref().unwrap_or("-"),
        v.printer_id.as_deref().unwrap_or("-"),
        v.model.as_deref().unwrap_or("-"),
        v.helix_version.as_deref().unwrap_or("-"),
    )
}

/// An event for the log. Prompts are named, never the answers typed into them.
fn describe_event(event: &Event) -> String {
    match event {
        Event::Progress {
            title,
            detail,
            fraction,
            ..
        } => {
            let mut s = format!("progress: {title}");
            if let Some(d) = detail {
                s.push_str(&format!(" ({d})"));
            }
            if let Some(f) = fraction {
                s.push_str(&format!(" {:.0}%", f * 100.0));
            }
            s
        }
        Event::NeedInput(prompt) => {
            let kind = serde_json::to_value(prompt)
                .ok()
                .and_then(|v| v.get("prompt").and_then(Value::as_str).map(str::to_string))
                .unwrap_or_else(|| "input".into());
            format!("waiting for the user: {kind}")
        }
        Event::Done => "done".into(),
        Event::Refused {
            cancelled: true, ..
        } => "stopped by the user".into(),
        Event::Refused { reason, doc, .. } => format!("refused: {reason} ({doc})"),
        Event::Failed { reason, .. } => format!("failed: {reason}"),
    }
}

/// The name the printer's own system goes by (Moonraker's `hostname`).
fn host_name(facts: &Facts) -> Option<String> {
    facts
        .get("klipper_hostname")
        .and_then(Value::as_str)
        .and_then(clean_name)
}

fn is_url(location: &str) -> bool {
    location.starts_with("https://") || location.starts_with("http://")
}

fn run_info(r: &Runner) -> RunInfo {
    let state = r.state();
    let m = r.manifest();
    let steps = m.recipes.get(&state.recipe_id);
    RunInfo {
        run_id: state.run_id.clone(),
        printer_name: m.run_printer_name(&state.printer_id, &state.models),
        address: state.host.addr.clone(),
        step: state.step_index,
        total_steps: steps.map_or(0, Vec::len),
        step_kind: steps
            .and_then(|s| s.get(state.step_index))
            .map(|s| s.type_name().to_string()),
        expected_s: steps
            .and_then(|s| s.get(state.step_index))
            .and_then(Step::expected_s),
        committed: state.committed,
        guide: r.guide(),
        done_note: state.done_note.clone(),
        done_kind: state.done_kind,
        host_name: host_name(&state.facts),
        model: state.model.clone(),
        photos: run_photos(m, state),
        updated_to: updated_to(state),
        finish_notes: state.finish_notes.clone(),
        set_aside: keep_gcodes::set_aside_pending(&state.facts)
            .map(|(count, path)| SetAside { count, path }),
        task: run_kind(m, &state.printer_id, &state.recipe_id),
        restores_to: restores_to(m, state),
        moonraker_stopped: state.moonraker_stopped.is_some(),
        moonraker_start_by_hand: start_by_hand(state),
        restarted: steps.is_some_and(|s| restarted_before(s, state.step_index)),
        running: steps.is_some_and(|s| {
            s.iter().take(state.step_index).any(|s| {
                matches!(
                    s,
                    Step::WaitFor {
                        target: WaitTarget::HelixService,
                        ..
                    }
                )
            })
        }) && state.done_kind.is_none(),
        fixable: steps.is_some_and(|s| {
            matches!(
                s.get(state.step_index),
                Some(Step::Require { fixable: true, .. })
            )
        }),
    }
}

/// The pictures the run's card tried, then the photo of the model the run settled on, which the
/// user may have picked after the card was drawn.
fn run_photos(m: &Manifest, state: &RunState) -> Vec<String> {
    let mut photos = state.photos.clone();
    let own = (state.models.is_empty())
        .then(|| m.printers.iter().find(|p| p.id == state.printer_id))
        .flatten()
        .and_then(|p| p.photo.clone());
    if let Some(own) = own.filter(|p| !photos.contains(p)) {
        photos.push(own);
    }
    photos
}

fn start_by_hand(state: &RunState) -> Option<String> {
    state
        .moonraker_stopped
        .as_ref()
        .filter(|h| h.restart_failed)
        .map(|h| h.start.clone())
}

fn summary(state: &RunState, m: Option<&Manifest>) -> RunSummary {
    RunSummary {
        run_id: state.run_id.clone(),
        printer_name: m.map_or_else(
            || state.printer_id.clone(),
            |m| m.run_printer_name(&state.printer_id, &state.models),
        ),
        model: state.model.clone(),
        host_name: host_name(&state.facts),
        address: state.host.addr.clone(),
        step: state.step_index,
        total_steps: m.and_then(|m| m.recipes.get(&state.recipe_id).map(Vec::len)),
        task: m.map_or(RunKind::Install, |m| {
            run_kind(m, &state.printer_id, &state.recipe_id)
        }),
        committed: state.committed,
        reason: match &state.status {
            RunStatus::Failed { reason, .. } => Some(reason.clone()),
            _ => None,
        },
        moonraker_stopped: state.moonraker_stopped.is_some(),
        moonraker_start_by_hand: start_by_hand(state),
    }
}

impl AppCore {
    pub fn new(cfg: AppConfig) -> AppCore {
        AppCore {
            cfg,
            manifest: Mutex::new(None),
            printer_db: Mutex::new(None),
            candidates: std::sync::Mutex::new(Vec::new()),
            shown: std::sync::Mutex::new(HashMap::new()),
            offered: std::sync::Mutex::new(None),
            runs: Mutex::new(HashMap::new()),
            lives: std::sync::Mutex::new(HashMap::new()),
            discovering: SearchProgress::default(),
            searching: SearchProgress::default(),
            logged: std::sync::Mutex::new(HashMap::new()),
        }
    }

    fn unix_now(&self) -> u64 {
        self.cfg
            .env
            .clock
            .now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_secs())
    }

    fn keep_live(&self, run_id: &str, runner: &Runner) {
        self.lives
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(run_id.to_string(), runner.live());
    }

    /// What run `run_id` is busy with now, while `advance` may still be running its step.
    pub fn run_busy(&self, run_id: &str) -> Option<Busy> {
        let live = self
            .lives
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(run_id)
            .cloned()?;
        live.snapshot()
    }

    /// How far the running search of a typed network (`network`) or of the user's own
    /// networks has got; `None` when none runs.
    pub fn search_progress(&self, network: bool) -> Option<SearchView> {
        if network {
            self.searching.view()
        } else {
            self.discovering.view()
        }
    }

    /// Writes `text` to the app log with `secrets` removed.
    pub fn log(&self, text: &str, secrets: &[&str]) {
        if let Some(log) = &self.cfg.log {
            log.write(self.cfg.env.clock.now(), text, secrets);
        }
    }

    /// Logs the run's new engine log entries, then its event unless the event's line repeats
    /// the last one: a step polled many times logs once per change.
    fn log_run(&self, r: &Runner, event: &Event) {
        let state = r.state();
        let info = run_info(r);
        let secrets = r.secrets();
        let secrets: Vec<&str> = secrets.iter().map(String::as_str).collect();
        let mut logged = self.logged.lock().unwrap_or_else(|e| e.into_inner());
        let seen = logged.entry(state.run_id.clone()).or_default();
        for e in state.log.iter().skip(seen.entries) {
            self.log(
                &format!("{}: step {}: {}", state.run_id, e.step + 1, e.text),
                &secrets,
            );
        }
        seen.entries = state.log.len();
        let at = match &info.step_kind {
            Some(kind) => format!("step {}/{} {kind}", info.step + 1, info.total_steps),
            None => "end".into(),
        };
        let line = format!(
            "{}: {at}{}: {}",
            state.run_id,
            if info.committed { " (committed)" } else { "" },
            describe_event(event)
        );
        if seen.line != line {
            self.log(&line, &secrets);
            seen.line = line;
        }
        if matches!(event, Event::Done | Event::Refused { .. }) {
            logged.remove(&state.run_id);
        }
    }

    fn runs_dir(&self) -> PathBuf {
        self.cfg.data_dir.join("runs")
    }

    fn cache_dir(&self) -> PathBuf {
        self.cfg.data_dir.join("downloads")
    }

    /// Backups this app makes live in `backups/` under its data folder, unless the user picks
    /// another folder for one.
    fn backup_host(&self) -> BackupHost {
        BackupHost {
            dir: self.cfg.data_dir.join("backups"),
            disk: Arc::new(SystemDisk),
            folders_file: Some(self.cfg.data_dir.join("backup-folders.json")),
        }
    }

    fn manifest_cache(&self) -> ManifestCache {
        ManifestCache::new(
            self.cfg.data_dir.join("printer-list"),
            &self.cfg.list_keys,
            &self.cfg.app_version,
        )
    }

    pub fn app_info(&self) -> AppInfo {
        let image_base = self
            .cfg
            .manifest_location
            .as_deref()
            .filter(|l| is_url(l))
            .and_then(|l| l.rfind('/').map(|i| format!("{}img/", &l[..=i])));
        AppInfo {
            version: self.cfg.app_version.clone(),
            image_base,
            platform: std::env::consts::OS,
        }
    }

    /// The verified printer list, loaded on first use and kept. A failed load is tried again
    /// on the next call, so the UI's "try again" works once the network is back.
    async fn manifest(&self) -> Result<Arc<SignedManifest>, CommandError> {
        let mut held = self.manifest.lock().await;
        if let Some(m) = held.as_ref() {
            return Ok(m.clone());
        }
        let loaded = match self.load_manifest().await {
            Ok(m) => Arc::new(m),
            Err(e) => {
                self.log(&format!("no printer list: {}", e.message), &[]);
                return Err(e);
            }
        };
        self.log(
            &format!(
                "printer list loaded: {} printers",
                loaded.manifest.printers.len()
            ),
            &[],
        );
        *held = Some(loaded.clone());
        Ok(loaded)
    }

    /// Fetches and verifies the list from `manifest_location`, caching it; otherwise falls
    /// back to the cached copy, which is used only while it verifies and is under 30 days old.
    /// A published list that needs a newer installer is final: the cached copy may name steps
    /// the published one has withdrawn, so the user is sent to update instead.
    async fn load_manifest(&self) -> Result<SignedManifest, CommandError> {
        let cache = self.manifest_cache();
        let mut problem = None;
        if let Some(location) = &self.cfg.manifest_location {
            match self.fetch_signed(location).await {
                Ok((bytes, sig)) => match cache.accept(bytes, sig, self.cfg.env.clock.now()) {
                    Ok(signed) => return Ok(signed),
                    Err(e @ ManifestError::TooNew { .. }) => {
                        return Err(CommandError::new(
                            ErrorKind::TooNew,
                            format!("{location}: {e}"),
                        ));
                    }
                    Err(e) => problem = Some(format!("{location}: {e}")),
                },
                Err(e) => problem = Some(e),
            }
        }
        if let Some(problem) = &problem {
            self.log(&format!("printer list not used: {problem}"), &[]);
        }
        if let Some(cached) = cache.load_signed(self.cfg.env.clock.now()) {
            return Ok(cached);
        }
        Err(CommandError::new(
            ErrorKind::NoPrinterList,
            problem.unwrap_or_else(|| {
                "no printer list location is set and no recent verified copy is saved".into()
            }),
        ))
    }

    /// The file at `location` and its signatures, neither checked yet.
    async fn fetch_signed(&self, location: &str) -> Result<(Vec<u8>, String), String> {
        let bytes = self.read_location(location, MAX_LIST_BYTES).await?;
        let sig = self.fetch_signatures(location, &bytes).await?;
        Ok((bytes, sig))
    }

    /// The signatures file of `bytes`, itself from `location`.
    async fn fetch_signatures(&self, location: &str, bytes: &[u8]) -> Result<String, String> {
        let sig_location = signatures_location(location, bytes);
        self.read_location(&sig_location, MAX_LIST_SIG_BYTES)
            .await
            .and_then(|b| {
                String::from_utf8(b).map_err(|_| format!("{sig_location}: not a text file"))
            })
            .map_err(|e| format!("no signature file for {location}: {e}"))
    }

    /// The update manifest (`latest.json`) at `url`, unsigned and unchecked, when it can be read.
    pub async fn fetch_update_manifest(&self, url: &str) -> Option<Value> {
        let bytes = self
            .fetch_bytes(url, MAX_UPDATE_MANIFEST_BYTES)
            .await
            .ok()?;
        serde_json::from_slice(&bytes).ok()
    }

    /// `bytes`, downloaded from `url` as the update of this app to version `offered`, once the
    /// signatures published beside it verify (`app_update::verify_app_update`).
    pub async fn verify_app_update(
        &self,
        url: &str,
        bytes: Vec<u8>,
        offered: &str,
        bundle: AppBundle,
    ) -> Result<VerifiedApp, CommandError> {
        let sig = self.fetch_signatures(url, &bytes).await;
        let checked = sig.and_then(|sig| {
            let (running, keys) = (&self.cfg.app_version, &self.cfg.list_keys);
            verify_app_update(bytes, &sig, offered, bundle, running, keys)
                .map_err(|e| format!("{url}: {e}"))
        });
        checked.map_err(|e| {
            self.log(&format!("update to {offered} refused: {e}"), &[]);
            CommandError::new(ErrorKind::UpdateRefused, e)
        })
    }

    async fn read_location(&self, location: &str, max: usize) -> Result<Vec<u8>, String> {
        if is_url(location) {
            return self.fetch_bytes(location, max).await;
        }
        tokio::fs::read(location)
            .await
            .map_err(|e| format!("{location}: {e}"))
    }

    /// `url`'s body, at most `max` bytes, asked once more after `FETCH_RETRY_DELAY` when no connection could be made:
    /// a first launch can find the network not ready yet. Each failure goes to the app log
    /// with its cause.
    async fn fetch_bytes(&self, url: &str, max: usize) -> Result<Vec<u8>, String> {
        let mut tries = 0;
        loop {
            tries += 1;
            match self.cfg.env.fetch.get_bytes(url, max).await {
                Ok(bytes) => return Ok(bytes),
                Err(e) => {
                    self.log(&format!("could not fetch {url}: {e}"), &[]);
                    let network =
                        matches!(e, TransportError::Unreachable(_) | TransportError::Timeout);
                    if !network || tries == 2 {
                        return Err(format!("{url}: {e}"));
                    }
                    self.cfg.env.clock.sleep(FETCH_RETRY_DELAY).await;
                }
            }
        }
    }

    /// HelixScreen's printer database: the one published beside the printer list, else the last
    /// one cached, or the copy built in when that is newer (`printer_db::unless_older`). Loaded on first use and
    /// kept for the session, as the printer list is: a fetch that failed is tried again at the
    /// next start.
    async fn printer_db(&self) -> Arc<PrinterDb> {
        let mut held = self.printer_db.lock().await;
        if let Some(db) = held.as_ref() {
            return db.clone();
        }
        let cache = DbCache::new(self.cfg.data_dir.join("printer-list"), &self.cfg.list_keys);
        let now = self.cfg.env.clock.now();
        let mut fresh = None;
        if let Some(location) = &self.cfg.manifest_location {
            let location = printer_db::location_beside(location);
            match self.fetch_signed(&location).await {
                Ok((bytes, sig)) => match cache.accept(&bytes, &sig, now) {
                    Ok(db) => fresh = Some(db),
                    Err(e) => self.log(&format!("printer database {location}: {e}"), &[]),
                },
                Err(e) => self.log(&format!("no printer database: {e}"), &[]),
            }
        }
        let found = match fresh {
            Some(db) => Some((db, "published")),
            None => cache.load(now).map(|db| (db, "cached")),
        };
        let (db, from) = printer_db::unless_older(found, printer_db::bundled());
        self.log(
            &format!(
                "printer database {} ({from}): {} printers",
                db.version,
                db.printers.len()
            ),
            &[],
        );
        let db = Arc::new(db);
        *held = Some(db.clone());
        db
    }

    pub async fn printers(&self) -> Result<Vec<PrinterView>, CommandError> {
        let m = self.manifest().await?;
        Ok(m.manifest.printers.iter().map(printer_view).collect())
    }

    /// Reads every channel's release list, as a run would, and keeps what it offers for the
    /// views that follow.
    async fn read_offered(&self) -> Vec<(Channel, ReleaseVersion)> {
        let read = release::channel_releases(
            &self.cfg.env,
            &self.cfg.release_keys,
            &[Channel::Stable, Channel::Beta],
        )
        .await;
        *self.offered.lock().unwrap_or_else(|e| e.into_inner()) = Some(read.clone());
        read
    }

    /// The releases the last discovery read, read now if none has.
    async fn offered(&self) -> Vec<(Channel, ReleaseVersion)> {
        let held = self
            .offered
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        match held {
            Some(read) => read,
            None => self.read_offered().await,
        }
    }

    /// What updating `recipe_id` from `installed` would take, as its update step would decide.
    /// `None` when the recipe has no update step, the version is unreadable, or a list it reads
    /// was not read.
    fn offer(
        &self,
        m: &Manifest,
        recipe_id: &str,
        installed: &str,
        offered: &[(Channel, ReleaseVersion)],
    ) -> Option<OfferView> {
        let step_channel = m.recipes.get(recipe_id)?.iter().find_map(|s| match s {
            Step::HelixInstall {
                update: true,
                channel,
                ..
            }
            | Step::SerialFlash {
                update: true,
                channel,
                ..
            } => Some(*channel),
            _ => None,
        })?;
        let installed = ReleaseVersion::parse(installed)?;
        let pinned = self.cfg.channel_override.or(step_channel);
        let newest = release::update_offer(pinned, &installed, offered)?;
        Some(OfferView {
            newer: release::offers_update(&installed, &newest),
            newest: newest.to_string(),
        })
    }

    fn view(
        &self,
        m: &Manifest,
        db: &PrinterDb,
        c: &Candidate,
        offered: &[(Channel, ReleaseVersion)],
    ) -> CandidateView {
        let answered = !c.facts.is_empty();
        let printer = |id: &str| m.printers.iter().find(|p| p.id == id);
        let mut view = CandidateView {
            key: c.key.clone(),
            address: c.host.addr.clone(),
            connection: if c.facts.contains_key("usb") {
                Connection::Usb
            } else {
                Connection::Network
            },
            name: reported_name(&c.facts).unwrap_or_else(|| c.host.addr.clone()),
            photo: None,
            photos: Vec::new(),
            model: None,
            printer_id: None,
            status: CandidateStatus::NoAnswer,
            answered,
            helix_version: None,
            helix_offer: None,
            host_name: host_name(&c.facts),
            choices: Vec::new(),
            doc: None,
            reason: None,
            remove: None,
            restore_backup: false,
            backup: false,
        };
        match identify(m, &c.facts) {
            Identified::Recipe {
                printer_id,
                recipe_id,
                ..
            } => {
                if let Some(p) = printer(&printer_id) {
                    view.name = p.name.clone();
                    view.photo = p.photo.clone();
                }
                let ids = [printer_id.clone()];
                view.restore_backup = shared_task(m, &ids, &c.facts, Task::RestoreBackup).is_some();
                view.backup = shared_task(m, &ids, &c.facts, Task::Backup).is_some();
                if let StartState::Helix(v) = start_state(&c.facts) {
                    view.helix_offer = self.offer(m, &recipe_id, &v, offered);
                    view.helix_version = Some(v);
                    view.remove =
                        shared_task(m, &ids, &c.facts, Task::Remove).map(|(id, r)| RemoveView {
                            restores_to: printer(&id).and_then(|p| p.restores_to.get(&r).cloned()),
                            keeps_installed: keeps_installed(m, &r),
                        });
                }
                view.printer_id = Some(printer_id);
                view.status = CandidateStatus::Ready;
            }
            Identified::Ambiguous { candidates } => {
                // What every model it could be does alike needs no answer from the user.
                view.restore_backup =
                    shared_task(m, &candidates, &c.facts, Task::RestoreBackup).is_some();
                view.backup = shared_task(m, &candidates, &c.facts, Task::Backup).is_some();
                if let StartState::Helix(v) = start_state(&c.facts) {
                    view.helix_version = Some(v);
                    view.remove =
                        shared_task(m, &candidates, &c.facts, Task::Remove).map(|(id, r)| {
                            RemoveView {
                                restores_to: printer(&id)
                                    .and_then(|p| p.restores_to.get(&r).cloned()),
                                keeps_installed: keeps_installed(m, &r),
                            }
                        });
                }
                view.status = CandidateStatus::Choose;
                let names: Vec<String> = candidates.iter().map(|id| m.printer_name(id)).collect();
                view.name = models_name(&names);
                view.choices = candidates
                    .iter()
                    .filter_map(|id| printer(id))
                    .map(printer_view)
                    .collect();
            }
            Identified::Refuse { .. } if !answered => {}
            Identified::Refuse {
                printer_id,
                doc,
                reason,
            } => {
                if let Some(p) = printer_id.as_deref().and_then(printer) {
                    view.name = p.name.clone();
                    view.photo = p.photo.clone();
                }
                view.printer_id = printer_id;
                view.status = CandidateStatus::Unsupported;
                view.doc = Some(doc);
                view.reason = Some(reason);
            }
        }
        let detected = detect::model(db, &c.facts);
        view.photos = detected
            .as_ref()
            .and_then(|d| d.image.as_ref())
            .map(|i| format!("printers/{i}"))
            .into_iter()
            .chain(view.photo.take())
            .fold(Vec::new(), |mut out, p| {
                if !out.contains(&p) {
                    out.push(p);
                }
                out
            });
        view.photo = view.photos.first().cloned();
        view.model = detected.map(|d| d.name);
        self.shown.lock().unwrap_or_else(|e| e.into_inner()).insert(
            c.key.clone(),
            Shown {
                model: view.model.clone(),
                photos: view.photos.clone(),
            },
        );
        view
    }

    fn candidate(&self, key: &str) -> Result<Candidate, CommandError> {
        let held = self.candidates.lock().unwrap_or_else(|e| e.into_inner());
        held.iter().find(|c| c.key == key).cloned().ok_or_else(|| {
            CommandError::new(ErrorKind::UnknownPrinter, format!("no printer {key:?}"))
        })
    }

    /// The printer's restore-from-backup recipe, `(printer id, recipe id, folder)`, when that
    /// recipe keeps backups in a folder on the printer.
    fn kept_folder(m: &Manifest, c: &Candidate) -> Option<(String, String, String)> {
        let ids = match identify(m, &c.facts) {
            Identified::Recipe { printer_id, .. } => vec![printer_id],
            Identified::Ambiguous { candidates } => candidates,
            _ => return None,
        };
        let (printer_id, recipe_id) = shared_task(m, &ids, &c.facts, Task::RestoreBackup)?;
        let dir = m.recipes.get(&recipe_id)?.iter().find_map(|s| match s {
            Step::RestoreBackup {
                printer_dir: Some(d),
                ..
            } => Some(d.clone()),
            _ => None,
        })?;
        Some((printer_id, recipe_id, dir))
    }

    /// The backups kept on the printer of this card, newest first; none when its recipes keep
    /// none there or the printer cannot list them (logged).
    pub async fn printer_backups(&self, key: &str) -> Result<Vec<KeptBackup>, CommandError> {
        let m = self.manifest().await?;
        let c = self.candidate(key)?;
        let Some((printer_id, recipe_id, dir)) = Self::kept_folder(&m.manifest, &c) else {
            return Ok(Vec::new());
        };
        let recipe = m
            .manifest
            .recipes
            .get(&recipe_id)
            .map_or(&[][..], Vec::as_slice);
        let (listed, log) = backup_step::kept_on_printer(
            &self.cfg.env,
            &m.manifest,
            &c.host,
            &printer_id,
            recipe,
            &dir,
        )
        .await;
        for line in log {
            self.log(&format!("{key}: {line}"), &[]);
        }
        match listed {
            Ok(list) => Ok(list),
            Err(e) => {
                self.log(
                    &format!("{key}: backups on the printer not listed: {e}"),
                    &[],
                );
                Ok(Vec::new())
            }
        }
    }

    /// Deletes one backup kept on this card's printer, then lists what is left.
    pub async fn delete_printer_backup(
        &self,
        key: &str,
        path: &str,
    ) -> Result<Vec<KeptBackup>, CommandError> {
        let m = self.manifest().await?;
        let c = self.candidate(key)?;
        let Some((printer_id, recipe_id, dir)) = Self::kept_folder(&m.manifest, &c) else {
            return Err(CommandError::new(
                ErrorKind::NotDeleted,
                "this printer keeps no backups on itself",
            ));
        };
        let recipe = m
            .manifest
            .recipes
            .get(&recipe_id)
            .map_or(&[][..], Vec::as_slice);
        let (done, log) = backup_step::delete_kept(
            &self.cfg.env,
            &m.manifest,
            &c.host,
            &printer_id,
            recipe,
            &dir,
            path,
        )
        .await;
        for line in log {
            self.log(&format!("{key}: {line}"), &[]);
        }
        done.map_err(|e| CommandError::new(ErrorKind::NotDeleted, e))?;
        self.printer_backups(key).await
    }

    pub async fn discover(&self) -> Result<Vec<CandidateView>, CommandError> {
        let m = self.manifest().await?;
        self.discovering.begin(self.unix_now());
        let (found, offered) = tokio::join!(
            self.cfg
                .discovery
                .discover(&self.cfg.env, &self.discovering),
            self.read_offered()
        );
        self.discovering.end();
        let db = self.printer_db().await;
        let views: Vec<CandidateView> = found
            .iter()
            .map(|c| self.view(&m.manifest, &db, c, &offered))
            .collect();
        self.log(&format!("discovery found {} printers", views.len()), &[]);
        for v in &views {
            self.log(&format!("  {}", describe(v)), &[]);
        }
        *self.candidates.lock().unwrap_or_else(|e| e.into_inner()) = found;
        Ok(views)
    }

    /// Asks the address the user typed what it is. An address where nothing answers is still
    /// returned (status `NoAnswer`): a stock printer runs nothing the installer can ask.
    pub async fn add_manual_host(&self, ip: &str) -> Result<CandidateView, CommandError> {
        let host = discovery::manual_host(ip)
            .map_err(|e| CommandError::new(ErrorKind::NotAnAddress, e.to_string()))?;
        self.ask_host(host).await
    }

    /// Asks `host` what it is, on its own Moonraker port first, and holds the answer.
    async fn ask_host(&self, host: Host) -> Result<CandidateView, CommandError> {
        let m = self.manifest().await?;
        let (host, facts) =
            discovery::probe_typed_host(self.cfg.env.moonraker.as_ref(), host).await;
        let candidate = Candidate::new(host, facts.unwrap_or_default());
        let offered = self.offered().await;
        let db = self.printer_db().await;
        let view = self.view(&m.manifest, &db, &candidate, &offered);
        self.log(&format!("address typed in: {}", describe(&view)), &[]);
        let mut held = self.candidates.lock().unwrap_or_else(|e| e.into_inner());
        held.retain(|c| c.key != candidate.key);
        held.push(candidate);
        Ok(view)
    }

    /// Looks through the one private network the user typed (`192.168.30.0/24`, `192.168.30.x`)
    /// for printers, and holds what answers like `discover` does. Only a typed network is ever
    /// searched here; a plain address or anything public or wider than a /24 is refused.
    pub async fn search_network(&self, text: &str) -> Result<Vec<CandidateView>, CommandError> {
        let m = self.manifest().await?;
        let iface = match target::parse_target(text) {
            Ok(target::Target::Network(iface)) => iface,
            Ok(target::Target::Address(_)) | Err(target::TargetError::Unreadable) => {
                return Err(CommandError::new(
                    ErrorKind::NotAnAddress,
                    format!("not a network: {:?}", text.trim()),
                ))
            }
            Err(e @ target::TargetError::Refused(_)) => {
                return Err(CommandError::new(ErrorKind::NetworkRefused, e.to_string()))
            }
        };
        self.searching.begin(self.unix_now());
        let (found, offered) = tokio::join!(
            discovery::sweep_network(&self.cfg.env, iface, DISCOVERY_TIME, &self.searching),
            self.offered()
        );
        self.searching.end();
        let db = self.printer_db().await;
        let views: Vec<CandidateView> = found
            .iter()
            .map(|c| self.view(&m.manifest, &db, c, &offered))
            .collect();
        self.log(
            &format!("network {} found {} printers", iface.ip, views.len()),
            &[],
        );
        for v in &views {
            self.log(&format!("  {}", describe(v)), &[]);
        }
        let mut held = self.candidates.lock().unwrap_or_else(|e| e.into_inner());
        for c in found {
            held.retain(|h| h.key != c.key);
            held.push(c);
        }
        Ok(views)
    }

    /// A run id that names no saved run: the time plus a counter, so ids sort by start.
    fn new_run_id(&self) -> String {
        let ms = self
            .cfg
            .env
            .clock
            .now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_millis());
        let dir = self.runs_dir();
        (0u32..)
            .map(|n| format!("run-{ms}-{n}"))
            .find(|id| !dir.join(format!("{id}.json")).exists())
            .unwrap_or_default()
    }

    /// Starts installing on the candidate. `printer_id` is the model the user picked, needed
    /// when the printer answers like several models or not at all.
    pub async fn start_run(
        &self,
        candidate_key: &str,
        printer_id: Option<&str>,
    ) -> Result<String, CommandError> {
        let m = self.manifest().await?;
        let c = self.candidate(candidate_key)?;
        let identified = match printer_id {
            Some(id) => identify_as(&m.manifest, id, &c.facts),
            None => identify(&m.manifest, &c.facts),
        };
        let (printer_id, recipe_id) = match identified {
            Identified::Recipe {
                printer_id,
                recipe_id,
                ..
            } => (printer_id, recipe_id),
            Identified::Ambiguous { .. } => {
                return Err(CommandError::new(
                    ErrorKind::ChooseModel,
                    "this printer answers like more than one model",
                ))
            }
            Identified::Refuse { .. } if printer_id.is_none() && c.facts.is_empty() => {
                return Err(CommandError::new(
                    ErrorKind::ChooseModel,
                    "nothing at this address answered",
                ))
            }
            Identified::Refuse { doc, reason, .. } => {
                return Err(CommandError {
                    kind: ErrorKind::Unsupported,
                    message: reason,
                    doc: Some(doc),
                })
            }
        };
        self.begin(&m, c, printer_id, recipe_id, Vec::new()).await
    }

    /// Starts `task` on the candidate, which must be identified (or `printer_id` given): the
    /// printer's removal recipe, or its restore-from-backup recipe.
    pub async fn start_task(
        &self,
        candidate_key: &str,
        printer_id: Option<&str>,
        task: Task,
    ) -> Result<String, CommandError> {
        let m = self.manifest().await?;
        let c = self.candidate(candidate_key)?;
        let ids = match (printer_id, identify(&m.manifest, &c.facts)) {
            (Some(id), _) => {
                if !could_be(&m.manifest, id, &c.facts) {
                    return Err(CommandError::new(
                        ErrorKind::Unsupported,
                        "what answers at this address is another model now",
                    ));
                }
                vec![id.to_string()]
            }
            (None, Identified::Recipe { printer_id, .. }) => vec![printer_id],
            (None, Identified::Ambiguous { candidates }) => {
                if shared_task(&m.manifest, &candidates, &c.facts, task).is_none() {
                    return Err(CommandError::new(
                        ErrorKind::ChooseModel,
                        "the models this printer could be do this differently",
                    ));
                }
                candidates
            }
            (None, _) => {
                return Err(CommandError::new(
                    ErrorKind::ChooseModel,
                    "this printer is not identified",
                ))
            }
        };
        let printer = m.manifest.printers.iter().find(|p| p.id == ids[0]);
        let Some((printer_id, recipe_id)) = shared_task(&m.manifest, &ids, &c.facts, task) else {
            return Err(CommandError {
                kind: ErrorKind::Unsupported,
                message: "the printer list has no way to do this on this printer".into(),
                doc: printer.map(|p| p.fallback.doc.clone()),
            });
        };
        let models = if ids.len() > 1 { ids } else { Vec::new() };
        self.begin(&m, c, printer_id, recipe_id, models).await
    }

    async fn begin(
        &self,
        m: &SignedManifest,
        c: Candidate,
        printer_id: String,
        recipe_id: String,
        models: Vec<String>,
    ) -> Result<String, CommandError> {
        let run_id = self.new_run_id();
        let mut state = RunState::new(&run_id, printer_id, recipe_id, c.host, c.facts);
        state.models = models;
        if let Some(shown) = self
            .shown
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(&c.key)
        {
            state.model = shown.model.clone();
            state.photos = shown.photos.clone();
        }
        let runner = Runner::start(
            self.cfg.env.clone(),
            &self.runs_dir(),
            &m.bytes,
            &m.sig,
            &self.cfg.list_keys,
            &self.cfg.app_version,
            state,
        )
        .map_err(storage)?
        .with_cache_dir(self.cache_dir())
        .with_backups(self.backup_host());
        let runner = self.with_channel(runner);
        self.log(
            &format!(
                "{run_id}: started for {} at {} (printer {}, recipe {})",
                c.key,
                runner.state().host.addr,
                runner.state().printer_id,
                runner.state().recipe_id
            ),
            &[],
        );
        self.keep_live(&run_id, &runner);
        self.runs
            .lock()
            .await
            .insert(run_id.clone(), Arc::new(Mutex::new(runner)));
        Ok(run_id)
    }

    fn with_channel(&self, runner: Runner) -> Runner {
        let runner = runner.with_release_keys(self.cfg.release_keys.clone());
        match self.cfg.channel_override {
            Some(channel) => runner.with_channel_override(channel),
            None => runner,
        }
    }

    /// The run's runner, reopened from disk when this app has not touched it yet.
    async fn runner(&self, run_id: &str) -> Result<SharedRunner, CommandError> {
        let mut runs = self.runs.lock().await;
        if let Some(r) = runs.get(run_id) {
            return Ok(r.clone());
        }
        let runner = Runner::resume(
            self.cfg.env.clone(),
            &self.runs_dir(),
            run_id,
            &self.cfg.list_keys,
            &self.cfg.app_version,
        )
        .map_err(|e| match e.kind() {
            io::ErrorKind::NotFound | io::ErrorKind::InvalidInput => {
                CommandError::new(ErrorKind::UnknownRun, format!("no run {run_id:?}"))
            }
            _ => storage(e),
        })?
        .with_cache_dir(self.cache_dir())
        .with_backups(self.backup_host());
        let runner = self.with_channel(runner);
        self.keep_live(run_id, &runner);
        let shared = Arc::new(Mutex::new(runner));
        runs.insert(run_id.to_string(), shared.clone());
        Ok(shared)
    }

    /// Holds back all work on printers, for replacing the app; refused while a run is under way.
    /// A run waiting for the user's answer counts. One that failed does not: it goes on only when
    /// the user retries it, which the new version can do as well.
    pub async fn printers_idle(&self) -> Result<PrintersIdle<'_>, CommandError> {
        let runs = self.runs.lock().await;
        let mut runners = Vec::new();
        for (run_id, run) in runs.iter() {
            match run.clone().try_lock_owned() {
                Ok(r) if r.state().status != RunStatus::Running => runners.push(r),
                _ => {
                    let why = format!("run {run_id} is not finished");
                    self.log(&format!("the update waits: {why}"), &[]);
                    return Err(CommandError::new(ErrorKind::UpdateWaits, why));
                }
            }
        }
        Ok(PrintersIdle {
            _runs: runs,
            _runners: runners,
        })
    }

    /// Runs the install until it needs the user, reports progress, or ends. `input` answers the
    /// prompt the previous call returned; after a failure, `None` retries the failed step.
    pub async fn advance(
        &self,
        run_id: &str,
        input: Option<Input>,
    ) -> Result<AdvanceView, CommandError> {
        let runner = match self.runner(run_id).await {
            Ok(r) => r,
            Err(e) => {
                self.log(&format!("{run_id}: {}", e.message), &[]);
                return Err(e);
            }
        };
        let mut r = runner.lock().await;
        let event = r.advance(input).await;
        self.log_run(&r, &event);
        Ok(AdvanceView {
            event,
            run: run_info(&r),
        })
    }

    /// Asks the run to stop. It ends, cancelled, at the next point where the printer is still as
    /// the run found it; the running `advance` returns that.
    pub fn stop_run(&self, run_id: &str) {
        self.log(&format!("{run_id}: the user asked to stop"), &[]);
        let lives = self.lives.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(live) = lives.get(run_id) {
            live.ask_stop();
        }
    }

    /// Closing the app now would leave a printer part-way changed, or with its web service off.
    pub fn must_not_close(&self) -> bool {
        self.lives
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .values()
            .any(|l| l.must_not_close())
    }

    /// Starts what a refused run was for again, asking the printer afresh what it is.
    pub async fn start_again(&self, run_id: &str) -> Result<String, CommandError> {
        let runner = self.runner(run_id).await?;
        let (state, kind) = {
            let r = runner.lock().await;
            let s = r.state();
            let kind = run_kind(r.manifest(), &s.printer_id, &s.recipe_id);
            (s.clone(), kind)
        };
        let addr = &state.host.addr;
        let key = match discovery::manual_host(addr) {
            // The saved host, whose port tells apart two printers run by one computer.
            Ok(_) => self.ask_host(state.host.clone()).await?.key,
            // A screen on a USB port, which answers only once its run opens the port.
            Err(_) => addr.clone(),
        };
        let picked = state.models.is_empty().then_some(state.printer_id.as_str());
        match kind {
            RunKind::Install | RunKind::Update => self.start_run(&key, picked).await,
            RunKind::Remove | RunKind::SwitchBack => {
                self.start_task(&key, picked, Task::Remove).await
            }
            RunKind::RestoreBackup => self.start_task(&key, picked, Task::RestoreBackup).await,
            RunKind::Backup => self.start_task(&key, picked, Task::Backup).await,
        }
    }

    /// Runs saved on this computer that neither finished nor were refused.
    pub async fn unfinished_runs(&self) -> Vec<RunSummary> {
        let current = self.manifest().await.ok();
        let runs = self.runs.lock().await.clone();
        let mut out = Vec::new();
        for state in Runner::list_unfinished(&self.runs_dir()) {
            let s = match runs.get(&state.run_id) {
                Some(r) => {
                    let r = r.lock().await;
                    summary(r.state(), Some(r.manifest()))
                }
                None => summary(&state, current.as_deref().map(|m| &m.manifest)),
            };
            out.push(s);
        }
        out
    }

    /// The user started Moonraker by hand after the installer could not: the run stops holding
    /// it, and a run that has not changed the printer is dismissed as well. True when it was.
    pub async fn forget_moonraker(&self, run_id: &str) -> Result<bool, CommandError> {
        let runner = self.runner(run_id).await?;
        let mut r = runner.lock().await;
        r.forget_moonraker_hold()
            .map_err(|e| CommandError::new(ErrorKind::MoonrakerStopped, e))?;
        self.log(&format!("{run_id}: Moonraker started by hand"), &[]);
        if r.state().committed {
            return Ok(false);
        }
        drop(r);
        self.dismiss_run(run_id).await.map(|()| true)
    }

    /// Ends a run that has not changed the printer, marked cancelled, so it is never offered
    /// again. A run past its point of no return is refused: only finishing it, or the
    /// printer's recovery guide, puts the printer right.
    pub async fn dismiss_run(&self, run_id: &str) -> Result<(), CommandError> {
        let runner = self.runner(run_id).await?;
        let mut r = runner.lock().await;
        if r.state().committed {
            return Err(CommandError::new(
                ErrorKind::RunCommitted,
                "this run has already changed the printer",
            ));
        }
        if r.state().moonraker_stopped.is_some() {
            return Err(CommandError::new(
                ErrorKind::MoonrakerStopped,
                "Moonraker is stopped on the printer; continuing the run starts it again",
            ));
        }
        self.log(&format!("{run_id}: dismissed"), &[]);
        self.logged
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(run_id);
        match r.advance(Some(Input::Cancel)).await {
            Event::Failed { reason, .. } => Err(CommandError::new(ErrorKind::Storage, reason)),
            _ => Ok(()),
        }
    }

    /// The run's support report, with what the printer printed while this app followed the
    /// run. Passwords held in memory are always stripped; `mask` also hides addresses and the
    /// serial.
    pub async fn export_bundle(&self, run_id: &str, mask: bool) -> Result<String, CommandError> {
        let app_log = self
            .cfg
            .log
            .as_ref()
            .map(|l| l.contents())
            .unwrap_or_default();
        let held = self.runs.lock().await.get(run_id).cloned();
        if let Some(r) = held {
            let r = r.lock().await;
            let secrets = r.secrets();
            let secrets: Vec<&str> = secrets.iter().map(String::as_str).collect();
            return Ok(support_bundle_with_app_log(
                r.state(),
                &r.job_logs(),
                &app_log,
                &secrets,
                mask,
            ));
        }
        let state = Runner::load(&self.runs_dir(), run_id).map_err(|e| match e.kind() {
            io::ErrorKind::NotFound | io::ErrorKind::InvalidInput => {
                CommandError::new(ErrorKind::UnknownRun, format!("no run {run_id:?}"))
            }
            _ => storage(e),
        })?;
        Ok(support_bundle_with_app_log(
            &state,
            &[],
            &app_log,
            &[],
            mask,
        ))
    }

    /// What the candidate answered, masked, as a fixture for the identify tests.
    pub async fn record_printer(&self, candidate_key: &str) -> Result<String, CommandError> {
        Ok(record(&self.candidate(candidate_key)?, &[]))
    }
}

/// `AppCore` as Tauri commands. Arguments arrive camelCased (`runId`, `candidateKey`).
pub mod ipc {
    use super::*;
    use tauri::State;

    type Core<'a> = State<'a, AppCore>;

    #[tauri::command]
    pub async fn install_update(app: tauri::AppHandle, core: Core<'_>) -> Result<(), CommandError> {
        crate::updater::install(app, &core).await
    }

    #[tauri::command]
    pub fn pending_update(app: tauri::AppHandle) -> Option<String> {
        crate::updater::pending_version(&app)
    }

    /// Opens an https page in the user's own browser.
    #[tauri::command]
    pub async fn open_page(url: String) -> Result<(), String> {
        if !url.starts_with("https://") {
            return Err(format!("{url:?} is not an https address"));
        }
        #[cfg(target_os = "linux")]
        let opened = tauri::async_runtime::spawn_blocking(move || crate::host_env::open_page(&url))
            .await
            .map_err(|e| e.to_string())?;
        #[cfg(not(target_os = "linux"))]
        let opened = tauri_plugin_opener::open_url(url, None::<&str>);
        opened.map_err(|e| e.to_string())
    }

    #[tauri::command]
    pub fn app_info(core: Core<'_>) -> AppInfo {
        core.app_info()
    }

    #[tauri::command]
    pub async fn printers(core: Core<'_>) -> Result<Vec<PrinterView>, CommandError> {
        core.printers().await
    }

    #[tauri::command]
    pub async fn discover(core: Core<'_>) -> Result<Vec<CandidateView>, CommandError> {
        core.discover().await
    }

    #[tauri::command]
    pub async fn add_manual_host(
        core: Core<'_>,
        ip: String,
    ) -> Result<CandidateView, CommandError> {
        core.add_manual_host(&ip).await
    }

    #[tauri::command]
    pub async fn search_network(
        core: Core<'_>,
        text: String,
    ) -> Result<Vec<CandidateView>, CommandError> {
        core.search_network(&text).await
    }

    #[tauri::command]
    pub async fn start_run(
        core: Core<'_>,
        candidate_key: String,
        printer_id: Option<String>,
    ) -> Result<String, CommandError> {
        core.start_run(&candidate_key, printer_id.as_deref()).await
    }

    #[tauri::command]
    pub async fn start_task(
        core: Core<'_>,
        candidate_key: String,
        printer_id: Option<String>,
        task: Task,
    ) -> Result<String, CommandError> {
        core.start_task(&candidate_key, printer_id.as_deref(), task)
            .await
    }

    #[tauri::command]
    pub async fn advance(
        core: Core<'_>,
        run_id: String,
        input: Option<Input>,
    ) -> Result<AdvanceView, CommandError> {
        core.advance(&run_id, input).await
    }

    #[tauri::command]
    pub fn run_busy(core: Core<'_>, run_id: String) -> Option<Busy> {
        core.run_busy(&run_id)
    }

    #[tauri::command]
    pub fn search_progress(core: Core<'_>, network: bool) -> Option<SearchView> {
        core.search_progress(network)
    }

    #[tauri::command]
    pub fn stop_run(core: Core<'_>, run_id: String) {
        core.stop_run(&run_id)
    }

    #[tauri::command]
    pub async fn start_again(core: Core<'_>, run_id: String) -> Result<String, CommandError> {
        core.start_again(&run_id).await
    }

    /// Closes the app although a printer is part-way changed: the user was told and chose to.
    #[tauri::command]
    pub fn close_anyway(app: tauri::AppHandle, core: Core<'_>) {
        core.log("closed by the user with work under way", &[]);
        app.exit(0);
    }

    #[tauri::command]
    pub async fn unfinished_runs(core: Core<'_>) -> Result<Vec<RunSummary>, CommandError> {
        Ok(core.unfinished_runs().await)
    }

    #[tauri::command]
    pub async fn dismiss_run(core: Core<'_>, run_id: String) -> Result<(), CommandError> {
        core.dismiss_run(&run_id).await
    }

    #[tauri::command]
    pub async fn forget_moonraker(core: Core<'_>, run_id: String) -> Result<bool, CommandError> {
        core.forget_moonraker(&run_id).await
    }

    #[tauri::command]
    pub async fn export_bundle(
        core: Core<'_>,
        run_id: String,
        mask: bool,
    ) -> Result<String, CommandError> {
        core.export_bundle(&run_id, mask).await
    }

    #[tauri::command]
    pub async fn printer_backups(
        core: Core<'_>,
        candidate_key: String,
    ) -> Result<Vec<KeptBackup>, CommandError> {
        core.printer_backups(&candidate_key).await
    }

    #[tauri::command]
    pub async fn delete_printer_backup(
        core: Core<'_>,
        candidate_key: String,
        path: String,
    ) -> Result<Vec<KeptBackup>, CommandError> {
        core.delete_printer_backup(&candidate_key, &path).await
    }

    #[tauri::command]
    pub async fn record_printer(
        core: Core<'_>,
        candidate_key: String,
    ) -> Result<String, CommandError> {
        core.record_printer(&candidate_key).await
    }
}
