//! Coordination between Files and Disk. A transfer can be copying a whole folder
//! from another drive and will delete the source once the copy is complete.

use std::fs::{File, TryLockError};
use std::io;
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;

pub enum Access {
    /// Move into the trash or restore from it. Multiple transfers can run together.
    Transfer,
    /// Delete all items and their metadata, only while the trash is idle.
    Empty,
}

/// Keep the returned file open for the duration of the operation on this drive.
/// Lock the directory itself, so aliases use the same lock. Never wait for a job.
pub fn try_lock(files: &Path, access: Access) -> io::Result<File> {
    let dir = File::options()
        .read(true)
        .custom_flags(libc::O_DIRECTORY)
        .open(files)?;
    let result = match access {
        Access::Transfer => dir.try_lock_shared(),
        Access::Empty => dir.try_lock(),
    };
    match result {
        Ok(()) => Ok(dir),
        Err(TryLockError::WouldBlock) => Err(io::Error::new(
            io::ErrorKind::ResourceBusy,
            vexel_i18n::t("files.trash.err_busy"),
        )),
        Err(TryLockError::Error(e)) => Err(e),
    }
}
