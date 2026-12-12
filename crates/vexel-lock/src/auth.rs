use std::env;
use std::ffi::CStr;
use std::io::Write;
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

#[derive(Debug, Clone)]
pub enum AuthResult {
    Success,
    Failed(String),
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

#[cfg(test)]
mod tests {
    use super::*;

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
