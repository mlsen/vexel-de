use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::UnixStream;
use std::sync::mpsc;
use std::time::{Duration, Instant};

use vexel_protocol::ipc::default_socket_path;
use vexel_protocol::{
    DesktopStateInfo, IpcMethod, IpcRequest, IpcResponse, KeyboardLayoutInfo, NightLightInfo,
    OutputInfo, SnapZone, SystemStats, Theme, WindowInfo,
};

fn call_ipc(method: IpcMethod) -> Result<serde_json::Value, String> {
    let socket = default_socket_path();
    let mut stream = UnixStream::connect(&socket).map_err(|e| e.to_string())?;
    let _ = stream.set_read_timeout(Some(Duration::from_millis(250)));
    let _ = stream.set_write_timeout(Some(Duration::from_millis(250)));

    let req = IpcRequest::new(1, method);
    let payload = serde_json::to_string(&req).map_err(|e| e.to_string())?;
    writeln!(stream, "{payload}").map_err(|e| e.to_string())?;
    stream.flush().map_err(|e| e.to_string())?;

    let mut line = String::new();
    let mut reader = BufReader::new(stream);
    reader.read_line(&mut line).map_err(|e| e.to_string())?;

    let resp: IpcResponse = serde_json::from_str(&line).map_err(|e| e.to_string())?;
    if let Some(err) = resp.error {
        return Err(err.message);
    }
    resp.result.ok_or_else(|| "empty IPC response".to_string())
}

pub fn list_windows() -> Option<Vec<WindowInfo>> {
    let val = call_ipc(IpcMethod::ListWindows).ok()?;
    serde_json::from_value(val).ok()
}

pub fn get_theme() -> Option<Theme> {
    let val = call_ipc(IpcMethod::GetTheme).ok()?;
    serde_json::from_value(val).ok()
}

/// A token with which another program may bring its window to the front.
pub fn create_activation_token() -> Option<String> {
    let val = call_ipc(IpcMethod::CreateActivationToken).ok()?;
    val.get("token")?.as_str().map(str::to_string)
}

/// Name of the monitor the WM treats as the primary one.
pub fn get_primary_output() -> Option<String> {
    let val = call_ipc(IpcMethod::ListOutputs).ok()?;
    let outputs: Vec<OutputInfo> = serde_json::from_value(val).ok()?;
    outputs.into_iter().find(|o| o.primary).map(|o| o.name)
}

pub fn get_stats() -> Option<SystemStats> {
    let val = call_ipc(IpcMethod::GetStats).ok()?;
    serde_json::from_value(val).ok()
}

pub fn get_desktops() -> Option<DesktopStateInfo> {
    let val = call_ipc(IpcMethod::GetDesktops).ok()?;
    serde_json::from_value(val).ok()
}

pub fn switch_desktop(desktop: u8) {
    let _ = call_ipc(IpcMethod::SwitchDesktop { desktop });
}

pub fn get_keyboard_layout() -> Option<KeyboardLayoutInfo> {
    let val = call_ipc(IpcMethod::GetKeyboardLayout).ok()?;
    serde_json::from_value(val).ok()
}

pub fn switch_keyboard_layout() -> Option<KeyboardLayoutInfo> {
    let val = call_ipc(IpcMethod::SwitchKeyboardLayout).ok()?;
    serde_json::from_value(val).ok()
}

pub fn get_night_light() -> Option<NightLightInfo> {
    let val = call_ipc(IpcMethod::GetNightLight).ok()?;
    serde_json::from_value(val).ok()
}

pub fn set_night_light(enabled: bool, temp_k: Option<u32>) -> Option<NightLightInfo> {
    let val = call_ipc(IpcMethod::SetNightLight { enabled, temp_k }).ok()?;
    serde_json::from_value(val).ok()
}

#[allow(dead_code)]
pub fn move_window_to_desktop(id: u64, desktop: u8) {
    let _ = call_ipc(IpcMethod::MoveWindowToDesktop { id, desktop });
}

#[allow(dead_code)]
pub fn toggle_window_sticky(id: u64) {
    let _ = call_ipc(IpcMethod::ToggleWindowSticky { id });
}

pub fn focus_window(id: u64) {
    let _ = call_ipc(IpcMethod::FocusWindow { id });
}

pub fn toggle_window(id: u64) {
    let _ = call_ipc(IpcMethod::ToggleWindow { id });
}

pub fn close_window(id: u64) {
    let _ = call_ipc(IpcMethod::CloseWindow { id });
}

pub fn toggle_maximize() {
    let _ = call_ipc(IpcMethod::SnapFocused {
        zone: SnapZone::Maximize,
    });
}

pub fn show_desktop() {
    let _ = call_ipc(IpcMethod::ShowDesktop);
}

pub fn set_scale(scale: f32) {
    let _ = call_ipc(IpcMethod::SetScale { scale });
}

pub fn reload() {
    let _ = call_ipc(IpcMethod::Reload);
}

pub fn spawn(command: &str) {
    let _ = call_ipc(IpcMethod::Spawn {
        command: command.to_string(),
    });
}

type Thumbnail = (u32, u32, Vec<u8>);

pub struct ThumbnailRequest {
    pub result: mpsc::Receiver<Option<Thumbnail>>,
    // Dropping a tooltip disconnects the channel and wakes the waiting worker.
    _cancel: mpsc::Sender<()>,
}

/// Both the IPC round trip and the wait for the next frame run off the UI thread.
pub fn request_window_thumbnail(id: u64, deadline: Instant) -> Option<ThumbnailRequest> {
    let runtime = std::env::var_os("XDG_RUNTIME_DIR").filter(|dir| !dir.is_empty())?;
    let (tx, result) = mpsc::channel();
    let (cancel, cancelled) = mpsc::channel();
    std::thread::Builder::new()
        .name("vexel-preview".into())
        .spawn(move || {
            let frame = fetch_thumbnail(&runtime, deadline, cancelled, |path| {
                call_ipc(IpcMethod::CaptureWindowThumbnail { id, path })
                    .ok()
                    .map(|_| ())
            });
            if tx.send(frame).is_ok() {
                crate::wake::notify();
            }
        })
        .ok()?;
    Some(ThumbnailRequest {
        result,
        _cancel: cancel,
    })
}

fn fetch_thumbnail(
    runtime: &std::ffi::OsStr,
    deadline: Instant,
    cancelled: mpsc::Receiver<()>,
    request: impl FnOnce(String) -> Option<()>,
) -> Option<Thumbnail> {
    if Instant::now() >= deadline || cancelled.try_recv() != Err(mpsc::TryRecvError::Empty) {
        return None;
    }
    // A late frame cannot reappear in another hover, even for the same window id.
    let dir = tempfile::Builder::new()
        .permissions(fs::Permissions::from_mode(0o700))
        .tempdir_in(runtime)
        .ok()?;
    let path = dir.path().join("frame.vxsh");
    request(path.to_str()?.to_owned())?;
    while Instant::now() < deadline {
        match fs::read(&path) {
            Ok(bytes) => {
                let (w, h, rgba) = vexel_protocol::decode_vxsh_rgba(&bytes).ok()?;
                return Some((w, h, rgba.to_vec()));
            }
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
            Err(_) => return None,
        }
        if cancelled.recv_timeout(Duration::from_millis(8)) != Err(mpsc::RecvTimeoutError::Timeout)
        {
            break;
        }
    }
    None
}

pub fn read_self_pss_kib() -> u64 {
    let Ok(content) = fs::read_to_string("/proc/self/smaps_rollup") else {
        return 0;
    };
    for line in content.lines() {
        if let Some(rest) = line.strip_prefix("Pss:") {
            if let Some(val) = rest.split_whitespace().next() {
                if let Ok(kib) = val.parse::<u64>() {
                    return kib;
                }
            }
        }
    }
    0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_cancelled_preview_cannot_publish_into_the_next_hover() {
        let runtime = tempfile::tempdir().unwrap();
        let runtime = runtime.path().as_os_str();
        let expiry = Instant::now() + Duration::from_secs(2);
        let (cancel, rx) = mpsc::channel();
        let mut old = String::new();
        assert!(fetch_thumbnail(runtime, expiry, rx, |path| {
            old = path;
            drop(cancel);
            Some(())
        })
        .is_none());
        let (_cancel, rx) = mpsc::channel();
        let result = fetch_thumbnail(runtime, expiry, rx, |path| {
            assert_ne!(old, path);
            assert!(fs::write(&old, b"late").is_err());
            let dir = std::path::Path::new(&path).parent().unwrap();
            assert_eq!(dir.metadata().unwrap().permissions().mode() & 0o777, 0o700);
            fs::write(
                &path,
                [
                    *b"VXSH",
                    1u32.to_le_bytes(),
                    1u32.to_le_bytes(),
                    [1, 2, 3, 255],
                ]
                .concat(),
            )
            .unwrap();
            Some(())
        });
        assert_eq!(result, Some((1, 1, vec![1, 2, 3, 255])));
        assert_eq!(fs::read_dir(runtime).unwrap().count(), 0);
    }
}
