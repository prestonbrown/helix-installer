// SPDX-License-Identifier: GPL-3.0-or-later

//! Shell scripts a test puts on the PATH of the commands it runs.

use std::io::Write;
use std::path::Path;
use std::process::{Command, Stdio};

/// Writes `text` to `path` as an executable script. A child process writes it, never this one: a
/// file this process has open for writing is open in every child another test forks at that
/// moment too, and until that child execs, running the script fails with ETXTBSY, which a shell
/// looking through its PATH passes over in silence.
pub fn write_script(path: &Path, text: &str) {
    let mut child = Command::new("/bin/sh")
        .args(["-c", "cat > \"$1\" && chmod 755 \"$1\"", "sh"])
        .arg(path)
        .stdin(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(text.as_bytes())
        .unwrap();
    assert!(child.wait().unwrap().success(), "{}", path.display());
}
