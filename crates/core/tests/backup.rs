// SPDX-License-Identifier: GPL-3.0-or-later

//! Backups and restores, against an in-memory printer (`MemPrinter`) for the engine, and
//! through the runner with a printer that is a folder on this computer reached by a local shell
//! (`LocalSsh`), so the step's own shell scripts run for real.

use async_trait::async_trait;
use helix_installer_core::backup::{
    host_backups, plan_restore, printer_backups, BackupJob, ConfigLeaveOut, FileEntry, Found,
    FreeSpace, HelixFiles, Origin, Part, Place, PrinterFs, RestoreJob, RestoreRules, Scope, Survey,
    Tick, BEFORE_RESTORE, RECORD_NAME,
};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::path::Path;
use std::sync::{Arc, Mutex};

fn sha(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

// ---------------------------------------------------------------------------------------------
// The engine against an in-memory printer.

const DB: &str = "/data/printer_data/database";
const CFG: &str = "/data/printer_data/config";
const GC: &str = "/data/printer_data/gcodes";

#[derive(Default)]
struct Mem {
    /// Path to (bytes, modified).
    files: BTreeMap<String, (Vec<u8>, u64)>,
    mounts: Vec<String>,
    /// Mount point to free bytes; a path's filesystem is its longest mount prefix.
    free: Vec<(String, u64)>,
    /// A path prefix that resolves to another (a symlink).
    links: Vec<(String, String)>,
    running: bool,
    /// The settings a running HelixScreen has in memory, by the file it keeps them in.
    helix: Option<(String, Vec<u8>)>,
    helix_stopped: bool,
    /// What happened, in order: "stop", "start", "read <path>", "write <path>".
    log: Vec<String>,
    /// Reads fail from this many onwards.
    fail_read_at: Option<usize>,
    reads: usize,
    /// A path whose read arrives altered.
    corrupt: Option<String>,
    /// A file Moonraker removes as it stops (a journal it closes).
    gone_on_stop: Option<String>,
    /// A path whose write fails.
    fail_write: Option<String>,
    /// Where Moonraker keeps its database, when not in `DB`.
    db_dir: Option<String>,
}

#[derive(Clone)]
struct MemPrinter(Arc<Mutex<Mem>>);

impl MemPrinter {
    fn new() -> Self {
        let mut m = Mem {
            mounts: vec!["/".into(), "/data".into()],
            free: vec![
                ("/".into(), 10_000_000_000),
                ("/data".into(), 10_000_000_000),
            ],
            running: true,
            ..Mem::default()
        };
        let mut put = |p: &str, b: &[u8], t: u64| {
            m.files.insert(p.into(), (b.to_vec(), t));
        };
        put(&format!("{DB}/moonraker-sql.db"), b"history: 42 jobs", 100);
        put(
            &format!("{CFG}/printer.cfg"),
            b"[printer]\nkinematics: corexy\n",
            100,
        );
        put(
            &format!("{CFG}/macros/start.cfg"),
            b"[gcode_macro START]\n",
            100,
        );
        put(&format!("{GC}/benchy.gcode"), b"G28\nG1 X10\n", 100);
        put(&format!("{GC}/.thumbs/benchy-32x32.png"), b"png", 100);
        MemPrinter(Arc::new(Mutex::new(m)))
    }

    fn m(&self) -> std::sync::MutexGuard<'_, Mem> {
        lock(&self.0)
    }

    fn read(&self, p: &str) -> Option<Vec<u8>> {
        self.m().files.get(p).map(|(b, _)| b.clone())
    }

    fn put(&self, p: &str, b: &[u8], t: u64) {
        self.m().files.insert(p.into(), (b.to_vec(), t));
    }
}

#[async_trait]
impl PrinterFs for MemPrinter {
    async fn part_dir(&mut self, part: Part) -> Result<String, String> {
        Ok(match part {
            Part::Database => self.m().db_dir.clone().unwrap_or(DB.into()),
            Part::Config => CFG.into(),
            Part::Gcodes => GC.into(),
        })
    }
    async fn list(
        &mut self,
        part: Part,
        dir: &str,
        skip: Option<&str>,
    ) -> Result<Vec<FileEntry>, String> {
        let prefix = format!("{dir}/");
        Ok(self
            .m()
            .files
            .iter()
            .filter_map(|(p, (b, t))| {
                let rel = p.strip_prefix(&prefix)?;
                if part == Part::Database && rel.contains('/') {
                    return None;
                }
                if skip.is_some_and(|s| rel.starts_with(&format!("{s}/"))) {
                    return None;
                }
                Some(FileEntry {
                    path: rel.into(),
                    size: b.len() as u64,
                    modified: *t,
                })
            })
            .collect())
    }
    async fn moonraker_version(&mut self) -> Option<String> {
        Some("v0.9.3".into())
    }
    async fn free(&mut self, path: &str) -> Result<FreeSpace, String> {
        let m = self.m();
        m.free
            .iter()
            .filter(|(mount, _)| mount == "/" || path.starts_with(&format!("{mount}/")))
            .max_by_key(|(mount, _)| mount.len())
            .map(|(mount, free)| FreeSpace {
                mount: mount.clone(),
                free: *free,
            })
            .ok_or_else(|| "no filesystem".into())
    }
    async fn mounts(&mut self) -> Result<Vec<String>, String> {
        Ok(self.m().mounts.clone())
    }
    async fn resolve(&mut self, path: &str) -> Result<String, String> {
        let m = self.m();
        for (from, to) in &m.links {
            if let Some(rest) = path.strip_prefix(from.as_str()) {
                return Ok(format!("{to}{rest}"));
            }
        }
        Ok(path.into())
    }
    async fn stat(&mut self, path: &str) -> Result<Option<FileEntry>, String> {
        Ok(self.m().files.get(path).map(|(b, t)| FileEntry {
            path: path.into(),
            size: b.len() as u64,
            modified: *t,
        }))
    }
    async fn sha256(&mut self, path: &str) -> Result<Option<String>, String> {
        Ok(self.m().files.get(path).map(|(b, _)| sha(b)))
    }
    async fn read_to(&mut self, path: &str, local: &Path) -> Result<u64, String> {
        let mut m = self.m();
        m.reads += 1;
        if m.fail_read_at.is_some_and(|n| m.reads >= n) {
            return Err("connection reset".into());
        }
        let running = m.running;
        m.log.push(format!(
            "read {path}{}",
            if running { " (moonraker running)" } else { "" }
        ));
        let (mut bytes, _) = m.files.get(path).cloned().ok_or("no such file")?;
        if m.corrupt.as_deref() == Some(path) {
            bytes.push(b'!');
        }
        std::fs::write(local, &bytes).map_err(|e| e.to_string())?;
        Ok(bytes.len() as u64)
    }
    async fn write_from(
        &mut self,
        local: &Path,
        path: &str,
        _like: Option<&str>,
    ) -> Result<(), String> {
        let bytes = std::fs::read(local).map_err(|e| e.to_string())?;
        let mut m = self.m();
        if m.fail_write.as_deref() == Some(path) {
            return Err("connection reset".into());
        }
        let running = m.running;
        m.log.push(format!(
            "write {path}{}",
            if running { " (moonraker running)" } else { "" }
        ));
        let bytes = match &m.helix {
            Some((settings, memory)) if settings == path && !m.helix_stopped => memory.clone(),
            _ => bytes,
        };
        m.files.insert(path.into(), (bytes, 1_000));
        Ok(())
    }
    async fn copy(&mut self, from: &str, to: &str) -> Result<(), String> {
        let mut m = self.m();
        let f = m.files.get(from).cloned().ok_or("no such file")?;
        m.files.insert(to.into(), f);
        Ok(())
    }
    async fn rename(&mut self, from: &str, to: &str) -> Result<(), String> {
        let mut m = self.m();
        if m.files.contains_key(to) {
            return Err(format!("{to} exists"));
        }
        let moved: Vec<String> = m
            .files
            .keys()
            .filter(|p| *p == from || p.starts_with(&format!("{from}/")))
            .cloned()
            .collect();
        if moved.is_empty() {
            return Err(format!("{from} is missing"));
        }
        for p in moved {
            let f = m.files.remove(&p).unwrap();
            m.files.insert(format!("{to}{}", &p[from.len()..]), f);
        }
        m.log.push(format!("rename {from} {to}"));
        Ok(())
    }
    async fn list_dirs(&mut self, dir: &str) -> Result<Vec<String>, String> {
        let prefix = format!("{dir}/");
        let mut out: Vec<String> = self
            .m()
            .files
            .keys()
            .filter_map(|p| {
                p.strip_prefix(&prefix)?
                    .split_once('/')
                    .map(|(d, _)| d.into())
            })
            .collect();
        out.dedup();
        Ok(out)
    }
    async fn remove_file(&mut self, path: &str) -> Result<(), String> {
        let mut m = self.m();
        if m.files.remove(path).is_some() {
            m.log.push(format!("remove {path}"));
        }
        Ok(())
    }
    async fn remove_partial(&mut self, path: &str) -> Result<(), String> {
        assert!(path.ends_with(".partial"), "{path}");
        let prefix = format!("{path}/");
        self.m().files.retain(|p, _| !p.starts_with(&prefix));
        Ok(())
    }
    async fn moonraker(&mut self, run: bool) -> Result<(), String> {
        let mut m = self.m();
        if !run {
            if let Some(gone) = m.gone_on_stop.take() {
                m.files.remove(&gone);
            }
        }
        m.running = run;
        m.log.push(if run { "start" } else { "stop" }.into());
        Ok(())
    }
    async fn helix_runs(&mut self) -> Result<bool, String> {
        let m = self.m();
        Ok(m.helix.is_some() && !m.helix_stopped)
    }
    async fn stop_helix(&mut self) -> Result<(), String> {
        let mut m = self.m();
        m.helix_stopped = true;
        m.log.push("stop helix".into());
        Ok(())
    }
    async fn start_helix(&mut self) -> Result<bool, String> {
        let mut m = self.m();
        m.helix_stopped = false;
        m.log.push("start helix".into());
        Ok(true)
    }
}

fn origin() -> Origin {
    Origin {
        printer_id: "k1".into(),
        printer_name: "Creality K1".into(),
        address: "192.168.1.50".into(),
        host_name: None,
        firmware: None,
    }
}

const ALL: [Part; 3] = [Part::Database, Part::Config, Part::Gcodes];

async fn survey_of(p: &mut MemPrinter) -> Survey {
    helix_installer_core::backup::survey(p, &ALL, Some(".helix-backups"), None)
        .await
        .unwrap()
}

/// Runs a backup to its end, or its first error.
async fn back_up(p: &mut MemPrinter, into: Place, scope: Scope) -> Result<Found, String> {
    let s = survey_of(p).await;
    let mut job = BackupJob::new(&s, scope, into, &origin(), "run-1", 1_765_584_000);
    loop {
        match job.tick(p).await {
            Ok(Tick::Working { .. }) => {}
            Ok(Tick::Done(record)) => {
                return Ok(Found {
                    place: job.dest.clone(),
                    record: *record,
                })
            }
            Err(e) => {
                job.discard();
                return Err(e);
            }
        }
    }
}

async fn restore_all(p: &mut MemPrinter, found: &Found, keep_newer: bool) -> Result<(), String> {
    let plan = plan_restore(p, found, "20261212T000000Z", &RestoreRules::default()).await?;
    let mut job = RestoreJob::new(plan, keep_newer);
    while job.tick(p).await?.is_some() {}
    Ok(())
}

#[tokio::test]
async fn a_backup_on_the_computer_holds_every_file_with_its_hash_and_copies_the_database_with_moonraker_stopped(
) {
    let t = tempfile::tempdir().unwrap();
    let mut p = MemPrinter::new();
    let found = back_up(&mut p, Place::Host(t.path().into()), Scope::All)
        .await
        .unwrap();
    let Place::Host(dir) = &found.place else {
        panic!()
    };
    assert_eq!(
        std::fs::read(dir.join("config/macros/start.cfg")).unwrap(),
        b"[gcode_macro START]\n"
    );
    assert_eq!(
        std::fs::read(dir.join("gcodes/.thumbs/benchy-32x32.png")).unwrap(),
        b"png"
    );
    let rec: Value =
        serde_json::from_slice(&std::fs::read(dir.join(RECORD_NAME)).unwrap()).unwrap();
    assert_eq!(rec["complete"], true);
    assert_eq!(rec["db_format"], "sqlite");
    assert_eq!(rec["moonraker_version"], "v0.9.3");
    let db = rec["files"]
        .as_array()
        .unwrap()
        .iter()
        .find(|f| f["path"] == "moonraker-sql.db")
        .unwrap();
    assert_eq!(db["sha256"], sha(b"history: 42 jobs"));
    let log = p.m().log.clone();
    let db_read = log
        .iter()
        .position(|l| l.contains("moonraker-sql.db"))
        .unwrap();
    assert_eq!(log[db_read - 1], "stop", "{log:?}");
    assert!(!log[db_read].contains("running"), "{log:?}");
    assert_eq!(log[db_read + 1], "start", "{log:?}");
    assert!(p.m().running);
    assert_eq!(host_backups(t.path(), "k1").len(), 1);
    assert!(host_backups(t.path(), "other").is_empty());
}

#[tokio::test]
async fn a_copy_that_breaks_part_way_leaves_no_backup_listed_and_moonraker_running() {
    let t = tempfile::tempdir().unwrap();
    let mut p = MemPrinter::new();
    p.m().fail_read_at = Some(3);
    let err = back_up(&mut p, Place::Host(t.path().into()), Scope::All)
        .await
        .unwrap_err();
    assert!(err.contains("connection reset"), "{err}");
    assert!(host_backups(t.path(), "k1").is_empty());
    assert_eq!(std::fs::read_dir(t.path()).unwrap().count(), 0);
    assert!(p.m().running);
}

#[tokio::test]
async fn a_failure_while_moonraker_is_stopped_starts_it_again() {
    let t = tempfile::tempdir().unwrap();
    let mut p = MemPrinter::new();
    p.m().fail_read_at = Some(1);
    back_up(&mut p, Place::Host(t.path().into()), Scope::All)
        .await
        .unwrap_err();
    let log = p.m().log.clone();
    assert_eq!(log, ["stop", "start"]);
    assert!(p.m().running);
}

#[tokio::test]
async fn a_file_that_arrives_altered_fails_the_backup() {
    let t = tempfile::tempdir().unwrap();
    let mut p = MemPrinter::new();
    p.m().corrupt = Some(format!("{GC}/benchy.gcode"));
    let err = back_up(&mut p, Place::Host(t.path().into()), Scope::All)
        .await
        .unwrap_err();
    assert!(err.contains("changed or was damaged"), "{err}");
    assert!(host_backups(t.path(), "k1").is_empty());
}

#[tokio::test]
async fn database_and_config_only_names_what_it_left_out() {
    let t = tempfile::tempdir().unwrap();
    let mut p = MemPrinter::new();
    let found = back_up(
        &mut p,
        Place::Host(t.path().into()),
        Scope::DatabaseAndConfig,
    )
    .await
    .unwrap();
    assert_eq!(found.record.parts, [Part::Database, Part::Config]);
    assert_eq!(found.record.left_out.len(), 1);
    assert_eq!(found.record.left_out[0].part, Part::Gcodes);
    assert_eq!(found.record.left_out[0].files, 2);
    assert!(found.record.files.iter().all(|f| f.part != Part::Gcodes));
}

#[tokio::test]
async fn a_restore_keeps_the_fresh_database_and_starts_moonraker_once_the_database_is_written() {
    let t = tempfile::tempdir().unwrap();
    let mut p = MemPrinter::new();
    let found = back_up(&mut p, Place::Host(t.path().into()), Scope::All)
        .await
        .unwrap();
    // A reset: a fresh database, the config and print files gone.
    p.m().files.clear();
    p.put(&format!("{DB}/moonraker-sql.db"), b"fresh", 2_000);
    p.m().log.clear();

    restore_all(&mut p, &found, false).await.unwrap();
    assert_eq!(
        p.read(&format!("{DB}/moonraker-sql.db")).unwrap(),
        b"history: 42 jobs"
    );
    assert_eq!(
        p.read(&format!("{DB}/moonraker-sql.db{BEFORE_RESTORE}"))
            .unwrap(),
        b"fresh"
    );
    assert_eq!(
        p.read(&format!("{CFG}/macros/start.cfg")).unwrap(),
        b"[gcode_macro START]\n"
    );
    assert_eq!(
        p.read(&format!("{GC}/benchy.gcode")).unwrap(),
        b"G28\nG1 X10\n"
    );
    let log = p.m().log.clone();
    assert_eq!(
        log[..4],
        [
            "stop".to_string(),
            format!("rename {DB}/moonraker-sql.db {DB}/moonraker-sql.db{BEFORE_RESTORE}"),
            format!("write {DB}/moonraker-sql.db"),
            "start".to_string()
        ],
        "{log:?}"
    );
    assert!(
        log[4..].iter().all(|l| l.ends_with("(moonraker running)")),
        "the print files and config are written with Moonraker back up: {log:?}"
    );
}

#[tokio::test]
async fn a_second_restore_never_replaces_the_first_kept_database() {
    let t = tempfile::tempdir().unwrap();
    let mut p = MemPrinter::new();
    let found = back_up(&mut p, Place::Host(t.path().into()), Scope::All)
        .await
        .unwrap();
    p.put(&format!("{DB}/moonraker-sql.db"), b"fresh", 2_000);
    restore_all(&mut p, &found, false).await.unwrap();
    restore_all(&mut p, &found, false).await.unwrap();
    assert_eq!(
        p.read(&format!("{DB}/moonraker-sql.db{BEFORE_RESTORE}"))
            .unwrap(),
        b"fresh"
    );
    assert!(p
        .read(&format!(
            "{DB}/moonraker-sql.db{BEFORE_RESTORE}-20261212T000000Z"
        ))
        .is_some());
}

#[tokio::test]
async fn a_journal_left_beside_the_database_is_kept_aside_too() {
    let t = tempfile::tempdir().unwrap();
    let mut p = MemPrinter::new();
    let found = back_up(&mut p, Place::Host(t.path().into()), Scope::All)
        .await
        .unwrap();
    p.put(
        &format!("{DB}/moonraker-sql.db-wal"),
        b"fresh journal",
        2_000,
    );
    restore_all(&mut p, &found, false).await.unwrap();
    assert!(p.read(&format!("{DB}/moonraker-sql.db-wal")).is_none());
    assert_eq!(
        p.read(&format!("{DB}/moonraker-sql.db-wal{BEFORE_RESTORE}"))
            .unwrap(),
        b"fresh journal"
    );
}

#[tokio::test]
async fn a_newer_file_on_the_printer_is_listed_and_kept_when_the_user_says_so() {
    let t = tempfile::tempdir().unwrap();
    let mut p = MemPrinter::new();
    let found = back_up(&mut p, Place::Host(t.path().into()), Scope::All)
        .await
        .unwrap();
    let cfg = format!("{CFG}/printer.cfg");
    p.put(&cfg, b"[printer]\nedited after the backup\n", 5_000);
    // Same name, older and different: replaced without asking.
    p.put(&format!("{GC}/benchy.gcode"), b"old", 10);

    let plan = plan_restore(&mut p, &found, "s", &RestoreRules::default())
        .await
        .unwrap();
    let conflicts: Vec<&str> = plan.conflicts.iter().map(|c| c.path.as_str()).collect();
    assert_eq!(conflicts, [cfg.as_str()]);

    let mut job = RestoreJob::new(plan, true);
    while job.tick(&mut p).await.unwrap().is_some() {}
    assert_eq!(
        p.read(&cfg).unwrap(),
        b"[printer]\nedited after the backup\n"
    );
    assert_eq!(
        p.read(&format!("{GC}/benchy.gcode")).unwrap(),
        b"G28\nG1 X10\n"
    );
    assert_eq!(job.kept, 1);

    restore_all(&mut p, &found, false).await.unwrap();
    assert_eq!(p.read(&cfg).unwrap(), b"[printer]\nkinematics: corexy\n");
}

/// A backup holds the printer's logs as they were; "replace them with the backup" would put
/// those older logs over the printer's own. Logs are never written back, and never asked about.
#[tokio::test]
async fn a_restore_never_puts_old_logs_back() {
    let t = tempfile::tempdir().unwrap();
    let mut p = MemPrinter::new();
    let logs = ["init.log", "init.log.2", "mod_data/log/skip.txt"];
    for log in logs {
        p.put(&format!("{CFG}/{log}"), b"old log", 100);
    }
    let found = back_up(&mut p, Place::Host(t.path().into()), Scope::All)
        .await
        .unwrap();
    for log in logs {
        p.put(&format!("{CFG}/{log}"), b"newer log", 5_000);
    }
    p.m().files.remove(&format!("{CFG}/init.log.2"));

    let plan = plan_restore(&mut p, &found, "s", &RestoreRules::default())
        .await
        .unwrap();
    assert!(plan.conflicts.is_empty(), "{:?}", plan.conflicts);
    assert!(plan.logs_left, "the finish screen says the logs stay");
    assert!(plan.left_out.is_empty(), "and it is no warning");
    let mut job = RestoreJob::new(plan, false);
    while job.tick(&mut p).await.unwrap().is_some() {}
    assert_eq!(p.read(&format!("{CFG}/init.log")).unwrap(), b"newer log");
    assert_eq!(
        p.read(&format!("{CFG}/mod_data/log/skip.txt")).unwrap(),
        b"newer log"
    );
    assert_eq!(p.read(&format!("{CFG}/init.log.2")), None);
    assert_eq!(
        p.read(&format!("{CFG}/printer.cfg")).unwrap(),
        b"[printer]\nkinematics: corexy\n"
    );
}

#[tokio::test]
async fn a_newer_file_with_the_same_contents_is_no_conflict() {
    let t = tempfile::tempdir().unwrap();
    let mut p = MemPrinter::new();
    let found = back_up(&mut p, Place::Host(t.path().into()), Scope::All)
        .await
        .unwrap();
    p.put(
        &format!("{CFG}/printer.cfg"),
        b"[printer]\nkinematics: corexy\n",
        9_000,
    );
    let plan = plan_restore(&mut p, &found, "s", &RestoreRules::default())
        .await
        .unwrap();
    assert!(plan.conflicts.is_empty());
}

#[tokio::test]
async fn a_target_that_is_a_mount_point_is_refused_before_anything_is_written() {
    let t = tempfile::tempdir().unwrap();
    let mut p = MemPrinter::new();
    p.put(&format!("{GC}/usb"), b"stick contents", 1);
    let found = back_up(&mut p, Place::Host(t.path().into()), Scope::All)
        .await
        .unwrap();
    p.m().mounts.push(format!("{GC}/usb"));
    p.m().log.clear();
    let err = plan_restore(&mut p, &found, "s", &RestoreRules::default())
        .await
        .unwrap_err();
    assert!(err.contains("mounted"), "{err}");
    assert!(p.m().log.is_empty(), "{:?}", p.m().log);
}

#[tokio::test]
async fn a_target_that_leads_outside_its_root_is_refused() {
    let t = tempfile::tempdir().unwrap();
    let mut p = MemPrinter::new();
    p.put(&format!("{CFG}/escape/passwd"), b"x", 1);
    let found = back_up(&mut p, Place::Host(t.path().into()), Scope::All)
        .await
        .unwrap();
    // `config/escape` is now a symlink to /etc.
    p.m().links.push((format!("{CFG}/escape"), "/etc".into()));
    let err = plan_restore(&mut p, &found, "s", &RestoreRules::default())
        .await
        .unwrap_err();
    assert!(
        err.contains("outside the printer's printer config folder"),
        "{err}"
    );
}

const ON_FORGE_X: RestoreRules = RestoreRules {
    firmware: Some("Forge-X"),
    helix: None,
    leave_out: None,
};

#[tokio::test]
async fn a_backup_goes_back_only_to_the_firmware_it_was_taken_on() {
    let t = tempfile::tempdir().unwrap();
    let mut p = MemPrinter::new();
    let found = back_up(&mut p, Place::Host(t.path().into()), Scope::All)
        .await
        .unwrap();
    let taken_on = |firmware: Option<&str>, parts: &[Part]| {
        let mut f = found.clone();
        f.record.firmware = firmware.map(String::from);
        f.record.parts = parts.to_vec();
        f.record.files.retain(|x| parts.contains(&x.part));
        f
    };

    for parts in [&ALL[..], &[Part::Database], &[Part::Config]] {
        let zmod = taken_on(Some("ZMOD"), parts);
        let e = plan_restore(&mut p, &zmod, "s", &ON_FORGE_X)
            .await
            .unwrap_err();
        assert!(e.contains("ZMOD") && e.contains("Forge-X"), "{e}");
    }

    let mut same = p.clone();
    same.put(&format!("{CFG}/printer.cfg"), b"changed", 50);
    let plan = plan_restore(
        &mut same,
        &taken_on(Some("Forge-X"), &ALL),
        "s",
        &ON_FORGE_X,
    )
    .await
    .unwrap();
    assert!(plan.writes.iter().any(|w| w.part == Part::Config));
    assert!(plan.left_out.is_empty());
}

#[tokio::test]
async fn a_backup_that_names_no_firmware_gives_back_only_a_database_of_a_known_format() {
    let t = tempfile::tempdir().unwrap();
    let mut p = MemPrinter::new();
    let found = back_up(&mut p, Place::Host(t.path().into()), Scope::All)
        .await
        .unwrap();
    p.put(&format!("{CFG}/printer.cfg"), b"changed", 50);

    let plan = plan_restore(&mut p, &found, "s", &ON_FORGE_X)
        .await
        .unwrap();
    assert!(plan.writes.iter().any(|w| w.part == Part::Database));
    assert!(plan.writes.iter().all(|w| w.part != Part::Config));
    assert_eq!(plan.left_out.len(), 1, "{:?}", plan.left_out);

    let mut unknown = found.clone();
    unknown.record.db_format = None;
    let e = plan_restore(&mut p, &unknown, "s", &ON_FORGE_X)
        .await
        .unwrap_err();
    assert!(e.contains("format"), "{e}");

    let mut config_only = found.clone();
    config_only.record.parts = vec![Part::Config];
    config_only.record.files.retain(|f| f.part == Part::Config);
    let e = plan_restore(&mut p, &config_only, "s", &ON_FORGE_X)
        .await
        .unwrap_err();
    assert!(e.contains("firmware"), "{e}");

    // A printer with one firmware takes it as it is.
    let plan = plan_restore(&mut p, &config_only, "s", &RestoreRules::default())
        .await
        .unwrap();
    assert!(!plan.writes.is_empty());
}

/// What a recipe in the staging manifest says HelixScreen leaves in the config folder.
fn helix_files(recipe: &str) -> HelixFiles {
    let m: Value = serde_json::from_str(include_str!("../../../manifest/staging.json")).unwrap();
    let steps = m["recipes"][recipe].as_array().unwrap().iter();
    let mut files = steps.filter_map(|s| s.get("helix"));
    serde_json::from_value(files.next().expect(recipe).clone()).unwrap()
}

/// A mod's config folder, its screen lines as HelixScreen leaves them and as they are without it.
struct Screens {
    recipe: &'static str,
    helix: [(&'static str, &'static str); 2],
    without: [(&'static str, &'static str); 2],
    /// The helix files with the other screen's lines.
    put_back: [&'static str; 2],
}

const VARIABLES: &str = "mod_data/variables.cfg";

const SCREENS: [Screens; 2] = [
    Screens {
        recipe: "ad5m_restore_backup",
        helix: [
            (
                VARIABLES,
                "[Variables]\ndisplay = 'HEADLESS'\nz_offset = 0.2\n",
            ),
            (
                "printer.cfg",
                "[include printer.base.cfg]\n[include ./mod/config/headless.cfg]\n[my_tuning]\n",
            ),
        ],
        without: [
            (VARIABLES, "[Variables]\ndisplay = 'FEATHER'\n"),
            (
                "printer.cfg",
                "[include printer.base.cfg]\n[include ./mod/config/feather.cfg]\n",
            ),
        ],
        put_back: [
            "[Variables]\ndisplay = 'FEATHER'\nz_offset = 0.2\n",
            "[include printer.base.cfg]\n[include ./mod/config/feather.cfg]\n[my_tuning]\n",
        ],
    },
    Screens {
        recipe: "ad5m_zmod_restore_backup",
        helix: [
            (
                VARIABLES,
                "[Variables]\ndisplay_off = 1\nhelix = 1\nguppy = 0\nwifi = 1\n",
            ),
            (
                "printer.cfg",
                "[include ./mod/display_off.cfg]\n[my_tuning]\n",
            ),
        ],
        without: [
            (VARIABLES, "[Variables]\ndisplay_off = 0\n"),
            ("printer.cfg", "[include ./mod/mod.cfg]\n"),
        ],
        put_back: [
            "[Variables]\ndisplay_off = 0\nwifi = 1\n",
            "[include ./mod/mod.cfg]\n[my_tuning]\n",
        ],
    },
];

#[tokio::test]
async fn without_helixscreen_a_restore_keeps_the_screen_the_printer_has() {
    for s in SCREENS {
        for on_printer in [false, true] {
            let t = tempfile::tempdir().unwrap();
            let mut p = MemPrinter::new();
            for (file, text) in s.helix {
                p.put(&format!("{CFG}/{file}"), text.as_bytes(), 100);
            }
            let payload = format!("{CFG}/mod_data/helixscreen/bin/helix-screen");
            let mut files = helix_files(s.recipe);
            if !files.payload.is_empty() {
                p.put(&payload, b"elf", 100);
            }
            let into = if on_printer {
                Place::Printer(format!("{GC}/.helix-backups"))
            } else {
                Place::Host(t.path().into())
            };
            let found = back_up(&mut p, into, Scope::All).await.unwrap();

            // HelixScreen is removed: its files are gone and the other screen is back.
            p.m().files.remove(&payload);
            for (file, text) in s.without {
                p.put(&format!("{CFG}/{file}"), text.as_bytes(), 200);
            }
            files.installed.push("/init/helix".into());
            let rules = RestoreRules {
                helix: Some(&files),
                ..Default::default()
            };
            let (files_now, mounts, free) = {
                let m = p.m();
                (m.files.clone(), m.mounts.clone(), m.free.clone())
            };
            let mut removed = MemPrinter(Arc::new(Mutex::new(Mem {
                files: files_now,
                mounts,
                free,
                running: true,
                ..Mem::default()
            })));
            let plan = plan_restore(&mut removed, &found, "s", &rules)
                .await
                .unwrap();
            assert_eq!(plan.left_out.len(), 1, "{:?}", plan.left_out);
            let mut job = RestoreJob::new(plan, false);
            while job.tick(&mut removed).await.unwrap().is_some() {}
            for ((file, _), want) in s.helix.iter().zip(s.put_back) {
                let got = removed.read(&format!("{CFG}/{file}")).unwrap();
                assert_eq!(String::from_utf8_lossy(&got), want, "{}", s.recipe);
            }
            assert_eq!(removed.read(&payload), None);

            // Installed again and showing: everything goes back as it was backed up.
            p.put("/init/helix", b"#!/bin/sh\n", 300);
            for (file, text) in s.helix {
                p.put(&format!("{CFG}/{file}"), text.as_bytes(), 300);
            }
            let plan = plan_restore(&mut p, &found, "s", &rules).await.unwrap();
            assert!(plan.left_out.is_empty());
            let mut job = RestoreJob::new(plan, false);
            while job.tick(&mut p).await.unwrap().is_some() {}
            for (file, text) in s.helix {
                let got = p.read(&format!("{CFG}/{file}")).unwrap();
                assert_eq!(String::from_utf8_lossy(&got), text, "{}", s.recipe);
            }
        }
    }
}

/// On Forge-X HelixScreen lives in the config folder: a restore leaves the installed version's
/// program and records alone and puts the user's settings back, or neither without HelixScreen.
#[tokio::test]
async fn a_restore_puts_back_helixscreens_settings_and_never_its_program() {
    let home = format!("{CFG}/mod_data/helixscreen");
    let settings = ["config/settings.json", "config/themes/mine.json"];
    let program = [
        "bin/helix-screen",
        "assets/config/printer_database.json",
        "config/settings.json.example",
        // What the installer did to this printer, which its uninstaller undoes.
        "config/.disabled_services",
        "config/.klipper_includes",
        "config/.seeded_settings",
        "config/.install_source",
    ];
    for recipe in ["ad5m_restore_backup", "ad5x_forgex_restore_backup"] {
        for installed in [true, false] {
            let t = tempfile::tempdir().unwrap();
            let mut p = MemPrinter::new();
            let record = format!("{CFG}/mod_data/helixscreen_prev_display");
            let put = |p: &MemPrinter, what: &[u8], at| {
                for f in settings.iter().chain(&program) {
                    p.put(&format!("{home}/{f}"), what, at);
                }
                p.put(&record, what, at);
            };
            put(&p, b"of 1.1.0", 100);
            let found = back_up(&mut p, Place::Host(t.path().into()), Scope::All)
                .await
                .unwrap();
            put(&p, b"of 1.1.5", 200);
            if installed {
                p.put("/init/helix", b"#!/bin/sh\n", 200);
            }
            let mut helix = helix_files(recipe);
            helix.installed = vec!["/init/helix".into()];
            let rules = RestoreRules {
                helix: Some(&helix),
                ..Default::default()
            };
            let plan = plan_restore(&mut p, &found, "s", &rules).await.unwrap();
            // The user said to replace the newer files too.
            let mut job = RestoreJob::new(plan, false);
            while job.tick(&mut p).await.unwrap().is_some() {}
            let now = |f: &str| String::from_utf8(p.read(f).unwrap()).unwrap();
            for f in settings {
                let want = if installed { "of 1.1.0" } else { "of 1.1.5" };
                assert_eq!(now(&format!("{home}/{f}")), want, "{f} {installed}");
            }
            for f in program {
                assert_eq!(now(&format!("{home}/{f}")), "of 1.1.5", "{f} {installed}");
            }
            assert_eq!(now(&record), "of 1.1.5");
        }
    }
}

/// A printer whose running HelixScreen has other settings in memory than its backup holds.
async fn helix_with_newer_settings(dir: &std::path::Path) -> (MemPrinter, Found, String) {
    let settings = format!("{CFG}/helixscreen/settings.json");
    let mut p = MemPrinter::new();
    p.put(&settings, b"dim 600", 100);
    let found = back_up(&mut p, Place::Host(dir.into()), Scope::All)
        .await
        .unwrap();
    p.put(&settings, b"dim 601", 200);
    p.put(&format!("{CFG}/printer.cfg"), b"changed", 200);
    p.m().helix = Some((settings.clone(), b"dim 601".to_vec()));
    p.m().log.clear();
    (p, found, settings)
}

#[tokio::test]
async fn restored_settings_are_not_overwritten_by_the_running_helixscreen() {
    let t = tempfile::tempdir().unwrap();
    let (mut p, found, settings) = helix_with_newer_settings(t.path()).await;
    restore_all(&mut p, &found, false).await.unwrap();
    assert_eq!(p.read(&settings).unwrap(), b"dim 600");
    let m = p.m();
    assert_eq!(m.log.first().unwrap(), "stop helix", "before Moonraker");
    assert_eq!(m.log.last().unwrap(), "start helix");
}

#[tokio::test]
async fn a_restore_that_fails_in_the_config_starts_helixscreen_again() {
    let t = tempfile::tempdir().unwrap();
    let (mut p, found, settings) = helix_with_newer_settings(t.path()).await;
    p.m().fail_write = Some(settings);
    restore_all(&mut p, &found, false).await.unwrap_err();
    assert!(!p.m().helix_stopped);
    assert_eq!(p.m().log.last().unwrap(), "start helix");
}

/// Without HelixScreen its update entry stays out of the Moonraker config, in whichever file
/// it is; a file that held nothing else goes with its include. Every other byte is the backup's.
#[tokio::test]
async fn without_helixscreen_its_update_entry_is_not_restored() {
    let entry = "\n# HelixScreen Update Manager\n[update_manager helixscreen]\ntype: web\n";
    let main = "[server]\nport: 7125\n[include helix.conf]\n[include user/*.conf]\n";
    let mine = "# mine\n[timelapse]\n";
    let backed_up = [
        ("moonraker.conf", format!("{main}{entry}")),
        ("helix.conf", entry.to_string()),
        ("user/mine.conf", format!("{mine}{entry}")),
        ("user/only.conf", entry.to_string()),
        // No file of Moonraker's.
        ("notes.txt", entry.to_string()),
    ];
    let include = "[include helix.conf]\n";
    let blank = Some(String::new());
    let left = |main: String, helix: Option<String>| {
        [
            Some(main),
            helix,
            Some(mine.to_string()),
            blank.clone(),
            Some(entry.to_string()),
        ]
    };
    let whole = backed_up.clone().map(|(_, text)| Some(text));
    for (installed, helix_conf_there, want) in [
        (false, false, left(main.replace(include, ""), None)),
        // The printer has the file now: its include stays.
        (false, true, left(main.into(), blank.clone())),
        (true, false, whole),
    ] {
        let t = tempfile::tempdir().unwrap();
        let mut p = MemPrinter::new();
        for (file, text) in &backed_up {
            p.put(&format!("{CFG}/{file}"), text.as_bytes(), 100);
        }
        let found = back_up(&mut p, Place::Host(t.path().into()), Scope::All)
            .await
            .unwrap();
        for (file, _) in &backed_up {
            p.m().files.remove(&format!("{CFG}/{file}"));
        }
        if helix_conf_there {
            p.put(&format!("{CFG}/helix.conf"), b"[x]\n", 50);
        }
        let helix = helix_files("k1_restore_backup");
        if installed {
            p.put(&helix.installed[0], b"#!/bin/sh\n", 200);
        }
        let rules = RestoreRules {
            helix: Some(&helix),
            ..Default::default()
        };
        let plan = plan_restore(&mut p, &found, "s", &rules).await.unwrap();
        assert_eq!(plan.left_out.is_empty(), installed, "{:?}", plan.left_out);
        let mut job = RestoreJob::new(plan, false);
        while job.tick(&mut p).await.unwrap().is_some() {}
        for ((file, _), want) in backed_up.iter().zip(want) {
            let got = p.read(&format!("{CFG}/{file}"));
            let got = got.map(|b| String::from_utf8(b).unwrap());
            assert_eq!(got, want, "{file} installed={installed} {helix_conf_there}");
        }
    }
}

/// A backup from before HelixScreen, put back while HelixScreen is installed: the next boot
/// still starts HelixScreen, and the rest of the config is the backup's.
#[tokio::test]
async fn a_restore_keeps_the_screen_of_an_installed_helixscreen() {
    // What the backup has, what the printer has, what the restore leaves.
    let cases = [
        (
            "ad5m_restore_backup",
            [
                (
                    VARIABLES,
                    "[Variables]\ndisplay = 'STOCK'\nz_offset = 0.2\n",
                    "[Variables]\nz_offset = 0\ndisplay = 'HEADLESS'\n",
                    "[Variables]\ndisplay = 'HEADLESS'\nz_offset = 0.2\n",
                ),
                (
                    "printer.cfg",
                    "[include ./mod/config/stock.cfg]\n[my_tuning]\n",
                    "[include ./mod/config/headless.cfg]\n",
                    "[include ./mod/config/headless.cfg]\n[my_tuning]\n",
                ),
            ],
        ),
        // The backup's file is empty: an option needs its section.
        (
            "ad5m_restore_backup",
            [
                (
                    VARIABLES,
                    "",
                    "[Variables]\nz_offset = 0\ndisplay = 'HEADLESS'\n",
                    "[Variables]\ndisplay = 'HEADLESS'\n",
                ),
                (
                    "printer.cfg",
                    "",
                    "[my_tuning]\n[include ./mod/config/headless.cfg]\n",
                    "[include ./mod/config/headless.cfg]\n",
                ),
            ],
        ),
        // The backup names no screen at all: an option goes into the section, an include above.
        (
            "ad5m_zmod_restore_backup",
            [
                (
                    VARIABLES,
                    "# saved by the mod\n[Variables]\nwifi = 1\n",
                    "[Variables]\nhelix = 1\ndisplay_off = 1\n",
                    "# saved by the mod\n[Variables]\nhelix = 1\ndisplay_off = 1\nwifi = 1\n",
                ),
                (
                    "printer.cfg",
                    "[my_tuning]\n",
                    "[include ./mod/display_off.cfg]\n[other]\n",
                    "[include ./mod/display_off.cfg]\n[my_tuning]\n",
                ),
            ],
        ),
    ];
    for (recipe, files) in cases {
        let t = tempfile::tempdir().unwrap();
        let mut p = MemPrinter::new();
        for (file, backup, _, _) in files {
            p.put(&format!("{CFG}/{file}"), backup.as_bytes(), 100);
        }
        let found = back_up(&mut p, Place::Host(t.path().into()), Scope::All)
            .await
            .unwrap();
        for (file, _, now, _) in files {
            p.put(&format!("{CFG}/{file}"), now.as_bytes(), 200);
        }
        p.put("/init/helix", b"#!/bin/sh\n", 200);
        let mut helix = helix_files(recipe);
        helix.installed.push("/init/helix".into());
        let rules = RestoreRules {
            helix: Some(&helix),
            ..Default::default()
        };
        let plan = plan_restore(&mut p, &found, "s", &rules).await.unwrap();
        assert!(
            plan.left_out[0].contains("keeps the screen"),
            "{:?}",
            plan.left_out
        );
        let mut job = RestoreJob::new(plan, false);
        while job.tick(&mut p).await.unwrap().is_some() {}
        for (file, _, _, want) in files {
            let got = p.read(&format!("{CFG}/{file}")).unwrap();
            assert_eq!(String::from_utf8_lossy(&got), want, "{recipe} {file}");
        }
    }
}

/// With no HelixScreen on either side the printer's screen still stays, and a printer whose
/// config names none gets the backup's, unless that is a HelixScreen which is not there.
#[tokio::test]
async fn a_backup_of_another_screen_is_used_only_where_the_printer_names_none() {
    let [forge_x, _] = SCREENS;
    let guppy = "[Variables]\ndisplay = 'GUPPY'\n";
    let (file, feather) = forge_x.without[0];
    let none = "[Variables]\n";
    let helix = "[Variables]\ndisplay = 'HEADLESS'\n";
    for (backup, now, want) in [
        (guppy, feather, feather),
        (guppy, none, guppy),
        (helix, none, none),
    ] {
        let t = tempfile::tempdir().unwrap();
        let mut p = MemPrinter::new();
        p.put(&format!("{CFG}/{file}"), backup.as_bytes(), 100);
        let found = back_up(&mut p, Place::Host(t.path().into()), Scope::All)
            .await
            .unwrap();
        p.put(&format!("{CFG}/{file}"), now.as_bytes(), 50);
        let files = helix_files(forge_x.recipe);
        let rules = RestoreRules {
            helix: Some(&files),
            ..Default::default()
        };
        let plan = plan_restore(&mut p, &found, "s", &rules).await.unwrap();
        assert_eq!(plan.left_out.is_empty(), want == backup);
        let mut job = RestoreJob::new(plan, false);
        while job.tick(&mut p).await.unwrap().is_some() {}
        let got = p.read(&format!("{CFG}/{file}")).unwrap();
        assert_eq!(String::from_utf8_lossy(&got), want);
    }
}

/// A FlashForge mod's printer: the database is inside the config folder, beside the mod's own
/// settings.
fn nested_db_printer() -> (MemPrinter, String) {
    let p = MemPrinter::new();
    let db = format!("{CFG}/mod_data/database");
    {
        let mut m = p.m();
        m.files.remove(&format!("{DB}/moonraker-sql.db"));
        m.db_dir = Some(db.clone());
    }
    p.put(&format!("{db}/moonraker-sql.db"), b"history: 42 jobs", 100);
    p.put(&format!("{db}/notes.txt"), b"kept beside it", 100);
    p.put(
        &format!("{CFG}/mod_data/variables.cfg"),
        b"display = 1\n",
        100,
    );
    (p, db)
}

fn config_paths(found: &Found) -> Vec<&str> {
    let of = |f: &&helix_installer_core::backup::FileRecord| f.part == Part::Config;
    let files = found.record.files.iter().filter(of);
    files.map(|f| f.path.as_str()).collect()
}

#[tokio::test]
async fn the_config_part_never_holds_a_database_kept_inside_the_config_folder() {
    let t = tempfile::tempdir().unwrap();
    let (mut p, _) = nested_db_printer();
    let found = back_up(&mut p, Place::Host(t.path().into()), Scope::All)
        .await
        .unwrap();
    assert_eq!(
        config_paths(&found),
        ["macros/start.cfg", "mod_data/variables.cfg", "printer.cfg"]
    );
    assert!(found
        .record
        .files
        .iter()
        .any(|f| f.part == Part::Database && f.path == "moonraker-sql.db"));

    // A config-only backup leaves it out too.
    let s = helix_installer_core::backup::survey(&mut p, &[Part::Config], None, None)
        .await
        .unwrap();
    assert!(
        s.parts[0]
            .files
            .iter()
            .all(|f| !f.path.contains("database")),
        "{s:?}"
    );
}

/// A mod's config folder holds the mod's own tree and HelixScreen's program: the config part
/// leaves both out and keeps the user's config and HelixScreen settings.
#[tokio::test]
async fn the_config_part_leaves_out_software_and_keeps_the_settings_inside_it() {
    let (mut p, _) = nested_db_printer();
    for (path, bytes) in [
        ("mod/.bin/busybox", &b"program"[..]),
        ("mod/macros/start.cfg", b"mod macro"),
        ("mod_data/helixscreen/bin/helix-screen", b"program"),
        ("mod_data/helixscreen/config/settings.json", b"{}"),
        ("modules/user.cfg", b"user"),
    ] {
        p.put(&format!("{CFG}/{path}"), bytes, 100);
    }
    let leave_out = ConfigLeaveOut {
        paths: vec!["mod".into(), "mod_data/helixscreen".into()],
        keep: vec!["mod_data/helixscreen/config/settings.json".into()],
    };
    let s = helix_installer_core::backup::survey(&mut p, &[Part::Config], None, Some(&leave_out))
        .await
        .unwrap();
    let paths: Vec<&str> = s.parts[0].files.iter().map(|f| f.path.as_str()).collect();
    assert_eq!(
        paths,
        [
            "macros/start.cfg",
            "mod_data/helixscreen/config/settings.json",
            "mod_data/variables.cfg",
            "modules/user.cfg",
            "printer.cfg",
        ]
    );
}

#[tokio::test]
async fn a_config_folder_named_database_is_backed_up_when_moonraker_keeps_its_own_elsewhere() {
    let t = tempfile::tempdir().unwrap();
    let mut p = MemPrinter::new();
    p.put(&format!("{CFG}/database/notes.cfg"), b"[include x]\n", 100);
    let found = back_up(&mut p, Place::Host(t.path().into()), Scope::All)
        .await
        .unwrap();
    assert_eq!(
        config_paths(&found),
        ["database/notes.cfg", "macros/start.cfg", "printer.cfg"]
    );
}

#[tokio::test]
async fn a_restore_never_writes_a_database_an_old_backup_holds_as_config() {
    let t = tempfile::tempdir().unwrap();
    let (mut p, db) = nested_db_printer();
    let mut found = back_up(&mut p, Place::Host(t.path().into()), Scope::All)
        .await
        .unwrap();
    let Place::Host(folder) = found.place.clone() else {
        panic!("{found:?}")
    };
    // What a backup taken with the database in its config part holds.
    for name in ["moonraker-sql.db", "notes.txt"] {
        let at = folder.join("config/mod_data/database");
        std::fs::create_dir_all(&at).unwrap();
        std::fs::write(at.join(name), b"from the config part").unwrap();
        let mut f = found.record.files[0].clone();
        f.part = Part::Config;
        f.path = format!("mod_data/database/{name}");
        f.sha256 = sha(b"from the config part");
        f.size = 20;
        found.record.files.push(f);
    }
    let live = format!("{db}/moonraker-sql.db");

    // The config alone: the live database is not touched.
    let mut config_only = found.clone();
    config_only.record.parts = vec![Part::Config];
    config_only.record.files.retain(|f| f.part == Part::Config);
    p.put(&live, b"live: 50 jobs", 5_000);
    restore_all(&mut p, &config_only, false).await.unwrap();
    assert_eq!(p.read(&live).unwrap(), b"live: 50 jobs");
    assert_eq!(
        p.read(&format!("{db}/notes.txt")).unwrap(),
        b"kept beside it"
    );

    // Both parts: the database part's copy is what stays.
    restore_all(&mut p, &found, false).await.unwrap();
    assert_eq!(p.read(&live).unwrap(), b"history: 42 jobs");
}

#[tokio::test]
async fn a_backup_naming_a_path_with_dot_dot_is_refused() {
    let t = tempfile::tempdir().unwrap();
    let mut p = MemPrinter::new();
    let mut found = back_up(&mut p, Place::Host(t.path().into()), Scope::All)
        .await
        .unwrap();
    found.record.files[0].path = "../../etc/shadow".into();
    let err = plan_restore(&mut p, &found, "s", &RestoreRules::default())
        .await
        .unwrap_err();
    assert!(err.contains("outside its"), "{err}");
}

#[tokio::test]
async fn a_restore_short_of_space_says_how_much_it_needs() {
    let t = tempfile::tempdir().unwrap();
    let mut p = MemPrinter::new();
    let found = back_up(&mut p, Place::Host(t.path().into()), Scope::All)
        .await
        .unwrap();
    p.m().free = vec![("/".into(), 1_000), ("/data".into(), 15_000_000)];
    let err = plan_restore(&mut p, &found, "s", &RestoreRules::default())
        .await
        .unwrap_err();
    assert!(
        err.starts_with("This restore needs 20 MB; the printer's /data has 15 MB free"),
        "{err}"
    );
}

/// A COSMOS CC1 keeps its config and database on an /etc overlay with about 110 MB free; a
/// restore of a few hundred KB fits there.
#[tokio::test]
async fn a_small_restore_fits_a_printer_with_little_room_to_spare() {
    let t = tempfile::tempdir().unwrap();
    let mut p = MemPrinter::new();
    let found = back_up(&mut p, Place::Host(t.path().into()), Scope::All)
        .await
        .unwrap();
    p.m().free = vec![("/".into(), 1_000), ("/data".into(), 114_000_000)];
    plan_restore(&mut p, &found, "s", &RestoreRules::default())
        .await
        .unwrap();
}

#[tokio::test]
async fn a_damaged_backup_file_stops_the_restore_and_moonraker_runs_again() {
    let t = tempfile::tempdir().unwrap();
    let mut p = MemPrinter::new();
    let found = back_up(&mut p, Place::Host(t.path().into()), Scope::All)
        .await
        .unwrap();
    let Place::Host(dir) = &found.place else {
        panic!()
    };
    std::fs::write(dir.join("config/printer.cfg"), b"tampered").unwrap();
    // Older on the printer than the backup's copy, so the backup's copy is written back.
    p.put(&format!("{CFG}/printer.cfg"), b"[printer]\n", 50);
    let err = restore_all(&mut p, &found, false).await.unwrap_err();
    assert!(err.contains("is damaged"), "{err}");
    assert!(p.m().running);
}

#[tokio::test]
async fn a_backup_kept_on_the_printer_is_listed_there_and_restores() {
    let mut p = MemPrinter::new();
    let into = format!("{GC}/.helix-backups");
    let found = back_up(&mut p, Place::Printer(into.clone()), Scope::All)
        .await
        .unwrap();
    // The printer copy is never listed as print files to back up next time.
    let again = survey_of(&mut p).await;
    let gc = again.parts.iter().find(|s| s.part == Part::Gcodes).unwrap();
    assert_eq!(gc.files.len(), 2);

    let listed = printer_backups(&mut p, &into, "k1").await;
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].record, found.record);
    p.m().files.remove(&format!("{CFG}/printer.cfg"));
    restore_all(&mut p, &listed[0], false).await.unwrap();
    assert_eq!(
        p.read(&format!("{CFG}/printer.cfg")).unwrap(),
        b"[printer]\nkinematics: corexy\n"
    );
}

#[tokio::test]
async fn a_restore_that_fails_inside_the_database_puts_it_back_before_moonraker_starts() {
    let t = tempfile::tempdir().unwrap();
    let mut p = MemPrinter::new();
    p.put(&format!("{DB}/extra.db"), b"extra", 100);
    let found = back_up(&mut p, Place::Host(t.path().into()), Scope::All)
        .await
        .unwrap();
    // Since the backup: the database moved on, and the extra file went.
    p.put(&format!("{DB}/moonraker-sql.db"), b"current", 200);
    p.m().files.remove(&format!("{DB}/extra.db"));
    p.m().fail_write = Some(format!("{DB}/moonraker-sql.db"));
    p.m().log.clear();

    let err = restore_all(&mut p, &found, false).await.unwrap_err();
    assert!(err.contains("connection reset"), "{err}");
    let db: Vec<(String, Vec<u8>)> = p
        .m()
        .files
        .iter()
        .filter(|(k, _)| k.starts_with(DB))
        .map(|(k, (b, _))| (k.clone(), b.clone()))
        .collect();
    assert_eq!(
        db,
        vec![(format!("{DB}/moonraker-sql.db"), b"current".to_vec())]
    );
    let log = p.m().log.clone();
    let start = log
        .iter()
        .position(|l| l == "start")
        .expect("Moonraker started");
    let undone = log
        .iter()
        .rposition(|l| l.starts_with("rename") || l.starts_with("remove"))
        .unwrap();
    assert!(undone < start, "{log:?}");
}

#[tokio::test]
async fn a_backup_whose_database_part_holds_no_files_is_not_restored() {
    let t = tempfile::tempdir().unwrap();
    let mut p = MemPrinter::new();
    let mut found = back_up(&mut p, Place::Host(t.path().into()), Scope::All)
        .await
        .unwrap();
    found.record.files.retain(|f| f.part != Part::Database);
    p.m().log.clear();
    let err = plan_restore(&mut p, &found, "s", &RestoreRules::default())
        .await
        .unwrap_err();
    assert!(err.contains("holds none of its files"), "{err}");
    assert!(p.m().log.is_empty());
}

#[tokio::test]
async fn an_empty_database_folder_is_refused_and_no_backup_is_made() {
    let mut p = MemPrinter::new();
    p.m().files.retain(|path, _| !path.starts_with(DB));
    let err = helix_installer_core::backup::survey(&mut p, &ALL, None, None)
        .await
        .unwrap_err();
    assert!(err.contains("holds no files"), "{err}");
    // Without the database part, the rest is still backed up.
    let s = helix_installer_core::backup::survey(&mut p, &[Part::Config], None, None).await;
    assert!(s.is_ok(), "{s:?}");
}

#[tokio::test]
async fn a_damaged_file_in_a_backup_on_the_printer_never_replaces_the_printers_copy() {
    let mut p = MemPrinter::new();
    let into = format!("{GC}/.helix-backups");
    back_up(&mut p, Place::Printer(into.clone()), Scope::All)
        .await
        .unwrap();
    let found = printer_backups(&mut p, &into, "k1").await.remove(0);
    let Place::Printer(at) = &found.place else {
        panic!()
    };
    let kept = format!("{at}/config/printer.cfg");
    p.put(&kept, b"[printer]\nkinematics: damaged\n", 100);
    p.put(&format!("{CFG}/printer.cfg"), b"current", 50);
    let err = restore_all(&mut p, &found, false).await.unwrap_err();
    assert!(err.contains("damaged"), "{err}");
    assert_eq!(p.read(&format!("{CFG}/printer.cfg")).unwrap(), b"current");
}

#[tokio::test]
async fn a_backup_on_the_printer_that_fails_leaves_no_unfinished_folder() {
    let mut p = MemPrinter::new();
    let into = format!("{GC}/.helix-backups");
    let s = survey_of(&mut p).await;
    p.m().files.remove(&format!("{GC}/benchy.gcode"));
    let mut job = BackupJob::new(
        &s,
        Scope::All,
        Place::Printer(into.clone()),
        &origin(),
        "run-1",
        1,
    );
    let err = loop {
        match job.tick(&mut p).await {
            Ok(Tick::Working { .. }) => {}
            Ok(Tick::Done(_)) => panic!("a missing file finished the backup"),
            Err(e) => break e,
        }
    };
    assert!(err.contains("benchy"), "{err}");
    let left: Vec<String> = p
        .m()
        .files
        .keys()
        .filter(|k| k.starts_with(&into))
        .cloned()
        .collect();
    assert!(left.is_empty(), "{left:?}");
}

#[tokio::test]
async fn a_backup_is_built_under_a_name_that_carries_its_run() {
    let mut p = MemPrinter::new();
    let into = format!("{GC}/.helix-backups");
    let s = survey_of(&mut p).await;
    let mut job = BackupJob::new(
        &s,
        Scope::All,
        Place::Printer(into.clone()),
        &origin(),
        "run-1765584000-3",
        1_765_584_000,
    );
    while let Ok(Tick::Working { .. }) = job.tick(&mut p).await {}
    let name = format!("{into}/k1-20251213T000000Z");
    let renamed = format!("rename {name}-run-1765584000-3.partial {name}");
    assert!(p.m().log.contains(&renamed), "{:?}", p.m().log);
}

#[tokio::test]
async fn a_journal_moonraker_removes_as_it_stops_does_not_fail_the_backup() {
    let t = tempfile::tempdir().unwrap();
    let mut p = MemPrinter::new();
    let journal = format!("{DB}/moonraker-sql.db-journal");
    p.put(&journal, b"pending", 100);
    p.m().gone_on_stop = Some(journal);
    let found = back_up(&mut p, Place::Host(t.path().into()), Scope::All)
        .await
        .unwrap();
    let db: Vec<&str> = found
        .record
        .files
        .iter()
        .filter(|f| f.part == Part::Database)
        .map(|f| f.path.as_str())
        .collect();
    assert_eq!(db, ["moonraker-sql.db"]);
}

#[tokio::test]
async fn a_database_in_another_format_than_the_printers_is_refused_before_anything_moves() {
    let t = tempfile::tempdir().unwrap();
    let mut p = MemPrinter::new();
    let found = back_up(&mut p, Place::Host(t.path().into()), Scope::All)
        .await
        .unwrap();
    p.m().files.remove(&format!("{DB}/moonraker-sql.db"));
    p.put(&format!("{DB}/data.mdb"), b"lmdb", 100);
    p.m().log.clear();
    let err = plan_restore(&mut p, &found, "20261212T000000Z", &RestoreRules::default())
        .await
        .unwrap_err();
    assert!(err.contains("LMDB"), "{err}");
    assert!(p.m().log.is_empty(), "{:?}", p.m().log);
    assert!(p.read(&format!("{DB}/data.mdb")).is_some());
}

#[cfg(target_os = "linux")]
#[path = "support/script.rs"]
mod script;

/// The tests that run the step's own shell scripts in this computer's shell. Those scripts are for
/// the printers' Linux userland (busybox or GNU `stat`, `df`, `sha256sum`), so they run only where
/// this computer's shell is Linux too.
#[cfg(target_os = "linux")]
mod local_shell {
    use super::*;
    use helix_installer_core::backup::HostDisk;
    use helix_installer_core::facts::Facts;
    use helix_installer_core::manifest::{Login, Manifest};
    use helix_installer_core::run_state::RunState;
    use helix_installer_core::runner::{Event, Input, Prompt, Runner};
    use helix_installer_core::steps::backup::{
        BackupAnswer, BackupHost, BACKUP_FACT, SKIPPED_FACT,
    };
    use helix_installer_core::transport::fake::{
        FakeClock, FakeDrives, FakeFetch, FakeMoonraker, FakeNet, FakeSerial,
    };
    use helix_installer_core::transport::{
        Env, ExecOutput, Host, JobChunk, RemoteJob, Ssh, SshSession, TransportError,
    };
    use serde_json::json;
    use std::path::PathBuf;
    use std::time::Duration;

    // ---------------------------------------------------------------------------------------------
    // The steps through the runner, the printer a folder on this computer.

    /// Runs every command with `sh` on this computer, with `bin` first on the PATH (where a test
    /// puts a `df` that reports what it is told).
    #[derive(Clone)]
    struct LocalSsh {
        bin: PathBuf,
        /// The processes the printer's scripts see in place of this computer's `/proc`; `None`
        /// shows them the real ones.
        proc: Option<PathBuf>,
        commands: Arc<Mutex<Vec<String>>>,
    }

    struct LocalSession(LocalSsh);

    #[async_trait]
    impl Ssh for LocalSsh {
        async fn connect(
            &self,
            _host: &Host,
            _login: &Login,
        ) -> Result<Box<dyn SshSession>, TransportError> {
            Ok(Box::new(LocalSession(self.clone())))
        }
    }

    #[async_trait]
    impl SshSession for LocalSession {
        async fn exec(
            &mut self,
            cmd: &str,
            stdin: Option<&[u8]>,
            _timeout: Duration,
        ) -> Result<ExecOutput, TransportError> {
            use std::io::Write;
            lock(&self.0.commands).push(cmd.into());
            let path = format!(
                "{}:{}",
                self.0.bin.display(),
                std::env::var("PATH").unwrap_or_default()
            );
            let cmd = match &self.0.proc {
                Some(p) => cmd
                    .replace("'/proc'", &format!("'{}'", p.display()))
                    .replace(
                        " /proc/[0-9]*/comm",
                        &format!(" {}/[0-9]*/comm", p.display()),
                    ),
                None => cmd.into(),
            };
            let mut child = std::process::Command::new("sh")
                .arg("-c")
                .arg(cmd)
                .env("PATH", path)
                .stdin(std::process::Stdio::piped())
                .stdout(std::process::Stdio::piped())
                .stderr(std::process::Stdio::piped())
                .spawn()
                .map_err(|e| TransportError::Io(e.to_string()))?;
            if let Some(b) = stdin {
                let _ = child.stdin.take().unwrap().write_all(b);
            }
            let out = child
                .wait_with_output()
                .map_err(|e| TransportError::Io(e.to_string()))?;
            Ok(ExecOutput {
                stdout: String::from_utf8_lossy(&out.stdout).into(),
                stderr: String::from_utf8_lossy(&out.stderr).into(),
                exit: out.status.code().unwrap_or(-1),
            })
        }
        async fn upload(&mut self, local: &Path, remote: &str) -> Result<(), TransportError> {
            std::fs::copy(local, remote)
                .map(drop)
                .map_err(|e| TransportError::Io(e.to_string()))
        }
        async fn download(&mut self, remote: &str, local: &Path) -> Result<u64, TransportError> {
            std::fs::copy(remote, local).map_err(|e| TransportError::Io(e.to_string()))
        }
        async fn spawn_detached(
            &mut self,
            cmd: &str,
            _sudo: Option<&str>,
        ) -> Result<RemoteJob, TransportError> {
            Err(TransportError::Protocol(format!("no jobs here: {cmd}")))
        }
        async fn read_job(&mut self, _j: &RemoteJob, _o: u64) -> Result<JobChunk, TransportError> {
            Err(TransportError::Protocol("no jobs here".into()))
        }
    }

    /// Free space by folder: the longest matching prefix wins, else plenty.
    struct Disk(Vec<(PathBuf, u64)>);

    impl HostDisk for Disk {
        fn free_bytes(&self, dir: &Path) -> std::io::Result<u64> {
            Ok(self
                .0
                .iter()
                .filter(|(p, _)| dir.starts_with(p))
                .max_by_key(|(p, _)| p.as_os_str().len())
                .map_or(1_000_000_000_000, |(_, f)| *f))
        }
    }

    struct Lab {
        _tmp: tempfile::TempDir,
        printer: PathBuf,
        backups: PathBuf,
        other: PathBuf,
        bin: PathBuf,
        moonraker: Arc<FakeMoonraker>,
        ssh: LocalSsh,
    }

    const ADDR: &str = "192.168.1.50";

    impl Lab {
        fn new() -> Lab {
            let tmp = tempfile::tempdir().unwrap();
            let printer = tmp.path().join("printer_data");
            for d in ["config", "gcodes/sub", "database"] {
                std::fs::create_dir_all(printer.join(d)).unwrap();
            }
            std::fs::write(printer.join("config/printer.cfg"), "[printer]\n").unwrap();
            std::fs::write(printer.join("gcodes/sub/cube.gcode"), "G28\n").unwrap();
            std::fs::write(printer.join("database/moonraker-sql.db"), "history").unwrap();
            let bin = tmp.path().join("bin");
            std::fs::create_dir(&bin).unwrap();
            let proc = tmp.path().join("proc");
            std::fs::create_dir(&proc).unwrap();
            std::fs::create_dir_all(tmp.path().join("app/backups")).unwrap();
            let moonraker = Arc::new(FakeMoonraker::new());
            let roots = json!([
                {"name": "config", "path": printer.join("config")},
                {"name": "gcodes", "path": printer.join("gcodes")},
            ]);
            moonraker.set_json(ADDR, "/server/files/roots", roots);
            moonraker.set_json(ADDR, "/server/info", json!({"moonraker_version": "v0.9.3"}));
            let lab = Lab {
                backups: tmp.path().join("app/backups"),
                other: tmp.path().join("external"),
                printer,
                bin: bin.clone(),
                _tmp: tmp,
                moonraker,
                ssh: LocalSsh {
                    bin,
                    proc: Some(proc),
                    commands: Arc::default(),
                },
            };
            lab.print_state("standby");
            lab.local_query(None, None);
            lab.moonraker_has_open(&lab.printer.join("database"));
            lab
        }

        /// What curl and wget on the printer get from Moonraker's `print_stats` query; `None`
        /// fails, as when the tool is missing or Moonraker refuses this host.
        fn local_query(&self, curl: Option<&str>, wget: Option<&str>) {
            for (tool, state) in [("curl", curl), ("wget", wget)] {
                let body = match state {
                Some(s) => format!(
                    "#!/bin/sh\necho '{{\"result\": {{\"status\": {{\"print_stats\": {{\"state\": \"{s}\"}}}}}}}}'\n"
                ),
                None => "#!/bin/sh\nexit 7\n".into(),
            };
                let path = self.bin.join(tool);
                super::script::write_script(&path, &body);
            }
        }

        /// What Moonraker's `print_stats` query says the printer is doing.
        fn print_state(&self, state: &str) {
            self.moonraker.set_json(
                ADDR,
                "/printer/objects/query?print_stats",
                json!({"status": {"print_stats": {"state": state}}}),
            );
        }

        /// The printer's `df` reports `free_kb` available for every folder.
        fn printer_free_kb(&self, free_kb: u64) {
            let df = self.bin.join("df");
            super::script::write_script(
                &df,
                &format!(
                    "#!/bin/sh\necho 'Filesystem 1024-blocks Used Available Capacity Mounted on'\n\
                 echo \"/dev/mmcblk0p7 9999999 1 {free_kb} 1% /\"\n"
                ),
            );
        }

        fn env(&self) -> Env {
            Env {
                moonraker: self.moonraker.clone(),
                ssh: Arc::new(self.ssh.clone()),
                drives: Arc::new(FakeDrives::new()),
                fetch: Arc::new(FakeFetch::new()),
                clock: Arc::new(FakeClock::new()),
                net: Arc::new(FakeNet::new()),
                serial: Arc::new(FakeSerial::new()),
            }
        }

        fn service(&self) -> Value {
            let log = self.printer.join("service.log");
            json!({
                "stop": format!("echo stop >> '{}'; {}", log.display(), self.moonraker_ends()),
                "start": format!("echo start >> '{}'; {}", log.display(), self.moonraker_begins()),
            })
        }

        /// The process whose files `moonraker_has_open` lists.
        fn moonraker_process(&self) -> PathBuf {
            self.ssh.proc.as_ref().unwrap().join("700")
        }

        /// What a stop and a start of Moonraker do to its process.
        fn moonraker_ends(&self) -> String {
            let proc = self.ssh.proc.as_ref().unwrap().display().to_string();
            format!("mv '{proc}/700' '{proc}/stopped'")
        }

        /// A stop command that Moonraker does not follow.
        fn ignored_stop(&self) -> String {
            format!(
                "echo stop >> '{}'",
                self.printer.join("service.log").display()
            )
        }

        fn moonraker_begins(&self) -> String {
            let proc = self.ssh.proc.as_ref().unwrap().display().to_string();
            format!("[ ! -d '{proc}/stopped' ] || mv '{proc}/stopped' '{proc}/700'")
        }

        fn runner(&self, recipe: Value, disk: Disk) -> Runner {
            let state = RunState::new("run-1", "k1", "r", Host::new(ADDR), Facts::new());
            self.runner_from(recipe, disk, state)
        }

        /// A runner for a saved run, as the app makes when it is opened again: nothing of the
        /// earlier session is held.
        fn runner_from(&self, recipe: Value, disk: Disk, state: RunState) -> Runner {
            let m: Manifest = serde_json::from_value(json!({
                "manifest_version": 1,
                "min_app_version": "0.2.0",
                "printers": [{
                    "id": "k1",
                    "name": "Creality K1",
                    "identify": [{ "model": "K1" }],
                    "recipes": [{ "when": { "state": "stock" }, "recipe": "r" }],
                    "restore": "r",
                    "fallback": { "refuse": true, "doc": "https://helixscreen.org/guide/" }
                }],
                "artifacts": {},
                "recipes": { "r": recipe }
            }))
            .unwrap();
            Runner::new(self.env(), Arc::new(m), state).with_backups(BackupHost {
                dir: self.backups.clone(),
                disk: Arc::new(disk),
                folders_file: Some(self.backups.with_file_name("backup-folders.json")),
            })
        }

        fn backup_recipe(&self, targets: Value) -> Value {
            let printer_dir = if targets.to_string().contains("printer") {
                json!(".helix-backups")
            } else {
                Value::Null
            };
            json!([
                {"type": "ssh_login", "logins": [{"user": "root", "password": "pw"}]},
                {"type": "backup", "parts": ["database", "config", "gcodes"], "targets": targets,
                 "printer_dir": printer_dir, "moonraker": self.service()},
            ])
        }
    }

    async fn settle(r: &mut Runner, input: Option<Input>) -> Event {
        let mut ev = r.advance(input).await;
        for _ in 0..200 {
            match ev {
                Event::Progress { .. } => ev = r.advance(None).await,
                other => return other,
            }
        }
        panic!("runner kept reporting progress");
    }

    fn answer(target: &str, scope: &str, folder: Option<&Path>, skip: bool) -> Input {
        let a: BackupAnswer = serde_json::from_value(json!({
            "target": target, "scope": scope, "skip": skip,
            "folder": folder.map(|f| f.display().to_string()),
        }))
        .unwrap();
        Input::Backup(a)
    }

    fn backup_prompt(ev: &Event) -> Value {
        match ev {
            Event::NeedInput(p @ Prompt::Backup(_)) => serde_json::to_value(p).unwrap(),
            other => panic!("expected the backup prompt, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn short_on_this_computer_refuses_with_the_numbers_then_another_folder_works() {
        let lab = Lab::new();
        let disk = Disk(vec![(lab.backups.clone(), 15_000_000)]);
        let mut r = lab.runner(lab.backup_recipe(json!(["computer"])), disk);

        let p = backup_prompt(&settle(&mut r, None).await);
        assert_eq!(p["computer"]["free_bytes"], 15_000_000);
        assert!(p["printer"].is_null() && p["printer_note"].is_null(), "{p}");

        let p = backup_prompt(&settle(&mut r, Some(answer("computer", "all", None, false))).await);
        assert_eq!(
            p["short"],
            "This backup needs 20 MB; the folder has 15 MB free"
        );
        assert_eq!(
            std::fs::read_dir(&lab.backups).unwrap().count(),
            0,
            "nothing was copied"
        );

        let ev = settle(
            &mut r,
            Some(answer("computer", "all", Some(&lab.other), false)),
        )
        .await;
        assert!(matches!(ev, Event::Done), "{ev:?}");
        let found = host_backups(&lab.other, "k1");
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].record.files.len(), 3);
        assert_eq!(
            r.state().facts[BACKUP_FACT],
            json!(found[0].place.describe())
        );
        let service = std::fs::read_to_string(lab.printer.join("service.log")).unwrap();
        assert_eq!(service, "stop\nstart\n");
    }

    #[tokio::test]
    async fn continuing_without_a_backup_takes_the_checkbox_and_is_logged() {
        let lab = Lab::new();
        let disk = Disk(vec![(lab.backups.clone(), 1)]);
        let mut r = lab.runner(lab.backup_recipe(json!(["computer"])), disk);
        backup_prompt(&settle(&mut r, None).await);
        let ev = settle(&mut r, Some(answer("computer", "all", None, true))).await;
        assert!(matches!(ev, Event::Done), "{ev:?}");
        assert_eq!(r.state().facts[SKIPPED_FACT], json!(true));
        assert!(r
            .state()
            .log
            .iter()
            .any(|e| e.text.contains("went on without a backup")));
        assert!(r.state().finish_notes.iter().any(|n| n.warn));
        assert_eq!(std::fs::read_dir(&lab.backups).unwrap().count(), 0);
    }

    #[tokio::test]
    async fn a_recipe_that_wipes_the_printer_never_offers_a_copy_on_it() {
        let lab = Lab::new();
        lab.printer_free_kb(50_000_000);
        let mut r = lab.runner(lab.backup_recipe(json!(["computer"])), Disk(vec![]));
        let p = backup_prompt(&settle(&mut r, None).await);
        assert!(p["printer"].is_null(), "{p}");
        let p = backup_prompt(&settle(&mut r, Some(answer("printer", "all", None, false))).await);
        assert!(p["short"].as_str().unwrap().contains("no room"), "{p}");
        assert!(!lab.printer.join("gcodes/.helix-backups").exists());
    }

    #[tokio::test]
    async fn short_on_the_printer_is_not_offered_and_says_why() {
        let lab = Lab::new();
        lab.printer_free_kb(1_000);
        let mut r = lab.runner(
            lab.backup_recipe(json!(["computer", "printer"])),
            Disk(vec![]),
        );
        let p = backup_prompt(&settle(&mut r, None).await);
        assert!(p["printer"].is_null(), "{p}");
        assert_eq!(
            p["printer_note"],
            "This backup needs 200 MB; the printer has 1.0 MB free"
        );
    }

    #[tokio::test]
    async fn with_room_on_the_printer_the_backup_can_stay_there() {
        let lab = Lab::new();
        lab.printer_free_kb(50_000_000);
        let mut r = lab.runner(
            lab.backup_recipe(json!(["computer", "printer"])),
            Disk(vec![]),
        );
        let p = backup_prompt(&settle(&mut r, None).await);
        assert_eq!(
            p["printer"]["location"],
            json!(format!(
                "{}/.helix-backups",
                lab.printer.join("gcodes").display()
            ))
        );
        let ev = settle(&mut r, Some(answer("printer", "all", None, false))).await;
        assert!(matches!(ev, Event::Done), "{ev:?}");
        let kept = std::fs::read_dir(lab.printer.join("gcodes/.helix-backups"))
            .unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .collect::<Vec<_>>();
        assert_eq!(kept.len(), 1, "{kept:?}");
        assert!(!kept[0].ends_with(".partial"));
        assert!(lab
            .printer
            .join("gcodes/.helix-backups")
            .join(&kept[0])
            .join("database/moonraker-sql.db")
            .is_file());
        let notes = &r.state().finish_notes;
        assert_eq!(notes.len(), 1, "{notes:?}");
        assert!(notes[0].on_printer, "{notes:?}");
        assert!(notes[0].text.ends_with("on your printer"), "{notes:?}");
    }

    #[tokio::test]
    async fn a_stopped_backup_leaves_nothing_on_the_printer() {
        let lab = Lab::new();
        lab.printer_free_kb(50_000_000);
        let mut recipe = lab.backup_recipe(json!(["computer", "printer"]));
        // Without the database Moonraker is never stopped, so a stop can come at any file.
        recipe[1]["parts"] = json!(["config", "gcodes"]);
        // More files than one advance copies.
        for i in 0..84 {
            std::fs::write(lab.printer.join(format!("gcodes/part{i}.gcode")), "G28").unwrap();
        }
        let mut r = lab.runner(recipe, Disk(vec![]));
        settle(&mut r, None).await;
        let kept = lab.printer.join("gcodes/.helix-backups");
        let partial = || {
            std::fs::read_dir(&kept).is_ok_and(|d| {
                d.flatten()
                    .any(|e| e.file_name().to_string_lossy().ends_with(".partial"))
            })
        };
        let mut ev = r.advance(Some(answer("printer", "all", None, false))).await;
        for _ in 0..50 {
            if partial() && r.state().moonraker_stopped.is_none() {
                break;
            }
            assert!(matches!(ev, Event::Progress { .. }), "{ev:?}");
            ev = r.advance(None).await;
        }
        assert!(partial(), "the copy is under way");
        r.live().ask_stop();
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
        assert!(!partial(), "the unfinished copy is gone");
        assert!(r.state().finish_notes.is_empty());
    }

    #[tokio::test]
    async fn a_backup_then_a_restore_through_the_runner_puts_the_printer_back() {
        let lab = Lab::new();
        let mut r = lab.runner(lab.backup_recipe(json!(["computer"])), Disk(vec![]));
        backup_prompt(&settle(&mut r, None).await);
        let ev = settle(&mut r, Some(answer("computer", "all", None, false))).await;
        assert!(matches!(ev, Event::Done), "{ev:?}");
        let note = &r.state().finish_notes[0];
        let folder = note.path.as_deref().expect("the backup folder");
        assert!(std::path::Path::new(folder).is_dir(), "{note:?}");
        assert!(
            !note.text.contains(folder),
            "the folder is shown on its own: {note:?}"
        );

        // A reset: fresh database, config gone.
        std::fs::write(lab.printer.join("database/moonraker-sql.db"), "fresh").unwrap();
        std::fs::remove_file(lab.printer.join("config/printer.cfg")).unwrap();

        let restore = json!([
            {"type": "ssh_login", "logins": [{"user": "root", "password": "pw"}]},
            {"type": "restore_backup", "moonraker": lab.service(), "commits": true},
        ]);
        let mut r = lab.runner(restore, Disk(vec![]));
        let ev = settle(&mut r, None).await;
        let Event::NeedInput(Prompt::ChooseBackup { backups }) = &ev else {
            panic!("{ev:?}")
        };
        assert_eq!(backups.len(), 1);
        assert!(
            backups[0]
                .detail
                .contains(" on this computer: print history and settings"),
            "{:?}",
            backups[0]
        );
        assert!(
            !backups[0].detail.contains("this run"),
            "made by an earlier run"
        );
        assert!(!r.state().committed, "choosing a backup changes nothing");
        let ev = settle(&mut r, Some(Input::Choice(backups[0].value.clone()))).await;
        assert!(matches!(ev, Event::Done), "{ev:?}");
        assert!(r.state().committed);
        let db = lab.printer.join("database");
        assert_eq!(
            std::fs::read_to_string(db.join("moonraker-sql.db")).unwrap(),
            "history"
        );
        assert_eq!(kept_aside(&lab), Vec::<String>::new());
        assert!(r.state().kept_db.is_empty());
        let note = &r.state().finish_notes.last().unwrap().text;
        assert!(!note.contains(BEFORE_RESTORE), "{note}");
        assert_eq!(
            std::fs::read_to_string(lab.printer.join("config/printer.cfg")).unwrap(),
            "[printer]\n"
        );
    }

    /// Backs the printer up onto itself and returns the folder the backup is in.
    async fn backed_up_on_printer(lab: &Lab) -> PathBuf {
        lab.printer_free_kb(50_000_000);
        let recipe = lab.backup_recipe(json!(["computer", "printer"]));
        let mut r = lab.runner(recipe, Disk(vec![]));
        backup_prompt(&settle(&mut r, None).await);
        let ev = settle(&mut r, Some(answer("printer", "all", None, false))).await;
        assert!(matches!(ev, Event::Done), "{ev:?}");
        let shown = r.state().finish_notes[0].path.clone().unwrap();
        let folder = PathBuf::from(shown.trim_end_matches(" on the printer"));
        assert!(folder.join(RECORD_NAME).is_file(), "{}", folder.display());
        folder
    }

    fn put_back_recipe(lab: &Lab) -> Value {
        json!([
            {"type": "ssh_login", "logins": [{"user": "root", "password": "pw"}]},
            {"type": "restore_backup", "moonraker": lab.service(), "commits": true,
             "printer_dir": ".helix-backups"},
        ])
    }

    /// Puts back the listed backup whose detail contains `where_`, and returns how it ended.
    async fn put_back_from(lab: &Lab, where_: &str) -> (Runner, Event) {
        std::fs::write(lab.printer.join("database/moonraker-sql.db"), "fresh").unwrap();
        std::fs::remove_file(lab.printer.join("config/printer.cfg")).unwrap();
        let mut r = lab.runner(put_back_recipe(lab), Disk(vec![]));
        let ev = settle(&mut r, None).await;
        let Event::NeedInput(Prompt::ChooseBackup { backups }) = &ev else {
            panic!("{ev:?}")
        };
        let pick = backups
            .iter()
            .find(|b| b.detail.contains(where_))
            .unwrap_or_else(|| panic!("no backup {where_}: {backups:?}"));
        let ev = settle(&mut r, Some(Input::Choice(pick.value.clone()))).await;
        (r, ev)
    }

    fn copy_dir(from: &Path, to: &Path) {
        let ok = std::process::Command::new("cp")
            .arg("-R")
            .arg(from)
            .arg(to)
            .status()
            .unwrap()
            .success();
        assert!(ok);
    }

    #[tokio::test]
    async fn a_put_back_from_the_printer_deletes_that_backup_there_and_nothing_else() {
        let lab = Lab::new();
        let folder = backed_up_on_printer(&lab).await;
        let other = folder.with_file_name("k1-20200101T000000Z");
        copy_dir(&folder, &other);
        let record = other.join(RECORD_NAME);
        let mut older: Value = serde_json::from_slice(&std::fs::read(&record).unwrap()).unwrap();
        older["created_unix"] = json!(1_577_836_800);
        std::fs::write(&record, older.to_string()).unwrap();

        let (r, ev) = put_back_from(&lab, "on the printer").await;
        assert!(matches!(ev, Event::Done), "{ev:?}");
        assert_eq!(
            std::fs::read_to_string(lab.printer.join("database/moonraker-sql.db")).unwrap(),
            "history"
        );
        assert!(!folder.exists(), "the restored backup is deleted");
        assert!(other.join(RECORD_NAME).is_file(), "another backup stays");
        let notes = &r.state().finish_notes;
        let deleted = notes
            .iter()
            .find(|n| n.text.contains("deleted"))
            .unwrap_or_else(|| panic!("{notes:?}"));
        assert!(!deleted.warn, "{deleted:?}");
        assert!(
            notes.iter().all(|n| n.path.is_none()),
            "no copy on this computer to point at: {notes:?}"
        );
    }

    #[tokio::test]
    async fn a_put_back_from_the_printer_keeps_the_copy_on_this_computer_and_says_where() {
        let lab = Lab::new();
        let folder = backed_up_on_printer(&lab).await;
        let copy = lab.backups.join(folder.file_name().unwrap());
        copy_dir(&folder, &copy);

        let (r, ev) = put_back_from(&lab, "on the printer").await;
        assert!(matches!(ev, Event::Done), "{ev:?}");
        assert!(!folder.exists());
        assert!(copy.join(RECORD_NAME).is_file(), "the computer copy stays");
        let notes = &r.state().finish_notes;
        let shown = notes.iter().find_map(|n| n.path.clone());
        assert_eq!(shown, Some(copy.display().to_string()), "{notes:?}");
        assert!(notes.iter().all(|n| !n.on_printer), "{notes:?}");
    }

    #[tokio::test]
    async fn a_put_back_from_this_computer_deletes_nothing_on_the_printer() {
        let lab = Lab::new();
        let folder = backed_up_on_printer(&lab).await;
        copy_dir(&folder, &lab.backups.join(folder.file_name().unwrap()));

        let (r, ev) = put_back_from(&lab, "on this computer").await;
        assert!(matches!(ev, Event::Done), "{ev:?}");
        assert!(
            folder.join(RECORD_NAME).is_file(),
            "the printer's backup stays"
        );
        let notes = &r.state().finish_notes;
        assert!(
            notes.iter().all(|n| !n.text.contains("deleted")),
            "{notes:?}"
        );
    }

    #[tokio::test]
    async fn a_put_back_that_fails_keeps_the_backup_on_the_printer() {
        let lab = Lab::new();
        let folder = backed_up_on_printer(&lab).await;
        std::fs::write(folder.join("config/printer.cfg"), "[damaged]\n").unwrap();

        let (r, ev) = put_back_from(&lab, "on the printer").await;
        assert!(matches!(&ev, Event::Failed { .. }), "{ev:?}");
        assert!(folder.join(RECORD_NAME).is_file(), "the backup stays");
        assert!(r
            .state()
            .finish_notes
            .iter()
            .all(|n| !n.text.contains("deleted")));
    }

    #[tokio::test]
    async fn a_backup_of_one_firmware_is_marked_and_refused_on_the_other() {
        let lab = Lab::new();
        let mut recipe = lab.backup_recipe(json!(["computer"]));
        recipe[1]["firmware"] = json!("ZMOD");
        let mut r = lab.runner(recipe, Disk(vec![]));
        backup_prompt(&settle(&mut r, None).await);
        let ev = settle(&mut r, Some(answer("computer", "all", None, false))).await;
        assert!(matches!(ev, Event::Done), "{ev:?}");
        let restore = |firmware: &str| {
            json!([
                {"type": "ssh_login", "logins": [{"user": "root", "password": "pw"}]},
                {"type": "restore_backup", "moonraker": lab.service(), "commits": true,
                 "firmware": firmware},
            ])
        };
        for (here, fits) in [("ZMOD", true), ("Forge-X", false)] {
            let mut r = lab.runner(restore(here), Disk(vec![]));
            let ev = settle(&mut r, None).await;
            let Event::NeedInput(Prompt::ChooseBackup { backups }) = &ev else {
                panic!("{ev:?}")
            };
            let warned = backups[0].other_printer.as_deref().unwrap_or_default();
            assert_eq!(warned.contains("Taken on ZMOD"), !fits, "{warned}");
            let ev = settle(&mut r, Some(Input::Choice(backups[0].value.clone()))).await;
            assert_eq!(matches!(ev, Event::Done), fits, "{here}: {ev:?}");
            assert_eq!(r.state().committed, fits);
        }
    }

    #[tokio::test]
    async fn a_restore_leaves_files_that_match_the_backup_alone_even_when_it_cannot_write_them() {
        // A QIDI keeps a root-owned MCU_ID.cfg in the config folder that its login cannot write.
        use std::os::unix::fs::PermissionsExt;
        let lab = Lab::new();
        std::fs::write(lab.printer.join("config/mcu_id.cfg"), "[mcu]\n").unwrap();
        let mut r = lab.runner(lab.backup_recipe(json!(["computer"])), Disk(vec![]));
        backup_prompt(&settle(&mut r, None).await);
        let ev = settle(&mut r, Some(answer("computer", "all", None, false))).await;
        assert!(matches!(ev, Event::Done), "{ev:?}");

        let locked = lab.printer.join("config/mcu_id.cfg");
        std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o444)).unwrap();
        std::fs::write(lab.printer.join("database/moonraker-sql.db"), "fresh").unwrap();
        std::fs::remove_file(lab.printer.join("config/printer.cfg")).unwrap();

        let restore = json!([
            {"type": "ssh_login", "logins": [{"user": "root", "password": "pw"}]},
            {"type": "restore_backup", "moonraker": lab.service(), "commits": true},
        ]);
        let mut r = lab.runner(restore, Disk(vec![]));
        let Event::NeedInput(Prompt::ChooseBackup { backups }) = settle(&mut r, None).await else {
            panic!("no backup listed")
        };
        let ev = settle(&mut r, Some(Input::Choice(backups[0].value.clone()))).await;
        std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o644)).unwrap();
        assert!(matches!(ev, Event::Done), "{ev:?}");
        assert_eq!(
            std::fs::read_to_string(lab.printer.join("config/printer.cfg")).unwrap(),
            "[printer]\n"
        );
        assert_eq!(
            std::fs::read_to_string(lab.printer.join("database/moonraker-sql.db")).unwrap(),
            "history"
        );
    }

    /// The database is renamed away before its new files are written, so their owner and mode come
    /// from the copies kept aside.
    #[tokio::test]
    async fn restored_database_files_keep_the_mode_of_the_ones_they_replace() {
        use std::os::unix::fs::PermissionsExt;
        let lab = Lab::new();
        let db = lab.printer.join("database/moonraker-sql.db");
        let wal = lab.printer.join("database/moonraker-sql.db-wal");
        std::fs::write(&wal, "journal").unwrap();
        let mut r = restore_started_after(&lab, lab.service(), || {
            std::fs::remove_file(&wal).unwrap();
            std::fs::set_permissions(&db, std::fs::Permissions::from_mode(0o606)).unwrap();
        })
        .await;
        let ev = settle(&mut r, None).await;
        assert!(matches!(ev, Event::Done), "{ev:?}");
        for file in [&db, &wal] {
            let mode = std::fs::metadata(file).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o606, "{}: {mode:o}", file.display());
        }
    }

    #[tokio::test]
    async fn a_restored_file_keeps_the_mode_of_the_file_it_replaces() {
        use std::os::unix::fs::PermissionsExt;
        let lab = Lab::new();
        let cfg = lab.printer.join("config/printer.cfg");
        let mut r = restore_started_after(&lab, lab.service(), || {
            // Changed since the backup, but older, so it is written back without a question.
            std::fs::write(&cfg, "[printer]\nchanged\n").unwrap();
            let old = std::time::SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(1_000_000);
            let f = std::fs::File::options().write(true).open(&cfg).unwrap();
            f.set_modified(old).unwrap();
            f.set_permissions(std::fs::Permissions::from_mode(0o640))
                .unwrap();
        })
        .await;
        let ev = settle(&mut r, None).await;
        assert!(matches!(ev, Event::Done), "{ev:?}");
        assert_eq!(std::fs::read_to_string(&cfg).unwrap(), "[printer]\n");
        let mode = std::fs::metadata(&cfg).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o640, "{mode:o}");
    }

    #[tokio::test]
    async fn a_backup_taken_earlier_in_the_run_says_so() {
        let lab = Lab::new();
        let mut steps = lab.backup_recipe(json!(["computer"]));
        steps
            .as_array_mut()
            .unwrap()
            .push(json!({"type": "restore_backup", "moonraker": lab.service(), "commits": true}));
        let mut r = lab.runner(steps, Disk(vec![]));
        backup_prompt(&settle(&mut r, None).await);
        let ev = settle(&mut r, Some(answer("computer", "all", None, false))).await;
        let Event::NeedInput(Prompt::ChooseBackup { backups }) = &ev else {
            panic!("{ev:?}")
        };
        assert_eq!(backups.len(), 1, "{backups:?}");
        assert!(
            backups[0].detail.ends_with(". Taken earlier in this run"),
            "{backups:?}"
        );
        assert_eq!(backups[0].printer_name, "Creality K1");
    }

    #[tokio::test]
    async fn a_restore_with_no_backup_is_refused_and_changes_nothing() {
        let lab = Lab::new();
        let restore = json!([
            {"type": "ssh_login", "logins": [{"user": "root", "password": "pw"}]},
            {"type": "restore_backup", "moonraker": lab.service(), "commits": true},
        ]);
        let mut r = lab.runner(restore, Disk(vec![]));
        let ev = settle(&mut r, None).await;
        assert!(
            matches!(&ev, Event::Refused { reason, .. } if reason.contains("no backup")),
            "{ev:?}"
        );
        assert!(!r.state().committed);
        assert!(!lab.printer.join("service.log").exists());
    }

    #[tokio::test]
    async fn a_printing_or_paused_printer_is_refused_before_moonraker_is_touched() {
        for state in ["printing", "paused"] {
            let lab = Lab::new();
            lab.print_state(state);
            let mut r = lab.runner(lab.backup_recipe(json!(["computer"])), Disk(vec![]));
            let ev = settle(&mut r, None).await;
            assert!(
                matches!(&ev, Event::Failed { reason, .. } if reason.contains(state)),
                "{state}: {ev:?}"
            );
            assert!(!lab.printer.join("service.log").exists(), "{state}");

            let restore = json!([
                {"type": "ssh_login", "logins": [{"user": "root", "password": "pw"}]},
                {"type": "restore_backup", "moonraker": lab.service(), "commits": true},
            ]);
            let mut r = lab.runner(restore, Disk(vec![]));
            let ev = settle(&mut r, None).await;
            assert!(
                matches!(&ev, Event::Failed { reason, .. } if reason.contains(state)),
                "{state}: {ev:?}"
            );
            assert!(!r.state().committed);
        }
    }

    #[tokio::test]
    async fn klipper_that_is_not_ready_answers_with_no_print_state_and_still_backs_up() {
        // A host with no printer attached: Klipper is in `error`, and Moonraker answers the
        // print_stats query with an empty object on the printer and from this computer.
        for (klippy, backs_up) in [("error", true), ("ready", false)] {
            let lab = Lab::new();
            let empty = lab.bin.join("curl");
            std::fs::write(
                &empty,
                "#!/bin/sh\necho '{\"result\": {\"status\": {\"print_stats\": {}}}}'\n",
            )
            .unwrap();
            lab.moonraker.set_json(
                ADDR,
                "/printer/objects/query?print_stats",
                json!({"status": {"print_stats": {}}}),
            );
            lab.moonraker
                .set_json(ADDR, "/server/info", json!({"klippy_state": klippy}));
            let mut r = lab.runner(lab.backup_recipe(json!(["computer"])), Disk(vec![]));
            let ev = settle(&mut r, None).await;
            if backs_up {
                backup_prompt(&ev);
            } else {
                assert!(matches!(&ev, Event::Failed { .. }), "{klippy}: {ev:?}");
            }
        }
    }

    #[tokio::test]
    async fn the_print_state_is_read_on_the_printer_first_with_curl_or_wget() {
        // This computer is told the printer is idle; the printer itself says otherwise.
        for (curl, wget) in [(Some("printing"), None), (None, Some("paused"))] {
            let lab = Lab::new();
            lab.local_query(curl, wget);
            let mut r = lab.runner(lab.backup_recipe(json!(["computer"])), Disk(vec![]));
            let ev = settle(&mut r, None).await;
            let state = curl.or(wget).unwrap();
            assert!(
                matches!(&ev, Event::Failed { reason, .. } if reason.contains(state)),
                "{state}: {ev:?}"
            );
            assert!(!lab.printer.join("service.log").exists());
        }

        // Read on the printer, an idle answer is enough when this computer cannot ask.
        let lab = Lab::new();
        lab.local_query(Some("standby"), None);
        lab.moonraker
            .script_json(ADDR, "/printer/objects/query?print_stats", vec![None; 10]);
        lab.moonraker
            .script_json(ADDR, "/server/info", vec![None; 10]);
        let mut r = lab.runner(lab.backup_recipe(json!(["computer"])), Disk(vec![]));
        backup_prompt(&settle(&mut r, None).await);
    }

    #[tokio::test]
    async fn a_print_started_while_the_user_chose_stops_the_backup_before_moonraker_stops() {
        let lab = Lab::new();
        let mut r = lab.runner(lab.backup_recipe(json!(["computer"])), Disk(vec![]));
        backup_prompt(&settle(&mut r, None).await);
        lab.print_state("printing");
        let ev = settle(&mut r, Some(answer("computer", "all", None, false))).await;
        assert!(
            matches!(&ev, Event::Failed { reason, .. } if reason.contains("printing")),
            "{ev:?}"
        );
        assert!(!lab.printer.join("service.log").exists());
        assert!(host_backups(&lab.backups, "k1").is_empty());
    }

    #[tokio::test]
    async fn an_idle_printer_backs_up_in_every_state_that_is_not_a_print() {
        for state in ["standby", "complete", "cancelled", "error"] {
            let lab = Lab::new();
            lab.print_state(state);
            let mut r = lab.runner(lab.backup_recipe(json!(["computer"])), Disk(vec![]));
            backup_prompt(&settle(&mut r, None).await);
            let ev = settle(&mut r, Some(answer("computer", "all", None, false))).await;
            assert!(matches!(ev, Event::Done), "{state}: {ev:?}");
        }
    }

    #[tokio::test]
    async fn a_login_with_passwordless_sudo_stops_and_starts_moonraker_through_sudo() {
        // `systemctl stop` as a plain user is refused, so the service commands go through
        // `sudo -n` whenever sudo needs no password and the login is not root.
        let lab = Lab::new();
        let sudo_log = lab.printer.join("sudo.log");
        let sudo = lab.bin.join("sudo");
        super::script::write_script(
            &sudo,
            &format!(
                "#!/bin/sh\n[ \"$1\" = -n ] || exit 1\nshift\n[ \"$1\" = true ] && exit 0\n\
                 echo \"$*\" >> '{}'\nexec \"$@\"\n",
                sudo_log.display()
            ),
        );
        let mut recipe = lab.backup_recipe(json!(["computer"]));
        recipe[0]["logins"] = json!([{"user": "pi", "password": "pw"}]);
        let mut r = lab.runner(recipe, Disk(vec![]));
        backup_prompt(&settle(&mut r, None).await);
        let ev = settle(&mut r, Some(answer("computer", "all", None, false))).await;
        assert!(matches!(ev, Event::Done), "{ev:?}");
        let through_sudo = std::fs::read_to_string(&sudo_log).unwrap_or_default();
        assert!(through_sudo.contains("echo stop"), "{through_sudo:?}");
        assert!(through_sudo.contains("echo start"), "{through_sudo:?}");
        // So does the wait for the database: another user's open files show only to root.
        assert!(through_sudo.contains("held()"), "{through_sudo:?}");
    }

    #[tokio::test]
    async fn the_database_is_copied_only_after_moonraker_has_exited() {
        // A stop command that returns at once (start-stop-daemon -K on a K1) while Moonraker
        // still holds its database open and writes it on the way out.
        let lab = Lab::new();
        let db = lab.printer.join("database/moonraker-sql.db");
        let mut recipe = lab.backup_recipe(json!(["computer"]));
        recipe[1]["moonraker"]["stop"] = json!(format!(
            "{{ sleep 1; echo last-write >> '{}'; {}; }} >/dev/null 2>&1 &",
            db.display(),
            lab.moonraker_ends()
        ));
        let mut r = lab.runner(recipe, Disk(vec![]));
        backup_prompt(&settle(&mut r, None).await);
        let ev = settle(&mut r, Some(answer("computer", "all", None, false))).await;
        assert!(matches!(ev, Event::Done), "{ev:?}");
        let kept = std::fs::read_dir(&lab.backups)
            .unwrap()
            .map(|e| e.unwrap().path())
            .filter(|p| p.is_dir())
            .collect::<Vec<_>>();
        assert_eq!(kept.len(), 1, "{kept:?}");
        let copy = kept[0].join("database/moonraker-sql.db");
        assert_eq!(
            std::fs::read_to_string(copy).unwrap(),
            "historylast-write\n"
        );
    }

    /// Moonraker ignores the stop: the wait for its database ends with it still open. What the
    /// printer is left with, and what the user reads, follow whether it starts again.
    #[tokio::test]
    async fn a_moonraker_that_keeps_its_database_open_is_started_again_before_the_report() {
        for starts in [true, false] {
            let lab = Lab::new();
            lab.stub("sleep", "exit 0");
            let mut recipe = lab.backup_recipe(json!(["computer"]));
            recipe[1]["moonraker"]["stop"] = json!(lab.ignored_stop());
            if !starts {
                recipe[1]["moonraker"]["start"] = json!("echo 'no such service' >&2; exit 1");
            }
            let mut r = lab.runner(recipe, Disk(vec![]));
            backup_prompt(&settle(&mut r, None).await);
            let ev = settle(&mut r, Some(answer("computer", "all", None, false))).await;
            let Event::Failed { reason, help, .. } = &ev else {
                panic!("{ev:?}")
            };
            let help = help.as_deref().unwrap_or_default();
            assert!(reason.contains("still had its database open"), "{reason}");
            assert_eq!(r.state().moonraker_stopped.is_some(), !starts);
            assert_eq!(help.contains("Nothing was changed"), starts, "{help}");
            if starts {
                assert_eq!(lab.service_log(), "stop\nstart\n");
            } else {
                assert!(help.contains("Moonraker is not running"), "{help}");
            }
        }
    }

    /// A restore whose stop does not take leaves the live database alone, a journal Moonraker
    /// made since the restore was planned included.
    #[tokio::test]
    async fn a_restore_that_cannot_stop_moonraker_changes_nothing() {
        let lab = Lab::new();
        let wal = lab.printer.join("database/moonraker-sql.db-wal");
        std::fs::write(&wal, "backed up").unwrap();
        let mut service = lab.service();
        service["stop"] = json!(lab.ignored_stop());
        let mut r = restore_started_after(&lab, service, || {
            std::fs::remove_file(&wal).unwrap();
        })
        .await;
        std::fs::write(&wal, "live journal").unwrap();
        lab.stub("sleep", "exit 0");
        let ev = settle(&mut r, None).await;
        let Event::Failed { reason, help, .. } = &ev else {
            panic!("{ev:?}")
        };
        assert!(reason.contains("still had its database open"), "{reason}");
        let help = help.as_deref().unwrap_or_default();
        assert!(help.contains("Nothing was changed"), "{help}");
        assert_eq!(std::fs::read_to_string(&wal).unwrap(), "live journal");
        assert!(kept_aside(&lab).is_empty());
        assert!(lab.service_log().ends_with("stop\nstart\n"));
    }

    /// A print check that lets the step go on still leaves its trace: what it asked, what came
    /// back and its verdict, on one line.
    #[tokio::test]
    async fn a_print_check_that_passes_logs_what_it_asked_and_its_verdict() {
        let lab = Lab::new();
        lab.print_state("standby");
        let mut r = lab.runner(lab.backup_recipe(json!(["computer"])), Disk(vec![]));
        backup_prompt(&settle(&mut r, None).await);
        let ev = settle(&mut r, Some(answer("computer", "all", None, false))).await;
        assert!(matches!(ev, Event::Done), "{ev:?}");
        let checks: Vec<&str> = r
            .state()
            .log
            .iter()
            .map(|e| e.text.as_str())
            .filter(|t| t.starts_with("print check: "))
            .collect();
        assert!(!checks.is_empty());
        for line in checks {
            assert_eq!(
                line,
                "print check: print_stats from Moonraker: \"standby\"; verdict: not printing"
            );
        }
    }

    /// The print check comes before the stop: Moonraker keeps running and is not started again.
    #[tokio::test]
    async fn a_stop_that_is_not_sent_leaves_moonraker_alone() {
        let lab = Lab::new();
        let recipe = lab.backup_recipe(json!(["computer"]));
        let mut r = lab.runner(recipe, Disk(vec![]));
        until_moonraker_held(&lab, &mut r).await;
        lab.print_state("printing");
        let ev = settle(&mut r, None).await;
        assert!(
            matches!(&ev, Event::Failed { help: Some(h), .. } if h.contains("Nothing was changed")),
            "{ev:?}"
        );
        assert_eq!(lab.service_log(), "");
        assert!(r.state().moonraker_stopped.is_none());
    }

    impl Lab {
        /// A command on the printer's PATH that does `body`.
        fn stub(&self, name: &str, body: &str) {
            let path = self.bin.join(name);
            super::script::write_script(&path, &format!("#!/bin/sh\n{body}\n"));
        }

        /// Moonraker runs with the database in `dir` open.
        fn moonraker_has_open(&self, dir: &Path) {
            let p = self.moonraker_process();
            let _ = std::fs::remove_dir_all(&p);
            std::fs::create_dir_all(p.join("fd")).unwrap();
            std::fs::write(p.join("cmdline"), "python3\0/srv/moonraker/moonraker.py\0").unwrap();
            std::os::unix::fs::symlink(dir.join("moonraker-sql.db"), p.join("fd/9")).unwrap();
        }
    }

    /// The database folder is looked up as root when the login cannot see Moonraker's open
    /// files, and is never guessed when root cannot see them either, or finds no Moonraker.
    #[tokio::test]
    async fn a_login_that_cannot_see_moonrakers_files_looks_through_sudo_or_refuses() {
        use std::os::unix::fs::PermissionsExt;
        let hidden = std::fs::Permissions::from_mode(0o000);
        for (sudo_sees, runs) in [(true, true), (false, true), (true, false)] {
            let lab = Lab::new();
            let live = lab.printer.join("elsewhere/database");
            std::fs::create_dir_all(&live).unwrap();
            std::fs::write(live.join("moonraker-sql.db"), "live history").unwrap();
            lab.moonraker_has_open(&live);
            let fd = lab.moonraker_process().join("fd");
            std::fs::set_permissions(&fd, hidden.clone()).unwrap();
            if !runs {
                std::fs::remove_dir(&fd).unwrap_or_default();
                std::fs::write(lab.moonraker_process().join("cmdline"), "sh\0").unwrap();
            }
            let see = if sudo_sees {
                format!("chmod 700 '{}' 2>/dev/null", fd.display())
            } else {
                ":".into()
            };
            lab.stub(
                "sudo",
                &format!("shift; [ \"$1\" = true ] && exit 0; {see}; exec \"$@\""),
            );
            let mut recipe = lab.backup_recipe(json!(["computer"]));
            recipe[0]["logins"] = json!([{"user": "pi", "password": "pw"}]);
            let mut r = lab.runner(recipe, Disk(vec![]));
            let ev = settle(&mut r, None).await;
            if sudo_sees && runs {
                backup_prompt(&ev);
                let ev = settle(&mut r, Some(answer("computer", "all", None, false))).await;
                assert!(matches!(ev, Event::Done), "{ev:?}");
                let kept = r.state().finish_notes[0].path.clone().unwrap();
                let db = Path::new(&kept).join("database/moonraker-sql.db");
                assert_eq!(std::fs::read_to_string(db).unwrap(), "live history");
            } else {
                let Event::Failed { reason, .. } = &ev else {
                    panic!("{ev:?}")
                };
                let why = if runs {
                    "cannot be seen"
                } else {
                    "no Moonraker process"
                };
                assert!(reason.contains(why), "{reason}");
                assert_eq!(lab.service_log(), "");
            }
            let _ = std::fs::set_permissions(&fd, std::fs::Permissions::from_mode(0o700));
        }
    }

    #[tokio::test]
    async fn a_stale_database_beside_the_config_is_not_taken_for_the_one_moonraker_uses() {
        let lab = Lab::new();
        let live = lab.printer.join("config/mod_data/database");
        std::fs::create_dir_all(&live).unwrap();
        std::fs::write(live.join("moonraker-sql.db"), "live history").unwrap();
        lab.moonraker_has_open(&live);
        let mut recipe = lab.backup_recipe(json!(["computer"]));
        let proc = lab.ssh.proc.as_ref().unwrap();
        recipe[1]["moonraker"]["stop"] = json!(format!("rm -r '{}/700'", proc.display()));
        let mut r = lab.runner(recipe, Disk(vec![]));
        backup_prompt(&settle(&mut r, None).await);
        let ev = settle(&mut r, Some(answer("computer", "all", None, false))).await;
        assert!(matches!(ev, Event::Done), "{ev:?}");
        let kept = r.state().finish_notes[0].path.clone().unwrap();
        let kept = Path::new(&kept);
        assert_eq!(
            std::fs::read_to_string(kept.join("database/moonraker-sql.db")).unwrap(),
            "live history"
        );
        assert!(!kept.join("config/mod_data").exists());
        assert!(kept.join("config/printer.cfg").exists());
    }

    /// Advances past the backup prompt until the step has said it is about to stop Moonraker.
    async fn until_moonraker_held(lab: &Lab, r: &mut Runner) {
        backup_prompt(&settle(r, None).await);
        let mut ev = r
            .advance(Some(answer("computer", "all", None, false)))
            .await;
        for _ in 0..10 {
            if r.state().moonraker_stopped.is_some() {
                return;
            }
            assert!(matches!(ev, Event::Progress { .. }), "{ev:?}");
            ev = r.advance(None).await;
        }
        panic!(
            "the backup never held Moonraker; service log: {:?}",
            lab.service_log()
        );
    }

    impl Lab {
        fn service_log(&self) -> String {
            std::fs::read_to_string(self.printer.join("service.log")).unwrap_or_default()
        }
    }

    #[tokio::test]
    async fn cancel_is_ignored_while_a_backup_holds_moonraker() {
        let lab = Lab::new();
        let recipe = lab.backup_recipe(json!(["computer"]));
        let mut r = lab.runner(recipe, Disk(vec![]));
        until_moonraker_held(&lab, &mut r).await;
        let ev = settle(&mut r, Some(Input::Cancel)).await;
        assert!(matches!(ev, Event::Done), "{ev:?}");
        assert_eq!(lab.service_log(), "stop\nstart\n");
        assert!(r.state().moonraker_stopped.is_none());
        assert!(r
            .state()
            .log
            .iter()
            .any(|e| e.text.starts_with("cancel ignored")));
    }

    #[tokio::test]
    async fn a_run_reopened_with_moonraker_held_starts_it_before_anything_else() {
        let lab = Lab::new();
        let recipe = lab.backup_recipe(json!(["computer"]));
        let mut r = lab.runner(recipe.clone(), Disk(vec![]));
        until_moonraker_held(&lab, &mut r).await;
        let saved = serde_json::to_string(r.state()).unwrap();
        drop(r);

        let state: RunState = serde_json::from_str(&saved).unwrap();
        assert!(state.moonraker_stopped.is_some(), "{saved}");
        lab.moonraker.script_json(
            ADDR,
            "/server/info",
            vec![None, Some(json!({"moonraker_version": "v0.9.3"}))],
        );
        let mut r = lab.runner_from(recipe, Disk(vec![]), state);
        // Even a cancel starts Moonraker first.
        let ev = r.advance(Some(Input::Cancel)).await;
        assert!(
            matches!(&ev, Event::Progress { title, .. } if title.contains("running again")),
            "{ev:?}"
        );
        assert!(
            lab.service_log().ends_with("start\n"),
            "{}",
            lab.service_log()
        );
        assert!(r.state().moonraker_stopped.is_none());
        let ev = r.advance(Some(Input::Cancel)).await;
        assert!(
            matches!(
                ev,
                Event::Refused {
                    cancelled: true,
                    ..
                }
            ),
            "with Moonraker running the run may stop: {ev:?}"
        );
    }

    /// A backup on the computer, then a runner at the start of a restore of it, its backup chosen.
    /// The database files on the printer that a restore moved aside.
    fn kept_aside(lab: &Lab) -> Vec<String> {
        std::fs::read_dir(lab.printer.join("database"))
            .unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .filter(|n| n.contains(BEFORE_RESTORE))
            .collect()
    }

    async fn restore_started(lab: &Lab, service: Value) -> Runner {
        restore_started_after(lab, service, || {}).await
    }

    /// Backs up, runs `between`, then starts a restore of that backup.
    async fn restore_started_after(lab: &Lab, service: Value, between: impl FnOnce()) -> Runner {
        let mut r = lab.runner(lab.backup_recipe(json!(["computer"])), Disk(vec![]));
        backup_prompt(&settle(&mut r, None).await);
        let ev = settle(&mut r, Some(answer("computer", "all", None, false))).await;
        assert!(matches!(ev, Event::Done), "{ev:?}");
        between();
        let restore = json!([
            {"type": "ssh_login", "logins": [{"user": "root", "password": "pw"}]},
            {"type": "restore_backup", "moonraker": service, "commits": true},
        ]);
        let mut r = lab.runner(restore, Disk(vec![]));
        let ev = settle(&mut r, None).await;
        let Event::NeedInput(Prompt::ChooseBackup { backups }) = &ev else {
            panic!("{ev:?}")
        };
        let ev = r
            .advance(Some(Input::Choice(backups[0].value.clone())))
            .await;
        assert!(matches!(ev, Event::Progress { .. }), "{ev:?}");
        r
    }

    #[tokio::test]
    async fn a_restore_reopened_after_a_crash_inside_the_database_puts_it_back_before_the_start() {
        let lab = Lab::new();
        let db = lab.printer.join("database");
        let log = lab.printer.join("service.log");
        let service = json!({
            "stop": format!("echo stop >> '{}'", log.display()),
            "start": format!(
                "cat '{}' > '{}'; echo start >> '{}'",
                db.join("moonraker-sql.db").display(),
                lab.printer.join("started-on.db").display(),
                log.display()
            ),
        });
        let mut r = restore_started(&lab, service.clone()).await;
        for _ in 0..10 {
            if r.state().moonraker_stopped.is_some() {
                break;
            }
            r.advance(None).await;
        }
        let saved = serde_json::to_string(r.state()).unwrap();
        drop(r);
        // The app died with the database moved aside and the backup's copy half written.
        std::fs::rename(
            db.join("moonraker-sql.db"),
            db.join(format!("moonraker-sql.db{BEFORE_RESTORE}")),
        )
        .unwrap();
        std::fs::write(db.join("moonraker-sql.db"), "hal").unwrap();

        let state: RunState = serde_json::from_str(&saved).unwrap();
        lab.moonraker.script_json(
            ADDR,
            "/server/info",
            vec![None, Some(json!({"moonraker_version": "v0.9.3"}))],
        );
        let restore = json!([
            {"type": "ssh_login", "logins": [{"user": "root", "password": "pw"}]},
            {"type": "restore_backup", "moonraker": service, "commits": true},
        ]);
        let mut r = lab.runner_from(restore, Disk(vec![]), state);
        let ev = r.advance(None).await;
        assert!(
            matches!(&ev, Event::Progress { detail: Some(d), .. } if d.contains("put back")),
            "{ev:?}"
        );
        assert_eq!(
            std::fs::read_to_string(lab.printer.join("started-on.db")).unwrap(),
            "history",
            "Moonraker started on the database from before the restore"
        );
        assert!(!db
            .join(format!("moonraker-sql.db{BEFORE_RESTORE}"))
            .exists());
        assert!(r.state().moonraker_stopped.is_none());
    }

    #[tokio::test]
    async fn a_restore_reopened_after_a_crash_starts_helixscreen_and_leaves_a_running_one_alone() {
        for stopped in [true, false] {
            let lab = Lab::new();
            let proc = lab.ssh.proc.as_ref().unwrap().join("900");
            let away = proc.with_file_name("helix-stopped");
            std::fs::create_dir(&proc).unwrap();
            std::fs::write(proc.join("comm"), "helix-screen\n").unwrap();
            let log = lab.printer.join("helix.log");
            let mv = |from: &Path, to: &Path| format!("mv '{}' '{}'", from.display(), to.display());
            let restore = json!([
                {"type": "ssh_login", "logins": [{"user": "root", "password": "pw"}]},
                {"type": "restore_backup", "moonraker": lab.service(), "commits": true, "helix": {
                    "installed": [lab.printer.join("config/printer.cfg")],
                    "service": {
                        "stop": mv(&proc, &away),
                        "start": format!("echo start >> '{}'; {}", log.display(), mv(&away, &proc)),
                    },
                }},
            ]);
            let mut r = lab.runner(lab.backup_recipe(json!(["computer"])), Disk(vec![]));
            backup_prompt(&settle(&mut r, None).await);
            settle(&mut r, Some(answer("computer", "all", None, false))).await;
            let mut r = lab.runner(restore.clone(), Disk(vec![]));
            let ev = settle(&mut r, None).await;
            let Event::NeedInput(Prompt::ChooseBackup { backups }) = &ev else {
                panic!("{ev:?}")
            };
            let mut input = Some(Input::Choice(backups[0].value.clone()));
            for _ in 0..10 {
                if r.state().helix_stopped.is_some() && proc.exists() != stopped {
                    break;
                }
                r.advance(input.take()).await;
            }
            assert_eq!(proc.exists(), !stopped, "the crash is at the wrong moment");
            let saved = serde_json::to_string(r.state()).unwrap();
            drop(r);

            let state: RunState = serde_json::from_str(&saved).unwrap();
            let mut r = lab.runner_from(restore, Disk(vec![]), state);
            for _ in 0..3 {
                if r.state().helix_stopped.is_none() {
                    break;
                }
                r.advance(None).await;
            }
            assert!(proc.exists(), "HelixScreen stayed stopped");
            assert_eq!(
                log.exists(),
                stopped,
                "a running HelixScreen is not started twice"
            );
        }
    }

    #[tokio::test]
    async fn a_failed_restore_keeps_the_old_database_and_the_retry_that_finishes_deletes_it() {
        use std::os::unix::fs::PermissionsExt;
        let lab = Lab::new();
        // The config is written after the database, and this time it cannot be.
        let cfg = lab.printer.join("config/printer.cfg");
        let mut r = restore_started_after(&lab, lab.service(), || {
            // Changed since the backup, but older, so it is written back without a question.
            std::fs::write(&cfg, "[printer]\nchanged\n").unwrap();
            let old = std::time::SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(1_000_000);
            std::fs::File::options()
                .write(true)
                .open(&cfg)
                .unwrap()
                .set_modified(old)
                .unwrap();
        })
        .await;
        std::fs::set_permissions(&cfg, std::fs::Permissions::from_mode(0o444)).unwrap();
        let ev = settle(&mut r, None).await;
        std::fs::set_permissions(&cfg, std::fs::Permissions::from_mode(0o644)).unwrap();
        let Event::Failed {
            help: Some(help), ..
        } = &ev
        else {
            panic!("{ev:?}")
        };
        let first = format!("moonraker-sql.db{BEFORE_RESTORE}");
        assert!(help.contains(&format!("{first}.")), "{help}");
        assert_eq!(kept_aside(&lab), [first]);

        let mut ev = settle(&mut r, None).await;
        if let Event::NeedInput(Prompt::ChooseBackup { backups }) = &ev {
            ev = settle(&mut r, Some(Input::Choice(backups[0].value.clone()))).await;
        }
        assert!(matches!(ev, Event::Done), "{ev:?}");
        assert_eq!(
            kept_aside(&lab),
            Vec::<String>::new(),
            "both attempts' copies are deleted"
        );
    }

    /// A printer with no sha256 tool cannot show that the database it now holds is the
    /// backup's, so the one it replaced stays.
    #[tokio::test]
    async fn a_restored_database_the_printer_cannot_check_leaves_the_old_one_kept() {
        let lab = Lab::new();
        let mut r = restore_started(&lab, lab.service()).await;
        // What the check reads on a printer without the tool.
        lab.stub("sha256sum", "echo none");
        let ev = settle(&mut r, None).await;
        assert!(matches!(ev, Event::Done), "{ev:?}");
        let first = format!("moonraker-sql.db{BEFORE_RESTORE}");
        assert_eq!(kept_aside(&lab), std::slice::from_ref(&first));
        let note = &r.state().finish_notes.last().unwrap().text;
        assert!(note.ends_with(&first), "{note}");
    }

    #[tokio::test]
    async fn a_restore_lists_backups_saved_to_another_folder_titled_by_where_they_came_from() {
        let lab = Lab::new();
        let mut r = lab.runner(lab.backup_recipe(json!(["computer"])), Disk(vec![]));
        backup_prompt(&settle(&mut r, None).await);
        let ev = settle(
            &mut r,
            Some(answer("computer", "all", Some(&lab.other), false)),
        )
        .await;
        assert!(matches!(ev, Event::Done), "{ev:?}");
        assert!(host_backups(&lab.backups, "k1").is_empty());

        let restore = json!([
            {"type": "ssh_login", "logins": [{"user": "root", "password": "pw"}]},
            {"type": "restore_backup", "moonraker": lab.service(), "commits": true},
        ]);
        let mut r = lab.runner(restore.clone(), Disk(vec![]));
        let ev = settle(&mut r, None).await;
        let Event::NeedInput(Prompt::ChooseBackup { backups }) = &ev else {
            panic!("{ev:?}")
        };
        assert_eq!(backups.len(), 1, "{backups:?}");
        assert_eq!(backups[0].address, ADDR);
        assert_eq!(backups[0].other_printer, None, "same address: {backups:?}");

        // The same backup offered to a printer at another address carries a warning.
        let state = RunState::new("run-2", "k1", "r", Host::new("192.168.1.77"), Facts::new());
        lab.moonraker.set_json(
            "192.168.1.77",
            "/printer/objects/query?print_stats",
            json!({"status": {"print_stats": {"state": "standby"}}}),
        );
        let mut r = lab.runner_from(restore, Disk(vec![]), state);
        let ev = settle(&mut r, None).await;
        let Event::NeedInput(Prompt::ChooseBackup { backups }) = &ev else {
            panic!("{ev:?}")
        };
        let warn = backups[0].other_printer.as_deref().unwrap_or_default();
        assert!(
            warn.contains(ADDR) && warn.contains("192.168.1.77"),
            "{backups:?}"
        );
    }

    #[tokio::test]
    async fn the_next_backup_sweeps_only_old_unfinished_folders_of_other_runs_off_the_printer() {
        let lab = Lab::new();
        lab.printer_free_kb(50_000_000);
        let kept = lab.printer.join("gcodes/.helix-backups");
        // The lab's clock reads 2023-11-14T22:13:20Z, and the runner's run is run-1.
        let old = "k1-20231112T000000Z.partial";
        let old_run = "k1-20231113T120000Z-run-7.partial";
        let recent = "k1-20231114T120000Z-run-9.partial";
        let own = "k1-20231101T000000Z-run-1.partial";
        for name in [old, old_run, recent, own] {
            std::fs::create_dir_all(kept.join(name).join("database")).unwrap();
            std::fs::write(kept.join(name).join("database/x"), "half").unwrap();
        }
        std::fs::create_dir_all(kept.join("k1-20231001T000000Z/database")).unwrap();
        let mut r = lab.runner(
            lab.backup_recipe(json!(["computer", "printer"])),
            Disk(vec![]),
        );
        backup_prompt(&settle(&mut r, None).await);
        assert!(!kept.join(old).exists());
        assert!(!kept.join(old_run).exists());
        assert!(
            kept.join(recent).is_dir(),
            "under a day old, it may still be written"
        );
        assert!(kept.join(own).is_dir(), "this run's own");
        assert!(
            kept.join("k1-20231001T000000Z").is_dir(),
            "a finished backup stays"
        );
    }

    #[tokio::test]
    async fn planning_a_restore_of_many_files_takes_a_few_round_trips_not_one_per_file() {
        let lab = Lab::new();
        for i in 0..150 {
            std::fs::write(lab.printer.join(format!("gcodes/part{i}.gcode")), "G28\n").unwrap();
        }
        let mut r = lab.runner(lab.backup_recipe(json!(["computer"])), Disk(vec![]));
        backup_prompt(&settle(&mut r, None).await);
        let ev = settle(&mut r, Some(answer("computer", "all", None, false))).await;
        assert!(matches!(ev, Event::Done), "{ev:?}");

        let restore = json!([
            {"type": "ssh_login", "logins": [{"user": "root", "password": "pw"}]},
            {"type": "restore_backup", "moonraker": lab.service(), "commits": true},
        ]);
        let mut r = lab.runner(restore, Disk(vec![]));
        let ev = settle(&mut r, None).await;
        let Event::NeedInput(Prompt::ChooseBackup { backups }) = &ev else {
            panic!("{ev:?}")
        };
        let before = lock(&lab.ssh.commands).len();
        let ev = r
            .advance(Some(Input::Choice(backups[0].value.clone())))
            .await;
        assert!(matches!(ev, Event::Progress { .. }), "{ev:?}");
        let planned = lock(&lab.ssh.commands).len() - before;
        assert!(planned < 20, "{planned} commands to plan 153 files");
        let ev = settle(&mut r, None).await;
        assert!(matches!(ev, Event::Done), "{ev:?}");
    }
}

/// A backup taken before the mod tree was left out still holds it; a restore must not write
/// the old scripts over the printer's new ones.
#[tokio::test]
async fn a_restore_skips_what_the_matching_backup_leaves_out() {
    let t = tempfile::tempdir().unwrap();
    let mut p = MemPrinter::new();
    p.put(
        &format!("{CFG}/mod/macros/start.cfg"),
        b"old mod macro",
        100,
    );
    p.put(&format!("{CFG}/modules/user.cfg"), b"user v1", 100);
    let found = back_up(&mut p, Place::Host(t.path().into()), Scope::All)
        .await
        .unwrap();
    p.put(
        &format!("{CFG}/mod/macros/start.cfg"),
        b"new mod macro!",
        50,
    );
    p.put(&format!("{CFG}/modules/user.cfg"), b"user v2!", 50);
    let leave_out = ConfigLeaveOut {
        paths: vec!["mod".into()],
        keep: vec![],
    };
    let rules = RestoreRules {
        leave_out: Some(&leave_out),
        ..Default::default()
    };
    let plan = plan_restore(&mut p, &found, "s", &rules).await.unwrap();
    let to: Vec<&str> = plan.writes.iter().map(|w| w.to.as_str()).collect();
    assert!(to.iter().any(|t| t.ends_with("modules/user.cfg")), "{to:?}");
    assert!(!to.iter().any(|t| t.contains("/mod/")), "{to:?}");
}

/// Dated and compressed rotations are logs too, and a `logs` folder is a log folder only in the
/// config: print files the user keeps in a folder of that name are written back.
#[tokio::test]
async fn a_restore_skips_dated_log_rotations_and_not_print_files_in_a_logs_folder() {
    let t = tempfile::tempdir().unwrap();
    let mut p = MemPrinter::new();
    let logs = [
        "klippy.log.2026-12-15",
        "moonraker.log.2026-12-15",
        "x.log.1.gz",
        "logs/old.txt",
    ];
    for l in logs {
        p.put(&format!("{CFG}/{l}"), b"log v1", 100);
    }
    p.put(&format!("{GC}/logs/benchy.gcode"), b"G28 v1", 100);
    let found = back_up(&mut p, Place::Host(t.path().into()), Scope::All)
        .await
        .unwrap();
    for l in logs {
        p.put(&format!("{CFG}/{l}"), b"log v2!", 50);
    }
    p.put(&format!("{GC}/logs/benchy.gcode"), b"G28 v2!", 50);
    let plan = plan_restore(&mut p, &found, "s", &RestoreRules::default())
        .await
        .unwrap();
    let to: Vec<&str> = plan.writes.iter().map(|w| w.to.as_str()).collect();
    for l in logs {
        assert!(!to.iter().any(|t| t.ends_with(l)), "{l} written: {to:?}");
    }
    assert!(
        to.iter().any(|t| t.ends_with("logs/benchy.gcode")),
        "{to:?}"
    );
}
