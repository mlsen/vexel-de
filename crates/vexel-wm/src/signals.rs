//! Graceful shutdown on SIGTERM / SIGINT / SIGHUP.
//!
//! Without a handler the default action kills vexel-wm outright: the libseat
//! session is never dropped, so the VT stays in graphics mode with the keyboard
//! off, and clients die mid-request. A self-pipe turns the signal into a calloop
//! event that takes the regular `request_exit()` path instead.

use std::io;
use std::os::fd::{AsFd, AsRawFd, FromRawFd, IntoRawFd, OwnedFd, RawFd};
use std::sync::atomic::{AtomicI32, Ordering};

use smithay::reexports::calloop::generic::Generic;
use smithay::reexports::calloop::{Interest, LoopHandle, Mode, PostAction};
use tracing::{info, warn};

use crate::state::VexelState;

/// Write end of the self-pipe, read by the async-signal-safe handler.
static WAKE_FD: AtomicI32 = AtomicI32::new(-1);

const SHUTDOWN_SIGNALS: [libc::c_int; 3] = [libc::SIGTERM, libc::SIGINT, libc::SIGHUP];

extern "C" fn on_shutdown_signal(signo: libc::c_int) {
    let fd = WAKE_FD.load(Ordering::Relaxed);
    if fd >= 0 {
        let byte = signo as u8;
        // SAFETY: write(2) is async-signal-safe; a full pipe only drops a duplicate wakeup
        unsafe {
            libc::write(fd, (&byte as *const u8).cast(), 1);
        }
    }
}

fn pipe_nonblocking() -> io::Result<(OwnedFd, OwnedFd)> {
    let mut fds: [RawFd; 2] = [-1; 2];
    // SAFETY: fds points to two writable c_ints
    if unsafe { libc::pipe2(fds.as_mut_ptr(), libc::O_NONBLOCK | libc::O_CLOEXEC) } != 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: pipe2 just returned these two fresh descriptors to us
    Ok(unsafe { (OwnedFd::from_raw_fd(fds[0]), OwnedFd::from_raw_fd(fds[1])) })
}

/// Route shutdown signals into the event loop so the backend exits cleanly.
pub fn install_shutdown_handler(handle: &LoopHandle<'static, VexelState>) -> io::Result<()> {
    let (read_end, write_end) = pipe_nonblocking()?;
    // The handler needs the write end for the whole process lifetime
    WAKE_FD.store(write_end.into_raw_fd(), Ordering::Relaxed);

    for signo in SHUTDOWN_SIGNALS {
        // SAFETY: zeroed sigaction is valid; the handler only calls write(2)
        unsafe {
            let mut action: libc::sigaction = std::mem::zeroed();
            action.sa_sigaction = on_shutdown_signal as *const () as libc::sighandler_t;
            action.sa_flags = libc::SA_RESTART;
            libc::sigemptyset(&mut action.sa_mask);
            if libc::sigaction(signo, &action, std::ptr::null_mut()) != 0 {
                return Err(io::Error::last_os_error());
            }
        }
    }

    handle
        .insert_source(
            Generic::new(read_end, Interest::READ, Mode::Level),
            |_, fd, state| {
                let mut buf = [0u8; 16];
                // SAFETY: reading into a local buffer from our own non-blocking pipe
                let n = unsafe {
                    libc::read(fd.as_fd().as_raw_fd(), buf.as_mut_ptr().cast(), buf.len())
                };
                if n > 0 {
                    info!(signal = buf[0], "shutdown signal received, exiting cleanly");
                    state.request_exit();
                }
                Ok(PostAction::Continue)
            },
        )
        .map_err(|e| io::Error::other(e.to_string()))?;
    Ok(())
}

/// Log instead of failing startup: a compositor without the handler still works.
pub fn install_or_warn(handle: &LoopHandle<'static, VexelState>) {
    if let Err(err) = install_shutdown_handler(handle) {
        warn!(error = %err, "could not install shutdown signal handler");
    }
}
