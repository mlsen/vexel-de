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

pub fn current_session_id() -> Option<String> {
    if let Ok(id) = env::var("XDG_SESSION_ID") {
        let trimmed = id.trim();
        if !trimmed.is_empty() {
            return Some(trimmed.to_string());
        }
    }
    if let Ok(raw) = std::fs::read_to_string("/proc/self/sessionid") {
        let trimmed = raw.trim();
        if !trimmed.is_empty() && trimmed != "4294967295" {
            return Some(trimmed.to_string());
        }
    }
    None
}

/// Runs the system's setuid `polkit-agent-helper-1` to verify a user's password for `cookie`.
pub fn authenticate_with_helper(username: &str, cookie: &str, password: &str) -> Result<(), String> {
    let Some(helper) = find_polkit_helper() else {
        return Err("polkit-agent-helper-1 nicht gefunden".into());
    };

    let mut child = Command::new(helper)
        .arg(username)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| format!("Konnte {helper} nicht starten: {e}"))?;

    let mut stdin = child
        .stdin
        .take()
        .ok_or_else(|| "Kein stdin für polkit-agent-helper-1".to_string())?;
    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| "Kein stdout für polkit-agent-helper-1".to_string())?;

    // Protocol: first line is cookie, then helper prompts PAM_PROMPT_ECHO_OFF, we send password.
    writeln!(stdin, "{cookie}").map_err(|e| format!("Cookie-Write fehlgeschlagen: {e}"))?;
    let _ = stdin.flush();

    let reader = BufReader::new(stdout);
    let mut sent_password = false;
    let mut succeeded = false;
    let mut last_err = String::from("Authentifizierung fehlgeschlagen");

    for line in reader.lines().map_while(Result::ok) {
        let trimmed = line.trim();
        if trimmed.starts_with("PAM_PROMPT_ECHO_OFF") || trimmed.starts_with("PAM_PROMPT_ECHO_ON") {
            if !sent_password {
                let _ = writeln!(stdin, "{password}");
                let _ = stdin.flush();
                sent_password = true;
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
    let status = child.wait().ok();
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
