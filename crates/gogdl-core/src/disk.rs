//! Free-space checks used before an install starts.

use crate::error::{Error, Result};
use std::ffi::CString;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};

/// Bytes available for an unprivileged user at `path` or its nearest existing
/// parent.
pub fn available_space(path: &Path) -> Result<u64> {
    let existing = nearest_existing(path);
    let bytes = existing.as_os_str().as_bytes();
    let c_path = CString::new(bytes)
        .map_err(|_| Error::Invalid(format!("path contains NUL: {}", existing.display())))?;
    // SAFETY: `c_path` is a valid NUL-terminated path and `statvfs` only writes
    // into the provided structure.
    let mut stats: libc::statvfs = unsafe { std::mem::zeroed() };
    let status = unsafe { libc::statvfs(c_path.as_ptr(), &mut stats) };
    if status != 0 {
        return Err(Error::Io(std::io::Error::last_os_error()));
    }
    let fragment_size = if stats.f_frsize == 0 {
        stats.f_bsize as u64
    } else {
        stats.f_frsize as u64
    };
    Ok(fragment_size.saturating_mul(stats.f_bavail as u64))
}

/// Fail before writing when the install cannot fit.
pub fn ensure_space(path: &Path, needed: u64) -> Result<()> {
    let available = available_space(path)?;
    if needed > available {
        return Err(Error::DiskSpace {
            needed,
            available,
            path: path.to_path_buf(),
        });
    }
    Ok(())
}

fn nearest_existing(path: &Path) -> PathBuf {
    let mut current = path.to_path_buf();
    loop {
        if current.exists() {
            return current;
        }
        if !current.pop() {
            return PathBuf::from("/");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn existing_disk_reports_space() {
        let space = available_space(Path::new("/")).unwrap();
        assert!(space > 0);
    }
}
