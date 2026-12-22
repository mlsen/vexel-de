//! Password check through PAM, service `vexel-lock`.
//!
//! PAM runs in a helper process: vexel-lock starts itself again with `--pam-helper USER`
//! for every attempt and talks to it over two pipes. That keeps third-party PAM modules
//! (and the password they see) out of the long-running lock screen, and a module that
//! hangs can be killed instead of freezing the only way back into the session.
//!
//! Helper to lock screen, one line each:
//! `prompt hidden TEXT`, `prompt visible TEXT`, `info TEXT`, `error TEXT`, and last
//! `ok`, `fail auth`, `fail account TEXT` or `fail error TEXT`.
//! Lock screen to helper: the answer to each prompt, terminated by a NUL byte.
//!
//! The first hidden prompt is answered with the password that was typed before pressing
//! Enter. Every further prompt (one-time code, PIN, ...) goes to the lock screen, which
//! shows the module's text and sends back what the user types.

use std::ffi::{c_char, c_int, c_void, CStr, CString};
use std::io::Write;
use std::os::fd::AsRawFd;
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use crate::auth::{AuthEvent, AuthResult};
use crate::waker::WakeSender;

pub const SERVICE: &str = "vexel-lock";
pub const HELPER_FLAG: &str = "--pam-helper";

/// A stack that neither asks nor answers for this long is taken for hung (a security key
/// waiting for a touch or a directory server timing out stay well below this).
const STEP_TIMEOUT: Duration = Duration::from_secs(60);
/// Backstop for an unanswered second prompt; the lock screen withdraws it much earlier.
const PROMPT_TIMEOUT: Duration = Duration::from_secs(300);

/// Whether a PAM service named `vexel-lock` is installed. Without one, libpam would fall
/// back to the `other` service, which denies everything on most systems.
pub fn service_available() -> bool {
    ["/etc/pam.d", "/usr/lib/pam.d", "/usr/etc/pam.d"]
        .iter()
        .any(|dir| Path::new(dir).join(SERVICE).is_file())
}

// ---------------------------------------------------------------------------------------
// Lock screen side
// ---------------------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
enum HelperLine {
    Prompt { text: String, echo: bool },
    Info(String),
    Error(String),
    Ok,
    FailAuth,
    FailAccount(String),
    FailError(String),
}

fn parse_helper_line(line: &str) -> Option<HelperLine> {
    let line = line.trim_end_matches(['\r', '\n']);
    let (word, rest) = line.split_once(' ').unwrap_or((line, ""));
    match word {
        "prompt" => {
            let (kind, text) = rest.split_once(' ').unwrap_or((rest, ""));
            let echo = match kind {
                "hidden" => false,
                "visible" => true,
                _ => return None,
            };
            Some(HelperLine::Prompt {
                text: text.trim().to_string(),
                echo,
            })
        }
        "info" => Some(HelperLine::Info(rest.trim().to_string())),
        "error" => Some(HelperLine::Error(rest.trim().to_string())),
        "ok" if rest.is_empty() => Some(HelperLine::Ok),
        "fail" => {
            let (kind, text) = rest.split_once(' ').unwrap_or((rest, ""));
            match kind {
                "auth" => Some(HelperLine::FailAuth),
                "account" => Some(HelperLine::FailAccount(text.trim().to_string())),
                "error" => Some(HelperLine::FailError(text.trim().to_string())),
                _ => None,
            }
        }
        _ => None,
    }
}

enum ReadLine {
    Line(String),
    Eof,
    TimedOut,
}

/// Reads the helper's stdout line by line with a deadline (plain `poll` + `read`).
struct LineReader {
    fd: c_int,
    buf: Vec<u8>,
}

impl LineReader {
    fn read_line(&mut self, timeout: Duration) -> ReadLine {
        let deadline = Instant::now() + timeout;
        loop {
            if let Some(pos) = self.buf.iter().position(|b| *b == b'\n') {
                let line: Vec<u8> = self.buf.drain(..=pos).collect();
                return ReadLine::Line(String::from_utf8_lossy(&line).into_owned());
            }
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return ReadLine::TimedOut;
            }
            let mut pfd = libc::pollfd {
                fd: self.fd,
                events: libc::POLLIN,
                revents: 0,
            };
            let ms = left.as_millis().min(i32::MAX as u128) as c_int;
            // SAFETY: one valid pollfd for an fd that stays open while the reader lives.
            let ready = unsafe { libc::poll(&mut pfd, 1, ms.max(1)) };
            if ready < 0 {
                if std::io::Error::last_os_error().kind() == std::io::ErrorKind::Interrupted {
                    continue;
                }
                return ReadLine::Eof;
            }
            if ready == 0 {
                continue;
            }
            let mut chunk = [0u8; 512];
            // SAFETY: reads at most `chunk.len()` bytes into a buffer we own.
            let n = unsafe { libc::read(self.fd, chunk.as_mut_ptr().cast(), chunk.len()) };
            if n < 0 {
                if std::io::Error::last_os_error().kind() == std::io::ErrorKind::Interrupted {
                    continue;
                }
                return ReadLine::Eof;
            }
            if n == 0 {
                return ReadLine::Eof;
            }
            self.buf.extend_from_slice(&chunk[..n as usize]);
            // A helper that floods us without ever ending a line is broken.
            if self.buf.len() > 64 * 1024 {
                return ReadLine::Eof;
            }
        }
    }
}

fn wipe(bytes: &mut [u8]) {
    for b in bytes.iter_mut() {
        // SAFETY: `b` is a valid, exclusive reference.
        unsafe { std::ptr::write_volatile(b, 0) };
    }
    std::sync::atomic::compiler_fence(std::sync::atomic::Ordering::SeqCst);
}

fn send_answer(stdin: &mut impl Write, answer: &str) -> std::io::Result<()> {
    let mut payload = answer.as_bytes().to_vec();
    // A NUL would end the answer early; no keyboard input contains one.
    payload.retain(|b| *b != 0);
    payload.push(0);
    let res = stdin.write_all(&payload).and_then(|_| stdin.flush());
    wipe(&mut payload);
    res
}

fn stop(child: &mut Child) {
    let _ = child.kill();
    let _ = child.wait();
}

fn helper_command(username: &str) -> std::io::Result<Command> {
    let mut cmd = Command::new(std::env::current_exe()?);
    cmd.arg(HELPER_FLAG).arg(username);
    Ok(cmd)
}

/// Checks `password` for `username` against the `vexel-lock` PAM service. Prompts beyond
/// the password and messages from the modules are passed to the lock screen through `tx`.
pub fn authenticate(username: &str, password: &str, tx: &WakeSender<AuthEvent>) -> AuthResult {
    match helper_command(username) {
        Ok(cmd) => authenticate_with(cmd, password, tx),
        Err(e) => AuthResult::Failed(vexel_i18n::tf(
            "lock.auth_helper_error",
            &[("error", &e.to_string())],
        )),
    }
}

fn authenticate_with(mut cmd: Command, password: &str, tx: &WakeSender<AuthEvent>) -> AuthResult {
    cmd.stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    // The helper must never outlive the lock screen (it holds the password).
    unsafe {
        cmd.pre_exec(|| {
            if libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL) != 0 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
    let mut child = match cmd.spawn() {
        Ok(c) => c,
        Err(e) => {
            return AuthResult::Failed(vexel_i18n::tf(
                "lock.auth_helper_error",
                &[("error", &e.to_string())],
            ))
        }
    };
    let (Some(mut stdin), Some(stdout)) = (child.stdin.take(), child.stdout.take()) else {
        stop(&mut child);
        return AuthResult::Failed(vexel_i18n::tf(
            "lock.auth_helper_error",
            &[("error", "no pipe to the helper")],
        ));
    };
    let mut reader = LineReader {
        fd: stdout.as_raw_fd(),
        buf: Vec::new(),
    };

    let mut password_used = false;
    let mut further_prompt_answered = false;
    let result = loop {
        let line = match reader.read_line(STEP_TIMEOUT) {
            ReadLine::Line(line) => line,
            ReadLine::Eof => {
                // Helper died without a verdict (crashing module, killed): no unlock.
                break AuthResult::Failed(vexel_i18n::tf(
                    "lock.auth_error",
                    &[("error", "PAM helper exited")],
                ));
            }
            ReadLine::TimedOut => {
                break AuthResult::Failed(vexel_i18n::tf(
                    "lock.auth_error",
                    &[("error", "authentication timeout")],
                ));
            }
        };
        match parse_helper_line(&line) {
            Some(HelperLine::Prompt { echo: false, .. }) if !password_used => {
                password_used = true;
                if send_answer(&mut stdin, password).is_err() {
                    break AuthResult::Failed(vexel_i18n::tf(
                        "lock.auth_error",
                        &[("error", "PAM helper exited")],
                    ));
                }
            }
            Some(HelperLine::Prompt { text, echo }) => {
                let (reply_tx, reply_rx) = mpsc::channel::<String>();
                let event = AuthEvent::Prompt {
                    text,
                    echo,
                    reply: reply_tx,
                };
                if tx.send(event).is_err() {
                    break AuthResult::Cancelled;
                }
                match reply_rx.recv_timeout(PROMPT_TIMEOUT) {
                    Ok(mut answer) => {
                        further_prompt_answered = true;
                        let sent = send_answer(&mut stdin, &answer);
                        // SAFETY: NUL bytes keep the string valid UTF-8.
                        wipe(unsafe { answer.as_bytes_mut() });
                        if sent.is_err() {
                            break AuthResult::Failed(vexel_i18n::tf(
                                "lock.auth_error",
                                &[("error", "PAM helper exited")],
                            ));
                        }
                    }
                    // Withdrawn (Esc, idle) or never answered.
                    Err(_) => break AuthResult::Cancelled,
                }
            }
            Some(HelperLine::Info(text)) => {
                let _ = tx.send(AuthEvent::Message {
                    text,
                    is_error: false,
                });
            }
            Some(HelperLine::Error(text)) => {
                let _ = tx.send(AuthEvent::Message {
                    text,
                    is_error: true,
                });
            }
            Some(HelperLine::Ok) => break AuthResult::Success,
            // PAM does not say which answer was wrong. After a second prompt it need not be
            // the password, so do not claim that.
            Some(HelperLine::FailAuth) => {
                break AuthResult::Failed(vexel_i18n::t(if further_prompt_answered {
                    "lock.sign_in_failed"
                } else {
                    "lock.wrong_password"
                }))
            }
            Some(HelperLine::FailAccount(text)) => {
                break AuthResult::Failed(vexel_i18n::tf(
                    "lock.account_unavailable",
                    &[("error", &text)],
                ))
            }
            Some(HelperLine::FailError(text)) => {
                break AuthResult::Failed(vexel_i18n::tf("lock.auth_error", &[("error", &text)]))
            }
            // Anything else is a module writing to stdout: not ours, ignore.
            None => {}
        }
    };
    drop(stdin);
    drop(stdout);
    stop(&mut child);
    result
}

// ---------------------------------------------------------------------------------------
// Helper side: the only code that calls into libpam
// ---------------------------------------------------------------------------------------

#[repr(C)]
struct PamMessage {
    msg_style: c_int,
    msg: *const c_char,
}

#[repr(C)]
struct PamResponse {
    resp: *mut c_char,
    resp_retcode: c_int,
}

type ConvFn = unsafe extern "C" fn(
    c_int,
    *mut *const PamMessage,
    *mut *mut PamResponse,
    *mut c_void,
) -> c_int;

#[repr(C)]
struct PamConv {
    conv: Option<ConvFn>,
    appdata_ptr: *mut c_void,
}

#[repr(C)]
struct PamHandle {
    _opaque: [u8; 0],
}

#[link(name = "pam")]
extern "C" {
    fn pam_start(
        service: *const c_char,
        user: *const c_char,
        conv: *const PamConv,
        handle: *mut *mut PamHandle,
    ) -> c_int;
    fn pam_authenticate(handle: *mut PamHandle, flags: c_int) -> c_int;
    fn pam_acct_mgmt(handle: *mut PamHandle, flags: c_int) -> c_int;
    fn pam_setcred(handle: *mut PamHandle, flags: c_int) -> c_int;
    fn pam_end(handle: *mut PamHandle, status: c_int) -> c_int;
    fn pam_strerror(handle: *mut PamHandle, errnum: c_int) -> *const c_char;
}

// Linux-PAM values (<security/_pam_types.h>).
const PAM_SUCCESS: c_int = 0;
const PAM_BUF_ERR: c_int = 5;
const PAM_PERM_DENIED: c_int = 6;
const PAM_AUTH_ERR: c_int = 7;
const PAM_CRED_INSUFFICIENT: c_int = 8;
const PAM_USER_UNKNOWN: c_int = 10;
const PAM_MAXTRIES: c_int = 11;
const PAM_NEW_AUTHTOK_REQD: c_int = 12;
const PAM_ACCT_EXPIRED: c_int = 13;
const PAM_CONV_ERR: c_int = 19;
const PAM_PROMPT_ECHO_OFF: c_int = 1;
const PAM_PROMPT_ECHO_ON: c_int = 2;
const PAM_ERROR_MSG: c_int = 3;
const PAM_TEXT_INFO: c_int = 4;
const PAM_DISALLOW_NULL_AUTHTOK: c_int = 0x0001;
const PAM_REFRESH_CRED: c_int = 0x0010;
const PAM_MAX_NUM_MSG: c_int = 32;
const PAM_MAX_RESP_SIZE: usize = 512;

/// One protocol line; control characters in module text would break the framing.
fn tell(word: &str, text: &str) -> bool {
    let clean: String = text
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect();
    let mut out = std::io::stdout().lock();
    writeln!(out, "{word} {}", clean.trim()).is_ok() && out.flush().is_ok()
}

/// Reads one NUL-terminated answer from stdin, unbuffered so that nothing of it stays
/// behind in a reader. `None` when the lock screen closed the pipe (attempt withdrawn).
fn read_answer() -> Option<Vec<u8>> {
    let mut answer = Vec::with_capacity(PAM_MAX_RESP_SIZE);
    loop {
        let mut byte = 0u8;
        // SAFETY: reads one byte into a valid u8.
        let n = unsafe { libc::read(0, (&mut byte as *mut u8).cast(), 1) };
        if n < 0 && std::io::Error::last_os_error().kind() == std::io::ErrorKind::Interrupted {
            continue;
        }
        if n <= 0 || answer.len() >= PAM_MAX_RESP_SIZE {
            wipe(&mut answer);
            return None;
        }
        if byte == 0 {
            return Some(answer);
        }
        answer.push(byte);
    }
}

/// Frees a partly filled response array, wiping the answers in it.
unsafe fn free_replies(replies: *mut PamResponse, count: usize) {
    for i in 0..count {
        let resp = (*replies.add(i)).resp;
        if !resp.is_null() {
            let len = libc::strlen(resp);
            wipe(std::slice::from_raw_parts_mut(resp.cast::<u8>(), len));
            libc::free(resp.cast());
        }
    }
    libc::free(replies.cast());
}

unsafe extern "C" fn conversation(
    num_msg: c_int,
    msg: *mut *const PamMessage,
    resp: *mut *mut PamResponse,
    _appdata: *mut c_void,
) -> c_int {
    if num_msg <= 0 || num_msg > PAM_MAX_NUM_MSG || msg.is_null() || resp.is_null() {
        return PAM_CONV_ERR;
    }
    let count = num_msg as usize;
    // libpam frees the array and the answers with free(): they must come from malloc.
    let replies = libc::calloc(count, std::mem::size_of::<PamResponse>()).cast::<PamResponse>();
    if replies.is_null() {
        return PAM_BUF_ERR;
    }
    for i in 0..count {
        let message = *msg.add(i);
        if message.is_null() {
            free_replies(replies, count);
            return PAM_CONV_ERR;
        }
        let text = if (*message).msg.is_null() {
            String::new()
        } else {
            CStr::from_ptr((*message).msg)
                .to_string_lossy()
                .into_owned()
        };
        let word = match (*message).msg_style {
            PAM_PROMPT_ECHO_OFF => "prompt hidden",
            PAM_PROMPT_ECHO_ON => "prompt visible",
            PAM_ERROR_MSG => {
                tell("error", &text);
                continue;
            }
            PAM_TEXT_INFO => {
                tell("info", &text);
                continue;
            }
            _ => {
                free_replies(replies, count);
                return PAM_CONV_ERR;
            }
        };
        let answer = if tell(word, &text) {
            read_answer()
        } else {
            None
        };
        let Some(mut answer) = answer else {
            free_replies(replies, count);
            return PAM_CONV_ERR;
        };
        let copy = libc::malloc(answer.len() + 1).cast::<u8>();
        if copy.is_null() {
            wipe(&mut answer);
            free_replies(replies, count);
            return PAM_BUF_ERR;
        }
        std::ptr::copy_nonoverlapping(answer.as_ptr(), copy, answer.len());
        *copy.add(answer.len()) = 0;
        wipe(&mut answer);
        (*replies.add(i)).resp = copy.cast();
    }
    *resp = replies;
    PAM_SUCCESS
}

unsafe fn error_text(handle: *mut PamHandle, code: c_int) -> String {
    let text = pam_strerror(handle, code);
    if text.is_null() {
        format!("PAM error {code}")
    } else {
        CStr::from_ptr(text).to_string_lossy().into_owned()
    }
}

/// Entry point of `vexel-lock --pam-helper USER`. The verdict goes to stdout; the exit
/// code only says whether the helper itself worked.
pub fn helper_main(username: &str) -> i32 {
    // SAFETY: plain prctl calls. No core dump or ptrace attach while the password is in
    // memory, and no life after the lock screen.
    unsafe {
        libc::prctl(libc::PR_SET_DUMPABLE, 0);
        libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL);
    }
    let (Ok(service), Ok(user)) = (CString::new(SERVICE), CString::new(username)) else {
        tell("fail error", "invalid user name");
        return 1;
    };
    let conv = PamConv {
        conv: Some(conversation),
        appdata_ptr: std::ptr::null_mut(),
    };
    let mut handle: *mut PamHandle = std::ptr::null_mut();
    // SAFETY: all pointers outlive the PAM transaction, which ends in this function.
    unsafe {
        let started = pam_start(service.as_ptr(), user.as_ptr(), &conv, &mut handle);
        if started != PAM_SUCCESS || handle.is_null() {
            tell("fail error", &format!("pam_start failed ({started})"));
            return 1;
        }
        let mut status = pam_authenticate(handle, PAM_DISALLOW_NULL_AUTHTOK);
        let mut account_stage = false;
        if status == PAM_SUCCESS {
            account_stage = true;
            status = pam_acct_mgmt(handle, 0);
            // An expired password cannot be changed on the lock screen; the session it
            // protects is already open, so let the user in to change it there.
            if status == PAM_NEW_AUTHTOK_REQD {
                status = PAM_SUCCESS;
            }
        }
        if status == PAM_SUCCESS {
            // Refreshes tickets/tokens tied to the login (Kerberos, AFS); may fail freely.
            let _ = pam_setcred(handle, PAM_REFRESH_CRED);
            tell("ok", "");
        } else {
            let text = error_text(handle, status);
            match status {
                PAM_AUTH_ERR | PAM_USER_UNKNOWN | PAM_CRED_INSUFFICIENT | PAM_MAXTRIES
                    if !account_stage =>
                {
                    tell("fail auth", "")
                }
                PAM_ACCT_EXPIRED | PAM_PERM_DENIED | PAM_AUTH_ERR | PAM_USER_UNKNOWN
                    if account_stage =>
                {
                    tell("fail account", &text)
                }
                _ => tell("fail error", &text),
            };
        }
        pam_end(handle, status);
    }
    0
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::waker;

    #[test]
    fn helper_lines_are_parsed() {
        assert_eq!(
            parse_helper_line("prompt hidden Password: \n"),
            Some(HelperLine::Prompt {
                text: "Password:".into(),
                echo: false
            })
        );
        assert_eq!(
            parse_helper_line("prompt visible Verification code:"),
            Some(HelperLine::Prompt {
                text: "Verification code:".into(),
                echo: true
            })
        );
        assert_eq!(
            parse_helper_line("info Please touch the device."),
            Some(HelperLine::Info("Please touch the device.".into()))
        );
        assert_eq!(parse_helper_line("ok"), Some(HelperLine::Ok));
        assert_eq!(parse_helper_line("fail auth"), Some(HelperLine::FailAuth));
        assert_eq!(
            parse_helper_line("fail account User account has expired"),
            Some(HelperLine::FailAccount("User account has expired".into()))
        );
        // Noise from a module must never read as a verdict.
        assert_eq!(parse_helper_line("ok then"), None);
        assert_eq!(parse_helper_line("okay"), None);
        assert_eq!(parse_helper_line(""), None);
        assert_eq!(parse_helper_line("prompt loud x"), None);
    }

    /// A stand-in helper: asks for the password, then for a code, like a two-factor stack.
    fn script(body: &str) -> Command {
        let mut cmd = Command::new("sh");
        cmd.arg("-c").arg(body);
        cmd
    }

    const READ_ANSWER: &str = r#"answer() { n=$1; head -c "$((n + 1))" | tr -d '\000'; }"#;

    #[test]
    fn the_typed_password_answers_the_first_hidden_prompt() {
        let body = format!(
            "{READ_ANSWER}\n echo 'prompt hidden Password: '\n pw=$(answer 6)\n \
             if [ \"$pw\" = secret ]; then echo ok; else echo 'fail auth'; fi"
        );
        let (tx, _rx) = waker::channel();
        assert!(matches!(
            authenticate_with(script(&body), "secret", &tx),
            AuthResult::Success
        ));
        assert!(matches!(
            authenticate_with(script(&body), "secrex", &tx),
            AuthResult::Failed(_)
        ));
    }

    #[test]
    fn a_second_prompt_is_asked_on_the_lock_screen() {
        let body = format!(
            "{READ_ANSWER}\n echo 'prompt hidden Password: '\n pw=$(answer 6)\n \
             echo 'info Code from your app'\n echo 'prompt visible Verification code: '\n \
             code=$(answer 6)\n \
             if [ \"$pw\" = secret ] && [ \"$code\" = 123456 ]; then echo ok; \
             else echo 'fail auth'; fi"
        );
        let (tx, rx) = waker::channel();
        let ui = std::thread::spawn(move || {
            let mut seen = Vec::new();
            for event in rx {
                match event {
                    AuthEvent::Prompt { text, echo, reply } => {
                        seen.push(format!("prompt:{text}:{echo}"));
                        let _ = reply.send("123456".to_string());
                    }
                    AuthEvent::Message { text, is_error } => {
                        seen.push(format!("message:{text}:{is_error}"));
                    }
                    AuthEvent::Done(_) => {}
                }
            }
            seen
        });
        let result = authenticate_with(script(&body), "secret", &tx);
        drop(tx);
        assert!(matches!(result, AuthResult::Success));
        assert_eq!(
            ui.join().unwrap(),
            vec![
                "message:Code from your app:false".to_string(),
                "prompt:Verification code::true".to_string(),
            ]
        );
    }

    #[test]
    fn a_wrong_code_is_not_called_a_wrong_password() {
        let body = format!(
            "{READ_ANSWER}\n echo 'prompt hidden Password: '\n pw=$(answer 6)\n \
             if [ \"$pw\" != secret ]; then echo 'fail auth'; exit; fi\n \
             echo 'prompt hidden Verification code: '\n code=$(answer 6)\n echo 'fail auth'"
        );
        let (tx, rx) = waker::channel();
        let ui = std::thread::spawn(move || {
            for event in rx {
                if let AuthEvent::Prompt { reply, .. } = event {
                    let _ = reply.send("000000".to_string());
                }
            }
        });
        let message = |password: &str| match authenticate_with(script(&body), password, &tx) {
            AuthResult::Failed(text) => text,
            _ => panic!("must fail"),
        };
        let wrong_code = message("secret");
        let wrong_password = message("secrex");
        drop(tx);
        ui.join().unwrap();
        assert_eq!(wrong_code, vexel_i18n::t("lock.sign_in_failed"));
        assert_eq!(wrong_password, vexel_i18n::t("lock.wrong_password"));
        assert_ne!(wrong_code, wrong_password);
    }

    #[test]
    fn a_withdrawn_prompt_cancels_without_a_verdict() {
        let body = format!(
            "{READ_ANSWER}\n echo 'prompt hidden Password: '\n pw=$(answer 6)\n \
             echo 'prompt hidden Code: '\n code=$(answer 6)\n echo ok"
        );
        let (tx, rx) = waker::channel();
        let ui = std::thread::spawn(move || {
            for event in rx {
                if let AuthEvent::Prompt { reply, .. } = event {
                    drop(reply);
                }
            }
        });
        let result = authenticate_with(script(&body), "secret", &tx);
        drop(tx);
        ui.join().unwrap();
        assert!(matches!(result, AuthResult::Cancelled));
    }

    #[test]
    fn a_helper_that_dies_or_talks_nonsense_never_unlocks() {
        let (tx, _rx) = waker::channel();
        for body in ["exit 0", "echo okay; echo 'ok now'", "kill -9 $$"] {
            assert!(matches!(
                authenticate_with(script(body), "secret", &tx),
                AuthResult::Failed(_)
            ));
        }
    }
}
