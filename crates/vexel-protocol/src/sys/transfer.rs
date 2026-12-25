//! Shared primitives for copying, publishing and moving files.

use std::ffi::CString;
use std::fs::{self, File};
use std::io;
use std::os::fd::AsRawFd;
use std::path::Path;

/// Maximum length in bytes for a single entry in this directory.
pub fn name_max(dir: &Path) -> usize {
    CString::new(dir.as_os_str().as_encoded_bytes())
        .ok()
        .and_then(|path| {
            // SAFETY: path is a NUL-terminated directory name.
            usize::try_from(unsafe { libc::pathconf(path.as_ptr(), libc::_PC_NAME_MAX) }).ok()
        })
        .filter(|&max| max > 0)
        .unwrap_or(255)
}

/// Atomically make src available under dst only when that name is still free.
/// Callers decide how to handle file systems without this flag.
pub fn rename_exclusive(src: &Path, dst: &Path) -> io::Result<()> {
    let c_src = CString::new(src.as_os_str().as_encoded_bytes())?;
    let c_dst = CString::new(dst.as_os_str().as_encoded_bytes())?;
    // SAFETY: both are valid C strings for the duration of the call.
    let rc = unsafe {
        libc::renameat2(
            libc::AT_FDCWD,
            c_src.as_ptr(),
            libc::AT_FDCWD,
            c_dst.as_ptr(),
            libc::RENAME_NOREPLACE,
        )
    };
    if rc == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

/// Changes when the file is written to, or an entry of the folder comes or goes.
pub fn stamp(meta: &fs::Metadata) -> u64 {
    use std::hash::{Hash, Hasher};
    use std::os::unix::fs::MetadataExt;
    let mut h = std::hash::DefaultHasher::new();
    let len = if meta.is_dir() { 0 } else { meta.len() };
    // A replacement may have the old size and mtime (e.g. rsync preserves them).
    // ctime would also change when we remove another hard link in this same job.
    (
        meta.dev(),
        meta.ino(),
        meta.created().ok(),
        meta.mode(),
        len,
        meta.modified().ok(),
    )
        .hash(&mut h);
    h.finish()
}

/// Sum of the [`stamp`]s of `path` and everything below it, independent of
/// directory entry order. Read errors must abort a move, even halfway through.
pub fn tree_stamp(path: &Path) -> io::Result<u64> {
    let meta = fs::symlink_metadata(path)?;
    let mut sum = stamp(&meta);
    let mut dirs = Vec::new();
    if meta.is_dir() {
        dirs.push(path.to_owned());
    }
    while let Some(dir) = dirs.pop() {
        for entry in fs::read_dir(dir)? {
            let entry = entry?;
            let meta = entry.metadata()?;
            sum = sum.wrapping_add(stamp(&meta));
            if meta.is_dir() {
                dirs.push(entry.path());
            }
        }
    }
    Ok(sum)
}

/// Makes the drive of an open folder write out everything; reports write errors since
/// it was opened.
pub fn sync_drive(dir: Option<&File>) -> io::Result<()> {
    let Some(f) = dir else {
        // A folder one may write to but not read: write out all drives instead.
        unsafe { libc::sync() };
        return Ok(());
    };
    if unsafe { libc::syncfs(f.as_raw_fd()) } != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}
