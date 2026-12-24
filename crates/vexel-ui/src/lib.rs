pub mod appearance;
pub mod button_focus;
pub mod canvas;
pub mod color;
pub mod fractional;
pub mod icons;
pub mod mem;
pub mod modal_focus;
pub mod repeat;
pub mod scroll;
pub mod settings_modal;
pub mod text;
pub mod wallpaper;
pub mod widgets;

pub use appearance::AppearanceWatcher;
pub use button_focus::{draw_focus_ring, ButtonFocus};
pub use canvas::Canvas;
pub use color::Color;
pub use fractional::{FractionalScaleHandler, FractionalScaling, SurfaceScale};
pub use icons::{
    app_icon_name, builtin_app_icon_name, decode_png_thumbnail, IconLoader, IconPixmap,
};
pub use modal_focus::{ModalFocus, ModalKey};
pub use repeat::KeyRepeater;
pub use scroll::{AxisInput, ScrollAccumulator};
pub use settings_modal::{SettingRow, SettingsModalHit, SettingsModalState};
pub use text::{RasterizedGlyph, TextAlign, TextEngine, TextStyle};
pub use wallpaper::{render_theme_wallpaper, WallpaperPreset};
pub use widgets::{
    draw_choice_modal, draw_confirm_modal, draw_spinner, query_wm_locale, query_wm_theme,
    read_clipboard_text, send_desktop_notification, send_desktop_notification_and_wait,
    write_clipboard_text, InputKey, ScrollbarHit, ScrollbarMetrics, TextInput, TextInputDrawResult,
    TextInputEvent, UiRect,
};

/// Baseline UI density multiplier for VEXEL Shell & native apps so that at any Wayland output
/// scale (e.g. 175%) VEXEL's taskbar and apps match standard desktop / browser proportions
/// (44px taskbar, ~15px body text) without requiring a higher output scale than Firefox.
pub const UI_LAYOUT_SCALE: f32 = 1.15;

/// Converts a surface `buf_scale` (buffer pixels per logical pixel) into the effective UI layout
/// scale used for widget geometry & typography, keeping pointer-to-buffer `render_scale` exact.
pub fn ui_layout_scale(buf_scale: f32) -> f32 {
    (buf_scale * UI_LAYOUT_SCALE).clamp(1.0, 3.5)
}

/// Scales a baseline logical UI dimension (e.g. popup/panel width or height) by `UI_LAYOUT_SCALE`.
pub fn scale_logical_u32(val: u32) -> u32 {
    (val as f32 * UI_LAYOUT_SCALE).round() as u32
}
