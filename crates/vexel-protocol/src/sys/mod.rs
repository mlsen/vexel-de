pub mod audio;
pub mod bluetooth;
pub mod datetime;
pub mod files;
pub mod network;
pub mod power;
pub mod tools;
pub mod transfer;
pub mod trash;

use std::ffi::OsStr;
use std::io::{ErrorKind, Read, Write};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::process::{Child, Command, ExitStatus, Output, Stdio};
use std::time::{Duration, Instant};

const MAX_CMD_OUTPUT_BYTES: usize = 4 * 1024 * 1024;

fn set_nonblocking(fd: RawFd) {
    unsafe {
        let flags = libc::fcntl(fd, libc::F_GETFL);
        if flags >= 0 {
            libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK);
        }
    }
}

/// `pidfd_open(2)`: becomes readable when the child exits (Linux >= 5.3).
fn pidfd_open(pid: u32) -> Option<OwnedFd> {
    let fd = unsafe { libc::syscall(libc::SYS_pidfd_open, pid as libc::c_int, 0) };
    if fd < 0 {
        None
    } else {
        Some(unsafe { OwnedFd::from_raw_fd(fd as RawFd) })
    }
}

/// Drains a non-blocking pipe. Returns `false` once it reached EOF (or failed).
fn drain_pipe(pipe: &mut impl Read, buf: &mut Vec<u8>) -> bool {
    let mut chunk = [0u8; 16 * 1024];
    loop {
        match pipe.read(&mut chunk) {
            Ok(0) => return false,
            Ok(n) => {
                // Keep draining past the cap (discarding) so the child never blocks on a
                // full pipe.
                let room = MAX_CMD_OUTPUT_BYTES.saturating_sub(buf.len());
                buf.extend_from_slice(&chunk[..n.min(room)]);
            }
            Err(e) if e.kind() == ErrorKind::WouldBlock => return true,
            Err(e) if e.kind() == ErrorKind::Interrupted => continue,
            Err(_) => return false,
        }
    }
}

/// Collects stdout/stderr, feeds optional stdin and waits for exit with one `poll()` loop on
/// the calling thread: no reader threads, no sleep-polling of `try_wait`, and a hard deadline
/// even if a grandchild keeps the pipes open.
fn wait_child_with_timeout(
    mut child: Child,
    stdin_data: Option<&[u8]>,
    timeout: Duration,
) -> Option<Output> {
    let mut stdout = child.stdout.take();
    let mut stderr = child.stderr.take();
    let mut stdin = if stdin_data.is_some() {
        child.stdin.take()
    } else {
        None
    };
    // Borrow even large inputs. Avoid an extra copy of passwords and clipboard data.
    let data = stdin_data.unwrap_or_default();
    let mut written = 0usize;

    if let Some(ref s) = stdout {
        set_nonblocking(s.as_raw_fd());
    }
    if let Some(ref s) = stderr {
        set_nonblocking(s.as_raw_fd());
    }
    if let Some(ref s) = stdin {
        set_nonblocking(s.as_raw_fd());
    }
    let pidfd = pidfd_open(child.id());

    let mut out_buf = Vec::new();
    let mut err_buf = Vec::new();
    let mut exited: Option<ExitStatus> = None;
    let deadline = Instant::now() + timeout;

    const OUT: u8 = 0;
    const ERR: u8 = 1;
    const IN: u8 = 2;
    const PID: u8 = 3;

    let finished = loop {
        if exited.is_none() {
            match child.try_wait() {
                Ok(Some(st)) => exited = Some(st),
                Ok(None) => {}
                Err(_) => break false,
            }
        }
        if exited.is_some() && stdout.is_none() && stderr.is_none() {
            break true;
        }
        let now = Instant::now();
        if now >= deadline {
            break false;
        }
        let remaining_ms = (deadline - now).as_millis().min(i32::MAX as u128) as i32;

        let mut fds: Vec<libc::pollfd> = Vec::with_capacity(4);
        let mut kinds: Vec<u8> = Vec::with_capacity(4);
        let mut push = |fd: RawFd, events: libc::c_short, kind: u8| {
            fds.push(libc::pollfd {
                fd,
                events,
                revents: 0,
            });
            kinds.push(kind);
        };
        if let Some(ref s) = stdout {
            push(s.as_raw_fd(), libc::POLLIN, OUT);
        }
        if let Some(ref s) = stderr {
            push(s.as_raw_fd(), libc::POLLIN, ERR);
        }
        if let Some(ref s) = stdin {
            push(s.as_raw_fd(), libc::POLLOUT, IN);
        }
        let mut wait_ms = remaining_ms;
        if exited.is_none() {
            match pidfd {
                Some(ref p) => push(p.as_raw_fd(), libc::POLLIN, PID),
                // Very old kernels: fall back to a short re-check interval.
                None => wait_ms = wait_ms.min(10),
            }
        }
        if fds.is_empty() {
            std::thread::sleep(Duration::from_millis(wait_ms.max(1) as u64));
            continue;
        }

        let rc = unsafe { libc::poll(fds.as_mut_ptr(), fds.len() as libc::nfds_t, wait_ms) };
        if rc < 0 {
            if std::io::Error::last_os_error().kind() == ErrorKind::Interrupted {
                continue;
            }
            break false;
        }
        for (pfd, kind) in fds.iter().zip(kinds.iter()) {
            if pfd.revents == 0 {
                continue;
            }
            match *kind {
                OUT => {
                    stdout.take_if(|pipe| !drain_pipe(pipe, &mut out_buf));
                }
                ERR => {
                    stderr.take_if(|pipe| !drain_pipe(pipe, &mut err_buf));
                }
                IN => {
                    let mut done = (pfd.revents & (libc::POLLERR | libc::POLLHUP)) != 0;
                    if !done {
                        if let Some(ref mut s) = stdin {
                            match s.write(&data[written..]) {
                                Ok(n) => written += n,
                                Err(e) if e.kind() == ErrorKind::WouldBlock => {}
                                Err(e) if e.kind() == ErrorKind::Interrupted => {}
                                Err(_) => done = true,
                            }
                        }
                        done |= written >= data.len();
                    }
                    if done {
                        // Close stdin so the child sees EOF.
                        stdin = None;
                    }
                }
                _ => {}
            }
        }
    };

    // If only a background grandchild still holds the pipes (the child itself exited),
    // return what was collected instead of waiting for it.
    if !finished && exited.is_none() {
        let _ = child.kill();
        let _ = child.wait();
        return None;
    }
    let status = exited?;
    if status.success() && written != data.len() {
        // The helper closed stdin early. A cut must not remove the original.
        return None;
    }
    Some(Output {
        status,
        stdout: out_buf,
        stderr: err_buf,
    })
}

/// Runs a subprocess with `LC_ALL=C` and a strict timeout, capturing both stdout and stderr
/// without ever stalling the calling thread if a system daemon hangs.
pub fn run_cmd_timeout(prog: &str, args: &[&str], timeout: Duration) -> Option<Output> {
    let child = Command::new(prog)
        .args(args)
        .env("LC_ALL", "C")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .ok()?;
    wait_child_with_timeout(child, None, timeout)
}

/// Overwrites a secret before its buffer is released (best effort).
pub(crate) fn scrub(secret: &mut String) {
    // SAFETY: zero bytes are valid UTF-8.
    for b in unsafe { secret.as_bytes_mut() } {
        unsafe {
            std::ptr::write_volatile(b, 0);
        }
    }
    std::sync::atomic::compiler_fence(std::sync::atomic::Ordering::SeqCst);
    secret.clear();
}

/// Runs a command with stdin data piped: the way to hand a secret to a tool without putting
/// it on the command line.
pub fn run_cmd_with_stdin_timeout(
    prog: &str,
    args: &[&str],
    stdin_data: &str,
    timeout: Duration,
) -> Option<Output> {
    run_cmd_with_bytes_timeout(prog, args, stdin_data.as_bytes(), timeout)
}

/// Like [`run_cmd_with_stdin_timeout`], but also accepts binary input and executable paths.
pub fn run_cmd_with_bytes_timeout(
    prog: impl AsRef<OsStr>,
    args: &[&str],
    stdin_data: &[u8],
    timeout: Duration,
) -> Option<Output> {
    let child = Command::new(prog)
        .args(args)
        .env("LC_ALL", "C")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .ok()?;
    wait_child_with_timeout(child, Some(stdin_data), timeout)
}

/// The normal wl-copy parent exits once the clipboard has an owner. Check that
/// status as well as the pipe write before announcing a successful copy.
pub fn wl_copy(data: &[u8], mime: Option<&str>) -> bool {
    let mut cmd = Command::new("wl-copy");
    if let Some(mime) = mime {
        cmd.args(["--type", mime]);
    }
    copy_to_child(cmd, data)
}

fn copy_to_child(mut cmd: Command, data: &[u8]) -> bool {
    // The background selection owner may keep inherited output pipes open.
    // Only the foreground helper's status and a complete stdin write matter.
    let Ok(child) = cmd
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
    else {
        return false;
    };
    wait_child_with_timeout(child, Some(data), Duration::from_secs(2))
        .is_some_and(|out| out.status.success())
}

/// How long a privileged command may take, including the user typing a password into the
/// polkit dialog.
pub const PRIV_TIMEOUT: Duration = Duration::from_secs(120);

/// Runs `prog args` as root through [`crate::privilege::privileged_command`] (setuid pkexec or
/// run0), optionally feeding `stdin_data`, and maps the result like [`cmd_result_msg`].
pub fn run_privileged_msg(
    prog: &str,
    args: &[&str],
    stdin_data: Option<&str>,
    ok_msg: &str,
) -> Result<String, String> {
    let mut cmd = crate::privilege::privileged_command(prog)
        .ok_or_else(|| vexel_i18n::t("sys.no_elevator"))?;
    let child = cmd
        .args(args)
        .env("LC_ALL", "C")
        .stdin(if stdin_data.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| {
            vexel_i18n::tf(
                "sys.root_start_failed",
                &[("prog", prog), ("error", &e.to_string())],
            )
        })?;
    cmd_result_msg(
        wait_child_with_timeout(child, stdin_data.map(str::as_bytes), PRIV_TIMEOUT),
        ok_msg,
    )
}

pub fn cmd_result_msg(out: Option<Output>, ok_msg: &str) -> Result<String, String> {
    let Some(out) = out else {
        return Err(vexel_i18n::t("sys.timeout"));
    };
    if out.status.success() {
        Ok(ok_msg.to_string())
    } else {
        let err = String::from_utf8_lossy(&out.stderr).trim().to_string();
        let stdout = String::from_utf8_lossy(&out.stdout).trim().to_string();
        if !err.is_empty() {
            Err(err)
        } else if !stdout.is_empty() {
            Err(stdout)
        } else {
            Err(vexel_i18n::tf(
                "sys.failed",
                &[("status", &out.status.to_string())],
            ))
        }
    }
}

#[cfg(test)]
mod message_tests {
    /// Every catalogue key the helpers use exists: a missing one would show up in the UI as
    /// the key itself.
    #[test]
    fn every_message_key_is_in_the_catalogue() {
        let sources = [
            include_str!("mod.rs"),
            include_str!("audio.rs"),
            include_str!("bluetooth.rs"),
            include_str!("datetime.rs"),
            include_str!("network.rs"),
            include_str!("power.rs"),
            include_str!("tools.rs"),
            include_str!("../managed_nix.rs"),
        ];
        let mut checked = 0;
        for src in sources {
            for part in src.split('"').skip(1).step_by(2) {
                let is_key = (part.starts_with("sys.")
                    || part.starts_with("settings.")
                    || part.starts_with("common."))
                    && part.bytes().all(|b| {
                        b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'.' || b == b'_'
                    });
                if is_key {
                    assert_ne!(vexel_i18n::t_en(part), part, "missing key {part}");
                    checked += 1;
                }
            }
        }
        assert!(checked > 80, "only {checked} keys found");
    }

    #[test]
    fn raw_states_get_labels_and_unknown_ones_pass_through() {
        use super::{network::device_state_label, power::battery_status_label};
        for state in [
            "connected",
            "connected (externally)",
            "connecting (getting IP configuration",
            "disconnected",
            "unavailable",
            "unmanaged",
            "deactivating",
            "connection failed",
        ] {
            assert_ne!(device_state_label(state), state, "{state}");
        }
        assert_eq!(device_state_label("some new state"), "some new state");
        for status in ["Charging", "Discharging", "Full", "Not charging", "Unknown"] {
            assert!(
                !battery_status_label(status).starts_with("sys."),
                "{status}"
            );
        }
        assert_eq!(battery_status_label("Calibrating\n"), "Calibrating");
    }
}

#[cfg(test)]
mod runner_tests {
    use super::*;

    #[test]
    fn captures_stdout_stderr_and_status() {
        let out = run_cmd_timeout(
            "sh",
            &["-c", "echo out; echo err >&2; exit 3"],
            Duration::from_secs(5),
        )
        .expect("sh runs");
        assert_eq!(out.stdout, b"out\n");
        assert_eq!(out.stderr, b"err\n");
        assert_eq!(out.status.code(), Some(3));
    }

    #[test]
    fn feeds_stdin_and_drains_large_output() {
        let input = "x".repeat(300 * 1024);
        let out = run_cmd_with_stdin_timeout("cat", &[], &input, Duration::from_secs(10))
            .expect("cat runs");
        assert!(out.status.success());
        assert_eq!(out.stdout.len(), input.len());
    }

    #[test]
    fn binary_command_preserves_nuls_and_non_utf8_bytes() {
        let input = b"\x89PNG\r\n\x1a\n\x00\xff";
        let out = run_cmd_with_bytes_timeout(
            std::path::Path::new("cat"),
            &[],
            input,
            Duration::from_secs(2),
        )
        .expect("cat runs");
        assert!(out.status.success());
        assert_eq!(out.stdout, input);
    }

    #[test]
    fn closing_stdin_early_does_not_count_as_a_successful_transfer() {
        let input = "x".repeat(4 * 1024 * 1024);
        assert!(run_cmd_with_stdin_timeout("true", &[], &input, Duration::from_secs(2)).is_none());
        let out = run_cmd_with_stdin_timeout("false", &[], &input, Duration::from_secs(2))
            .expect("preserve actual failure status");
        assert!(!out.status.success());
    }

    #[test]
    fn kills_child_after_timeout() {
        let start = Instant::now();
        assert!(run_cmd_timeout("sleep", &["5"], Duration::from_millis(200)).is_none());
        assert!(start.elapsed() < Duration::from_secs(2));
    }

    #[test]
    fn copying_requires_success_and_a_complete_write_without_output_pipes() {
        assert!(!copy_to_child(Command::new("false"), b"text"));
        let large_input = vec![0; 4 * 1024 * 1024];
        assert!(!copy_to_child(Command::new("true"), &large_input));
        assert!(copy_to_child(Command::new("cat"), &large_input));
    }

    #[test]
    fn copying_returns_as_soon_as_the_clipboard_owner_detaches() {
        let mut cmd = Command::new("sh");
        cmd.args(["-c", "cat >/dev/null; sleep 2 &"]);
        let start = Instant::now();
        assert!(copy_to_child(cmd, b"text"));
        assert!(start.elapsed() < Duration::from_secs(1));
    }

    #[test]
    fn deadline_holds_when_grandchild_keeps_pipe_open() {
        let start = Instant::now();
        // The shell exits immediately but its background child inherits stdout.
        let res = run_cmd_timeout(
            "sh",
            &["-c", "sleep 3 & echo hi"],
            Duration::from_millis(300),
        )
        .expect("the shell itself exited");
        assert!(start.elapsed() < Duration::from_secs(2));
        assert_eq!(res.stdout, b"hi\n");
        assert!(res.status.success());
    }
}
