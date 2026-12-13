pub mod audio;
pub mod bluetooth;
pub mod datetime;
pub mod network;
pub mod power;
pub mod tools;

use std::io::Read;
use std::process::{Command, Output, Stdio};
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

/// Runs a subprocess with `LC_ALL=C` and a strict timeout, capturing both stdout and stderr
/// without ever stalling the calling thread if a system daemon hangs.
pub fn run_cmd_timeout(prog: &str, args: &[&str], timeout: Duration) -> Option<Output> {
    let mut child = Command::new(prog)
        .args(args)
        .env("LC_ALL", "C")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .ok()?;

    let mut stdout = child.stdout.take()?;
    let mut stderr = child.stderr.take()?;
    let (tx_out, rx_out) = mpsc::channel();
    let (tx_err, rx_err) = mpsc::channel();

    let _ = thread::spawn(move || {
        let mut buf = Vec::new();
        let _ = stdout.read_to_end(&mut buf);
        let _ = tx_out.send(buf);
    });
    let _ = thread::spawn(move || {
        let mut buf = Vec::new();
        let _ = stderr.read_to_end(&mut buf);
        let _ = tx_err.send(buf);
    });

    let deadline = Instant::now() + timeout;
    loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                let out_bytes = rx_out.recv_timeout(Duration::from_millis(80)).unwrap_or_default();
                let err_bytes = rx_err.recv_timeout(Duration::from_millis(80)).unwrap_or_default();
                return Some(Output {
                    status,
                    stdout: out_bytes,
                    stderr: err_bytes,
                });
            }
            Ok(None) => {
                if Instant::now() >= deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    return None;
                }
                thread::sleep(Duration::from_millis(10));
            }
            Err(_) => {
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
        }
    }
}

/// Runs a command with stdin data piped (useful for `bluetoothctl` or password prompts).
#[allow(dead_code)]
pub fn run_cmd_with_stdin_timeout(
    prog: &str,
    args: &[&str],
    stdin_data: &str,
    timeout: Duration,
) -> Option<Output> {
    use std::io::Write;
    let mut child = Command::new(prog)
        .args(args)
        .env("LC_ALL", "C")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .ok()?;

    if let Some(mut stdin) = child.stdin.take() {
        let _ = stdin.write_all(stdin_data.as_bytes());
    }

    let mut stdout = child.stdout.take()?;
    let mut stderr = child.stderr.take()?;
    let (tx_out, rx_out) = mpsc::channel();
    let (tx_err, rx_err) = mpsc::channel();

    let _ = thread::spawn(move || {
        let mut buf = Vec::new();
        let _ = stdout.read_to_end(&mut buf);
        let _ = tx_out.send(buf);
    });
    let _ = thread::spawn(move || {
        let mut buf = Vec::new();
        let _ = stderr.read_to_end(&mut buf);
        let _ = tx_err.send(buf);
    });

    let deadline = Instant::now() + timeout;
    loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                let out_bytes = rx_out.recv_timeout(Duration::from_millis(80)).unwrap_or_default();
                let err_bytes = rx_err.recv_timeout(Duration::from_millis(80)).unwrap_or_default();
                return Some(Output {
                    status,
                    stdout: out_bytes,
                    stderr: err_bytes,
                });
            }
            Ok(None) => {
                if Instant::now() >= deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    return None;
                }
                thread::sleep(Duration::from_millis(10));
            }
            Err(_) => {
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
        }
    }
}

pub fn cmd_result_msg(out: Option<Output>, ok_msg: &str) -> Result<String, String> {
    let Some(out) = out else {
        return Err("Command timed out or binary not found".to_string());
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
            Err(format!("Command failed (exit {})", out.status))
        }
    }
}
