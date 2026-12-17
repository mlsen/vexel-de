//! Wake sources for the hand-written `poll()` loop.
//!
//! * [`channel`] hands out a [`WakeSender`]: worker threads (PAM auth, fprintd) send their
//!   results through it, which also makes the process-wide eventfd ([`fd`]) readable, so
//!   the main loop can block in `poll()` instead of checking its channels on a timer.
//! * [`MinuteTimer`] is a `CLOCK_REALTIME` timerfd for the clock. Unlike a `poll()`
//!   timeout (monotonic, stops during suspend) it fires right after resume and when the
//!   wall clock is set, so the lock screen never shows a stale time after opening the lid.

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
/// loop then has to keep a short poll timeout while a worker is busy.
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

/// Absolute `CLOCK_REALTIME` timer (see the module docs).
pub struct MinuteTimer {
    fd: Option<OwnedFd>,
}

impl MinuteTimer {
    pub fn new() -> Self {
        // SAFETY: plain syscall; a non-negative result is a fresh fd we own.
        let raw = unsafe {
            libc::timerfd_create(libc::CLOCK_REALTIME, libc::TFD_NONBLOCK | libc::TFD_CLOEXEC)
        };
        let fd = (raw >= 0).then(|| unsafe { OwnedFd::from_raw_fd(raw) });
        Self { fd }
    }

    /// Readable once the armed time has passed (or the wall clock was set). `None` if no
    /// timerfd could be created; the caller then needs a `poll()` timeout instead.
    pub fn fd(&self) -> Option<RawFd> {
        self.fd.as_ref().map(|f| f.as_raw_fd())
    }

    /// Fires at `unix_secs` (wall clock), or earlier if the clock is set.
    pub fn arm_at(&self, unix_secs: i64) {
        let Some(fd) = &self.fd else {
            return;
        };
        let spec = libc::itimerspec {
            it_interval: libc::timespec {
                tv_sec: 0,
                tv_nsec: 0,
            },
            it_value: libc::timespec {
                tv_sec: unix_secs as libc::time_t,
                tv_nsec: 0,
            },
        };
        // SAFETY: valid fd and itimerspec; the old value is not requested.
        unsafe {
            libc::timerfd_settime(
                fd.as_raw_fd(),
                libc::TFD_TIMER_ABSTIME | libc::TFD_TIMER_CANCEL_ON_SET,
                &spec,
                std::ptr::null_mut(),
            );
        }
    }

    /// Consumes a pending expiry; `true` if the timer fired or the clock was set.
    pub fn take_fired(&self) -> bool {
        let Some(fd) = &self.fd else {
            return false;
        };
        let mut val: u64 = 0;
        // SAFETY: reads 8 bytes into a valid u64; the fd is non-blocking.
        let n = unsafe { libc::read(fd.as_raw_fd(), (&mut val as *mut u64).cast(), 8) };
        // ECANCELED: the wall clock was set (TFD_TIMER_CANCEL_ON_SET).
        n == 8 || std::io::Error::last_os_error().raw_os_error() == Some(libc::ECANCELED)
    }
}

/// Start of the next wall-clock minute after `unix_secs`.
pub fn next_minute(unix_secs: i64) -> i64 {
    unix_secs - unix_secs.rem_euclid(60) + 60
}

#[cfg(test)]
mod tests {
    use super::*;

    fn readable_within(fd: RawFd, ms: i32) -> bool {
        let mut pfd = libc::pollfd {
            fd,
            events: libc::POLLIN,
            revents: 0,
        };
        unsafe { libc::poll(&mut pfd, 1, ms) > 0 }
    }

    fn readable(fd: RawFd) -> bool {
        readable_within(fd, 0)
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

    #[test]
    fn minute_timer_fires_for_past_time() {
        let t = MinuteTimer::new();
        let fd = t.fd().expect("timerfd");
        assert!(!t.take_fired());
        t.arm_at(1);
        // The expiry is delivered by the next hrtimer interrupt, not synchronously.
        assert!(readable_within(fd, 1000));
        assert!(t.take_fired());
        assert!(!t.take_fired());
    }

    #[test]
    fn next_minute_rounds_up() {
        assert_eq!(next_minute(0), 60);
        assert_eq!(next_minute(59), 60);
        assert_eq!(next_minute(60), 120);
        assert_eq!(next_minute(61), 120);
    }
}
