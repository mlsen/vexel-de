//! Shared lifetime and ownership rules for the desktop's control sockets.
use std::fs;
use std::io::{self, ErrorKind};
use std::os::fd::{AsFd, AsRawFd, BorrowedFd};
use std::os::unix::fs::{FileTypeExt, MetadataExt, OpenOptionsExt, PermissionsExt};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};

/// A handle to the directory entry, distinct from the listening descriptor.
/// Holding it open prevents the inode being reused while we check the path.
struct SocketFile {
    path: PathBuf,
    file: fs::File,
}

impl SocketFile {
    fn open(path: &Path) -> io::Result<Self> {
        let file = fs::OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_PATH | libc::O_NOFOLLOW)
            .open(path)?;
        let meta = file.metadata()?;
        // SAFETY: geteuid has no preconditions.
        if !meta.file_type().is_socket() || meta.uid() != unsafe { libc::geteuid() } {
            return Err(ErrorKind::AddrInUse.into());
        }
        Ok(Self {
            path: path.into(),
            file,
        })
    }

    fn make_private(&self) -> io::Result<()> {
        // chmod the inspected inode even if the configured path was replaced.
        fs::set_permissions(
            format!("/proc/self/fd/{}", self.file.as_raw_fd()),
            fs::Permissions::from_mode(0o600),
        )
    }

    fn remove_if_unchanged(&self) -> io::Result<()> {
        // Serialize the short check/unlink step between competing startups
        // and a previous instance shutting down. Never wait on another owner.
        let parent = self
            .path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or(Path::new("."));
        let directory = fs::File::open(parent)?;
        directory.try_lock()?;
        let original = self.file.metadata()?;
        let current = fs::symlink_metadata(&self.path)?;
        if (original.dev(), original.ino()) != (current.dev(), current.ino()) {
            return Err(ErrorKind::AddrInUse.into());
        }
        fs::remove_file(&self.path)
    }
}

fn reclaim(path: &Path, probe: impl FnOnce(&Path) -> io::Result<()>) -> io::Result<()> {
    let candidate = SocketFile::open(path)?;
    match probe(path) {
        Err(err) if err.kind() == ErrorKind::ConnectionRefused => candidate.remove_if_unchanged(),
        Err(err) => Err(err),
        Ok(()) => Err(ErrorKind::AddrInUse.into()),
    }
}

/// A nonblocking private listener. A second instance must never detach a live
/// server or silently remove unrelated data at a configured socket path.
pub struct ControlSocket {
    listener: UnixListener,
    entry: SocketFile,
}

impl ControlSocket {
    pub fn bind(path: &Path) -> io::Result<Self> {
        let listener = match UnixListener::bind(path) {
            Err(err) if err.kind() == ErrorKind::AddrInUse => {
                reclaim(path, |path| UnixStream::connect(path).map(drop))?;
                UnixListener::bind(path)?
            }
            result => result?,
        };
        let socket = Self {
            listener,
            entry: SocketFile::open(path)?,
        };
        socket.entry.make_private()?;
        socket.listener.set_nonblocking(true)?;
        Ok(socket)
    }
}

impl Drop for ControlSocket {
    fn drop(&mut self) {
        let _ = self.entry.remove_if_unchanged();
    }
}

impl AsFd for ControlSocket {
    fn as_fd(&self) -> BorrowedFd<'_> {
        self.listener.as_fd()
    }
}

impl std::ops::Deref for ControlSocket {
    type Target = UnixListener;

    fn deref(&self) -> &UnixListener {
        &self.listener
    }
}

pub fn peer_uid_matches(stream: &UnixStream) -> bool {
    let mut cred = libc::ucred {
        pid: 0,
        uid: u32::MAX,
        gid: u32::MAX,
    };
    let mut len = std::mem::size_of::<libc::ucred>() as libc::socklen_t;
    // SAFETY: the live socket and output buffers remain valid for this call.
    let rc = unsafe {
        libc::getsockopt(
            stream.as_raw_fd(),
            libc::SOL_SOCKET,
            libc::SO_PEERCRED,
            (&mut cred as *mut libc::ucred).cast(),
            &mut len,
        )
    };
    rc == 0 && cred.uid == unsafe { libc::geteuid() }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::ffi::OsStrExt;

    struct TestDir(PathBuf);

    impl TestDir {
        fn new(name: &str) -> Self {
            let path =
                std::env::temp_dir().join(format!("vexel-control-{name}-{}", std::process::id()));
            fs::create_dir(&path).unwrap();
            Self(path)
        }
    }

    impl Drop for TestDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn socket_node(path: &Path) {
        let name = std::ffi::CString::new(path.as_os_str().as_bytes()).unwrap();
        // SAFETY: mknod reads the NUL-terminated path while name is alive.
        let rc = unsafe { libc::mknod(name.as_ptr(), libc::S_IFSOCK | 0o600, 0) };
        assert_eq!(rc, 0, "{}", io::Error::last_os_error());
    }

    #[test]
    fn unrelated_paths_are_never_probed_or_unlinked() {
        let dir = TestDir::new("occupied");
        let file = dir.0.join("file");
        let link = dir.0.join("link");
        let socket = dir.0.join("socket");
        fs::write(&file, "keep").unwrap();
        socket_node(&socket);
        std::os::unix::fs::symlink(&socket, &link).unwrap();
        for path in [&file, &link, &dir.0] {
            assert!(reclaim(path, |_| panic!("unexpected probe")).is_err());
            assert!(ControlSocket::bind(path).is_err());
        }
        assert_eq!(fs::read_to_string(file).unwrap(), "keep");
        assert!(link.is_symlink());
        assert!(socket.exists());
    }

    #[test]
    fn only_a_refused_connection_reclaims_a_socket() {
        let dir = TestDir::new("stale");
        let path = dir.0.join("listener");
        socket_node(&path);
        assert!(reclaim(&path, |_| Ok(())).is_err());
        for kind in [
            ErrorKind::PermissionDenied,
            ErrorKind::TimedOut,
            ErrorKind::WouldBlock,
        ] {
            assert!(reclaim(&path, |_| Err(kind.into())).is_err());
            assert!(path.exists());
        }
        reclaim(&path, |_| Err(ErrorKind::ConnectionRefused.into())).unwrap();
        assert!(!path.exists());
    }

    #[test]
    fn a_replacement_during_a_probe_or_shutdown_survives() {
        let dir = TestDir::new("replaced");
        let path = dir.0.join("listener");
        socket_node(&path);
        let old = SocketFile::open(&path).unwrap();
        assert!(reclaim(&path, |path| {
            fs::remove_file(path).unwrap();
            socket_node(path);
            Err(ErrorKind::ConnectionRefused.into())
        })
        .is_err());
        assert!(path.exists());
        fs::remove_file(&path).unwrap();
        fs::write(&path, "replacement").unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o640)).unwrap();
        old.make_private().unwrap();
        assert_eq!(fs::metadata(&path).unwrap().mode() & 0o777, 0o640);
        assert!(old.remove_if_unchanged().is_err());
        assert_eq!(fs::read_to_string(&path).unwrap(), "replacement");
    }
}
