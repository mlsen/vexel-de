use std::cell::RefCell;
use std::fs;
use std::io::{ErrorKind, Read, Write};
use std::os::fd::AsRawFd;
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::{UnixListener, UnixStream};
use std::time::{Duration, Instant};

use smithay::reexports::calloop::{
    generic::Generic, Interest, LoopHandle, Mode, PostAction,
};
use tracing::{error, info, warn};
use vexel_protocol::ipc::default_socket_path;
use vexel_protocol::{IpcRequest, IpcResponse};

use crate::state::VexelState;

const MAX_IPC_REQUEST_BYTES: usize = 64 * 1024;
const IPC_CLIENT_TIMEOUT: Duration = Duration::from_secs(2);
const IPC_WRITE_TIMEOUT: Duration = Duration::from_millis(50);

fn peer_uid_matches(stream: &UnixStream) -> bool {
    let mut cred = libc::ucred {
        pid: 0,
        uid: u32::MAX,
        gid: u32::MAX,
    };
    let mut len = std::mem::size_of::<libc::ucred>() as libc::socklen_t;
    let rc = unsafe {
        libc::getsockopt(
            stream.as_raw_fd(),
            libc::SOL_SOCKET,
            libc::SO_PEERCRED,
            (&mut cred as *mut libc::ucred).cast(),
            &mut len,
        )
    };
    rc == 0 && cred.uid == unsafe { libc::geteuid() }
}

pub fn register_ipc_server(loop_handle: &LoopHandle<'static, VexelState>) -> Result<(), String> {
    let socket_path = default_socket_path();
    if socket_path.exists() {
        let _ = fs::remove_file(&socket_path);
    }

    let listener = UnixListener::bind(&socket_path)
        .map_err(|e| format!("failed to bind IPC socket {}: {e}", socket_path.display()))?;
    let _ = fs::set_permissions(&socket_path, fs::Permissions::from_mode(0o600));
    listener
        .set_nonblocking(true)
        .map_err(|e| format!("failed to set IPC socket nonblocking: {e}"))?;

    info!(socket = %socket_path.display(), "IPC server registered in calloop (fully non-blocking)");

    let loop_handle_cb = loop_handle.clone();
    let source = Generic::new(listener, Interest::READ, Mode::Level);
    loop_handle
        .insert_source(source, move |_, listener, state| {
            loop {
                match listener.accept() {
                    Ok((stream, _)) => handle_ipc_accept(stream, state, &loop_handle_cb),
                    Err(e) if e.kind() == ErrorKind::WouldBlock => break,
                    Err(e) => {
                        error!(error = %e, "IPC accept error");
                        break;
                    }
                }
            }
            Ok(PostAction::Continue)
        })
        .map_err(|e| format!("failed to register IPC source: {e}"))?;

    Ok(())
}

fn dispatch_ipc_lines(stream: &mut UnixStream, buf: &mut Vec<u8>, state: &mut VexelState) -> bool {
    let mut handled_any = false;
    while let Some(pos) = buf.iter().position(|&b| b == b'\n') {
        let line_bytes: Vec<u8> = buf.drain(..=pos).collect();
        let line = String::from_utf8_lossy(&line_bytes);
        if line.trim().is_empty() {
            continue;
        }
        let response = match serde_json::from_str::<IpcRequest>(&line) {
            Ok(req) => state.handle_ipc_request(req),
            Err(e) => IpcResponse::err(0, -32700, format!("invalid JSON-RPC request: {e}")),
        };
        if let Ok(encoded) = serde_json::to_string(&response) {
            let payload = format!("{encoded}\n");
            let mut written = 0usize;
            let write_deadline = Instant::now() + IPC_WRITE_TIMEOUT;
            while written < payload.len() {
                match stream.write(&payload.as_bytes()[written..]) {
                    Ok(0) => return true,
                    Ok(n) => written += n,
                    Err(e) if e.kind() == ErrorKind::Interrupted => continue,
                    Err(e) if e.kind() == ErrorKind::WouldBlock => {
                        let rem = write_deadline.saturating_duration_since(Instant::now());
                        if rem.is_zero() {
                            return true;
                        }
                        let mut pfd = libc::pollfd {
                            fd: stream.as_raw_fd(),
                            events: libc::POLLOUT,
                            revents: 0,
                        };
                        let rc = unsafe { libc::poll(&mut pfd, 1, rem.as_millis().max(1) as i32) };
                        if rc <= 0 {
                            return true;
                        }
                    }
                    Err(_) => return true,
                }
            }
        }
        handled_any = true;
    }
    handled_any
}

fn handle_ipc_accept(
    mut stream: UnixStream,
    state: &mut VexelState,
    loop_handle: &LoopHandle<'static, VexelState>,
) {
    if !peer_uid_matches(&stream) {
        warn!("rejected IPC connection from mismatched peer UID");
        return;
    }
    if stream.set_nonblocking(true).is_err() {
        return;
    }

    // Fast path: most local IPC clients write the JSON-RPC line immediately after connect.
    let mut buf = Vec::with_capacity(512);
    let mut tmp = [0u8; 4096];
    let mut eof = false;
    loop {
        match stream.read(&mut tmp) {
            Ok(0) => {
                eof = true;
                break;
            }
            Ok(n) => {
                if buf.len() + n > MAX_IPC_REQUEST_BYTES {
                    return;
                }
                buf.extend_from_slice(&tmp[..n]);
                if buf.contains(&b'\n') {
                    break;
                }
            }
            Err(e) if e.kind() == ErrorKind::Interrupted => continue,
            Err(e) if e.kind() == ErrorKind::WouldBlock => break,
            Err(_) => return,
        }
    }

    if dispatch_ipc_lines(&mut stream, &mut buf, state) || eof {
        return;
    }

    // Slow-client path: register a non-blocking calloop source so a stalled client NEVER blocks a 144Hz frame!
    let pending = RefCell::new(buf);
    let accepted_at = Instant::now();
    let source = Generic::new(stream, Interest::READ, Mode::Level);
    if let Err(err) = loop_handle.insert_source(source, move |_, stream_ref, state| {
        if accepted_at.elapsed() >= IPC_CLIENT_TIMEOUT {
            return Ok(PostAction::Remove);
        }
        let mut buf = pending.borrow_mut();
        let mut tmp = [0u8; 4096];
        let mut eof = false;
        let stream_mut = unsafe { stream_ref.get_mut() };
        loop {
            match stream_mut.read(&mut tmp) {
                Ok(0) => {
                    eof = true;
                    break;
                }
                Ok(n) => {
                    if buf.len() + n > MAX_IPC_REQUEST_BYTES {
                        return Ok(PostAction::Remove);
                    }
                    buf.extend_from_slice(&tmp[..n]);
                    if buf.contains(&b'\n') {
                        break;
                    }
                }
                Err(e) if e.kind() == ErrorKind::Interrupted => continue,
                Err(e) if e.kind() == ErrorKind::WouldBlock => break,
                Err(e) => {
                    warn!(error = %e, "IPC async read error");
                    return Ok(PostAction::Remove);
                }
            }
        }
        if dispatch_ipc_lines(stream_mut, &mut buf, state) || eof {
            Ok(PostAction::Remove)
        } else {
            Ok(PostAction::Continue)
        }
    }) {
        warn!(error = %err, "failed to register async IPC client source");
    }
}
