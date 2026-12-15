//! What HelixScreen has in a printer's config folder, and what a restore does with it.

use super::{
    join, sha256_bytes, tempfile_path, within, FileRecord, Found, Part, Place, PrinterFs, Write,
};
use serde::{Deserialize, Serialize};

/// What HelixScreen leaves in a printer's config folder that only works while it is installed.
/// A restore onto a printer without it leaves these out, or the printer would start a screen
/// that is not there.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HelixFiles {
    /// Files on the printer; HelixScreen is installed when any of them is there.
    pub installed: Vec<String>,
    /// HelixScreen's own files and folders, relative to the config folder. They belong to the
    /// version that put them there, so a backup's are never written back.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub payload: Vec<String>,
    /// The user's HelixScreen settings inside `payload`: files and folders that are written back
    /// while HelixScreen is installed.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub settings: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub screen: Option<ScreenSetting>,
}

/// The config lines that choose the printer's screen.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ScreenSetting {
    /// The backup shows HelixScreen when its copy of this file has this line.
    pub file: String,
    pub line: String,
    /// Every line that chooses a screen, by how it starts.
    pub lines: Vec<ScreenLines>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ScreenLines {
    pub file: String,
    pub starts: Vec<String>,
}

impl HelixFiles {
    /// Whether a restore leaves out `path`, a file in the config folder.
    pub(super) fn leaves_out(&self, path: &str, installed: bool) -> bool {
        let one_of = |list: &[String]| list.iter().any(|p| within(p, path));
        one_of(&self.payload) && !(installed && one_of(&self.settings))
    }
}

/// `line` starts as `start` does, spaces aside.
fn line_starts(line: &[u8], start: &str) -> bool {
    let mut line = line.iter().filter(|b| !b.is_ascii_whitespace());
    start
        .bytes()
        .filter(|b| !b.is_ascii_whitespace())
        .all(|b| line.next() == Some(&b))
}

fn lines(text: &[u8]) -> impl Iterator<Item = &[u8]> {
    text.split_inclusive(|b| *b == b'\n')
}

fn starts_with_any(line: &[u8], starts: &[String]) -> bool {
    starts.iter().any(|s| line_starts(line, s))
}

/// The lines of `text` that start as one of `starts`, spaces aside.
fn chosen(text: &[u8], starts: &[String]) -> Vec<Vec<u8>> {
    let squeezed = |l: &[u8]| -> Vec<u8> {
        let kept = l.iter().filter(|b| !b.is_ascii_whitespace());
        kept.copied().collect()
    };
    lines(text)
        .filter(|l| starts_with_any(l, starts))
        .map(squeezed)
        .collect()
}

/// `backup` with the lines that start as one of `starts` replaced by the ones in `now`, at the
/// place of the first. A backup with none of them gets options below its first section header
/// and `[include]` lines at the top.
fn with_lines_of(backup: &[u8], now: &[u8], starts: &[String]) -> Vec<u8> {
    let mut keep: Vec<u8> = Vec::new();
    for l in lines(now).filter(|l| starts_with_any(l, starts)) {
        keep.extend_from_slice(l);
        if !l.ends_with(b"\n") {
            keep.push(b'\n');
        }
    }
    let has_place = lines(backup).any(|l| starts_with_any(l, starts));
    let mut below_header = !has_place && !line_starts(&keep, "[");
    if !has_place && !below_header {
        keep.extend_from_slice(backup);
        return keep;
    }
    let mut out = Vec::with_capacity(backup.len() + keep.len());
    for l in lines(backup) {
        if starts_with_any(l, starts) {
            out.append(&mut keep);
            continue;
        }
        out.extend_from_slice(l);
        if below_header && line_starts(l, "[") {
            if !l.ends_with(b"\n") {
                out.push(b'\n');
            }
            out.append(&mut keep);
            below_header = false;
        }
    }
    out.append(&mut keep);
    out
}

/// The bytes at `from`, a backup's file or the printer's own.
async fn read_bytes(fs: &mut dyn PrinterFs, from: &Place) -> Result<Vec<u8>, String> {
    match from {
        Place::Host(p) => std::fs::read(p).map_err(|e| format!("{}: {e}", p.display())),
        Place::Printer(p) => {
            let tmp = tempfile_path();
            let read = fs.read_to(p, &tmp).await;
            let bytes = std::fs::read(&tmp).map_err(|e| e.to_string());
            let _ = std::fs::remove_file(&tmp);
            read.map_err(|e| format!("could not read {p}: {e}"))?;
            bytes
        }
    }
}

/// Whether the backup `found` shows HelixScreen.
pub(super) async fn shows_helix(
    fs: &mut dyn PrinterFs,
    screen: &ScreenSetting,
    found: &Found,
) -> Result<bool, String> {
    let of = |f: &FileRecord| f.part == Part::Config && f.path == screen.file;
    if !found.record.files.iter().any(of) {
        return Ok(false);
    }
    let text = read_bytes(fs, &found.place.file(Part::Config, &screen.file)).await?;
    let shows = lines(&text).any(|l| line_starts(l, &screen.line));
    Ok(shows)
}

/// The backup's copy a write puts on the printer, checked against what the backup recorded.
async fn backed_up(fs: &mut dyn PrinterFs, w: &Write) -> Result<Vec<u8>, String> {
    let bytes = read_bytes(fs, &w.from).await?;
    if sha256_bytes(&bytes) != w.sha256 {
        return Err(format!(
            "the backup's copy of {} is damaged: its sha256 is not the one the backup recorded",
            w.to
        ));
    }
    Ok(bytes)
}

fn write_instead(w: &mut Write, content: Vec<u8>) {
    w.size = content.len() as u64;
    w.sha256 = sha256_bytes(&content);
    w.content = Some(content);
}

/// Makes the writes keep the screen lines the printer has now wherever the backup has others,
/// and says whether it did: what starts at the next boot is the screen that is installed now.
/// Where the printer's file names no screen the backup's lines go back, since a `printer.cfg`
/// may have lost the mod's own include, unless they would start a HelixScreen that is not
/// installed.
pub(super) async fn keep_screen(
    fs: &mut dyn PrinterFs,
    screen: &ScreenSetting,
    config_dir: &str,
    missing_helix: bool,
    writes: &mut [Write],
) -> Result<bool, String> {
    let mut kept = false;
    for pick in &screen.lines {
        let to = join(config_dir, &pick.file);
        let Some(w) = writes.iter_mut().find(|w| w.to == to) else {
            continue;
        };
        let backup = backed_up(fs, w).await?;
        let now = match fs.stat(&to).await? {
            Some(_) => read_bytes(fs, &Place::Printer(to)).await?,
            None => Vec::new(),
        };
        let here = chosen(&now, &pick.starts);
        if here == chosen(&backup, &pick.starts) || (here.is_empty() && !missing_helix) {
            continue;
        }
        write_instead(w, with_lines_of(&backup, &now, &pick.starts));
        kept = true;
    }
    Ok(kept)
}
