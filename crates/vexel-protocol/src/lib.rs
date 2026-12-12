pub mod config;
pub mod ipc;
pub mod theme;
pub mod theme_sync;

pub use config::{
    BindAction, ConfigError, InputConfig, Keybind, KeyboardConfig, Modifiers, PointerConfig,
    VexelConfig, WindowRule,
};
pub use ipc::{
    DesktopStateInfo, IpcError, IpcMethod, IpcRequest, IpcResponse, KeyboardLayoutInfo,
    LocaleStateInfo, NightLightInfo, OutputInfo, SnapZone, SystemStats, VrrMode, WindowInfo,
};
pub use theme::{Appearance, Density, Theme, ThemeError};
pub use theme_sync::{sync_theme_to_system, ThemeSyncReport};
