use std::env;
use std::ffi::CStr;
use std::io::{BufRead, BufReader, Write};
use std::path::Path;
use std::process::{Command, Stdio};

pub fn find_polkit_helper() -> Option<&'static str> {
    const CANDIDATES: &[&str] = &[
        "/run/wrappers/bin/polkit-agent-helper-1",
        "/usr/lib/polkit-1/polkit-agent-helper-1",
        "/usr/libexec/polkit-agent-helper-1",
        "/usr/lib/policykit-1/polkit-agent-helper-1",
        "/usr/lib64/polkit-1/polkit-agent-helper-1",
    ];
    CANDIDATES.iter().copied().find(|p| Path::new(p).exists())
}

pub fn username_for_uid(uid: u32) -> String {
    unsafe {
        let pw = libc::getpwuid(uid);
        if !pw.is_null() && !(*pw).pw_name.is_null() {
            return CStr::from_ptr((*pw).pw_name)
                .to_string_lossy()
                .into_owned();
        }
    }
    env::var("USER").unwrap_or_else(|_| format!("uid-{uid}"))
}

pub fn current_session_id(conn: &zbus::blocking::Connection) -> Option<String> {
    if let Ok(id) = env::var("XDG_SESSION_ID") {
        let trimmed = id.trim();
        if !trimmed.is_empty() {
            return Some(trimmed.to_string());
        }
    }
    // Query real systemd-logind session ID for our PID (never trust /proc/self/sessionid audit ID)
    if let Ok(mgr) = zbus::blocking::Proxy::new(
        conn,
        "org.freedesktop.login1",
        "/org/freedesktop/login1",
        "org.freedesktop.login1.Manager",
    ) {
        if let Ok(sess_path) = mgr.call::<_, _, zbus::zvariant::OwnedObjectPath>(
            "GetSessionByPID",
            &(std::process::id(),),
        ) {
            if let Ok(sess) = zbus::blocking::Proxy::new(
                conn,
                "org.freedesktop.login1",
                sess_path.as_str(),
                "org.freedesktop.login1.Session",
            ) {
                if let Ok(id) = sess.get_property::<String>("Id") {
                    let trimmed = id.trim();
                    if !trimmed.is_empty() {
                        return Some(trimmed.to_string());
                    }
                }
            }
        }
    }
    None
}

/// Runs the system's setuid `polkit-agent-helper-1` to verify a user's password for `cookie`.
pub fn authenticate_with_helper(username: &str, cookie: &str, password: &str) -> Result<(), String> {
    let Some(helper) = find_polkit_helper() else {
        return Err(vexel_i18n::t("polkit.helper_not_found"));
    };

    let mut child = Command::new(helper)
        .arg(username)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| vexel_i18n::tf("polkit.helper_spawn_failed", &[("helper", helper), ("error", &e.to_string())]))?;

    let mut stdin = child
        .stdin
        .take()
        .ok_or_else(|| vexel_i18n::t("polkit.helper_no_stdin"))?;
    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| vexel_i18n::t("polkit.helper_no_stdout"))?;

    // Protocol: first line is cookie, then helper prompts PAM_PROMPT_ECHO_OFF, we send password.
    writeln!(stdin, "{cookie}").map_err(|e| vexel_i18n::tf("polkit.cookie_write_failed", &[("error", &e.to_string())]))?;
    let _ = stdin.flush();

    let reader = BufReader::new(stdout);
    let mut sent_password = false;
    let mut succeeded = false;
    let mut last_err = vexel_i18n::t("polkit.auth_failed");

    for line in reader.lines().map_while(Result::ok) {
        let trimmed = line.trim();
        if trimmed.starts_with("PAM_PROMPT_ECHO_OFF") || trimmed.starts_with("PAM_PROMPT_ECHO_ON") {
            if !sent_password {
                let mut pw_line = format!("{password}\n");
                let _ = stdin.write_all(pw_line.as_bytes());
                let _ = stdin.flush();
                unsafe {
                    for b in pw_line.as_bytes_mut() {
                        std::ptr::write_volatile(b, 0);
                    }
                }
                std::sync::atomic::compiler_fence(std::sync::atomic::Ordering::SeqCst);
                sent_password = true;
            } else {
                // Do not deadlock on a second PAM prompt; close stdin and let helper finish
                break;
            }
        } else if let Some(msg) = trimmed.strip_prefix("PAM_ERROR_MSG ") {
            last_err = msg.trim().to_string();
        } else if trimmed == "SUCCESS" {
            succeeded = true;
            break;
        } else if trimmed == "FAILURE" {
            succeeded = false;
            break;
        }
    }

    drop(stdin);
    // Bounded 10s wait so a stalled setuid helper cannot hang the polkit agent indefinitely
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    let mut status = None;
    loop {
        match child.try_wait() {
            Ok(Some(st)) => {
                status = Some(st);
                break;
            }
            Ok(None) => {
                if std::time::Instant::now() >= deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    break;
                }
                std::thread::sleep(std::time::Duration::from_millis(15));
            }
            Err(_) => break,
        }
    }
    if succeeded || status.map(|s| s.success()).unwrap_or(false) {
        Ok(())
    } else {
        Err(last_err)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolves_current_uid_username() {
        let uid = unsafe { libc::getuid() };
        let name = username_for_uid(uid);
        assert!(!name.is_empty());
    }
}
