pub mod apps;
pub mod config;
pub mod ipc;
pub mod managed_nix;
pub mod output_profiles;
pub mod privilege;
pub mod qmp;
pub mod sys;
pub mod theme;
pub mod theme_sync;

pub use apps::{
    app_config_dir, app_config_display_path, app_config_path, file_mtime, mark_welcome_done,
    welcome_done_marker_path, ClipAppConfig, EditAppConfig, FilesAppConfig, PaneFocusKeys,
    PaneResizeKeys, ShotAppConfig, TermAppConfig, TermProfile, ViewAppConfig,
};
pub use config::{
    output_profile_key, output_profile_key_connectors, system_config_path, user_config_path,
    BindAction, ColorSchemePreference, ConfigError, CursorStyle, FontConfig, InputConfig, Keybind,
    KeyboardConfig, KeyboardLayoutVisibility, LayeredConfig, Modifiers, OutputConfig,
    PointerConfig, TaskbarConfig, TerminalConfig, UpdatesConfig, VexelConfig, WindowRule,
};
pub use ipc::{
    decode_vxsh_rgba, DebugSnapshot, DesktopStateInfo, IpcError, IpcMethod, IpcRequest,
    IpcResponse, KeyboardLayoutInfo, LayerSurfaceInfo, LocaleStateInfo, NightLightInfo,
    NightLightMethod, OutputInfo, OutputModeInfo, OutputTransform, SnapZone, SystemStats, VrrMode,
    WindowInfo,
};
pub use managed_nix::{
    apply_managed_nix, apply_managed_nix_detailed, flake_nixos_configurations,
    is_managed_nix_pristine, is_vexel_os_managed_available, managed_service,
    managed_service_active_in_system, read_managed_nix_for_edit, rebuild_error_excerpt,
    rebuild_error_summary, rebuild_flake_ref, rebuild_log_path, switched_with_errors,
    system_flake_ref, validate_managed_kernel, validate_managed_pkg_attr, validate_managed_theme,
    ManagedApplyFailure, ManagedService, StagedManagedApply, VexelManagedConfig,
    MANAGED_APPLY_SCRIPT, MANAGED_KERNELS, MANAGED_SERVICES, REBUILD_EXCERPT_LINES,
    SYSTEM_FLAKE_DIR, VEXEL_MANAGED_NIX_PATH,
};
pub use theme::{Appearance, Density, Theme, ThemeError};
pub use theme_sync::{
    select_installed_cursor_theme, sync_theme_to_system, sync_theme_with_options,
    sync_theme_with_scheme, ThemeSyncReport,
};
