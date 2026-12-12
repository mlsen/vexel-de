use std::fs;
use std::io::{BufRead, BufReader, ErrorKind, Write};
use std::os::unix::net::{UnixListener, UnixStream};
use std::time::Duration;

use smithay::reexports::calloop::{
    generic::Generic, Interest, LoopHandle, Mode, PostAction,
};
use tracing::{error, info, warn};
use vexel_protocol::ipc::default_socket_path;
use vexel_protocol::{IpcRequest, IpcResponse};

use crate::state::VexelState;

pub fn register_ipc_server(loop_handle: &LoopHandle<'static, VexelState>) -> Result<(), String> {
    let socket_path = default_socket_path();
    if socket_path.exists() {
        let _ = fs::remove_file(&socket_path);
    }

    let listener = UnixListener::bind(&socket_path)
        .map_err(|e| format!("failed to bind IPC socket {}: {e}", socket_path.display()))?;
    listener
        .set_nonblocking(true)
        .map_err(|e| format!("failed to set IPC socket nonblocking: {e}"))?;

    info!(socket = %socket_path.display(), "IPC server registered in calloop");

    let source = Generic::new(listener, Interest::READ, Mode::Level);
    loop_handle
        .insert_source(source, |_, listener, state| {
            loop {
                match listener.accept() {
                    Ok((stream, _)) => handle_ipc_client(stream, state),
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

fn handle_ipc_client(stream: UnixStream, state: &mut VexelState) {
    let _ = stream.set_nonblocking(false);
    // Short bounded timeout for the initial request; after replying we switch to non-blocking
    // so single-request clients (shell, ctl, apps) never stall the compositor waiting for EOF!
    let _ = stream.set_read_timeout(Some(Duration::from_millis(10)));
    let _ = stream.set_write_timeout(Some(Duration::from_millis(10)));
    let mut writer = match stream.try_clone() {
        Ok(s) => s,
        Err(e) => {
            error!(error = %e, "failed to clone IPC stream");
            return;
        }
    };
    let mut reader = BufReader::new(stream);
    let mut line = String::new();
    let mut handled_any = false;

    loop {
        line.clear();
        match reader.read_line(&mut line) {
            Ok(0) => break,
            Ok(_) => {
                if line.trim().is_empty() {
                    if handled_any {
                        break;
                    }
                    continue;
                }
            }
            Err(e) if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) => break,
            Err(e) => {
                if !handled_any {
                    warn!(error = %e, "IPC read error");
                }
                break;
            }
        }

        let response = match serde_json::from_str::<IpcRequest>(&line) {
            Ok(req) => state.handle_ipc_request(req),
            Err(e) => IpcResponse::err(0, -32700, format!("invalid JSON-RPC request: {e}")),
        };

        if let Ok(encoded) = serde_json::to_string(&response) {
            if writeln!(writer, "{encoded}").is_err() {
                break;
            }
            let _ = writer.flush();
        }
        handled_any = true;
        // Never block waiting for a second request or socket close after replying
        let _ = reader.get_ref().set_nonblocking(true);
    }
}
