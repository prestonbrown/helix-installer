// SPDX-License-Identifier: GPL-3.0-or-later

//! HelixScreen's printer database, as the installer ships and publishes it
//! (`manifest/printer_database.json`, made by `scripts/sync_printer_db.py`): each printer's
//! name, picture and the heuristics `detect` scores it by.
//!
//! Read as leniently as HelixScreen reads it: a field of the wrong type is its default, and a
//! field the installer does not know is ignored, so a newer database of the same major version
//! still loads.

use crate::keys::ListKeys;
use crate::manifest::SignedFileCache;
use crate::manifest_sig::{verify_list_signatures, ListSigError, SignedList};
use serde_json::Value;
use std::path::PathBuf;
use std::sync::OnceLock;
use std::time::SystemTime;

/// The database major version this build reads.
pub const SUPPORTED_MAJOR: &str = "2";

/// The file the database is published as, beside the printer list.
pub const FILE_NAME: &str = "printer_database.json";

const BUNDLED: &[u8] = include_bytes!("../../../manifest/printer_database.json");

#[derive(Debug, Clone, PartialEq)]
pub struct DbPrinter {
    pub id: String,
    pub name: String,
    /// The picture's file name under the published `printers/` folder; empty when it has none.
    pub image: String,
    /// False for add-ons (a probe, a macro pack) that are scored but never name the printer.
    pub show_in_list: bool,
    /// Each heuristic as the database spells it; `detect` reads the fields it knows.
    pub heuristics: Vec<Value>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct PrinterDb {
    pub version: String,
    pub printers: Vec<DbPrinter>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DbError {
    BadSignature(ListSigError),
    /// The database's major version is not `SUPPORTED_MAJOR`.
    Version(String),
    Malformed(String),
    /// A heuristic type this build cannot score. A newer database may add an exclusion this
    /// build would skip and so name the wrong printer: such a copy is not used.
    UnknownHeuristic(String),
}

impl std::fmt::Display for DbError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            DbError::BadSignature(e) => {
                write!(f, "printer database signature is not valid: {e}")
            }
            DbError::Version(v) => write!(
                f,
                "printer database version {v:?} is not {SUPPORTED_MAJOR}.x"
            ),
            DbError::Malformed(m) => write!(f, "printer database is malformed: {m}"),
            DbError::UnknownHeuristic(t) => write!(
                f,
                "printer database scores by {t:?}, which this installer does not know"
            ),
        }
    }
}

impl std::error::Error for DbError {}

/// A string field, or `""` when it is missing or not a string (HelixScreen's `safe_string`).
pub(crate) fn str_field<'a>(v: &'a Value, key: &str) -> &'a str {
    v.get(key).and_then(Value::as_str).unwrap_or("")
}

/// A bool from a bool, a finite number (non-zero is true) or one of the strings
/// true/false, 1/0, yes/no, on/off in any case; else `def` (HelixScreen's `safe_bool`).
pub(crate) fn bool_field(v: &Value, key: &str, def: bool) -> bool {
    match v.get(key) {
        Some(Value::Bool(b)) => *b,
        Some(Value::Number(n)) => match n.as_f64() {
            Some(d) if d.is_finite() => d != 0.0,
            _ => def,
        },
        Some(Value::String(s)) => match s.to_ascii_lowercase().as_str() {
            "true" | "1" | "yes" | "on" => true,
            "false" | "0" | "no" | "off" => false,
            _ => def,
        },
        _ => def,
    }
}

/// The leading number of `s` after leading whitespace (`"350mm"` is 350), as `strtod` reads it.
fn leading_number(s: &str) -> Option<f64> {
    let t = s.trim_start();
    let cut = t
        .find(|c: char| !(c.is_ascii_digit() || "+-.eE".contains(c)))
        .unwrap_or(t.len());
    (1..=cut).rev().find_map(|e| t[..e].parse::<f64>().ok())
}

/// A number from a JSON number or a numeric string; non-finite values are `None`
/// (HelixScreen's `as_float`).
pub(crate) fn as_number(v: &Value) -> Option<f64> {
    let n = match v {
        Value::Number(n) => n.as_f64(),
        Value::String(s) => leading_number(s),
        _ => None,
    }?;
    n.is_finite().then_some(n)
}

/// An integer field from a number or numeric string, else 0 (HelixScreen's `safe_int`).
pub(crate) fn int_field(v: &Value, key: &str) -> i64 {
    match v.get(key) {
        Some(Value::Number(n)) => n
            .as_i64()
            .or_else(|| n.as_f64().filter(|d| d.is_finite()).map(|d| d as i64))
            .unwrap_or(0),
        Some(Value::String(s)) => {
            let t = s.trim_start();
            let digits = t
                .char_indices()
                .take_while(|&(i, c)| c.is_ascii_digit() || ((c == '-' || c == '+') && i == 0))
                .map(|(i, c)| i + c.len_utf8())
                .last()
                .unwrap_or(0);
            t[..digits].parse().unwrap_or(0)
        }
        _ => 0,
    }
}

/// Parses a database, refusing another major version.
pub fn parse(bytes: &[u8]) -> Result<PrinterDb, DbError> {
    let v: Value = serde_json::from_slice(bytes).map_err(|e| DbError::Malformed(e.to_string()))?;
    let version = str_field(&v, "version").to_string();
    if version.split('.').next() != Some(SUPPORTED_MAJOR) {
        return Err(DbError::Version(version));
    }
    let printers = v
        .get("printers")
        .and_then(Value::as_array)
        .ok_or_else(|| DbError::Malformed("no printers list".into()))?
        .iter()
        .filter(|p| p.is_object())
        .map(|p| DbPrinter {
            id: str_field(p, "id").to_string(),
            name: str_field(p, "name").to_string(),
            image: str_field(p, "image").to_string(),
            show_in_list: bool_field(p, "show_in_list", true),
            heuristics: p
                .get("heuristics")
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default(),
        })
        .collect();
    Ok(PrinterDb { version, printers })
}

/// Checks the signatures with the printer list's keys, then parses, refusing a copy that scores
/// by a heuristic type this build does not know.
pub fn verify_and_parse(bytes: &[u8], sig: &str, keys: &ListKeys) -> Result<PrinterDb, DbError> {
    verify_list_signatures(bytes, sig, SignedList::Database, keys)
        .map_err(DbError::BadSignature)?;
    parse_known(bytes)
}

/// Parses a database, refusing one that scores by a heuristic type this build does not know.
fn parse_known(bytes: &[u8]) -> Result<PrinterDb, DbError> {
    let db = parse(bytes)?;
    if let Some(h) = db
        .printers
        .iter()
        .flat_map(|p| &p.heuristics)
        .find(|h| !crate::detect::knows_heuristic(h))
    {
        return Err(DbError::UnknownHeuristic(str_field(h, "type").to_string()));
    }
    Ok(db)
}

/// Orders two database versions by their dot-separated numbers ("2.10" after "2.9"); a part
/// that is not a number counts as 0.
pub fn compare_versions(a: &str, b: &str) -> std::cmp::Ordering {
    let parts = |v: &str| -> Vec<u64> { v.split('.').map(|p| p.parse().unwrap_or(0)).collect() };
    let (a, b) = (parts(a), parts(b));
    let len = a.len().max(b.len());
    let at = |v: &[u64], i: usize| v.get(i).copied().unwrap_or(0);
    (0..len)
        .map(|i| at(&a, i).cmp(&at(&b, i)))
        .find(|o| o.is_ne())
        .unwrap_or(std::cmp::Ordering::Equal)
}

/// The copy to use: the `found` one, published or cached, unless the built-in copy (`bundled()`)
/// is a newer version, as after an app update or when an old one is served. Says which it is.
pub fn unless_older(
    found: Option<(PrinterDb, &'static str)>,
    built_in: &PrinterDb,
) -> (PrinterDb, &'static str) {
    match found {
        Some(f) if compare_versions(&built_in.version, &f.0.version).is_le() => f,
        _ => (built_in.clone(), "built-in"),
    }
}

/// The copy built into the app, for when no published one can be had.
pub fn bundled() -> &'static PrinterDb {
    static DB: OnceLock<PrinterDb> = OnceLock::new();
    DB.get_or_init(|| parse(BUNDLED).expect("the bundled printer database parses"))
}

/// Where the database is published for a printer list at `manifest_location` (a URL or a path):
/// the same folder.
pub fn location_beside(manifest_location: &str) -> String {
    match manifest_location.rfind(['/', '\\']) {
        Some(i) => format!("{}{FILE_NAME}", &manifest_location[..=i]),
        None => FILE_NAME.to_string(),
    }
}

/// The last good published database on disk.
pub struct DbCache {
    files: SignedFileCache,
    keys: ListKeys,
}

impl DbCache {
    pub fn new(dir: PathBuf, keys: &ListKeys) -> DbCache {
        DbCache {
            files: SignedFileCache::new(dir, SignedList::Database, keys),
            keys: keys.clone(),
        }
    }

    /// Verifies a fetched database, refuses one signed before the saved copy, and saves it.
    pub fn accept(&self, bytes: &[u8], sig: &str, now: SystemTime) -> Result<PrinterDb, DbError> {
        let signed_at = verify_list_signatures(bytes, sig, SignedList::Database, &self.keys)
            .map_err(DbError::BadSignature)?;
        let db = parse_known(bytes)?;
        self.files
            .refuse_older(signed_at)
            .map_err(DbError::BadSignature)?;
        // A database that cannot be saved still serves this session.
        let _ = self.store(bytes, sig, now);
        Ok(db)
    }

    pub fn store(&self, bytes: &[u8], sig: &str, now: SystemTime) -> std::io::Result<()> {
        self.files.store(bytes, sig, now)
    }

    /// The cached database, when it is recent enough and still verifies.
    pub fn load(&self, now: SystemTime) -> Option<PrinterDb> {
        let (bytes, sig) = self.files.load(now)?;
        verify_and_parse(&bytes, &sig, &self.keys).ok()
    }
}
