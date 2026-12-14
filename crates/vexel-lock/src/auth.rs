use std::env;
use std::ffi::CStr;
use std::io::{BufRead, BufReader, Write};
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::Sender;
use std::sync::Arc;
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

#[derive(Debug, Clone)]
pub enum AuthResult {
    Success,
    Failed(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FingerprintEvent {
    Ready,
    Matched,
    Retry(String),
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

/// Parse a single stdout line from `fprintd-verify`.
pub fn parse_fprintd_verify_line(line: &str) -> Option<FingerprintEvent> {
    let lower = line.to_ascii_lowercase();
    if lower.contains("verify-match") {
        Some(FingerprintEvent::Matched)
    } else if lower.contains("verify-no-match")
        || lower.contains("verify-retry-scan")
        || lower.contains("verify-swipe-too-short")
        || lower.contains("verify-finger-not-centered")
        || lower.contains("verify-remove-and-retry")
    {
        Some(FingerprintEvent::Retry(vexel_i18n::t("lock.fprint_retry")))
    } else {
        None
    }
}

/// Spawns a background `fprintd-verify` loop if the user has enrolled fingerprints.
/// Terminates promptly when `stop` is set to `true` (e.g. password unlock or exit).
pub fn spawn_fingerprint_verifier(
    username: String,
    stop: Arc<AtomicBool>,
    tx: Sender<FingerprintEvent>,
) -> Option<JoinHandle<()>> {
    if !has_enrolled_fingerprints(&username) {
        return None;
    }
    let _ = tx.send(FingerprintEvent::Ready);
    thread::Builder::new()
        .name("vexel-lock-fprint".into())
        .spawn(move || {
            while !stop.load(Ordering::Acquire) {
                let Ok(mut child) = Command::new("fprintd-verify")
                    .arg(&username)
                    .stdin(Stdio::null())
                    .stdout(Stdio::piped())
                    .stderr(Stdio::null())
                    .spawn()
                else {
                    break;
                };
                if let Some(stdout) = child.stdout.take() {
                    let reader = BufReader::new(stdout);
                    for line in reader.lines().map_while(Result::ok) {
                        if stop.load(Ordering::Acquire) {
                            let _ = child.kill();
                            break;
                        }
                        if let Some(ev) = parse_fprintd_verify_line(&line) {
                            let matched = ev == FingerprintEvent::Matched;
                            let _ = tx.send(ev);
                            if matched {
                                let _ = child.wait();
                                return;
                            }
                        }
                    }
                }
                let _ = child.wait();
                if stop.load(Ordering::Acquire) {
                    break;
                }
                thread::sleep(Duration::from_millis(450));
            }
        })
        .ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_fprintd_list_and_verify_lines() {
        let enrolled = "found 1 devices\nDevice at /net/reactivated/Fprint/Device/0\nUsing device /net/reactivated/Fprint/Device/0\nFingerprints for user ml on Synaptics:\n - right-index-finger\n";
        assert!(parse_fprintd_list_has_prints(enrolled));
        assert!(!parse_fprintd_list_has_prints("User ml has no fingers enrolled.\n"));
        assert_eq!(
            parse_fprintd_verify_line("Verify result: verify-match (done)"),
            Some(FingerprintEvent::Matched)
        );
        assert!(matches!(
            parse_fprintd_verify_line("Verify result: verify-no-match (not done)"),
            Some(FingerprintEvent::Retry(_))
        ));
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
