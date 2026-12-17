//! Cross-thread wake-up for the hand-written `poll()` loop.
//!
//! Worker threads call [`Waker::wake`] after sending a result over their channel; the
//! main loop adds [`Waker::fd`] to its poll set, so it sleeps until there is real work
//! instead of polling the channel on a short timeout.

use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::sync::Arc;

#[derive(Clone)]
pub struct Waker {
    fd: Option<Arc<OwnedFd>>,
}

impl Waker {
    pub fn new() -> Self {
        // SAFETY: plain syscall; a non-negative return value is a fresh fd we own.
        let raw = unsafe { libc::eventfd(0, libc::EFD_NONBLOCK | libc::EFD_CLOEXEC) };
        let fd = (raw >= 0).then(|| Arc::new(unsafe { OwnedFd::from_raw_fd(raw) }));
        Self { fd }
    }

    /// Readable while a wake-up is pending. `None` if no eventfd could be created; the
    /// caller then has to fall back to timed polling.
    pub fn fd(&self) -> Option<RawFd> {
        self.fd.as_ref().map(|f| f.as_raw_fd())
    }

    pub fn wake(&self) {
        if let Some(fd) = &self.fd {
            let one: u64 = 1;
            // SAFETY: writes 8 bytes from a valid u64 to an eventfd we own.
            unsafe {
                libc::write(fd.as_raw_fd(), (&one as *const u64).cast(), 8);
            }
        }
    }

    /// Resets the counter. Call before draining the channel(s) the fd guards, so a
    /// result sent during the drain still leaves the fd readable.
    pub fn drain(&self) {
        if let Some(fd) = &self.fd {
            let mut val: u64 = 0;
            // SAFETY: reads 8 bytes into a valid u64; the fd is non-blocking.
            unsafe {
                libc::read(fd.as_raw_fd(), (&mut val as *mut u64).cast(), 8);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wake_makes_fd_readable_and_drain_clears_it() {
        let w = Waker::new();
        let fd = w.fd().expect("eventfd");
        let readable = |fd| {
            let mut pfd = libc::pollfd {
                fd,
                events: libc::POLLIN,
                revents: 0,
            };
            unsafe { libc::poll(&mut pfd, 1, 0) > 0 }
        };
        assert!(!readable(fd));
        w.clone().wake();
        w.wake();
        assert!(readable(fd));
        w.drain();
        assert!(!readable(fd));
    }
}
