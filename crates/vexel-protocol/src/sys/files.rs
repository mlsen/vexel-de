use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;

/// Read a regular file up to a hard limit. Check the open descriptor, so a
/// replacement between stat and open cannot bypass the check. In particular
/// opening a FIFO on the compositor or GUI thread must never wait for a writer.
pub fn read_bounded_file(path: &Path, limit: usize) -> io::Result<Vec<u8>> {
    read_regular(path, limit, libc::O_NOFOLLOW)
}

/// Like [read_bounded_file], but follow links to installed resources. Nix
/// profiles regularly link launchers and icons into the store.
pub fn read_bounded_resource(path: &Path, limit: usize) -> io::Result<Vec<u8>> {
    read_regular(path, limit, 0)
}

/// A launcher is a small UTF-8 text file. Ignore damaged or oversized entries
/// instead of blocking login, opening the start menu or enumerating file handlers.
pub fn read_desktop_entry(path: &Path) -> io::Result<String> {
    String::from_utf8(read_bounded_resource(path, 1024 * 1024)?)
        .map_err(|err| io::Error::new(io::ErrorKind::InvalidData, err))
}

fn read_regular(path: &Path, limit: usize, flags: i32) -> io::Result<Vec<u8>> {
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NONBLOCK | libc::O_NOCTTY | flags)
        .open(path)?;
    let meta = file.metadata()?;
    if !meta.is_file() {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    if meta.len() > limit as u64 {
        return Err(io::ErrorKind::FileTooLarge.into());
    }
    let mut bytes = Vec::with_capacity(meta.len() as usize);
    file.take((limit as u64).saturating_add(1))
        .read_to_end(&mut bytes)?;
    if bytes.len() > limit {
        return Err(io::ErrorKind::FileTooLarge.into());
    }
    Ok(bytes)
}

/// Replace a settings file without sharing staging files between calls. Use a
/// short name independent of the destination (which can already be NAME_MAX).
pub(crate) fn replace_with(
    path: &Path,
    write: impl FnOnce(&mut File) -> io::Result<()>,
) -> io::Result<()> {
    use std::sync::atomic::{AtomicU64, Ordering};
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let dir = path.parent().unwrap_or_else(|| Path::new("."));
    fs::create_dir_all(dir)?;
    for _ in 0..128 {
        let n = NEXT.fetch_add(1, Ordering::Relaxed);
        let temp = dir.join(format!(".vexel-{}-{n}.tmp", std::process::id()));
        if temp.file_name() == path.file_name() {
            continue;
        }
        let mut file = match OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&temp)
        {
            Ok(f) => f,
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e),
        };
        let result = write(&mut file).and_then(|()| fs::rename(&temp, path));
        if result.is_err() {
            let _ = fs::remove_file(&temp);
        }
        return result;
    }
    Err(io::ErrorKind::AlreadyExists.into())
}

pub(crate) fn write_atomic(path: &Path, content: &[u8]) -> io::Result<()> {
    replace_with(path, |file| file.write_all(content))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::{symlink, PermissionsExt};

    #[test]
    fn linked_launchers_work_but_pipes_and_oversized_files_are_skipped() {
        use std::os::unix::ffi::OsStrExt;
        let dir = std::env::temp_dir().join(format!("vexel-launcher-{}", std::process::id()));
        fs::create_dir(&dir).unwrap();
        let source = dir.join("source");
        let entry = dir.join("example.desktop");
        symlink(&source, &entry).unwrap();
        fs::write(&source, "[Desktop Entry]\nName=Grüße\n").unwrap();
        assert_eq!(
            read_desktop_entry(&entry).unwrap(),
            "[Desktop Entry]\nName=Grüße\n"
        );
        assert!(read_bounded_file(&entry, 1024).is_err());
        File::create(&source)
            .unwrap()
            .set_len(1024 * 1024 + 1)
            .unwrap();
        assert_eq!(
            read_desktop_entry(&entry).unwrap_err().kind(),
            io::ErrorKind::FileTooLarge
        );
        fs::remove_file(&source).unwrap();
        let name = std::ffi::CString::new(source.as_os_str().as_bytes()).unwrap();
        // SAFETY: name is a live NUL-terminated path.
        assert_eq!(unsafe { libc::mkfifo(name.as_ptr(), 0o600) }, 0);
        assert_eq!(
            read_desktop_entry(&entry).unwrap_err().kind(),
            io::ErrorKind::InvalidInput
        );
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn concurrent_settings_writes_are_private_and_do_not_reuse_old_staging_files() {
        let pid = std::process::id();
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("vexel-write-test-{pid}-{stamp}"));
        fs::create_dir(&dir).unwrap();
        let path = dir.join("term.kdl");
        let other = dir.join("notes");
        fs::write(&other, "unchanged").unwrap();
        symlink(&other, dir.join(format!(".term.kdl.tmp.{pid}"))).unwrap();
        let settings = crate::TermAppConfig::default();
        settings.save_to_file(&path).unwrap();
        assert_eq!(fs::read_to_string(&other).unwrap(), "unchanged");
        assert_eq!(fs::metadata(&path).unwrap().permissions().mode() & 0o077, 0);
        let start = std::sync::Barrier::new(8);
        std::thread::scope(|scope| {
            for _ in 0..8 {
                scope.spawn(|| {
                    start.wait();
                    settings.save_to_file(&path).unwrap();
                });
            }
        });
        let failed = replace_with(&path, |file| {
            file.write_all(b"partial")?;
            Err(io::Error::other("write failed"))
        });
        assert!(failed.is_err());
        assert_eq!(fs::read_to_string(&path).unwrap(), settings.to_kdl_string());
        assert!(write_atomic(&dir, b"cannot replace a directory").is_err());
        assert_eq!(fs::read_dir(&dir).unwrap().count(), 3);
        fs::remove_dir_all(dir).unwrap();
    }
}
