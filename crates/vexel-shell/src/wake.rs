//! Process-wide wake-up channel for the shell's `poll()` loop.
//!
//! Background workers (system status, tray) deliver results over `mpsc` channels; without a
//! wake-up the UI thread would only see them on its next timeout. Workers call [`notify`]
//! after sending, which makes the main loop's `poll()` return immediately, so the loop itself
//! can sleep for long periods while idle.

use std::os::fd::{AsRawFd, RawFd};
use std::os::unix::net::UnixDatagram;
use std::sync::OnceLock;

struct WakePair {
    rx: UnixDatagram,
    tx: UnixDatagram,
}

static WAKE: OnceLock<Option<WakePair>> = OnceLock::new();

fn pair() -> Option<&'static WakePair> {
    WAKE.get_or_init(|| {
        let (rx, tx) = UnixDatagram::pair().ok()?;
        rx.set_nonblocking(true).ok()?;
        tx.set_nonblocking(true).ok()?;
        Some(WakePair { rx, tx })
    })
    .as_ref()
}

/// Wakes the main loop (non-blocking; a full socket buffer already means a pending wake-up).
pub fn notify() {
    if let Some(p) = pair() {
        let _ = p.tx.send(&[1]);
    }
}

/// File descriptor to include in the main loop's `poll()` set.
pub fn fd() -> Option<RawFd> {
    pair().map(|p| p.rx.as_raw_fd())
}

/// Clears pending wake-ups (call once per loop iteration before draining worker channels).
pub fn drain() {
    if let Some(p) = pair() {
        let mut buf = [0u8; 64];
        while p.rx.recv(&mut buf).is_ok() {}
    }
}
