// SPDX-License-Identifier: GPL-3.0-or-later

//! Backups of a printer's Moonraker database, Klipper config and print files, and the restore
//! that writes one back.
//!
//! A backup lives on this computer (`<backups dir>/<printer>-<UTC stamp>/`) or, when the recipe
//! allows it and there is room, in a hidden folder inside the printer's gcodes root. Either way
//! it is a folder holding `backup.json` (what it holds, with each file's size and sha256) and
//! one subfolder per part. It is built under a `.partial` name and renamed only once every file
//! is copied and checked, so a backup that stopped part-way is never listed.
//!
//! The engine talks to the printer only through `PrinterFs`; `steps::backup` implements it over
//! SSH and Moonraker, and the tests over an in-memory printer.

pub mod host;

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

mod helix;
pub use helix::{HelixFiles, ScreenLines, ScreenSetting};

pub use host::{HostDisk, SystemDisk};

/// The file that describes a backup, at the top of its folder.
pub const RECORD_NAME: &str = "backup.json";
/// A backup folder still being written carries this suffix.
pub const PARTIAL_SUFFIX: &str = ".partial";
/// The `backup.json` layout this app writes and reads.
pub const FORMAT: u32 = 1;
/// Room a backup or restore leaves free on each filesystem it writes to, beyond what it writes.
/// A printer's config and database often sit on a small overlay (/etc on a COSMOS CC1 has about
/// 110 MB), so this keeps room for the printer's own logs and database, not a large margin.
pub const HEADROOM: u64 = 20 * 1000 * 1000;
/// Room a backup kept on the printer leaves free: it stays there for good and shares the disk
/// with Moonraker's database and logs.
pub const PRINTER_BACKUP_HEADROOM: u64 = 200 * 1000 * 1000;
/// The printer's database files keep this suffix when a restore replaces them.
pub const BEFORE_RESTORE: &str = ".before-restore";
/// Bytes a backup or restore moves per runner call before it reports progress.
pub const TICK_BYTES: u64 = 32 * 1000 * 1000;
/// Files a backup or restore moves per runner call before it reports progress.
pub const TICK_FILES: usize = 64;

/// One kind of data a backup holds.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Part {
    /// Moonraker's database: print history, totals, settings the web UIs keep.
    Database,
    /// The Klipper config root.
    Config,
    /// The gcodes root, thumbnails included.
    Gcodes,
}

impl Part {
    pub fn label(self) -> &'static str {
        match self {
            Part::Database => "print history and settings",
            Part::Config => "printer config",
            Part::Gcodes => "print files",
        }
    }

    /// The subfolder of a backup that holds this part.
    pub fn dir_name(self) -> &'static str {
        match self {
            Part::Database => "database",
            Part::Config => "config",
            Part::Gcodes => "gcodes",
        }
    }
}

/// Where a backup is kept.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Target {
    /// A folder on the computer running the app.
    Computer,
    /// A hidden folder in the printer's gcodes root.
    Printer,
}

/// How much of the printer a backup takes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Scope {
    /// Every part the recipe names.
    #[default]
    All,
    /// The database and config only: small, and what a reset costs most to rebuild.
    DatabaseAndConfig,
}

impl Scope {
    pub fn keeps(self, part: Part) -> bool {
        self == Scope::All || part != Part::Gcodes
    }
}

/// The recipe's way to stop and start Moonraker on this printer, run over SSH.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Service {
    pub stop: String,
    pub start: String,
}

/// A file on the printer: its path relative to its part's folder, size, and modification
/// time in Unix seconds.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileEntry {
    pub path: String,
    pub size: u64,
    pub modified: u64,
}

/// Free space on one printer filesystem.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FreeSpace {
    /// The filesystem's mount point.
    pub mount: String,
    pub free: u64,
}

/// What the printer gives the engine. Paths are absolute on the printer unless named relative.
#[async_trait]
pub trait PrinterFs: Send {
    /// The folder `part` lives in now: Moonraker's roots for the config and gcodes, its
    /// database folder for the database.
    async fn part_dir(&mut self, part: Part) -> Result<String, String>;
    /// The files of `part` in `dir`: every file below it for config and gcodes, the top level
    /// only for the database. Nothing under the relative folder `skip`.
    async fn list(
        &mut self,
        part: Part,
        dir: &str,
        skip: Option<&str>,
    ) -> Result<Vec<FileEntry>, String>;
    async fn moonraker_version(&mut self) -> Option<String>;
    /// Free space on the filesystem `path` is on, or would be on once created.
    async fn free(&mut self, path: &str) -> Result<FreeSpace, String>;
    /// Every mount point on the printer (`/proc/mounts`).
    async fn mounts(&mut self) -> Result<Vec<String>, String>;
    /// `path` with the symlinks of its existing leading part resolved.
    async fn resolve(&mut self, path: &str) -> Result<String, String>;
    /// The file at `path`, `None` when there is none. Its `path` field is `path` itself.
    async fn stat(&mut self, path: &str) -> Result<Option<FileEntry>, String>;
    /// The file's sha256, `None` when the printer has no way to compute one.
    async fn sha256(&mut self, path: &str) -> Result<Option<String>, String>;
    /// Copies the printer's file to this computer; returns the bytes read.
    async fn read_to(&mut self, path: &str, local: &Path) -> Result<u64, String>;
    /// Writes a local file to the printer, creating its folder; the file appears whole or not
    /// at all.
    /// The file already at `path`, else the one at `like`, lends its owner and mode.
    async fn write_from(
        &mut self,
        local: &Path,
        path: &str,
        like: Option<&str>,
    ) -> Result<(), String>;
    /// Copies a file on the printer, creating the destination's folder.
    async fn copy(&mut self, from: &str, to: &str) -> Result<(), String>;
    /// Renames on the printer; refuses when `to` exists.
    async fn rename(&mut self, from: &str, to: &str) -> Result<(), String>;
    /// The folders directly inside `dir`; none when `dir` is missing.
    async fn list_dirs(&mut self, dir: &str) -> Result<Vec<String>, String>;
    /// Removes the backup folder `path`, which must be one still under its `.partial` name.
    async fn remove_partial(&mut self, path: &str) -> Result<(), String>;
    /// Removes the file at `path`; nothing to do when there is none. Refuses a folder.
    async fn remove_file(&mut self, path: &str) -> Result<(), String>;
    /// For each of `paths`: the path with its symlinks resolved (as `resolve`) and the file
    /// there (as `stat`), in order. A printer reached over a network answers in one round trip.
    async fn inspect(
        &mut self,
        paths: &[String],
    ) -> Result<Vec<(String, Option<FileEntry>)>, String> {
        let mut out = Vec::with_capacity(paths.len());
        for p in paths {
            let real = self.resolve(p).await?;
            out.push((real, self.stat(p).await?));
        }
        Ok(out)
    }
    /// Where Moonraker's live database folder is below `dir`, relative to it: FlashForge mods
    /// keep it inside the config folder. `None` when it is elsewhere.
    async fn database_under(&mut self, dir: &str) -> Result<Option<String>, String> {
        let db = self.part_dir(Part::Database).await?;
        if let Some(rel) = relative_to(dir, &db) {
            return Ok(Some(rel));
        }
        let (dir, db) = (self.resolve(dir).await?, self.resolve(&db).await?);
        Ok(relative_to(&dir, &db))
    }
    /// Stops Moonraker (`run` false) or starts it and waits until it answers (`run` true),
    /// by the recipe's own commands.
    async fn moonraker(&mut self, run: bool) -> Result<(), String>;

    /// Checks everything a stop of Moonraker needs, with nothing sent yet that changes the
    /// printer.
    async fn may_stop_moonraker(&mut self) -> Result<(), String> {
        Ok(())
    }

    /// Whether HelixScreen runs and the recipe has the commands to stop and start it.
    async fn helix_runs(&mut self) -> Result<bool, String>;
    /// Stops HelixScreen by the recipe's own command and waits until it is gone.
    async fn stop_helix(&mut self) -> Result<(), String>;
    /// Starts HelixScreen again. False when it was told to start and is not seen running.
    async fn start_helix(&mut self) -> Result<bool, String>;
}

/// Free space in a folder on this computer.
pub fn host_free(disk: &dyn HostDisk, dir: &Path) -> std::io::Result<u64> {
    let mut at = dir;
    loop {
        if at.exists() {
            return disk.free_bytes(at);
        }
        match at.parent() {
            Some(p) => at = p,
            None => return disk.free_bytes(dir),
        }
    }
}

/// What writing `bytes` to one filesystem needs free there: the bytes, a fifth more, and
/// `HEADROOM`. A backup kept on the printer (`Target::Printer`) leaves
/// `PRINTER_BACKUP_HEADROOM`; a backup on the computer and every restore pass `Target::Computer`.
pub fn space_need(bytes: u64, target: Target) -> u64 {
    let headroom = match target {
        Target::Printer => PRINTER_BACKUP_HEADROOM,
        Target::Computer => HEADROOM,
    };
    bytes + bytes.div_ceil(5) + headroom
}

/// `n` bytes as a person reads them, in powers of 1000 like file managers show.
pub fn human_bytes(n: u64) -> String {
    const UNITS: [(u64, &str); 3] = [(1_000_000_000, "GB"), (1_000_000, "MB"), (1_000, "KB")];
    for (size, unit) in UNITS {
        if n >= size {
            let v = n as f64 / size as f64;
            return if v < 10.0 {
                format!("{:.1} {unit}", (v * 10.0).floor() / 10.0)
            } else {
                format!("{} {unit}", v.floor() as u64)
            };
        }
    }
    if n == 1 {
        "1 byte".into()
    } else {
        format!("{n} bytes")
    }
}

/// The refusal for a copy that does not fit: the numbers, never only "not enough space".
pub fn short_text(what: &str, need: u64, place: &str, free: u64) -> String {
    format!(
        "This {what} needs {}; {place} has {} free",
        human_bytes(need),
        human_bytes(free)
    )
}

/// One part of the printer as it stands now.
#[derive(Debug, Clone)]
pub struct PartSurvey {
    pub part: Part,
    pub dir: String,
    pub files: Vec<FileEntry>,
}

impl PartSurvey {
    pub fn bytes(&self) -> u64 {
        self.files.iter().map(|f| f.size).sum()
    }
}

/// What a backup of this printer would hold.
#[derive(Debug, Clone)]
pub struct Survey {
    pub parts: Vec<PartSurvey>,
    pub moonraker_version: Option<String>,
}

impl Survey {
    pub fn bytes(&self, scope: Scope) -> u64 {
        self.parts
            .iter()
            .filter(|p| scope.keeps(p.part))
            .map(PartSurvey::bytes)
            .sum()
    }

    /// The parts `scope` leaves out, with their sizes.
    pub fn left_out(&self, scope: Scope) -> Vec<PartSize> {
        self.parts
            .iter()
            .filter(|p| !scope.keeps(p.part))
            .map(PartSize::of)
            .collect()
    }

    pub fn sizes(&self) -> Vec<PartSize> {
        self.parts.iter().map(PartSize::of).collect()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PartSize {
    pub part: Part,
    pub files: u64,
    pub bytes: u64,
}

impl PartSize {
    fn of(p: &PartSurvey) -> PartSize {
        PartSize {
            part: p.part,
            files: p.files.len() as u64,
            bytes: p.bytes(),
        }
    }
}

/// Why a backup of an empty database folder is refused: it would hold none of the history.
fn empty_db(dir: &str) -> String {
    format!(
        "Moonraker's database folder {dir} holds no files, so the print history and settings \
         cannot be backed up"
    )
}

/// Software a reinstall puts back that sits in the printer's config folder: a mod's own tree,
/// HelixScreen's program. A backup's config part leaves `paths` out, all but the user's files
/// inside them named in `keep`. Paths are relative to the config folder.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ConfigLeaveOut {
    pub paths: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub keep: Vec<String>,
}

impl ConfigLeaveOut {
    pub fn leaves_out(&self, path: &str) -> bool {
        left_out_of(&self.paths, &self.keep, path)
    }
}

/// `path` is within one of `paths` and not within one of `keep`.
fn left_out_of(paths: &[String], keep: &[String], path: &str) -> bool {
    let one_of = |list: &[String]| list.iter().any(|p| within(p, path));
    one_of(paths) && !one_of(keep)
}

/// Lists every part the recipe names. The gcodes listing leaves out `printer_dir`, where
/// backups kept on the printer live, and the config listing what `leave_out` names.
pub async fn survey(
    fs: &mut dyn PrinterFs,
    parts: &[Part],
    printer_dir: Option<&str>,
    leave_out: Option<&ConfigLeaveOut>,
) -> Result<Survey, String> {
    let mut out = Vec::new();
    let mut ordered = parts.to_vec();
    ordered.sort();
    ordered.dedup();
    for part in ordered {
        let dir = fs.part_dir(part).await?;
        let skip = (part == Part::Gcodes).then_some(printer_dir).flatten();
        let mut files = fs.list(part, &dir, skip).await?;
        if part == Part::Config {
            let live_db = fs.database_under(&dir).await?;
            files.retain(|f| !is_database_file(&f.path, live_db.as_deref()));
            if let Some(l) = leave_out {
                files.retain(|f| !l.leaves_out(&f.path));
            }
        }
        // A database kept aside by an earlier restore is not part of the printer's state.
        files.retain(|f| part != Part::Database || !f.path.contains(BEFORE_RESTORE));
        if part == Part::Database && files.is_empty() {
            return Err(empty_db(&dir));
        }
        files.sort_by(|a, b| a.path.cmp(&b.path));
        out.push(PartSurvey { part, dir, files });
    }
    Ok(Survey {
        parts: out,
        moonraker_version: fs.moonraker_version().await,
    })
}

/// The database's on-disk format, told from the files in its folder.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DbFormat {
    /// Moonraker 0.9 and later: `moonraker-sql.db`.
    Sqlite,
    /// Older Moonraker, kept by some vendors: `data.mdb`.
    Lmdb,
}

impl DbFormat {
    /// The format's name as people meet it.
    pub fn label(self) -> &'static str {
        match self {
            DbFormat::Sqlite => "SQLite (moonraker-sql.db)",
            DbFormat::Lmdb => "LMDB (data.mdb)",
        }
    }

    pub fn of(files: &[FileEntry]) -> Option<DbFormat> {
        let has = |n: &str| files.iter().any(|f| f.path == n);
        if has("moonraker-sql.db") {
            Some(DbFormat::Sqlite)
        } else if has("data.mdb") {
            Some(DbFormat::Lmdb)
        } else {
            None
        }
    }
}

/// One file a backup holds.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileRecord {
    pub part: Part,
    /// Relative to the part's folder, `/`-separated.
    pub path: String,
    pub size: u64,
    pub sha256: String,
    pub modified: u64,
}

/// `backup.json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BackupRecord {
    pub format: u32,
    pub printer_id: String,
    pub printer_name: String,
    pub address: String,
    #[serde(default)]
    pub host_name: Option<String>,
    #[serde(default)]
    pub moonraker_version: Option<String>,
    pub created_unix: u64,
    pub parts: Vec<Part>,
    /// Parts the user chose to leave out, with their size then.
    #[serde(default)]
    pub left_out: Vec<PartSize>,
    /// The folder each part came from on the printer.
    pub roots: BTreeMap<Part, String>,
    #[serde(default)]
    pub db_format: Option<DbFormat>,
    /// The firmware the printer ran, for a printer HelixScreen installs on more than one;
    /// `None` when the recipe named none.
    #[serde(default)]
    pub firmware: Option<String>,
    pub files: Vec<FileRecord>,
    /// Set only once every file is copied and checked.
    pub complete: bool,
}

impl BackupRecord {
    pub fn bytes(&self) -> u64 {
        self.files.iter().map(|f| f.size).sum()
    }
}

/// Who the backup is of, for its record.
#[derive(Debug, Clone)]
pub struct Origin {
    pub printer_id: String,
    pub printer_name: String,
    pub address: String,
    pub host_name: Option<String>,
    /// The firmware the printer runs (`BackupRecord::firmware`).
    pub firmware: Option<String>,
}

/// `YYYYMMDDTHHMMSSZ` for a Unix time.
pub fn utc_stamp(unix: u64) -> String {
    let days = (unix / 86_400) as i64;
    let secs = unix % 86_400;
    // Days since 1970-01-01 to a civil date (Howard Hinnant's algorithm).
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    format!(
        "{y:04}{m:02}{d:02}T{:02}{:02}{:02}Z",
        secs / 3600,
        secs / 60 % 60,
        secs % 60
    )
}

/// The Unix time of a `YYYYMMDDTHHMMSSZ` stamp (`utc_stamp`).
fn unix_of_stamp(s: &str) -> Option<u64> {
    let b = s.as_bytes();
    if b.len() != 16 || b[8] != b'T' || b[15] != b'Z' {
        return None;
    }
    let num = |r: std::ops::Range<usize>| -> Option<i64> {
        let t = s.get(r)?;
        t.bytes()
            .all(|c| c.is_ascii_digit())
            .then(|| t.parse().ok())?
    };
    let (y, m, d) = (num(0..4)?, num(4..6)?, num(6..8)?);
    let secs = num(9..11)? * 3600 + num(11..13)? * 60 + num(13..15)?;
    // A civil date to days since 1970-01-01 (Howard Hinnant's algorithm).
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146_097 + doe - 719_468;
    u64::try_from(days * 86_400 + secs).ok()
}

/// `s` with every character but letters, digits, `-` and `_` made `_`, safe in a file name on
/// any filesystem.
fn name_safe(s: &str) -> String {
    s.chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '_'
            }
        })
        .collect()
}

/// A backup folder's name: the printer id, made safe for any filesystem, and the time.
pub fn backup_name(printer_id: &str, unix: u64) -> String {
    format!("{}-{}", name_safe(printer_id), utc_stamp(unix))
}

/// Whether the folder `name` is the one this backup was written to: the name `backup_name`
/// gives for the record's own printer and creation time. A folder that merely holds a copy of
/// a record is not that backup.
pub fn is_folder_of(name: &str, record: &BackupRecord) -> bool {
    name == backup_name(&record.printer_id, record.created_unix)
}

/// The name a backup is built under: its own name and the run building it, so a sweep can
/// tell a run's own unfinished backup from one an earlier run left.
fn partial_name(name: &str, run_id: &str) -> String {
    format!("{name}-{}{PARTIAL_SUFFIX}", name_safe(run_id))
}

/// An unfinished backup older than this, and not the sweeping run's own, was left by a backup
/// that stopped.
pub const PARTIAL_MAX_AGE_SECS: u64 = 24 * 60 * 60;

/// A relative path from a backup that stays inside its part's folder: no `..`, no `.`, not
/// absolute, no empty component.
pub fn safe_relative(path: &str) -> bool {
    !path.is_empty()
        && !path.starts_with('/')
        && !path.contains('\\')
        && !path.contains('\0')
        && path
            .split('/')
            .all(|c| !c.is_empty() && c != "." && c != "..")
}

fn join(dir: &str, rel: &str) -> String {
    format!("{}/{rel}", dir.trim_end_matches('/'))
}

fn parent(path: &str) -> &str {
    match path.rfind('/') {
        Some(0) => "/",
        Some(i) => &path[..i],
        None => ".",
    }
}

/// `path` relative to the folder `dir` above it; `None` when it is not below it.
pub fn relative_to(dir: &str, path: &str) -> Option<String> {
    let rel = path
        .trim_end_matches('/')
        .strip_prefix(dir.trim_end_matches('/'))?
        .strip_prefix('/')?;
    safe_relative(rel).then(|| rel.to_string())
}

/// The files Moonraker keeps a database in; journals and copies an earlier restore kept add a
/// suffix to one of these names.
const DB_FILES: [&str; 3] = ["moonraker-sql.db", "data.mdb", "lock.mdb"];

/// A file of the config folder that belongs to Moonraker's database, not to the config: it is
/// below `live_db`, the folder the database is in now, or it is named like a database file. The
/// config part never holds or writes one, as Moonraker has the database open while the config
/// is copied.
fn is_database_file(path: &str, live_db: Option<&str>) -> bool {
    let name = path.rsplit('/').next().unwrap_or(path);
    live_db.is_some_and(|d| within(d, path)) || DB_FILES.iter().any(|n| name.starts_with(n))
}

/// A log the printer writes, which a restore never puts back over the printer's own: in the
/// config, anything in a `log` or `logs` folder; in any part, `*.log` files with their
/// rotations (`init.log.3`, `klippy.log.2026-12-15`, `x.log.1.gz`). A print file in a folder
/// named `logs` is the user's own.
pub fn is_log(part: Part, path: &str) -> bool {
    let mut parts = path.split('/').rev();
    let name = parts.next().unwrap_or(path);
    if part != Part::Gcodes && parts.any(|d| d == "log" || d == "logs") {
        return true;
    }
    let rotation = |seg: &str| {
        let numbered =
            |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit() || b == b'-');
        numbered(seg) || matches!(seg, "gz" | "bz2" | "xz" | "zst" | "zip")
    };
    let segments: Vec<&str> = name.split('.').collect();
    segments.iter().enumerate().skip(1).any(|(i, seg)| {
        *seg == "log"
            && segments[i + 1..].iter().all(|s| rotation(s))
            && !segments[..i].join(".").is_empty()
    })
}

fn within(root: &str, path: &str) -> bool {
    let root = root.trim_end_matches('/');
    root.is_empty() || path == root || path.starts_with(&format!("{root}/"))
}

/// Lowercase hex sha256 of a local file.
pub fn sha256_file(path: &Path) -> std::io::Result<String> {
    use std::io::Read;
    let mut f = std::fs::File::open(path)?;
    let mut h = Sha256::new();
    let mut buf = vec![0u8; 1 << 16];
    loop {
        let n = f.read(&mut buf)?;
        if n == 0 {
            break;
        }
        h.update(&buf[..n]);
    }
    Ok(h.finalize().iter().map(|b| format!("{b:02x}")).collect())
}

fn sha256_bytes(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// The name of the backup folder `path`, which must sit directly inside `dir`, the folder the
/// recipe keeps backups in on the printer: one plain folder name, neither hidden nor an
/// unfinished `.partial`. Anything else is refused, so a removal never reaches past `dir`.
pub fn backup_folder_in(dir: &str, path: &str) -> Result<String, String> {
    let refuse = |why: &str| Err(format!("{path:?} is not a backup in {dir:?}: {why}"));
    let dir = dir.trim_end_matches('/');
    if !dir.strip_prefix('/').is_some_and(safe_relative) {
        return refuse("the backup folder is not a plain absolute path");
    }
    let Some(name) = path.strip_prefix(dir).and_then(|r| r.strip_prefix('/')) else {
        return refuse("it is not inside it");
    };
    if !safe_relative(name) || name.contains('/') || name.contains('\n') {
        return refuse("it is not one folder name");
    }
    if !finished(name) {
        return refuse("it is hidden or unfinished");
    }
    Ok(name.to_string())
}

/// Where a backup is written or read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Place {
    /// A folder on this computer.
    Host(PathBuf),
    /// A folder on the printer.
    Printer(String),
}

impl Place {
    pub fn describe(&self) -> String {
        match self {
            Place::Host(p) => p.display().to_string(),
            Place::Printer(p) => format!("{p} on the printer"),
        }
    }

    fn file(&self, part: Part, rel: &str) -> Place {
        match self {
            Place::Host(p) => Place::Host(p.join(part.dir_name()).join(rel)),
            Place::Printer(p) => Place::Printer(join(&join(p, part.dir_name()), rel)),
        }
    }
}

struct Item {
    part: Part,
    src: String,
    rel: String,
    modified: u64,
    size: u64,
}

/// A backup being written, one batch of files per `tick`.
pub struct BackupJob {
    /// Where the finished backup will be.
    pub dest: Place,
    partial: Place,
    items: Vec<Item>,
    next: usize,
    pub bytes_done: u64,
    pub bytes_total: u64,
    record: BackupRecord,
    left_partial: bool,
    moonraker: Hold,
}

/// Shown when HelixScreen was started and is not seen running.
pub const HELIX_NOT_BACK: &str =
    "HelixScreen has not come back on yet. If the screen stays dark, restart the printer";

/// Where a job stands with Moonraker. A job says it is about to stop Moonraker one tick before
/// it does, so the run saves that before the stop runs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
enum Hold {
    #[default]
    Running,
    Stopping,
    Stopped,
}

impl Hold {
    fn held(self) -> bool {
        self != Hold::Running
    }
}

/// Stops Moonraker for `hold`: the first call only announces it (`Ok(false)`, report and come
/// back), the second stops it (`Ok(true)`).
async fn stop_moonraker(fs: &mut dyn PrinterFs, hold: &mut Hold) -> Result<bool, String> {
    match *hold {
        Hold::Stopped => Ok(true),
        Hold::Running => {
            *hold = Hold::Stopping;
            Ok(false)
        }
        Hold::Stopping => {
            let not_stopped = |e| format!("Moonraker could not be stopped: {e}");
            if let Err(e) = fs.may_stop_moonraker().await {
                *hold = Hold::Running;
                return Err(not_stopped(e));
            }
            // From here the stop may take effect even when it reports an error.
            *hold = Hold::Stopped;
            fs.moonraker(false).await.map_err(not_stopped)?;
            Ok(true)
        }
    }
}

/// After an error: Moonraker started again if the job held it. A start that fails leaves the
/// job holding it, so the run keeps its marker and starts it later.
async fn release_after_error(fs: &mut dyn PrinterFs, hold: &mut Hold, e: String) -> String {
    match *hold {
        Hold::Running | Hold::Stopping => e,
        Hold::Stopped => match fs.moonraker(true).await {
            Ok(()) => {
                *hold = Hold::Running;
                e
            }
            Err(again) => format!("{e}; Moonraker could not be started again either: {again}"),
        },
    }
}

/// What a `tick` got to.
#[derive(Debug)]
pub enum Tick {
    Working { fraction: f32, detail: String },
    Done(Box<BackupRecord>),
}

impl BackupJob {
    /// A backup of what `survey` lists, kept to `scope`, into a new folder in `into`. The
    /// database goes first, so Moonraker is stopped for as short a time as possible.
    pub fn new(
        survey: &Survey,
        scope: Scope,
        into: Place,
        origin: &Origin,
        run_id: &str,
        now_unix: u64,
    ) -> BackupJob {
        let name = backup_name(&origin.printer_id, now_unix);
        let building = partial_name(&name, run_id);
        let (dest, partial) = match &into {
            Place::Host(d) => (Place::Host(d.join(&name)), Place::Host(d.join(&building))),
            Place::Printer(d) => (
                Place::Printer(join(d, &name)),
                Place::Printer(join(d, &building)),
            ),
        };
        let kept: Vec<&PartSurvey> = survey
            .parts
            .iter()
            .filter(|p| scope.keeps(p.part))
            .collect();
        let items: Vec<Item> = kept
            .iter()
            .flat_map(|p| {
                p.files.iter().map(|f| Item {
                    part: p.part,
                    src: join(&p.dir, &f.path),
                    rel: f.path.clone(),
                    modified: f.modified,
                    size: f.size,
                })
            })
            .collect();
        let db_files = kept
            .iter()
            .find(|p| p.part == Part::Database)
            .map(|p| p.files.as_slice())
            .unwrap_or_default();
        let record = BackupRecord {
            format: FORMAT,
            printer_id: origin.printer_id.clone(),
            printer_name: origin.printer_name.clone(),
            address: origin.address.clone(),
            host_name: origin.host_name.clone(),
            firmware: origin.firmware.clone(),
            moonraker_version: survey.moonraker_version.clone(),
            created_unix: now_unix,
            parts: kept.iter().map(|p| p.part).collect(),
            left_out: survey.left_out(scope),
            roots: kept.iter().map(|p| (p.part, p.dir.clone())).collect(),
            db_format: DbFormat::of(db_files),
            files: Vec::new(),
            complete: false,
        };
        BackupJob {
            dest,
            partial,
            bytes_total: survey.bytes(scope),
            items,
            next: 0,
            bytes_done: 0,
            record,
            left_partial: false,
            moonraker: Hold::Running,
        }
    }

    /// An unfinished copy could not be removed from the printer.
    pub fn left_partial(&self) -> bool {
        self.left_partial
    }

    /// Moonraker is stopped for this backup, or about to be.
    pub fn holds_moonraker(&self) -> bool {
        self.moonraker.held()
    }

    /// How far the copy has got: bytes, or files when the files hold none.
    pub fn amount(&self) -> crate::busy::Amount {
        if self.bytes_total == 0 {
            return crate::busy::Amount {
                done: self.next as u64,
                total: self.items.len() as u64,
                unit: crate::busy::Unit::Files,
            };
        }
        crate::busy::Amount::bytes(self.bytes_done, self.bytes_total)
    }

    fn fraction(&self) -> f32 {
        if self.bytes_total == 0 {
            return self.next as f32 / self.items.len().max(1) as f32;
        }
        (self.bytes_done as f32 / self.bytes_total as f32).min(1.0)
    }

    /// Copies files until `TICK_BYTES` or `TICK_FILES` have moved, then reports; the last
    /// call writes `backup.json` and gives the folder its final name. An error leaves the
    /// folder under its `.partial` name and Moonraker running.
    pub async fn tick(&mut self, fs: &mut dyn PrinterFs) -> Result<Tick, String> {
        match self.tick_inner(fs).await {
            Ok(t) => Ok(t),
            Err(e) => {
                let mut e = release_after_error(fs, &mut self.moonraker, e).await;
                if let Place::Printer(p) = &self.partial {
                    if let Err(left) = fs.remove_partial(p).await {
                        self.left_partial = true;
                        e = format!("{e}; the unfinished copy {p} is left on the printer: {left}");
                    }
                }
                Err(e)
            }
        }
    }

    async fn tick_inner(&mut self, fs: &mut dyn PrinterFs) -> Result<Tick, String> {
        let mut moved = 0u64;
        let mut files = 0usize;
        if let Place::Host(p) = &self.partial {
            std::fs::create_dir_all(p).map_err(|e| format!("{}: {e}", p.display()))?;
        }
        while self.next < self.items.len() && moved < TICK_BYTES && files < TICK_FILES {
            let part = self.items[self.next].part;
            if part == Part::Database && self.moonraker != Hold::Stopped {
                if !stop_moonraker(fs, &mut self.moonraker).await? {
                    return Ok(self.working());
                }
                self.relist_db(fs).await?;
            }
            let rec = self.copy_one(fs).await?;
            moved += rec.size;
            files += 1;
            self.bytes_done += rec.size;
            self.record.files.push(rec);
            self.next += 1;
            let db_done = self
                .items
                .get(self.next)
                .is_none_or(|i| i.part != Part::Database);
            if self.moonraker == Hold::Stopped && db_done {
                fs.moonraker(true)
                    .await
                    .map_err(|e| format!("Moonraker did not start again: {e}"))?;
                self.moonraker = Hold::Running;
            }
        }
        if self.next < self.items.len() {
            return Ok(self.working());
        }
        self.finish(fs).await?;
        Ok(Tick::Done(Box::new(self.record.clone())))
    }

    /// Lists the database folder again once Moonraker has stopped: a journal it removed on
    /// the way down is no longer copied, and one it left is. The database files still to copy
    /// are replaced by what the folder holds now.
    async fn relist_db(&mut self, fs: &mut dyn PrinterFs) -> Result<(), String> {
        let Some(dir) = self.record.roots.get(&Part::Database).cloned() else {
            return Ok(());
        };
        let mut now = fs.list(Part::Database, &dir, None).await?;
        now.retain(|f| !f.path.contains(BEFORE_RESTORE));
        if now.is_empty() {
            return Err(empty_db(&dir));
        }
        now.sort_by(|a, b| a.path.cmp(&b.path));
        let end = self.items[self.next..]
            .iter()
            .position(|i| i.part != Part::Database)
            .map_or(self.items.len(), |n| self.next + n);
        let old: u64 = self.items[self.next..end].iter().map(|i| i.size).sum();
        let fresh: Vec<Item> = now
            .iter()
            .map(|f| Item {
                part: Part::Database,
                src: join(&dir, &f.path),
                rel: f.path.clone(),
                modified: f.modified,
                size: f.size,
            })
            .collect();
        self.bytes_total = self.bytes_total - old + fresh.iter().map(|i| i.size).sum::<u64>();
        self.record.db_format = DbFormat::of(&now);
        self.items.splice(self.next..end, fresh);
        Ok(())
    }

    fn working(&self) -> Tick {
        let label = self
            .items
            .get(self.next)
            .map_or("", |item| item.part.label());
        Tick::Working {
            fraction: self.fraction(),
            detail: format!(
                "{} of {} ({label})",
                human_bytes(self.bytes_done),
                human_bytes(self.bytes_total),
            ),
        }
    }

    async fn copy_one(&mut self, fs: &mut dyn PrinterFs) -> Result<FileRecord, String> {
        let item = &self.items[self.next];
        let to = self.partial.file(item.part, &item.rel);
        let (size, sha) = match &to {
            Place::Host(local) => {
                if let Some(dir) = local.parent() {
                    std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
                }
                let size = fs
                    .read_to(&item.src, local)
                    .await
                    .map_err(|e| format!("could not copy {}: {e}", item.src))?;
                let sha = sha256_file(local).map_err(|e| format!("{}: {e}", local.display()))?;
                if let Some(theirs) = fs.sha256(&item.src).await? {
                    if theirs != sha {
                        return Err(format!(
                            "{} changed or was damaged while it was copied: its sha256 on the \
                             printer is {theirs}, the copy's is {sha}",
                            item.src
                        ));
                    }
                }
                (size, sha)
            }
            Place::Printer(path) => {
                fs.copy(&item.src, path)
                    .await
                    .map_err(|e| format!("could not copy {}: {e}", item.src))?;
                let a = fs.sha256(&item.src).await?;
                let b = fs.sha256(path).await?;
                let size = fs
                    .stat(path)
                    .await?
                    .map(|f| f.size)
                    .ok_or_else(|| format!("{path} is missing right after it was copied"))?;
                match (a, b) {
                    (Some(a), Some(b)) if a == b => (size, a),
                    (Some(a), Some(b)) => {
                        return Err(format!(
                            "the copy of {} does not match it: sha256 {a} against {b}",
                            item.src
                        ))
                    }
                    _ => {
                        return Err(
                            "the printer cannot compute a sha256, so a copy on it cannot be \
                             checked; keep the backup on this computer"
                                .into(),
                        )
                    }
                }
            }
        };
        Ok(FileRecord {
            part: item.part,
            path: item.rel.clone(),
            size,
            sha256: sha,
            modified: item.modified,
        })
    }

    async fn finish(&mut self, fs: &mut dyn PrinterFs) -> Result<(), String> {
        self.record.complete = true;
        let json = serde_json::to_vec_pretty(&self.record).map_err(|e| e.to_string())?;
        match (&self.partial, &self.dest) {
            (Place::Host(partial), Place::Host(dest)) => {
                std::fs::write(partial.join(RECORD_NAME), &json)
                    .map_err(|e| format!("{}: {e}", partial.display()))?;
                std::fs::rename(partial, dest).map_err(|e| format!("{}: {e}", dest.display()))
            }
            (Place::Printer(partial), Place::Printer(dest)) => {
                let tmp = tempfile_path();
                std::fs::write(&tmp, &json).map_err(|e| e.to_string())?;
                let wrote = fs.write_from(&tmp, &join(partial, RECORD_NAME), None).await;
                let _ = std::fs::remove_file(&tmp);
                wrote?;
                fs.rename(partial, dest).await
            }
            _ => Err("a backup changed places while it was written".into()),
        }
    }

    /// The unfinished folder, when it is on the printer.
    pub fn partial_on_printer(&self) -> Option<&str> {
        match &self.partial {
            Place::Printer(p) => Some(p),
            Place::Host(_) => None,
        }
    }

    /// Removes the unfinished folder on this computer. One on the printer is removed by a
    /// failing `tick`, by `steps::backup_stopped`, or by `sweep_partials` at the next backup.
    pub fn discard(&self) {
        if let Place::Host(p) = &self.partial {
            let _ = std::fs::remove_dir_all(p);
        }
    }
}

fn tempfile_path() -> PathBuf {
    use std::sync::atomic::{AtomicU64, Ordering};
    static SEQ: AtomicU64 = AtomicU64::new(0);
    std::env::temp_dir().join(format!(
        "helix-installer-backup-{}-{}.json",
        std::process::id(),
        SEQ.fetch_add(1, Ordering::Relaxed)
    ))
}

/// Removes the unfinished backup folders (`.partial`) backups that stopped part-way left in
/// `dir` on the printer; returns how many went. Only folders started over a day before
/// `now_unix` go, never one of the run `run_id`; a folder that cannot be listed, dated or
/// removed stays.
pub async fn sweep_partials(
    fs: &mut dyn PrinterFs,
    dir: &str,
    run_id: &str,
    now_unix: u64,
) -> usize {
    let Ok(names) = fs.list_dirs(dir).await else {
        return 0;
    };
    let own = format!("-{}{PARTIAL_SUFFIX}", name_safe(run_id));
    let stale = |name: &str| {
        let Some(stem) = name.strip_suffix(PARTIAL_SUFFIX) else {
            return false;
        };
        let started = stem.split('-').find_map(unix_of_stamp);
        !name.ends_with(&own)
            && started.is_some_and(|t| now_unix.saturating_sub(t) > PARTIAL_MAX_AGE_SECS)
    };
    let mut removed = 0;
    for name in names.iter().filter(|n| stale(n)) {
        if fs.remove_partial(&join(dir, name)).await.is_ok() {
            removed += 1;
        }
    }
    removed
}

/// A finished backup and where it is.
#[derive(Debug, Clone)]
pub struct Found {
    pub place: Place,
    pub record: BackupRecord,
}

fn finished(name: &str) -> bool {
    !name.ends_with(PARTIAL_SUFFIX) && !name.starts_with('.')
}

fn readable(record: BackupRecord, printer_id: &str) -> Option<BackupRecord> {
    (record.complete && record.format == FORMAT && record.printer_id == printer_id)
        .then_some(record)
}

/// The finished backups of `printer_id` in a folder on this computer, newest first.
pub fn host_backups(dir: &Path, printer_id: &str) -> Vec<Found> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut out: Vec<Found> = entries
        .filter_map(Result::ok)
        .filter(|e| e.file_name().to_str().is_some_and(finished))
        .filter_map(|e| {
            let bytes = std::fs::read(e.path().join(RECORD_NAME)).ok()?;
            let record = serde_json::from_slice(&bytes).ok()?;
            Some(Found {
                place: Place::Host(e.path()),
                record: readable(record, printer_id)?,
            })
        })
        .collect();
    out.sort_by_key(|f| std::cmp::Reverse(f.record.created_unix));
    out
}

/// The finished backups of `printer_id` kept on the printer in `dir`, newest first.
pub async fn printer_backups(fs: &mut dyn PrinterFs, dir: &str, printer_id: &str) -> Vec<Found> {
    let Ok(names) = fs.list_dirs(dir).await else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for name in names.into_iter().filter(|n| finished(n)) {
        let at = join(dir, &name);
        let tmp = tempfile_path();
        let read = fs.read_to(&join(&at, RECORD_NAME), &tmp).await;
        let bytes = std::fs::read(&tmp).ok();
        let _ = std::fs::remove_file(&tmp);
        let Some(record) = read
            .ok()
            .and(bytes)
            .and_then(|b| serde_json::from_slice::<BackupRecord>(&b).ok())
            .and_then(|r| readable(r, printer_id))
        else {
            continue;
        };
        out.push(Found {
            place: Place::Printer(at),
            record,
        });
    }
    out.sort_by_key(|f| std::cmp::Reverse(f.record.created_unix));
    out
}

/// One file a restore writes.
#[derive(Debug, Clone)]
pub struct Write {
    pub part: Part,
    pub from: Place,
    pub to: String,
    pub size: u64,
    pub sha256: String,
    /// What is written instead of the backup's copy at `from`; `size` and `sha256` are its own.
    pub content: Option<Vec<u8>>,
}

/// A same-name file on the printer that is newer than the backup's copy and differs from it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Conflict {
    pub path: String,
}

/// What a restore will do, checked before it does anything.
#[derive(Debug, Clone)]
pub struct RestorePlan {
    /// The backup being written back.
    pub from: Found,
    pub writes: Vec<Write>,
    pub conflicts: Vec<Conflict>,
    /// Database files there now and the names they are kept under.
    pub db_moves: Vec<(String, String)>,
    /// Parts of the backup that are not written back, each with why.
    pub left_out: Vec<String>,
    /// The backup holds log files, which are never written back: nothing is lost by it.
    pub logs_left: bool,
}

/// What a restore has to know about the printer beyond its files.
#[derive(Debug, Clone, Default)]
pub struct RestoreRules<'a> {
    /// The firmware the printer runs now, for a printer HelixScreen installs on more than one.
    pub firmware: Option<&'a str>,
    /// What HelixScreen leaves in this printer's config folder.
    pub helix: Option<&'a HelixFiles>,
    /// What the matching backup leaves out of the config part; a backup that still holds
    /// those files (one taken before it left them out) does not write them back.
    pub leave_out: Option<&'a ConfigLeaveOut>,
}

/// How a backup taken on one firmware fits a printer running another: each keeps its own
/// settings in the same config folder.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FirmwareFit {
    Same,
    /// The backup does not name its firmware, and the printer is one with several.
    Unnamed,
    Other,
}

pub fn firmware_fit(taken_on: Option<&str>, here: Option<&str>) -> FirmwareFit {
    match (taken_on, here) {
        (_, None) => FirmwareFit::Same,
        (None, Some(_)) => FirmwareFit::Unnamed,
        (Some(a), Some(b)) if a == b => FirmwareFit::Same,
        _ => FirmwareFit::Other,
    }
}

/// Every reason a restore of the file `to` (resolved to `real`) is refused, checked against the
/// printer as it is now.
fn check_target(
    part: Part,
    to: &str,
    real: &str,
    real_root: &str,
    mounts: &[String],
) -> Result<(), String> {
    if !within(real_root, real) || real == real_root.trim_end_matches('/') {
        return Err(format!(
            "{to} leads outside the printer's {} folder ({real_root}), so it is not written",
            part.label()
        ));
    }
    if mounts.iter().any(|m| m == to || m == real) {
        return Err(format!(
            "{to} is where a drive is mounted on the printer, so it is not written"
        ));
    }
    Ok(())
}

/// Checks a restore of `found` against the printer as it is now: every file lands inside the
/// folder its part lives in today and on no mount point, each filesystem has room, and
/// same-name files that are newer on the printer are listed for the user. `stamp` names the
/// kept database files when a `.before-restore` copy already exists.
pub async fn plan_restore(
    fs: &mut dyn PrinterFs,
    found: &Found,
    stamp: &str,
    rules: &RestoreRules<'_>,
) -> Result<RestorePlan, String> {
    let mut left_out = Vec::new();
    let mut parts = found.record.parts.clone();
    let taken_on = found.record.firmware.as_deref();
    let fit = firmware_fit(taken_on, rules.firmware);
    match fit {
        FirmwareFit::Same => {}
        FirmwareFit::Other => {
            return Err(format!(
                "it was taken while the printer ran {}, and it runs {} now; each keeps its own \
                 settings in the config",
                taken_on.unwrap_or_default(),
                rules.firmware.unwrap_or_default()
            ))
        }
        FirmwareFit::Unnamed => {
            parts.retain(|p| *p != Part::Config);
            if parts.is_empty() {
                return Err(
                    "it holds the printer config but not the name of the firmware it was taken \
                     on, and this printer can run more than one"
                        .into(),
                );
            }
            if parts.len() < found.record.parts.len() {
                left_out.push(
                    "The printer config was not written back: the backup does not name the \
                     firmware it was taken on"
                        .into(),
                );
            }
        }
    }
    if parts.contains(&Part::Database)
        && !found.record.files.iter().any(|f| f.part == Part::Database)
    {
        return Err(
            "the backup lists the database but holds none of its files, so writing it back \
             would leave Moonraker with an empty database"
                .into(),
        );
    }
    let mounts = fs.mounts().await?;
    let mut roots = BTreeMap::new();
    for part in &parts {
        let dir = fs.part_dir(*part).await?;
        if dir.trim_end_matches('/').is_empty() {
            return Err(format!(
                "the printer's {} folder is the filesystem root",
                part.label()
            ));
        }
        let real = fs.resolve(&dir).await?;
        roots.insert(*part, (dir, real));
    }
    let mut installed = false;
    if let Some(helix) = rules.helix.filter(|_| roots.contains_key(&Part::Config)) {
        for p in &helix.installed {
            installed |= fs.stat(p).await?.is_some();
        }
    }
    let live_db = match roots.get(&Part::Config) {
        Some((dir, _)) => fs.database_under(dir).await?,
        None => None,
    };
    let mut files: Vec<&FileRecord> = found
        .record
        .files
        .iter()
        .filter(|f| parts.contains(&f.part) || !found.record.parts.contains(&f.part))
        .filter(|f| {
            f.part != Part::Config
                || !(is_database_file(&f.path, live_db.as_deref())
                    || rules.leave_out.is_some_and(|l| l.leaves_out(&f.path))
                    || rules
                        .helix
                        .is_some_and(|h| h.leaves_out(&f.path, installed)))
        })
        .collect();
    let with_logs = files.len();
    files.retain(|f| f.part == Part::Database || !is_log(f.part, &f.path));
    let logs_left = files.len() < with_logs;
    let mut targets = Vec::with_capacity(files.len());
    for f in &files {
        let (root, _) = roots
            .get(&f.part)
            .ok_or_else(|| format!("the backup holds {} it does not list", f.part.label()))?;
        if !safe_relative(&f.path) || f.path.contains('\n') {
            return Err(format!(
                "the backup names a file outside its {} folder: {:?}",
                f.part.label(),
                f.path
            ));
        }
        targets.push(join(root, &f.path));
    }
    let inspected = fs.inspect(&targets).await?;
    if inspected.len() != targets.len() {
        return Err("the printer did not answer for every file of the backup".into());
    }
    let mut writes = Vec::new();
    let mut conflicts = Vec::new();
    for ((f, to), (real, there)) in files.into_iter().zip(targets).zip(inspected) {
        let (_, real_root) = &roots[&f.part];
        check_target(f.part, &to, &real, real_root, &mounts)?;
        if f.part != Part::Database {
            // Same size and modification time as the backup's copy: the file is as it was
            // backed up and is left alone, which also spares files the login cannot write
            // (a root-owned MCU_ID.cfg on a QIDI).
            if there
                .as_ref()
                .is_some_and(|now| now.size == f.size && now.modified == f.modified)
            {
                continue;
            }
            if let Some(now) = there {
                // Only a newer file is hashed: an older one is replaced whatever it holds.
                let newer = now.modified > f.modified;
                if newer
                    && (now.size != f.size
                        || fs.sha256(&to).await?.is_none_or(|sha| sha != f.sha256))
                {
                    conflicts.push(Conflict { path: to.clone() });
                }
            }
        }
        writes.push(Write {
            part: f.part,
            from: found.place.file(f.part, &f.path),
            to,
            size: f.size,
            sha256: f.sha256.clone(),
            content: None,
        });
    }
    if let (Some(_), false, Some((root, _))) = (rules.helix, installed, roots.get(&Part::Config)) {
        if helix::drop_updater(fs, found, root, &mut writes).await? {
            left_out.push(
                "HelixScreen's entry in the Moonraker config was not written back: HelixScreen is \
                 not installed"
                    .into(),
            );
        }
    }
    if let (Some(screen), Some((root, _))) = (
        rules.helix.and_then(|h| h.screen.as_ref()),
        roots.get(&Part::Config),
    ) {
        let missing_helix = !installed && helix::shows_helix(fs, screen, found).await?;
        if helix::keep_screen(fs, screen, root, missing_helix, &mut writes).await? {
            left_out.push(
                "The printer keeps the screen it has now, which is not the one in the backup"
                    .into(),
            );
        }
    }

    // Every file in the database folder is kept aside, not only those the backup holds: a
    // journal (`-wal`, `-shm`) left beside a restored database would be replayed into it.
    // Copies an earlier restore kept stay where they are.
    let mut db_moves = Vec::new();
    if let Some((dir, _)) = roots.get(&Part::Database) {
        let there = fs.list(Part::Database, dir, None).await?;
        let kept: Vec<FileEntry> = there
            .iter()
            .filter(|f| !f.path.contains(BEFORE_RESTORE))
            .cloned()
            .collect();
        let formats = (found.record.db_format, DbFormat::of(&kept));
        if fit == FirmwareFit::Unnamed && (formats.0.is_none() || formats.1.is_none()) {
            return Err(
                "it does not name the firmware it was taken on, and the format of the database \
                 in it or on the printer is unknown, so it might not be readable here"
                    .into(),
            );
        }
        if let (Some(theirs), Some(ours)) = formats {
            if theirs != ours {
                return Err(format!(
                    "the backup's database is in {} format, and this printer's Moonraker keeps \
                     its database in {} format, so it would not read it",
                    theirs.label(),
                    ours.label()
                ));
            }
        }
        for now in there {
            if now.path.contains(BEFORE_RESTORE) {
                continue;
            }
            let from = join(dir, &now.path);
            let plain = format!("{from}{BEFORE_RESTORE}");
            let keep = if fs.stat(&plain).await?.is_some() {
                format!("{plain}-{stamp}")
            } else {
                plain
            };
            db_moves.push((from, keep));
        }
    }

    // Each filesystem needs room for what is written to it.
    let mut by_fs: BTreeMap<String, (u64, u64)> = BTreeMap::new();
    let mut by_dir: BTreeMap<&str, FreeSpace> = BTreeMap::new();
    for w in &writes {
        let dir = parent(&w.to);
        if !by_dir.contains_key(dir) {
            by_dir.insert(dir, fs.free(dir).await?);
        }
        let space = &by_dir[dir];
        let e = by_fs.entry(space.mount.clone()).or_insert((0, space.free));
        e.0 += w.size;
    }
    for (mount, (bytes, free)) in by_fs {
        let need = space_need(bytes, Target::Computer);
        if need > free {
            return Err(short_text(
                "restore",
                need,
                &format!("the printer's {mount}"),
                free,
            ));
        }
    }
    Ok(RestorePlan {
        from: found.clone(),
        writes,
        conflicts,
        db_moves,
        left_out,
        logs_left,
    })
}

/// How to put the printer's database folder back as a restore found it. Running it again
/// after it ran, or after the restore stopped anywhere before the database was finished, does
/// no harm.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DbUndo {
    /// The files the restore moves aside, and the names it keeps them under.
    pub moves: Vec<(String, String)>,
    /// Files the restore writes into the database folder under a name nothing was moved from.
    pub new_files: Vec<String>,
}

/// Puts the database folder back: removes what the restore wrote there and renames each file
/// it moved aside to its own name again. A move that never happened left its file in place.
pub async fn undo_db(fs: &mut dyn PrinterFs, undo: &DbUndo) -> Result<(), String> {
    for p in &undo.new_files {
        fs.remove_file(p).await?;
    }
    for (from, to) in &undo.moves {
        if fs.stat(to).await?.is_some() {
            fs.remove_file(from).await?;
            fs.rename(to, from).await?;
        }
    }
    Ok(())
}

/// HelixScreen during a restore: stopped before anything is written, so it cannot write what it
/// has in memory over the restored settings and database, and started at the end. As with
/// `Hold`, a job says it is about to stop it one tick before it does.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum HelixHold {
    Untouched,
    Stopping,
    Stopped,
    /// It was not running, or runs again: nothing to start.
    Released,
}

/// A restore being written, one batch of files per `tick`. The database goes first, with
/// Moonraker stopped only until it is written and checked; a restore that stops before then
/// puts the database back as it was before Moonraker starts again.
pub struct RestoreJob {
    plan: RestorePlan,
    /// Same-name files newer on the printer stay as they are.
    keep_newer: bool,
    moved_db: bool,
    /// Every database file is written and checked: there is nothing left to undo.
    db_done: bool,
    /// Database files written whose copy on the printer matched the backup's sha256.
    db_checked: usize,
    /// The database was put back as it was after the restore failed.
    rolled_back: bool,
    /// HelixScreen or Moonraker could not be stopped, so the restore ended before it changed
    /// anything.
    stop_failed: bool,
    /// HelixScreen, while the config is written.
    helix: HelixHold,
    next: usize,
    pub bytes_done: u64,
    pub bytes_total: u64,
    moonraker: Hold,
    pub written: u64,
    pub kept: u64,
}

impl RestoreJob {
    pub fn new(mut plan: RestorePlan, keep_newer: bool) -> RestoreJob {
        plan.writes.sort_by_key(|w| w.part != Part::Database);
        let bytes_total = plan.writes.iter().map(|w| w.size).sum();
        RestoreJob {
            plan,
            keep_newer,
            moved_db: false,
            db_done: false,
            db_checked: 0,
            rolled_back: false,
            stop_failed: false,
            helix: HelixHold::Untouched,
            next: 0,
            bytes_done: 0,
            bytes_total,
            moonraker: Hold::Running,
            written: 0,
            kept: 0,
        }
    }

    pub fn db_moves(&self) -> &[(String, String)] {
        &self.plan.db_moves
    }

    /// The backup this restore writes back.
    pub fn from(&self) -> &Found {
        &self.plan.from
    }

    /// Parts of the backup this restore leaves out, each with why.
    pub fn logs_left(&self) -> bool {
        self.plan.logs_left
    }

    pub fn left_out(&self) -> &[String] {
        &self.plan.left_out
    }

    /// Moonraker is stopped for this restore, or about to be.
    pub fn holds_moonraker(&self) -> bool {
        self.moonraker.held()
    }

    /// HelixScreen is stopped for this restore, or about to be.
    pub fn holds_helix(&self) -> bool {
        matches!(self.helix, HelixHold::Stopping | HelixHold::Stopped)
    }

    /// The restore touches the database: files to write there, or files there to keep aside.
    fn touches_db(&self) -> bool {
        !self.plan.db_moves.is_empty() || self.plan.writes.iter().any(|w| w.part == Part::Database)
    }

    /// How to put the database back, while the restore may have changed it and has not
    /// finished writing it.
    pub fn db_undo(&self) -> Option<DbUndo> {
        if self.db_done || self.rolled_back || self.stop_failed || !self.touches_db() {
            return None;
        }
        let moves = self.plan.db_moves.clone();
        let new_files = self
            .plan
            .writes
            .iter()
            .filter(|w| w.part == Part::Database && !moves.iter().any(|(from, _)| *from == w.to))
            .map(|w| w.to.clone())
            .collect();
        Some(DbUndo { moves, new_files })
    }

    /// The file that lends its owner and mode to `w`: a database file's own copy moved aside, or
    /// another of them for one the printer did not have.
    fn lends_owner(&self, w: &Write) -> Option<&str> {
        if w.part != Part::Database {
            return None;
        }
        let moves = &self.plan.db_moves;
        let own = moves.iter().find(|(from, _)| *from == w.to);
        own.or(moves.first()).map(|(_, to)| to.as_str())
    }

    /// The printer's database files are moved aside.
    pub fn moved_db(&self) -> bool {
        self.moved_db && !self.plan.db_moves.is_empty()
    }

    /// The whole database was written and read back as the backup holds it. A printer that
    /// cannot compute a sha256 never proves that.
    pub fn db_verified(&self) -> bool {
        let files = self
            .plan
            .writes
            .iter()
            .filter(|w| w.part == Part::Database)
            .count();
        files > 0 && self.db_checked == files
    }

    /// The restore failed before it changed anything: HelixScreen or Moonraker could not be
    /// stopped.
    pub fn stop_failed(&self) -> bool {
        self.stop_failed
    }

    /// The restore failed and the database is as it was before it.
    pub fn rolled_back(&self) -> bool {
        self.rolled_back
    }

    /// Writes files until `TICK_BYTES` or `TICK_FILES` have moved. An error before the
    /// database is finished puts it back first; then Moonraker starts again if the restore
    /// stopped it. A database that cannot be put back keeps Moonraker stopped.
    pub async fn tick(&mut self, fs: &mut dyn PrinterFs) -> Result<Option<(f32, String)>, String> {
        let e = match self.tick_inner(fs).await {
            Ok(t) => return Ok(t),
            Err(e) => e,
        };
        if self.moonraker == Hold::Stopped {
            if let Some(undo) = self.db_undo() {
                if let Err(u) = undo_db(fs, &undo).await {
                    return Err(format!(
                        "{e}; the database could not be put back as it was either ({u}), so \
                         Moonraker stays stopped"
                    ));
                }
                self.rolled_back = true;
            }
        }
        let e = release_after_error(fs, &mut self.moonraker, e).await;
        Err(match self.release_helix(fs).await {
            Ok(()) => e,
            Err(again) => format!("{e}; {again}"),
        })
    }

    async fn release_helix(&mut self, fs: &mut dyn PrinterFs) -> Result<(), String> {
        if self.helix == HelixHold::Stopped {
            let runs = fs
                .start_helix()
                .await
                .map_err(|e| format!("HelixScreen could not be started again: {e}"))?;
            self.helix = HelixHold::Released;
            if !runs {
                self.plan.left_out.push(HELIX_NOT_BACK.into());
            }
        }
        Ok(())
    }

    /// How far the restore has got: bytes, or files when the files hold none.
    pub fn amount(&self) -> crate::busy::Amount {
        if self.bytes_total == 0 {
            return crate::busy::Amount {
                done: self.next as u64,
                total: self.plan.writes.len() as u64,
                unit: crate::busy::Unit::Files,
            };
        }
        crate::busy::Amount::bytes(self.bytes_done, self.bytes_total)
    }

    fn progress(&self) -> (f32, String) {
        let fraction = if self.bytes_total == 0 {
            self.next as f32 / self.plan.writes.len().max(1) as f32
        } else {
            self.bytes_done as f32 / self.bytes_total as f32
        };
        let detail = format!(
            "{} of {}",
            human_bytes(self.bytes_done),
            human_bytes(self.bytes_total)
        );
        (fraction.min(1.0), detail)
    }

    async fn tick_inner(
        &mut self,
        fs: &mut dyn PrinterFs,
    ) -> Result<Option<(f32, String)>, String> {
        match self.helix {
            HelixHold::Untouched if fs.helix_runs().await? => {
                self.helix = HelixHold::Stopping;
                return Ok(Some(self.progress()));
            }
            HelixHold::Untouched => self.helix = HelixHold::Released,
            HelixHold::Stopping => {
                // From here the stop may take effect even when it reports an error.
                self.helix = HelixHold::Stopped;
                if let Err(e) = fs.stop_helix().await {
                    self.stop_failed = true;
                    return Err(format!("HelixScreen could not be stopped: {e}"));
                }
            }
            HelixHold::Stopped | HelixHold::Released => {}
        }
        if !self.moved_db && self.touches_db() {
            let stopped = stop_moonraker(fs, &mut self.moonraker).await;
            self.stop_failed = stopped.is_err();
            if !stopped? {
                return Ok(Some(self.progress()));
            }
            for (from, to) in &self.plan.db_moves {
                fs.rename(from, to).await?;
            }
        }
        self.moved_db = true;
        self.db_done |= self
            .plan
            .writes
            .get(self.next)
            .is_none_or(|n| n.part != Part::Database);
        let mut moved = 0u64;
        let mut files = 0usize;
        while self.next < self.plan.writes.len() && moved < TICK_BYTES && files < TICK_FILES {
            let w = self.plan.writes[self.next].clone();
            if self.keep_newer && self.plan.conflicts.iter().any(|c| c.path == w.to) {
                self.kept += 1;
            } else {
                let checked = write_one(fs, &w, self.lends_owner(&w)).await?;
                self.db_checked += usize::from(checked && w.part == Part::Database);
                self.written += 1;
            }
            moved += w.size;
            files += 1;
            self.bytes_done += w.size;
            self.next += 1;
            let db_done = self
                .plan
                .writes
                .get(self.next)
                .is_none_or(|n| n.part != Part::Database);
            self.db_done |= db_done;
            if self.moonraker == Hold::Stopped && db_done {
                fs.moonraker(true).await.map_err(|e| {
                    format!("Moonraker did not start again after the database was written: {e}")
                })?;
                self.moonraker = Hold::Running;
            }
        }
        if self.moonraker == Hold::Stopped && self.next >= self.plan.writes.len() {
            fs.moonraker(true)
                .await
                .map_err(|e| format!("Moonraker did not start again after the restore: {e}"))?;
            self.moonraker = Hold::Running;
        }
        if self.next < self.plan.writes.len() {
            return Ok(Some(self.progress()));
        }
        self.release_helix(fs).await?;
        Ok(None)
    }
}

/// Writes one file of a restore and checks it against the backup's record. False when the
/// printer cannot compute a sha256, so the copy there is unchecked.
async fn write_one(fs: &mut dyn PrinterFs, w: &Write, like: Option<&str>) -> Result<bool, String> {
    match (&w.from, &w.content) {
        (_, Some(content)) => {
            let tmp = tempfile_path();
            std::fs::write(&tmp, content).map_err(|e| e.to_string())?;
            let wrote = fs.write_from(&tmp, &w.to, like).await;
            let _ = std::fs::remove_file(&tmp);
            wrote?;
        }
        (Place::Host(local), None) => {
            let sha = sha256_file(local).map_err(|e| format!("{}: {e}", local.display()))?;
            if sha != w.sha256 {
                return Err(format!(
                    "{} in the backup is damaged: its sha256 is {sha}, the backup recorded {}",
                    local.display(),
                    w.sha256
                ));
            }
            fs.write_from(local, &w.to, like).await?;
        }
        (Place::Printer(from), None) => {
            match fs.sha256(from).await? {
                Some(sha) if sha == w.sha256 => {}
                Some(sha) => {
                    return Err(format!(
                        "{from} in the backup is damaged: its sha256 is {sha}, the backup \
                         recorded {}",
                        w.sha256
                    ))
                }
                None => {
                    return Err(format!(
                        "the printer cannot compute a sha256, so {from} in the backup cannot be \
                         checked before it is written back"
                    ))
                }
            }
            fs.copy(from, &w.to).await?
        }
    }
    match fs.sha256(&w.to).await? {
        Some(sha) if sha != w.sha256 => Err(format!(
            "{} does not match the backup after it was written: sha256 {sha}, expected {}",
            w.to, w.sha256
        )),
        checked => Ok(checked.is_some()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_one_finished_folder_directly_inside_the_backup_folder_may_be_removed() {
        let dir = "/home/mks/printer_data/gcodes/.helix_backups";
        assert_eq!(
            backup_folder_in(dir, &format!("{dir}/q2-20261215T112958Z")),
            Ok("q2-20261215T112958Z".to_string())
        );
        assert_eq!(
            backup_folder_in(&format!("{dir}/"), &format!("{dir}/q2-1")),
            Ok("q2-1".to_string())
        );
        for path in [
            String::new(),
            dir.to_string(),
            format!("{dir}/"),
            format!("{dir}/.."),
            format!("{dir}/../config"),
            format!("{dir}/./q2-1"),
            format!("{dir}/q2-1/config"),
            format!("{dir}//q2-1"),
            format!("{dir}/.hidden"),
            format!("{dir}/q2-1-run{PARTIAL_SUFFIX}"),
            format!("{dir}x/q2-1"),
            "/home/mks/printer_data/gcodes/q2-1".to_string(),
            "q2-1".to_string(),
        ] {
            assert!(backup_folder_in(dir, &path).is_err(), "{path:?}");
        }
        for bad_dir in ["", "/", "relative/.helix_backups", "/g/../.helix_backups"] {
            let path = format!("{bad_dir}/q2-1");
            assert!(backup_folder_in(bad_dir, &path).is_err(), "{bad_dir:?}");
        }
    }

    #[test]
    fn sizes_read_like_a_file_manager() {
        assert_eq!(human_bytes(0), "0 bytes");
        assert_eq!(human_bytes(1), "1 byte");
        assert_eq!(human_bytes(999), "999 bytes");
        assert_eq!(human_bytes(1_400_000_000), "1.4 GB");
        assert_eq!(human_bytes(600_000_000), "600 MB");
        assert_eq!(human_bytes(1_999_999), "1.9 MB");
        assert_eq!(human_bytes(25_000_000_000), "25 GB");
    }

    #[test]
    fn need_adds_a_fifth_and_20_mb() {
        let on = |b| space_need(b, Target::Computer);
        assert_eq!(on(1_000_000_000), 1_200_000_000 + 20_000_000);
        assert_eq!(on(0), 20_000_000);
        assert_eq!(on(1), 2 + 20_000_000);
    }

    #[test]
    fn a_backup_kept_on_the_printer_needs_200_mb_beyond_a_fifth() {
        let on = |b| space_need(b, Target::Printer);
        assert_eq!(on(1_000_000_000), 1_200_000_000 + 200_000_000);
        assert_eq!(on(0), 200_000_000);
    }

    #[test]
    fn a_shortfall_says_both_numbers() {
        assert_eq!(
            short_text("backup", 1_400_000_000, "the folder", 600_000_000),
            "This backup needs 1.4 GB; the folder has 600 MB free"
        );
    }

    #[test]
    fn stamps_are_utc_calendar_times() {
        assert_eq!(utc_stamp(0), "19700101T000000Z");
        assert_eq!(utc_stamp(1_765_584_000 + 3_723), "20251213T010203Z");
        assert_eq!(utc_stamp(951_782_400), "20000229T000000Z");
    }

    #[test]
    fn names_keep_only_portable_characters() {
        assert_eq!(backup_name("k1/../x y", 0), "k1____x_y-19700101T000000Z");
    }

    #[test]
    fn only_plain_relative_paths_are_safe() {
        for ok in ["a.gcode", "sub/b.gcode", ".thumbs/a.png", "..a"] {
            assert!(safe_relative(ok), "{ok}");
        }
        for bad in [
            "",
            "/etc/passwd",
            "../x",
            "a/../../x",
            "a//b",
            "./a",
            "a\\b",
            "a/",
        ] {
            assert!(!safe_relative(bad), "{bad}");
        }
    }

    #[test]
    fn logs_are_known_by_folder_and_name() {
        for log in [
            "logs/klippy.log",
            "mod_data/log/skip.txt",
            "init.log",
            "init.log.3",
            "mod_data/app_startup_mcu.2.log",
            "klippy.log.2026-12-15",
            "x.log.1.gz",
        ] {
            assert!(is_log(Part::Config, log), "{log}");
        }
        for not in [
            "printer.cfg",
            ".log",
            "logo.svg",
            "catalog.cfg",
            "mod_data/loghelper.py",
            "log",
            "init.log.bak",
        ] {
            assert!(!is_log(Part::Config, not), "{not}");
        }
    }

    #[test]
    fn within_compares_whole_components() {
        assert!(within("/data/gcodes", "/data/gcodes/a"));
        assert!(!within("/data/gcodes", "/data/gcodes2/a"));
        assert!(!within("/data/gcodes", "/data"));
    }

    #[test]
    fn the_format_comes_from_the_files_found() {
        let f = |n: &str| FileEntry {
            path: n.into(),
            size: 1,
            modified: 0,
        };
        assert_eq!(
            DbFormat::of(&[f("moonraker-sql.db")]),
            Some(DbFormat::Sqlite)
        );
        assert_eq!(
            DbFormat::of(&[f("data.mdb"), f("lock.mdb")]),
            Some(DbFormat::Lmdb)
        );
        assert_eq!(DbFormat::of(&[f("other")]), None);
    }
}
