pub mod config;
pub mod ipc;
pub mod theme;
pub mod theme_sync;

pub use config::{BindAction, ConfigError, Keybind, Modifiers, VexelConfig};
pub use ipc::{
    IpcError, IpcMethod, IpcRequest, IpcResponse, OutputInfo, SnapZone, SystemStats, WindowInfo,
};
pub use theme::{Appearance, Density, Theme, ThemeError};
pub use theme_sync::{sync_theme_to_system, ThemeSyncReport};
