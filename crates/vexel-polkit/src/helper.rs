use std::env;
use std::ffi::CStr;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::Shutdown;
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::Duration;

/// Polkit >= 127 systemd socket-activated agent helper (used by NixOS 26.11+, replaces SUID binary).
pub const POLKIT_HELPER_SOCKET: &str = "/run/polkit/agent-helper.socket";

/// How long the helper may stay silent. PAM says nothing while it waits for a finger on the
/// fingerprint reader, which takes up to 30 s, and only then goes on to the password.
const HELPER_SILENCE: Duration = Duration::from_secs(65);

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
    let mut pwd: libc::passwd = unsafe { std::mem::zeroed() };
    let mut buf = vec![0u8; 4096];
    let mut res: *mut libc::passwd = std::ptr::null_mut();
    let rc = unsafe {
        libc::getpwuid_r(
            uid,
            &mut pwd,
            buf.as_mut_ptr().cast::<libc::c_char>(),
            buf.len(),
            &mut res,
        )
    };
    if rc == 0 && !res.is_null() && !pwd.pw_name.is_null() {
        return unsafe { CStr::from_ptr(pwd.pw_name) }
            .to_string_lossy()
            .into_owned();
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

/// Undoes GLib's `g_strescape`, which the helper applies to every PAM message it prints
/// (`\n`, `\"`, and each non-ASCII byte as a three-digit octal escape, so "für" arrives
/// as `f\303\274r`); libpolkit-agent reverses it with `g_strcompress`. The result is
/// shown on a single line, so whitespace runs (including decoded newlines) collapse.
fn unescape_helper_text(escaped: &str) -> String {
    let bytes = escaped.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] != b'\\' {
            out.push(bytes[i]);
            i += 1;
            continue;
        }
        i += 1;
        let Some(&esc) = bytes.get(i) else {
            break; // lone trailing backslash
        };
        if matches!(esc, b'0'..=b'7') {
            let mut value = 0u32;
            let mut digits = 0;
            while digits < 3 && matches!(bytes.get(i), Some(b'0'..=b'7')) {
                value = value * 8 + u32::from(bytes[i] - b'0');
                i += 1;
                digits += 1;
            }
            out.push(value as u8);
            continue;
        }
        out.push(match esc {
            b'b' => 0x08,
            b'f' => 0x0c,
            b'n' => b'\n',
            b'r' => b'\r',
            b't' => b'\t',
            b'v' => 0x0b,
            other => other, // `\\\\`, `\\"` and anything unknown stand for themselves
        });
        i += 1;
    }
    String::from_utf8_lossy(&out)
        .split(|c: char| c.is_whitespace() || c.is_control())
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>()
        .join(" ")
}

/// Runs the PAM line protocol (`PAM_PROMPT_ECHO_OFF`, `PAM_TEXT_INFO`, `PAM_ERROR_MSG`,
/// `SUCCESS`, `FAILURE`) over either a socket-activated polkit-128 stream or a spawned SUID
/// `polkit-agent-helper-1`. `on_info` gets what PAM tells the user meanwhile, such as "place
/// your finger on the reader".
fn run_pam_conversation<R: Read, W: Write>(
    reader: R,
    mut writer: W,
    password: &str,
    on_info: &dyn Fn(String),
) -> (bool, String) {
    let reader = BufReader::new(reader);
    let mut sent_password = false;
    let mut succeeded = false;
    let mut last_err = vexel_i18n::t("polkit.auth_failed");

    for line in reader.lines().map_while(Result::ok) {
        let trimmed = line.trim();
        if trimmed.starts_with("PAM_PROMPT_ECHO_OFF") || trimmed.starts_with("PAM_PROMPT_ECHO_ON") {
            if !sent_password {
                let mut pw_line = format!("{password}\n");
                let _ = writer.write_all(pw_line.as_bytes());
                let _ = writer.flush();
                unsafe {
                    for b in pw_line.as_bytes_mut() {
                        std::ptr::write_volatile(b, 0);
                    }
                }
                std::sync::atomic::compiler_fence(std::sync::atomic::Ordering::SeqCst);
                sent_password = true;
            } else {
                // Do not deadlock on a second PAM prompt; stop and let helper finish
                break;
            }
        } else if let Some(msg) = trimmed.strip_prefix("PAM_TEXT_INFO ") {
            let msg = unescape_helper_text(msg);
            if !msg.is_empty() {
                on_info(msg);
            }
        } else if let Some(msg) = trimmed.strip_prefix("PAM_ERROR_MSG ") {
            let msg = unescape_helper_text(msg);
            if !msg.is_empty() {
                last_err = msg;
            }
        } else if trimmed == "SUCCESS" {
            succeeded = true;
            break;
        } else if trimmed == "FAILURE" {
            succeeded = false;
            break;
        }
    }
    (succeeded, last_err)
}

fn authenticate_via_socket_stream(
    mut stream: UnixStream,
    username: &str,
    cookie: &str,
    password: &str,
    on_info: &dyn Fn(String),
) -> Result<(), String> {
    let _ = stream.set_read_timeout(Some(HELPER_SILENCE));
    let _ = stream.set_write_timeout(Some(Duration::from_secs(10)));

    // Polkit >= 127 `--socket-activated` wire protocol:
    // line 1: username, line 2: cookie, followed by the standard PAM prompt/response exchange.
    writeln!(stream, "{username}")
        .and_then(|()| writeln!(stream, "{cookie}"))
        .and_then(|()| stream.flush())
        .map_err(|e| vexel_i18n::tf("polkit.cookie_write_failed", &[("error", &e.to_string())]))?;

    let read_half = stream
        .try_clone()
        .map_err(|e| vexel_i18n::tf("polkit.cookie_write_failed", &[("error", &e.to_string())]))?;
    let (succeeded, last_err) = run_pam_conversation(read_half, &mut stream, password, on_info);
    let _ = stream.shutdown(Shutdown::Both);

    if succeeded {
        Ok(())
    } else {
        Err(last_err)
    }
}

/// Verifies a user's password for `cookie` via polkit-128's socket-activated helper
/// (`/run/polkit/agent-helper.socket`) when available, falling back to the classic
/// setuid `polkit-agent-helper-1` binary.
pub fn authenticate_with_helper(
    username: &str,
    cookie: &str,
    password: &str,
    on_info: &dyn Fn(String),
) -> Result<(), String> {
    // 1. Prefer polkit >= 127 systemd socket activation (setuid-free, default on NixOS 26.11+)
    if Path::new(POLKIT_HELPER_SOCKET).exists() {
        if let Ok(stream) = UnixStream::connect(POLKIT_HELPER_SOCKET) {
            return authenticate_via_socket_stream(stream, username, cookie, password, on_info);
        }
    }

    // 2. Fallback to classic setuid `polkit-agent-helper-1` binary
    let Some(helper) = find_polkit_helper() else {
        return Err(vexel_i18n::t("polkit.helper_not_found"));
    };

    let mut child = Command::new(helper)
        .arg(username)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| {
            vexel_i18n::tf(
                "polkit.helper_spawn_failed",
                &[("helper", helper), ("error", &e.to_string())],
            )
        })?;

    let mut stdin = match child.stdin.take() {
        Some(s) => s,
        None => {
            let _ = child.kill();
            let _ = child.wait();
            return Err(vexel_i18n::t("polkit.helper_no_stdin"));
        }
    };
    let stdout = match child.stdout.take() {
        Some(s) => s,
        None => {
            let _ = child.kill();
            let _ = child.wait();
            return Err(vexel_i18n::t("polkit.helper_no_stdout"));
        }
    };

    // Protocol: first line is cookie, then helper prompts PAM_PROMPT_ECHO_OFF, we send password.
    if let Err(e) = writeln!(stdin, "{cookie}") {
        drop(stdin);
        let _ = child.kill();
        let _ = child.wait();
        return Err(vexel_i18n::tf(
            "polkit.cookie_write_failed",
            &[("error", &e.to_string())],
        ));
    }
    let _ = stdin.flush();

    // Enforce bounded read timeout on stdout pipe via poll() so a stalled helper cannot deadlock.
    let (succeeded, last_err) = {
        use std::os::fd::AsRawFd;
        let out_fd = stdout.as_raw_fd();
        let mut reader = TimeoutPipeReader {
            inner: stdout,
            fd: out_fd,
            silence: HELPER_SILENCE,
        };
        run_pam_conversation(&mut reader, &mut stdin, password, on_info)
    };

    drop(stdin);
    // Bounded 10s wait so a stalled setuid helper cannot hang the polkit agent indefinitely
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    loop {
        match child.try_wait() {
            Ok(Some(_)) => break,
            Ok(None) => {
                if std::time::Instant::now() >= deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    break;
                }
                std::thread::sleep(Duration::from_millis(15));
            }
            Err(_) => {
                let _ = child.kill();
                let _ = child.wait();
                break;
            }
        }
    }
    if succeeded {
        Ok(())
    } else {
        Err(last_err)
    }
}

struct TimeoutPipeReader<R> {
    inner: R,
    fd: std::os::fd::RawFd,
    /// Longest wait for a single read.
    silence: Duration,
}

impl<R: Read> Read for TimeoutPipeReader<R> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        let deadline = std::time::Instant::now() + self.silence;
        loop {
            let rem = deadline.saturating_duration_since(std::time::Instant::now());
            if rem.is_zero() {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::TimedOut,
                    "polkit helper read timed out",
                ));
            }
            let mut pfd = libc::pollfd {
                fd: self.fd,
                events: libc::POLLIN,
                revents: 0,
            };
            let rc = unsafe { libc::poll(&mut pfd, 1, rem.as_millis().min(500) as i32) };
            if rc < 0 {
                let err = std::io::Error::last_os_error();
                if err.kind() == std::io::ErrorKind::Interrupted {
                    continue;
                }
                return Err(err);
            }
            if rc == 0 {
                continue;
            }
            return self.inner.read(buf);
        }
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

    #[test]
    fn helper_messages_are_unescaped_like_g_strcompress() {
        assert_eq!(
            unescape_helper_text(r"Konto f\303\274r 10 Minuten gesperrt"),
            "Konto für 10 Minuten gesperrt"
        );
        assert_eq!(
            unescape_helper_text(r#"\"quoted\" back\\slash"#),
            r#""quoted" back\slash"#
        );
        // Decoded line breaks and tabs must not reach the single-line error label.
        assert_eq!(
            unescape_helper_text(r"line one\nline\ttwo"),
            "line one line two"
        );
        assert_eq!(unescape_helper_text(r"trailing\"), "trailing");
        assert_eq!(unescape_helper_text("plain text"), "plain text");
    }

    #[test]
    fn pam_error_message_is_reported_unescaped_on_failure() {
        let helper_output = b"PAM_PROMPT_ECHO_OFF Passwort: \n\
            PAM_ERROR_MSG Zu viele Fehlversuche \\342\\200\\223 Konto gesperrt\n\
            FAILURE\n";
        let mut sent = Vec::new();
        let (ok, err) = run_pam_conversation(&helper_output[..], &mut sent, "geheim", &|_| {});
        assert!(!ok);
        assert_eq!(err, "Zu viele Fehlversuche – Konto gesperrt");
        assert_eq!(sent, b"geheim\n");
    }

    #[test]
    fn a_request_for_a_finger_reaches_the_dialog_before_the_password_is_asked_for() {
        let helper_output = b"PAM_TEXT_INFO Finger auf den Leser legen f\\303\\274r ml\n\
            PAM_PROMPT_ECHO_OFF Passwort: \n\
            SUCCESS\n";
        let infos = std::cell::RefCell::new(Vec::new());
        let mut sent = Vec::new();
        let (ok, _) = run_pam_conversation(&helper_output[..], &mut sent, "geheim", &|info| {
            infos.borrow_mut().push(info)
        });
        assert!(ok);
        assert_eq!(*infos.borrow(), ["Finger auf den Leser legen für ml"]);
        assert_eq!(sent, b"geheim\n");
    }

    #[test]
    fn the_time_limit_counts_the_silence_not_the_whole_conversation() {
        use std::os::fd::AsRawFd;
        // TimeoutPipeReader wraps the helper process's stdout pipe.
        let (client, mut server) = std::io::pipe().expect("helper pipe");
        let mut reader = TimeoutPipeReader {
            fd: client.as_raw_fd(),
            inner: client,
            silence: Duration::from_millis(300),
        };
        let writer = std::thread::spawn(move || {
            for _ in 0..4 {
                std::thread::sleep(Duration::from_millis(120));
                server.write_all(b"x").unwrap();
            }
            server
        });
        let mut buf = [0u8; 1];
        for _ in 0..4 {
            assert_eq!(reader.read(&mut buf).unwrap(), 1);
        }
        let _open = writer.join().unwrap();
        let err = reader.read(&mut buf).unwrap_err();
        assert_eq!(err.kind(), std::io::ErrorKind::TimedOut);
    }

    #[test]
    fn socket_activated_helper_protocol_roundtrip() {
        let (client, mut server) = UnixStream::pair().expect("unix socket pair");
        let server_thread = std::thread::spawn(move || {
            let mut reader = BufReader::new(server.try_clone().unwrap());
            let mut user_line = String::new();
            let mut cookie_line = String::new();
            reader.read_line(&mut user_line).unwrap();
            reader.read_line(&mut cookie_line).unwrap();
            assert_eq!(user_line.trim(), "ml");
            assert_eq!(cookie_line.trim(), "cookie-123");

            writeln!(server, "PAM_PROMPT_ECHO_OFF Password:").unwrap();
            server.flush().unwrap();

            let mut pw_line = String::new();
            reader.read_line(&mut pw_line).unwrap();
            if pw_line.trim() == "secret" {
                writeln!(server, "SUCCESS").unwrap();
            } else {
                writeln!(server, "PAM_ERROR_MSG Wrong password").unwrap();
                writeln!(server, "FAILURE").unwrap();
            }
            server.flush().unwrap();
        });

        let res = authenticate_via_socket_stream(client, "ml", "cookie-123", "secret", &|_| {});
        assert!(res.is_ok(), "expected auth success, got {res:?}");
        server_thread.join().unwrap();
    }
}
