use std::env;
use std::ffi::CStr;
use std::io::{BufRead, BufReader, Write};
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use crate::waker::WakeSender;

#[derive(Debug, Clone)]
pub enum AuthResult {
    Success,
    Failed(String),
    /// The attempt was withdrawn before a verdict (a further prompt left unanswered):
    /// no message and no strike against the throttle.
    Cancelled,
}

/// What the auth worker tells the lock screen while one attempt runs.
#[derive(Debug)]
pub enum AuthEvent {
    /// A PAM module asks for something beyond the password (one-time code, PIN, ...).
    /// The answer goes back through `reply`; dropping it withdraws the attempt.
    Prompt {
        text: String,
        /// Whether the answer may be shown while typing.
        echo: bool,
        reply: mpsc::Sender<String>,
    },
    /// Text a PAM module wants shown ("Touch your security key").
    Message {
        text: String,
        is_error: bool,
    },
    Done(AuthResult),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FingerprintEvent {
    Ready,
    Matched,
    Retry(String),
    /// Fingerprint is off for this lock (attempts used up or reader failing): password only.
    Unavailable(String),
}

pub fn current_username() -> String {
    unsafe {
        let pw = libc::getpwuid(libc::getuid());
        if !pw.is_null() && !(*pw).pw_name.is_null() {
            let name = CStr::from_ptr((*pw).pw_name).to_string_lossy().into_owned();
            if !name.is_empty() {
                return name;
            }
        }
    }
    env::var("USER")
        .or_else(|_| env::var("LOGNAME"))
        .unwrap_or_else(|_| "user".to_string())
}

pub fn current_hostname() -> String {
    std::fs::read_to_string("/etc/hostname")
        .or_else(|_| std::fs::read_to_string("/proc/sys/kernel/hostname"))
        .map(|s| s.trim().to_string())
        .unwrap_or_else(|_| "linux".to_string())
}

pub fn find_chkpwd_binary() -> Option<&'static str> {
    const CANDIDATES: &[&str] = &[
        "/run/wrappers/bin/unix_chkpwd",
        "/sbin/unix_chkpwd",
        "/usr/sbin/unix_chkpwd",
        "/usr/lib/security/unix_chkpwd",
    ];
    CANDIDATES.iter().copied().find(|p| Path::new(p).exists())
}

/// One unlock attempt. With a `vexel-lock` PAM service installed the whole PAM stack
/// decides (see `pam.rs`); without one, `unix_chkpwd` checks the local password as before,
/// so the lock screen also works on systems that were never set up for it.
pub fn authenticate(
    username: &str,
    password: &str,
    demo_password: Option<&str>,
    tx: &WakeSender<AuthEvent>,
) -> AuthResult {
    if demo_password.is_none() && crate::pam::service_available() {
        return crate::pam::authenticate(username, password, tx);
    }
    verify_password(username, password, demo_password)
}

/// Verifies the user's password via Linux's standard setuid `unix_chkpwd` helper
/// (or an explicit `--demo-password` override for automated/nested testing).
pub fn verify_password(username: &str, password: &str, demo_password: Option<&str>) -> AuthResult {
    if let Some(expected) = demo_password {
        return if password == expected {
            AuthResult::Success
        } else {
            AuthResult::Failed(vexel_i18n::t("lock.wrong_password"))
        };
    }

    let Some(helper) = find_chkpwd_binary() else {
        return AuthResult::Failed(vexel_i18n::t("lock.no_chkpwd"));
    };

    let mut child = match Command::new(helper)
        .args([username, "nonull"])
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
    {
        Ok(c) => c,
        Err(e) => {
            return AuthResult::Failed(vexel_i18n::tf(
                "lock.auth_helper_error",
                &[("error", &e.to_string())],
            ))
        }
    };

    if let Some(mut stdin) = child.stdin.take() {
        let mut payload = password.as_bytes().to_vec();
        payload.push(0);
        let _ = stdin.write_all(&payload);
        let _ = stdin.flush();
        for b in &mut payload {
            unsafe {
                std::ptr::write_volatile(b, 0);
            }
        }
        std::sync::atomic::compiler_fence(std::sync::atomic::Ordering::SeqCst);
    }

    // Bounded 10s timeout so a stalled auth helper can never permanently freeze the lock screen
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                return if status.success() {
                    AuthResult::Success
                } else {
                    AuthResult::Failed(vexel_i18n::t("lock.wrong_password"))
                };
            }
            Ok(None) => {
                if Instant::now() >= deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    return AuthResult::Failed(vexel_i18n::tf(
                        "lock.auth_error",
                        &[("error", "authentication timeout")],
                    ));
                }
                std::thread::sleep(Duration::from_millis(15));
            }
            Err(e) => {
                return AuthResult::Failed(vexel_i18n::tf(
                    "lock.auth_error",
                    &[("error", &e.to_string())],
                ));
            }
        }
    }
}

/// Returns true if `fprintd-list <user>` output shows at least one enrolled finger.
pub fn parse_fprintd_list_has_prints(stdout: &str) -> bool {
    stdout.lines().any(|line| {
        let t = line.trim();
        t.starts_with("- ") && !t.eq_ignore_ascii_case("- none")
    })
}

/// Checks whether the given user has at least one enrolled fingerprint in `fprintd`.
/// May block for a long time if fprintd is slow to activate: only call it off the UI thread.
pub fn has_enrolled_fingerprints(username: &str) -> bool {
    let Ok(out) = Command::new("fprintd-list")
        .arg(username)
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .output()
    else {
        return false;
    };
    out.status.success() && parse_fprintd_list_has_prints(&String::from_utf8_lossy(&out.stdout))
}

/// Outcome of one `fprintd-verify` output line.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VerifyLine {
    /// Finger matched an enrolled print.
    Match,
    /// A finished attempt that did not match (counts against the attempt limit).
    NoMatch,
    /// Bad scan (too short, not centered, ...): try again, does not count.
    RetryScan,
}

/// Parse a single stdout line from `fprintd-verify`.
pub fn parse_fprintd_verify_line(line: &str) -> Option<VerifyLine> {
    let lower = line.to_ascii_lowercase();
    if lower.contains("verify-no-match") {
        Some(VerifyLine::NoMatch)
    } else if lower.contains("verify-match") {
        Some(VerifyLine::Match)
    } else if lower.contains("verify-retry-scan")
        || lower.contains("verify-swipe-too-short")
        || lower.contains("verify-finger-not-centered")
        || lower.contains("verify-remove-and-retry")
    {
        Some(VerifyLine::RetryScan)
    } else {
        None
    }
}

/// Non-matching fingers before falling back to password only (pam_fprintd uses 3 too).
pub const MAX_FINGERPRINT_ATTEMPTS: u32 = 3;
/// Consecutive runs without any verify result (device busy/unplugged, fprintd missing)
/// before giving up.
const MAX_FINGERPRINT_ERRORS: u32 = 4;

/// Background fingerprint verification. The `fprintd-verify` child is killed when the
/// verifier is stopped or dropped, so it never keeps the reader claimed after unlocking.
pub struct FingerprintVerifier {
    stop: Arc<AtomicBool>,
    child: Arc<Mutex<Option<Child>>>,
    _thread: Option<JoinHandle<()>>,
}

impl FingerprintVerifier {
    /// Starts the verifier thread. The enrolled-prints check runs inside that thread, so a
    /// slow fprintd can never delay locking the screen.
    pub fn spawn(username: String, tx: WakeSender<FingerprintEvent>) -> Self {
        let stop = Arc::new(AtomicBool::new(false));
        let child: Arc<Mutex<Option<Child>>> = Arc::new(Mutex::new(None));
        let thread = {
            let stop = stop.clone();
            let child = child.clone();
            thread::Builder::new()
                .name("vexel-lock-fprint".into())
                .spawn(move || run_verifier(&username, &stop, &child, &tx))
                .ok()
        };
        Self {
            stop,
            child,
            _thread: thread,
        }
    }

    /// Stops verification and kills a running `fprintd-verify` (releasing the device).
    pub fn stop(&self) {
        self.stop.store(true, Ordering::Release);
        if let Ok(mut guard) = self.child.lock() {
            if let Some(c) = guard.as_mut() {
                let _ = c.kill();
            }
        }
    }
}

impl Drop for FingerprintVerifier {
    fn drop(&mut self) {
        self.stop();
    }
}

fn spawn_fprintd_verify(username: &str) -> std::io::Result<Child> {
    let mut cmd = Command::new("fprintd-verify");
    cmd.arg(username)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    // Backstop: the kernel terminates the child if this (spawning) thread dies, e.g. on
    // a crash of vexel-lock, so the reader is never left claimed.
    unsafe {
        cmd.pre_exec(|| {
            if libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGTERM) != 0 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
    cmd.spawn()
}

fn sleep_unless_stopped(stop: &AtomicBool, total: Duration) {
    let deadline = Instant::now() + total;
    while !stop.load(Ordering::Acquire) {
        let now = Instant::now();
        if now >= deadline {
            break;
        }
        thread::sleep((deadline - now).min(Duration::from_millis(100)));
    }
}

fn run_verifier(
    username: &str,
    stop: &AtomicBool,
    child_slot: &Mutex<Option<Child>>,
    tx: &WakeSender<FingerprintEvent>,
) {
    if !has_enrolled_fingerprints(username) || stop.load(Ordering::Acquire) {
        return;
    }
    let _ = tx.send(FingerprintEvent::Ready);
    let mut no_matches = 0u32;
    let mut errors = 0u32;
    while !stop.load(Ordering::Acquire) {
        let mut child = match spawn_fprintd_verify(username) {
            Ok(c) => c,
            Err(_) => {
                let _ = tx.send(FingerprintEvent::Unavailable(vexel_i18n::t(
                    "lock.fprint_unavailable",
                )));
                return;
            }
        };
        let stdout = child.stdout.take();
        if let Ok(mut guard) = child_slot.lock() {
            *guard = Some(child);
        }
        // stop() may have run between the check above and storing the child.
        if stop.load(Ordering::Acquire) {
            if let Ok(mut guard) = child_slot.lock() {
                if let Some(c) = guard.as_mut() {
                    let _ = c.kill();
                }
            }
        }

        let mut got_result = false;
        let mut matched = false;
        if let Some(stdout) = stdout {
            for line in BufReader::new(stdout).lines().map_while(Result::ok) {
                match parse_fprintd_verify_line(&line) {
                    Some(VerifyLine::Match) => {
                        got_result = true;
                        matched = true;
                        break;
                    }
                    Some(VerifyLine::NoMatch) => {
                        got_result = true;
                        no_matches += 1;
                        break;
                    }
                    Some(VerifyLine::RetryScan) => {
                        got_result = true;
                        let _ = tx.send(FingerprintEvent::Retry(vexel_i18n::t(
                            "lock.fprint_retry_scan",
                        )));
                    }
                    None => {}
                }
            }
        }
        // Reap the child (killing it first if we left the read loop early).
        if let Ok(mut guard) = child_slot.lock() {
            if let Some(mut c) = guard.take() {
                let _ = c.kill();
                let _ = c.wait();
            }
        }

        if stop.load(Ordering::Acquire) {
            return;
        }
        if matched {
            let _ = tx.send(FingerprintEvent::Matched);
            return;
        }
        if no_matches >= MAX_FINGERPRINT_ATTEMPTS {
            let _ = tx.send(FingerprintEvent::Unavailable(vexel_i18n::t(
                "lock.fprint_exhausted",
            )));
            return;
        }
        if got_result {
            errors = 0;
            let _ = tx.send(FingerprintEvent::Retry(vexel_i18n::t("lock.fprint_retry")));
            sleep_unless_stopped(stop, Duration::from_millis(450));
        } else {
            // No verify result at all: device busy, unplugged or fprintd failing.
            errors += 1;
            if errors >= MAX_FINGERPRINT_ERRORS {
                let _ = tx.send(FingerprintEvent::Unavailable(vexel_i18n::t(
                    "lock.fprint_unavailable",
                )));
                return;
            }
            sleep_unless_stopped(stop, Duration::from_secs(2u64 << errors));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_fprintd_list_and_verify_lines() {
        let enrolled = "found 1 devices\nDevice at /net/reactivated/Fprint/Device/0\nUsing device /net/reactivated/Fprint/Device/0\nFingerprints for user ml on Synaptics:\n - right-index-finger\n";
        assert!(parse_fprintd_list_has_prints(enrolled));
        assert!(!parse_fprintd_list_has_prints(
            "User ml has no fingers enrolled.\n"
        ));
        assert_eq!(
            parse_fprintd_verify_line("Verify result: verify-match (done)"),
            Some(VerifyLine::Match)
        );
        assert_eq!(
            parse_fprintd_verify_line("Verify result: verify-no-match (done)"),
            Some(VerifyLine::NoMatch)
        );
        assert_eq!(
            parse_fprintd_verify_line("Verify result: verify-swipe-too-short (not done)"),
            Some(VerifyLine::RetryScan)
        );
        assert_eq!(parse_fprintd_verify_line("Using device ..."), None);
    }

    #[test]
    fn demo_password_auth_works() {
        assert!(matches!(
            verify_password("alice", "secret", Some("secret")),
            AuthResult::Success
        ));
        assert!(matches!(
            verify_password("alice", "wrong", Some("secret")),
            AuthResult::Failed(_)
        ));
    }
}
