//! Watches the directories shown in the panes (inotify), so listings follow
//! changes made by other programs (downloads, a terminal, another window).

use std::collections::{HashMap, HashSet};
use std::ffi::CString;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

/// Wait this long after the last event before reloading, so a burst (copying
/// many files, an unpack) reloads once.
const SETTLE: Duration = Duration::from_millis(200);
/// Reload at least this often while events keep coming (a long download).
const MAX_DELAY: Duration = Duration::from_millis(1500);

const MASK: u32 = libc::IN_CREATE
    | libc::IN_DELETE
    | libc::IN_MOVED_FROM
    | libc::IN_MOVED_TO
    | libc::IN_CLOSE_WRITE
    | libc::IN_ATTRIB
    | libc::IN_DELETE_SELF
    | libc::IN_MOVE_SELF;

pub struct DirWatcher {
    fd: Option<OwnedFd>,
    by_dir: HashMap<PathBuf, i32>,
    by_wd: HashMap<i32, PathBuf>,
    /// Changed directories with (first, last) event time.
    pending: HashMap<PathBuf, (Instant, Instant)>,
}

impl DirWatcher {
    pub fn new() -> Self {
        let fd = unsafe {
            let raw = libc::inotify_init1(libc::IN_NONBLOCK | libc::IN_CLOEXEC);
            (raw >= 0).then(|| OwnedFd::from_raw_fd(raw))
        };
        if fd.is_none() {
            tracing::warn!(
                "inotify unavailable: file listings will not refresh on outside changes"
            );
        }
        Self {
            fd,
            by_dir: HashMap::new(),
            by_wd: HashMap::new(),
            pending: HashMap::new(),
        }
    }

    /// Watch exactly `dirs` from now on.
    pub fn set_dirs<'a>(&mut self, dirs: impl IntoIterator<Item = &'a Path>) {
        let Some(fd) = self.fd.as_ref().map(|f| f.as_raw_fd()) else {
            return;
        };
        let wanted: HashSet<&Path> = dirs.into_iter().collect();
        let stale: Vec<PathBuf> = self
            .by_dir
            .keys()
            .filter(|d| !wanted.contains(d.as_path()))
            .cloned()
            .collect();
        for dir in stale {
            if let Some(wd) = self.by_dir.remove(&dir) {
                self.by_wd.remove(&wd);
                unsafe { libc::inotify_rm_watch(fd, wd) };
            }
            self.pending.remove(&dir);
        }
        for dir in wanted {
            if self.by_dir.contains_key(dir) {
                continue;
            }
            let Ok(c_dir) = CString::new(dir.as_os_str().as_encoded_bytes()) else {
                continue;
            };
            let wd =
                unsafe { libc::inotify_add_watch(fd, c_dir.as_ptr(), MASK | libc::IN_ONLYDIR) };
            // Unwatchable (gone, no permission, watch limit): remember it anyway so
            // it is not retried on every loop turn; navigating away clears it.
            self.by_dir.insert(dir.to_path_buf(), wd);
            if wd >= 0 {
                self.by_wd.insert(wd, dir.to_path_buf());
            }
        }
    }

    /// The inotify fd, for the main loop's `poll()` set (readable on events).
    pub fn fd(&self) -> Option<std::os::fd::RawFd> {
        self.fd.as_ref().map(|f| f.as_raw_fd())
    }

    /// When the earliest pending change settles, i.e. `take_changed` has something.
    pub fn next_deadline(&self) -> Option<Instant> {
        self.pending
            .values()
            .map(|(first, last)| (*last + SETTLE).min(*first + MAX_DELAY))
            .min()
    }

    /// Directories whose contents changed and have settled; non-blocking.
    pub fn take_changed(&mut self) -> Vec<PathBuf> {
        self.drain_events(Instant::now());
        let now = Instant::now();
        let ready: Vec<PathBuf> = self
            .pending
            .iter()
            .filter(|(_, (first, last))| now - *last >= SETTLE || now - *first >= MAX_DELAY)
            .map(|(d, _)| d.clone())
            .collect();
        for d in &ready {
            self.pending.remove(d);
        }
        ready
    }

    fn drain_events(&mut self, now: Instant) {
        let Some(fd) = self.fd.as_ref().map(|f| f.as_raw_fd()) else {
            return;
        };
        let mut buf = [0u64; 512]; // 4 KiB, aligned for inotify_event
        loop {
            let n = unsafe { libc::read(fd, buf.as_mut_ptr().cast(), std::mem::size_of_val(&buf)) };
            if n <= 0 {
                return;
            }
            let bytes =
                unsafe { std::slice::from_raw_parts(buf.as_ptr().cast::<u8>(), n as usize) };
            let mut off = 0usize;
            let head = std::mem::size_of::<libc::inotify_event>();
            while off + head <= bytes.len() {
                let ev: libc::inotify_event =
                    unsafe { std::ptr::read_unaligned(bytes[off..].as_ptr().cast()) };
                off += head + ev.len as usize;
                if ev.mask & libc::IN_IGNORED != 0 {
                    // Watch dropped by the kernel (directory deleted): forget it.
                    if let Some(dir) = self.by_wd.remove(&ev.wd) {
                        self.by_dir.remove(&dir);
                    }
                    continue;
                }
                if let Some(dir) = self.by_wd.get(&ev.wd) {
                    self.pending
                        .entry(dir.clone())
                        .and_modify(|(_, last)| *last = now)
                        .or_insert((now, now));
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reports_a_change_once_it_settles() {
        let dir = std::env::temp_dir().join(format!("vexel-files-watch-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let mut w = DirWatcher::new();
        if w.fd.is_none() {
            return; // no inotify in this sandbox
        }
        w.set_dirs([dir.as_path()]);
        assert!(w.take_changed().is_empty());

        std::fs::write(dir.join("a.txt"), b"x").unwrap();
        std::thread::sleep(Duration::from_millis(20));
        assert!(w.take_changed().is_empty(), "reported before settling");
        std::thread::sleep(SETTLE + Duration::from_millis(50));
        assert_eq!(w.take_changed(), vec![dir.clone()]);
        assert!(w.take_changed().is_empty(), "reported twice");

        w.set_dirs(std::iter::empty());
        std::fs::write(dir.join("b.txt"), b"x").unwrap();
        std::thread::sleep(SETTLE + Duration::from_millis(50));
        assert!(w.take_changed().is_empty(), "unwatched dir reported");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
