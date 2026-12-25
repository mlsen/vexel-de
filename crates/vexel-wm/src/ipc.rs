use std::cell::Cell;
use std::fs;
use std::io::{ErrorKind, Read, Write};
use std::os::fd::{AsFd, AsRawFd};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::{UnixListener, UnixStream};
use std::rc::Rc;
use std::time::{Duration, Instant};

use smithay::reexports::calloop::{
    generic::Generic,
    timer::{TimeoutAction, Timer},
    Interest, LoopHandle, Mode, PostAction,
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

    let source = Generic::new(listener, Interest::READ, Mode::Level);
    loop_handle
        .insert_source(source, move |_, listener, state| {
            loop {
                match listener.accept() {
                    Ok((stream, _)) => handle_ipc_accept(stream, state),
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

/// Register an IPC client with an independent timer. Readiness alone cannot
/// time out a client that never writes another byte. Whichever finishes first
/// removes its counterpart, including the underlying descriptor.
fn watch_client<D: 'static, F: AsFd + 'static>(
    handle: &LoopHandle<'static, D>,
    source: Generic<F>,
    timeout: Duration,
    mut complete: impl FnMut(&F, &mut D) -> bool + 'static,
) {
    let end = Instant::now() + timeout;
    let timer = Rc::new(Cell::new(None));
    let timer_for_io = timer.clone();
    let on_io = handle.downgrade();
    let io = handle.insert_source(source, move |_, fd, state| {
        if Instant::now() < end && !complete(fd, state) {
            return Ok(PostAction::Continue);
        }
        if let (Some(handle), Some(token)) = (on_io.upgrade(), timer_for_io.take()) {
            handle.remove(token);
        }
        Ok(PostAction::Remove)
    });
    let io = match io {
        Ok(token) => token,
        Err(err) => {
            warn!(error = %err, "failed to watch IPC client");
            return;
        }
    };
    let on_timeout = handle.downgrade();
    match handle.insert_source(Timer::from_deadline(end), move |_, _, _| {
        if let Some(handle) = on_timeout.upgrade() {
            handle.remove(io);
        }
        TimeoutAction::Drop
    }) {
        Ok(token) => timer.set(Some(token)),
        Err(err) => {
            handle.remove(io);
            warn!(error = %err, "failed to set IPC timeout");
        }
    }
}

fn dispatch_ipc_lines(mut stream: &UnixStream, buf: &mut Vec<u8>, state: &mut VexelState) -> bool {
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

fn handle_ipc_accept(mut stream: UnixStream, state: &mut VexelState) {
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

    if dispatch_ipc_lines(&stream, &mut buf, state) || eof {
        return;
    }

    // Slow-client path: register a non-blocking calloop source so a stalled client NEVER blocks a 144Hz frame!
    let source = Generic::new(stream, Interest::READ, Mode::Level);
    watch_client(
        &state.loop_handle,
        source,
        IPC_CLIENT_TIMEOUT,
        move |mut stream, state| {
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
                            return true;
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
                        return true;
                    }
                }
            }
            dispatch_ipc_lines(stream, &mut buf, state) || eof
        },
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use smithay::reexports::calloop::EventLoop;

    #[test]
    fn idle_clients_expire_without_having_to_write_again() {
        let mut events = EventLoop::<'static, ()>::try_new().unwrap();
        let (reader, mut writer) = std::io::pipe().unwrap();
        watch_client(
            &events.handle(),
            Generic::new(reader, Interest::READ, Mode::Level),
            Duration::ZERO,
            |_, _| panic!("the client never wrote anything"),
        );
        events
            .dispatch(Duration::from_millis(100), &mut ())
            .unwrap();
        assert_eq!(
            writer.write_all(b"late").unwrap_err().kind(),
            ErrorKind::BrokenPipe
        );
    }
}
