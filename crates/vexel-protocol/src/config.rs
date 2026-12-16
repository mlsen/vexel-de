use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};

use kdl::KdlDocument;
use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::ipc::{OutputTransform, SnapZone, VrrMode};
use crate::theme::{Appearance, Theme};

#[derive(Debug, Error)]
pub enum ConfigError {
    #[error("failed to read config file: {0}")]
    Io(#[from] std::io::Error),
    #[error("failed to parse KDL config: {0}")]
    Parse(#[from] kdl::KdlError),
    #[error("invalid config value: {0}")]
    Invalid(String),
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Modifiers {
    pub super_key: bool,
    pub alt: bool,
    pub ctrl: bool,
    pub shift: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum BindAction {
    Spawn(String),
    Snap(SnapZone),
    ToggleMaximize,
    UnmaximizeOrMinimize,
    MinimizeFocused,
    CloseFocused,
    ToggleLauncher,
    ToggleStartMenu,
    ToggleEmoji,
    SetTheme(String),
    SetScale(f32),
    SwitchDesktop(u8),
    MoveWindowToDesktop(u8),
    SwitchDesktopDelta(i8),
    MoveWindowToDesktopDelta(i8),
    MoveWindowToMonitor(i8),
    ToggleSticky,
    SwitchKeyboardLayout,
    Reload,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct KeyboardConfig {
    #[serde(default = "default_kb_model")]
    pub model: String,
    #[serde(default = "default_kb_layout")]
    pub layout: String,
    #[serde(default = "default_kb_variant")]
    pub variant: String,
    #[serde(default = "default_kb_options")]
    pub options: String,
    #[serde(default = "default_repeat_delay")]
    pub repeat_delay: i32,
    #[serde(default = "default_repeat_rate")]
    pub repeat_rate: i32,
}

fn default_kb_model() -> String {
    "pc105".to_string()
}

fn default_kb_layout() -> String {
    "us".to_string()
}

fn default_kb_variant() -> String {
    "altgr-intl".to_string()
}

fn default_kb_options() -> String {
    "caps:escape,terminate:ctrl_alt_bksp".to_string()
}

fn default_repeat_delay() -> i32 {
    250
}

fn default_repeat_rate() -> i32 {
    25
}

impl Default for KeyboardConfig {
    fn default() -> Self {
        Self {
            model: default_kb_model(),
            layout: default_kb_layout(),
            variant: default_kb_variant(),
            options: default_kb_options(),
            repeat_delay: default_repeat_delay(),
            repeat_rate: default_repeat_rate(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PointerConfig {
    #[serde(default = "default_tap_to_click")]
    pub tap_to_click: bool,
    #[serde(default)]
    pub natural_scroll: bool,
    #[serde(default)]
    pub mouse_natural_scroll: bool,
    #[serde(default = "default_dwt")]
    pub disable_while_typing: bool,
    #[serde(default)]
    pub accel_speed: f64,
    #[serde(default)]
    pub flat_accel: bool,
}

fn default_tap_to_click() -> bool {
    true
}

fn default_dwt() -> bool {
    true
}

impl Default for PointerConfig {
    fn default() -> Self {
        Self {
            tap_to_click: default_tap_to_click(),
            natural_scroll: false,
            mouse_natural_scroll: false,
            disable_while_typing: default_dwt(),
            accel_speed: 0.0,
            flat_accel: false,
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct InputConfig {
    #[serde(default)]
    pub keyboard: KeyboardConfig,
    #[serde(default)]
    pub pointer: PointerConfig,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct WindowRule {
    pub app_id: Option<String>,
    pub title: Option<String>,
    pub floating: Option<bool>,
    pub center: Option<bool>,
    pub desktop: Option<u8>,
    pub sticky: Option<bool>,
    pub snap: Option<SnapZone>,
    pub width: Option<i32>,
    pub height: Option<i32>,
    pub ssd: Option<bool>,
}

impl WindowRule {
    pub fn matches(&self, app_id: &str, title: &str) -> bool {
        if self.app_id.is_none() && self.title.is_none() {
            return false;
        }
        if let Some(ref pat) = self.app_id {
            if !app_id
                .to_ascii_lowercase()
                .contains(&pat.to_ascii_lowercase())
            {
                return false;
            }
        }
        if let Some(ref pat) = self.title {
            if !title
                .to_ascii_lowercase()
                .contains(&pat.to_ascii_lowercase())
            {
                return false;
            }
        }
        true
    }
}

fn default_desktop_count() -> u8 {
    4
}

fn default_night_light_temp() -> u32 {
    4200
}

fn default_term_font_size() -> f32 {
    12.5
}

fn default_term_line_height() -> f32 {
    1.0
}

fn default_term_padding() -> i32 {
    10
}

fn default_term_opacity() -> f32 {
    1.0
}

fn default_true() -> bool {
    true
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct FontConfig {
    /// Global UI sans-serif font override (None = active theme default).
    #[serde(default)]
    pub ui_font: Option<String>,
    /// Global monospace font override (None = active theme default).
    #[serde(default)]
    pub mono_font: Option<String>,
    /// Global UI base font size override in pt (None = active theme default).
    #[serde(default)]
    pub ui_size: Option<f32>,
    /// Global monospace font size override in pt (None = active theme default).
    #[serde(default)]
    pub mono_size: Option<f32>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum CursorStyle {
    #[default]
    Block,
    Beam,
    Underline,
}

impl CursorStyle {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Block => "block",
            Self::Beam => "beam",
            Self::Underline => "underline",
        }
    }

    pub fn from_kdl_str(s: &str) -> Self {
        match s.trim().to_ascii_lowercase().as_str() {
            "beam" | "bar" | "line" => Self::Beam,
            "underline" | "underscore" => Self::Underline,
            _ => Self::Block,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TerminalConfig {
    /// Terminal color scheme preset ID (None = follow active VEXEL system theme).
    #[serde(default)]
    pub theme: Option<String>,
    /// Terminal font family override (None = inherit global mono_font).
    #[serde(default)]
    pub font_family: Option<String>,
    /// Default terminal font size in pt (8.0..=24.0).
    #[serde(default = "default_term_font_size")]
    pub font_size: f32,
    /// Cell line height multiplier (0.85..=1.60).
    #[serde(default = "default_term_line_height")]
    pub line_height: f32,
    /// Inner pane padding in logical px (0..=32).
    #[serde(default = "default_term_padding")]
    pub padding: i32,
    /// Cursor shape.
    #[serde(default)]
    pub cursor_style: CursorStyle,
    /// Terminal background opacity (0.50..=1.00).
    #[serde(default = "default_term_opacity")]
    pub opacity: f32,
    /// Render bold standard ANSI colors (0..7) as bright colors (8..15).
    #[serde(default = "default_true")]
    pub bold_is_bright: bool,
}

impl Default for TerminalConfig {
    fn default() -> Self {
        Self {
            theme: None,
            font_family: None,
            font_size: default_term_font_size(),
            line_height: default_term_line_height(),
            padding: default_term_padding(),
            cursor_style: CursorStyle::Block,
            opacity: default_term_opacity(),
            bold_is_bright: true,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Keybind {
    pub mods: Modifiers,
    pub key: String,
    pub action: BindAction,
}

impl Keybind {
    /// Whether this bind is on the key combination `mods` + `key`.
    pub fn same_combo(&self, mods: Modifiers, key: &str) -> bool {
        self.mods == mods && self.key.eq_ignore_ascii_case(key)
    }

    pub fn combo_string(&self) -> String {
        let mut parts: Vec<&str> = Vec::new();
        if self.mods.super_key {
            parts.push("Super");
        }
        if self.mods.ctrl {
            parts.push("Ctrl");
        }
        if self.mods.alt {
            parts.push("Alt");
        }
        if self.mods.shift {
            parts.push("Shift");
        }
        parts.push(self.key.as_str());
        parts.join("+")
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ColorSchemePreference {
    /// Follow the active VEXEL theme's appearance (dark or light).
    #[default]
    Auto,
    /// Force `prefer-dark` for xdg-desktop-portal (Zed, Firefox, Chromium, GTK4) and GTK3/4.
    Dark,
    /// Force `prefer-light` for xdg-desktop-portal (Zed, Firefox, Chromium, GTK4) and GTK3/4.
    Light,
}

impl ColorSchemePreference {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Dark => "dark",
            Self::Light => "light",
        }
    }

    pub fn from_kdl_str(s: &str) -> Self {
        match s.trim().to_ascii_lowercase().as_str() {
            "dark" | "prefer-dark" => Self::Dark,
            "light" | "prefer-light" => Self::Light,
            _ => Self::Auto,
        }
    }

    pub fn resolve(self, theme_appearance: Appearance) -> Appearance {
        match self {
            Self::Auto => theme_appearance,
            Self::Dark => Appearance::Dark,
            Self::Light => Appearance::Light,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum KeyboardLayoutVisibility {
    /// Show keyboard layout pill only when more than one XKB layout is configured.
    #[default]
    Auto,
    /// Always show keyboard layout pill in the taskbar.
    Always,
    /// Never show keyboard layout pill in the taskbar.
    Never,
}

impl KeyboardLayoutVisibility {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Always => "always",
            Self::Never => "never",
        }
    }

    pub fn from_kdl_str(s: &str) -> Self {
        match s.trim().to_ascii_lowercase().as_str() {
            "always" | "on" | "true" => Self::Always,
            "never" | "off" | "false" => Self::Never,
            _ => Self::Auto,
        }
    }
}

fn default_update_interval_hours() -> u32 {
    24
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UpdatesConfig {
    /// Enable background update check notifications.
    #[serde(default = "default_true")]
    pub enabled: bool,
    /// Minimum hours between automatic update checks (default: 24).
    #[serde(default = "default_update_interval_hours")]
    pub interval_hours: u32,
    /// Check NixOS system flake inputs (`/etc/nixos/flake.lock`).
    #[serde(default = "default_true")]
    pub check_system: bool,
    /// Check user `nix profile` packages against upstream flakes.
    #[serde(default = "default_true")]
    pub check_profile: bool,
}

impl Default for UpdatesConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            interval_hours: default_update_interval_hours(),
            check_system: true,
            check_profile: true,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TaskbarConfig {
    /// Show live DE/WM/SH memory telemetry pill (clicking opens vexel-taskmgr).
    #[serde(default)]
    pub show_telemetry: bool,
    /// Show virtual desktop switcher pills (1..N) in the taskbar.
    /// Virtual desktop shortcuts and compositor support remain enabled regardless.
    #[serde(default)]
    pub show_desktops: bool,
    /// Keyboard layout indicator visibility in the taskbar ("auto" = only if >1 layouts).
    #[serde(default)]
    pub show_keyboard_layout: KeyboardLayoutVisibility,
    /// Show the Quick Launcher search bar pill next to the Start button.
    #[serde(default = "default_true")]
    pub show_search: bool,
    /// Show the date next to the clock in the taskbar.
    #[serde(default = "default_true")]
    pub show_date: bool,
    /// Show the thin "Show Desktop" sliver at the far right edge of the taskbar.
    #[serde(default = "default_true")]
    pub show_desktop_sliver: bool,
}

impl Default for TaskbarConfig {
    fn default() -> Self {
        Self {
            show_telemetry: false,
            show_desktops: false,
            show_keyboard_layout: KeyboardLayoutVisibility::Auto,
            show_search: true,
            show_date: true,
            show_desktop_sliver: true,
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct OutputConfig {
    #[serde(default)]
    pub scale: Option<f32>,
    #[serde(default)]
    pub x: Option<i32>,
    #[serde(default)]
    pub y: Option<i32>,
    #[serde(default)]
    pub transform: OutputTransform,
    #[serde(default)]
    pub primary: bool,
    #[serde(default)]
    pub mode: Option<String>,
}

/// The user's config file: `$XDG_CONFIG_HOME/vexel/vexel.kdl`, else
/// `~/.config/vexel/vexel.kdl` (whether or not it exists yet).
pub fn user_config_path() -> Option<PathBuf> {
    if let Some(xdg) = std::env::var_os("XDG_CONFIG_HOME").filter(|v| !v.is_empty()) {
        return Some(PathBuf::from(xdg).join("vexel/vexel.kdl"));
    }
    std::env::var_os("HOME")
        .filter(|v| !v.is_empty())
        .map(|h| PathBuf::from(h).join(".config/vexel/vexel.kdl"))
}

/// The system layer below the user's file: the first existing of
/// `./config/vexel.kdl` (running from the source tree), `/etc/vexel/vexel.kdl`
/// (VEXEL OS / the NixOS module) and `<prefix>/share/vexel/vexel.kdl`.
pub fn system_config_path() -> Option<PathBuf> {
    let share = std::env::current_exe().ok().and_then(|exe| {
        exe.parent()?
            .parent()
            .map(|p| p.join("share/vexel/vexel.kdl"))
    });
    [
        Some(PathBuf::from("config/vexel.kdl")),
        Some(PathBuf::from("/etc/vexel/vexel.kdl")),
        share,
    ]
    .into_iter()
    .flatten()
    .find(|p| p.is_file())
}

/// Result of [`VexelConfig::load_layered`].
#[derive(Debug, Clone)]
pub struct LayeredConfig {
    /// Effective configuration (all layers).
    pub config: VexelConfig,
    /// Everything below the user's file; save with
    /// `config.to_kdl_string_over(&base)`.
    pub base: VexelConfig,
    pub system_path: Option<PathBuf>,
    pub user_path: Option<PathBuf>,
    /// A layer that failed to parse is skipped; these say why.
    pub system_error: Option<String>,
    pub user_error: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VexelConfig {
    pub theme: String,
    #[serde(default)]
    pub color_scheme: ColorSchemePreference,
    #[serde(default)]
    pub cursor_theme: Option<String>,
    #[serde(default)]
    pub locale: Option<String>,
    pub ui_scale: Option<f32>,
    #[serde(default)]
    pub output_scales: HashMap<String, f32>,
    #[serde(default)]
    pub outputs: HashMap<String, OutputConfig>,
    /// Named/fingerprinted monitor profiles (e.g. `"DP-1@Dell+eDP-1"` or `"eDP-1"`) automatically
    /// restored on DRM hotplug when the matching set of monitors is connected.
    #[serde(default)]
    pub output_profiles: HashMap<String, HashMap<String, OutputConfig>>,
    #[serde(default)]
    pub taskbar: TaskbarConfig,
    #[serde(default)]
    pub updates: UpdatesConfig,
    #[serde(default)]
    pub pinned_apps: Vec<String>,
    #[serde(default)]
    pub autostart: Vec<String>,
    #[serde(default)]
    pub wallpaper: Option<String>,
    #[serde(default)]
    pub idle_lock_secs: Option<u64>,
    #[serde(default)]
    pub idle_suspend_secs: Option<u64>,
    #[serde(default = "default_desktop_count")]
    pub desktops: u8,
    #[serde(default)]
    pub focus_follows_mouse: bool,
    #[serde(default)]
    pub window_rules: Vec<WindowRule>,
    #[serde(default)]
    pub input: InputConfig,
    #[serde(default)]
    pub fonts: FontConfig,
    #[serde(default)]
    pub terminal: TerminalConfig,
    #[serde(default)]
    pub night_light_enabled: bool,
    #[serde(default = "default_night_light_temp")]
    pub night_light_temp_k: u32,
    #[serde(default)]
    pub vrr: VrrMode,
    pub keybinds: Vec<Keybind>,
}

impl Default for VexelConfig {
    fn default() -> Self {
        Self {
            theme: "catppuccin-frappe".to_string(),
            color_scheme: ColorSchemePreference::Auto,
            cursor_theme: None,
            locale: None,
            ui_scale: Some(1.15),
            output_scales: HashMap::new(),
            outputs: HashMap::new(),
            output_profiles: HashMap::new(),
            taskbar: TaskbarConfig::default(),
            updates: UpdatesConfig::default(),
            pinned_apps: vec![
                "vexel-term".to_string(),
                "vexel-files".to_string(),
                "vexel-settings".to_string(),
            ],
            autostart: Vec::new(),
            wallpaper: None,
            idle_lock_secs: None,
            idle_suspend_secs: None,
            desktops: default_desktop_count(),
            focus_follows_mouse: false,
            window_rules: Vec::new(),
            input: InputConfig::default(),
            fonts: FontConfig::default(),
            terminal: TerminalConfig::default(),
            night_light_enabled: false,
            night_light_temp_k: default_night_light_temp(),
            vrr: VrrMode::Off,
            keybinds: vec![
                Keybind {
                    mods: Modifiers {
                        super_key: true,
                        ..Default::default()
                    },
                    key: "Space".into(),
                    action: BindAction::ToggleLauncher,
                },
                Keybind {
                    mods: Modifiers {
                        super_key: true,
                        ..Default::default()
                    },
                    key: "period".into(),
                    action: BindAction::ToggleEmoji,
                },
                Keybind {
                    mods: Modifiers {
                        super_key: true,
                        ..Default::default()
                    },
                    key: "d".into(),
                    action: BindAction::ToggleStartMenu,
                },
                Keybind {
                    mods: Modifiers {
                        super_key: true,
                        ..Default::default()
                    },
                    key: "Return".into(),
                    action: BindAction::Spawn("vexel-term".into()),
                },
                Keybind {
                    mods: Modifiers {
                        super_key: true,
                        ..Default::default()
                    },
                    key: "e".into(),
                    action: BindAction::Spawn("vexel-files".into()),
                },
                Keybind {
                    mods: Modifiers {
                        super_key: true,
                        ..Default::default()
                    },
                    key: "i".into(),
                    action: BindAction::Spawn("vexel-settings".into()),
                },
                Keybind {
                    mods: Modifiers {
                        super_key: true,
                        ..Default::default()
                    },
                    key: "l".into(),
                    action: BindAction::Spawn("vexel-lock".into()),
                },
                Keybind {
                    mods: Modifiers {
                        super_key: true,
                        ..Default::default()
                    },
                    key: "v".into(),
                    action: BindAction::Spawn("vexel-clip".into()),
                },
                Keybind {
                    mods: Modifiers {
                        super_key: true,
                        shift: true,
                        ..Default::default()
                    },
                    key: "s".into(),
                    action: BindAction::Spawn("vexel-shot".into()),
                },
                Keybind {
                    mods: Modifiers::default(),
                    key: "Print".into(),
                    action: BindAction::Spawn("vexel-shot".into()),
                },
                Keybind {
                    mods: Modifiers {
                        ctrl: true,
                        shift: true,
                        ..Default::default()
                    },
                    key: "Escape".into(),
                    action: BindAction::Spawn("vexel-taskmgr".into()),
                },
                Keybind {
                    mods: Modifiers {
                        super_key: true,
                        ..Default::default()
                    },
                    key: "Escape".into(),
                    action: BindAction::Spawn("vexel-taskmgr".into()),
                },
                Keybind {
                    mods: Modifiers {
                        super_key: true,
                        ..Default::default()
                    },
                    key: "Left".into(),
                    action: BindAction::Snap(SnapZone::Left),
                },
                Keybind {
                    mods: Modifiers {
                        super_key: true,
                        ..Default::default()
                    },
                    key: "Right".into(),
                    action: BindAction::Snap(SnapZone::Right),
                },
                Keybind {
                    mods: Modifiers {
                        super_key: true,
                        ..Default::default()
                    },
                    key: "Up".into(),
                    action: BindAction::ToggleMaximize,
                },
                Keybind {
                    mods: Modifiers {
                        super_key: true,
                        ..Default::default()
                    },
                    key: "Down".into(),
                    action: BindAction::UnmaximizeOrMinimize,
                },
                Keybind {
                    mods: Modifiers {
                        super_key: true,
                        shift: true,
                        ..Default::default()
                    },
                    key: "Left".into(),
                    action: BindAction::MoveWindowToMonitor(-1),
                },
                Keybind {
                    mods: Modifiers {
                        super_key: true,
                        shift: true,
                        ..Default::default()
                    },
                    key: "Right".into(),
                    action: BindAction::MoveWindowToMonitor(1),
                },
                Keybind {
                    mods: Modifiers {
                        super_key: true,
                        ctrl: true,
                        shift: true,
                        ..Default::default()
                    },
                    key: "Left".into(),
                    action: BindAction::MoveWindowToDesktopDelta(-1),
                },
                Keybind {
                    mods: Modifiers {
                        super_key: true,
                        ctrl: true,
                        shift: true,
                        ..Default::default()
                    },
                    key: "Right".into(),
                    action: BindAction::MoveWindowToDesktopDelta(1),
                },
                Keybind {
                    mods: Modifiers {
                        super_key: true,
                        ..Default::default()
                    },
                    key: "q".into(),
                    action: BindAction::CloseFocused,
                },
                Keybind {
                    mods: Modifiers {
                        alt: true,
                        ..Default::default()
                    },
                    key: "F4".into(),
                    action: BindAction::CloseFocused,
                },
                Keybind {
                    mods: Modifiers {
                        super_key: true,
                        ..Default::default()
                    },
                    key: "7".into(),
                    action: BindAction::SetScale(1.25),
                },
                Keybind {
                    mods: Modifiers {
                        super_key: true,
                        ..Default::default()
                    },
                    key: "8".into(),
                    action: BindAction::SetScale(1.5),
                },
                Keybind {
                    mods: Modifiers {
                        super_key: true,
                        ..Default::default()
                    },
                    key: "9".into(),
                    action: BindAction::SetScale(1.75),
                },
                Keybind {
                    mods: Modifiers {
                        super_key: true,
                        ..Default::default()
                    },
                    key: "0".into(),
                    action: BindAction::SetScale(2.0),
                },
                Keybind {
                    mods: Modifiers {
                        super_key: true,
                        ctrl: true,
                        ..Default::default()
                    },
                    key: "Left".into(),
                    action: BindAction::SwitchDesktopDelta(-1),
                },
                Keybind {
                    mods: Modifiers {
                        super_key: true,
                        ctrl: true,
                        ..Default::default()
                    },
                    key: "Right".into(),
                    action: BindAction::SwitchDesktopDelta(1),
                },
                Keybind {
                    mods: Modifiers {
                        super_key: true,
                        ctrl: true,
                        ..Default::default()
                    },
                    key: "1".into(),
                    action: BindAction::SwitchDesktop(1),
                },
                Keybind {
                    mods: Modifiers {
                        super_key: true,
                        ctrl: true,
                        ..Default::default()
                    },
                    key: "2".into(),
                    action: BindAction::SwitchDesktop(2),
                },
                Keybind {
                    mods: Modifiers {
                        super_key: true,
                        ctrl: true,
                        ..Default::default()
                    },
                    key: "3".into(),
                    action: BindAction::SwitchDesktop(3),
                },
                Keybind {
                    mods: Modifiers {
                        super_key: true,
                        ctrl: true,
                        ..Default::default()
                    },
                    key: "4".into(),
                    action: BindAction::SwitchDesktop(4),
                },
                Keybind {
                    mods: Modifiers {
                        super_key: true,
                        ctrl: true,
                        shift: true,
                        ..Default::default()
                    },
                    key: "1".into(),
                    action: BindAction::MoveWindowToDesktop(1),
                },
                Keybind {
                    mods: Modifiers {
                        super_key: true,
                        ctrl: true,
                        shift: true,
                        ..Default::default()
                    },
                    key: "2".into(),
                    action: BindAction::MoveWindowToDesktop(2),
                },
                Keybind {
                    mods: Modifiers {
                        super_key: true,
                        ctrl: true,
                        shift: true,
                        ..Default::default()
                    },
                    key: "3".into(),
                    action: BindAction::MoveWindowToDesktop(3),
                },
                Keybind {
                    mods: Modifiers {
                        super_key: true,
                        ctrl: true,
                        shift: true,
                        ..Default::default()
                    },
                    key: "4".into(),
                    action: BindAction::MoveWindowToDesktop(4),
                },
                Keybind {
                    mods: Modifiers {
                        super_key: true,
                        ctrl: true,
                        ..Default::default()
                    },
                    key: "s".into(),
                    action: BindAction::ToggleSticky,
                },
                Keybind {
                    mods: Modifiers {
                        super_key: true,
                        ..Default::default()
                    },
                    key: "k".into(),
                    action: BindAction::SwitchKeyboardLayout,
                },
                Keybind {
                    mods: Modifiers {
                        super_key: true,
                        shift: true,
                        ..Default::default()
                    },
                    key: "r".into(),
                    action: BindAction::Reload,
                },
            ],
        }
    }
}

impl VexelConfig {
    /// Built-in defaults, then the system config, then the user's file — see
    /// [`system_config_path`] and [`user_config_path`].
    pub fn load_layered() -> LayeredConfig {
        Self::load_layers(
            system_config_path().as_deref(),
            user_config_path().as_deref(),
        )
    }

    /// [`Self::load_layered`] with explicit paths (a missing file is an empty layer).
    pub fn load_layers(system: Option<&Path>, user: Option<&Path>) -> LayeredConfig {
        let defaults = Self::default();
        let mut system_error = None;
        let base = match system.filter(|p| p.is_file()) {
            Some(p) => Self::from_file_over(p, &defaults).unwrap_or_else(|e| {
                system_error = Some(e.to_string());
                defaults.clone()
            }),
            None => defaults,
        };
        let mut user_error = None;
        let config = match user.filter(|p| p.is_file()) {
            Some(p) => Self::from_file_over(p, &base).unwrap_or_else(|e| {
                user_error = Some(e.to_string());
                base.clone()
            }),
            None => base.clone(),
        };
        LayeredConfig {
            config,
            base,
            system_path: system.map(Path::to_path_buf),
            user_path: user.map(Path::to_path_buf),
            system_error,
            user_error,
        }
    }

    pub fn from_file_over(path: impl AsRef<Path>, base: &Self) -> Result<Self, ConfigError> {
        let raw = fs::read_to_string(path)?;
        Self::from_kdl_str_over(&raw, base)
    }

    /// Drops keybinds that switch to a theme `is_known` does not know (themes
    /// get removed between releases; old configs still bind them). Returns
    /// the dropped combinations.
    pub fn retain_known_theme_binds(&mut self, is_known: impl Fn(&str) -> bool) -> Vec<String> {
        let mut dropped = Vec::new();
        self.keybinds.retain(|b| match &b.action {
            BindAction::SetTheme(id) if !is_known(id) => {
                dropped.push(b.combo_string());
                false
            }
            _ => true,
        });
        dropped
    }

    pub fn from_file(path: impl AsRef<Path>) -> Result<Self, ConfigError> {
        let raw = fs::read_to_string(path)?;
        Self::from_kdl_str(&raw)
    }

    pub fn from_kdl_str(raw: &str) -> Result<Self, ConfigError> {
        Self::from_kdl_str_over(raw, &Self::default())
    }

    /// Parses `raw` as a layer over `base`: every setting the document names
    /// replaces the one in `base`, everything else is kept. Keybinds merge per
    /// key combination; `unbind "Combo"` removes one from `base`.
    pub fn from_kdl_str_over(raw: &str, base: &Self) -> Result<Self, ConfigError> {
        let doc: KdlDocument = raw.parse()?;
        let mut cfg = base.clone();

        if let Some(theme_node) = doc.get("theme") {
            if let Some(val) = theme_node
                .entries()
                .first()
                .and_then(|e| e.value().as_string())
            {
                cfg.theme = val.to_string();
            }
        }

        if let Some(cs_node) = doc.get("color-scheme") {
            if let Some(val) = cs_node
                .entries()
                .first()
                .and_then(|e| e.value().as_string())
            {
                cfg.color_scheme = ColorSchemePreference::from_kdl_str(val);
            }
        }

        if let Some(cur_node) = doc.get("cursor-theme") {
            if let Some(val) = cur_node
                .entries()
                .first()
                .and_then(|e| e.value().as_string())
            {
                let trimmed = val.trim();
                if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("auto") {
                    cfg.cursor_theme = None;
                } else {
                    cfg.cursor_theme = Some(trimmed.to_string());
                }
            }
        }

        if let Some(locale_node) = doc.get("locale") {
            if let Some(val) = locale_node
                .entries()
                .first()
                .and_then(|e| e.value().as_string())
            {
                let trimmed = val.trim();
                if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("auto") {
                    cfg.locale = None;
                } else {
                    cfg.locale = Some(trimmed.to_string());
                }
            }
        }

        if let Some(wp_node) = doc.get("wallpaper") {
            if let Some(val) = wp_node
                .entries()
                .first()
                .and_then(|e| e.value().as_string())
            {
                let trimmed = val.trim();
                // "" resets a wallpaper set by a lower layer to the theme default.
                cfg.wallpaper = (!trimmed.is_empty()).then(|| trimmed.to_string());
            }
        }

        if let Some(tb_node) = doc.get("taskbar") {
            if let Some(children) = tb_node.children() {
                if let Some(b) = children
                    .get("show-telemetry")
                    .and_then(|n| n.entries().first())
                    .and_then(|e| e.value().as_bool())
                {
                    cfg.taskbar.show_telemetry = b;
                }
                if let Some(b) = children
                    .get("show-desktops")
                    .and_then(|n| n.entries().first())
                    .and_then(|e| e.value().as_bool())
                {
                    cfg.taskbar.show_desktops = b;
                }
                if let Some(entry) = children
                    .get("show-keyboard-layout")
                    .and_then(|n| n.entries().first())
                {
                    if let Some(s) = entry.value().as_string() {
                        cfg.taskbar.show_keyboard_layout =
                            KeyboardLayoutVisibility::from_kdl_str(s);
                    } else if let Some(b) = entry.value().as_bool() {
                        cfg.taskbar.show_keyboard_layout = if b {
                            KeyboardLayoutVisibility::Always
                        } else {
                            KeyboardLayoutVisibility::Never
                        };
                    }
                }
                if let Some(b) = children
                    .get("show-search")
                    .and_then(|n| n.entries().first())
                    .and_then(|e| e.value().as_bool())
                {
                    cfg.taskbar.show_search = b;
                }
                if let Some(b) = children
                    .get("show-date")
                    .and_then(|n| n.entries().first())
                    .and_then(|e| e.value().as_bool())
                {
                    cfg.taskbar.show_date = b;
                }
                if let Some(b) = children
                    .get("show-desktop-sliver")
                    .and_then(|n| n.entries().first())
                    .and_then(|e| e.value().as_bool())
                {
                    cfg.taskbar.show_desktop_sliver = b;
                }
            }
        }

        if let Some(upd_node) = doc.get("updates") {
            if let Some(children) = upd_node.children() {
                if let Some(b) = children
                    .get("enabled")
                    .and_then(|n| n.entries().first())
                    .and_then(|e| e.value().as_bool())
                {
                    cfg.updates.enabled = b;
                }
                if let Some(hours) = children
                    .get("interval-hours")
                    .and_then(|n| n.entries().first())
                    .and_then(|e| e.value().as_i64())
                {
                    cfg.updates.interval_hours = (hours.clamp(1, 720)) as u32;
                }
                if let Some(b) = children
                    .get("check-system")
                    .and_then(|n| n.entries().first())
                    .and_then(|e| e.value().as_bool())
                {
                    cfg.updates.check_system = b;
                }
                if let Some(b) = children
                    .get("check-profile")
                    .and_then(|n| n.entries().first())
                    .and_then(|e| e.value().as_bool())
                {
                    cfg.updates.check_profile = b;
                }
            }
        }

        if let Some(pinned_node) = doc.get("pinned") {
            if let Some(children) = pinned_node.children() {
                let mut apps = Vec::new();
                for node in children.nodes() {
                    if node.name().value() == "app" {
                        if let Some(val) =
                            node.entries().first().and_then(|e| e.value().as_string())
                        {
                            let trimmed = val.trim();
                            if !trimmed.is_empty() && !apps.iter().any(|x| x == trimmed) {
                                apps.push(trimmed.to_string());
                            }
                        }
                    }
                }
                cfg.pinned_apps = apps;
            }
        }

        if let Some(auto_node) = doc.get("autostart") {
            if let Some(children) = auto_node.children() {
                let mut cmds = Vec::new();
                for node in children.nodes() {
                    if matches!(node.name().value(), "spawn" | "exec" | "cmd") {
                        if let Some(val) =
                            node.entries().first().and_then(|e| e.value().as_string())
                        {
                            let trimmed = val.trim();
                            if !trimmed.is_empty() && !cmds.iter().any(|x| x == trimmed) {
                                cmds.push(trimmed.to_string());
                            }
                        }
                    }
                }
                cfg.autostart = cmds;
            }
        }

        if let Some(idle_node) = doc.get("idle") {
            if let Some(children) = idle_node.children() {
                if let Some(lock_node) = children.get("lock-seconds") {
                    if let Some(secs) = lock_node.entries().first().and_then(|e| e.value().as_i64())
                    {
                        cfg.idle_lock_secs = if secs > 0 { Some(secs as u64) } else { None };
                    }
                }
                if let Some(susp_node) = children.get("suspend-seconds") {
                    if let Some(secs) = susp_node.entries().first().and_then(|e| e.value().as_i64())
                    {
                        cfg.idle_suspend_secs = if secs > 0 { Some(secs as u64) } else { None };
                    }
                }
            }
        }

        if let Some(ui_node) = doc.get("ui") {
            if let Some(children) = ui_node.children() {
                if let Some(scale_node) = children.get("scale") {
                    if let Some(v) = scale_node.entries().first().map(|e| e.value()) {
                        if v.as_string()
                            .is_some_and(|s| s.eq_ignore_ascii_case("auto"))
                        {
                            cfg.ui_scale = None;
                        } else {
                            let scale = v
                                .as_f64()
                                .map(|f| f as f32)
                                .or_else(|| v.as_i64().map(|i| i as f32))
                                .ok_or_else(|| {
                                    ConfigError::Invalid(
                                        "ui.scale must be a number or \"auto\"".into(),
                                    )
                                })?;
                            if !scale.is_finite() || !(0.5..=3.0).contains(&scale) {
                                return Err(ConfigError::Invalid(format!(
                                    "ui.scale {scale} out of range 0.5..=3.0"
                                )));
                            }
                            cfg.ui_scale = Some(scale);
                        }
                    }
                }
                if let Some(d_node) = children.get("desktops") {
                    if let Some(n) = d_node.entries().first().and_then(|e| e.value().as_i64()) {
                        cfg.desktops = n.clamp(1, 9) as u8;
                    }
                }
                if let Some(ffm_node) = children.get("focus-follows-mouse") {
                    if let Some(b) = ffm_node.entries().first().and_then(|e| e.value().as_bool()) {
                        cfg.focus_follows_mouse = b;
                    }
                }
                if let Some(loc_node) = children.get("locale") {
                    if let Some(val) = loc_node
                        .entries()
                        .first()
                        .and_then(|e| e.value().as_string())
                    {
                        let trimmed = val.trim();
                        if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("auto") {
                            cfg.locale = None;
                        } else {
                            cfg.locale = Some(trimmed.to_string());
                        }
                    }
                }
                if let Some(cs_node) = children.get("color-scheme") {
                    if let Some(val) = cs_node
                        .entries()
                        .first()
                        .and_then(|e| e.value().as_string())
                    {
                        cfg.color_scheme = ColorSchemePreference::from_kdl_str(val);
                    }
                }
                if let Some(cur_node) = children.get("cursor-theme") {
                    if let Some(val) = cur_node
                        .entries()
                        .first()
                        .and_then(|e| e.value().as_string())
                    {
                        let trimmed = val.trim();
                        if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("auto") {
                            cfg.cursor_theme = None;
                        } else {
                            cfg.cursor_theme = Some(trimmed.to_string());
                        }
                    }
                }
            }
        }

        if let Some(rules_node) = doc.get("window-rules") {
            if let Some(children) = rules_node.children() {
                let mut rules = Vec::new();
                for node in children.nodes() {
                    if node.name().value() != "rule" {
                        continue;
                    }
                    let mut rule = WindowRule::default();
                    for entry in node.entries() {
                        let Some(prop) = entry.name().map(|n| n.value()) else {
                            continue;
                        };
                        match prop {
                            "app-id" => rule.app_id = entry.value().as_string().map(str::to_string),
                            "title" => rule.title = entry.value().as_string().map(str::to_string),
                            "floating" => rule.floating = entry.value().as_bool(),
                            "center" => rule.center = entry.value().as_bool(),
                            "sticky" => rule.sticky = entry.value().as_bool(),
                            "ssd" => rule.ssd = entry.value().as_bool(),
                            "desktop" => {
                                rule.desktop = entry.value().as_i64().map(|v| v.clamp(1, 9) as u8);
                            }
                            "width" => {
                                rule.width =
                                    entry.value().as_i64().map(|v| v.clamp(160, 7680) as i32);
                            }
                            "height" => {
                                rule.height =
                                    entry.value().as_i64().map(|v| v.clamp(120, 4320) as i32);
                            }
                            "snap" => {
                                if let Some(z) = entry.value().as_string() {
                                    rule.snap = parse_snap_zone(z).ok();
                                }
                            }
                            _ => {}
                        }
                    }
                    if rule.app_id.is_some() || rule.title.is_some() {
                        rules.push(rule);
                    }
                }
                cfg.window_rules = rules;
            }
        }

        if let Some(input_node) = doc.get("input") {
            if let Some(children) = input_node.children() {
                if let Some(kb) = children.get("keyboard").and_then(|n| n.children()) {
                    let mut explicit_layout = false;
                    let mut explicit_variant = false;
                    if let Some(v) = kb
                        .get("model")
                        .and_then(|n| n.entries().first())
                        .and_then(|e| e.value().as_string())
                    {
                        cfg.input.keyboard.model = v.trim().to_string();
                    }
                    if let Some(v) = kb
                        .get("layout")
                        .and_then(|n| n.entries().first())
                        .and_then(|e| e.value().as_string())
                    {
                        let trimmed = v.trim();
                        if !trimmed.is_empty() {
                            cfg.input.keyboard.layout = trimmed.to_string();
                            explicit_layout = true;
                        }
                    }
                    if let Some(v) = kb
                        .get("variant")
                        .and_then(|n| n.entries().first())
                        .and_then(|e| e.value().as_string())
                    {
                        cfg.input.keyboard.variant = v.trim().to_string();
                        explicit_variant = true;
                    }
                    // If the user configures a non-US layout without specifying a variant,
                    // clear the default "altgr-intl" variant so libxkbcommon compiles cleanly.
                    if explicit_layout && !explicit_variant {
                        let first_layout = cfg
                            .input
                            .keyboard
                            .layout
                            .split(',')
                            .next()
                            .unwrap_or("")
                            .trim();
                        if !first_layout.eq_ignore_ascii_case("us") {
                            cfg.input.keyboard.variant.clear();
                        }
                    }
                    if let Some(v) = kb
                        .get("options")
                        .and_then(|n| n.entries().first())
                        .and_then(|e| e.value().as_string())
                    {
                        cfg.input.keyboard.options = v.trim().to_string();
                    }
                    if let Some(v) = kb
                        .get("repeat-delay")
                        .and_then(|n| n.entries().first())
                        .and_then(|e| e.value().as_i64())
                    {
                        cfg.input.keyboard.repeat_delay = v.clamp(100, 1000) as i32;
                    }
                    if let Some(v) = kb
                        .get("repeat-rate")
                        .and_then(|n| n.entries().first())
                        .and_then(|e| e.value().as_i64())
                    {
                        cfg.input.keyboard.repeat_rate = v.clamp(5, 100) as i32;
                    }
                }
                if let Some(ptr) = children.get("pointer").and_then(|n| n.children()) {
                    if let Some(b) = ptr
                        .get("tap-to-click")
                        .and_then(|n| n.entries().first())
                        .and_then(|e| e.value().as_bool())
                    {
                        cfg.input.pointer.tap_to_click = b;
                    }
                    if let Some(b) = ptr
                        .get("natural-scroll")
                        .and_then(|n| n.entries().first())
                        .and_then(|e| e.value().as_bool())
                    {
                        cfg.input.pointer.natural_scroll = b;
                    }
                    if let Some(b) = ptr
                        .get("mouse-natural-scroll")
                        .and_then(|n| n.entries().first())
                        .and_then(|e| e.value().as_bool())
                    {
                        cfg.input.pointer.mouse_natural_scroll = b;
                    }
                    if let Some(b) = ptr
                        .get("disable-while-typing")
                        .and_then(|n| n.entries().first())
                        .and_then(|e| e.value().as_bool())
                    {
                        cfg.input.pointer.disable_while_typing = b;
                    }
                    if let Some(b) = ptr
                        .get("flat-accel")
                        .and_then(|n| n.entries().first())
                        .and_then(|e| e.value().as_bool())
                    {
                        cfg.input.pointer.flat_accel = b;
                    }
                    if let Some(v) = ptr
                        .get("accel-speed")
                        .and_then(|n| n.entries().first())
                        .map(|e| e.value())
                    {
                        if let Some(s) = v.as_f64().or_else(|| v.as_i64().map(|i| i as f64)) {
                            cfg.input.pointer.accel_speed = s.clamp(-1.0, 1.0);
                        }
                    }
                }
            }
        }

        if let Some(fonts_node) = doc.get("fonts") {
            if let Some(children) = fonts_node.children() {
                if let Some(v) = children
                    .get("ui")
                    .and_then(|n| n.entries().first())
                    .and_then(|e| e.value().as_string())
                {
                    let trimmed = v.trim();
                    cfg.fonts.ui_font = if trimmed.is_empty() {
                        None
                    } else {
                        Some(trimmed.to_string())
                    };
                }
                if let Some(v) = children
                    .get("mono")
                    .and_then(|n| n.entries().first())
                    .and_then(|e| e.value().as_string())
                {
                    let trimmed = v.trim();
                    cfg.fonts.mono_font = if trimmed.is_empty() {
                        None
                    } else {
                        Some(trimmed.to_string())
                    };
                }
                if let Some(v) = children
                    .get("ui-size")
                    .and_then(|n| n.entries().first())
                    .map(|e| e.value())
                {
                    if let Some(sz) = v
                        .as_f64()
                        .map(|f| f as f32)
                        .or_else(|| v.as_i64().map(|i| i as f32))
                    {
                        cfg.fonts.ui_size = Some(sz.clamp(9.0, 22.0));
                    }
                }
                if let Some(v) = children
                    .get("mono-size")
                    .and_then(|n| n.entries().first())
                    .map(|e| e.value())
                {
                    if let Some(sz) = v
                        .as_f64()
                        .map(|f| f as f32)
                        .or_else(|| v.as_i64().map(|i| i as f32))
                    {
                        cfg.fonts.mono_size = Some(sz.clamp(8.0, 24.0));
                    }
                }
            }
        }

        if let Some(term_node) = doc.get("terminal") {
            if let Some(children) = term_node.children() {
                if let Some(v) = children
                    .get("theme")
                    .and_then(|n| n.entries().first())
                    .and_then(|e| e.value().as_string())
                {
                    let trimmed = v.trim();
                    cfg.terminal.theme =
                        if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("system") {
                            None
                        } else {
                            Some(trimmed.to_string())
                        };
                }
                if let Some(v) = children
                    .get("font")
                    .and_then(|n| n.entries().first())
                    .and_then(|e| e.value().as_string())
                {
                    let trimmed = v.trim();
                    cfg.terminal.font_family =
                        if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("system") {
                            None
                        } else {
                            Some(trimmed.to_string())
                        };
                }
                if let Some(v) = children
                    .get("font-size")
                    .and_then(|n| n.entries().first())
                    .map(|e| e.value())
                {
                    if let Some(sz) = v
                        .as_f64()
                        .map(|f| f as f32)
                        .or_else(|| v.as_i64().map(|i| i as f32))
                    {
                        cfg.terminal.font_size = sz.clamp(8.0, 24.0);
                    }
                }
                if let Some(v) = children
                    .get("line-height")
                    .and_then(|n| n.entries().first())
                    .map(|e| e.value())
                {
                    if let Some(lh) = v
                        .as_f64()
                        .map(|f| f as f32)
                        .or_else(|| v.as_i64().map(|i| i as f32))
                    {
                        cfg.terminal.line_height = lh.clamp(0.85, 1.60);
                    }
                }
                if let Some(v) = children
                    .get("padding")
                    .and_then(|n| n.entries().first())
                    .and_then(|e| e.value().as_i64())
                {
                    cfg.terminal.padding = v.clamp(0, 32) as i32;
                }
                if let Some(v) = children
                    .get("cursor-style")
                    .and_then(|n| n.entries().first())
                    .and_then(|e| e.value().as_string())
                {
                    cfg.terminal.cursor_style = CursorStyle::from_kdl_str(v);
                }
                if let Some(v) = children
                    .get("opacity")
                    .and_then(|n| n.entries().first())
                    .map(|e| e.value())
                {
                    if let Some(op) = v
                        .as_f64()
                        .map(|f| f as f32)
                        .or_else(|| v.as_i64().map(|i| i as f32))
                    {
                        cfg.terminal.opacity = op.clamp(0.50, 1.00);
                    }
                }
                if let Some(b) = children
                    .get("bold-is-bright")
                    .and_then(|n| n.entries().first())
                    .and_then(|e| e.value().as_bool())
                {
                    cfg.terminal.bold_is_bright = b;
                }
            }
        }

        if let Some(disp_node) = doc.get("display") {
            if let Some(children) = disp_node.children() {
                if let Some(b) = children
                    .get("night-light")
                    .and_then(|n| n.entries().first())
                    .and_then(|e| e.value().as_bool())
                {
                    cfg.night_light_enabled = b;
                }
                if let Some(t) = children
                    .get("night-light-temp")
                    .and_then(|n| n.entries().first())
                    .and_then(|e| e.value().as_i64())
                {
                    cfg.night_light_temp_k = t.clamp(2500, 6500) as u32;
                }
                if let Some(v) = children
                    .get("vrr")
                    .and_then(|n| n.entries().first())
                    .and_then(|e| e.value().as_string())
                {
                    cfg.vrr = match v.to_ascii_lowercase().as_str() {
                        "always" | "on" => VrrMode::Always,
                        "on-demand" | "ondemand" | "auto" => VrrMode::OnDemand,
                        _ => VrrMode::Off,
                    };
                }
            }
        }

        if let Some(outputs_node) = doc.get("outputs") {
            if let Some(children) = outputs_node.children() {
                for node in children.nodes() {
                    if node.name().value() != "output" {
                        continue;
                    }
                    let Some(name) = node.entries().first().and_then(|e| e.value().as_string())
                    else {
                        continue;
                    };
                    if let Some(out_children) = node.children() {
                        let base = cfg.outputs.get(name).cloned().unwrap_or_default();
                        let ocfg = parse_output_config_children(out_children, name, base)?;
                        if let Some(scale) = ocfg.scale {
                            cfg.output_scales.insert(name.to_string(), scale);
                        }
                        if ocfg != OutputConfig::default() {
                            cfg.outputs.insert(name.to_string(), ocfg);
                        }
                    }
                }
            }
        }

        for node in doc.nodes() {
            if node.name().value() != "output-profile" {
                continue;
            }
            let Some(profile_key) = node
                .entries()
                .first()
                .and_then(|e| e.value().as_string())
                .map(str::trim)
                .filter(|s| !s.is_empty())
            else {
                continue;
            };
            let Some(children) = node.children() else {
                continue;
            };
            let mut prof_map = cfg.output_profiles.remove(profile_key).unwrap_or_default();
            for out_node in children.nodes() {
                if out_node.name().value() != "output" {
                    continue;
                }
                let Some(name) = out_node
                    .entries()
                    .first()
                    .and_then(|e| e.value().as_string())
                else {
                    continue;
                };
                if let Some(out_children) = out_node.children() {
                    let base = prof_map.get(name).cloned().unwrap_or_default();
                    let ocfg = parse_output_config_children(out_children, name, base)?;
                    if ocfg != OutputConfig::default() {
                        prof_map.insert(name.to_string(), ocfg);
                    }
                }
            }
            if !prof_map.is_empty() {
                cfg.output_profiles
                    .insert(profile_key.to_string(), prof_map);
            }
        }

        if let Some(kb_node) = doc.get("keybinds") {
            if let Some(children) = kb_node.children() {
                for node in children.nodes() {
                    let kind = node.name().value();
                    if kind != "bind" && kind != "unbind" {
                        continue;
                    }
                    let combo = node
                        .entries()
                        .first()
                        .and_then(|e| e.value().as_string())
                        .ok_or_else(|| {
                            ConfigError::Invalid(format!("{kind} requires key combo string"))
                        })?;
                    let (mods, key) = parse_combo(combo)?;
                    cfg.keybinds.retain(|b| !b.same_combo(mods, &key));
                    if kind == "unbind" {
                        continue;
                    }
                    let action_node =
                        node.children()
                            .and_then(|c| c.nodes().first())
                            .ok_or_else(|| {
                                ConfigError::Invalid(format!(
                                    "bind \"{combo}\" missing action block"
                                ))
                            })?;
                    let action = parse_action(action_node)?;
                    cfg.keybinds.push(Keybind { mods, key, action });
                }
            }
        }

        Ok(cfg)
    }

    /// The whole config as KDL, as a layer over the built-in defaults.
    pub fn to_kdl_string(&self) -> String {
        self.to_kdl_string_over(&Self::default())
    }

    /// Only the settings that differ from `base` (the built-in defaults plus
    /// the system config), so the user's file does not freeze defaults: when
    /// a later VEXEL release changes a default, users who never touched it
    /// get the new one. `from_kdl_str_over(out, base)` gives `self` back.
    pub fn to_kdl_string_over(&self, base: &Self) -> String {
        let mut out = String::new();
        out.push_str("// VEXEL DE — Benutzer-Konfiguration (~/.config/vexel/vexel.kdl)\n");
        out.push_str(
            "// Enthält nur Abweichungen von den Standardwerten (und /etc/vexel/vexel.kdl).\n",
        );
        out.push_str(
            "// Generiert / bearbeitet via vexel-settings. Live-Reload mit Super+Shift+R.\n\n",
        );

        let mut top = String::new();
        if self.theme != base.theme {
            top.push_str(&format!("theme \"{}\"\n", escape_kdl_str(&self.theme)));
        }
        if self.color_scheme != base.color_scheme {
            top.push_str(&format!(
                "color-scheme \"{}\"\n",
                self.color_scheme.as_str()
            ));
        }
        if self.cursor_theme != base.cursor_theme {
            let v = self
                .cursor_theme
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or("auto");
            top.push_str(&format!("cursor-theme \"{}\"\n", escape_kdl_str(v)));
        }
        if self.locale != base.locale {
            let v = self
                .locale
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or("auto");
            top.push_str(&format!("locale \"{}\"\n", escape_kdl_str(v)));
        }
        if self.wallpaper != base.wallpaper {
            let v = self.wallpaper.as_deref().map(str::trim).unwrap_or("");
            top.push_str(&format!("wallpaper \"{}\"\n", escape_kdl_str(v)));
        }
        if !top.is_empty() {
            out.push_str(&top);
            out.push('\n');
        }

        let mut ui = String::new();
        if self.ui_scale != base.ui_scale {
            match self.ui_scale.filter(|s| s.is_finite()) {
                Some(scale) => ui.push_str(&format!("    scale {:.2}\n", scale.clamp(0.5, 3.0))),
                None => ui.push_str("    scale \"auto\"\n"),
            }
        }
        if self.desktops != base.desktops {
            ui.push_str(&format!("    desktops {}\n", self.desktops.clamp(1, 9)));
        }
        if self.focus_follows_mouse != base.focus_follows_mouse {
            ui.push_str(&format!(
                "    focus-follows-mouse {}\n",
                self.focus_follows_mouse
            ));
        }
        push_block(&mut out, "ui", &ui);

        if self.window_rules != base.window_rules {
            out.push_str("window-rules {\n");
            for r in &self.window_rules {
                out.push_str("    rule");
                if let Some(ref a) = r.app_id {
                    out.push_str(&format!(" app-id=\"{}\"", escape_kdl_str(a)));
                }
                if let Some(ref t) = r.title {
                    out.push_str(&format!(" title=\"{}\"", escape_kdl_str(t)));
                }
                if let Some(v) = r.floating {
                    out.push_str(&format!(" floating={v}"));
                }
                if let Some(v) = r.center {
                    out.push_str(&format!(" center={v}"));
                }
                if let Some(v) = r.desktop {
                    out.push_str(&format!(" desktop={}", v.clamp(1, 9)));
                }
                if let Some(v) = r.sticky {
                    out.push_str(&format!(" sticky={v}"));
                }
                if let Some(z) = r.snap {
                    out.push_str(&format!(" snap=\"{}\"", snap_zone_name(z)));
                }
                if let Some(w) = r.width {
                    out.push_str(&format!(" width={w}"));
                }
                if let Some(h) = r.height {
                    out.push_str(&format!(" height={h}"));
                }
                if let Some(v) = r.ssd {
                    out.push_str(&format!(" ssd={v}"));
                }
                out.push('\n');
            }
            out.push_str("}\n\n");
        }

        let (tb, btb) = (&self.taskbar, &base.taskbar);
        let mut taskbar = String::new();
        if tb.show_telemetry != btb.show_telemetry {
            taskbar.push_str(&format!("    show-telemetry {}\n", tb.show_telemetry));
        }
        if tb.show_desktops != btb.show_desktops {
            taskbar.push_str(&format!("    show-desktops {}\n", tb.show_desktops));
        }
        if tb.show_keyboard_layout != btb.show_keyboard_layout {
            taskbar.push_str(&format!(
                "    show-keyboard-layout \"{}\"\n",
                tb.show_keyboard_layout.as_str()
            ));
        }
        if tb.show_search != btb.show_search {
            taskbar.push_str(&format!("    show-search {}\n", tb.show_search));
        }
        if tb.show_date != btb.show_date {
            taskbar.push_str(&format!("    show-date {}\n", tb.show_date));
        }
        if tb.show_desktop_sliver != btb.show_desktop_sliver {
            taskbar.push_str(&format!(
                "    show-desktop-sliver {}\n",
                tb.show_desktop_sliver
            ));
        }
        push_block(&mut out, "taskbar", &taskbar);

        let (up, bup) = (&self.updates, &base.updates);
        let mut updates = String::new();
        if up.enabled != bup.enabled {
            updates.push_str(&format!("    enabled {}\n", up.enabled));
        }
        if up.interval_hours != bup.interval_hours {
            updates.push_str(&format!(
                "    interval-hours {}\n",
                up.interval_hours.clamp(1, 720)
            ));
        }
        if up.check_system != bup.check_system {
            updates.push_str(&format!("    check-system {}\n", up.check_system));
        }
        if up.check_profile != bup.check_profile {
            updates.push_str(&format!("    check-profile {}\n", up.check_profile));
        }
        push_block(&mut out, "updates", &updates);

        if self.pinned_apps != base.pinned_apps {
            out.push_str("pinned {\n");
            for app in &self.pinned_apps {
                out.push_str(&format!("    app \"{}\"\n", escape_kdl_str(app)));
            }
            out.push_str("}\n\n");
        }

        if self.autostart != base.autostart {
            out.push_str("autostart {\n");
            for cmd in &self.autostart {
                if !cmd.trim().is_empty() {
                    out.push_str(&format!("    spawn \"{}\"\n", escape_kdl_str(cmd.trim())));
                }
            }
            out.push_str("}\n\n");
        }

        let mut idle = String::new();
        if self.idle_lock_secs != base.idle_lock_secs {
            idle.push_str(&format!(
                "    lock-seconds {}\n",
                self.idle_lock_secs.unwrap_or(0)
            ));
        }
        if self.idle_suspend_secs != base.idle_suspend_secs {
            idle.push_str(&format!(
                "    suspend-seconds {}\n",
                self.idle_suspend_secs.unwrap_or(0)
            ));
        }
        push_block(&mut out, "idle", &idle);

        let (kb, bkb) = (&self.input.keyboard, &base.input.keyboard);
        let mut keyboard = String::new();
        if kb.model != bkb.model {
            keyboard.push_str(&format!(
                "        model \"{}\"\n",
                escape_kdl_str(&kb.model)
            ));
        }
        if kb.layout != bkb.layout {
            keyboard.push_str(&format!(
                "        layout \"{}\"\n",
                escape_kdl_str(&kb.layout)
            ));
        }
        if kb.variant != bkb.variant {
            keyboard.push_str(&format!(
                "        variant \"{}\"\n",
                escape_kdl_str(&kb.variant)
            ));
        }
        if kb.options != bkb.options {
            keyboard.push_str(&format!(
                "        options \"{}\"\n",
                escape_kdl_str(&kb.options)
            ));
        }
        if kb.repeat_delay != bkb.repeat_delay {
            keyboard.push_str(&format!(
                "        repeat-delay {}\n",
                kb.repeat_delay.clamp(100, 1000)
            ));
        }
        if kb.repeat_rate != bkb.repeat_rate {
            keyboard.push_str(&format!(
                "        repeat-rate {}\n",
                kb.repeat_rate.clamp(5, 100)
            ));
        }
        let (ptr, bptr) = (&self.input.pointer, &base.input.pointer);
        let mut pointer = String::new();
        if ptr.tap_to_click != bptr.tap_to_click {
            pointer.push_str(&format!("        tap-to-click {}\n", ptr.tap_to_click));
        }
        if ptr.natural_scroll != bptr.natural_scroll {
            pointer.push_str(&format!("        natural-scroll {}\n", ptr.natural_scroll));
        }
        if ptr.mouse_natural_scroll != bptr.mouse_natural_scroll {
            pointer.push_str(&format!(
                "        mouse-natural-scroll {}\n",
                ptr.mouse_natural_scroll
            ));
        }
        if ptr.disable_while_typing != bptr.disable_while_typing {
            pointer.push_str(&format!(
                "        disable-while-typing {}\n",
                ptr.disable_while_typing
            ));
        }
        if ptr.accel_speed != bptr.accel_speed {
            pointer.push_str(&format!(
                "        accel-speed {:.2}\n",
                ptr.accel_speed.clamp(-1.0, 1.0)
            ));
        }
        if ptr.flat_accel != bptr.flat_accel {
            pointer.push_str(&format!("        flat-accel {}\n", ptr.flat_accel));
        }
        if !keyboard.is_empty() || !pointer.is_empty() {
            out.push_str("input {\n");
            for (name, body) in [("keyboard", &keyboard), ("pointer", &pointer)] {
                if !body.is_empty() {
                    out.push_str(&format!("    {name} {{\n{body}    }}\n"));
                }
            }
            out.push_str("}\n\n");
        }

        let (f, bf) = (&self.fonts, &base.fonts);
        let mut fonts = String::new();
        if f.ui_font != bf.ui_font {
            fonts.push_str(&format!(
                "    ui \"{}\"\n",
                escape_kdl_str(f.ui_font.as_deref().unwrap_or("").trim())
            ));
        }
        if f.mono_font != bf.mono_font {
            fonts.push_str(&format!(
                "    mono \"{}\"\n",
                escape_kdl_str(f.mono_font.as_deref().unwrap_or("").trim())
            ));
        }
        // Sizes have no "unset" spelling; an unset size over a set one keeps the lower layer's.
        if let Some(sz) = f.ui_size.filter(|_| f.ui_size != bf.ui_size) {
            fonts.push_str(&format!("    ui-size {:.1}\n", sz.clamp(9.0, 22.0)));
        }
        if let Some(sz) = f.mono_size.filter(|_| f.mono_size != bf.mono_size) {
            fonts.push_str(&format!("    mono-size {:.1}\n", sz.clamp(8.0, 24.0)));
        }
        push_block(&mut out, "fonts", &fonts);

        let (t, bt) = (&self.terminal, &base.terminal);
        let mut term = String::new();
        if t.theme != bt.theme {
            term.push_str(&format!(
                "    theme \"{}\"\n",
                escape_kdl_str(t.theme.as_deref().unwrap_or("system").trim())
            ));
        }
        if t.font_family != bt.font_family {
            term.push_str(&format!(
                "    font \"{}\"\n",
                escape_kdl_str(t.font_family.as_deref().unwrap_or("system").trim())
            ));
        }
        if t.font_size != bt.font_size {
            term.push_str(&format!(
                "    font-size {:.1}\n",
                t.font_size.clamp(8.0, 24.0)
            ));
        }
        if t.line_height != bt.line_height {
            term.push_str(&format!(
                "    line-height {:.2}\n",
                t.line_height.clamp(0.85, 1.60)
            ));
        }
        if t.padding != bt.padding {
            term.push_str(&format!("    padding {}\n", t.padding.clamp(0, 32)));
        }
        if t.cursor_style != bt.cursor_style {
            term.push_str(&format!(
                "    cursor-style \"{}\"\n",
                t.cursor_style.as_str()
            ));
        }
        if t.opacity != bt.opacity {
            term.push_str(&format!("    opacity {:.2}\n", t.opacity.clamp(0.50, 1.00)));
        }
        if t.bold_is_bright != bt.bold_is_bright {
            term.push_str(&format!("    bold-is-bright {}\n", t.bold_is_bright));
        }
        push_block(&mut out, "terminal", &term);

        let mut display = String::new();
        if self.night_light_enabled != base.night_light_enabled {
            display.push_str(&format!("    night-light {}\n", self.night_light_enabled));
        }
        if self.night_light_temp_k != base.night_light_temp_k {
            display.push_str(&format!(
                "    night-light-temp {}\n",
                self.night_light_temp_k.clamp(2500, 6500)
            ));
        }
        if self.vrr != base.vrr {
            let vrr_s = match self.vrr {
                VrrMode::Off => "off",
                VrrMode::OnDemand => "on-demand",
                VrrMode::Always => "always",
            };
            display.push_str(&format!("    vrr \"{vrr_s}\"\n"));
        }
        push_block(&mut out, "display", &display);

        let merged = |cfg: &Self| {
            let mut m: HashMap<String, OutputConfig> = cfg.outputs.clone();
            for (name, &scale) in &cfg.output_scales {
                m.entry(name.clone()).or_default().scale = Some(scale);
            }
            m.retain(|_, v| v != &OutputConfig::default());
            m
        };
        let (outputs, base_outputs) = (merged(self), merged(base));
        let mut entries: Vec<(&String, &OutputConfig)> = outputs
            .iter()
            .filter(|(name, o)| base_outputs.get(*name) != Some(*o))
            .collect();
        if !entries.is_empty() {
            entries.sort_by(|a, b| a.0.cmp(b.0));
            out.push_str("outputs {\n");
            for (name, ocfg) in entries {
                if let Some(line) = format_output_entry_kdl(name, ocfg) {
                    out.push_str(&line);
                }
            }
            out.push_str("}\n\n");
        }

        let mut prof_keys: Vec<&String> = self
            .output_profiles
            .iter()
            .filter(|(k, v)| base.output_profiles.get(*k) != Some(*v))
            .map(|(k, _)| k)
            .collect();
        prof_keys.sort();
        for pkey in prof_keys {
            let Some(pmap) = self.output_profiles.get(pkey) else {
                continue;
            };
            let mut entries: Vec<(&String, &OutputConfig)> = pmap
                .iter()
                .filter(|(_, v)| *v != &OutputConfig::default())
                .collect();
            if entries.is_empty() {
                continue;
            }
            entries.sort_by(|a, b| a.0.cmp(b.0));
            out.push_str(&format!("output-profile \"{}\" {{\n", escape_kdl_str(pkey)));
            for (name, ocfg) in entries {
                if let Some(line) = format_output_entry_kdl(name, ocfg) {
                    out.push_str(&line);
                }
            }
            out.push_str("}\n\n");
        }

        let mut binds = String::new();
        for b in &base.keybinds {
            if !self.keybinds.iter().any(|s| s.same_combo(b.mods, &b.key)) {
                binds.push_str(&format!(
                    "    unbind \"{}\"\n",
                    escape_kdl_str(&b.combo_string())
                ));
            }
        }
        for bind in &self.keybinds {
            let unchanged = base
                .keybinds
                .iter()
                .any(|b| b.same_combo(bind.mods, &bind.key) && b.action == bind.action);
            if !unchanged {
                let combo = escape_kdl_str(&bind.combo_string());
                let act = format_action_kdl(&bind.action);
                binds.push_str(&format!("    bind \"{combo}\" {{ {act}; }}\n"));
            }
        }
        push_block(&mut out, "keybinds", &binds);
        while out.ends_with("\n\n") {
            out.pop();
        }
        out
    }

    pub fn apply_to_theme(&self, theme: &mut Theme) {
        if let Some(scale) = self.ui_scale {
            theme.typography.ui_scale = scale.clamp(0.5, 3.0);
        }
        if let Some(ref ui) = self.fonts.ui_font {
            if !ui.trim().is_empty() {
                theme.typography.ui_font = ui.trim().to_string();
            }
        }
        if let Some(ref mono) = self.fonts.mono_font {
            if !mono.trim().is_empty() {
                theme.typography.mono_font = mono.trim().to_string();
            }
        }
        if let Some(sz) = self.fonts.ui_size {
            theme.typography.base_size = sz.clamp(9.0, 22.0);
        }
        if let Some(sz) = self.fonts.mono_size {
            theme.typography.mono_size = sz.clamp(8.0, 24.0);
        }
    }

    pub fn save_to_file(&self, path: impl AsRef<Path>) -> Result<(), ConfigError> {
        self.save_to_file_over(path, &Self::default())
    }

    /// Writes only what differs from `base` (see [`Self::to_kdl_string_over`]).
    pub fn save_to_file_over(
        &self,
        path: impl AsRef<Path>,
        base: &Self,
    ) -> Result<(), ConfigError> {
        let path = path.as_ref();
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        let content = self.to_kdl_string_over(base);
        // Atomic write via PID-scoped temp file in same directory
        let file_name = path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("vexel.kdl");
        let tmp = path.with_file_name(format!(".{file_name}.{}.tmp", std::process::id()));
        fs::write(&tmp, content)?;
        fs::rename(&tmp, path)?;
        Ok(())
    }
}

fn escape_kdl_str(s: &str) -> String {
    s.replace('\\', "\\\\")
        .replace('"', "\\\"")
        .replace('\n', "\\n")
        .replace('\r', "\\r")
        .replace('\t', "\\t")
}

fn snap_zone_name(zone: SnapZone) -> &'static str {
    match zone {
        SnapZone::Left => "left",
        SnapZone::Right => "right",
        SnapZone::Maximize => "maximize",
        SnapZone::TopLeft => "top-left",
        SnapZone::TopRight => "top-right",
        SnapZone::BottomLeft => "bottom-left",
        SnapZone::BottomRight => "bottom-right",
    }
}

fn parse_snap_zone(zone_str: &str) -> Result<SnapZone, ConfigError> {
    match zone_str.to_ascii_lowercase().as_str() {
        "left" => Ok(SnapZone::Left),
        "right" => Ok(SnapZone::Right),
        "max" | "maximize" => Ok(SnapZone::Maximize),
        "top-left" | "tl" => Ok(SnapZone::TopLeft),
        "top-right" | "tr" => Ok(SnapZone::TopRight),
        "bottom-left" | "bl" => Ok(SnapZone::BottomLeft),
        "bottom-right" | "br" => Ok(SnapZone::BottomRight),
        other => Err(ConfigError::Invalid(format!(
            "unknown snap zone \"{other}\""
        ))),
    }
}

/// Appends `name { body }` unless `body` is empty.
fn push_block(out: &mut String, name: &str, body: &str) {
    if !body.is_empty() {
        out.push_str(&format!("{name} {{\n{body}}}\n\n"));
    }
}

fn format_action_kdl(action: &BindAction) -> String {
    match action {
        BindAction::Spawn(cmd) => format!("spawn \"{}\"", escape_kdl_str(cmd)),
        BindAction::Snap(zone) => format!("snap \"{}\"", snap_zone_name(*zone)),
        BindAction::ToggleMaximize => "toggle-maximize".to_string(),
        BindAction::UnmaximizeOrMinimize => "minimize-or-unmaximize".to_string(),
        BindAction::MinimizeFocused => "minimize-focused".to_string(),
        BindAction::CloseFocused => "close-focused".to_string(),
        BindAction::ToggleLauncher => "toggle-launcher".to_string(),
        BindAction::ToggleStartMenu => "toggle-start-menu".to_string(),
        BindAction::ToggleEmoji => "toggle-emoji".to_string(),
        BindAction::SetTheme(t) => format!("theme \"{}\"", escape_kdl_str(t)),
        BindAction::SetScale(s) => format!("scale {:.2}", s.clamp(0.5, 3.0)),
        BindAction::SwitchDesktop(d) => format!("desktop {}", (*d).clamp(1, 9)),
        BindAction::MoveWindowToDesktop(d) => format!("move-to-desktop {}", (*d).clamp(1, 9)),
        BindAction::SwitchDesktopDelta(delta) => {
            if *delta >= 0 {
                "desktop-next".to_string()
            } else {
                "desktop-prev".to_string()
            }
        }
        BindAction::MoveWindowToDesktopDelta(delta) => {
            if *delta >= 0 {
                "move-to-desktop-next".to_string()
            } else {
                "move-to-desktop-prev".to_string()
            }
        }
        BindAction::MoveWindowToMonitor(delta) => {
            if *delta >= 0 {
                "move-to-monitor-next".to_string()
            } else {
                "move-to-monitor-prev".to_string()
            }
        }
        BindAction::ToggleSticky => "toggle-sticky".to_string(),
        BindAction::SwitchKeyboardLayout => "switch-layout".to_string(),
        BindAction::Reload => "reload".to_string(),
    }
}

fn parse_combo(combo: &str) -> Result<(Modifiers, String), ConfigError> {
    let mut mods = Modifiers::default();
    let mut key: Option<String> = None;

    let trimmed = combo.trim();
    // Preserve literal "+" key at the end (e.g. "Ctrl++" or "+")
    let (prefix, trailing_plus) = if trimmed == "+" {
        ("", true)
    } else if let Some(rest) = trimmed.strip_suffix("++") {
        (rest, true)
    } else {
        (trimmed, false)
    };

    for part in prefix.split('+').map(str::trim).filter(|s| !s.is_empty()) {
        match part.to_ascii_lowercase().as_str() {
            "super" | "mod4" | "logo" | "meta" => mods.super_key = true,
            "alt" | "mod1" => mods.alt = true,
            "ctrl" | "control" => mods.ctrl = true,
            "shift" => mods.shift = true,
            _ => key = Some(part.to_string()),
        }
    }
    if trailing_plus {
        key = Some("+".to_string());
    }

    let key =
        key.ok_or_else(|| ConfigError::Invalid(format!("missing key in bind \"{combo}\"")))?;
    Ok((mods, key))
}

fn parse_action(node: &kdl::KdlNode) -> Result<BindAction, ConfigError> {
    let arg_str = || {
        node.entries()
            .first()
            .and_then(|e| e.value().as_string())
            .map(str::to_string)
    };

    match node.name().value() {
        "spawn" => {
            let cmd = arg_str()
                .ok_or_else(|| ConfigError::Invalid("spawn requires command string".into()))?;
            Ok(BindAction::Spawn(cmd))
        }
        "snap" => {
            let zone_str =
                arg_str().ok_or_else(|| ConfigError::Invalid("snap requires zone".into()))?;
            Ok(BindAction::Snap(parse_snap_zone(&zone_str)?))
        }
        "toggle-maximize" => Ok(BindAction::ToggleMaximize),
        "minimize-or-unmaximize" | "unmaximize-or-minimize" => Ok(BindAction::UnmaximizeOrMinimize),
        "minimize-focused" | "minimize" => Ok(BindAction::MinimizeFocused),
        "toggle-launcher" => Ok(BindAction::ToggleLauncher),
        "toggle-start-menu" => Ok(BindAction::ToggleStartMenu),
        "toggle-emoji" => Ok(BindAction::ToggleEmoji),
        "close-focused" | "close" => Ok(BindAction::CloseFocused),
        "theme" => {
            let name = arg_str()
                .ok_or_else(|| ConfigError::Invalid("theme requires theme name".into()))?;
            Ok(BindAction::SetTheme(name))
        }
        "scale" => {
            let val = node
                .entries()
                .first()
                .map(|e| e.value())
                .and_then(|v| {
                    v.as_f64()
                        .map(|f| f as f32)
                        .or_else(|| v.as_i64().map(|i| i as f32))
                })
                .ok_or_else(|| ConfigError::Invalid("scale requires numeric factor".into()))?;
            if !val.is_finite() || !(0.5..=3.0).contains(&val) {
                return Err(ConfigError::Invalid(format!(
                    "bind scale {val} out of range 0.5..=3.0"
                )));
            }
            Ok(BindAction::SetScale(val))
        }
        "desktop" => {
            let d = node
                .entries()
                .first()
                .and_then(|e| e.value().as_i64())
                .ok_or_else(|| ConfigError::Invalid("desktop requires number 1..9".into()))?;
            Ok(BindAction::SwitchDesktop(d.clamp(1, 9) as u8))
        }
        "move-to-desktop" => {
            let d = node
                .entries()
                .first()
                .and_then(|e| e.value().as_i64())
                .ok_or_else(|| {
                    ConfigError::Invalid("move-to-desktop requires number 1..9".into())
                })?;
            Ok(BindAction::MoveWindowToDesktop(d.clamp(1, 9) as u8))
        }
        "desktop-next" => Ok(BindAction::SwitchDesktopDelta(1)),
        "desktop-prev" => Ok(BindAction::SwitchDesktopDelta(-1)),
        "move-to-desktop-next" => Ok(BindAction::MoveWindowToDesktopDelta(1)),
        "move-to-desktop-prev" => Ok(BindAction::MoveWindowToDesktopDelta(-1)),
        "move-to-monitor-next" => Ok(BindAction::MoveWindowToMonitor(1)),
        "move-to-monitor-prev" => Ok(BindAction::MoveWindowToMonitor(-1)),
        "toggle-sticky" => Ok(BindAction::ToggleSticky),
        "switch-layout" => Ok(BindAction::SwitchKeyboardLayout),
        "reload" => Ok(BindAction::Reload),
        other => Err(ConfigError::Invalid(format!(
            "unknown bind action \"{other}\""
        ))),
    }
}

/// Build a canonical profile key for a set of connected `(connector, model)` pairs,
/// e.g. `"DP-1@U2723QE+eDP-1@BOE"`. Used to auto-restore docked vs. undocked monitor layouts.
pub fn output_profile_key(outputs: &[(String, String)]) -> String {
    let mut parts: Vec<String> = outputs
        .iter()
        .map(|(name, model)| {
            let clean_model: String = model
                .trim()
                .chars()
                .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
                .collect();
            if clean_model.is_empty() || clean_model.eq_ignore_ascii_case("unknown") {
                name.trim().to_string()
            } else {
                format!("{}@{}", name.trim(), clean_model)
            }
        })
        .collect();
    parts.sort();
    parts.join("+")
}

/// Fallback profile key using only sorted connector names (e.g. `"DP-1+eDP-1"`).
pub fn output_profile_key_connectors(names: &[String]) -> String {
    let mut parts: Vec<String> = names.iter().map(|s| s.trim().to_string()).collect();
    parts.sort();
    parts.join("+")
}

fn parse_output_config_children(
    out_children: &kdl::KdlDocument,
    name: &str,
    mut ocfg: OutputConfig,
) -> Result<OutputConfig, ConfigError> {
    if let Some(scale_node) = out_children.get("scale") {
        if let Some(v) = scale_node.entries().first().map(|e| e.value()) {
            let scale = v
                .as_f64()
                .map(|f| f as f32)
                .or_else(|| v.as_i64().map(|i| i as f32))
                .ok_or_else(|| {
                    ConfigError::Invalid(format!("output \"{name}\" scale must be a number"))
                })?;
            if !(0.5..=3.0).contains(&scale) {
                return Err(ConfigError::Invalid(format!(
                    "output \"{name}\" scale {scale} out of range 0.5..=3.0"
                )));
            }
            ocfg.scale = Some(scale);
        }
    }
    if let Some(x_node) = out_children.get("x") {
        if let Some(v) = x_node.entries().first().and_then(|e| e.value().as_i64()) {
            ocfg.x = Some(v.clamp(-16384, 16384) as i32);
        }
    }
    if let Some(y_node) = out_children.get("y") {
        if let Some(v) = y_node.entries().first().and_then(|e| e.value().as_i64()) {
            ocfg.y = Some(v.clamp(-16384, 16384) as i32);
        }
    }
    if let Some(tr_node) = out_children.get("transform") {
        if let Some(v) = tr_node
            .entries()
            .first()
            .and_then(|e| e.value().as_string())
        {
            ocfg.transform = OutputTransform::from_kdl_str(v);
        }
    }
    if let Some(p_node) = out_children.get("primary") {
        if let Some(b) = p_node.entries().first().and_then(|e| e.value().as_bool()) {
            ocfg.primary = b;
        }
    }
    if let Some(m_node) = out_children.get("mode") {
        if let Some(v) = m_node.entries().first().and_then(|e| e.value().as_string()) {
            let trimmed = v.trim();
            if !trimmed.is_empty() {
                ocfg.mode = Some(trimmed.to_string());
            }
        }
    }
    Ok(ocfg)
}

fn format_output_entry_kdl(name: &str, ocfg: &OutputConfig) -> Option<String> {
    let mut parts = Vec::new();
    if let Some(scale) = ocfg.scale {
        parts.push(format!("scale {:.2}", scale.clamp(0.5, 3.0)));
    }
    if let Some(x) = ocfg.x {
        parts.push(format!("x {x}"));
    }
    if let Some(y) = ocfg.y {
        parts.push(format!("y {y}"));
    }
    if ocfg.transform != OutputTransform::Normal {
        parts.push(format!("transform \"{}\"", ocfg.transform.as_str()));
    }
    if ocfg.primary {
        parts.push("primary true".to_string());
    }
    if let Some(ref mode) = ocfg.mode {
        if !mode.trim().is_empty() {
            parts.push(format!("mode \"{}\"", escape_kdl_str(mode.trim())));
        }
    }
    if parts.is_empty() {
        None
    } else {
        Some(format!(
            "    output \"{}\" {{ {}; }}\n",
            escape_kdl_str(name),
            parts.join("; ")
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    #[test]
    fn load_default_vexel_kdl() {
        let path = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../config/vexel.kdl");
        let cfg = VexelConfig::from_file(&path).expect("failed to parse config/vexel.kdl");
        assert_eq!(cfg.theme, "catppuccin-frappe");
        assert_eq!(cfg.ui_scale, Some(1.25));
        assert_eq!(cfg.input.keyboard.model, "pc105");
        assert_eq!(cfg.input.keyboard.layout, "us");
        assert_eq!(cfg.input.keyboard.variant, "altgr-intl");
        assert_eq!(
            cfg.input.keyboard.options,
            "caps:escape,terminate:ctrl_alt_bksp"
        );
        assert!(cfg.keybinds.len() >= 8);
    }

    #[test]
    fn kdl_roundtrips_cleared_keyboard_variant_and_options() {
        let mut cfg = VexelConfig::default();
        cfg.input.keyboard.layout = "de".into();
        cfg.input.keyboard.variant.clear();
        cfg.input.keyboard.options.clear();
        let kdl = cfg.to_kdl_string();
        let parsed = VexelConfig::from_kdl_str(&kdl).expect("re-parse must succeed");
        assert_eq!(parsed.input.keyboard.layout, "de");
        assert_eq!(parsed.input.keyboard.variant, "");
        assert_eq!(parsed.input.keyboard.options, "");
    }

    #[test]
    fn kdl_serialization_roundtrips_cleanly() {
        let mut cfg = VexelConfig {
            theme: "catppuccin-mocha".to_string(),
            ui_scale: Some(1.5),
            wallpaper: Some("/home/ml/Pictures/catppuccin.png".to_string()),
            pinned_apps: vec!["vexel-term".into(), "firefox".into()],
            idle_lock_secs: Some(300),
            desktops: 6,
            focus_follows_mouse: true,
            ..Default::default()
        };
        cfg.output_scales.insert("HDMIA-1".to_string(), 1.75);
        cfg.output_scales.insert("DisplayPort-1".to_string(), 1.0);
        cfg.window_rules.push(WindowRule {
            app_id: Some("pavucontrol".into()),
            title: None,
            floating: Some(true),
            center: Some(true),
            desktop: Some(2),
            sticky: Some(false),
            snap: None,
            width: Some(820),
            height: Some(540),
            ssd: Some(true),
        });

        cfg.input.keyboard.layout = "de,us,fr".into();
        cfg.input.keyboard.variant = "nodeadkeys,,".into();
        cfg.input.keyboard.options = "caps:escape".into();
        cfg.input.keyboard.repeat_delay = 200;
        cfg.input.keyboard.repeat_rate = 35;
        cfg.input.pointer.tap_to_click = false;
        cfg.input.pointer.natural_scroll = true;
        cfg.input.pointer.accel_speed = 0.35;
        cfg.input.pointer.flat_accel = true;
        cfg.locale = Some("de".into());
        cfg.color_scheme = ColorSchemePreference::Dark;
        cfg.fonts.ui_font = Some("IBM Plex Sans".into());
        cfg.fonts.mono_font = Some("Fira Code".into());
        cfg.fonts.ui_size = Some(14.0);
        cfg.fonts.mono_size = Some(13.0);
        cfg.terminal.theme = Some("tokyo-night".into());
        cfg.terminal.font_family = Some("Hack".into());
        cfg.terminal.font_size = 13.5;
        cfg.terminal.line_height = 1.15;
        cfg.terminal.padding = 14;
        cfg.terminal.cursor_style = CursorStyle::Beam;
        cfg.terminal.opacity = 0.92;
        cfg.terminal.bold_is_bright = false;
        cfg.night_light_enabled = true;
        cfg.night_light_temp_k = 3600;
        cfg.vrr = VrrMode::OnDemand;
        cfg.taskbar.show_telemetry = true;
        cfg.taskbar.show_desktops = true;
        cfg.taskbar.show_keyboard_layout = KeyboardLayoutVisibility::Always;
        cfg.taskbar.show_search = false;
        cfg.taskbar.show_date = false;
        cfg.taskbar.show_desktop_sliver = false;
        cfg.updates.enabled = false;
        cfg.updates.interval_hours = 168;
        cfg.updates.check_system = true;
        cfg.updates.check_profile = false;

        let kdl = cfg.to_kdl_string();
        let parsed = VexelConfig::from_kdl_str(&kdl).expect("serialized KDL must re-parse");
        assert_eq!(parsed.theme, "catppuccin-mocha");
        assert_eq!(parsed.color_scheme, ColorSchemePreference::Dark);
        assert_eq!(parsed.locale.as_deref(), Some("de"));
        assert_eq!(parsed.fonts.ui_font.as_deref(), Some("IBM Plex Sans"));
        assert_eq!(parsed.fonts.mono_font.as_deref(), Some("Fira Code"));
        assert!((parsed.fonts.ui_size.unwrap() - 14.0).abs() < 0.01);
        assert!((parsed.fonts.mono_size.unwrap() - 13.0).abs() < 0.01);
        assert_eq!(parsed.terminal.theme.as_deref(), Some("tokyo-night"));
        assert_eq!(parsed.terminal.font_family.as_deref(), Some("Hack"));
        assert!((parsed.terminal.font_size - 13.5).abs() < 0.01);
        assert!((parsed.terminal.line_height - 1.15).abs() < 0.01);
        assert_eq!(parsed.terminal.padding, 14);
        assert_eq!(parsed.terminal.cursor_style, CursorStyle::Beam);
        assert!((parsed.terminal.opacity - 0.92).abs() < 0.01);
        assert!(!parsed.terminal.bold_is_bright);
        assert!((parsed.ui_scale.unwrap() - 1.5).abs() < 0.01);
        assert!((parsed.output_scales["HDMIA-1"] - 1.75).abs() < 0.01);
        assert!((parsed.output_scales["DisplayPort-1"] - 1.0).abs() < 0.01);
        assert_eq!(
            parsed.wallpaper.as_deref(),
            Some("/home/ml/Pictures/catppuccin.png")
        );
        assert_eq!(parsed.pinned_apps, vec!["vexel-term", "firefox"]);
        assert_eq!(parsed.idle_lock_secs, Some(300));
        assert_eq!(parsed.desktops, 6);
        assert!(parsed.focus_follows_mouse);
        assert_eq!(parsed.window_rules, cfg.window_rules);
        assert_eq!(parsed.input.keyboard, cfg.input.keyboard);
        assert!(!parsed.input.pointer.tap_to_click);
        assert!(parsed.input.pointer.natural_scroll);
        assert!(parsed.input.pointer.flat_accel);
        assert!((parsed.input.pointer.accel_speed - 0.35).abs() < 0.01);
        assert!(parsed.night_light_enabled);
        assert_eq!(parsed.night_light_temp_k, 3600);
        assert_eq!(parsed.vrr, VrrMode::OnDemand);
        assert_eq!(parsed.taskbar, cfg.taskbar);
        assert_eq!(parsed.updates, cfg.updates);
        assert!(parsed.window_rules[0].matches("org.pulseaudio.pavucontrol", "Volume"));
        assert!(!parsed.window_rules[0].matches("firefox", "Volume"));
        assert_eq!(parsed.keybinds.len(), cfg.keybinds.len());
    }

    #[test]
    fn default_keybinds_do_not_bind_theme_switching() {
        let cfg = VexelConfig::default();
        assert!(
            !cfg.keybinds
                .iter()
                .any(|kb| matches!(kb.action, BindAction::SetTheme(_))),
            "default keybinds should not include theme-switching hotkeys"
        );
    }

    #[test]
    fn output_profiles_round_trip_and_fingerprint_deterministically() {
        let key = output_profile_key(&[
            ("eDP-1".into(), "BOE 0x095F".into()),
            ("DP-1".into(), "DELL U2723QE".into()),
        ]);
        assert_eq!(key, "DP-1@DELLU2723QE+eDP-1@BOE0x095F");
        assert_eq!(
            output_profile_key_connectors(&["eDP-1".into(), "DP-1".into()]),
            "DP-1+eDP-1"
        );

        let mut cfg = VexelConfig::default();
        let mut docked = HashMap::new();
        docked.insert(
            "DP-1".into(),
            OutputConfig {
                scale: Some(1.5),
                x: Some(0),
                y: Some(0),
                transform: OutputTransform::Normal,
                primary: true,
                mode: Some("3840x2160@60".into()),
            },
        );
        docked.insert(
            "eDP-1".into(),
            OutputConfig {
                scale: Some(1.25),
                x: Some(2560),
                y: Some(360),
                transform: OutputTransform::Normal,
                primary: false,
                mode: None,
            },
        );
        cfg.output_profiles.insert(key.clone(), docked.clone());

        let kdl = cfg.to_kdl_string();
        assert!(kdl.contains(&format!("output-profile \"{key}\"")));
        let parsed = VexelConfig::from_kdl_str(&kdl).expect("roundtrip output-profile");
        assert_eq!(parsed.output_profiles.get(&key), Some(&docked));
    }
}

#[cfg(test)]
mod layering_tests {
    use super::*;

    fn bind_for<'a>(cfg: &'a VexelConfig, combo: &str) -> Option<&'a Keybind> {
        let (mods, key) = parse_combo(combo).unwrap();
        cfg.keybinds.iter().find(|b| b.same_combo(mods, &key))
    }

    #[test]
    fn defaults_serialize_to_nothing() {
        let out = VexelConfig::default().to_kdl_string();
        let body: Vec<&str> = out
            .lines()
            .filter(|l| !l.starts_with("//") && !l.trim().is_empty())
            .collect();
        assert!(body.is_empty(), "defaults wrote settings: {body:?}");
    }

    #[test]
    fn user_file_holds_only_changes_and_round_trips() {
        let base = VexelConfig::default();
        let mut cfg = base.clone();
        cfg.theme = "catppuccin-mocha".into();
        cfg.input.pointer.natural_scroll = !base.input.pointer.natural_scroll;
        let removed = cfg.keybinds.remove(0);
        let custom = Keybind {
            mods: Modifiers {
                super_key: true,
                alt: true,
                ..Default::default()
            },
            key: "T".into(),
            action: BindAction::Spawn("foot".into()),
        };
        cfg.keybinds.push(custom.clone());

        let out = cfg.to_kdl_string_over(&base);
        assert!(out.contains("theme \"catppuccin-mocha\""));
        assert!(out.contains("natural-scroll"));
        assert!(
            !out.contains("tap-to-click"),
            "unchanged pointer field written:\n{out}"
        );
        assert!(out.contains(&format!("unbind \"{}\"", removed.combo_string())));
        assert_eq!(
            out.matches("bind \"").count() - out.matches("unbind \"").count(),
            1,
            "{out}"
        );

        let back = VexelConfig::from_kdl_str_over(&out, &base).unwrap();
        assert_eq!(back.to_kdl_string_over(&base), out);
        assert!(bind_for(&back, &removed.combo_string()).is_none());
        assert_eq!(
            bind_for(&back, &custom.combo_string()).map(|b| &b.action),
            Some(&custom.action)
        );
    }

    #[test]
    fn legacy_full_bind_list_gains_new_defaults() {
        // An old Settings save: every bind of that release, a theme that no
        // longer exists, and no Super+Space.
        let legacy = r#"
theme "catppuccin-frappe"
keybinds {
    bind "Super+Return" { spawn "vexel-term"; }
    bind "Super+1" { theme "slate-carbon"; }
}
"#;
        let mut cfg = VexelConfig::from_kdl_str(legacy).unwrap();
        assert!(matches!(
            bind_for(&cfg, "Super+Space").map(|b| &b.action),
            Some(BindAction::ToggleLauncher)
        ));
        let dropped = cfg.retain_known_theme_binds(|id| id.starts_with("catppuccin-"));
        assert_eq!(dropped, vec!["Super+1".to_string()]);
        let out = cfg.to_kdl_string();
        assert!(
            !out.contains("slate-carbon") && !out.contains("Super+Space"),
            "{out}"
        );
    }

    #[test]
    fn user_layer_sits_on_system_layer() {
        let dir = std::env::temp_dir().join(format!("vexel-layers-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let (sys, user) = (dir.join("system.kdl"), dir.join("user.kdl"));
        fs::write(
            &sys,
            "theme \"catppuccin-mocha\"\nwallpaper \"/usr/share/bg.png\"\nui { desktops 6; }\n",
        )
        .unwrap();
        fs::write(&user, "wallpaper \"\"\n").unwrap();

        let layered = VexelConfig::load_layers(Some(&sys), Some(&user));
        assert_eq!(layered.system_error, None);
        assert_eq!(layered.config.theme, "catppuccin-mocha");
        assert_eq!(layered.config.desktops, 6);
        assert_eq!(
            layered.config.wallpaper, None,
            "user reset the system wallpaper"
        );
        assert_eq!(
            layered
                .config
                .to_kdl_string_over(&layered.base)
                .lines()
                .filter(|l| !l.starts_with("//") && !l.is_empty())
                .collect::<Vec<_>>(),
            vec!["wallpaper \"\""]
        );

        let missing_user = VexelConfig::load_layers(Some(&sys), Some(&dir.join("nope.kdl")));
        assert_eq!(missing_user.config.theme, "catppuccin-mocha");
        let _ = fs::remove_dir_all(&dir);
    }
}
