// SPDX-License-Identifier: GPL-3.0-or-later

//! `backup` and `restore_backup`: the steps around `crate::backup`, with the printer reached
//! over SSH (files, free space, mounts) and Moonraker (its file roots and database folder).

use super::printing::{self, PrintState, MOONRAKER_ARG, PRINTING_HELP};
use super::sudo::{self, SudoPlan};
use super::{StepCtx, StepOutcome};
use crate::backup::{
    self, firmware_fit, host_backups, host_free, human_bytes, plan_restore, printer_backups,
    short_text, space_need, undo_db, utc_stamp, BackupJob, BackupRecord, ConfigLeaveOut, DbUndo,
    FileEntry, FirmwareFit, Found, FreeSpace, HelixFiles, HostDisk, Origin, Part, PartSize, Place,
    PrinterFs, RestoreJob, RestorePlan, RestoreRules, Scope, Service, Survey, Target, Tick,
};
use crate::manifest::Choice;
use crate::run_state::{FinishNote, MoonrakerHold};
use crate::runner::{unix_secs, Input, Prompt};
use crate::transport::ssh_russh::sh_quote;
use crate::transport::{Env, ExecOutput, Host};
use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

/// Where this app keeps backups on the computer, and how it reads free space there.
#[derive(Clone)]
pub struct BackupHost {
    pub dir: PathBuf,
    pub disk: Arc<dyn HostDisk>,
    /// The file that remembers the other folders backups were saved to, so a restore lists
    /// them too; `None` remembers none.
    pub folders_file: Option<PathBuf>,
}

impl BackupHost {
    /// The other folders backups were saved to, as remembered.
    pub fn other_folders(&self) -> Vec<PathBuf> {
        self.folders_file
            .as_ref()
            .and_then(|f| std::fs::read(f).ok())
            .and_then(|b| serde_json::from_slice::<Vec<PathBuf>>(&b).ok())
            .unwrap_or_default()
    }

    /// Remembers `folder` for later restores; the app's own folder needs no remembering.
    pub fn remember_folder(&self, folder: &Path) -> std::io::Result<()> {
        let Some(file) = &self.folders_file else {
            return Ok(());
        };
        let mut folders = self.other_folders();
        if folder == self.dir || folders.iter().any(|f| f == folder) {
            return Ok(());
        }
        folders.push(folder.to_path_buf());
        let json = serde_json::to_vec_pretty(&folders).map_err(std::io::Error::other)?;
        if let Some(dir) = file.parent() {
            std::fs::create_dir_all(dir)?;
        }
        crate::fs_atomic::write_atomic(file, &json)
    }

    /// Every finished backup of `printer_id` on this computer: the app's folder, then the
    /// remembered ones.
    pub fn backups(&self, printer_id: &str) -> Vec<Found> {
        let mut dirs = vec![self.dir.clone()];
        dirs.extend(self.other_folders());
        dirs.dedup();
        dirs.iter()
            .flat_map(|d| host_backups(d, printer_id))
            .collect()
    }
}

/// Set when the user went on without a backup.
pub const SKIPPED_FACT: &str = "backup_skipped";
/// Where this run's backup is, as `Place::describe` puts it.
pub const BACKUP_FACT: &str = "backup_location";

const SHORT: Duration = Duration::from_secs(60);
const LONG: Duration = Duration::from_secs(600);

/// Why Moonraker must not be stopped now, from what the printer says it is doing; a state that
/// could not be read refuses.
pub fn print_blocks_stop(state: &PrintState) -> Option<String> {
    match state {
        PrintState::Idle => None,
        PrintState::Printing(doing) => Some(format!(
            "the printer is {doing}: a backup or restore stops Moonraker, so it waits until the \
             printer is not printing"
        )),
        PrintState::Busy(why) => Some(format!(
            "{why}: a backup or restore stops Moonraker, so finish or cancel the print and turn \
             the heaters off first"
        )),
        PrintState::Unread => Some(
            "the installer could not read whether the printer is printing, so it does not stop \
             Moonraker"
                .into(),
        ),
    }
}

/// `Err` with the reason when the printer may be printing (`print_blocks_stop`).
async fn check_not_printing(ctx: &mut StepCtx<'_>) -> Result<(), String> {
    match print_blocks_stop(&printing::read(ctx).await) {
        Some(reason) => Err(reason),
        None => Ok(()),
    }
}

/// How long Moonraker may take to answer after it is started.
const MOONRAKER_START_TRIES: u32 = 45;
const MOONRAKER_START_POLL: Duration = Duration::from_secs(2);
const HELIX_STOP_TRIES: u32 = 10;
/// On some printers the start waits up to two minutes for Moonraker first.
const HELIX_START_TRIES: u32 = 130;
const HELIX_POLL: Duration = Duration::from_secs(1);
/// Prints `yes` while HelixScreen runs, in a mod's chroot or not. HelixScreen 1.0 also runs as
/// helix-screen-fbdev or helix-screen-egl; the kernel keeps 15 characters of a name.
const HELIX_RUNS: &str = "grep -qsx -e helix-screen -e helix-screen-fb -e helix-screen-eg \
                          /proc/[0-9]*/comm && echo yes || echo no";

/// The answer to `Prompt::Backup`.
#[derive(Debug, Clone, Deserialize)]
pub struct BackupAnswer {
    pub target: Target,
    /// Another folder on this computer than the app's own.
    #[serde(default)]
    pub folder: Option<String>,
    #[serde(default)]
    pub scope: Scope,
    /// Go on without a backup. The step takes it only with this set, and logs it.
    #[serde(default)]
    pub skip: bool,
}

/// Room for a backup in one place.
#[derive(Debug, Clone, Serialize)]
pub struct Room {
    pub location: String,
    /// `None` when the free space could not be read.
    pub free_bytes: Option<u64>,
    /// What a backup of every part needs there.
    pub need_all: u64,
    /// What the database and config alone need there.
    pub need_small: u64,
    /// A backup of every part fits.
    pub fits_all: bool,
    /// The database and config alone fit.
    pub fits_small: bool,
}

impl Room {
    fn new(location: String, free_bytes: Option<u64>, need_all: u64, need_small: u64) -> Room {
        let fits = |need: u64| free_bytes.is_some_and(|f| f >= need);
        Room {
            fits_all: fits(need_all),
            fits_small: fits(need_small),
            location,
            free_bytes,
            need_all,
            need_small,
        }
    }

    fn fits(&self, scope: Scope) -> bool {
        match scope {
            Scope::All => self.fits_all,
            Scope::DatabaseAndConfig => self.fits_small,
        }
    }
}

/// What `Prompt::Backup` shows.
#[derive(Debug, Clone, Serialize)]
pub struct BackupPrompt {
    pub parts: Vec<PartSize>,
    pub computer: Room,
    pub printer: Option<Room>,
    pub printer_note: Option<String>,
    pub short: Option<String>,
}

/// The state a backup or restore step keeps between runner calls, in memory only.
pub(crate) enum State {
    Asked(Survey),
    Copying(Box<BackupJob>),
    Choosing(Vec<Found>),
    Planned(Box<RestorePlan>),
    Restoring(Box<RestoreJob>),
}

/// The step's fields.
pub struct Spec<'s> {
    pub parts: &'s [Part],
    pub targets: &'s [Target],
    pub printer_dir: Option<&'s str>,
    pub moonraker: Option<&'s Service>,
    pub db_dir: Option<&'s str>,
    /// The firmware this recipe is for, on a printer with more than one.
    pub firmware: Option<&'s str>,
    pub helix: Option<&'s HelixFiles>,
    pub leave_out: Option<&'s ConfigLeaveOut>,
}

/// `PrinterFs` over the run's SSH session and Moonraker.
pub(crate) struct SshFs<'c, 'a> {
    ctx: &'c mut StepCtx<'a>,
    service: Option<Service>,
    helix: Option<Service>,
    /// The recipe's word on where the database is.
    db_dir: Option<String>,
    /// The database folder as the printer answered (`part_dir`).
    found_db: Option<String>,
    sudo_password: Option<String>,
    roots: Option<BTreeMap<String, String>>,
}

impl<'c, 'a> SshFs<'c, 'a> {
    fn new(ctx: &'c mut StepCtx<'a>, spec: &Spec<'_>, sudo_password: Option<String>) -> Self {
        SshFs {
            ctx,
            service: spec.moonraker.cloned(),
            helix: spec.helix.and_then(|h| h.service.clone()),
            db_dir: spec.db_dir.map(str::to_string),
            found_db: None,
            sudo_password,
            roots: None,
        }
    }

    async fn sh(&mut self, script: &str, timeout: Duration) -> Result<String, String> {
        let ran = match self.ctx.ssh().await {
            Ok(s) => s.exec(script, None, timeout).await,
            Err(e) => Err(e),
        };
        match ran {
            Ok(out) if out.exit == 0 => Ok(out.stdout),
            Ok(out) => Err(format!("exit {}: {}", out.exit, out.stderr.trim())),
            Err(e) => {
                self.ctx.drop_ssh();
                Err(e.to_string())
            }
        }
    }

    async fn roots(&mut self) -> Result<&BTreeMap<String, String>, String> {
        if self.roots.is_none() {
            let v = self
                .ctx
                .env
                .moonraker
                .get_json(self.ctx.host, "/server/files/roots")
                .await
                .map_err(|e| format!("Moonraker did not list its folders: {e}"))?;
            self.roots = Some(parse_roots(&v));
        }
        Ok(self.roots.get_or_insert_with(BTreeMap::new))
    }

    async fn root(&mut self, name: &str) -> Result<String, String> {
        self.roots()
            .await?
            .get(name)
            .cloned()
            .ok_or_else(|| format!("Moonraker names no {name} folder"))
    }
}

/// Moonraker's `/server/files/roots` answer as name to path.
pub fn parse_roots(v: &Value) -> BTreeMap<String, String> {
    v.as_array()
        .into_iter()
        .flatten()
        .filter_map(|r| {
            Some((
                r.get("name")?.as_str()?.to_string(),
                r.get("path")?.as_str()?.trim_end_matches('/').to_string(),
            ))
        })
        .collect()
}

/// The deprecated `database.database_path` Moonraker's `/server/config` shows, as written.
pub fn configured_db_path(config: &Value) -> Option<String> {
    let p = config.pointer("/config/database/database_path")?.as_str()?;
    let p = p.trim_end_matches('/');
    (!p.is_empty()).then(|| p.to_string())
}

/// Prints the folder Moonraker 0.9+ keeps its database in, by its own rule
/// (`moonraker/components/database.py#_get_database_folder`): `<data>/database`, unless
/// Moonraker runs with its default data path (no `-d`/`--datapath`), that folder holds no
/// `moonraker-sql.db`, and the legacy folder (`database_path`, else `~/.moonraker_database`)
/// is another folder holding `data.mdb`. `proc` is where the running processes are listed.
pub fn db_dir_script(data: &str, legacy: Option<&str>, proc: &str) -> String {
    format!(
        "d={data}/database; l={legacy}; \
         case \"$l\" in '~'|'~/'*) l=\"$HOME${{l#\\~}}\";; esac; \
         if [ ! -e \"$d/moonraker-sql.db\" ] && [ -f \"$l/data.mdb\" ] && \
         [ \"$(readlink -f \"$l\")\" != \"$(readlink -f \"$d\" 2>/dev/null)\" ]; then \
         custom=0; for f in {proc}/[0-9]*/cmdline; do \
         tr '\\000' '\\n' < \"$f\" 2>/dev/null | awk -v re='{MOONRAKER_ARG}' '$0 ~ re {{ m = 1 }} \
         /^(-d|--datapath)/ {{ d = 1 }} END {{ exit !(m && d) }}' && {{ custom=1; break; }}; done; \
         [ $custom = 0 ] && d=$l; fi; \
         printf '%s\\n' \"$d\"",
        data = sh_quote(data.trim_end_matches('/')),
        legacy = sh_quote(legacy.unwrap_or("~/.moonraker_database")),
        proc = sh_quote(proc),
    )
}

/// Exit code of `open_db_dir_script` when Moonraker runs and this login cannot see its files.
const BLIND: i32 = 3;

/// Prints the folder the running Moonraker has its database open in: `expected` when it is that
/// one, by whatever path, else the folder the open file is in. Moonraker keeps its database open
/// for as long as it runs, so `expected` holding nothing Moonraker has open means it is the
/// wrong folder, and with no other to name this fails. Prints nothing when no Moonraker runs,
/// and exits `BLIND` when this login cannot see a Moonraker's open files. `proc` is where the
/// running processes are listed.
pub fn open_db_dir_script(expected: &str, proc: &str) -> String {
    format!(
        "d={}; seen=; blind=; open=; many=; \
         for p in {}/[0-9]*; do \
         tr '\\000' '\\n' < \"$p/cmdline\" 2>/dev/null | grep -Eq '{MOONRAKER_ARG}' || continue; \
         ls \"$p/fd/\" >/dev/null 2>&1 || {{ blind=1; continue; }}; seen=1; \
         for f in \"$p\"/fd/*; do l=$(readlink \"$f\" 2>/dev/null); \
         case \"$l\" in */moonraker-sql.db|*/data.mdb) ;; *) continue;; esac; o=${{l%/*}}; \
         if [ \"$o\" = \"$d\" ] || [ \"$o\" -ef \"$d\" ]; then printf '%s\\n' \"$d\"; exit 0; fi; \
         [ -n \"$open\" ] && [ \"$open\" != \"$o\" ] && many=1; open=$o; done; done; \
         [ -n \"$blind\" ] && exit {BLIND}; [ -z \"$seen\" ] && exit 0; \
         if [ -z \"$many\" ] && [ -n \"$open\" ] && [ -d \"$open\" ]; then \
         printf '%s\\n' \"$open\"; exit 0; fi; \
         echo \"Moonraker is running, but not on the database in $d, and the folder it uses \
         could not be told\" >&2; exit 1",
        sh_quote(expected.trim_end_matches('/')),
        sh_quote(proc),
    )
}

/// Lists files below `dir` as `size mtime ./path` lines: the top level only for `top_only`,
/// never under the relative folder `skip`. A missing `dir` lists nothing.
/// Defines `st FILE`, which prints `<size> <mtime>`: through `stat -c` where the printer has
/// it, else `wc -c` and `date -r` (the BusyBox on a FlashForge AD5M/AD5X or a Creator 5 has
/// no `stat`). Exits non-zero when neither reads the file.
const ST_FN: &str = "st() { stat -c '%s %Y' \"$1\" 2>/dev/null && return; \
    s=$(wc -c < \"$1\") && m=$(date -r \"$1\" +%s) && echo $s $m; }";

pub fn list_script(dir: &str, top_only: bool, skip: Option<&str>) -> String {
    let depth = if top_only { " -maxdepth 1" } else { "" };
    let skip = skip
        .map(|s| format!(" ! -path {}", sh_quote(&format!("./{s}/*"))))
        .unwrap_or_default();
    // One `stat` for many files where it exists; one file at a time otherwise.
    format!(
        "cd {} 2>/dev/null || exit 0; \
         if stat -c %s . >/dev/null 2>&1; then \
         find .{depth} -type f{skip} -exec stat -c '%s %Y %n' {{}} +; \
         else {ST_FN}; find .{depth} -type f{skip} | while IFS= read -r f; do \
         x=$(st \"$f\") || exit 1; echo \"$x $f\"; done; fi",
        sh_quote(dir)
    )
}

pub fn parse_list(out: &str) -> Vec<FileEntry> {
    out.lines()
        .filter_map(|l| {
            let mut it = l.splitn(3, ' ');
            let size = it.next()?.parse().ok()?;
            let modified = it.next()?.parse().ok()?;
            let path = it.next()?.strip_prefix("./")?.to_string();
            backup::safe_relative(&path).then_some(FileEntry {
                path,
                size,
                modified,
            })
        })
        .collect()
}

/// Prints the folder below `dir`, as `./path`, that is the folder `db`; nothing when none is.
/// Compared by device and inode: a FlashForge mod mounts its config folder at a second path, and
/// no symlink leads from one to the other.
pub fn database_under_script(dir: &str, db: &str) -> String {
    format!(
        "db={}; cd {} 2>/dev/null || exit 0; [ -d \"$db\" ] || exit 0; \
         find . -type d | while IFS= read -r d; do \
         [ \"$d\" -ef \"$db\" ] && {{ printf '%s\\n' \"$d\"; break; }}; done; true",
        sh_quote(db),
        sh_quote(dir)
    )
}

/// Prints `df -kP`'s line for the filesystem `path` is on, or would be on once created.
pub fn free_script(path: &str) -> String {
    format!(
        "p={}; while [ ! -e \"$p\" ] && [ \"$p\" != / ]; do p=$(dirname \"$p\"); done; \
         df -kP \"$p\" | tail -n 1",
        sh_quote(path)
    )
}

pub fn parse_df(out: &str) -> Option<FreeSpace> {
    let line = out.lines().last()?;
    let fields: Vec<&str> = line.split_whitespace().collect();
    let avail: u64 = fields.get(3)?.parse().ok()?;
    let mount = fields.get(5..)?.join(" ");
    (!mount.is_empty()).then_some(FreeSpace {
        mount,
        free: avail * 1024,
    })
}

/// The mount points in `/proc/mounts`, with its octal escapes (`\040` for a space) decoded.
pub fn parse_mounts(out: &str) -> Vec<String> {
    out.lines()
        .filter_map(|l| l.split_whitespace().nth(1))
        .map(unescape_octal)
        .collect()
}

fn unescape_octal(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        let code = b
            .get(i + 1..i + 4)
            .filter(|_| b[i] == b'\\')
            .and_then(|d| std::str::from_utf8(d).ok())
            .and_then(|d| u8::from_str_radix(d, 8).ok());
        match code {
            Some(v) => {
                out.push(v);
                i += 4;
            }
            None => {
                out.push(b[i]);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Prints `path` with the symlinks in its existing leading part resolved.
pub fn resolve_script(path: &str) -> String {
    format!(
        "p={}; s=; while [ ! -e \"$p\" ] && [ \"$p\" != / ]; do s=\"/${{p##*/}}$s\"; p=\"${{p%/*}}\"; \
         [ -z \"$p\" ] && p=/; done; r=$(readlink -f \"$p\") || exit 1; printf '%s%s\\n' \"${{r%/}}\" \"$s\"",
        sh_quote(path)
    )
}

/// Reads one path a line on stdin and prints, for each in order, `<size> <mtime>` of the file
/// there (or `none`), a tab, and the path with the symlinks of its existing leading part
/// resolved (`resolve_script`).
pub fn inspect_script() -> String {
    format!(
        "{ST_FN}; while IFS= read -r p; do \
    q=$p; s=; while [ ! -e \"$q\" ] && [ \"$q\" != / ]; do s=\"/${{q##*/}}$s\"; q=\"${{q%/*}}\"; \
    [ -z \"$q\" ] && q=/; done; r=$(readlink -f \"$q\") || exit 1; \
    if [ -f \"$p\" ]; then st=$(st \"$p\") || exit 1; else st=none; fi; \
    printf '%s\\t%s%s\\n' \"$st\" \"${{r%/}}\" \"$s\"; done"
    )
}

/// `inspect_script`'s answer for `paths`, in order.
pub fn parse_inspect(
    out: &str,
    paths: &[String],
) -> Result<Vec<(String, Option<FileEntry>)>, String> {
    let lines: Vec<&str> = out.lines().collect();
    if lines.len() != paths.len() {
        return Err(format!(
            "the printer answered for {} of {} files",
            lines.len(),
            paths.len()
        ));
    }
    lines
        .iter()
        .zip(paths)
        .map(|(l, p)| {
            let (st, real) = l
                .split_once('\t')
                .ok_or_else(|| format!("could not read {p}: {l}"))?;
            let entry = if st == "none" {
                None
            } else {
                let mut it = st.split(' ');
                let size = it.next().and_then(|v| v.parse().ok());
                let modified = it.next().and_then(|v| v.parse().ok());
                match (size, modified) {
                    (Some(size), Some(modified)) => Some(FileEntry {
                        path: p.clone(),
                        size,
                        modified,
                    }),
                    _ => return Err(format!("could not read {p}: {st}")),
                }
            };
            Ok((real.to_string(), entry))
        })
        .collect()
}

/// Paths `inspect` sends the printer in one call.
const INSPECT_BATCH: usize = 500;

pub fn stat_script(path: &str) -> String {
    format!(
        "[ -f {p} ] || {{ echo none; exit 0; }}; {ST_FN}; st {p}",
        p = sh_quote(path)
    )
}

pub fn sha_script(path: &str) -> String {
    format!(
        "command -v sha256sum >/dev/null 2>&1 || {{ echo none; exit 0; }}; sha256sum < {}",
        sh_quote(path)
    )
}

pub fn parse_sha(out: &str) -> Option<String> {
    let first = out.split_whitespace().next()?;
    (first.len() == 64 && first.bytes().all(|b| b.is_ascii_hexdigit()))
        .then(|| first.to_ascii_lowercase())
}

/// Renames, refusing to replace anything already at `to`.
pub fn rename_script(from: &str, to: &str) -> String {
    format!(
        "[ -e {t} ] && {{ echo \"{t} exists\" >&2; exit 1; }}; mv {f} {t}",
        f = sh_quote(from),
        t = sh_quote(to)
    )
}

/// Fails when `path` is a symbolic link, a dangling one included: a write through it would
/// land wherever it points.
fn refuse_link(path: &str) -> String {
    format!(
        "[ -L {p} ] && {{ echo \"{p} is a symbolic link, so it is not written\" >&2; exit 1; }}",
        p = sh_quote(path)
    )
}

pub fn copy_script(from: &str, to: &str) -> String {
    format!(
        "{}; mkdir -p \"$(dirname {t})\" && cp -p {f} {t}",
        refuse_link(to),
        f = sh_quote(from),
        t = sh_quote(to)
    )
}

/// Appended to a file's name while it is sent to the printer.
const SENDING_SUFFIX: &str = ".helix-sending";

/// Puts the file sent as `sending` at `path`. A file already at `path`, else the one at `like`,
/// lends its mode and owner: the new bytes go into a `cp -p` copy of it, which is then renamed
/// to `path`, so the file is never seen half-written.
pub fn place_script(sending: &str, path: &str, like: Option<&str>) -> String {
    format!(
        "t={}; p={}; k=\"$t.keep\"; o=$p; [ -f \"$o\" ] || o={}; \
         if [ -f \"$o\" ]; then cp -p \"$o\" \"$k\" && cat \"$t\" > \"$k\" \\
         && mv \"$k\" \"$p\" && rm -f \"$t\"; else mv \"$t\" \"$p\"; fi \\
         || {{ rm -f \"$t\" \"$k\"; exit 1; }}",
        sh_quote(sending),
        sh_quote(path),
        sh_quote(like.unwrap_or_default())
    )
}

/// Makes the folder for `path` and refuses a `path` that is a symbolic link.
pub fn prepare_write_script(path: &str) -> String {
    format!(
        "{}; mkdir -p {}",
        refuse_link(path),
        sh_quote(&parent(path))
    )
}

/// Removes `path` only when it is an absolute folder named `*.partial`, not a link and with no
/// `..` in it.
pub fn remove_partial_script(path: &str) -> String {
    format!(
        "p={}; case \"$p\" in /*{suffix}) ;; *) echo \"$p is not an unfinished backup\" >&2; exit 1;; esac; \
         case \"$p\" in */../*|*/./*) echo \"$p is not a plain path\" >&2; exit 1;; esac; \
         [ -L \"$p\" ] && {{ echo \"$p is a symbolic link\" >&2; exit 1; }}; \
         [ -d \"$p\" ] || exit 0; rm -rf -- \"$p\"",
        sh_quote(path),
        suffix = backup::PARTIAL_SUFFIX,
    )
}

/// Removes the finished backup folder `name` in `dir` (`backup::backup_folder_in` names it).
/// Refuses a name that is not one plain folder name, a symbolic link, and a folder with no backup
/// record; a folder already gone is fine. `rm -r` removes links inside without following them.
/// The backup folder `dir` goes too once it is empty (`rmdir` never removes a full one).
pub fn remove_backup_script(dir: &str, name: &str) -> String {
    format!(
        "d={}; n={}; p=\"$d/$n\"; \
         case \"$n\" in ''|.*|*/*) echo \"$n is not a backup folder name\" >&2; exit 1;; esac; \
         [ -L \"$p\" ] && {{ echo \"$p is a symbolic link\" >&2; exit 1; }}; \
         [ -e \"$p\" ] || {{ rmdir -- \"$d\" 2>/dev/null; exit 0; }}; \
         [ -d \"$p\" ] && [ -f \"$p/{record}\" ] && [ ! -L \"$p/{record}\" ] \
         || {{ echo \"$p is not a backup\" >&2; exit 1; }}; \
         rm -rf -- \"$p\" && {{ rmdir -- \"$d\" 2>/dev/null; true; }}",
        sh_quote(dir.trim_end_matches('/')),
        sh_quote(name),
        record = backup::RECORD_NAME,
    )
}

/// Removes the file at `path`; a missing one is fine, a folder is refused.
pub fn remove_file_script(path: &str) -> String {
    format!(
        "p={}; [ -d \"$p\" ] && [ ! -L \"$p\" ] && {{ echo \"$p is a folder\" >&2; exit 1; }}; \
         rm -f -- \"$p\"",
        sh_quote(path)
    )
}

pub fn list_dirs_script(dir: &str) -> String {
    format!(
        "cd {} 2>/dev/null || exit 0; for d in */; do [ -d \"$d\" ] && echo \"${{d%/}}\"; done; true",
        sh_quote(dir)
    )
}

fn parent(path: &str) -> String {
    match path.rfind('/') {
        Some(0) | None => "/".into(),
        Some(i) => path[..i].to_string(),
    }
}

#[async_trait]
impl PrinterFs for SshFs<'_, '_> {
    async fn part_dir(&mut self, part: Part) -> Result<String, String> {
        match part {
            Part::Config => self.root("config").await,
            Part::Gcodes => self.root("gcodes").await,
            Part::Database => {
                if let Some(d) = &self.found_db {
                    return Ok(d.clone());
                }
                let expected = match self.db_dir.clone() {
                    Some(d) => d,
                    None => self.usual_db_dir().await?,
                };
                let found = self
                    .open_db_dir(expected)
                    .await
                    .map_err(|e| format!("could not find Moonraker's database folder: {e}"))?;
                self.found_db = Some(found.clone());
                Ok(found)
            }
        }
    }

    async fn list(
        &mut self,
        part: Part,
        dir: &str,
        skip: Option<&str>,
    ) -> Result<Vec<FileEntry>, String> {
        let out = self
            .sh(&list_script(dir, part == Part::Database, skip), LONG)
            .await
            .map_err(|e| format!("could not list {dir}: {e}"))?;
        Ok(parse_list(&out))
    }

    async fn database_under(&mut self, dir: &str) -> Result<Option<String>, String> {
        // Files named like a database's stay out of the config whatever this answers, so a
        // folder that cannot be found does not stop a config backup.
        let db = match self.part_dir(Part::Database).await {
            Ok(d) => d,
            Err(e) => {
                self.ctx.log(format!(
                    "Moonraker's database folder is unknown, so the config leaves out files \
                     named like a database's: {e}"
                ));
                return Ok(None);
            }
        };
        if let Some(rel) = backup::relative_to(dir, &db) {
            return Ok(Some(rel));
        }
        let out = self
            .sh(&database_under_script(dir, &db), LONG)
            .await
            .map_err(|e| format!("could not look for Moonraker's database in {dir}: {e}"))?;
        Ok(backup::relative_to(".", out.trim_end_matches('\n')))
    }

    async fn moonraker_version(&mut self) -> Option<String> {
        let v = self
            .ctx
            .env
            .moonraker
            .get_json(self.ctx.host, "/server/info")
            .await
            .ok()?;
        v.get("moonraker_version")?.as_str().map(str::to_string)
    }

    async fn free(&mut self, path: &str) -> Result<FreeSpace, String> {
        let out = self.sh(&free_script(path), SHORT).await?;
        parse_df(&out).ok_or_else(|| format!("could not read the free space at {path}"))
    }

    async fn mounts(&mut self) -> Result<Vec<String>, String> {
        let out = self.sh("cat /proc/mounts", SHORT).await?;
        Ok(parse_mounts(&out))
    }

    async fn resolve(&mut self, path: &str) -> Result<String, String> {
        Ok(self
            .sh(&resolve_script(path), SHORT)
            .await?
            .trim_end()
            .into())
    }

    async fn stat(&mut self, path: &str) -> Result<Option<FileEntry>, String> {
        let out = self.sh(&stat_script(path), SHORT).await?;
        if out.trim() == "none" {
            return Ok(None);
        }
        let mut it = out.split_whitespace();
        let size = it.next().and_then(|s| s.parse().ok());
        let modified = it.next().and_then(|s| s.parse().ok());
        match (size, modified) {
            (Some(size), Some(modified)) => Ok(Some(FileEntry {
                path: path.into(),
                size,
                modified,
            })),
            _ => Err(format!("could not read {path}: {}", out.trim())),
        }
    }

    async fn sha256(&mut self, path: &str) -> Result<Option<String>, String> {
        let out = self.sh(&sha_script(path), LONG).await?;
        if out.trim() == "none" {
            return Ok(None);
        }
        parse_sha(&out)
            .map(Some)
            .ok_or_else(|| format!("could not read the sha256 of {path}"))
    }

    async fn read_to(&mut self, path: &str, local: &Path) -> Result<u64, String> {
        let got = match self.ctx.ssh().await {
            Ok(s) => s.download(path, local).await,
            Err(e) => Err(e),
        };
        got.map_err(|e| {
            self.ctx.drop_ssh();
            e.to_string()
        })
    }

    async fn write_from(
        &mut self,
        local: &Path,
        path: &str,
        like: Option<&str>,
    ) -> Result<(), String> {
        let sending = format!("{path}{SENDING_SUFFIX}");
        self.sh(&prepare_write_script(path), SHORT)
            .await
            .map_err(|e| format!("could not write {path}: {e}"))?;
        let sent = match self.ctx.ssh().await {
            Ok(s) => s.upload(local, &sending).await,
            Err(e) => Err(e),
        };
        sent.map_err(|e| {
            self.ctx.drop_ssh();
            format!("could not write {path}: {e}")
        })?;
        self.sh(&place_script(&sending, path, like), LONG)
            .await
            .map(drop)
            .map_err(|e| format!("could not write {path}: {e}"))
    }

    async fn copy(&mut self, from: &str, to: &str) -> Result<(), String> {
        self.sh(&copy_script(from, to), LONG).await.map(drop)
    }

    async fn rename(&mut self, from: &str, to: &str) -> Result<(), String> {
        self.sh(&rename_script(from, to), SHORT)
            .await
            .map(drop)
            .map_err(|e| format!("could not rename {from}: {e}"))
    }

    async fn list_dirs(&mut self, dir: &str) -> Result<Vec<String>, String> {
        let out = self.sh(&list_dirs_script(dir), SHORT).await?;
        Ok(out.lines().map(str::to_string).collect())
    }

    async fn inspect(
        &mut self,
        paths: &[String],
    ) -> Result<Vec<(String, Option<FileEntry>)>, String> {
        let mut out = Vec::with_capacity(paths.len());
        for chunk in paths.chunks(INSPECT_BATCH) {
            let list: String = chunk.iter().map(|p| format!("{p}\n")).collect();
            let ran = match self.ctx.ssh().await {
                Ok(s) => s.exec(&inspect_script(), Some(list.as_bytes()), LONG).await,
                Err(e) => Err(e),
            };
            let text = match ran {
                Ok(o) if o.exit == 0 => o.stdout,
                Ok(o) => return Err(format!("exit {}: {}", o.exit, o.stderr.trim())),
                Err(e) => {
                    self.ctx.drop_ssh();
                    return Err(e.to_string());
                }
            };
            out.extend(parse_inspect(&text, chunk)?);
        }
        Ok(out)
    }

    async fn remove_partial(&mut self, path: &str) -> Result<(), String> {
        self.sh(&remove_partial_script(path), LONG).await.map(drop)
    }

    async fn remove_file(&mut self, path: &str) -> Result<(), String> {
        self.sh(&remove_file_script(path), SHORT)
            .await
            .map(drop)
            .map_err(|e| format!("could not remove {path}: {e}"))
    }

    async fn may_stop_moonraker(&mut self) -> Result<(), String> {
        if self.service.is_none() {
            return Err(NO_SERVICE.into());
        }
        // Known before the stop: finding it later asks Moonraker, which is gone by then.
        self.part_dir(Part::Database).await?;
        check_not_printing(self.ctx).await
    }

    async fn moonraker(&mut self, run: bool) -> Result<(), String> {
        let Some(service) = self.service.clone() else {
            return Err(NO_SERVICE.into());
        };
        let db_dir = if run {
            None
        } else {
            Some(self.part_dir(Part::Database).await?)
        };
        let cmd = if run { &service.start } else { &service.stop };
        let out = self.exec_as_root(cmd, SHORT).await?;
        if out.exit != 0 {
            return Err(format!("exit {}: {}", out.exit, out.stderr.trim()));
        }
        if !run {
            return match db_dir {
                Some(d) => self.database_released(&d).await,
                None => Ok(()),
            };
        }
        for _ in 0..MOONRAKER_START_TRIES {
            if self
                .ctx
                .env
                .moonraker
                .get_json(self.ctx.host, "/server/info")
                .await
                .is_ok()
            {
                return Ok(());
            }
            self.ctx.env.clock.sleep(MOONRAKER_START_POLL).await;
        }
        Err("Moonraker did not answer after it was started".into())
    }

    async fn helix_runs(&mut self) -> Result<bool, String> {
        if self.helix.is_none() {
            return Ok(false);
        }
        self.sh(HELIX_RUNS, SHORT).await.map(|o| o.trim() == "yes")
    }

    async fn stop_helix(&mut self) -> Result<(), String> {
        let Some(service) = self.helix.clone() else {
            return Ok(());
        };
        let out = self.exec_as_root(&service.stop, SHORT).await?;
        for _ in 0..HELIX_STOP_TRIES {
            if !self.helix_runs().await? {
                self.ctx.log("HelixScreen is stopped for the restore");
                return Ok(());
            }
            self.ctx.env.clock.sleep(HELIX_POLL).await;
        }
        Err(format!(
            "it still runs after its stop command (exit {}: {})",
            out.exit,
            out.stderr.trim()
        ))
    }

    async fn start_helix(&mut self) -> Result<bool, String> {
        let Some(service) = self.helix.clone() else {
            return Ok(true);
        };
        // HelixScreen keeps running, so it must not hold this command's output open.
        let cmd = format!("({}) >/dev/null 2>&1 </dev/null", service.start);
        let out = self.exec_as_root(&cmd, SHORT).await?;
        // The exit code proves nothing either way: an init script exits 0 with nothing to
        // start, and nonzero over a pid file it cannot write.
        for _ in 0..HELIX_START_TRIES {
            if self.helix_runs().await? {
                self.ctx.log("HelixScreen was started again");
                return Ok(true);
            }
            self.ctx.env.clock.sleep(HELIX_POLL).await;
        }
        self.ctx.log(format!(
            "HelixScreen was started (exit {}) and is not running",
            out.exit
        ));
        Ok(false)
    }
}

impl SshFs<'_, '_> {
    /// Runs `cmd` as root: as it is for a root login, else through sudo.
    async fn exec_as_root(&mut self, cmd: &str, wait: Duration) -> Result<ExecOutput, String> {
        // With no password to give, sudo needs none; a login that is not root still needs it.
        let as_root = self.ctx.login().is_some_and(|l| l.user == "root");
        let ran = match (self.ctx.ssh().await, self.sudo_password.clone()) {
            (Ok(s), None) if as_root => s.exec(cmd, None, wait).await,
            (Ok(s), None) => {
                let line = format!("sudo -n sh -c {}", sh_quote(cmd));
                s.exec(&line, None, wait).await
            }
            (Ok(s), Some(pw)) => {
                let line = format!("sudo -S -p '' sh -c {}", sh_quote(cmd));
                s.exec(&line, Some(format!("{pw}\n").as_bytes()), wait)
                    .await
            }
            (Err(e), _) => Err(e),
        };
        ran.map_err(|e| {
            self.ctx.drop_ssh();
            e.to_string()
        })
    }

    /// The folder the running Moonraker has its database open in, looked for as root when this
    /// login cannot see. `expected` is the recipe's folder, else the one Moonraker's own rule
    /// gives; only the recipe's stands when no Moonraker process is found.
    async fn open_db_dir(&mut self, expected: String) -> Result<String, String> {
        let script = open_db_dir_script(&expected, "/proc");
        let ran = match self.ctx.ssh().await {
            Ok(s) => s.exec(&script, None, LONG).await,
            Err(e) => Err(e),
        };
        let mut out = ran.map_err(|e| {
            self.ctx.drop_ssh();
            e.to_string()
        })?;
        let mut who = "";
        let missing = |o: &ExecOutput| o.exit == BLIND || (o.exit == 0 && o.stdout.is_empty());
        if missing(&out) && self.ctx.login().is_some_and(|l| l.user != "root") {
            out = self.exec_as_root(&script, LONG).await?;
            who = ", seen through sudo";
        }
        let found = out.stdout.trim_end_matches('\n');
        match out.exit {
            0 if !found.is_empty() => {
                let not = if found == expected {
                    String::new()
                } else {
                    format!(", not in {expected}")
                };
                self.ctx.log(format!(
                    "Moonraker has its database open in {found}{not}{who}"
                ));
                Ok(found.to_string())
            }
            0 if self.db_dir.is_some() => {
                self.ctx.log(format!(
                    "no Moonraker process was found, so its database is taken to be in {expected}, \
                     this firmware's folder"
                ));
                Ok(expected)
            }
            0 => Err("no Moonraker process was found to ask which folder it uses".into()),
            BLIND => Err(format!("Moonraker's open files cannot be seen{}", {
                if who.is_empty() {
                    ""
                } else {
                    ", not even through sudo"
                }
            })),
            exit => Err(match out.stderr.trim() {
                "" => format!("exit {exit}"),
                said => said.to_string(),
            }),
        }
    }

    /// The database folder by Moonraker's own rule (`db_dir_script`).
    async fn usual_db_dir(&mut self) -> Result<String, String> {
        let legacy = self
            .ctx
            .env
            .moonraker
            .get_json(self.ctx.host, "/server/config")
            .await
            .ok()
            .and_then(|c| configured_db_path(&c));
        // The config root is `<data>/config`.
        let data = parent(&self.root("config").await?);
        let out = self
            .sh(&db_dir_script(&data, legacy.as_deref(), "/proc"), SHORT)
            .await
            .map_err(|e| format!("could not find Moonraker's database folder: {e}"))?;
        Ok(out.trim_end_matches('\n').to_string())
    }

    /// Waits on the printer until no process holds a file in Moonraker's database folder open.
    /// A stop command may return while Moonraker still writes its database on the way out
    /// (start-stop-daemon -K returns once the signal is sent).
    async fn database_released(&mut self, db_dir: &str) -> Result<(), String> {
        // As root: another user's open files are hidden from this login.
        let script = database_released_script(db_dir, "/proc", DB_RELEASE_WAIT_S);
        match self.exec_as_root(&script, LONG).await?.exit {
            0 => Ok(()),
            _ => Err(format!(
                "Moonraker still had its database open {DB_RELEASE_WAIT_S} seconds after it was \
                 stopped"
            )),
        }
    }
}

const NO_SERVICE: &str = "the recipe does not say how to stop and start Moonraker";

/// How long `database_released_script` waits for the database to be let go.
const DB_RELEASE_WAIT_S: u32 = 45;

/// Exits 0 once no open file descriptor of the processes listed in `proc` points into
/// `db_dir`, 1 after `wait_s` seconds. A chrooted Moonraker may have the
/// database open by a second path to the same folder, so a database file open elsewhere is compared by device and inode.
fn database_released_script(db_dir: &str, proc: &str, wait_s: u32) -> String {
    format!(
        "db={}; held() {{ for f in {}/[0-9]*/fd/*; do \
         l=$(readlink \"$f\" 2>/dev/null); case \"$l\" in \"$db\"/*) return 0;; \
         */moonraker-sql.db*|*/data.mdb|*/lock.mdb) [ \"${{l%/*}}\" -ef \"$db\" ] && return 0;; \
         esac; done; return 1; }}; n=0; while held; do n=$((n+1)); \
         [ $n -ge {wait_s} ] && exit 1; sleep 1; done; exit 0",
        sh_quote(db_dir.trim_end_matches('/')),
        sh_quote(proc)
    )
}

/// Records in the run whether Moonraker is stopped (or about to be), so a run reopened later
/// starts it again.
fn hold_moonraker(
    ctx: &mut StepCtx<'_>,
    spec: &Spec<'_>,
    held: bool,
    kept_db: Vec<String>,
    db_undo: Option<DbUndo>,
) {
    if held {
        ctx.live.holding();
    }
    *ctx.moonraker_stopped = match spec.moonraker {
        Some(service) if held => Some(MoonrakerHold {
            start: service.start.clone(),
            kept_db,
            db_undo,
            restart_failed: false,
        }),
        _ => None,
    };
}

/// Starts HelixScreen that a restore no longer under way left stopped (the app closed, or the
/// connection dropped): signs in if needed, then starts it. `None` when nothing was held.
pub(crate) async fn restart_held_helix(
    ctx: &mut StepCtx<'_>,
    input: Option<Input>,
) -> Option<StepOutcome> {
    let start = ctx.helix_stopped.clone()?;
    if let Some(ask) = ctx.need_login(input).await {
        return Some(ask);
    }
    let sudo_password = match sudo_for(ctx).await {
        Ok(pw) => pw,
        Err(stop) => return Some(stop),
    };
    let spec = Spec {
        parts: &[],
        targets: &[],
        printer_dir: None,
        moonraker: None,
        db_dir: None,
        firmware: None,
        helix: None,
        leave_out: None,
    };
    let mut fs = SshFs::new(ctx, &spec, sudo_password);
    fs.helix = Some(Service {
        stop: String::new(),
        start,
    });
    // The run may have ended between saving the hold and sending the stop.
    let started = match fs.helix_runs().await {
        Ok(true) => Ok(true),
        Ok(false) => fs.start_helix().await,
        Err(e) => Err(e),
    };
    drop(fs);
    match started {
        Ok(runs) => {
            *ctx.helix_stopped = None;
            Some(StepOutcome::Progress {
                title: "HelixScreen was left stopped; it was started again".into(),
                detail: (!runs).then(|| backup::HELIX_NOT_BACK.into()),
                fraction: None,
            })
        }
        Err(e) => Some(StepOutcome::Failed {
            reason: format!("HelixScreen is stopped on the printer and was not started again: {e}"),
            help: Some("Try again, or restart the printer: HelixScreen starts with it.".into()),
        }),
    }
}

/// Starts Moonraker that a backup or restore no longer under way left stopped (the app closed,
/// or the step failed): signs in if needed, then starts it unless it already answers. `None`
/// when nothing was held; otherwise a prompt, the report that it runs again, or the failure.
pub(crate) async fn restart_held_moonraker(
    ctx: &mut StepCtx<'_>,
    input: Option<Input>,
) -> Option<StepOutcome> {
    let hold = ctx.moonraker_stopped.clone()?;
    if let Some(ask) = ctx.need_login(input).await {
        return Some(ask);
    }
    let kept_note = |kept_db: &[String]| {
        kept_db
            .first()
            .map(|k| format!(" The printer's database from before the restore is kept as {k}."))
            .unwrap_or_default()
    };
    let kept = kept_note(&hold.kept_db);
    if ctx
        .env
        .moonraker
        .get_json(ctx.host, "/server/info")
        .await
        .is_ok()
    {
        *ctx.moonraker_stopped = None;
        ctx.log("Moonraker, held by an earlier backup or restore, already answers");
        return Some(StepOutcome::Progress {
            title: "Moonraker is running on the printer".into(),
            detail: (!kept.is_empty()).then(|| kept.trim().to_string()),
            fraction: None,
        });
    }
    let sudo_password = match sudo_for(ctx).await {
        Ok(pw) => pw,
        Err(stop) => return Some(stop),
    };
    let service = Service {
        stop: String::new(),
        start: hold.start.clone(),
    };
    let spec = Spec {
        parts: &[],
        targets: &[],
        printer_dir: None,
        moonraker: Some(&service),
        db_dir: None,
        firmware: None,
        helix: None,
        leave_out: None,
    };
    let mut fs = SshFs::new(ctx, &spec, sudo_password.clone());
    let undone = match &hold.db_undo {
        Some(undo) => Some(undo_db(&mut fs, undo).await),
        None => None,
    };
    drop(fs);
    let kept = match undone {
        None => kept,
        Some(Ok(())) => {
            let undo = hold.db_undo.as_ref().map(|u| &u.moves);
            ctx.kept_db
                .retain(|k| !undo.is_some_and(|m| m.iter().any(|(_, to)| to == k)));
            if let Some(h) = ctx.moonraker_stopped.as_mut() {
                h.db_undo = None;
                h.kept_db.clone_from(ctx.kept_db);
            }
            ctx.log("the database a stopped restore left half written was put back as it was");
            match kept_note(ctx.kept_db) {
                k if k.is_empty() => PUT_BACK.to_string(),
                k => k,
            }
        }
        Some(Err(e)) => {
            return Some(StepOutcome::Failed {
                reason: format!(
                    "Moonraker is stopped on the printer, and the database a restore left half \
                     written could not be put back as it was: {e}"
                ),
                help: Some(format!(
                    "Moonraker stays stopped so it does not start on a damaged database.{kept} \
                     Then try again."
                )),
            })
        }
    };
    let started = SshFs::new(ctx, &spec, sudo_password).moonraker(true).await;
    match started {
        Ok(()) => {
            *ctx.moonraker_stopped = None;
            ctx.log("Moonraker, left stopped by an earlier backup or restore, was started again");
            Some(StepOutcome::Progress {
                title: "Moonraker was left stopped; it is running again".into(),
                detail: (!kept.is_empty()).then(|| kept.trim().to_string()),
                fraction: None,
            })
        }
        Err(e) => Some(StepOutcome::Failed {
            reason: format!("Moonraker is stopped on the printer and did not start again: {e}"),
            help: Some(format!(
                "Start it on the printer with: {}.{kept} Then try again.",
                hold.start
            )),
        }),
    }
}

/// What the user is told when a restore that stopped part way put the database back.
const PUT_BACK: &str = " The printer's database was put back as it was before the restore.";

fn origin(ctx: &StepCtx<'_>, spec: &Spec<'_>) -> Origin {
    Origin {
        printer_id: ctx.printer_id.to_string(),
        printer_name: ctx.printer_name().to_string(),
        address: ctx.host.addr.clone(),
        host_name: ctx
            .facts
            .get("klipper_hostname")
            .and_then(Value::as_str)
            .map(str::to_string),
        firmware: spec.firmware.map(str::to_string),
    }
}

/// The sudo password service commands need, or the prompt for one.
async fn sudo_for(ctx: &mut StepCtx<'_>) -> Result<Option<String>, StepOutcome> {
    match sudo::plan(ctx).await? {
        SudoPlan::AsLoginUser => Ok(None),
        SudoPlan::WithPassword(pw) => Ok(Some(pw)),
    }
}

fn parts_text(parts: &[Part]) -> String {
    let labels: Vec<&str> = parts.iter().map(|p| p.label()).collect();
    match labels.as_slice() {
        [] => String::new(),
        [one] => (*one).to_string(),
        [rest @ .., last] => format!("{} and {last}", rest.join(", ")),
    }
}

fn left_out_text(left: &[PartSize]) -> String {
    left.iter()
        .map(|p| {
            format!(
                "{} ({} files, {})",
                p.part.label(),
                p.files,
                human_bytes(p.bytes)
            )
        })
        .collect::<Vec<_>>()
        .join(", ")
}

/// Runs a `backup` step: survey, ask where (with the space found there), copy, check.
pub async fn run(ctx: &mut StepCtx<'_>, spec: &Spec<'_>, input: Option<Input>) -> StepOutcome {
    if let Some(ask) = ctx.need_login(input.clone()).await {
        return ask;
    }
    let sudo_password = if spec.parts.contains(&Part::Database) {
        match sudo_for(ctx).await {
            Ok(pw) => pw,
            Err(stop) => return stop,
        }
    } else {
        None
    };
    let Some(host) = ctx.backups.cloned() else {
        return StepOutcome::failed("this app has no folder to keep backups in");
    };
    if ctx.session.backup.is_none() && spec.parts.contains(&Part::Database) {
        if let Err(reason) = check_not_printing(ctx).await {
            ctx.log(format!("backup refused: {reason}"));
            return StepOutcome::Failed {
                reason,
                help: Some(PRINTING_HELP.into()),
            };
        }
    }
    match ctx.session.backup.take() {
        Some(State::Copying(job)) => return copy(ctx, spec, *job, sudo_password).await,
        Some(State::Asked(survey)) => {
            if let Some(Input::Backup(answer)) = input {
                return answered(ctx, spec, &host, survey, answer, sudo_password).await;
            }
            return ask(ctx, spec, &host, survey, None, None, sudo_password).await;
        }
        _ => {}
    }
    let mut fs = SshFs::new(ctx, spec, sudo_password.clone());
    if let Some(pdir) = spec.printer_dir {
        if let Ok(g) = fs.part_dir(Part::Gcodes).await {
            let at = format!("{g}/{pdir}");
            let (run, now) = (fs.ctx.run_id, unix_secs(fs.ctx.env));
            let swept = backup::sweep_partials(&mut fs, &at, run, now).await;
            if swept > 0 {
                fs.ctx
                    .log(format!("removed {swept} unfinished backups left in {at}"));
            }
        }
    }
    let survey = match backup::survey(&mut fs, spec.parts, spec.printer_dir, spec.leave_out).await {
        Ok(s) => s,
        Err(e) => {
            return StepOutcome::Failed {
                reason: format!("could not list what to back up: {e}"),
                help: None,
            }
        }
    };
    ask(ctx, spec, &host, survey, None, None, sudo_password).await
}

/// The rooms on offer: this computer's folder always, the printer's only when the recipe
/// allows it and it has room for at least the database and config.
async fn rooms(
    ctx: &mut StepCtx<'_>,
    spec: &Spec<'_>,
    host: &BackupHost,
    survey: &Survey,
    folder: Option<&str>,
    sudo_password: Option<String>,
) -> (Room, Option<Room>, Option<String>) {
    let all = survey.bytes(Scope::All);
    let small = survey.bytes(Scope::DatabaseAndConfig);
    let dir = folder.map_or_else(|| host.dir.clone(), PathBuf::from);
    let computer = Room::new(
        dir.display().to_string(),
        host_free(host.disk.as_ref(), &dir).ok(),
        space_need(all, Target::Computer),
        space_need(small, Target::Computer),
    );
    let Some(pdir) = spec
        .printer_dir
        .filter(|_| spec.targets.contains(&Target::Printer))
    else {
        return (computer, None, None);
    };
    let mut fs = SshFs::new(ctx, spec, sudo_password);
    let place = match fs.part_dir(Part::Gcodes).await {
        Ok(g) => format!("{g}/{pdir}"),
        Err(e) => {
            return (
                computer,
                None,
                Some(format!("The printer's free space is unknown: {e}")),
            )
        }
    };
    let free = match fs.free(&place).await {
        Ok(f) => f.free,
        Err(e) => {
            return (
                computer,
                None,
                Some(format!("The printer's free space is unknown: {e}")),
            )
        }
    };
    let room = Room::new(
        place,
        Some(free),
        space_need(all, Target::Printer),
        space_need(small, Target::Printer),
    );
    if !room.fits(Scope::DatabaseAndConfig) {
        let note = short_text("backup", room.need_small, "the printer", free);
        return (computer, None, Some(note));
    }
    (computer, Some(room), None)
}

#[allow(clippy::too_many_arguments)]
async fn ask(
    ctx: &mut StepCtx<'_>,
    spec: &Spec<'_>,
    host: &BackupHost,
    survey: Survey,
    folder: Option<&str>,
    short: Option<String>,
    sudo_password: Option<String>,
) -> StepOutcome {
    let (computer, printer, printer_note) =
        rooms(ctx, spec, host, &survey, folder, sudo_password).await;
    let prompt = Prompt::Backup(Box::new(BackupPrompt {
        parts: survey.sizes(),
        computer,
        printer,
        printer_note,
        short,
    }));
    ctx.session.backup = Some(State::Asked(survey));
    StepOutcome::NeedInput(prompt)
}

async fn answered(
    ctx: &mut StepCtx<'_>,
    spec: &Spec<'_>,
    host: &BackupHost,
    survey: Survey,
    answer: BackupAnswer,
    sudo_password: Option<String>,
) -> StepOutcome {
    let folder = answer.folder.as_deref().filter(|f| !f.trim().is_empty());
    if answer.skip {
        let all = survey.bytes(Scope::All);
        ctx.log(format!(
            "the user went on without a backup ({} on the printer to back up)",
            human_bytes(all)
        ));
        ctx.facts.insert(SKIPPED_FACT.into(), json!(true));
        ctx.facts.remove(BACKUP_FACT);
        let step = ctx.step;
        ctx.finish_notes.retain(|n| n.step != step);
        ctx.finish_notes.push(FinishNote {
            step,
            text: "No backup was made: you chose to continue without one".into(),
            warn: true,
            path: None,
            on_printer: false,
        });
        return StepOutcome::Done;
    }
    let (computer, printer, _) =
        rooms(ctx, spec, host, &survey, folder, sudo_password.clone()).await;
    let (room, place) = match answer.target {
        Target::Computer => {
            let dir = folder.map_or_else(|| host.dir.clone(), PathBuf::from);
            (computer, Place::Host(dir))
        }
        Target::Printer => match printer {
            Some(r) => {
                let place = Place::Printer(r.location.clone());
                (r, place)
            }
            None => {
                let short = Some("The printer has no room for a backup now".to_string());
                return ask(ctx, spec, host, survey, folder, short, sudo_password).await;
            }
        },
    };
    if !room.fits(answer.scope) {
        let need = match answer.scope {
            Scope::All => room.need_all,
            Scope::DatabaseAndConfig => room.need_small,
        };
        let place_name = match answer.target {
            Target::Computer => "the folder",
            Target::Printer => "the printer",
        };
        let short = match room.free_bytes {
            Some(free) => short_text("backup", need, place_name, free),
            None => format!("The free space in {} could not be read", room.location),
        };
        ctx.log(format!("backup refused: {short}"));
        return ask(ctx, spec, host, survey, folder, Some(short), sudo_password).await;
    }
    let left = survey.left_out(answer.scope);
    if !left.is_empty() {
        ctx.log(format!(
            "backing up the database and config only; left out: {}",
            left_out_text(&left)
        ));
    }
    let now = unix_secs(ctx.env);
    let job = BackupJob::new(
        &survey,
        answer.scope,
        place,
        &origin(ctx, spec),
        ctx.run_id,
        now,
    );
    ctx.log(format!(
        "backing up {} ({}) to {}",
        parts_text(
            &survey
                .parts
                .iter()
                .map(|p| p.part)
                .filter(|p| answer.scope.keeps(*p))
                .collect::<Vec<_>>()
        ),
        human_bytes(job.bytes_total),
        job.dest.describe()
    ));
    ctx.session.backup = Some(State::Copying(Box::new(job)));
    StepOutcome::Progress {
        title: "Backing up the printer".into(),
        detail: None,
        fraction: Some(0.0),
    }
}

/// Removes the backup a stopped run has part-way written to the printer, or says where it is
/// when that fails: it can take gigabytes there.
pub(crate) async fn remove_unfinished(ctx: &mut StepCtx<'_>, spec: &Spec<'_>) {
    let Some(State::Copying(job)) = ctx.session.backup.take() else {
        return;
    };
    let Some(at) = job.partial_on_printer().map(str::to_string) else {
        ctx.session.backup = Some(State::Copying(job));
        return;
    };
    let removed = SshFs::new(ctx, spec, None).remove_partial(&at).await;
    if let Err(why) = removed {
        ctx.log(format!("the unfinished backup {at} is still there: {why}"));
        let step = ctx.step;
        ctx.finish_notes.push(FinishNote {
            step,
            text: "The unfinished backup could not be deleted, so it still takes up space on \
                   your printer. You can delete its folder"
                .into(),
            warn: true,
            path: Some(at),
            on_printer: true,
        });
    }
}

async fn copy(
    ctx: &mut StepCtx<'_>,
    spec: &Spec<'_>,
    mut job: BackupJob,
    sudo_password: Option<String>,
) -> StepOutcome {
    let mut fs = SshFs::new(ctx, spec, sudo_password);
    let ticked = job.tick(&mut fs).await;
    hold_moonraker(ctx, spec, job.holds_moonraker(), Vec::new(), None);
    match ticked {
        Ok(Tick::Working { fraction, detail }) => {
            ctx.live.amount(Some(job.amount()));
            ctx.session.backup = Some(State::Copying(Box::new(job)));
            StepOutcome::Progress {
                title: "Backing up the printer".into(),
                detail: Some(detail),
                fraction: Some(fraction),
            }
        }
        Ok(Tick::Done(record)) => {
            let record = *record;
            let at = job.dest.describe();
            if let (Place::Host(dest), Some(host)) = (&job.dest, ctx.backups) {
                if let Some(folder) = dest.parent() {
                    if let Err(e) = host.remember_folder(folder) {
                        ctx.log(format!(
                            "could not remember the backup folder {}: {e}",
                            folder.display()
                        ));
                    }
                }
            }
            ctx.log(format!(
                "backup complete: {} files, {}, in {at}",
                record.files.len(),
                human_bytes(record.bytes())
            ));
            ctx.facts.insert(BACKUP_FACT.into(), json!(at));
            ctx.facts.remove(SKIPPED_FACT);
            let step = ctx.step;
            ctx.finish_notes.retain(|n| n.step != step);
            let on_printer = matches!(job.dest, Place::Printer(_));
            let mut text = format!(
                "A backup of the {} is in this folder{}",
                parts_text(&record.parts),
                if on_printer { " on your printer" } else { "" }
            );
            if !record.left_out.is_empty() {
                text.push_str(&format!(". Left out: {}", left_out_text(&record.left_out)));
            }
            ctx.finish_notes.push(FinishNote {
                step,
                text,
                warn: !record.left_out.is_empty(),
                path: Some(at),
                on_printer,
            });
            StepOutcome::Done
        }
        Err(e) => {
            job.discard();
            ctx.log(format!("backup failed: {e}"));
            let help = if job.holds_moonraker() {
                "Moonraker is not running on the printer. Try again starts it, then makes the \
                 backup."
            } else if job.left_partial() {
                "The printer's own files are as they were. Try the backup again."
            } else {
                "Nothing was changed on the printer. Try the backup again."
            };
            StepOutcome::Failed {
                reason: format!("the backup did not finish: {e}"),
                help: Some(help.into()),
            }
        }
    }
}

/// One backup a restore can write back. The screen titles it with `printer_name` and
/// `created_unix` in the user's own time zone; `detail` says its size, place and contents.
#[derive(Debug, Clone, Serialize)]
pub struct BackupOption {
    pub value: String,
    pub printer_name: String,
    /// The name the printer's own system went by when the backup was taken.
    pub host_name: Option<String>,
    /// The address it was taken from.
    pub address: String,
    pub created_unix: u64,
    pub detail: String,
    /// Set when the backup looks like it is of another printer than this one: says why.
    pub other_printer: Option<String>,
}

/// Why a backup taken at `address` from `host_name` may be of another printer than the one at
/// `here_addr` going by `here_name`: a different name when both are known, else a different
/// address.
pub fn other_printer(
    record: &BackupRecord,
    here_addr: &str,
    here_name: Option<&str>,
) -> Option<String> {
    let taken = match &record.host_name {
        Some(n) => format!("{n} at {}", record.address),
        None => record.address.clone(),
    };
    let differs = match (record.host_name.as_deref(), here_name) {
        (Some(a), Some(b)) => a != b,
        _ => record.address != here_addr,
    };
    differs.then(|| {
        let here = match here_name {
            Some(n) => format!("{n} at {here_addr}"),
            None => here_addr.to_string(),
        };
        format!("Taken from {taken}, not this printer ({here}). Check it is the right one.")
    })
}

fn found_detail(f: &Found, this_run: Option<&str>) -> String {
    let r = &f.record;
    let place = match &f.place {
        Place::Host(_) => "on this computer",
        Place::Printer(_) => "on the printer",
    };
    let made = if this_run == Some(f.place.describe().as_str()) {
        ". Taken earlier in this run"
    } else {
        ""
    };
    format!(
        "{} {place}: {}{made}",
        human_bytes(r.bytes()),
        parts_text(&r.parts)
    )
}

const KEEP_NEWER: &str = "keep_newer";
const REPLACE_NEWER: &str = "replace_newer";

/// Runs a `restore_backup` step: pick a backup, check it against the printer, write it.
pub async fn restore(ctx: &mut StepCtx<'_>, spec: &Spec<'_>, input: Option<Input>) -> StepOutcome {
    if let Some(ask) = ctx.need_login(input.clone()).await {
        return ask;
    }
    let sudo_password = match sudo_for(ctx).await {
        Ok(pw) => pw,
        Err(stop) => return stop,
    };
    let Some(host) = ctx.backups.cloned() else {
        return StepOutcome::failed("this app has no folder to keep backups in");
    };
    if ctx.session.backup.is_none() {
        if let Err(reason) = check_not_printing(ctx).await {
            ctx.log(format!("restore refused: {reason}"));
            return StepOutcome::Failed {
                reason,
                help: Some(PRINTING_HELP.into()),
            };
        }
    }
    match (ctx.session.backup.take(), input) {
        (Some(State::Restoring(job)), _) => {
            return write_back(ctx, spec, *job, sudo_password).await
        }
        (Some(State::Planned(plan)), Some(Input::Choice(c)))
            if c == KEEP_NEWER || c == REPLACE_NEWER =>
        {
            return start_restore(ctx, *plan, c == KEEP_NEWER);
        }
        (Some(State::Planned(plan)), _) => {
            let prompt = conflict_prompt(&plan);
            ctx.session.backup = Some(State::Planned(plan));
            return StepOutcome::NeedInput(prompt);
        }
        (Some(State::Choosing(list)), Some(Input::Choice(c))) => {
            let Some(found) = c
                .strip_prefix("backup-")
                .and_then(|i| i.parse::<usize>().ok())
                .and_then(|i| list.get(i).cloned())
            else {
                ctx.session.backup = Some(State::Choosing(list.clone()));
                return StepOutcome::NeedInput(choose_prompt(&list, ctx, spec.firmware));
            };
            return plan(ctx, spec, found, sudo_password).await;
        }
        (Some(State::Choosing(list)), _) => {
            let prompt = choose_prompt(&list, ctx, spec.firmware);
            ctx.session.backup = Some(State::Choosing(list));
            return StepOutcome::NeedInput(prompt);
        }
        _ => {}
    }
    let mut list = host.backups(ctx.printer_id);
    if let Some(pdir) = spec.printer_dir {
        let mut fs = SshFs::new(ctx, spec, sudo_password);
        if let Ok(g) = fs.part_dir(Part::Gcodes).await {
            let at = format!("{g}/{pdir}");
            let printer_id = fs.ctx.printer_id.to_string();
            list.extend(printer_backups(&mut fs, &at, &printer_id).await);
        }
    }
    if list.is_empty() {
        return StepOutcome::Refused {
            doc: ctx.printer_doc(),
            reason: format!(
                "no backup of this {} was found in {} or on the printer",
                ctx.printer_name(),
                host.dir.display()
            ),
        };
    }
    let this_run = ctx
        .facts
        .get(super::backup::BACKUP_FACT)
        .and_then(Value::as_str);
    if let Some(i) = list
        .iter()
        .position(|f| Some(f.place.describe().as_str()) == this_run)
    {
        let mine = list.remove(i);
        list.insert(0, mine);
    }
    let prompt = choose_prompt(&list, ctx, spec.firmware);
    ctx.session.backup = Some(State::Choosing(list));
    StepOutcome::NeedInput(prompt)
}

/// What a backup's own record says will not go back on a printer running `here`.
fn firmware_warning(record: &BackupRecord, here: Option<&str>) -> Option<String> {
    let here = here?;
    match firmware_fit(record.firmware.as_deref(), Some(here)) {
        FirmwareFit::Same => None,
        FirmwareFit::Other => Some(format!(
            "Taken on {}. This printer runs {here}, so it cannot be written back.",
            record.firmware.as_deref().unwrap_or_default()
        )),
        FirmwareFit::Unnamed if record.parts.iter().all(|p| *p == Part::Config) => Some(
            "Does not say which firmware it was taken on, so it cannot be written back.".into(),
        ),
        FirmwareFit::Unnamed => Some(
            "Does not say which firmware it was taken on, so its printer config stays out.".into(),
        ),
    }
}

fn choose_prompt(list: &[Found], ctx: &StepCtx<'_>, firmware: Option<&str>) -> Prompt {
    let this_run = ctx.facts.get(BACKUP_FACT).and_then(Value::as_str);
    let here_name = ctx.facts.get("klipper_hostname").and_then(Value::as_str);
    Prompt::ChooseBackup {
        backups: list
            .iter()
            .enumerate()
            .map(|(i, f)| BackupOption {
                value: format!("backup-{i}"),
                printer_name: f.record.printer_name.clone(),
                host_name: f.record.host_name.clone(),
                address: f.record.address.clone(),
                created_unix: f.record.created_unix,
                detail: found_detail(f, this_run),
                other_printer: firmware_warning(&f.record, firmware)
                    .or_else(|| other_printer(&f.record, &ctx.host.addr, here_name)),
            })
            .collect(),
    }
}

/// "1 file", "3 newer files".
fn files(n: u64, kind: &str) -> String {
    format!("{n} {kind}file{}", if n == 1 { "" } else { "s" })
}

fn conflict_prompt(plan: &RestorePlan) -> Prompt {
    let n = plan.conflicts.len();
    let names: Vec<&str> = plan
        .conflicts
        .iter()
        .take(5)
        .map(|c| c.path.rsplit('/').next().unwrap_or(&c.path))
        .collect();
    let more = if n > 5 {
        format!(" and {} more", n - 5)
    } else {
        String::new()
    };
    let choice = |value: &str, label: &str, detail: &str| Choice {
        value: value.into(),
        label: label.into(),
        image: None,
        detail: Some(detail.into()),
    };
    Prompt::Ask {
        question: format!(
            "{} on the printer changed after this backup was made",
            files(n as u64, "")
        ),
        detail: Some(format!("{}{more}", names.join(", "))),
        choices: vec![
            choice(
                KEEP_NEWER,
                "Keep the printer's newer files",
                "Everything else in the backup is still written back.",
            ),
            choice(
                REPLACE_NEWER,
                "Replace them with the backup",
                "The changes made since the backup are lost.",
            ),
        ],
    }
}

async fn plan(
    ctx: &mut StepCtx<'_>,
    spec: &Spec<'_>,
    found: Found,
    sudo_password: Option<String>,
) -> StepOutcome {
    let stamp = utc_stamp(unix_secs(ctx.env));
    let rules = RestoreRules {
        firmware: spec.firmware,
        helix: spec.helix,
        leave_out: spec.leave_out,
    };
    let mut fs = SshFs::new(ctx, spec, sudo_password);
    let planned = plan_restore(&mut fs, &found, &stamp, &rules).await;
    let plan = match planned {
        Ok(p) => p,
        Err(e) => {
            ctx.log(format!("restore refused: {e}"));
            return StepOutcome::Refused {
                doc: ctx.printer_doc(),
                reason: format!("the backup cannot be written back: {e}"),
            };
        }
    };
    for left in &plan.left_out {
        ctx.log(left.clone());
    }
    if plan.conflicts.is_empty() {
        return start_restore(ctx, plan, false);
    }
    let prompt = conflict_prompt(&plan);
    ctx.session.backup = Some(State::Planned(Box::new(plan)));
    StepOutcome::NeedInput(prompt)
}

fn start_restore(ctx: &mut StepCtx<'_>, plan: RestorePlan, keep_newer: bool) -> StepOutcome {
    ctx.log(format!(
        "restoring {} files from {}{}",
        plan.writes.len(),
        plan.from.place.describe(),
        if keep_newer && !plan.conflicts.is_empty() {
            format!(
                ", keeping {} newer files on the printer",
                plan.conflicts.len()
            )
        } else {
            String::new()
        }
    ));
    ctx.commit_before_acting();
    ctx.session.backup = Some(State::Restoring(Box::new(RestoreJob::new(
        plan, keep_newer,
    ))));
    StepOutcome::Progress {
        title: "Writing the backup back to the printer".into(),
        detail: None,
        fraction: Some(0.0),
    }
}

/// Deletes the database files this run's restores moved aside, once Moonraker answers on the
/// restored one. Any that cannot be deleted stay listed in the run, and the restore still
/// counts as finished.
async fn discard_kept_db(ctx: &mut StepCtx<'_>, spec: &Spec<'_>, sudo_password: Option<String>) {
    if ctx.kept_db.is_empty() {
        return;
    }
    let answers = ctx.env.moonraker.get_json(ctx.host, "/server/info").await;
    if let Err(e) = answers {
        ctx.log(format!(
            "the database from before the restore is kept: Moonraker does not answer: {e}"
        ));
        return;
    }
    let mut left = Vec::new();
    for path in std::mem::take(ctx.kept_db) {
        let removed = SshFs::new(ctx, spec, sudo_password.clone())
            .remove_file(&path)
            .await;
        match removed {
            Ok(()) => ctx.log(format!("deleted {path}: the restored database is in use")),
            Err(e) => {
                ctx.log(e);
                left.push(path);
            }
        }
    }
    *ctx.kept_db = left;
}

/// The printer backup a finished restore came from, removed once the run is done
/// (`remove_restored`): `{"dir", "path", "created_unix", "step"}`.
pub const RESTORED_FACT: &str = "restored_printer_backup";

/// Marks the backup `from` for removal when it is on the printer. Called once the restore wrote
/// every file and read each back as the backup records it: a backup on the printer is never
/// written back unchecked (`backup::RestoreJob::tick`). One on this computer always stays.
async fn mark_for_removal(ctx: &mut StepCtx<'_>, spec: &Spec<'_>, from: &Found) {
    let Place::Printer(path) = &from.place else {
        return;
    };
    let Some(pdir) = spec.printer_dir else {
        ctx.log(format!(
            "the backup at {path} stays: the recipe names no backup folder on the printer"
        ));
        return;
    };
    let gcodes = SshFs::new(ctx, spec, None).part_dir(Part::Gcodes).await;
    let dir = match gcodes {
        Ok(g) => format!("{g}/{pdir}"),
        Err(e) => {
            ctx.log(format!("the backup at {path} stays: {e}"));
            return;
        }
    };
    if let Err(e) = backup::backup_folder_in(&dir, path) {
        ctx.log(format!("the backup at {path} stays: {e}"));
        return;
    }
    let step = ctx.step;
    ctx.facts.insert(
        RESTORED_FACT.into(),
        json!({"dir": dir, "path": path, "created_unix": from.record.created_unix, "step": step}),
    );
}

/// Deletes the printer backup a restore in this run wrote back (`RESTORED_FACT`), once the run
/// is done, and says so on the finish screen with where a copy on this computer is. A backup
/// that cannot be deleted stays, with a warning.
pub(crate) async fn remove_restored(ctx: &mut StepCtx<'_>) {
    let Some(marked) = ctx.facts.remove(RESTORED_FACT) else {
        return;
    };
    let text = |k: &str| marked.get(k).and_then(Value::as_str).unwrap_or_default();
    let (dir, path) = (text("dir").to_string(), text("path").to_string());
    let step = marked
        .get("step")
        .and_then(Value::as_u64)
        .map_or(ctx.step, |s| s as usize);
    let removed = match backup::backup_folder_in(&dir, &path) {
        Ok(name) => remove_on_printer(ctx, &remove_backup_script(&dir, &name)).await,
        Err(e) => Err(e),
    };
    if let Err(e) = removed {
        ctx.log(format!("the backup at {path} stays on the printer: {e}"));
        ctx.finish_notes.push(FinishNote {
            step,
            text: "The backup on your printer could not be deleted, so it still takes up space \
                   there. You can delete it from the printer's card in the printer list"
                .into(),
            warn: true,
            path: None,
            on_printer: false,
        });
        return;
    }
    ctx.log(format!(
        "deleted {path}: the restore from it finished and every file was checked"
    ));
    ctx.finish_notes.push(FinishNote {
        step,
        text: "The backup on your printer was deleted to free up its space".into(),
        warn: false,
        path: None,
        on_printer: false,
    });
    let taken = marked.get("created_unix").and_then(Value::as_u64);
    let copy = ctx.backups.and_then(|host| {
        host.backups(ctx.printer_id)
            .into_iter()
            .find(|f| Some(f.record.created_unix) == taken)
    });
    if let Some(Found {
        place: Place::Host(at),
        ..
    }) = copy
    {
        ctx.finish_notes.push(FinishNote {
            step,
            text: "A copy of it is still on this computer, in this folder".into(),
            warn: false,
            path: Some(at.display().to_string()),
            on_printer: false,
        });
    }
}

/// A finished backup kept on the printer, as the printer's card lists it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct KeptBackup {
    /// The folder on the printer.
    pub path: String,
    pub bytes: u64,
    pub created_unix: u64,
    pub parts: Vec<Part>,
    /// Whether the app holds an SSH login to this printer, which a delete needs.
    pub can_delete: bool,
}

/// Moonraker's root-relative name of the folder `printer_dir` among the print files.
fn kept_dir(printer_dir: &str) -> String {
    format!("gcodes/{}", printer_dir.trim_matches('/'))
}

/// The print files' folder on the printer, as Moonraker names it.
async fn gcodes_root(env: &Env, host: &Host) -> Result<String, String> {
    let roots = env
        .moonraker
        .get_json(host, "/server/files/roots")
        .await
        .map_err(|e| format!("Moonraker did not list its folders: {e}"))?;
    parse_roots(&roots)
        .remove("gcodes")
        .ok_or_else(|| "Moonraker names no gcodes folder".into())
}

/// The finished backups in the folder `printer_dir` among the printer's print files, newest
/// first, read through Moonraker's file API. Folders without a finished record are left out;
/// so are hidden and unfinished ones.
pub async fn kept_on_printer(
    env: &Env,
    manifest: &crate::manifest::Manifest,
    host: &Host,
    printer_id: &str,
    recipe: &[crate::manifest::Step],
    printer_dir: &str,
) -> (Result<Vec<KeptBackup>, String>, Vec<String>) {
    let mut held = super::Detached::default();
    let mut ctx = held.ctx(env, manifest, host, printer_id, recipe);
    let mut listed = list_kept(&mut ctx, printer_dir).await;
    if let Ok(list) = &mut listed {
        if !list.is_empty() {
            let can = ssh_login_held(&mut ctx).await;
            list.iter_mut().for_each(|k| k.can_delete = can);
        }
    }
    (listed, held.log.into_iter().map(|e| e.text).collect())
}

/// Whether the recipe's default logins give the app an SSH login to the printer.
async fn ssh_login_held(ctx: &mut StepCtx<'_>) -> bool {
    match ctx.try_default_logins().await {
        Ok(()) => ctx.login().is_some(),
        Err(e) => {
            ctx.log(format!("no SSH login to the printer: {e}"));
            false
        }
    }
}

async fn list_kept(ctx: &mut StepCtx<'_>, printer_dir: &str) -> Result<Vec<KeptBackup>, String> {
    let (env, host) = (ctx.env, ctx.host);
    let root = gcodes_root(env, host).await?;
    let rel = kept_dir(printer_dir);
    let dir = format!(
        "{}/{}",
        root.trim_end_matches('/'),
        printer_dir.trim_matches('/')
    );
    let listing = env
        .moonraker
        .get_json(host, &format!("/server/files/directory?path={rel}"))
        .await;
    let listing = match listing {
        Ok(v) => v,
        // Moonraker answers 400, not 404, for a folder that does not exist.
        Err(crate::transport::TransportError::Http(400 | 404)) => return Ok(Vec::new()),
        Err(e) => return Err(format!("could not list {dir}: {e}")),
    };
    let names = listing
        .get("dirs")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|d| d.get("dirname").and_then(Value::as_str));
    let mut out = Vec::new();
    let mut skipped = Vec::new();
    for name in names {
        let path = format!("{dir}/{name}");
        if backup::backup_folder_in(&dir, &path).is_err() {
            continue;
        }
        let record = env
            .moonraker
            .json_file(host, &format!("{rel}/{name}"), backup::RECORD_NAME)
            .await
            .ok()
            .and_then(|v| serde_json::from_value::<BackupRecord>(v).ok())
            .filter(|r| r.complete && r.format == backup::FORMAT);
        let Some(r) = record else { continue };
        if !backup::is_folder_of(name, &r) {
            skipped.push(path);
            continue;
        }
        out.push(KeptBackup {
            path,
            bytes: r.bytes(),
            created_unix: r.created_unix,
            parts: r.parts,
            can_delete: true,
        });
    }
    for path in skipped {
        ctx.log(format!(
            "{path} is not listed: its name is not its backup record's own printer and time"
        ));
    }
    out.sort_by_key(|k| std::cmp::Reverse(k.created_unix));
    Ok(out)
}

/// Deletes the backup folder `path` kept on the printer in `printer_dir` over SSH, after the
/// print check every printer command makes, with the guarded script a put-back uses. Refused for any path that is not one finished backup folder
/// directly inside it (`backup::backup_folder_in`). Returns what it did, for the app's log.
pub async fn delete_kept(
    env: &Env,
    manifest: &crate::manifest::Manifest,
    host: &Host,
    printer_id: &str,
    recipe: &[crate::manifest::Step],
    printer_dir: &str,
    path: &str,
) -> (Result<(), String>, Vec<String>) {
    let mut held = super::Detached::default();
    let mut ctx = held.ctx(env, manifest, host, printer_id, recipe);
    let done = delete_kept_in(&mut ctx, printer_dir, path).await;
    if let Err(e) = &done {
        ctx.log(format!("{path} is not deleted: {e}"));
    }
    (done, held.log.into_iter().map(|e| e.text).collect())
}

async fn delete_kept_in(
    ctx: &mut StepCtx<'_>,
    printer_dir: &str,
    path: &str,
) -> Result<(), String> {
    let root = gcodes_root(ctx.env, ctx.host).await?;
    let dir = format!(
        "{}/{}",
        root.trim_end_matches('/'),
        printer_dir.trim_matches('/')
    );
    let name = backup::backup_folder_in(&dir, path)?;
    check_not_printing(ctx).await?;
    if !ssh_login_held(ctx).await {
        return Err("the app holds no SSH login to this printer".into());
    }
    remove_on_printer(ctx, &remove_backup_script(&dir, &name))
        .await
        .map_err(|e| format!("could not delete {path}: {e}"))?;
    ctx.log(format!("deleted {path} from the printer's card"));
    Ok(())
}

/// Runs `script` on the printer over the run's login.
async fn remove_on_printer(ctx: &mut StepCtx<'_>, script: &str) -> Result<(), String> {
    let ran = match ctx.ssh().await {
        Ok(s) => s.exec(script, None, LONG).await,
        Err(e) => Err(e),
    };
    match ran {
        Ok(out) if out.exit == 0 => Ok(()),
        Ok(out) => Err(format!("exit {}: {}", out.exit, out.stderr.trim())),
        Err(e) => {
            ctx.drop_ssh();
            Err(e.to_string())
        }
    }
}

async fn write_back(
    ctx: &mut StepCtx<'_>,
    spec: &Spec<'_>,
    mut job: RestoreJob,
    sudo_password: Option<String>,
) -> StepOutcome {
    let mut fs = SshFs::new(ctx, spec, sudo_password.clone());
    let ticked = job.tick(&mut fs).await;
    let mine: Vec<String> = job.db_moves().iter().map(|(_, to)| to.clone()).collect();
    if job.rolled_back() {
        ctx.kept_db.retain(|k| !mine.contains(k));
    } else if job.moved_db() {
        for k in &mine {
            if !ctx.kept_db.contains(k) {
                ctx.kept_db.push(k.clone());
            }
        }
    }
    let kept_db = if ctx.kept_db.is_empty() && !job.rolled_back() && !job.stop_failed() {
        mine
    } else {
        ctx.kept_db.clone()
    };
    hold_moonraker(
        ctx,
        spec,
        job.holds_moonraker(),
        kept_db.clone(),
        job.db_undo(),
    );
    *ctx.helix_stopped = spec
        .helix
        .and_then(|h| h.service.as_ref())
        .filter(|_| job.holds_helix())
        .map(|s| s.start.clone());
    match ticked {
        Ok(Some((fraction, detail))) => {
            ctx.live.amount(Some(job.amount()));
            ctx.session.backup = Some(State::Restoring(Box::new(job)));
            StepOutcome::Progress {
                title: "Writing the backup back to the printer".into(),
                detail: Some(detail),
                fraction: Some(fraction),
            }
        }
        Ok(None) => {
            ctx.log(format!(
                "restore complete: {} files written, {} newer kept",
                job.written, job.kept
            ));
            if job.db_verified() {
                discard_kept_db(ctx, spec, sudo_password).await;
            }
            let step = ctx.step;
            ctx.finish_notes.retain(|n| n.step != step);
            for text in job.left_out() {
                ctx.finish_notes.push(FinishNote {
                    step,
                    text: text.clone(),
                    warn: true,
                    path: None,
                    on_printer: false,
                });
            }
            let logs_left = job.logs_left();
            let mut text = format!("The backup was written back: {}", files(job.written, ""));
            if job.kept > 0 {
                text.push_str(&format!(
                    ", {} on the printer kept unchanged",
                    files(job.kept, "newer ")
                ));
            }
            if let Some(first) = ctx.kept_db.first() {
                text.push_str(&format!(". The database it replaced is kept as {first}"));
            }
            ctx.finish_notes.push(FinishNote {
                step,
                text,
                warn: false,
                path: None,
                on_printer: false,
            });
            if logs_left {
                ctx.finish_notes.push(FinishNote {
                    step,
                    text: "Log files are not written back. The printer keeps its own".into(),
                    warn: false,
                    path: None,
                    on_printer: false,
                });
            }
            mark_for_removal(ctx, spec, job.from()).await;
            StepOutcome::Done
        }
        Err(e) => {
            ctx.log(format!("restore failed: {e}"));
            let help = match kept_db.first() {
                _ if job.stop_failed() => Some(
                    if job.holds_moonraker() {
                        "Moonraker is not running on the printer. Try again starts it, then \
                         writes the backup back."
                    } else {
                        "Nothing was changed on the printer. Try the restore again."
                    }
                    .into(),
                ),
                Some(k) => Some(format!(
                    "The printer's database from before the restore is kept as {k}."
                )),
                None if job.rolled_back() => Some(PUT_BACK.trim().to_string()),
                None => None,
            };
            StepOutcome::Failed {
                reason: format!("the restore did not finish: {e}"),
                help,
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn df_lines_parse_with_spaces_in_the_mount() {
        let out = "Filesystem 1024-blocks Used Available Capacity Mounted on\n\
                   /dev/sda1 1000 400 600 40% /mnt/my disk\n";
        assert_eq!(
            parse_df(out),
            Some(FreeSpace {
                mount: "/mnt/my disk".into(),
                free: 600 * 1024
            })
        );
        assert_eq!(parse_df("garbage"), None);
    }

    #[test]
    fn mounts_decode_escaped_spaces() {
        let out = "/dev/root / ext4 rw 0 0\n/dev/sda1 /mnt/usb\\040stick vfat rw 0 0\n";
        assert_eq!(parse_mounts(out), ["/", "/mnt/usb stick"]);
    }

    #[test]
    fn a_backup_is_of_another_printer_by_name_when_both_are_known_else_by_address() {
        let record = |host: Option<&str>, addr: &str| BackupRecord {
            format: 1,
            printer_id: "k1".into(),
            printer_name: "Creality K1".into(),
            address: addr.into(),
            host_name: host.map(str::to_string),
            moonraker_version: None,
            created_unix: 0,
            parts: vec![],
            left_out: vec![],
            roots: BTreeMap::new(),
            db_format: None,
            firmware: None,
            files: vec![],
            complete: true,
        };
        let here = "10.0.0.5";
        // Same name, new address (DHCP): the same printer.
        assert_eq!(
            other_printer(&record(Some("k1-a"), "10.0.0.9"), here, Some("k1-a")),
            None
        );
        let w = other_printer(&record(Some("k1-b"), here), here, Some("k1-a")).unwrap();
        assert!(
            w.contains("k1-b at 10.0.0.5") && w.contains("k1-a at 10.0.0.5"),
            "{w}"
        );
        assert_eq!(other_printer(&record(None, here), here, Some("k1-a")), None);
        assert!(other_printer(&record(None, "10.0.0.9"), here, None).is_some());
    }

    #[test]
    fn the_deprecated_database_path_is_read_as_written() {
        let c = json!({"config": {"database": {"database_path": "~/.moonraker_database/"}}});
        assert_eq!(
            configured_db_path(&c).as_deref(),
            Some("~/.moonraker_database")
        );
        assert_eq!(configured_db_path(&json!({"config": {}})), None);
    }

    #[test]
    fn moonraker_stops_only_when_nothing_is_printing_or_unknown() {
        let stats = |s: &str| json!({"status": {"print_stats": {"state": s}}});
        fn blocks(stats: Option<&Value>, info: Option<&Value>) -> Option<String> {
            print_blocks_stop(&printing::print_state(stats, info))
        }
        assert!(blocks(Some(&stats("standby")), None).is_none());
        assert!(blocks(Some(&stats("printing")), None).is_some());
        let hot = print_blocks_stop(&PrintState::Busy("a heater is on")).unwrap();
        assert!(hot.contains("turn the heaters off"), "{hot}");
        for (klippy, stops) in [
            ("error", true),
            ("shutdown", true),
            ("disconnected", false),
            ("startup", false),
            ("ready", false),
        ] {
            let info = json!({"klippy_state": klippy});
            assert_eq!(blocks(None, Some(&info)).is_none(), stops, "{klippy}");
        }
        assert!(blocks(None, None).is_some());
    }

    #[test]
    fn roots_parse_to_names_and_paths() {
        let v = json!([{"name": "gcodes", "path": "/home/pi/printer_data/gcodes/"},
                       {"name": "config", "path": "/home/pi/printer_data/config"}]);
        let r = parse_roots(&v);
        assert_eq!(r["gcodes"], "/home/pi/printer_data/gcodes");
        assert_eq!(r["config"], "/home/pi/printer_data/config");
    }
}

/// The printer-side scripts, run in this computer's shell. They are written for the printers'
/// Linux userland (busybox or GNU `stat`, `df`, `sha256sum`), so they run only where this
/// computer's shell is Linux too.
#[cfg(all(test, target_os = "linux"))]
mod printer_shell {
    use super::*;
    use std::fs;
    use std::process::Command;

    fn sh(script: &str) -> String {
        let out = Command::new("sh").arg("-c").arg(script).output().unwrap();
        assert!(out.status.success(), "{script}: {out:?}");
        String::from_utf8(out.stdout).unwrap()
    }

    #[test]
    fn the_listing_finds_files_below_with_sizes_and_skips_the_backup_folder() {
        let t = tempfile::tempdir().unwrap();
        let g = t.path();
        fs::create_dir_all(g.join("sub/.thumbs")).unwrap();
        fs::create_dir_all(g.join(".helix-backups/x")).unwrap();
        fs::write(g.join("a b.gcode"), "12345").unwrap();
        fs::write(g.join("sub/.thumbs/a.png"), "png").unwrap();
        fs::write(g.join(".helix-backups/x/db"), "old").unwrap();
        let mut got = parse_list(&sh(&list_script(
            g.to_str().unwrap(),
            false,
            Some(".helix-backups"),
        )));
        got.sort_by(|a, b| a.path.cmp(&b.path));
        let paths: Vec<(&str, u64)> = got.iter().map(|f| (f.path.as_str(), f.size)).collect();
        assert_eq!(paths, [("a b.gcode", 5), ("sub/.thumbs/a.png", 3)]);
        assert!(got[0].modified > 0);
    }

    /// Runs `script` with a PATH that has no `stat`, like the BusyBox on a FlashForge
    /// AD5M/AD5X or a Creator 5, feeding `input` on stdin.
    fn sh_without_stat(script: &str, input: &str) -> String {
        use std::io::Write;
        let bin = tempfile::tempdir().unwrap();
        for tool in ["find", "wc", "date", "readlink", "cat", "dirname", "tr"] {
            let which = Command::new("sh")
                .arg("-c")
                .arg(format!("command -v {tool}"))
                .output()
                .unwrap();
            let at = String::from_utf8(which.stdout).unwrap();
            std::os::unix::fs::symlink(at.trim(), bin.path().join(tool)).unwrap();
        }
        let mut child = Command::new("/bin/sh")
            .arg("-c")
            .arg(script)
            .env("PATH", bin.path())
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        child
            .stdin
            .take()
            .unwrap()
            .write_all(input.as_bytes())
            .unwrap();
        let out = child.wait_with_output().unwrap();
        assert!(out.status.success(), "{script}: {out:?}");
        String::from_utf8(out.stdout).unwrap()
    }

    #[test]
    fn sizes_and_times_are_read_where_the_printer_has_no_stat() {
        let t = tempfile::tempdir().unwrap();
        fs::create_dir(t.path().join("sub")).unwrap();
        fs::write(t.path().join("sub/a b.cfg"), "12345").unwrap();
        let dir = t.path().to_str().unwrap();
        let file = t.path().join("sub/a b.cfg");
        let file = file.to_str().unwrap();

        let with = parse_list(&sh(&list_script(dir, false, None)));
        let without = parse_list(&sh_without_stat(&list_script(dir, false, None), ""));
        assert_eq!(without, with);
        assert_eq!(without[0].size, 5);

        let paths = [file.to_string()];
        let inspected = parse_inspect(
            &sh_without_stat(&inspect_script(), &format!("{file}\n")),
            &paths,
        )
        .unwrap();
        assert_eq!(
            inspected[0].1.as_ref().map(|e| (e.size, e.modified)),
            Some((5, with[0].modified))
        );

        assert_eq!(
            sh_without_stat(&stat_script(file), "").trim(),
            format!("5 {}", with[0].modified)
        );
    }

    #[test]
    fn the_database_listing_stays_at_the_top_and_a_missing_folder_lists_nothing() {
        let t = tempfile::tempdir().unwrap();
        fs::create_dir(t.path().join("backup")).unwrap();
        fs::write(t.path().join("moonraker-sql.db"), "db").unwrap();
        fs::write(t.path().join("backup/old.db"), "x").unwrap();
        let got = parse_list(&sh(&list_script(t.path().to_str().unwrap(), true, None)));
        assert_eq!(got.len(), 1);
        assert_eq!(got[0].path, "moonraker-sql.db");
        let missing = t.path().join("nope");
        assert!(parse_list(&sh(&list_script(missing.to_str().unwrap(), false, None))).is_empty());
    }

    #[test]
    fn free_space_is_read_for_a_folder_not_made_yet() {
        let t = tempfile::tempdir().unwrap();
        let p = t.path().join("a/b/c");
        let got = parse_df(&sh(&free_script(p.to_str().unwrap()))).unwrap();
        assert!(got.free > 0);
        assert!(t.path().starts_with(&got.mount), "{got:?}");
    }

    #[test]
    fn resolve_follows_links_and_keeps_the_part_not_made_yet() {
        let t = tempfile::tempdir().unwrap();
        let real = t.path().join("real");
        fs::create_dir(&real).unwrap();
        std::os::unix::fs::symlink(&real, t.path().join("link")).unwrap();
        let ask = t.path().join("link/new/file.cfg");
        let got = sh(&resolve_script(ask.to_str().unwrap()));
        let want = format!(
            "{}/new/file.cfg",
            fs::canonicalize(&real).unwrap().display()
        );
        assert_eq!(got.trim_end(), want);
    }

    #[test]
    fn only_an_unfinished_backup_folder_is_ever_removed() {
        let t = tempfile::tempdir().unwrap();
        let keep = t.path().join("k1-1");
        let partial = t.path().join("k1-2.partial");
        fs::create_dir_all(&keep).unwrap();
        fs::create_dir_all(partial.join("database")).unwrap();
        for bad in [
            keep.display().to_string(),
            format!("{}/../k1-1", partial.display()),
            "k1-2.partial".to_string(),
        ] {
            let out = Command::new("sh")
                .arg("-c")
                .arg(remove_partial_script(&bad))
                .output()
                .unwrap();
            assert!(!out.status.success(), "{bad}");
        }
        assert!(keep.is_dir());
        sh(&remove_partial_script(partial.to_str().unwrap()));
        assert!(!partial.exists());
    }

    #[test]
    fn a_restored_backup_is_removed_without_following_a_link_out_of_the_folder() {
        let t = tempfile::tempdir().unwrap();
        let dir = t.path().join(".helix_backups");
        let outside = t.path().join("outside");
        fs::create_dir_all(outside.join("database")).unwrap();
        fs::write(outside.join(backup::RECORD_NAME), "{}").unwrap();
        fs::write(outside.join("database/data.mdb"), "keep").unwrap();
        let gone = dir.join("q2-1");
        fs::create_dir_all(gone.join("config")).unwrap();
        fs::write(gone.join(backup::RECORD_NAME), "{}").unwrap();
        std::os::unix::fs::symlink(&outside, gone.join("config/linked")).unwrap();
        std::os::unix::fs::symlink(&outside, dir.join("q2-link")).unwrap();
        fs::create_dir_all(dir.join("q2-norecord/config")).unwrap();
        let d = dir.to_str().unwrap();
        for bad in ["q2-link", "q2-norecord", "..", "", ".hidden"] {
            let out = Command::new("sh")
                .arg("-c")
                .arg(remove_backup_script(d, bad))
                .output()
                .unwrap();
            assert!(!out.status.success(), "{bad:?} was removed");
        }
        assert!(dir.join("q2-norecord/config").is_dir());
        assert!(fs::symlink_metadata(dir.join("q2-link")).is_ok());
        sh(&remove_backup_script(d, "q2-1"));
        assert!(!gone.exists());
        assert_eq!(
            fs::read_to_string(outside.join("database/data.mdb")).unwrap(),
            "keep"
        );
        sh(&remove_backup_script(d, "q2-1"));
    }

    #[test]
    fn the_folder_for_backups_goes_with_the_last_backup_in_it_and_never_before() {
        let t = tempfile::tempdir().unwrap();
        let dir = t.path().join(".helix_backups");
        for n in ["q2-1", "q2-2"] {
            fs::create_dir_all(dir.join(n)).unwrap();
            fs::write(dir.join(n).join(backup::RECORD_NAME), "{}").unwrap();
        }
        let d = dir.to_str().unwrap();
        sh(&remove_backup_script(d, "q2-1"));
        assert!(dir.join("q2-2").is_dir(), "another backup is still in it");
        fs::write(dir.join("notes.txt"), "mine").unwrap();
        sh(&remove_backup_script(d, "q2-2"));
        assert!(
            dir.join("notes.txt").is_file(),
            "a folder with anything else stays"
        );
        fs::remove_file(dir.join("notes.txt")).unwrap();
        fs::create_dir_all(dir.join("q2-3")).unwrap();
        fs::write(dir.join("q2-3").join(backup::RECORD_NAME), "{}").unwrap();
        sh(&remove_backup_script(d, "q2-3"));
        assert!(!dir.exists(), "the emptied backup folder is removed");
        sh(&remove_backup_script(d, "q2-3"));
    }

    #[test]
    fn inspect_reads_files_and_resolves_links_in_one_pass() {
        let t = tempfile::tempdir().unwrap();
        let real = t.path().join("real");
        fs::create_dir_all(&real).unwrap();
        fs::write(real.join("a.cfg"), "abc").unwrap();
        let link = t.path().join("config");
        std::os::unix::fs::symlink(&real, &link).unwrap();
        let paths = vec![
            link.join("a.cfg").display().to_string(),
            link.join("new/b.cfg").display().to_string(),
        ];
        let out = Command::new("sh")
            .arg("-c")
            .arg(inspect_script())
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .spawn()
            .and_then(|mut c| {
                use std::io::Write;
                c.stdin
                    .take()
                    .unwrap()
                    .write_all(format!("{}\n{}\n", paths[0], paths[1]).as_bytes())?;
                c.wait_with_output()
            })
            .unwrap();
        let got = parse_inspect(&String::from_utf8(out.stdout).unwrap(), &paths).unwrap();
        let real = fs::canonicalize(&real).unwrap().display().to_string();
        assert_eq!(got[0].0, format!("{real}/a.cfg"));
        assert_eq!(got[0].1.as_ref().map(|f| f.size), Some(3));
        assert_eq!(got[1].0, format!("{real}/new/b.cfg"));
        assert!(got[1].1.is_none());
    }

    #[test]
    fn a_destination_that_is_a_link_is_never_written_through() {
        let t = tempfile::tempdir().unwrap();
        let a = t.path().join("a");
        fs::write(&a, "abc").unwrap();
        let outside = t.path().join("outside");
        let link = t.path().join("printer.cfg");
        std::os::unix::fs::symlink(&outside, &link).unwrap();
        let link = link.to_str().unwrap();
        for script in [
            copy_script(a.to_str().unwrap(), link),
            prepare_write_script(link),
        ] {
            let out = Command::new("sh").arg("-c").arg(&script).output().unwrap();
            assert!(!out.status.success(), "{script}");
            assert!(
                String::from_utf8_lossy(&out.stderr).contains("symbolic link"),
                "{out:?}"
            );
        }
        assert!(
            !outside.exists(),
            "nothing was written through the dangling link"
        );
    }

    #[test]
    fn the_database_folder_is_found_in_the_config_folder_by_its_second_path() {
        let t = tempfile::tempdir().unwrap();
        let config = t.path().join("my config");
        fs::create_dir_all(config.join("mod_data/database")).unwrap();
        fs::create_dir_all(t.path().join("database")).unwrap();
        // The link stands in for the mod's second mount of the same folder.
        let second = t.path().join("opt-config");
        std::os::unix::fs::symlink(&config, &second).unwrap();
        let under = |db: PathBuf| {
            let script = database_under_script(config.to_str().unwrap(), db.to_str().unwrap());
            sh(&script).trim_end().to_string()
        };
        assert_eq!(
            under(second.join("mod_data/database")),
            "./mod_data/database"
        );
        assert_eq!(under(t.path().join("database")), "");
        assert_eq!(under(t.path().join("missing")), "");
    }

    #[test]
    fn stat_sha_rename_and_copy_work_on_a_real_shell() {
        let t = tempfile::tempdir().unwrap();
        let a = t.path().join("a");
        fs::write(&a, "abc").unwrap();
        let a = a.to_str().unwrap();
        let s = sh(&stat_script(a));
        assert!(s.starts_with("3 "), "{s}");
        assert_eq!(sh(&stat_script(&format!("{a}.none"))).trim(), "none");
        assert_eq!(
            parse_sha(&sh(&sha_script(a))).as_deref(),
            Some("ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad")
        );
        let to = t.path().join("deep/dir/b");
        sh(&copy_script(a, to.to_str().unwrap()));
        assert_eq!(fs::read_to_string(&to).unwrap(), "abc");
        // A rename never replaces what is already there.
        let out = Command::new("sh")
            .arg("-c")
            .arg(rename_script(a, to.to_str().unwrap()))
            .output()
            .unwrap();
        assert!(!out.status.success());
        assert_eq!(fs::read_to_string(t.path().join("a")).unwrap(), "abc");
    }

    /// A data folder, a legacy folder holding `data.mdb`, and an empty process list.
    fn db_layout(sqlite: bool) -> (tempfile::TempDir, String, String, String) {
        let t = tempfile::tempdir().unwrap();
        let data = t.path().join("printer_data");
        fs::create_dir_all(data.join("database")).unwrap();
        if sqlite {
            fs::write(data.join("database/moonraker-sql.db"), "sql").unwrap();
        }
        let legacy = t.path().join("legacy db");
        fs::create_dir_all(&legacy).unwrap();
        fs::write(legacy.join("data.mdb"), "lmdb").unwrap();
        let proc = t.path().join("proc");
        fs::create_dir_all(&proc).unwrap();
        let s = |p: &Path| p.display().to_string();
        (t, s(&data), s(&legacy), s(&proc))
    }

    /// A process in `proc` running `cmdline`, with `open` files.
    fn process(proc: &Path, pid: u32, cmdline: &str, open: &[&Path]) {
        let p = proc.join(pid.to_string());
        fs::create_dir_all(p.join("fd")).unwrap();
        fs::write(p.join("cmdline"), cmdline).unwrap();
        for (n, f) in open.iter().enumerate() {
            std::os::unix::fs::symlink(f, p.join(format!("fd/{n}"))).unwrap();
        }
    }

    /// What `open_db_dir_script` says: the folder, or what it refuses with.
    fn open_db_dir(expected: &Path, proc: &Path) -> Result<String, String> {
        let script = open_db_dir_script(expected.to_str().unwrap(), proc.to_str().unwrap());
        let out = Command::new("sh").arg("-c").arg(&script).output().unwrap();
        if out.status.success() {
            Ok(String::from_utf8_lossy(&out.stdout).trim_end().into())
        } else {
            Err(String::from_utf8_lossy(&out.stderr).into())
        }
    }

    const MOONRAKER: &str = "python3\0/opt/moonraker/moonraker/moonraker.py\0-d\0/root/pd\0";

    #[test]
    fn the_database_folder_is_the_one_the_running_moonraker_has_open() {
        let t = tempfile::tempdir().unwrap();
        let (stale, live, proc) = (
            t.path().join("stale"),
            t.path().join("config/mod_data/database"),
            t.path().join("proc"),
        );
        for d in [&stale, &live, &proc] {
            fs::create_dir_all(d).unwrap();
        }
        fs::write(stale.join("data.mdb"), "old").unwrap();
        fs::write(live.join("moonraker-sql.db"), "live").unwrap();

        // No Moonraker runs: there is no folder to name.
        assert_eq!(open_db_dir(&stale, &proc).unwrap(), "");

        // Another program's database says nothing about Moonraker's.
        process(&proc, 1, "sqlite3\0x\0", &[&live.join("moonraker-sql.db")]);
        assert_eq!(open_db_dir(&stale, &proc).unwrap(), "");

        // As COSMOS starts it.
        let module = "/usr/bin/python3\0-m\0moonraker.moonraker\0-d\0/etc/klipper\0";
        process(&proc, 2, module, &[&live.join("moonraker-sql.db")]);
        assert_eq!(open_db_dir(&stale, &proc).unwrap(), live.to_str().unwrap());
        assert_eq!(open_db_dir(&live, &proc).unwrap(), live.to_str().unwrap());

        // Open by a second path to the expected folder: the expected name is kept.
        let second = t.path().join("opt-config");
        std::os::unix::fs::symlink(t.path().join("config"), &second).unwrap();
        let by_second = second.join("mod_data/database");
        assert_eq!(
            open_db_dir(&by_second, &proc).unwrap(),
            by_second.to_str().unwrap()
        );
    }

    #[test]
    fn a_database_held_open_by_a_second_path_is_not_released() {
        let t = tempfile::tempdir().unwrap();
        let (config, proc) = (t.path().join("config"), t.path().join("proc"));
        fs::create_dir_all(config.join("database")).unwrap();
        fs::create_dir_all(t.path().join("other")).unwrap();
        fs::write(config.join("database/moonraker-sql.db"), "live").unwrap();
        let second = t.path().join("in-chroot");
        std::os::unix::fs::symlink(&config, &second).unwrap();
        let released = || {
            let db = config.join("database");
            let script = database_released_script(db.to_str().unwrap(), proc.to_str().unwrap(), 1);
            Command::new("sh")
                .arg("-c")
                .arg(&script)
                .status()
                .unwrap()
                .success()
        };
        process(
            &proc,
            1,
            MOONRAKER,
            &[&t.path().join("other/moonraker-sql.db")],
        );
        assert!(released(), "another database is open");
        process(
            &proc,
            2,
            MOONRAKER,
            &[&second.join("database/moonraker-sql.db")],
        );
        assert!(!released());
    }

    #[test]
    fn a_running_moonraker_whose_database_cannot_be_told_is_refused() {
        let t = tempfile::tempdir().unwrap();
        let (usual, a, b) = (
            t.path().join("usual"),
            t.path().join("a"),
            t.path().join("b"),
        );
        for d in [&usual, &a, &b] {
            fs::create_dir_all(d).unwrap();
            fs::write(d.join("moonraker-sql.db"), "x").unwrap();
        }
        // It runs with no database open.
        let proc = t.path().join("proc");
        process(&proc, 1, MOONRAKER, &[]);
        let e = open_db_dir(&usual, &proc).unwrap_err();
        assert!(e.contains("could not be told"), "{e}");

        // Two run, neither on the expected folder.
        let proc = t.path().join("proc2");
        process(&proc, 1, MOONRAKER, &[&a.join("moonraker-sql.db")]);
        process(&proc, 2, MOONRAKER, &[&b.join("moonraker-sql.db")]);
        assert!(open_db_dir(&usual, &proc).is_err());
        assert_eq!(open_db_dir(&b, &proc).unwrap(), b.to_str().unwrap());
    }

    #[test]
    fn the_database_folder_follows_moonrakers_own_rule() {
        // A sqlite database in <data>/database wins over a configured legacy folder.
        let (_t, data, legacy, proc) = db_layout(true);
        let got = sh(&db_dir_script(&data, Some(&legacy), &proc));
        assert_eq!(got.trim_end(), format!("{data}/database"));

        // Without one, a legacy folder holding data.mdb is used.
        let (_t, data, legacy, proc) = db_layout(false);
        let got = sh(&db_dir_script(&data, Some(&legacy), &proc));
        assert_eq!(got.trim_end(), legacy);

        // Unless Moonraker runs with its data path given: then it is always <data>/database.
        fs::create_dir_all(format!("{proc}/4242")).unwrap();
        fs::write(
            format!("{proc}/4242/cmdline"),
            "/home/pi/moonraker-env/bin/python\0/home/pi/moonraker/moonraker/moonraker.py\0-d\0/home/pi/printer_data\0",
        )
        .unwrap();
        let got = sh(&db_dir_script(&data, Some(&legacy), &proc));
        assert_eq!(got.trim_end(), format!("{data}/database"));

        // No legacy folder: <data>/database.
        let (_t, data, _, proc) = db_layout(false);
        let got = sh(&db_dir_script(&data, Some("/nonexistent/db"), &proc));
        assert_eq!(got.trim_end(), format!("{data}/database"));
    }
}
