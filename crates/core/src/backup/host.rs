// SPDX-License-Identifier: GPL-3.0-or-later

//! Free space on this computer, for a backup's space check.

use std::io;
use std::path::Path;

/// How much a folder on this computer can still take.
pub trait HostDisk: Send + Sync {
    /// Bytes the current user may still write on the filesystem holding `dir`, which exists.
    fn free_bytes(&self, dir: &Path) -> io::Result<u64>;
}

/// The real filesystems: `statvfs` on Unix, the disk holding the folder elsewhere.
pub struct SystemDisk;

#[cfg(unix)]
impl HostDisk for SystemDisk {
    fn free_bytes(&self, dir: &Path) -> io::Result<u64> {
        use std::ffi::CString;
        use std::os::unix::ffi::OsStrExt;
        let c = CString::new(dir.as_os_str().as_bytes())
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidInput, e))?;
        let mut st = std::mem::MaybeUninit::<libc::statvfs>::zeroed();
        // SAFETY: `c` is a valid NUL-terminated path and `st` is sized for statvfs to fill.
        let rc = unsafe { libc::statvfs(c.as_ptr(), st.as_mut_ptr()) };
        if rc != 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: statvfs returned 0, so it filled `st`.
        let st = unsafe { st.assume_init() };
        #[allow(clippy::unnecessary_cast)]
        Ok(st.f_bavail as u64 * st.f_frsize as u64)
    }
}

#[cfg(not(unix))]
impl HostDisk for SystemDisk {
    fn free_bytes(&self, dir: &Path) -> io::Result<u64> {
        let dir = std::fs::canonicalize(dir)?;
        let disks = sysinfo::Disks::new_with_refreshed_list();
        disks
            .list()
            .iter()
            .filter(|d| dir.starts_with(d.mount_point()))
            .max_by_key(|d| d.mount_point().as_os_str().len())
            .map(|d| d.available_space())
            .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "no disk holds this folder"))
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    #[test]
    fn a_real_folder_has_some_free_space_and_a_missing_one_is_an_error() {
        let t = tempfile::tempdir().unwrap();
        assert!(SystemDisk.free_bytes(t.path()).unwrap() > 0);
        assert!(SystemDisk.free_bytes(&t.path().join("missing")).is_err());
    }
}
