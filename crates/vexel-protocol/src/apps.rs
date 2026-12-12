use std::fs;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use kdl::KdlDocument;
use serde::{Deserialize, Serialize};

use crate::config::{ConfigError, CursorStyle, TerminalConfig};

/// Returns the base directory for per-app KDL configs (`~/.config/vexel/apps`).
pub fn app_config_dir() -> Option<PathBuf> {
    if let Ok(xdg) = std::env::var("XDG_CONFIG_HOME") {
        let trimmed = xdg.trim();
        if !trimmed.is_empty() {
            return Some(PathBuf::from(trimmed).join("vexel/apps"));
        }
    }
    let home = std::env::var("HOME").ok()?;
    Some(PathBuf::from(home).join(".config/vexel/apps"))
}

/// Returns the KDL config path for a specific VEXEL app (`~/.config/vexel/apps/<app>.kdl`).
pub fn app_config_path(app: &str) -> Option<PathBuf> {
    Some(app_config_dir()?.join(format!("{app}.kdl")))
}

/// Returns a compact display path (e.g. `~/.config/vexel/apps/term.kdl`) for settings UI subtitles.
pub fn app_config_display_path(app: &str) -> String {
    format!("~/.config/vexel/apps/{app}.kdl")
}

/// Returns the modification timestamp of `path`, if accessible.
pub fn file_mtime(path: &Path) -> Option<SystemTime> {
    fs::metadata(path).and_then(|m| m.modified()).ok()
}

/// Atomically writes a KDL file by writing a sibling temp file and renaming it into place.
fn atomic_write(path: &Path, content: &str) -> Result<(), ConfigError> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let file_name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("app.kdl");
    let tmp = path.with_file_name(format!(".{file_name}.tmp.{}", std::process::id()));
    fs::write(&tmp, content)?;
    fs::rename(&tmp, path)?;
    Ok(())
}

fn kdl_escape(s: &str) -> String {
    s.replace('\\', "\\\\").replace('"', "\\\"")
}

fn read_str<'a>(doc: &'a KdlDocument, key: &str) -> Option<&'a str> {
    doc.get(key)
        .and_then(|n| n.entries().first())
        .and_then(|e| e.value().as_string())
}

fn read_bool(doc: &KdlDocument, key: &str) -> Option<bool> {
    doc.get(key)
        .and_then(|n| n.entries().first())
        .and_then(|e| e.value().as_bool())
}

fn read_i64(doc: &KdlDocument, key: &str) -> Option<i64> {
    doc.get(key)
        .and_then(|n| n.entries().first())
        .and_then(|e| e.value().as_i64())
}

fn read_f32(doc: &KdlDocument, key: &str) -> Option<f32> {
    let val = doc.get(key)?.entries().first()?.value();
    val.as_f64()
        .map(|f| f as f32)
        .or_else(|| val.as_i64().map(|i| i as f32))
}

// ============================================================================
// vexel-term (`~/.config/vexel/apps/term.kdl`)
// ============================================================================

/// Which keyboard chord switches focus between split panes in `vexel-term`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum PaneFocusKeys {
    /// Both `Alt+Arrows` (when split; falls through to shell when single-pane) and `Ctrl+Shift+Arrows`.
    #[default]
    Both,
    /// `Alt+Arrows` only (when split; falls through to shell when single-pane).
    AltArrows,
    /// `Ctrl+Shift+Arrows` only (keeps `Alt+Arrows` strictly for shell / TUI apps).
    CtrlShiftArrows,
}

impl PaneFocusKeys {
    pub fn as_kdl_str(self) -> &'static str {
        match self {
            Self::Both => "both",
            Self::AltArrows => "alt-arrows",
            Self::CtrlShiftArrows => "ctrl-shift-arrows",
        }
    }

    pub fn from_kdl_str(s: &str) -> Self {
        match s.trim().to_ascii_lowercase().as_str() {
            "alt" | "alt-arrows" | "alt+arrows" => Self::AltArrows,
            "ctrl-shift" | "ctrl-shift-arrows" | "ctrl+shift+arrows" => Self::CtrlShiftArrows,
            _ => Self::Both,
        }
    }

    pub fn allows_alt_arrows(self) -> bool {
        matches!(self, Self::Both | Self::AltArrows)
    }

    pub fn allows_ctrl_shift_arrows(self) -> bool {
        matches!(self, Self::Both | Self::CtrlShiftArrows)
    }
}

/// Which keyboard chord resizes split panes in `vexel-term`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum PaneResizeKeys {
    #[default]
    CtrlAltArrows,
    AltShiftArrows,
}

impl PaneResizeKeys {
    pub fn as_kdl_str(self) -> &'static str {
        match self {
            Self::CtrlAltArrows => "ctrl-alt-arrows",
            Self::AltShiftArrows => "alt-shift-arrows",
        }
    }

    pub fn from_kdl_str(s: &str) -> Self {
        match s.trim().to_ascii_lowercase().as_str() {
            "alt-shift" | "alt-shift-arrows" | "alt+shift+arrows" => Self::AltShiftArrows,
            _ => Self::CtrlAltArrows,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TermAppConfig {
    /// Optional color preset override (`None` = inherit `vexel.kdl` / active system theme).
    pub theme: Option<String>,
    /// Optional font family override (`None` = inherit `vexel.kdl` / global mono font).
    pub font_family: Option<String>,
    /// Optional font size override in pt (`8.0..=24.0`).
    pub font_size: Option<f32>,
    /// Optional line height override (`0.85..=1.60`).
    pub line_height: Option<f32>,
    /// Optional pane padding in logical px (`0..=32`).
    pub padding: Option<i32>,
    /// Optional cursor shape override.
    pub cursor_style: Option<CursorStyle>,
    /// Optional background opacity override (`0.50..=1.00`).
    pub opacity: Option<f32>,
    /// Optional bold-is-bright override.
    pub bold_is_bright: Option<bool>,
    /// Maximum scrollback history lines per pane (`500..=50000`).
    pub scrollback_lines: usize,
    /// Prompt before closing a pane/tab/window with an active foreground process.
    pub confirm_close_busy: bool,
    /// Shortcut scheme for moving focus between split panes.
    pub pane_focus_keys: PaneFocusKeys,
    /// Shortcut scheme for resizing split panes.
    pub pane_resize_keys: PaneResizeKeys,
}

impl Default for TermAppConfig {
    fn default() -> Self {
        Self {
            theme: None,
            font_family: None,
            font_size: None,
            line_height: None,
            padding: None,
            cursor_style: None,
            opacity: None,
            bold_is_bright: None,
            scrollback_lines: 5000,
            confirm_close_busy: true,
            pane_focus_keys: PaneFocusKeys::Both,
            pane_resize_keys: PaneResizeKeys::CtrlAltArrows,
        }
    }
}

impl TermAppConfig {
    pub fn load() -> (Self, Option<SystemTime>) {
        if let Some(path) = app_config_path("term") {
            let mtime = file_mtime(&path);
            if let Ok(cfg) = Self::from_file(&path) {
                return (cfg, mtime);
            }
            return (Self::default(), mtime);
        }
        (Self::default(), None)
    }

    pub fn load_if_modified(last_mtime: Option<SystemTime>) -> Option<(Self, Option<SystemTime>)> {
        let path = app_config_path("term")?;
        let mtime = file_mtime(&path);
        if mtime == last_mtime {
            return None;
        }
        let cfg = Self::from_file(&path).unwrap_or_default();
        Some((cfg, mtime))
    }

    pub fn from_file(path: impl AsRef<Path>) -> Result<Self, ConfigError> {
        let raw = fs::read_to_string(path)?;
        Self::from_kdl_str(&raw)
    }

    pub fn from_kdl_str(raw: &str) -> Result<Self, ConfigError> {
        let doc: KdlDocument = raw.parse()?;
        let mut cfg = Self::default();
        if let Some(v) = read_str(&doc, "theme") {
            let t = v.trim();
            cfg.theme = if t.is_empty() || t.eq_ignore_ascii_case("system") {
                None
            } else {
                Some(t.to_string())
            };
        }
        if let Some(v) = read_str(&doc, "font") {
            let t = v.trim();
            cfg.font_family = if t.is_empty() || t.eq_ignore_ascii_case("system") {
                None
            } else {
                Some(t.to_string())
            };
        }
        if let Some(sz) = read_f32(&doc, "font-size") {
            cfg.font_size = Some(sz.clamp(8.0, 24.0));
        }
        if let Some(lh) = read_f32(&doc, "line-height") {
            cfg.line_height = Some(lh.clamp(0.85, 1.60));
        }
        if let Some(p) = read_i64(&doc, "padding") {
            cfg.padding = Some((p as i32).clamp(0, 32));
        }
        if let Some(cs) = read_str(&doc, "cursor-style") {
            let t = cs.trim();
            if !t.is_empty() && !t.eq_ignore_ascii_case("system") {
                cfg.cursor_style = Some(CursorStyle::from_kdl_str(t));
            }
        }
        if let Some(op) = read_f32(&doc, "opacity") {
            cfg.opacity = Some(op.clamp(0.50, 1.00));
        }
        if let Some(b) = read_bool(&doc, "bold-is-bright") {
            cfg.bold_is_bright = Some(b);
        }
        if let Some(sb) = read_i64(&doc, "scrollback-lines") {
            cfg.scrollback_lines = (sb.clamp(500, 50_000)) as usize;
        }
        if let Some(b) = read_bool(&doc, "confirm-close-busy") {
            cfg.confirm_close_busy = b;
        }
        if let Some(s) = read_str(&doc, "pane-focus-keys") {
            cfg.pane_focus_keys = PaneFocusKeys::from_kdl_str(s);
        }
        if let Some(s) = read_str(&doc, "pane-resize-keys") {
            cfg.pane_resize_keys = PaneResizeKeys::from_kdl_str(s);
        }
        Ok(cfg)
    }

    pub fn to_kdl_string(&self) -> String {
        let mut out = String::from("// VEXEL Terminal — App-Einstellungen (~/.config/vexel/apps/term.kdl)\n\n");
        if let Some(ref theme) = self.theme {
            out.push_str(&format!("theme \"{}\"\n", kdl_escape(theme)));
        }
        if let Some(ref font) = self.font_family {
            out.push_str(&format!("font \"{}\"\n", kdl_escape(font)));
        }
        if let Some(sz) = self.font_size {
            out.push_str(&format!("font-size {:.1}\n", sz.clamp(8.0, 24.0)));
        }
        if let Some(lh) = self.line_height {
            out.push_str(&format!("line-height {:.2}\n", lh.clamp(0.85, 1.60)));
        }
        if let Some(p) = self.padding {
            out.push_str(&format!("padding {}\n", p.clamp(0, 32)));
        }
        if let Some(cs) = self.cursor_style {
            out.push_str(&format!("cursor-style \"{}\"\n", cs.as_str()));
        }
        if let Some(op) = self.opacity {
            out.push_str(&format!("opacity {:.2}\n", op.clamp(0.50, 1.00)));
        }
        if let Some(b) = self.bold_is_bright {
            out.push_str(&format!("bold-is-bright {}\n", if b { "true" } else { "false" }));
        }
        out.push_str(&format!(
            "scrollback-lines {}\n",
            self.scrollback_lines.clamp(500, 50_000)
        ));
        out.push_str(&format!(
            "confirm-close-busy {}\n",
            if self.confirm_close_busy { "true" } else { "false" }
        ));
        out.push_str(&format!(
            "pane-focus-keys \"{}\"\n",
            self.pane_focus_keys.as_kdl_str()
        ));
        out.push_str(&format!(
            "pane-resize-keys \"{}\"\n",
            self.pane_resize_keys.as_kdl_str()
        ));
        out
    }

    pub fn save(&self) -> Result<Option<SystemTime>, ConfigError> {
        let Some(path) = app_config_path("term") else {
            return Err(ConfigError::Invalid("HOME / XDG_CONFIG_HOME not set".into()));
        };
        self.save_to_file(&path)?;
        Ok(file_mtime(&path))
    }

    pub fn save_to_file(&self, path: impl AsRef<Path>) -> Result<(), ConfigError> {
        atomic_write(path.as_ref(), &self.to_kdl_string())
    }

    /// Merges per-app overrides on top of the global `vexel.kdl` `terminal { ... }` section.
    pub fn resolve_terminal_config(&self, base: &TerminalConfig) -> TerminalConfig {
        TerminalConfig {
            theme: self.theme.clone().or_else(|| base.theme.clone()),
            font_family: self.font_family.clone().or_else(|| base.font_family.clone()),
            font_size: self.font_size.unwrap_or(base.font_size).clamp(8.0, 24.0),
            line_height: self.line_height.unwrap_or(base.line_height).clamp(0.85, 1.60),
            padding: self.padding.unwrap_or(base.padding).clamp(0, 32),
            cursor_style: self.cursor_style.unwrap_or(base.cursor_style),
            opacity: self.opacity.unwrap_or(base.opacity).clamp(0.50, 1.00),
            bold_is_bright: self.bold_is_bright.unwrap_or(base.bold_is_bright),
        }
    }
}

// ============================================================================
// vexel-edit (`~/.config/vexel/apps/edit.kdl`)
// ============================================================================

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EditAppConfig {
    /// Code editor font size in pt (`8.0..=26.0`).
    pub font_size: f32,
    /// Number of spaces inserted by Tab (`2`, `4`, `8`).
    pub tab_width: usize,
    /// `true` = Standard (CUA) editing mode, `false` = Vim modal mode.
    pub cua_mode: bool,
    /// Show line numbers in the left gutter.
    pub show_numbers: bool,
    /// Use relative line numbers (when `show_numbers` is enabled).
    pub relative_numbers: bool,
    /// Open project file tree sidebar on startup.
    pub sidebar_open: bool,
    /// Strip trailing spaces/tabs from lines on save.
    pub trim_trailing_whitespace: bool,
}

impl Default for EditAppConfig {
    fn default() -> Self {
        Self {
            font_size: 12.5,
            tab_width: 4,
            cua_mode: false,
            show_numbers: true,
            relative_numbers: false,
            sidebar_open: false,
            trim_trailing_whitespace: false,
        }
    }
}

impl EditAppConfig {
    pub fn load() -> Self {
        app_config_path("edit")
            .and_then(|p| Self::from_file(p).ok())
            .unwrap_or_default()
    }

    pub fn from_file(path: impl AsRef<Path>) -> Result<Self, ConfigError> {
        Self::from_kdl_str(&fs::read_to_string(path)?)
    }

    pub fn from_kdl_str(raw: &str) -> Result<Self, ConfigError> {
        let doc: KdlDocument = raw.parse()?;
        let mut cfg = Self::default();
        if let Some(sz) = read_f32(&doc, "font-size") {
            cfg.font_size = sz.clamp(8.0, 26.0);
        }
        if let Some(tw) = read_i64(&doc, "tab-width") {
            cfg.tab_width = (tw.clamp(1, 8)) as usize;
        }
        if let Some(b) = read_bool(&doc, "cua-mode") {
            cfg.cua_mode = b;
        }
        if let Some(b) = read_bool(&doc, "show-numbers") {
            cfg.show_numbers = b;
        }
        if let Some(b) = read_bool(&doc, "relative-numbers") {
            cfg.relative_numbers = b;
        }
        if let Some(b) = read_bool(&doc, "sidebar-open") {
            cfg.sidebar_open = b;
        }
        if let Some(b) = read_bool(&doc, "trim-trailing-whitespace") {
            cfg.trim_trailing_whitespace = b;
        }
        Ok(cfg)
    }

    pub fn to_kdl_string(&self) -> String {
        format!(
            "// VEXEL Edit — App-Einstellungen (~/.config/vexel/apps/edit.kdl)\n\n\
font-size {:.1}\n\
tab-width {}\n\
cua-mode {}\n\
show-numbers {}\n\
relative-numbers {}\n\
sidebar-open {}\n\
trim-trailing-whitespace {}\n",
            self.font_size.clamp(8.0, 26.0),
            self.tab_width.clamp(1, 8),
            self.cua_mode,
            self.show_numbers,
            self.relative_numbers,
            self.sidebar_open,
            self.trim_trailing_whitespace,
        )
    }

    pub fn save(&self) -> Result<(), ConfigError> {
        let Some(path) = app_config_path("edit") else {
            return Err(ConfigError::Invalid("HOME / XDG_CONFIG_HOME not set".into()));
        };
        atomic_write(&path, &self.to_kdl_string())
    }
}

// ============================================================================
// vexel-files (`~/.config/vexel/apps/files.kdl`)
// ============================================================================

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FilesAppConfig {
    /// Show dotfiles (hidden files).
    pub show_hidden: bool,
    /// `"list"` or `"icons"`.
    pub view_mode: String,
    /// `"name"`, `"size"`, `"modified"`, or `"kind"`.
    pub sort_col: String,
    /// `true` = ascending, `false` = descending.
    pub sort_asc: bool,
    /// Ask confirmation before permanent deletion (`Shift+Delete`).
    pub confirm_delete: bool,
}

impl Default for FilesAppConfig {
    fn default() -> Self {
        Self {
            show_hidden: false,
            view_mode: "list".to_string(),
            sort_col: "name".to_string(),
            sort_asc: true,
            confirm_delete: true,
        }
    }
}

impl FilesAppConfig {
    pub fn load() -> Self {
        app_config_path("files")
            .and_then(|p| Self::from_file(p).ok())
            .unwrap_or_default()
    }

    pub fn from_file(path: impl AsRef<Path>) -> Result<Self, ConfigError> {
        Self::from_kdl_str(&fs::read_to_string(path)?)
    }

    pub fn from_kdl_str(raw: &str) -> Result<Self, ConfigError> {
        let doc: KdlDocument = raw.parse()?;
        let mut cfg = Self::default();
        if let Some(b) = read_bool(&doc, "show-hidden") {
            cfg.show_hidden = b;
        }
        if let Some(s) = read_str(&doc, "view-mode") {
            cfg.view_mode = match s.trim().to_ascii_lowercase().as_str() {
                "icons" | "grid" => "icons".to_string(),
                _ => "list".to_string(),
            };
        }
        if let Some(s) = read_str(&doc, "sort-col") {
            cfg.sort_col = match s.trim().to_ascii_lowercase().as_str() {
                "size" => "size".to_string(),
                "modified" | "date" => "modified".to_string(),
                "kind" | "type" => "kind".to_string(),
                _ => "name".to_string(),
            };
        }
        if let Some(b) = read_bool(&doc, "sort-asc") {
            cfg.sort_asc = b;
        }
        if let Some(b) = read_bool(&doc, "confirm-delete") {
            cfg.confirm_delete = b;
        }
        Ok(cfg)
    }

    pub fn to_kdl_string(&self) -> String {
        format!(
            "// VEXEL Files — App-Einstellungen (~/.config/vexel/apps/files.kdl)\n\n\
show-hidden {}\n\
view-mode \"{}\"\n\
sort-col \"{}\"\n\
sort-asc {}\n\
confirm-delete {}\n",
            self.show_hidden,
            kdl_escape(&self.view_mode),
            kdl_escape(&self.sort_col),
            self.sort_asc,
            self.confirm_delete,
        )
    }

    pub fn save(&self) -> Result<(), ConfigError> {
        let Some(path) = app_config_path("files") else {
            return Err(ConfigError::Invalid("HOME / XDG_CONFIG_HOME not set".into()));
        };
        atomic_write(&path, &self.to_kdl_string())
    }
}

// ============================================================================
// vexel-view (`~/.config/vexel/apps/view.kdl`)
// ============================================================================

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ViewAppConfig {
    /// Show the EXIF / metadata info panel by default.
    pub show_info: bool,
    /// Fit image to window automatically when browsing (`false` = 1:1 original zoom).
    pub auto_fit: bool,
    /// Slideshow advance interval in seconds (`1..=60`).
    pub slideshow_secs: u64,
}

impl Default for ViewAppConfig {
    fn default() -> Self {
        Self {
            show_info: false,
            auto_fit: true,
            slideshow_secs: 4,
        }
    }
}

impl ViewAppConfig {
    pub fn load() -> Self {
        app_config_path("view")
            .and_then(|p| Self::from_file(p).ok())
            .unwrap_or_default()
    }

    pub fn from_file(path: impl AsRef<Path>) -> Result<Self, ConfigError> {
        Self::from_kdl_str(&fs::read_to_string(path)?)
    }

    pub fn from_kdl_str(raw: &str) -> Result<Self, ConfigError> {
        let doc: KdlDocument = raw.parse()?;
        let mut cfg = Self::default();
        if let Some(b) = read_bool(&doc, "show-info") {
            cfg.show_info = b;
        }
        if let Some(b) = read_bool(&doc, "auto-fit") {
            cfg.auto_fit = b;
        }
        if let Some(secs) = read_i64(&doc, "slideshow-secs") {
            cfg.slideshow_secs = secs.clamp(1, 60) as u64;
        }
        Ok(cfg)
    }

    pub fn to_kdl_string(&self) -> String {
        format!(
            "// VEXEL View — App-Einstellungen (~/.config/vexel/apps/view.kdl)\n\n\
show-info {}\n\
auto-fit {}\n\
slideshow-secs {}\n",
            self.show_info,
            self.auto_fit,
            self.slideshow_secs.clamp(1, 60),
        )
    }

    pub fn save(&self) -> Result<(), ConfigError> {
        let Some(path) = app_config_path("view") else {
            return Err(ConfigError::Invalid("HOME / XDG_CONFIG_HOME not set".into()));
        };
        atomic_write(&path, &self.to_kdl_string())
    }
}

// ============================================================================
// vexel-clip (`~/.config/vexel/apps/clip.kdl`)
// ============================================================================

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClipAppConfig {
    /// Maximum number of clipboard entries retained (`10..=500`).
    pub max_history: usize,
    /// Persist clipboard history to disk across sessions.
    pub persist_history: bool,
}

impl Default for ClipAppConfig {
    fn default() -> Self {
        Self {
            max_history: 80,
            persist_history: true,
        }
    }
}

impl ClipAppConfig {
    pub fn load() -> Self {
        app_config_path("clip")
            .and_then(|p| Self::from_file(p).ok())
            .unwrap_or_default()
    }

    pub fn from_file(path: impl AsRef<Path>) -> Result<Self, ConfigError> {
        Self::from_kdl_str(&fs::read_to_string(path)?)
    }

    pub fn from_kdl_str(raw: &str) -> Result<Self, ConfigError> {
        let doc: KdlDocument = raw.parse()?;
        let mut cfg = Self::default();
        if let Some(n) = read_i64(&doc, "max-history") {
            cfg.max_history = n.clamp(10, 500) as usize;
        }
        if let Some(b) = read_bool(&doc, "persist-history") {
            cfg.persist_history = b;
        }
        Ok(cfg)
    }

    pub fn to_kdl_string(&self) -> String {
        format!(
            "// VEXEL Clip — App-Einstellungen (~/.config/vexel/apps/clip.kdl)\n\n\
max-history {}\n\
persist-history {}\n",
            self.max_history.clamp(10, 500),
            self.persist_history,
        )
    }

    pub fn save(&self) -> Result<(), ConfigError> {
        let Some(path) = app_config_path("clip") else {
            return Err(ConfigError::Invalid("HOME / XDG_CONFIG_HOME not set".into()));
        };
        atomic_write(&path, &self.to_kdl_string())
    }
}

// ============================================================================
// vexel-shot (`~/.config/vexel/apps/shot.kdl`)
// ============================================================================

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ShotAppConfig {
    /// Optional custom screenshot save directory (`None` = `~/Pictures/Screenshots`).
    pub save_dir: Option<String>,
    /// Delay in seconds used by the delayed-recapture button (`1..=30`).
    pub delay_secs: u64,
    /// Automatically also copy the screenshot to the clipboard when saving to file.
    pub copy_after_save: bool,
    /// Last selected annotation palette index (`0..=4`).
    pub default_color: usize,
}

impl Default for ShotAppConfig {
    fn default() -> Self {
        Self {
            save_dir: None,
            delay_secs: 3,
            copy_after_save: true,
            default_color: 0,
        }
    }
}

impl ShotAppConfig {
    pub fn load() -> Self {
        app_config_path("shot")
            .and_then(|p| Self::from_file(p).ok())
            .unwrap_or_default()
    }

    pub fn from_file(path: impl AsRef<Path>) -> Result<Self, ConfigError> {
        Self::from_kdl_str(&fs::read_to_string(path)?)
    }

    pub fn from_kdl_str(raw: &str) -> Result<Self, ConfigError> {
        let doc: KdlDocument = raw.parse()?;
        let mut cfg = Self::default();
        if let Some(s) = read_str(&doc, "save-dir") {
            let trimmed = s.trim();
            cfg.save_dir = if trimmed.is_empty() {
                None
            } else {
                Some(trimmed.to_string())
            };
        }
        if let Some(d) = read_i64(&doc, "delay-secs") {
            cfg.delay_secs = d.clamp(1, 30) as u64;
        }
        if let Some(b) = read_bool(&doc, "copy-after-save") {
            cfg.copy_after_save = b;
        }
        if let Some(c) = read_i64(&doc, "default-color") {
            cfg.default_color = c.clamp(0, 4) as usize;
        }
        Ok(cfg)
    }

    pub fn to_kdl_string(&self) -> String {
        let mut out = String::from("// VEXEL Shot — App-Einstellungen (~/.config/vexel/apps/shot.kdl)\n\n");
        if let Some(ref dir) = self.save_dir {
            out.push_str(&format!("save-dir \"{}\"\n", kdl_escape(dir)));
        }
        out.push_str(&format!("delay-secs {}\n", self.delay_secs.clamp(1, 30)));
        out.push_str(&format!("copy-after-save {}\n", self.copy_after_save));
        out.push_str(&format!("default-color {}\n", self.default_color.clamp(0, 4)));
        out
    }

    pub fn save(&self) -> Result<(), ConfigError> {
        let Some(path) = app_config_path("shot") else {
            return Err(ConfigError::Invalid("HOME / XDG_CONFIG_HOME not set".into()));
        };
        atomic_write(&path, &self.to_kdl_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn term_app_config_roundtrip_and_merge() {
        let cfg = TermAppConfig {
            theme: Some("tokyo-night".into()),
            font_family: Some("JetBrains Mono".into()),
            font_size: Some(14.0),
            line_height: Some(1.15),
            padding: Some(14),
            cursor_style: Some(CursorStyle::Beam),
            opacity: Some(0.92),
            bold_is_bright: Some(false),
            scrollback_lines: 12000,
            confirm_close_busy: false,
            pane_focus_keys: PaneFocusKeys::AltArrows,
            pane_resize_keys: PaneResizeKeys::AltShiftArrows,
        };
        let kdl = cfg.to_kdl_string();
        let parsed = TermAppConfig::from_kdl_str(&kdl).expect("term.kdl roundtrip");
        assert_eq!(parsed, cfg);

        let base = TerminalConfig::default();
        let merged = parsed.resolve_terminal_config(&base);
        assert_eq!(merged.theme.as_deref(), Some("tokyo-night"));
        assert_eq!(merged.font_size, 14.0);
        assert_eq!(merged.cursor_style, CursorStyle::Beam);
        assert!(!merged.bold_is_bright);
    }

    #[test]
    fn edit_files_view_clip_shot_configs_roundtrip() {
        let edit = EditAppConfig {
            font_size: 14.5,
            tab_width: 2,
            cua_mode: true,
            show_numbers: true,
            relative_numbers: true,
            sidebar_open: true,
            trim_trailing_whitespace: true,
        };
        assert_eq!(
            EditAppConfig::from_kdl_str(&edit.to_kdl_string()).unwrap(),
            edit
        );

        let files = FilesAppConfig {
            show_hidden: true,
            view_mode: "icons".into(),
            sort_col: "modified".into(),
            sort_asc: false,
            confirm_delete: false,
        };
        assert_eq!(
            FilesAppConfig::from_kdl_str(&files.to_kdl_string()).unwrap(),
            files
        );

        let view = ViewAppConfig {
            show_info: true,
            auto_fit: false,
            slideshow_secs: 6,
        };
        assert_eq!(
            ViewAppConfig::from_kdl_str(&view.to_kdl_string()).unwrap(),
            view
        );

        let clip = ClipAppConfig {
            max_history: 200,
            persist_history: false,
        };
        assert_eq!(
            ClipAppConfig::from_kdl_str(&clip.to_kdl_string()).unwrap(),
            clip
        );

        let shot = ShotAppConfig {
            save_dir: Some("/tmp/shots".into()),
            delay_secs: 5,
            copy_after_save: false,
            default_color: 3,
        };
        assert_eq!(
            ShotAppConfig::from_kdl_str(&shot.to_kdl_string()).unwrap(),
            shot
        );
    }
}
