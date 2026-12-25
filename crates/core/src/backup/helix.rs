//! What HelixScreen has in a printer's config folder, and what a restore does with it.

use super::{
    join, left_out_of, sha256_bytes, tempfile_path, FileRecord, Found, Part, Place, PrinterFs,
    Service, Write,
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
    /// How to stop and start HelixScreen. A running HelixScreen writes its settings from memory,
    /// over any that are put back beneath it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub service: Option<Service>,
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
        let keep: &[String] = if installed { &self.settings } else { &[] };
        left_out_of(&self.payload, keep, path)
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
/// place of the first. A backup with none of them gets options below its first section header,
/// and `[include]` lines at the top. Options in a backup with no section get the one from `now`.
fn with_lines_of(backup: &[u8], now: &[u8], starts: &[String]) -> Vec<u8> {
    let mut keep: Vec<u8> = Vec::new();
    for l in lines(now).filter(|l| starts_with_any(l, starts)) {
        keep.extend_from_slice(l);
        if !l.ends_with(b"\n") {
            keep.push(b'\n');
        }
    }
    let is_option = !keep.is_empty() && !line_starts(&keep, "[");
    let mut headed = Vec::new();
    if is_option && !lines(backup).any(|l| line_starts(l, "[")) {
        let above = lines(now).take_while(|l| !starts_with_any(l, starts));
        headed.extend_from_slice(above.filter(|l| line_starts(l, "[")).last().unwrap_or(b""));
        headed.extend_from_slice(backup);
    }
    let backup = if headed.is_empty() { backup } else { &headed };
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

/// Whether `line` is the header of section `name`, as Moonraker reads one.
fn is_header(line: &[u8], name: &str) -> bool {
    let Some(rest) = line.strip_prefix(b"[") else {
        return false;
    };
    let Some(end) = rest.iter().position(|b| *b == b']') else {
        return false;
    };
    rest[..end].trim_ascii() == name.as_bytes()
}

const UPDATER: &str = "update_manager helixscreen";
/// The same section as the installer switches it off: every line behind `#~ `, up to `OFF_END`.
const OFF_START: &[u8] = b"#~ [update_manager helixscreen]";
const OFF_END: &[u8] = b"#~ # end [update_manager helixscreen]";

/// Drops the comment lines that end `out`, and one blank line above them: what HelixScreen's
/// installer writes above its section.
fn drop_comment_above(out: &mut Vec<&[u8]>) {
    while out.last().is_some_and(|l| l.trim_ascii().starts_with(b"#")) {
        out.pop();
    }
    if out.last().is_some_and(|l| l.trim_ascii().is_empty()) {
        out.pop();
    }
}

/// `conf` without `[update_manager helixscreen]`, on or switched off, and the comment above it.
/// Blank and comment lines between its last option and the next section stay. `None` when it
/// has no such section.
fn without_updater(conf: &[u8]) -> Option<Vec<u8>> {
    let all: Vec<&[u8]> = lines(conf).collect();
    let mut out: Vec<&[u8]> = Vec::with_capacity(all.len());
    let mut i = 0;
    while i < all.len() {
        let line = all[i];
        let mut end = i;
        if is_header(line, UPDATER) {
            end = i + 1;
            let body = all[end..].iter().take_while(|l| !l.starts_with(b"["));
            for (n, l) in body.enumerate() {
                let l = l.trim_ascii();
                if !l.is_empty() && !l.starts_with(b"#") {
                    end = i + n + 2;
                }
            }
        } else if line.trim_ascii_end() == OFF_START {
            // Only a whole block: one that was edited by hand is the user's.
            let mut body = all[i + 1..].iter();
            let last = body.position(|l| {
                l.trim_ascii_end() == OFF_END || !l.starts_with(b"#~ ") || l.starts_with(b"#~ [")
            });
            if let Some(n) = last.filter(|n| all[i + 1 + n].trim_ascii_end() == OFF_END) {
                end = i + n + 2;
            }
        }
        if end > i {
            drop_comment_above(&mut out);
            i = end;
        } else {
            out.push(line);
            i += 1;
        }
    }
    (out.len() < all.len()).then(|| out.concat())
}

/// What an `[include ...]` line names, as written.
fn included(line: &[u8]) -> Option<&str> {
    let rest = line.strip_prefix(b"[include ")?;
    let end = rest.iter().position(|b| *b == b']')?;
    std::str::from_utf8(&rest[..end]).ok().map(str::trim)
}

/// `name`, as `file` includes it, relative to the config folder. `None` for a path that leads
/// out of it.
fn include_path(file: &str, name: &str) -> Option<String> {
    let mut at: Vec<&str> = file.split('/').collect();
    at.pop();
    for part in name.split('/') {
        match part {
            "" if at.is_empty() => return None,
            "" | "." => {}
            ".." => {
                at.pop()?;
            }
            p => at.push(p),
        }
    }
    Some(at.join("/"))
}

/// Whether the path `name` fits `pattern`, whose `*` stands for any text inside one folder.
fn fits(pattern: &str, name: &str) -> bool {
    match pattern.split_once('*') {
        None => pattern == name,
        Some((head, tail)) => name.strip_prefix(head).is_some_and(|rest| {
            let folder = rest.find('/').unwrap_or(rest.len());
            (0..=folder)
                .filter(|n| rest.is_char_boundary(*n))
                .any(|n| fits(tail, &rest[n..]))
        }),
    }
}

/// Takes HelixScreen's update entry out of the Moonraker config a restore writes, and says
/// whether there was one: with HelixScreen not installed, Moonraker would offer an update of
/// nothing. The files are `moonraker.conf` (a firmware's `user.moonraker.conf` too) and what
/// they include. A file that held only the entry is left out together with its include, unless
/// the printer has the file now.
pub(super) async fn drop_updater(
    fs: &mut dyn PrinterFs,
    found: &Found,
    config_dir: &str,
    writes: &mut Vec<Write>,
) -> Result<bool, String> {
    let config = found.record.files.iter();
    let config: Vec<&FileRecord> = config.filter(|f| f.part == Part::Config).collect();
    let mut texts: Vec<(&str, Vec<u8>)> = Vec::new();
    let mut read: Vec<&str> = config
        .iter()
        .map(|f| f.path.as_str())
        .filter(|p| p.ends_with("moonraker.conf"))
        .collect();
    while let Some(path) = read.pop() {
        if texts.iter().any(|(p, _)| *p == path) {
            continue;
        }
        let text = read_bytes(fs, &found.place.file(Part::Config, path)).await?;
        for name in lines(&text).filter_map(included) {
            let Some(pattern) = include_path(path, name) else {
                continue;
            };
            let named = config.iter().map(|f| f.path.as_str());
            read.extend(named.filter(|f| fits(&pattern, f)));
        }
        texts.push((path, text));
    }

    let written = |path: &str| {
        let to = join(config_dir, path);
        writes.iter().any(|w| w.to == to)
    };
    // Every include of `path` is a line of its own in a file this restore writes.
    let includes_can_go = |path: &str| {
        texts.iter().all(|(by, text)| {
            lines(text)
                .filter_map(|l| include_path(by, included(l)?))
                .filter(|pattern| fits(pattern, path))
                .all(|pattern| pattern == path && written(by))
        })
    };
    let mut changed: Vec<&str> = Vec::new();
    let mut gone: Vec<&str> = Vec::new();
    let mut without: Vec<(&str, Vec<u8>)> = Vec::new();
    for (path, text) in &texts {
        let Some(rest) = without_updater(text).filter(|_| written(path)) else {
            continue;
        };
        let only_it = rest.trim_ascii().is_empty() && !path.ends_with("moonraker.conf");
        let to = join(config_dir, path);
        if only_it && includes_can_go(path) && fs.stat(&to).await?.is_none() {
            gone.push(path);
        }
        changed.push(path);
        without.push((path, rest));
    }
    for (path, rest) in without {
        if let Some(t) = texts.iter_mut().find(|(p, _)| *p == path) {
            t.1 = rest;
        }
    }
    let dropped = !changed.is_empty();
    for (path, text) in &mut texts {
        let kept: Vec<&[u8]> = lines(text)
            .filter(|l| {
                let file = included(l).and_then(|name| include_path(path, name));
                !file.is_some_and(|f| gone.contains(&f.as_str()))
            })
            .collect();
        let kept = kept.concat();
        if kept.len() < text.len() {
            *text = kept;
            changed.push(path);
        }
    }
    writes.retain(|w| !gone.iter().any(|g| w.to == join(config_dir, g)));
    for (path, text) in texts.into_iter().filter(|(p, _)| changed.contains(p)) {
        let to = join(config_dir, path);
        if let Some(w) = writes.iter_mut().find(|w| w.to == to) {
            backed_up(fs, w).await?;
            write_instead(w, text);
        }
    }
    Ok(dropped)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn stripped(conf: &str) -> Option<String> {
        without_updater(conf.as_bytes()).map(|b| String::from_utf8(b).unwrap())
    }

    #[test]
    fn the_update_entry_goes_with_its_comment_and_nothing_else_does() {
        let written = "\n# HelixScreen Update Manager\n# NOTE: type: web\n\
                       [update_manager helixscreen]\ntype: web\npath: /opt/helixscreen\n";
        let off = "\n# HelixScreen Update Manager\n#~ [update_manager helixscreen]\n\
                   #~ type: web\n#~ # end [update_manager helixscreen]\n";
        let before = "[server]\nport: 7125\r\n# mine\n\n";
        let after = "\n# about mainsail\n[update_manager mainsail]\ntype: web";
        for entry in [written, off] {
            assert_eq!(
                stripped(&format!("{before}{entry}{after}")).as_deref(),
                Some(format!("{before}{after}").as_str())
            );
            assert_eq!(stripped(entry).as_deref(), Some(""));
        }
        assert_eq!(stripped(&format!("{before}{after}")), None);
        // Another client's section, and a switched-off block cut short by hand.
        assert_eq!(stripped("[update_manager helixscreen2]\ntype: web\n"), None);
        assert_eq!(
            stripped("#~ [update_manager helixscreen]\n#~ type: web\n[server]\n"),
            None
        );
    }

    #[test]
    fn includes_are_found_from_the_file_that_names_them() {
        assert_eq!(
            include_path("mod/moonraker.conf", "../user/*.conf").as_deref(),
            Some("user/*.conf")
        );
        assert_eq!(include_path("moonraker.conf", "../x.conf"), None);
        assert_eq!(include_path("moonraker.conf", "/etc/x.conf"), None);
        assert!(fits("user/*.conf", "user/helix.conf"));
        assert!(!fits("user/*.conf", "user/old/helix.conf"));
        assert!(!fits("*.conf", "helix.cfg"));
    }
}
