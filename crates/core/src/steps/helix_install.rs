// SPDX-License-Identifier: GPL-3.0-or-later

//! `helix_install`: downloads the current HelixScreen release and its `install.sh` on the PC,
//! verifies both, uploads them to the printer and runs `install.sh --progress` there, following
//! its `HELIX-PROGRESS` lines to the result. The uninstall mode uploads and runs only
//! `install.sh --uninstall`. `install.sh` is the release list's `installer` entry, or else the
//! copy inside the platform's build.

use super::download::{fetch_unless_stopped, DownloadError};
use super::job::{self, Followed};
use super::printing;
use super::progress::{parse_progress_line, ProgressEvent, StepStatus};
use super::release::{self, safe_name, ReleaseAsset, ReleaseManifest};
use super::sudo::{self, SudoPlan};
use super::{StepCtx, StepOutcome, UPDATED_TO_FACT};
use crate::busy::{Amount, StageKind, Unit};
use crate::cache::{cached_path, part_path, sha256_hex};
use crate::identify::GENERIC_REFUSE_DOC;
use crate::manifest::{Artifact, Channel, PlatformSel, Step};
use crate::run_state::DoneKind;
use crate::runner::Input;
use crate::transport::ssh_russh::sh_quote;
use crate::transport::{RemoteJob, SshSession, TransportError};
use crate::version::ReleaseVersion;
use std::path::{Path, PathBuf};
use std::time::Duration;

pub use super::release::{new_install_channel, releases_manifest_url};

/// The guide to removing HelixScreen without this installer.
pub const MANUAL_REMOVAL_GUIDE: &str = "https://helixscreen.org/installation/#uninstalling";

/// How long install.sh may print nothing before the install counts as hung. Extracting the
/// release onto a MIPS printer's slow flash takes minutes without a line of output.
pub const HELIX_INSTALL_SILENCE: Duration = Duration::from_secs(15 * 60);
const DEFAULT_DIR: &str = "/tmp";
/// Prints the installed HelixScreen's version, one tagged line per install. A running
/// `helix-screen` (or the `-egl` or `-fbdev` build the launcher picked) is found through its
/// `/proc/<pid>/exe` link, or through its command line when that link is unreadable (a binary
/// with file capabilities, read as another user), and is asked for its own `--version` line
/// (`helix-screen 1.1.0-beta.9 (9ed38c74d5)`), else its tree's `release_info.json` is read, as
/// `running <version>`, and nothing else is read:
/// a build copied over an install by hand leaves that install's `release_info.json` behind. With
/// nothing running, every place install.sh installs to is read, the Forge-X payload root and the
/// root its record names included, each as `found <version>`: an old standalone tree can sit
/// beside the current payload.
///
/// A binary is run only when it holds the `--version` handler's format string: before 0.9.1
/// `--version` was an unknown argument and the binary started a second UI on the panel. The
/// string sits between NUL-terminated strings and BusyBox `grep` stops at a NUL, so the file is
/// split at NULs first. It runs with stdin closed under a shell watchdog (TERM after five
/// seconds, KILL one second later), since BusyBox on these printers has `timeout`, `timeout -t`
/// or neither. When the binary exits first the watchdog's sleep is killed with KILL: a sleep
/// forked a moment earlier can still hold the watchdog's TERM trap and would survive a TERM.
/// Only a line shaped like a version counts.
pub const INSTALLED_VERSION_PROBE: &str = r#"s() { case "$1" in "helix-screen "[0-9]*.[0-9]*|v[0-9]*.[0-9]*|[0-9]*.[0-9]*) echo "$1" ;; esac; }; b() { [ -x "$1" ] && tr '\000' '\n' < "$1" 2>/dev/null | grep -qxF 'helix-screen %s' || return 0; s "$( { "$1" --version </dev/null 2>/dev/null & _b=$!; ( _q=; _t=; trap '_q=1; [ -n "$_t" ] && kill -9 $_t 2>/dev/null' TERM; sleep 5 & _t=$!; [ -z "$_q" ] && wait $_t; [ -n "$_q" ] && { kill -9 $_t 2>/dev/null; exit 0; }; kill $_b 2>/dev/null; _t=; sleep 1 & _t=$!; [ -z "$_q" ] && wait $_t; [ -n "$_q" ] && { kill -9 $_t 2>/dev/null; exit 0; }; kill -9 $_b 2>/dev/null ) </dev/null >/dev/null 2>&1 & _w=$!; wait $_b; kill $_w 2>/dev/null; wait $_w; } | head -n 1)"; }; i() { [ -f "$1/release_info.json" ] && s "$(sed -n 's/.*"version"[[:space:]]*:[[:space:]]*"\([^"]*\)".*/\1/p' "$1/release_info.json" | head -n 1)"; }; v() { r=$(i "$1"); [ -z "$r" ] && r=$(b "$1/bin/helix-screen"); [ -n "$r" ] && echo "$r"; }; p=$(pidof helix-screen helix-screen-egl helix-screen-fbdev 2>/dev/null | cut -d' ' -f1); e=; [ -n "$p" ] && e=$(readlink "/proc/$p/exe" 2>/dev/null); [ -n "$p" ] && [ -z "$e" ] && e=$(tr '\000' '\n' < "/proc/$p/cmdline" 2>/dev/null | head -n 1); case "$e" in /*/bin/helix-screen*) ;; *) e= ;; esac; if [ -n "$e" ]; then r=$(b "$e"); [ -z "$r" ] && r=$(i "${e%/bin/*}"); [ -n "$r" ] && { echo "running $r"; exit 0; }; fi; for f in /opt/config/mod_data/helixscreen_payload_root /usr/data/config/mod_data/helixscreen_payload_root; do [ -f "$f" ] && set -- "$@" "$(head -n 1 "$f")"; done; for d in "$@" /usr/data/helixscreen /mnt/UDISK/helixscreen /opt/helixscreen /opt/config/mod_data/helixscreen /usr/data/config/mod_data/helixscreen /srv/helixscreen /root/printer_software/helixscreen /root/helixscreen /home/*/helixscreen; do r=$(v "$d"); [ -n "$r" ] && echo "found $r"; done; true"#;
const VERSION_PROBE_TIMEOUT: Duration = Duration::from_secs(30);
/// The fact holding the installed HelixScreen's version (`v1.1.0-beta.9`).
const VERSION_FACT: &str = "helix_version";
const CLEANUP_TIMEOUT: Duration = Duration::from_secs(30);
/// Hashing a 70 MB release on a K1's MIPS core takes seconds; a slow one is still cheaper than
/// sending it again.
const REMOTE_HASH_TIMEOUT: Duration = Duration::from_secs(120);
/// Fact holding the remote paths this run uploaded, so a later step or a reopened run can still
/// remove them.
const UPLOADED_FACT: &str = "helix_install_uploaded";
const TOO_OLD: &str = "This HelixScreen release is older than this installer supports. Choose a newer release or update the installer.";
const TITLE: &str = "Installing HelixScreen";
const UNINSTALL_TITLE: &str = "Removing HelixScreen";
const DRY_RUN_TITLE: &str = "Checking the printer with the HelixScreen installer";
const COPYING: &str = "Copying the HelixScreen files to the printer";
const ALREADY_THERE: &str = "The HelixScreen files are already on the printer";
const COPYING_INSTALLER: &str = "Copying the HelixScreen installer to the printer";
const INSTALLER_ALREADY_THERE: &str = "The HelixScreen installer is already on the printer";

/// What `install.sh` is asked to do.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    Install,
    Update,
    Uninstall,
}

/// What install.sh is asked to do, and whether only as a `--dry-run`, or not at all: a `check`
/// resolves the release and checks it without the printer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Run {
    pub mode: Mode,
    pub dry_run: bool,
    pub check: bool,
}

impl Run {
    /// The stage install.sh itself runs in.
    fn stage(self) -> StageKind {
        match (self.dry_run, self.mode) {
            (true, _) => StageKind::Check,
            (false, Mode::Uninstall) => StageKind::Remove,
            (false, Mode::Update) => StageKind::Update,
            (false, Mode::Install) => StageKind::Install,
        }
    }

    /// What install.sh is doing, in the run screen's words: `tag` is the release it installs,
    /// `installed` the version it replaces when that is known.
    fn doing(self, tag: &str, installed: Option<&ReleaseVersion>) -> String {
        let version = tag.trim_start_matches('v');
        match (self.dry_run, self.mode, installed) {
            (true, _, _) => format!("Checking HelixScreen {version} on your printer"),
            (false, Mode::Uninstall, _) => "Removing HelixScreen".into(),
            (false, Mode::Update, Some(from)) => {
                format!("Updating HelixScreen {from} \u{2192} {version}")
            }
            (false, Mode::Update, None) => format!("Updating HelixScreen to {version}"),
            (false, Mode::Install, _) => format!("Installing HelixScreen {version}"),
        }
    }

    fn title(self) -> &'static str {
        match (self.dry_run, self.mode) {
            (true, _) => DRY_RUN_TITLE,
            (false, Mode::Uninstall) => UNINSTALL_TITLE,
            (false, Mode::Install | Mode::Update) => TITLE,
        }
    }
}

/// `channel` is the recipe's pin, if any. An update with no pin, and no run-wide override,
/// follows the installed version: a prerelease reads the beta channel, else stable.
pub async fn run(
    ctx: &mut StepCtx<'_>,
    platform: &PlatformSel,
    channel: Option<Channel>,
    run: Run,
    dir: Option<&str>,
    input: Option<Input>,
) -> StepOutcome {
    if run.check {
        return check(ctx, platform, channel).await;
    }
    if let Some(ask) = ctx.need_login(input).await {
        return ask;
    }
    let platform = match resolve_platform(ctx, platform) {
        Ok(p) => p,
        Err(stop) => return stop,
    };
    if let Some(running) = ctx.job.clone() {
        return follow(ctx, &running, &platform, run).await;
    }
    let prepared = ctx.session.prepared_install.take();
    if let Some(prepared) = prepared.filter(|p| p.step == ctx.step) {
        // install.sh restarts services, and some removals restart the printer: a print that
        // started since the check below stops the launch too.
        if !run.dry_run {
            if let Some(refused) = refuse_while_printing(ctx).await {
                return refused;
            }
        }
        let doing = prepared.doing.clone();
        return match start(ctx, prepared).await {
            Ok(started) => {
                *ctx.job = Some(started);
                ctx.live.phase(run.stage(), doing);
                progress(run.title().into(), None)
            }
            Err(stop) => stop,
        };
    }
    if ctx.calls == 0 {
        let verb = match (run.dry_run, run.mode) {
            (true, _) => "check the printer for",
            (false, Mode::Uninstall) => "remove",
            (false, _) => "install",
        };
        return progress(format!("Preparing to {verb} HelixScreen"), None);
    }
    // Nothing is read from, copied to or run on a printer that prints, a dry run included:
    // the copy and install.sh load a small printer enough to spoil the print.
    if let Some(refused) = refuse_while_printing(ctx).await {
        return refused;
    }
    // The run-wide override (testing, beta testers) wins over the recipe.
    let pinned = ctx.channel_override.or(channel);
    // An unpinned update of a prerelease takes the newest of beta and stable, so a beta tester
    // reaches the stable release once it is out; a stable install only ever reads stable.
    let (channels, installed, on_printer) = match run.mode {
        Mode::Update => match installed_version(ctx).await {
            Ok((v, on_printer)) => (release::update_channels(pinned, &v), Some(v), on_printer),
            Err(stop) => return stop,
        },
        Mode::Install | Mode::Uninstall => {
            match release::new_install_channels(ctx.env, ctx.release_keys, pinned).await {
                Ok(channels) => (channels, None, false),
                Err(stop) => return stop,
            }
        }
    };
    let target = Target {
        platform: &platform,
        channels: &channels,
        installed: installed.as_ref(),
        on_printer,
    };
    match prepare(ctx, target, run, dir.unwrap_or(DEFAULT_DIR)).await {
        Ok(prepared) => {
            let title = prepared.title(run.mode);
            ctx.session.prepared_install = Some(prepared);
            // Everything above refused or failed with the printer unchanged; the launch is
            // where a committing step starts to change it.
            if ctx.recipe.get(ctx.step).is_some_and(Step::commits) {
                ctx.commit_before_acting();
            }
            progress(title.into(), None)
        }
        // Waiting on the user keeps a dry run's files for the launch that follows; any other
        // stop leaves nothing behind.
        Err(stop @ StepOutcome::NeedInput(_)) => stop,
        Err(stop) => {
            remove_uploaded(ctx).await;
            stop
        }
    }
}

/// A `check` step: the release a new install would take, checked as the install will check it.
/// It needs no login and sends nothing to the printer.
async fn check(
    ctx: &mut StepCtx<'_>,
    platform: &PlatformSel,
    channel: Option<Channel>,
) -> StepOutcome {
    let platform = match resolve_platform(ctx, platform) {
        Ok(p) => p,
        Err(stop) => return stop,
    };
    let pinned = ctx.channel_override.or(channel);
    let resolved = async {
        let channels = release::new_install_channels(ctx.env, ctx.release_keys, pinned).await?;
        let target = Target {
            platform: &platform,
            channels: &channels,
            installed: None,
            on_printer: false,
        };
        resolve(ctx, target, Mode::Install).await
    }
    .await;
    match resolved {
        Ok(r) => {
            ctx.log(format!(
                "HelixScreen {} for {platform} can be installed here",
                r.offered
            ));
            StepOutcome::Done
        }
        Err(stop) => stop,
    }
}

fn progress(title: String, fraction: Option<f32>) -> StepOutcome {
    StepOutcome::Progress {
        title,
        detail: None,
        fraction,
    }
}

/// The recipe's fixed platform, or the one it maps this printer's `cpu_arch` fact to.
fn resolve_platform(ctx: &StepCtx<'_>, sel: &PlatformSel) -> Result<String, StepOutcome> {
    match sel {
        PlatformSel::Fixed(p) => Ok(p.clone()),
        PlatformSel::FromArch { from_arch } => {
            let arch = ctx.facts.get("cpu_arch").and_then(|v| v.as_str());
            match arch.and_then(|a| from_arch.get(a)) {
                Some(p) => Ok(p.clone()),
                None => Err(StepOutcome::Refused {
                    doc: GENERIC_REFUSE_DOC.into(),
                    reason: format!(
                        "there is no HelixScreen build for this printer's CPU ({})",
                        arch.unwrap_or("unknown")
                    ),
                }),
            }
        }
    }
}

/// The installed HelixScreen's version. The running `helix-screen`'s own version decides when one
/// runs: Moonraker's `helix_version` can lag it. With nothing running, the highest of every
/// install found on the printer and Moonraker's answer counts, never the first found, so a stale
/// copy beside the current install cannot cause a downgrade. An update that cannot tell is
/// refused, since it could otherwise install an older release over a newer one. The flag says
/// whether the printer itself holds an install: Moonraker can still report one that was removed.
async fn installed_version(ctx: &mut StepCtx<'_>) -> Result<(ReleaseVersion, bool), StepOutcome> {
    let read = match ctx.ssh().await {
        Ok(s) => {
            s.exec(INSTALLED_VERSION_PROBE, None, VERSION_PROBE_TIMEOUT)
                .await
        }
        Err(e) => Err(e),
    };
    let text = match read {
        Ok(out) if out.exit == 0 => out.stdout,
        Ok(_) => String::new(),
        Err(e) => {
            ctx.drop_ssh();
            return Err(StepOutcome::failed(format!(
                "could not read the installed HelixScreen version: {e}"
            )));
        }
    };
    let reported = ctx
        .facts
        .get(VERSION_FACT)
        .and_then(|v| v.as_str())
        .and_then(|t| ReleaseVersion::parse(t).map(|v| (t.to_string(), v)));
    let (chosen, on_printer) = match read_versions(&text) {
        (Some(running), _) => (Some(running), true),
        (None, found) => {
            let on_printer = !found.is_empty();
            let highest = found
                .into_iter()
                .chain(reported)
                .max_by(|a, b| a.1.cmp(&b.1));
            (highest, on_printer)
        }
    };
    match chosen {
        Some((token, v)) => {
            ctx.facts
                .insert(VERSION_FACT.into(), serde_json::json!(token));
            Ok((v, on_printer))
        }
        None => Err(StepOutcome::Refused {
            doc: ctx.printer_doc(),
            reason: "the installer cannot tell which HelixScreen version is on this printer, \
                     so it will not update it: an update never installs an older version. \
                     Reinstall HelixScreen following this printer's install guide"
                .into(),
        }),
    }
}

/// A version as the printer printed it, and parsed.
type Tagged = (String, ReleaseVersion);

/// The probe's `running` version, and every `found` one (an untagged line counts as found).
/// Each line holds a bare version or a `helix-screen <version> (<hash>)` line.
fn read_versions(text: &str) -> (Option<Tagged>, Vec<Tagged>) {
    let version_in = |line: &str| {
        line.split_whitespace()
            .find_map(|t| ReleaseVersion::parse(t).map(|v| (t.to_string(), v)))
    };
    let mut found = Vec::new();
    for line in text.lines() {
        match line.trim().strip_prefix("running ") {
            Some(rest) => {
                if let Some(v) = version_in(rest) {
                    return (Some(v), Vec::new());
                }
            }
            None => found.extend(version_in(line.trim().trim_start_matches("found "))),
        }
    }
    (None, found)
}

/// What a launch installs: the platform's build from the newest release of `channels` (the
/// first wins a tie), and for an update only when that release is newer than `installed`.
#[derive(Clone, Copy)]
struct Target<'a> {
    platform: &'a str,
    channels: &'a [Channel],
    installed: Option<&'a ReleaseVersion>,
    /// The printer holds the install this one replaces, so a finished run is an update.
    on_printer: bool,
}

/// A launch whose files are verified on this computer and checked against the printer's
/// copies, announced to the user and started by the step's next call. Held in memory only.
pub(crate) struct PreparedLaunch {
    /// The run's step this launch belongs to.
    step: usize,
    /// (local, remote) for each file the printer does not already hold.
    to_send: Vec<(PathBuf, String)>,
    command: String,
    sudo_password: Option<String>,
    /// What goes to the printer, as the run screen says it while it does.
    sending: String,
    /// What install.sh is doing, once it runs.
    doing: String,
}

impl PreparedLaunch {
    /// The progress line while the files go to the printer, or once they are found there.
    fn title(&self, mode: Mode) -> &'static str {
        match (mode, self.to_send.is_empty()) {
            (Mode::Uninstall, true) => INSTALLER_ALREADY_THERE,
            (Mode::Uninstall, false) => COPYING_INSTALLER,
            (_, true) => ALREADY_THERE,
            (_, false) => COPYING,
        }
    }
}

/// Sends what the printer lacks and starts install.sh there.
/// A file goes into the uploaded record only once it is on the printer, so a cleanup never
/// removes a file of that name this run did not put there.
async fn start(ctx: &mut StepCtx<'_>, p: PreparedLaunch) -> Result<RemoteJob, StepOutcome> {
    let mut sent_files = Vec::new();
    let live = ctx.live;
    if !p.to_send.is_empty() {
        live.phase(StageKind::Send, p.sending.clone());
    }
    let total: u64 = p
        .to_send
        .iter()
        .map(|(local, _)| std::fs::metadata(local).map_or(0, |m| m.len()))
        .sum();
    let sent = async {
        let ssh = ctx.ssh().await?;
        let mut before = 0;
        for (local, remote) in &p.to_send {
            let report = |n: u64| {
                live.amount(Some(Amount::bytes(before + n, total)));
                !live.stopping_now()
            };
            ssh.upload_reporting(local, remote, &report).await?;
            before += std::fs::metadata(local).map_or(0, |m| m.len());
            sent_files.push(remote.clone());
        }
        ssh.spawn_detached(&p.command, p.sudo_password.as_deref())
            .await
    }
    .await;
    let mut uploaded = uploaded_files(ctx);
    for remote in sent_files {
        if !uploaded.contains(&remote) {
            uploaded.push(remote);
        }
    }
    if !uploaded.is_empty() {
        ctx.facts
            .insert(UPLOADED_FACT.into(), serde_json::json!(uploaded));
    }
    match sent {
        Ok(job) => Ok(job),
        Err(e) => Err(transport_stop(ctx, e).await),
    }
}

/// Ends a launch the printer's connection broke: the session is dropped and every file this
/// run sent is removed.
async fn transport_stop(ctx: &mut StepCtx<'_>, e: TransportError) -> StepOutcome {
    ctx.drop_ssh();
    remove_uploaded(ctx).await;
    match e {
        TransportError::Auth => sudo::refused(ctx),
        e => StepOutcome::failed(format!("could not start the installer on the printer: {e}")),
    }
}

/// The release a launch installs, checked before anything goes to the printer: newer than
/// `installed` for an update, a build for the platform, and an `install.sh` (fetched and
/// verified) this installer can drive.
struct Resolved {
    offered: ReleaseVersion,
    tag: String,
    /// The platform's build and the size the list gives it.
    tarball: Option<(Artifact, Option<u64>)>,
    script_sha256: String,
    script_local: PathBuf,
    /// Whether this `install.sh` records which channel ran it.
    takes_source: bool,
}

async fn resolve(
    ctx: &mut StepCtx<'_>,
    target: Target<'_>,
    mode: Mode,
) -> Result<Resolved, StepOutcome> {
    let (release, offered) = release::newest(ctx.env, ctx.release_keys, target.channels).await?;
    if let Some(installed) = target.installed {
        if !release::offers_update(installed, &offered) {
            return Err(StepOutcome::Complete {
                note: release::up_to_date_note(installed, target.channels, &offered),
                kind: DoneKind::UpToDate,
            });
        }
    }
    // Only a release that would be written is held to the installer's floor: a printer already
    // on it, or on something newer, is up to date.
    if mode != Mode::Uninstall {
        release::require_supported(&offered)?;
    }
    // Uninstalling needs only the installer, so a release whose list names it serves without
    // this platform's build.
    let tarball = match mode {
        Mode::Uninstall => None,
        Mode::Install | Mode::Update => {
            Some(release_tarball(&release, target.platform).map_err(StepOutcome::failed)?)
        }
    };
    let Some(cache) = ctx.cache_dir.map(PathBuf::from) else {
        return Err(StepOutcome::failed("no download cache directory is set"));
    };
    let (script_local, script_sha256) = match &release.installer {
        Some(entry) => listed_script(ctx, entry, &cache).await?,
        None => script_from_build(ctx, &release, target.platform, mode, &cache).await?,
    };
    // install.sh only understands --progress in newer releases; an older one prints its usage
    // and exits, after the upload has already filled the printer's /tmp.
    let script_text = std::fs::read(&script_local)
        .map_err(|e| StepOutcome::failed(format!("install.sh: {e}")))?;
    let script_text = String::from_utf8_lossy(&script_text);
    if !handles(&script_text, "--progress") {
        return Err(StepOutcome::failed(TOO_OLD));
    }
    Ok(Resolved {
        offered,
        tag: release.tag,
        tarball,
        script_sha256,
        script_local,
        takes_source: handles(&script_text, "--source"),
    })
}

/// The `install.sh` the release list's `installer` entry names, checked against the entry.
/// Returns the file and its sha256.
async fn listed_script(
    ctx: &mut StepCtx<'_>,
    entry: &ReleaseAsset,
    cache: &Path,
) -> Result<(PathBuf, String), StepOutcome> {
    let script = entry.artifact("install.sh");
    let live = ctx.live;
    live.phase(StageKind::Download, "Downloading the HelixScreen installer");
    let cap = entry.size.unwrap_or(release::MAX_SCRIPT_BYTES);
    let local = fetch_unless_stopped(ctx.env, ctx.live, &script, Some(cap), cache, &|d, t| {
        live.amount(downloaded(d, t))
    })
    .await
    .map_err(|e| {
        StepOutcome::failed(match e {
            DownloadError::HashMismatch { expected, got } => format!(
                "install.sh ({}) does not match the hash the signed release list gives it \
                 (expected {expected}, got {got}), so it was not sent to the printer and \
                 nothing was installed.",
                script.url
            ),
            DownloadError::Network(e) => format!(
                "could not fetch install.sh from the URL the signed release list gives it \
                 ({}): {e}. Nothing else was tried, because only the file that list describes \
                 is trusted.",
                script.url
            ),
            e => format!("install.sh: {e}"),
        })
    })?;
    if let Some(want) = entry.size {
        let got = std::fs::metadata(&local)
            .map_err(|e| StepOutcome::failed(format!("install.sh: {e}")))?
            .len();
        if got != want {
            return Err(StepOutcome::failed(format!(
                "install.sh ({}) is {got} bytes, but the signed release list gives it {want}, \
                 so it was not sent to the printer and nothing was installed.",
                script.url
            )));
        }
    }
    Ok((local, script.sha256))
}

/// The `install.sh` inside this platform's build, for a release list with no `installer` entry:
/// the build is checked against the list's hash before it is opened. Returns the file taken out
/// and its sha256. A removal the release cannot provide this for is refused with the manual way.
async fn script_from_build(
    ctx: &mut StepCtx<'_>,
    release: &ReleaseManifest,
    platform: &str,
    mode: Mode,
    cache: &Path,
) -> Result<(PathBuf, String), StepOutcome> {
    let unavailable = |why: String| match mode {
        Mode::Uninstall => StepOutcome::Refused {
            doc: MANUAL_REMOVAL_GUIDE.into(),
            reason: format!(
                "The installer cannot get HelixScreen's remover from a signed release: {why}. \
                 Nothing was changed. You can remove HelixScreen by hand; the guide shows how."
            ),
        },
        Mode::Install | Mode::Update => StepOutcome::failed(why),
    };
    let (build, size) = release_tarball(release, platform).map_err(unavailable)?;
    let name = build.filename.clone().unwrap_or_default();
    ctx.log(format!(
        "the release list for {} names no install.sh, so it is taken from {name}",
        release.tag
    ));
    let live = ctx.live;
    live.phase(
        StageKind::Download,
        format!(
            "Downloading HelixScreen {}",
            release.tag.trim_start_matches('v')
        ),
    );
    let local = fetch_unless_stopped(ctx.env, ctx.live, &build, size, cache, &|d, t| {
        live.amount(downloaded(d, t))
    })
    .await
    .map_err(|e| StepOutcome::failed(format!("{name}: {e}")))?;
    let script = tokio::task::spawn_blocking(move || release::install_sh_in_archive(&local))
        .await
        .map_err(|e| StepOutcome::failed(format!("{name}: {e}")))?
        .map_err(|why| unavailable(format!("{name} cannot be used: {why}")))?;
    let sha256 = sha256_hex(&script);
    let path = cached_path(cache, &sha256);
    let part = part_path(cache, &sha256);
    std::fs::write(&part, &script)
        .and_then(|()| std::fs::rename(&part, &path))
        .map_err(|e| StepOutcome::failed(format!("install.sh: {e}")))?;
    Ok((path, sha256))
}

async fn prepare(
    ctx: &mut StepCtx<'_>,
    target: Target<'_>,
    run: Run,
    dir: &str,
) -> Result<PreparedLaunch, StepOutcome> {
    let mode = run.mode;
    let Resolved {
        tag,
        tarball,
        script_sha256,
        script_local,
        takes_source,
        ..
    } = resolve(ctx, target, mode).await?;
    let version = tag.trim_start_matches('v').to_string();
    let live = ctx.live;
    let sudo_password = sudo_password(ctx).await?;
    let Some(cache) = ctx.cache_dir.map(PathBuf::from) else {
        return Err(StepOutcome::failed("no download cache directory is set"));
    };

    let tarball_local = match &tarball {
        Some((t, size)) => {
            let name = t.filename.clone().unwrap_or_default();
            live.phase(
                StageKind::Download,
                format!("Downloading HelixScreen {version}"),
            );
            let report = |d, n| live.amount(downloaded(d, n));
            let local = fetch_unless_stopped(ctx.env, ctx.live, t, *size, &cache, &report)
                .await
                .map_err(|e| StepOutcome::failed(format!("{name}: {e}")))?;
            Some((local, name))
        }
        None => None,
    };

    let dir = dir.trim_end_matches('/');
    let script_remote = format!("{dir}/install.sh");
    let tarball_remote = tarball_local
        .as_ref()
        .map(|(_, name)| format!("{dir}/{name}"));
    let command = match &tarball_remote {
        Some(remote) => format!(
            "sh {} --local {} --progress{}{}{}",
            sh_quote(&script_remote),
            sh_quote(remote),
            if mode == Mode::Update {
                " --update"
            } else {
                ""
            },
            // An install.sh that does not know the flag refuses the whole command.
            if takes_source {
                " --source helix-installer"
            } else {
                ""
            },
            // install.sh's --dry-run exits at its confirm point, before the first change.
            if run.dry_run { " --dry-run" } else { "" }
        ),
        None => format!("sh {} --uninstall --progress", sh_quote(&script_remote)),
    };
    // Files an earlier step of this run (the dry run) uploaded are sent again only if they no
    // longer read back as the verified ones.
    let earlier = uploaded_files(ctx);
    let mut sends: Vec<(PathBuf, String, String)> = Vec::new();
    if let (Some((local, _)), Some(remote), Some((t, _))) =
        (&tarball_local, &tarball_remote, &tarball)
    {
        sends.push((local.clone(), remote.clone(), t.sha256.clone()));
    }
    sends.push((script_local.clone(), script_remote.clone(), script_sha256));
    live.phase(StageKind::Send, "Checking what is already on your printer");
    let checked = async {
        let ssh = ctx.ssh().await?;
        let mut to_send = Vec::new();
        for (local, remote, sha256) in &sends {
            if !(earlier.contains(remote) && remote_matches(ssh, local, remote, sha256).await) {
                to_send.push((local.clone(), remote.clone()));
            }
        }
        Ok(to_send)
    }
    .await;
    if mode == Mode::Update && !run.dry_run && target.on_printer {
        ctx.facts
            .insert(UPDATED_TO_FACT.into(), serde_json::json!(tag));
    }
    let doing = run.doing(&tag, target.installed);
    match checked {
        Ok(to_send) => Ok(PreparedLaunch {
            step: ctx.step,
            to_send,
            command,
            sudo_password,
            sending: match mode {
                Mode::Uninstall => "Sending the removal tool to your printer".into(),
                Mode::Install | Mode::Update => {
                    format!("Sending HelixScreen {version} to your printer")
                }
            },
            doing,
        }),
        Err(e) => Err(transport_stop(ctx, e).await),
    }
}

/// The release's build for `platform`, named for upload, with the size the list gives it.
fn release_tarball(
    release: &ReleaseManifest,
    platform: &str,
) -> Result<(Artifact, Option<u64>), String> {
    let Some(asset) = release.assets.get(platform) else {
        return Err(format!(
            "HelixScreen {} has no build for platform {platform}",
            release.tag
        ));
    };
    let name = asset.file_name().to_string();
    if !safe_name(&name) {
        return Err(format!(
            "the release list names an unusable file: {}",
            asset.url
        ));
    }
    Ok((asset.artifact(&name), asset.size))
}

/// Whether `install.sh` has a case arm for `flag`.
fn handles(script: &str, flag: &str) -> bool {
    let (last, more) = (format!("{flag})"), format!("{flag}|"));
    script
        .lines()
        .any(|l| l.contains(&last) || l.contains(&more))
}

/// The remote paths this run uploaded and has not removed yet.
fn uploaded_files(ctx: &StepCtx<'_>) -> Vec<String> {
    ctx.facts
        .get(UPLOADED_FACT)
        .and_then(|v| v.as_array())
        .map(|a| {
            a.iter()
                .filter_map(|v| v.as_str())
                .map(String::from)
                .collect()
        })
        .unwrap_or_default()
}

/// True when `remote` on the printer has `local`'s size and the sha256 it was verified against,
/// by `sha256sum` or BusyBox's. Anything else, a printer without either tool included, is false.
async fn remote_matches(
    ssh: &mut (dyn SshSession + 'static),
    local: &std::path::Path,
    remote: &str,
    sha256: &str,
) -> bool {
    let Ok(size) = std::fs::metadata(local).map(|m| m.len()) else {
        return false;
    };
    let p = sh_quote(remote);
    let cmd = format!("wc -c < {p} && {{ sha256sum {p} 2>/dev/null || busybox sha256sum {p} ; }}");
    let Ok(out) = ssh.exec(&cmd, None, REMOTE_HASH_TIMEOUT).await else {
        return false;
    };
    let mut lines = out.stdout.lines();
    let got_size = lines.next().and_then(|l| l.trim().parse::<u64>().ok());
    let got_sha = lines
        .next()
        .and_then(|l| l.split_whitespace().next())
        .map(str::to_ascii_lowercase);
    out.exit == 0 && got_size == Some(size) && got_sha.as_deref() == Some(sha256)
}

/// `printing::refuse_while_printing`, with every file this run sent removed before the refusal,
/// so a printer that prints is left as the run found it.
async fn refuse_while_printing(ctx: &mut StepCtx<'_>) -> Option<StepOutcome> {
    let refused = printing::refuse_while_printing(ctx).await?;
    remove_uploaded(ctx).await;
    Some(refused)
}

/// Removes the exact files this run uploaded. A failure is logged, never a step failure.
pub(crate) async fn remove_uploaded(ctx: &mut StepCtx<'_>) {
    let Some(files) = ctx.facts.remove(UPLOADED_FACT) else {
        return;
    };
    let paths: Vec<String> = files
        .as_array()
        .map(|a| a.iter().filter_map(|v| v.as_str()).map(sh_quote).collect())
        .unwrap_or_default();
    if paths.is_empty() {
        return;
    }
    let command = format!("rm -f {}", paths.join(" "));
    let ran = match ctx.ssh().await {
        Ok(s) => s.exec(&command, None, CLEANUP_TIMEOUT).await,
        Err(e) => Err(e),
    };
    match ran {
        Ok(out) if out.exit == 0 => {}
        Ok(out) => ctx.log(format!(
            "could not remove the uploaded installer files (exit {})",
            out.exit
        )),
        Err(e) => {
            ctx.drop_ssh();
            ctx.log(format!(
                "could not remove the uploaded installer files: {e}"
            ));
        }
    }
}

/// install.sh calls sudo itself, which cannot prompt from a detached job, so a login without
/// passwordless sudo runs the whole installer through sudo with the held password, or the one
/// the user typed for sudo after a key login. Run as
/// root, install.sh still installs for the Klipper service user: it finds that user from the
/// klipper service, the process table and /home, never from who started it.
async fn sudo_password(ctx: &mut StepCtx<'_>) -> Result<Option<String>, StepOutcome> {
    match sudo::plan(ctx).await? {
        SudoPlan::AsLoginUser => Ok(None),
        SudoPlan::WithPassword(pw) => Ok(Some(pw)),
    }
}

/// Kills the installer that named `found`, then removes the uploads; a job that could not be
/// killed keeps its files, since it may still be reading them.
async fn stop_wrong_platform(
    ctx: &mut StepCtx<'_>,
    running: &RemoteJob,
    found: &str,
    platform: &str,
) -> StepOutcome {
    let sudo_password = match sudo::plan(ctx).await {
        Ok(SudoPlan::WithPassword(pw)) => Some(pw),
        Ok(_) => None,
        Err(stop) => return stop,
    };
    let killed = job::kill(ctx, running, sudo_password.as_deref()).await;
    job::ended(ctx, running, false).await;
    let reason = format!("the installer found platform {found}, but this printer needs {platform}");
    match killed {
        Ok(()) => {
            remove_uploaded(ctx).await;
            StepOutcome::failed(format!("{reason}; it was stopped before installing"))
        }
        Err(why) => StepOutcome::failed(format!(
            "{reason}, and it could not be stopped ({why}); it may still be running on the printer"
        )),
    }
}

/// Ends the dry run the step is following, which has changed nothing on the printer.
pub(crate) async fn stop_dry_run(ctx: &mut StepCtx<'_>) {
    let dry_run = matches!(
        ctx.recipe.get(ctx.step),
        Some(Step::HelixInstall { dry_run: true, .. })
    );
    let Some(running) = ctx.job.clone().filter(|_| dry_run) else {
        return;
    };
    let sudo_password = match sudo::plan(ctx).await {
        Ok(SudoPlan::WithPassword(pw)) => Some(pw),
        _ => None,
    };
    if let Err(why) = job::kill(ctx, &running, sudo_password.as_deref()).await {
        ctx.log(format!("the stopped check may still be running: {why}"));
    }
    job::ended(ctx, &running, true).await;
}

/// A later step of the recipe installs for real.
fn install_follows(ctx: &StepCtx<'_>) -> bool {
    ctx.recipe.iter().skip(ctx.step + 1).any(|s| {
        matches!(
            s,
            Step::HelixInstall {
                dry_run: false,
                uninstall: false,
                check: false,
                ..
            }
        )
    })
}

/// A download's bytes as an amount, once the server has said how many there are.
fn downloaded(done: u64, total: Option<u64>) -> Option<Amount> {
    total.map(|t| Amount::bytes(done, t))
}

fn is_progress(line: &str) -> bool {
    parse_progress_line(line).is_some()
}

/// Success needs `result ok` and the installer's own platform equal to the chosen one.
async fn follow(
    ctx: &mut StepCtx<'_>,
    running: &RemoteJob,
    platform: &str,
    run: Run,
) -> StepOutcome {
    let followed = match job::follow(ctx, running, HELIX_INSTALL_SILENCE, is_progress).await {
        Ok(f) => f,
        Err(e) => {
            job::save_output(ctx, "the installer");
            return job::lost(ctx, "the installer", e);
        }
    };
    let events: Vec<ProgressEvent> = job::lines(ctx)
        .iter()
        .filter_map(|l| parse_progress_line(l))
        .collect();
    let reported = events.iter().find_map(|e| match e {
        ProgressEvent::Platform(p) => Some(p.clone()),
        _ => None,
    });
    let result = events.iter().find_map(|e| match e {
        ProgressEvent::Result { ok, reason } => Some((*ok, reason.clone())),
        _ => None,
    });
    let tail = job::tail(ctx, |l| !is_progress(l));
    let wrong_platform = reported.as_deref().is_some_and(|p| p != platform);
    if !matches!(followed, Followed::Event) || result.is_some() || wrong_platform {
        job::save_output(ctx, "the installer");
    }

    // install.sh names its platform before it changes anything, so a wrong one is stopped
    // there rather than left to install a build this printer does not run.
    if let (Some(p), None) = (&reported, &result) {
        if p != platform {
            return stop_wrong_platform(ctx, running, p, platform).await;
        }
    }

    if let Some((ok, reason)) = result {
        job::ended(ctx, running, ok).await;
        // A dry run that passed leaves its files for the install after it, which sends them
        // again only if they changed.
        if !(ok && run.dry_run && install_follows(ctx)) {
            remove_uploaded(ctx).await;
        }
        if !ok {
            let reason = reason.map_or_else(
                || "no reason given".into(),
                |r| job::without_secrets(ctx, &r),
            );
            return StepOutcome::failed(format!("the HelixScreen installer failed: {reason}"));
        }
        return match reported {
            Some(p) if p == platform => StepOutcome::Done,
            Some(p) => StepOutcome::failed(format!(
                "the installer installed platform {p}, but this printer needs {platform}"
            )),
            None => StepOutcome::failed("the installer did not report which platform it installed"),
        };
    }
    match followed {
        Followed::Event => {
            let last_step = events.iter().rev().find_map(|e| match e {
                ProgressEvent::Step {
                    n,
                    total,
                    status,
                    title,
                    detail,
                } => Some((*n, *total, *status, title.clone(), detail.clone())),
                _ => None,
            });
            match last_step {
                Some((n, total, status, title, detail)) => {
                    let done = if status == StepStatus::Start {
                        n.saturating_sub(1)
                    } else {
                        n
                    };
                    ctx.live.phase_if_unnamed(run.stage(), run.title());
                    ctx.live.amount((total > 0).then(|| Amount {
                        done: u64::from(done.min(total)),
                        total: u64::from(total),
                        unit: Unit::Steps,
                    }));
                    ctx.live.activity(Some(if detail.is_empty() {
                        title.clone()
                    } else {
                        format!("{title}: {detail}")
                    }));
                    StepOutcome::Progress {
                        title,
                        detail: (!detail.is_empty()).then_some(detail),
                        fraction: (total > 0).then(|| (done as f32 / total as f32).min(1.0)),
                    }
                }
                None => {
                    ctx.live.phase_if_unnamed(run.stage(), run.title());
                    progress(run.title().into(), None)
                }
            }
        }
        // `install.sh --uninstall` replaces the exit trap that sends the result line, so a
        // clean exit is the only success it reports.
        Followed::Exited(0) if run.mode == Mode::Uninstall => {
            job::ended(ctx, running, true).await;
            remove_uploaded(ctx).await;
            StepOutcome::Done
        }
        Followed::Exited(code) => {
            job::ended(ctx, running, false).await;
            remove_uploaded(ctx).await;
            StepOutcome::failed(format!(
                "the installer exited ({code}) without reporting a result{tail}"
            ))
        }
        Followed::Died => {
            job::ended(ctx, running, false).await;
            remove_uploaded(ctx).await;
            StepOutcome::failed("the installer stopped without reporting a result")
        }
        Followed::Silent => StepOutcome::failed(format!(
            "the installer printed nothing for {} minutes{tail}",
            HELIX_INSTALL_SILENCE.as_secs() / 60
        )),
    }
}
