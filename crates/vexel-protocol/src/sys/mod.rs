pub mod audio;
pub mod bluetooth;
pub mod datetime;
pub mod network;
pub mod power;
pub mod tools;

use std::io::{Read, Write};
use std::process::{Child, Command, Output, Stdio};
use std::thread;
use std::time::{Duration, Instant};

const MAX_CMD_OUTPUT_BYTES: u64 = 4 * 1024 * 1024;

fn wait_child_with_timeout(
    mut child: Child,
    stdin_data: Option<Vec<u8>>,
    timeout: Duration,
) -> Option<Output> {
    let stdout = child.stdout.take()?;
    let stderr = child.stderr.take()?;

    // Spawn stdout/stderr readers BEFORE writing stdin so a child writing output while
    // consuming stdin can never deadlock on full pipe buffers.
    let out_handle = thread::spawn(move || {
        let mut buf = Vec::new();
        let _ = stdout.take(MAX_CMD_OUTPUT_BYTES).read_to_end(&mut buf);
        buf
    });
    let err_handle = thread::spawn(move || {
        let mut buf = Vec::new();
        let _ = stderr.take(MAX_CMD_OUTPUT_BYTES).read_to_end(&mut buf);
        buf
    });

    if let Some(mut data) = stdin_data {
        if let Some(mut stdin) = child.stdin.take() {
            let _ = thread::spawn(move || {
                let _ = stdin.write_all(&data);
                let _ = stdin.flush();
                for b in &mut data {
                    unsafe {
                        std::ptr::write_volatile(b, 0);
                    }
                }
                std::sync::atomic::compiler_fence(std::sync::atomic::Ordering::SeqCst);
            });
        }
    }

    let deadline = Instant::now() + timeout;
    loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                let out_bytes = out_handle.join().unwrap_or_default();
                let err_bytes = err_handle.join().unwrap_or_default();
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

/// Runs a command with stdin data piped (useful for `bluetoothctl` or password prompts).
#[allow(dead_code)]
pub fn run_cmd_with_stdin_timeout(
    prog: &str,
    args: &[&str],
    stdin_data: &str,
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
    wait_child_with_timeout(child, Some(stdin_data.as_bytes().to_vec()), timeout)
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
