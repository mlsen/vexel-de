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
use vexel_protocol::ipc::{default_socket_path, MAX_IPC_REQUEST_BYTES};
use vexel_protocol::{IpcRequest, IpcResponse};

use crate::state::VexelState;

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

enum Batch {
    Pending,
    Closed,
    Reply(Vec<u8>),
}

/// Collect the complete request lines that arrived together. Only scan new
/// bytes for delimiters when a request is split across several reads.
fn read_batch(
    mut reader: impl Read,
    input: &mut Vec<u8>,
    mut handle: impl FnMut(IpcRequest) -> IpcResponse,
) -> std::io::Result<Batch> {
    let mut chunk = [0; 4096];
    loop {
        let n = match reader.read(&mut chunk) {
            Ok(0) => return Ok(Batch::Closed),
            Ok(n) => n,
            Err(e) if e.kind() == ErrorKind::Interrupted => continue,
            Err(e) if e.kind() == ErrorKind::WouldBlock => return Ok(Batch::Pending),
            Err(e) => return Err(e),
        };
        if input.len() + n > MAX_IPC_REQUEST_BYTES {
            return Ok(Batch::Closed);
        }
        let previous = input.len();
        input.extend_from_slice(&chunk[..n]);
        let Some(last) = chunk[..n].iter().rposition(|&b| b == b'\n') else {
            continue;
        };
        let end = previous + last + 1;
        let mut reply = Vec::new();
        for line in input[..end].split(|&b| b == b'\n') {
            if line.iter().all(u8::is_ascii_whitespace) {
                continue;
            }
            let response = match serde_json::from_slice(line) {
                Ok(req) => handle(req),
                Err(e) => IpcResponse::err(0, -32700, format!("invalid JSON-RPC request: {e}")),
            };
            serde_json::to_writer(&mut reply, &response)?;
            reply.push(b'\n');
        }
        if !reply.is_empty() {
            return Ok(Batch::Reply(reply));
        }
        input.drain(..end);
        return Ok(Batch::Pending);
    }
}

/// A full socket is a request to resume later, never a reason to poll or
/// sleep while the compositor needs to service input and draw the next frame.
fn write_available(mut writer: impl Write, reply: &[u8], offset: &mut usize) -> bool {
    while *offset < reply.len() {
        match writer.write(&reply[*offset..]) {
            Ok(0) => return true,
            Ok(n) => *offset += n,
            Err(e) if e.kind() == ErrorKind::Interrupted => continue,
            Err(e) => return e.kind() != ErrorKind::WouldBlock,
        }
    }
    true
}

fn serve_client(stream: &UnixStream, input: &mut Vec<u8>, state: &mut VexelState) -> bool {
    let reply = match read_batch(stream, input, |req| state.handle_ipc_request(req)) {
        Ok(Batch::Pending) => return false,
        Ok(Batch::Closed) | Err(_) => return true,
        Ok(Batch::Reply(reply)) => reply,
    };
    let mut offset = 0;
    if !write_available(stream, &reply, &mut offset) {
        // A read source may own the original descriptor. Hand a duplicate
        // to the write source and retire the reader once this call returns.
        if let Ok(writer) = stream.try_clone() {
            watch_client(
                &state.loop_handle,
                Generic::new(writer, Interest::WRITE, Mode::Level),
                IPC_WRITE_TIMEOUT,
                move |stream, _| write_available(stream, &reply, &mut offset),
            );
        }
    }
    true
}

fn handle_ipc_accept(stream: UnixStream, state: &mut VexelState) {
    if !peer_uid_matches(&stream) {
        warn!("rejected IPC connection from mismatched peer UID");
        return;
    }
    if stream.set_nonblocking(true).is_err() {
        return;
    }

    // Most clients already sent their request before the accept callback.
    let mut input = Vec::with_capacity(512);
    if !serve_client(&stream, &mut input, state) {
        watch_client(
            &state.loop_handle,
            Generic::new(stream, Interest::READ, Mode::Level),
            IPC_CLIENT_TIMEOUT,
            move |stream, state| serve_client(stream, &mut input, state),
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use smithay::reexports::calloop::EventLoop;

    fn nonblocking(file: &impl AsRawFd) {
        let fd = file.as_raw_fd();
        // SAFETY: the pipe stays open throughout both calls.
        let flags = unsafe { libc::fcntl(fd, libc::F_GETFL) };
        assert!(flags >= 0);
        assert_eq!(
            unsafe { libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK) },
            0
        );
    }

    #[test]
    fn fragmented_requests_and_batched_replies_keep_their_ids() {
        let (reader, mut writer) = std::io::pipe().unwrap();
        nonblocking(&reader);
        let mut input = Vec::new();
        let reply = |req: IpcRequest| IpcResponse::ok(req.id, serde_json::json!({"pong":true}));
        let ping = |id| {
            serde_json::to_string(&IpcRequest::new(id, vexel_protocol::IpcMethod::Ping)).unwrap()
        };
        let first = ping(7);
        write!(writer, " \n{}", &first[..4]).unwrap();
        assert!(matches!(
            read_batch(&reader, &mut input, reply),
            Ok(Batch::Pending)
        ));
        writeln!(writer, "{}\ninvalid\n{}", &first[4..], ping(8)).unwrap();
        let Batch::Reply(data) = read_batch(&reader, &mut input, reply).unwrap() else {
            panic!("missing response");
        };
        let responses: Vec<IpcResponse> = serde_json::Deserializer::from_slice(&data)
            .into_iter()
            .map(Result::unwrap)
            .collect();
        assert_eq!(responses.len(), 3);
        assert_eq!(responses[0].id, 7);
        assert_eq!(responses[1].error.as_ref().unwrap().code, -32700);
        assert_eq!(responses[2].id, 8);
        let mut buf = Vec::new();
        assert!(matches!(
            read_batch(&vec![b'x'; MAX_IPC_REQUEST_BYTES + 1][..], &mut buf, reply),
            Ok(Batch::Closed)
        ));
    }

    #[test]
    fn a_full_pipe_yields_and_resumes_at_the_next_byte() {
        let mut events = EventLoop::<'static, ()>::try_new().unwrap();
        let (mut reader, writer) = std::io::pipe().unwrap();
        nonblocking(&writer);
        // SAFETY: F_GETPIPE_SZ only queries this live pipe.
        let size = unsafe { libc::fcntl(writer.as_raw_fd(), libc::F_GETPIPE_SZ) };
        assert!(size > 0);
        let size = size as usize;
        let mut bytes = vec![b'a'; size];
        bytes.extend_from_slice(b"tail");
        let mut offset = 0;
        assert!(!write_available(&writer, &bytes, &mut offset));
        assert!(offset > 0 && offset <= size);
        let mut prefix = vec![0; offset];
        reader.read_exact(&mut prefix).unwrap();
        assert_eq!(prefix, bytes[..offset]);
        let rest = bytes[offset..].to_vec();
        watch_client(
            &events.handle(),
            Generic::new(writer, Interest::WRITE, Mode::Level),
            Duration::from_secs(2),
            move |writer, _| write_available(writer, &bytes, &mut offset),
        );
        nonblocking(&reader);
        let mut suffix = Vec::new();
        // A dispatch can also return for a wakeup unrelated to the writer.
        // Wait for EOF while still exercising the nonblocking write callback.
        let deadline = Instant::now() + Duration::from_secs(2);
        loop {
            events.dispatch(Duration::from_millis(10), &mut ()).unwrap();
            match reader.read_to_end(&mut suffix) {
                Ok(_) => break,
                Err(e) if e.kind() == ErrorKind::WouldBlock => {
                    assert!(Instant::now() < deadline, "writer never finished");
                }
                Err(e) => panic!("reading reply: {e}"),
            }
        }
        assert_eq!(suffix, rest);
    }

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
