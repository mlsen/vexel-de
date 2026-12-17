//! Process-wide wake-up for the hand-written `poll()` loop.
//!
//! Background threads (thumbnails, previews, file jobs, mounts, drives, ...) call
//! [`wake`] after handing a result to the UI thread. The main loop has [`fd`] in its
//! poll set, so it can block until there is work instead of polling on a timer.

use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::sync::OnceLock;

static FD: OnceLock<Option<OwnedFd>> = OnceLock::new();

fn eventfd() -> Option<&'static OwnedFd> {
    FD.get_or_init(|| {
        // SAFETY: plain syscall; a non-negative result is a fresh fd we own.
        let raw = unsafe { libc::eventfd(0, libc::EFD_NONBLOCK | libc::EFD_CLOEXEC) };
        (raw >= 0).then(|| unsafe { OwnedFd::from_raw_fd(raw) })
    })
    .as_ref()
}

/// Readable while a wake-up is pending. `None` if no eventfd could be created; the
/// main loop then has to keep a short poll timeout while work is in flight.
pub fn fd() -> Option<RawFd> {
    eventfd().map(|f| f.as_raw_fd())
}

/// Wakes the main loop. Cheap, callable from any thread.
pub fn wake() {
    if let Some(fd) = eventfd() {
        let one: u64 = 1;
        // SAFETY: writes 8 bytes from a valid u64 to an eventfd we own.
        unsafe {
            libc::write(fd.as_raw_fd(), (&one as *const u64).cast(), 8);
        }
    }
}

/// Resets the counter. Call before draining the result channels, so a result sent
/// during the drain still leaves the fd readable for the next `poll()`.
pub fn drain() {
    if let Some(fd) = eventfd() {
        let mut val: u64 = 0;
        // SAFETY: reads 8 bytes into a valid u64; the fd is non-blocking.
        unsafe {
            libc::read(fd.as_raw_fd(), (&mut val as *mut u64).cast(), 8);
        }
    }
}
