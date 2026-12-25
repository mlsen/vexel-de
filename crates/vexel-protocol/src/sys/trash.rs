//! Coordination between Files and Disk. A transfer can be copying a whole folder
//! from another drive and will delete the source once the copy is complete.

use std::fs::{self, File, TryLockError};
use std::io;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::Path;

/// A user may redirect their home Trash to a second disk. On a removable drive,
/// however, following links in the trash layout could empty an unrelated directory.
/// Missing directories are fine during setup. Check before creating anything there.
pub fn check_layout(base: &Path, top: Option<&Path>) -> io::Result<()> {
    let bad = |path: &Path| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            format!(
                "{}: {}",
                path.display(),
                vexel_i18n::t("files.trash.err_layout")
            ),
        )
    };
    let inspect = |path: &Path| match fs::symlink_metadata(path) {
        Ok(meta) if meta.is_dir() => Ok(Some(meta)),
        Ok(_) => Err(bad(path)),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
    };
    if let Some(top) = top {
        let parent = base.parent().ok_or_else(|| bad(base))?;
        let sticky = inspect(parent)?.is_some_and(|m| m.mode() & 0o1000 != 0);
        // A shared .Trash must be sticky. Where other users can create our
        // directory too, the per-user folder has to belong to us.
        if parent != top && !sticky {
            return Err(bad(parent));
        }
        let Some(meta) = inspect(base)? else {
            return Ok(());
        };
        if sticky && meta.uid() != unsafe { libc::getuid() } {
            return Err(bad(base));
        }
    }
    inspect(&base.join("files"))?;
    inspect(&base.join("info"))?;
    Ok(())
}

pub enum Access {
    /// Move into the trash or restore from it. Multiple transfers can run together.
    Transfer,
    /// Delete all items and their metadata, only while the trash is idle.
    Empty,
}

pub struct TrashLock(File);

impl Drop for TrashLock {
    fn drop(&mut self) {
        // A concurrent fork may still have the descriptor until its exec.
        let _ = self.0.unlock();
    }
}

/// Keep the guard for the duration of the operation on this drive.
/// Lock the directory itself, so aliases use the same lock. Never wait for a job.
pub fn try_lock(files: &Path, access: Access) -> io::Result<TrashLock> {
    let dir = File::options()
        .read(true)
        .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW)
        .open(files)?;
    let result = match access {
        Access::Transfer => dir.try_lock_shared(),
        Access::Empty => dir.try_lock(),
    };
    match result {
        Ok(()) => Ok(TrashLock(dir)),
        Err(TryLockError::WouldBlock) => Err(io::Error::new(
            io::ErrorKind::ResourceBusy,
            vexel_i18n::t("files.trash.err_busy"),
        )),
        Err(TryLockError::Error(e)) => Err(e),
    }
}
