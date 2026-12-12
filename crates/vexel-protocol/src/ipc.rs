use std::env;
use std::path::PathBuf;

use serde::{Deserialize, Serialize};
use serde_json::Value;

pub const JSONRPC_VERSION: &str = "2.0";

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

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NightLightInfo {
    pub enabled: bool,
    pub temp_k: u32,
    pub vrr: VrrMode,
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
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SystemStats {
    pub wm_pss_kib: u64,
    pub active_theme: String,
    pub ui_scale: f32,
    pub window_count: usize,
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
    SwitchDesktop { desktop: u8 },
    MoveWindowToDesktop { id: u64, desktop: u8 },
    ToggleWindowSticky { id: u64 },
    GetKeyboardLayout,
    SwitchKeyboardLayout,
    GetNightLight,
    SetNightLight { enabled: bool, temp_k: Option<u32> },
    SetVrr { mode: VrrMode },
    FocusWindow { id: u64 },
    MinimizeWindow { id: u64 },
    ToggleWindow { id: u64 },
    CloseWindow { id: u64 },
    ShowDesktop,
    SetTheme { name: String },
    GetLocale,
    SetLocale { locale: String },
    SetScale { scale: f32 },
    SetOutputScale { name: String, scale: f32 },
    SnapFocused { zone: SnapZone },
    Spawn { command: String },
    CaptureScreen { path: String },
    SetClipboard { text: Option<String>, png_path: Option<String> },
    /// Hot-restart vexel-shell (optionally using a specific binary path for rapid UI dev iteration)
    RestartShell { bin: Option<String> },
    /// Override/clear directory checked first for `vexel-*` binaries during live development
    SetDevBinDir { dir: Option<String> },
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
}
