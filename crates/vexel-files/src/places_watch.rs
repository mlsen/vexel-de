//! Sidebar places and network mounts, computed off the UI thread.
//!
//! Building the sidebar stats every standard folder, counts every trash, reads
//! `/proc/mounts` and the GVFS directory and checks each bookmark target. A bookmark
//! on a dead NFS / SMB share can block such a `stat` for minutes, so none of it may run
//! on the UI thread. A worker recomputes the snapshot when something it depends on
//! changes — the mount table (`POLLPRI` on `/proc/self/mounts`), the bookmarks file,
//! a trash, the GVFS directory, folders appearing in `$HOME` — or when the UI asks,
//! and only hands it over (and wakes the UI) when it differs from the last one.

use std::ffi::CString;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, Sender};
use std::time::Duration;

use crate::fs_ops::{discover_sidebar_places, home_dir, PlaceKind, SidebarPlace};
use crate::network::{discover_network_mounts, NetworkMount};

/// Recompute at least this often even without any change notification (watches that
/// could not be set up, bookmark targets on shares that come back, ...).
const FALLBACK: Duration = Duration::from_secs(30);
/// Let a burst of events (emptying the trash, a mount with several sub-mounts) settle.
const SETTLE: Duration = Duration::from_millis(250);

#[derive(Debug, Clone, PartialEq)]
pub struct PlacesSnapshot {
    /// Standard places, recent, trash, bookmarks; drives are added by the UI.
    pub base: Vec<SidebarPlace>,
    pub net_mounts: Vec<NetworkMount>,
}

/// Everything except drives (those come from UDisks2 on the UI side).
pub fn compute() -> PlacesSnapshot {
    let mut places = discover_sidebar_places();
    places.insert(
        1.min(places.len()),
        SidebarPlace::new(
            vexel_i18n::t("files.place_recent"),
            "RC",
            crate::recent::recent_dir(),
        ),
    );
    for b in crate::bookmarks::load() {
        places.push(SidebarPlace {
            kind: PlaceKind::Bookmark {
                missing: !b.path.is_dir(),
            },
            ..SidebarPlace::new(b.display_name(), "BM", b.path)
        });
    }
    PlacesSnapshot {
        base: places,
        net_mounts: discover_network_mounts(),
    }
}

pub struct PlacesWatcher {
    rx: Receiver<PlacesSnapshot>,
    /// eventfd the UI writes to ask for a recompute.
    kick: Option<OwnedFd>,
}

impl PlacesWatcher {
    pub fn spawn() -> Self {
        let (tx, rx) = mpsc::channel();
        // SAFETY: plain syscall; a non-negative result is a fresh fd we own.
        let kick = unsafe {
            let raw = libc::eventfd(0, libc::EFD_NONBLOCK | libc::EFD_CLOEXEC);
            (raw >= 0).then(|| OwnedFd::from_raw_fd(raw))
        };
        let kick_fd = kick.as_ref().map(|f| f.as_raw_fd()).unwrap_or(-1);
        let spawned = std::thread::Builder::new()
            .name("vexel-places".into())
            .spawn(move || run(tx, kick_fd));
        if spawned.is_err() {
            tracing::warn!("places worker could not start: sidebar will not refresh");
        }
        Self { rx, kick }
    }

    /// Asks the worker to recompute now (after bookmark edits, trash operations, a
    /// network mount, a locale change, ...). Never blocks.
    pub fn request(&self) {
        if let Some(fd) = &self.kick {
            let one: u64 = 1;
            // SAFETY: writes 8 bytes from a valid u64 to an eventfd we own.
            unsafe {
                libc::write(fd.as_raw_fd(), (&one as *const u64).cast(), 8);
            }
        }
    }

    /// The newest snapshot the worker produced since the last call, if any.
    pub fn take_latest(&self) -> Option<PlacesSnapshot> {
        self.rx.try_iter().last()
    }
}

fn run(tx: Sender<PlacesSnapshot>, kick_fd: RawFd) {
    // SAFETY: plain syscalls; non-negative results are fresh fds we own.
    let mounts = unsafe {
        let raw = libc::open(
            c"/proc/self/mounts".as_ptr(),
            libc::O_RDONLY | libc::O_CLOEXEC,
        );
        (raw >= 0).then(|| OwnedFd::from_raw_fd(raw))
    };
    let mut watches = Watches::new();
    let mut last: Option<PlacesSnapshot> = None;
    loop {
        // A panic in one round (logged) keeps the last snapshot; the next change or
        // the fallback timer tries again instead of the sidebar freezing for good.
        if let Some(snap) = crate::guard::catch("places", compute) {
            if last.as_ref() != Some(&snap) {
                last = Some(snap.clone());
                if tx.send(snap).is_err() {
                    return; // UI gone
                }
                crate::waker::wake();
            }
        }
        crate::guard::catch("places-watch", || watches.update());

        let mut pfds = [
            libc::pollfd {
                fd: mounts.as_ref().map(|f| f.as_raw_fd()).unwrap_or(-1),
                events: libc::POLLPRI,
                revents: 0,
            },
            libc::pollfd {
                fd: watches.fd(),
                events: libc::POLLIN,
                revents: 0,
            },
            libc::pollfd {
                fd: kick_fd,
                events: libc::POLLIN,
                revents: 0,
            },
        ];
        loop {
            let ret = unsafe {
                libc::poll(
                    pfds.as_mut_ptr(),
                    pfds.len() as libc::nfds_t,
                    FALLBACK.as_millis() as i32,
                )
            };
            if ret == 0 {
                break; // fallback timer
            }
            if ret < 0 {
                if std::io::Error::last_os_error().kind() == std::io::ErrorKind::Interrupted {
                    continue;
                }
                std::thread::sleep(FALLBACK);
                break;
            }
            // Mount table change (POLLPRI|POLLERR is reported once per change) or a kick.
            let mut relevant = pfds[0].revents != 0 || pfds[2].revents != 0;
            if pfds[1].revents != 0
                && crate::guard::catch("places-watch", || watches.drain()).unwrap_or(true)
            {
                relevant = true;
            }
            if relevant {
                break;
            }
            for p in &mut pfds {
                p.revents = 0;
            }
        }
        std::thread::sleep(SETTLE);
        crate::guard::catch("places-watch", || watches.drain());
        drain_eventfd(kick_fd);
    }
}

fn drain_eventfd(fd: RawFd) {
    if fd >= 0 {
        let mut val: u64 = 0;
        // SAFETY: reads 8 bytes into a valid u64; the fd is non-blocking.
        unsafe {
            libc::read(fd, (&mut val as *mut u64).cast(), 8);
        }
    }
}

/// What a watch descriptor stands for, to filter out irrelevant events.
#[derive(Clone, Copy, PartialEq)]
enum WatchKind {
    /// Any change (trash `files` dirs, GVFS mounts).
    Any,
    /// `$HOME`: only directories appearing / disappearing (Desktop, Documents, ...).
    HomeDirs,
    /// Directory of the bookmarks file: only that file.
    Bookmarks,
}

struct Watches {
    fd: Option<OwnedFd>,
    by_wd: std::collections::HashMap<i32, WatchKind>,
}

impl Watches {
    fn new() -> Self {
        // SAFETY: plain syscall; a non-negative result is a fresh fd we own.
        let fd = unsafe {
            let raw = libc::inotify_init1(libc::IN_NONBLOCK | libc::IN_CLOEXEC);
            (raw >= 0).then(|| OwnedFd::from_raw_fd(raw))
        };
        Self {
            fd,
            by_wd: Default::default(),
        }
    }

    fn fd(&self) -> RawFd {
        self.fd.as_ref().map(|f| f.as_raw_fd()).unwrap_or(-1)
    }

    /// (Re-)adds the watches; adding an existing one just returns its descriptor, and
    /// directories that appeared since (a USB stick's trash) get picked up.
    fn update(&mut self) {
        let dir_mask = libc::IN_CREATE
            | libc::IN_DELETE
            | libc::IN_MOVED_FROM
            | libc::IN_MOVED_TO
            | libc::IN_DELETE_SELF
            | libc::IN_MOVE_SELF
            | libc::IN_ONLYDIR;
        for t in crate::trash::all_trash_dirs() {
            self.add(&t.files, dir_mask, WatchKind::Any);
        }
        self.add(
            &crate::network::gvfs_runtime_dir(),
            dir_mask,
            WatchKind::Any,
        );
        self.add(&home_dir(), dir_mask, WatchKind::HomeDirs);
        if let Some(dir) = crate::bookmarks::file_path().parent() {
            self.add(dir, dir_mask | libc::IN_CLOSE_WRITE, WatchKind::Bookmarks);
        }
    }

    fn add(&mut self, dir: &Path, mask: u32, kind: WatchKind) {
        let Some(fd) = self.fd.as_ref().map(|f| f.as_raw_fd()) else {
            return;
        };
        let Ok(c) = CString::new(dir.as_os_str().as_encoded_bytes()) else {
            return;
        };
        // SAFETY: valid fd and NUL-terminated path.
        let wd = unsafe { libc::inotify_add_watch(fd, c.as_ptr(), mask) };
        if wd >= 0 {
            self.by_wd.insert(wd, kind);
        }
    }

    /// Consumes pending events; true if one of them matters for the sidebar.
    fn drain(&mut self) -> bool {
        let Some(fd) = self.fd.as_ref().map(|f| f.as_raw_fd()) else {
            return false;
        };
        let bookmarks_name: Option<PathBuf> =
            crate::bookmarks::file_path().file_name().map(PathBuf::from);
        let mut relevant = false;
        let mut buf = [0u64; 512]; // 4 KiB, aligned for inotify_event
        loop {
            // SAFETY: reads into a valid, suitably aligned buffer; non-blocking fd.
            let n = unsafe { libc::read(fd, buf.as_mut_ptr().cast(), std::mem::size_of_val(&buf)) };
            if n <= 0 {
                return relevant;
            }
            // SAFETY: the kernel wrote `n` bytes into `buf`.
            let bytes =
                unsafe { std::slice::from_raw_parts(buf.as_ptr().cast::<u8>(), n as usize) };
            let head = std::mem::size_of::<libc::inotify_event>();
            let mut off = 0usize;
            while off + head <= bytes.len() {
                // SAFETY: the kernel writes whole `inotify_event` records.
                let ev: libc::inotify_event =
                    unsafe { std::ptr::read_unaligned(bytes[off..].as_ptr().cast()) };
                let name_bytes = &bytes[(off + head).min(bytes.len())
                    ..(off + head + ev.len as usize).min(bytes.len())];
                let name = name_bytes.split(|b| *b == 0).next().unwrap_or(&[]);
                off += head + ev.len as usize;
                if ev.mask & libc::IN_IGNORED != 0 {
                    self.by_wd.remove(&ev.wd);
                    relevant = true;
                    continue;
                }
                relevant |= match self.by_wd.get(&ev.wd) {
                    Some(WatchKind::Any) | None => true,
                    Some(WatchKind::HomeDirs) => ev.mask & libc::IN_ISDIR != 0,
                    Some(WatchKind::Bookmarks) => bookmarks_name
                        .as_deref()
                        .is_some_and(|b| b.as_os_str().as_encoded_bytes() == name),
                };
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn snapshot_has_home_recent_and_trash() {
        let snap = compute();
        assert_eq!(snap.base.first().map(|p| p.path.clone()), Some(home_dir()));
        assert!(snap.base.iter().any(|p| crate::recent::is_recent(&p.path)));
        assert!(snap.base.iter().any(|p| p.kind == PlaceKind::Trash));
    }

    #[test]
    fn worker_delivers_a_first_snapshot_and_answers_requests() {
        let w = PlacesWatcher::spawn();
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        let mut got = None;
        while got.is_none() && std::time::Instant::now() < deadline {
            got = w.take_latest();
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(got.is_some(), "no initial snapshot");
        // A request must not block the caller.
        w.request();
    }
}
