use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixStream;
use std::time::Duration;

use vexel_protocol::ipc::default_socket_path;
use vexel_protocol::{
    DesktopStateInfo, IpcMethod, IpcRequest, IpcResponse, KeyboardLayoutInfo, NightLightInfo,
    SnapZone, SystemStats, Theme, WindowInfo,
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

pub fn set_theme(name: &str) {
    let _ = call_ipc(IpcMethod::SetTheme {
        name: name.to_string(),
    });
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
