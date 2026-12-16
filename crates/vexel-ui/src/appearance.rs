//! Cheap theme/locale change detection for VEXEL apps.
//!
//! `vexel-wm` rewrites `<ipc-socket>.state/appearance` whenever the theme or locale changes
//! (see `vexel_protocol::ipc::wm_state_dir`). Apps hold an [`AppearanceWatcher`] (an inotify
//! fd on that directory) and only call `query_wm_theme` / `query_wm_locale` when it fires,
//! instead of opening an IPC connection and transferring the whole theme every few seconds.
//!
//! If inotify is unavailable the watcher degrades to the old timed polling.

use std::ffi::CString;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::time::{Duration, Instant};

use vexel_protocol::ipc::{wm_state_dir, APPEARANCE_STAMP_FILE};

/// Polling interval used only when no inotify watch could be set up.
const FALLBACK_POLL: Duration = Duration::from_secs(4);

pub struct AppearanceWatcher {
    fd: Option<OwnedFd>,
    last_fallback: Instant,
}

impl Default for AppearanceWatcher {
    fn default() -> Self {
        Self::new()
    }
}

impl AppearanceWatcher {
    pub fn new() -> Self {
        Self::watching(&wm_state_dir())
    }

    fn watching(dir: &std::path::Path) -> Self {
        Self {
            fd: Self::init_inotify(dir),
            last_fallback: Instant::now(),
        }
    }

    fn init_inotify(dir: &std::path::Path) -> Option<OwnedFd> {
        // The WM normally creates it; creating it here too lets apps started first still
        // see the first change.
        if std::fs::create_dir_all(dir).is_ok() {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700));
        }
        let c_dir = CString::new(dir.as_os_str().as_encoded_bytes()).ok()?;
        unsafe {
            let raw = libc::inotify_init1(libc::IN_NONBLOCK | libc::IN_CLOEXEC);
            if raw < 0 {
                return None;
            }
            let fd = OwnedFd::from_raw_fd(raw);
            let mask = libc::IN_CLOSE_WRITE | libc::IN_MOVED_TO | libc::IN_CREATE;
            if libc::inotify_add_watch(fd.as_raw_fd(), c_dir.as_ptr(), mask) < 0 {
                return None;
            }
            Some(fd)
        }
    }

    /// File descriptor to add to the app's `poll()` set (readable on change), if any.
    pub fn fd(&self) -> Option<RawFd> {
        self.fd.as_ref().map(|f| f.as_raw_fd())
    }

    /// Returns `true` if the theme/locale may have changed since the last call.
    /// Non-blocking; consumes pending inotify events.
    pub fn changed(&mut self) -> bool {
        let Some(fd) = self.fd.as_ref() else {
            if self.last_fallback.elapsed() >= FALLBACK_POLL {
                self.last_fallback = Instant::now();
                return true;
            }
            return false;
        };
        let mut changed = false;
        let mut buf = [0u8; 4096];
        loop {
            let n = unsafe { libc::read(fd.as_raw_fd(), buf.as_mut_ptr().cast(), buf.len()) };
            if n <= 0 {
                break;
            }
            let n = n as usize;
            let mut off = 0usize;
            let hdr = std::mem::size_of::<libc::inotify_event>();
            while off + hdr <= n {
                // SAFETY: the kernel writes whole `inotify_event` records into `buf`.
                let ev: libc::inotify_event =
                    unsafe { std::ptr::read_unaligned(buf.as_ptr().add(off).cast()) };
                let name_len = ev.len as usize;
                let name_bytes = &buf[(off + hdr).min(n)..(off + hdr + name_len).min(n)];
                let name = name_bytes.split(|b| *b == 0).next().unwrap_or(&[]);
                if name == APPEARANCE_STAMP_FILE.as_bytes() {
                    changed = true;
                }
                off += hdr + name_len;
            }
        }
        changed
    }

    /// `poll()` timeout cap to use with this watcher: unbounded with inotify, the fallback
    /// poll interval without.
    pub fn max_sleep_ms(&self) -> Option<i32> {
        if self.fd.is_some() {
            None
        } else {
            Some(FALLBACK_POLL.as_millis() as i32)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_stamp_rewrites_only() {
        let tmp =
            std::env::temp_dir().join(format!("vexel-appearance-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        let mut w = AppearanceWatcher::watching(&tmp);
        assert!(w.fd().is_some());
        assert!(!w.changed());

        std::fs::write(tmp.join("unrelated"), b"x").unwrap();
        assert!(!w.changed());

        std::fs::write(tmp.join(APPEARANCE_STAMP_FILE), b"1").unwrap();
        assert!(w.changed());
        assert!(!w.changed());
        let _ = std::fs::remove_dir_all(&tmp);
    }
}
