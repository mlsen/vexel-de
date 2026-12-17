//! Process-wide wake-up for the hand-written `poll()` loop.
//!
//! Worker threads (network, bluetooth, audio, power, time, tools, users, wallpaper
//! picker, managed-nix apply, ...) send their results through a [`WakeSender`] from
//! [`channel`], which also makes the eventfd ([`fd`]) readable. The main loop has that fd
//! in its poll set, so it can block until there is work instead of polling on a timer.

use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::sync::mpsc::{self, Receiver, SendError, Sender};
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

/// Readable while a wake-up is pending. `None` if no eventfd could be created; the main
/// loop then has to fall back to a short poll timeout.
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

/// `mpsc::Sender` that wakes the main loop after every send, and once more when dropped
/// (after disconnecting), so a worker that dies without a result is noticed right away.
pub struct WakeSender<T> {
    tx: Option<Sender<T>>,
}

impl<T> WakeSender<T> {
    pub fn send(&self, value: T) -> Result<(), SendError<T>> {
        let res = match &self.tx {
            Some(tx) => tx.send(value),
            None => Err(SendError(value)),
        };
        wake();
        res
    }
}

impl<T> Clone for WakeSender<T> {
    fn clone(&self) -> Self {
        Self {
            tx: self.tx.clone(),
        }
    }
}

impl<T> Drop for WakeSender<T> {
    fn drop(&mut self) {
        // Disconnect first, then wake: the loop must see `Disconnected` once it runs.
        drop(self.tx.take());
        wake();
    }
}

/// Like `mpsc::channel`, but the sender wakes the main loop.
pub fn channel<T>() -> (WakeSender<T>, Receiver<T>) {
    let (tx, rx) = mpsc::channel();
    (WakeSender { tx: Some(tx) }, rx)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn readable(fd: RawFd) -> bool {
        let mut pfd = libc::pollfd {
            fd,
            events: libc::POLLIN,
            revents: 0,
        };
        unsafe { libc::poll(&mut pfd, 1, 0) > 0 }
    }

    #[test]
    fn sender_wakes_on_send_and_drop() {
        let fd = fd().expect("eventfd");
        drain();
        let (tx, rx) = channel::<u32>();
        assert!(!readable(fd));
        tx.send(7).unwrap();
        assert!(readable(fd));
        drain();
        assert!(!readable(fd));
        assert_eq!(rx.try_recv(), Ok(7));
        drop(tx);
        assert!(readable(fd));
        assert_eq!(rx.try_recv(), Err(mpsc::TryRecvError::Disconnected));
        drain();
    }
}
