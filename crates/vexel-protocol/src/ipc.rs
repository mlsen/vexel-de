mod lines;
pub use lines::ControlInbox;
mod listener;
pub use listener::{peer_uid_matches, ControlSocket};

use std::env;
use std::path::PathBuf;

use serde::{Deserialize, Serialize};
use serde_json::Value;

pub const JSONRPC_VERSION: &str = "2.0";
/// Largest request line accepted by the compositor, including the newline.
pub const MAX_IPC_REQUEST_BYTES: usize = 64 * 1024;

/// Bounds shared by the compositor's selection reader and the history helper.
pub const MAX_CLIPBOARD_TEXT_BYTES: usize = 512 * 1024;
pub const MAX_CLIPBOARD_PNG_BYTES: usize = 16 * 1024 * 1024;

fn runtime_socket_dir() -> (PathBuf, String) {
    if let Ok(dir) = env::var("XDG_RUNTIME_DIR") {
        let trimmed = dir.trim();
        if !trimmed.is_empty() {
            return (PathBuf::from(trimmed), String::new());
        }
    }
    #[cfg(unix)]
    let suffix = {
        use std::os::unix::fs::MetadataExt;
        let uid = std::fs::metadata("/proc/self")
            .map(|m| m.uid())
            .unwrap_or(0);
        format!("-{uid}")
    };
    #[cfg(not(unix))]
    let suffix = String::new();
    (PathBuf::from("/tmp"), suffix)
}

pub fn default_socket_path() -> PathBuf {
    if let Ok(path) = env::var("VEXEL_IPC_SOCKET") {
        return PathBuf::from(path);
    }
    let (dir, suffix) = runtime_socket_dir();
    dir.join(format!("vexel-ipc{suffix}.sock"))
}

/// File (inside [`wm_state_dir`]) that `vexel-wm` rewrites whenever the theme or locale
/// changes. Apps watch it with inotify instead of polling `GetTheme`/`GetLocale` over IPC.
pub const APPEARANCE_STAMP_FILE: &str = "appearance";

/// Per-WM-instance state directory next to its IPC socket (`<socket>.state`), so nested
/// dev sessions with their own `VEXEL_IPC_SOCKET` don't share change stamps.
pub fn wm_state_dir() -> PathBuf {
    let sock = default_socket_path();
    let mut name = sock
        .file_name()
        .map(|n| n.to_os_string())
        .unwrap_or_else(|| "vexel-ipc.sock".into());
    name.push(".state");
    sock.with_file_name(name)
}

/// Keep the usual name in XDG_RUNTIME_DIR, but never share a /tmp socket
/// between different login users.
pub fn default_settings_socket_path() -> PathBuf {
    let (dir, suffix) = runtime_socket_dir();
    dir.join(format!("vexel-settings{suffix}.sock"))
}

pub fn default_shell_socket_path() -> PathBuf {
    if let Ok(path) = env::var("VEXEL_SHELL_SOCKET") {
        return PathBuf::from(path);
    }
    let (dir, suffix) = runtime_socket_dir();
    dir.join(format!("vexel-shell{suffix}.sock"))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum SnapZone {
    Left,
    Right,
    Maximize,
    TopLeft,
    TopRight,
    BottomLeft,
    BottomRight,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WindowInfo {
    pub id: u64,
    /// Identifier in `ext-foreign-toplevel-list-v1`, by which other programs know the window.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub toplevel_id: String,
    pub app_id: String,
    pub title: String,
    pub output: String,
    pub desktop: u8,
    pub focused: bool,
    pub minimized: bool,
    #[serde(default)]
    pub sticky: bool,
    pub snap: Option<SnapZone>,
    #[serde(default)]
    pub x: i32,
    #[serde(default)]
    pub y: i32,
    #[serde(default)]
    pub width: i32,
    #[serde(default)]
    pub height: i32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DesktopStateInfo {
    pub active: u8,
    pub count: u8,
    pub occupied: Vec<u8>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum VrrMode {
    #[default]
    Off,
    OnDemand,
    Always,
}

/// How the compositor applies Night Light on the current outputs.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum NightLightMethod {
    /// The display controller's gamma LUT (no rendering cost).
    #[default]
    Hardware,
    /// At least one output has no gamma LUT (virtio-gpu, some ARM panels): the compositor
    /// multiplies the finished frame with the colour gains while rendering.
    Shader,
    /// Nothing can apply it (nested session inside another compositor).
    Unsupported,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NightLightInfo {
    pub enabled: bool,
    pub temp_k: u32,
    pub vrr: VrrMode,
    #[serde(default)]
    pub method: NightLightMethod,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct KeyboardLayoutInfo {
    pub layouts: Vec<String>,
    pub active_index: usize,
    pub active_short: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LocaleStateInfo {
    pub configured: String,
    pub active: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum OutputTransform {
    #[default]
    Normal,
    Rotate90,
    Rotate180,
    Rotate270,
}

impl OutputTransform {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Normal => "normal",
            Self::Rotate90 => "90",
            Self::Rotate180 => "180",
            Self::Rotate270 => "270",
        }
    }

    pub fn from_kdl_str(s: &str) -> Self {
        match s.trim().to_ascii_lowercase().as_str() {
            "90" | "rotate90" | "rot90" => Self::Rotate90,
            "180" | "rotate180" | "rot180" => Self::Rotate180,
            "270" | "rotate270" | "rot270" => Self::Rotate270,
            _ => Self::Normal,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OutputModeInfo {
    pub width: i32,
    pub height: i32,
    pub refresh_mhz: i32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OutputInfo {
    pub name: String,
    pub width: i32,
    pub height: i32,
    pub logical_width: i32,
    pub logical_height: i32,
    pub x: i32,
    pub y: i32,
    pub scale: f32,
    pub refresh_mhz: i32,
    #[serde(default)]
    pub transform: OutputTransform,
    #[serde(default)]
    pub primary: bool,
    #[serde(default)]
    pub available_modes: Vec<OutputModeInfo>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SystemStats {
    pub wm_pss_kib: u64,
    pub active_theme: String,
    pub ui_scale: f32,
    pub window_count: usize,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LayerSurfaceInfo {
    pub output: String,
    pub namespace: String,
    pub layer: String,
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
    pub exclusive_zone: i32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DebugSnapshot {
    pub compositor: String,
    pub version: String,
    pub uptime_ms: u64,
    pub wayland_socket: String,
    pub ipc_socket: String,
    pub xwayland_display: Option<String>,
    pub greeter_mode: bool,
    pub session_locked: bool,
    pub dpms_off: bool,
    pub lid_closed: bool,
    pub damage_generation: u64,
    pub pointer_x: f64,
    pub pointer_y: f64,
    pub focused_window_id: Option<u64>,
    pub window_mru: Vec<u64>,
    pub dev_bin_dir: Option<String>,
    pub shell_pid: Option<u32>,
    pub stats: SystemStats,
    pub desktops: DesktopStateInfo,
    pub locale: LocaleStateInfo,
    pub keyboard_layout: KeyboardLayoutInfo,
    pub night_light: NightLightInfo,
    pub outputs: Vec<OutputInfo>,
    pub windows: Vec<WindowInfo>,
    pub layer_surfaces: Vec<LayerSurfaceInfo>,
}

/// Decode a raw `VXSH` framebuffer dump written by `vexel-wm` (`CaptureScreen` IPC).
///
/// Format: 4-byte magic `"VXSH"`, 4-byte LE width, 4-byte LE height, followed by `width * height * 4` RGBA bytes.
pub fn decode_vxsh_rgba(bytes: &[u8]) -> Result<(u32, u32, &[u8]), String> {
    if bytes.len() < 12 || &bytes[0..4] != b"VXSH" {
        return Err("invalid VXSH header".to_string());
    }
    let width = u32::from_le_bytes([bytes[4], bytes[5], bytes[6], bytes[7]]);
    let height = u32::from_le_bytes([bytes[8], bytes[9], bytes[10], bytes[11]]);
    let expected = (width as usize)
        .checked_mul(height as usize)
        .and_then(|n| n.checked_mul(4))
        .ok_or_else(|| "VXSH dimensions overflow".to_string())?;
    let end = 12usize
        .checked_add(expected)
        .ok_or_else(|| "VXSH size overflow".to_string())?;
    if width == 0 || height == 0 || bytes.len() < end {
        return Err("incomplete VXSH framebuffer".to_string());
    }
    Ok((width, height, &bytes[12..end]))
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "method", content = "params", rename_all = "snake_case")]
pub enum IpcMethod {
    Ping,
    GetStats,
    GetTheme,
    ListWindows,
    ListOutputs,
    GetDesktops,
    SwitchDesktop {
        desktop: u8,
    },
    MoveWindowToDesktop {
        id: u64,
        desktop: u8,
    },
    ToggleWindowSticky {
        id: u64,
    },
    GetKeyboardLayout,
    SwitchKeyboardLayout,
    GetNightLight,
    SetNightLight {
        enabled: bool,
        temp_k: Option<u32>,
    },
    SetVrr {
        mode: VrrMode,
    },
    FocusWindow {
        id: u64,
    },
    MinimizeWindow {
        id: u64,
    },
    ToggleWindow {
        id: u64,
    },
    CloseWindow {
        id: u64,
    },
    ShowDesktop,
    SetTheme {
        name: String,
    },
    GetLocale,
    SetLocale {
        locale: String,
    },
    SetScale {
        scale: f32,
    },
    SetOutputScale {
        name: String,
        scale: f32,
    },
    SetOutputConfig {
        name: String,
        #[serde(default)]
        x: Option<i32>,
        #[serde(default)]
        y: Option<i32>,
        #[serde(default)]
        transform: Option<OutputTransform>,
        #[serde(default)]
        primary: Option<bool>,
        #[serde(default)]
        width: Option<i32>,
        #[serde(default)]
        height: Option<i32>,
        #[serde(default)]
        refresh_mhz: Option<i32>,
    },
    /// Forget where the connected monitors were placed: they line up side by side again.
    ResetOutputPositions,
    /// Key combinations bound to an action go to the focused window instead, so that it can
    /// record one. Ends when switched off or when another window gets the keyboard.
    CaptureShortcuts {
        enabled: bool,
    },
    SnapFocused {
        zone: SnapZone,
    },
    Spawn {
        command: String,
    },
    CaptureScreen {
        path: String,
        /// The monitor to take; by default the one under the pointer.
        #[serde(default)]
        output: Option<String>,
    },
    /// An xdg-activation token (`{"token": …}`) for a program the user just turned to outside
    /// its own windows, e.g. by clicking its notification: with it the program may raise its
    /// window.
    CreateActivationToken,
    /// Capture a downscaled live RGBA thumbnail (`VXSH` format) for a single window (e.g. taskbar hover preview)
    CaptureWindowThumbnail {
        id: u64,
        path: String,
    },
    SetClipboard {
        text: Option<String>,
        png_path: Option<String>,
    },
    /// Hot-restart vexel-shell (optionally using a specific binary path for rapid UI dev iteration)
    RestartShell {
        bin: Option<String>,
    },
    /// Override/clear directory checked first for `vexel-*` binaries during live development
    SetDevBinDir {
        dir: Option<String>,
    },
    /// Return a comprehensive JSON snapshot of live compositor state for debugging & automation
    DebugDump,
    Reload,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct IpcRequest {
    pub jsonrpc: String,
    pub id: u64,
    #[serde(flatten)]
    pub call: IpcMethod,
}

impl IpcRequest {
    pub fn new(id: u64, call: IpcMethod) -> Self {
        Self {
            jsonrpc: JSONRPC_VERSION.to_string(),
            id,
            call,
        }
    }

    /// Send one JSON-RPC line to the window manager using a dedicated connection.
    pub fn send(&self, timeout: std::time::Duration) -> std::io::Result<IpcResponse> {
        self.send_on(
            std::os::unix::net::UnixStream::connect(default_socket_path())?,
            timeout,
        )
    }

    /// Like [Self::send], for callers which handle connection errors themselves.
    pub fn send_on(
        &self,
        socket: std::os::unix::net::UnixStream,
        timeout: std::time::Duration,
    ) -> std::io::Result<IpcResponse> {
        socket.set_read_timeout(Some(timeout))?;
        socket.set_write_timeout(Some(timeout))?;
        self.exchange(&socket, &socket)
    }

    fn exchange(
        &self,
        mut writer: impl std::io::Write,
        reader: impl std::io::Read,
    ) -> std::io::Result<IpcResponse> {
        use std::io::{BufRead, BufReader, Error, ErrorKind};
        let mut payload = serde_json::to_vec(self)?;
        payload.push(b'\n');
        if payload.len() > MAX_IPC_REQUEST_BYTES {
            return Err(Error::new(
                ErrorKind::InvalidInput,
                "WM request exceeds 64 KiB",
            ));
        }
        writer.write_all(&payload)?;
        writer.flush()?;

        let mut line = Vec::new();
        BufReader::new(reader).read_until(b'\n', &mut line)?;
        if line.last() != Some(&b'\n') {
            return Err(Error::new(
                ErrorKind::UnexpectedEof,
                "incomplete WM response",
            ));
        }
        let response: IpcResponse = serde_json::from_slice(&line)?;
        if response.jsonrpc != JSONRPC_VERSION || response.id != self.id {
            return Err(Error::new(ErrorKind::InvalidData, "mismatched WM response"));
        }
        Ok(response)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct IpcError {
    pub code: i32,
    pub message: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct IpcResponse {
    pub jsonrpc: String,
    pub id: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub result: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<IpcError>,
}

impl IpcResponse {
    pub fn ok(id: u64, result: Value) -> Self {
        Self {
            jsonrpc: JSONRPC_VERSION.to_string(),
            id,
            result: Some(result),
            error: None,
        }
    }

    pub fn err(id: u64, code: i32, message: impl Into<String>) -> Self {
        Self {
            jsonrpc: JSONRPC_VERSION.to_string(),
            id,
            result: None,
            error: Some(IpcError {
                code,
                message: message.into(),
            }),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exchange_matches_the_reply_to_the_request_and_keeps_wm_errors() {
        let request = IpcRequest::new(7, IpcMethod::DebugDump);
        let mut sent = Vec::new();
        let reply = |r: IpcResponse| format!("{}\n", serde_json::to_string(&r).unwrap());
        let ok = reply(IpcResponse::ok(7, serde_json::json!({"ok":true})));
        let result = request.exchange(&mut sent, ok.as_bytes()).unwrap();
        assert_eq!(sent.last(), Some(&b'\n'));
        let actual: IpcRequest = serde_json::from_slice(&sent).unwrap();
        assert!(matches!(actual.call, IpcMethod::DebugDump));
        assert_eq!(actual.id, 7);
        assert!(result.result.unwrap()["ok"] == true);
        let error = reply(IpcResponse::err(7, -32000, "capture unavailable"));
        assert_eq!(
            request
                .exchange(Vec::new(), error.as_bytes())
                .unwrap()
                .error
                .unwrap()
                .code,
            -32000
        );
        for bad in [
            "",
            ok.trim_end(),
            &reply(IpcResponse::ok(8, Value::Null)),
            &ok.replace("2.0", "1.0"),
            "invalid\n",
        ] {
            assert!(request.exchange(Vec::new(), bad.as_bytes()).is_err());
        }
    }

    #[test]
    fn oversized_escaped_payloads_are_never_partly_sent() {
        let request = IpcRequest::new(
            1,
            IpcMethod::SetClipboard {
                text: Some("\n".repeat(MAX_IPC_REQUEST_BYTES / 2)),
                png_path: None,
            },
        );
        let mut sent = Vec::new();
        assert_eq!(
            request
                .exchange(&mut sent, std::io::empty())
                .unwrap_err()
                .kind(),
            std::io::ErrorKind::InvalidInput
        );
        assert!(sent.is_empty());
    }

    #[test]
    fn roundtrip_ipc_request() {
        let req = IpcRequest::new(1, IpcMethod::SetScale { scale: 1.15 });
        let json = serde_json::to_string(&req).unwrap();
        let decoded: IpcRequest = serde_json::from_str(&json).unwrap();
        assert_eq!(decoded.id, 1);
        match decoded.call {
            IpcMethod::SetScale { scale } => assert!((scale - 1.15).abs() < 1e-6),
            other => panic!("unexpected call: {other:?}"),
        }
    }

    #[test]
    fn roundtrip_debug_dump_method() {
        let req = IpcRequest::new(7, IpcMethod::DebugDump);
        let json = serde_json::to_string(&req).unwrap();
        let decoded: IpcRequest = serde_json::from_str(&json).unwrap();
        assert!(matches!(decoded.call, IpcMethod::DebugDump));
    }

    #[test]
    fn decode_vxsh_valid_and_invalid() {
        let mut buf = Vec::new();
        buf.extend_from_slice(b"VXSH");
        buf.extend_from_slice(&2u32.to_le_bytes());
        buf.extend_from_slice(&1u32.to_le_bytes());
        buf.extend_from_slice(&[255, 0, 0, 255, 0, 255, 0, 255]);
        let (w, h, rgba) = decode_vxsh_rgba(&buf).unwrap();
        assert_eq!((w, h), (2, 1));
        assert_eq!(rgba.len(), 8);
        assert!(decode_vxsh_rgba(b"BAD!").is_err());
        assert!(decode_vxsh_rgba(&buf[..14]).is_err());
    }
}
