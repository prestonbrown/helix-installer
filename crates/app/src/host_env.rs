// SPDX-License-Identifier: GPL-3.0-or-later

//! Starting programs from the AppImage. It runs this app with variables that point into the
//! mounted image (`LD_LIBRARY_PATH` and a dozen more), and a program of the system's own that
//! inherits them loads the image's older libraries: where those are too old, `env`, `xdg-open`
//! and the next AppImage all fail to start.

use std::ffi::{OsStr, OsString};
use std::io;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

/// What a launcher that has not failed by then is taken to have done: opened the page.
const LAUNCHER_ANSWERS: Duration = Duration::from_secs(4);

/// What to change in `vars` for a program outside the image mounted at `appdir`: `None` removes
/// the variable. Lists of paths keep the entries that are not the image's.
fn outside_image(
    vars: impl IntoIterator<Item = (OsString, OsString)>,
    appdir: &Path,
) -> Vec<(OsString, Option<OsString>)> {
    let mut changes = Vec::new();
    for (name, value) in vars {
        // Set by the image's start script whatever the user had, and not a path.
        if name == "GTK_THEME" {
            changes.push((name, None));
            continue;
        }
        let entries: Vec<PathBuf> = std::env::split_paths(&value).collect();
        if !entries.iter().any(|e| e.starts_with(appdir)) {
            continue;
        }
        let own: Vec<PathBuf> = entries
            .into_iter()
            .filter(|e| !e.as_os_str().is_empty() && !e.starts_with(appdir))
            .collect();
        let kept = std::env::join_paths(own).ok().filter(|v| !v.is_empty());
        changes.push((name, kept));
    }
    changes
}

/// `cmd` with the system's own environment, when this app runs from an AppImage.
fn for_the_system(cmd: &mut Command) {
    let Some(appdir) = std::env::var_os("APPDIR").filter(|d| !d.is_empty()) else {
        return;
    };
    for (name, value) in outside_image(std::env::vars_os(), Path::new(&appdir)) {
        match value {
            Some(value) => cmd.env(name, value),
            None => cmd.env_remove(name),
        };
    }
}

/// Starts the AppImage at `image` as if the user had opened it.
pub fn start_image(image: &OsStr) -> io::Result<()> {
    let mut cmd = Command::new(image);
    for_the_system(&mut cmd);
    cmd.spawn().map(drop)
}

/// Opens `url` with the first of the desktop's launchers that does not fail. Blocks for up to
/// `LAUNCHER_ANSWERS` each.
pub fn open_page(url: &str) -> io::Result<()> {
    let mut last = io::Error::from(io::ErrorKind::NotFound);
    for mut cmd in open::commands(url) {
        for_the_system(&mut cmd);
        cmd.stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        match accepted(&mut cmd) {
            Ok(()) => return Ok(()),
            Err(e) => last = e,
        }
    }
    Err(last)
}

fn accepted(cmd: &mut Command) -> io::Result<()> {
    let mut child = cmd.spawn()?;
    let started = Instant::now();
    while started.elapsed() < LAUNCHER_ANSWERS {
        match child.try_wait()? {
            Some(status) if status.success() => return Ok(()),
            Some(status) => return Err(io::Error::other(format!("{cmd:?}: {status}"))),
            None => std::thread::sleep(Duration::from_millis(50)),
        }
    }
    // Some launchers stay until the browser closes; the thread collects their exit.
    std::thread::spawn(move || child.wait());
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_program_outside_the_image_gets_none_of_its_paths() {
        let vars = [
            (
                "LD_LIBRARY_PATH",
                "/tmp/.mount_Hx/usr/lib/:/tmp/.mount_Hx/lib64/:",
            ),
            ("PATH", "/tmp/.mount_Hx/usr/bin/:/home/me/bin:/usr/bin"),
            (
                "XDG_DATA_DIRS",
                "/tmp/.mount_Hx/usr/share:/usr/share:/opt/share",
            ),
            ("PYTHONHOME", "/tmp/.mount_Hx/usr/"),
            ("APPDIR", "/tmp/.mount_Hx"),
            ("GTK_THEME", "Adwaita:light"),
            ("HOME", "/home/me"),
            ("DISPLAY", ":1"),
            ("NEIGHBOR", "/tmp/.mount_Hx2/lib"),
        ];
        let vars = vars.map(|(k, v)| (OsString::from(k), OsString::from(v)));
        let mut changes = outside_image(vars, Path::new("/tmp/.mount_Hx"));
        changes.sort();
        let want = [
            ("APPDIR", None),
            ("GTK_THEME", None),
            ("LD_LIBRARY_PATH", None),
            ("PATH", Some("/home/me/bin:/usr/bin")),
            ("PYTHONHOME", None),
            ("XDG_DATA_DIRS", Some("/usr/share:/opt/share")),
        ];
        assert_eq!(
            changes,
            want.map(|(k, v)| (k.into(), v.map(OsString::from)))
        );
    }
}
