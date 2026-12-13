use std::collections::HashMap;
use std::path::Path;

use vexel_protocol::sys::power::PowerProfile;
use vexel_protocol::{
    Appearance, BindAction, ColorSchemePreference, CursorStyle, KeyboardLayoutVisibility,
    OutputInfo, OutputTransform, SnapZone, SystemStats, Theme, VexelConfig, VrrMode, WindowRule,
};
use vexel_ui::{
    draw_confirm_modal, render_theme_wallpaper, Canvas, Color, ScrollbarHit, ScrollbarMetrics,
    TextAlign, TextEngine, TextInput, TextInputDrawResult, TextStyle, UiRect,
};

use crate::backend::{AudioNetStatus, HostInfo, ThemeChoice};
use crate::pages_audio::AudioPageState;
use crate::pages_bt::BtPageState;
use crate::pages_net::{NetPageState, NetTextField};
use crate::pages_power::PowerPageState;
use crate::pages_time::{TimePageState, TimeTextField};
use crate::pages_tools::ToolsPageState;

pub const SIDEBAR_W: f32 = 204.0;
pub const FOOTER_H: f32 = 44.0;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SettingsPage {
    Appearance,
    Fonts,
    Terminal,
    Displays,
    Input,
    Desktop,
    Keybinds,
    Network,
    Bluetooth,
    Audio,
    Power,
    DateTime,
    Apps,
    Printers,
    Disks,
    System,
}

impl SettingsPage {
    pub fn from_arg(val: &str) -> Self {
        match val.trim().to_ascii_lowercase().as_str() {
            "fonts" | "font" | "typography" => Self::Fonts,
            "terminal" | "term" => Self::Terminal,
            "displays" | "display" | "monitors" | "monitor" => Self::Displays,
            "input" | "keyboard" | "mouse" | "touchpad" => Self::Input,
            "desktop" | "taskbar" | "panel" | "windows" | "rules" => Self::Desktop,
            "keybinds" | "keys" | "shortcuts" => Self::Keybinds,
            "network" | "wifi" | "vpn" | "net" | "ethernet" => Self::Network,
            "bluetooth" | "bt" => Self::Bluetooth,
            "audio" | "sound" | "volume" => Self::Audio,
            "power" | "battery" | "energy" | "idle" => Self::Power,
            "time" | "date" | "datetime" | "clock" | "timezone" | "ntp" => Self::DateTime,
            "apps" | "autostart" | "defaults" | "mime" => Self::Apps,
            "printers" | "printer" | "print" | "cups" => Self::Printers,
            "disks" | "disk" | "storage" | "drives" => Self::Disks,
            "system" | "about" | "language" | "locale" | "region" => Self::System,
            _ => Self::Appearance,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NewActionKind {
    Spawn,
    ToggleLauncher,
    ToggleStartMenu,
    ToggleMaximize,
    CloseFocused,
    SnapLeft,
    SnapRight,
    SwitchKeyboardLayout,
    Reload,
}

impl NewActionKind {
    pub const ALL: [NewActionKind; 9] = [
        Self::Spawn,
        Self::ToggleLauncher,
        Self::ToggleStartMenu,
        Self::ToggleMaximize,
        Self::CloseFocused,
        Self::SnapLeft,
        Self::SnapRight,
        Self::SwitchKeyboardLayout,
        Self::Reload,
    ];

    pub fn label(self) -> String {
        match self {
            Self::Spawn => vexel_i18n::t("settings.keybinds.kind_spawn"),
            Self::ToggleLauncher => vexel_i18n::t("settings.keybinds.kind_launcher"),
            Self::ToggleStartMenu => vexel_i18n::t("settings.keybinds.kind_start"),
            Self::ToggleMaximize => vexel_i18n::t("settings.keybinds.kind_maximize"),
            Self::CloseFocused => vexel_i18n::t("settings.keybinds.kind_close"),
            Self::SnapLeft => vexel_i18n::t("settings.keybinds.kind_snap_left"),
            Self::SnapRight => vexel_i18n::t("settings.keybinds.kind_snap_right"),
            Self::SwitchKeyboardLayout => vexel_i18n::t("settings.keybinds.kind_layout"),
            Self::Reload => vexel_i18n::t("settings.keybinds.kind_reload"),
        }
    }

    pub fn next(self) -> Self {
        let idx = Self::ALL.iter().position(|&k| k == self).unwrap_or(0);
        Self::ALL[(idx + 1) % Self::ALL.len()]
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SettingsHit {
    Nav(SettingsPage),
    // Appearance
    SelectTheme(usize),
    SetGlobalScale(u32), // scale * 100
    ScaleStep(i32),      // -5 or +5
    SetColorScheme(ColorSchemePreference),
    SetCursorTheme(Option<String>),
    PickWallpaper,
    ClearWallpaper,
    RunThemeSync,
    // Global Fonts
    SetGlobalUiFont(Option<String>),
    SetGlobalMonoFont(Option<String>),
    StepGlobalUiSize(i32),   // tenths of pt (-5 / +5), 0 = reset to theme default
    StepGlobalMonoSize(i32), // tenths of pt (-5 / +5), 0 = reset to theme default
    PageUiFonts(i32),
    PageMonoFonts(i32),
    ResetFonts,
    // Terminal Appearance
    SetTermTheme(Option<String>),
    SetTermFont(Option<String>),
    PageTermFonts(i32),
    SetTermFontSize(u32), // tenths of pt (e.g. 125 = 12.5pt)
    StepTermFontSize(i32),
    SetTermLineHeight(u32), // hundredths (e.g. 100 = 1.00)
    SetTermCursorStyle(CursorStyle),
    SetTermPadding(i32),
    SetTermOpacity(u32), // percent (80..=100)
    ToggleTermBoldBright,
    ResetTerminal,
    // Displays
    SelectOutput(usize),
    SetOutputScale(u32), // 0 = Auto (remove override), else scale * 100
    SetOutputPrimary,
    SetOutputTransform(OutputTransform),
    SetOutputMode(i32, i32, i32), // width, height, refresh_mhz
    PlaceOutput(i8, i8),          // (-1,0)=left, (1,0)=right, (0,-1)=above, (0,1)=below, (0,0)=reset
    RefreshOutputs,
    ToggleNightLight,
    SetNightLightTemp(u32),
    SetVrrMode(VrrMode),
    // Input (XKB & libinput)
    SetKbLayout(&'static str, &'static str),
    ToggleCapsEscape,
    StepRepeatDelay(i32),
    StepRepeatRate(i32),
    ToggleTapToClick,
    ToggleNaturalScroll,
    ToggleFlatAccel,
    StepAccelSpeed(i32), // hundredths (-100..=100)
    // Desktop, Taskbar & Window Rules
    ToggleFocusFollowsMouse,
    SetDesktopCount(u8),
    ToggleTaskbarTelemetry,
    ToggleTaskbarDesktops,
    SetTaskbarKbLayout(KeyboardLayoutVisibility),
    ToggleTaskbarSearch,
    ToggleTaskbarDate,
    ToggleTaskbarSliver,
    AddPresetRule(u8),
    DeleteWindowRule(usize),
    // Keybinds
    StartCaptureNew,
    CycleNewActionKind,
    FocusNewCmd,
    AddKeybind,
    RecaptureRow(usize),
    DeleteRow(usize),
    // Audio & Network
    VolumeSlider,
    ToggleMute,
    AudioRefresh,
    AudioSelectSink(String),
    AudioSelectSource(String),
    AudioStepMic(i32),
    AudioToggleMicMute,
    AudioStepStream(u32, i32),
    AudioMuteStream(u32, bool),
    ToggleWifi,
    #[allow(dead_code)]
    RefreshAudioNet,
    #[allow(dead_code)]
    OpenTaskMgr,
    NetRescan,
    NetToggleHotspot,
    NetWifiAction(usize),
    NetDisconnectDevice(String),
    NetToggleConn(String, bool),
    NetDeleteConn(String),
    NetToggleAutoconnect(String, bool),
    NetEditConn(String, String),
    NetEditSetManual(bool),
    NetEditSave,
    NetEditClose,
    NetFocusField(NetTextField),
    NetTogglePwReveal,
    NetPwSubmit,
    NetPwCancel,
    // Bluetooth
    BtScan,
    BtTogglePower,
    BtToggleDiscoverable,
    BtToggleConnect(String, bool),
    BtPair(String),
    BtTrust(String, bool),
    BtRemove(String),
    // Power & Date/Time
    PowerRefresh,
    PowerSetProfile(PowerProfile),
    PowerSetChargeLimit(String, u8),
    PowerSuspendNow,
    SetIdleSuspend(u64),
    TimeRefresh,
    TimeToggleNtp,
    TimeSetTimezone(String),
    TimeFocusField(TimeTextField),
    TimeSetManual,
    // Apps, Printers, Disks
    AppsRefresh,
    SetDefaultApp(usize, String),
    AutostartFocusInput,
    AutostartAdd,
    AutostartRemove(usize),
    PrintersRefresh,
    PrintersDiscover,
    PrinterSetDefault(String),
    PrinterTestPage(String),
    PrinterCancelJob(String),
    PrinterAddUri(String),
    DisksRefresh,
    DiskToggleMount(String, bool),
    DiskEject(String),
    // System & Language
    SetLocale(String),
    SetIdleLock(u64), // 0 = off, else seconds
    ReloadWm,
    ResetDefaults,
    OpenConfigDir,
    // Footer
    SaveAndApply,
}

#[derive(Debug, Clone)]
struct HitRect {
    x: f32,
    y: f32,
    w: f32,
    h: f32,
    hit: SettingsHit,
}

pub struct UiState<'a> {
    pub theme: &'a Theme,
    pub themes: &'a [ThemeChoice],
    pub config: &'a VexelConfig,
    pub config_path: &'a Path,
    pub unsaved: bool,
    pub page: SettingsPage,
    pub outputs: &'a [OutputInfo],
    pub selected_output: usize,
    pub stats: Option<&'a SystemStats>,
    pub host: &'a HostInfo,
    pub audio_net: &'a AudioNetStatus,
    pub net: &'a NetPageState,
    pub bt: &'a BtPageState,
    pub audio: &'a AudioPageState,
    pub power: &'a PowerPageState,
    pub time: &'a TimePageState,
    pub tools: &'a ToolsPageState,
    // Installed system fonts & paging
    pub ui_fonts: &'a [String],
    pub mono_fonts: &'a [String],
    pub ui_font_page: usize,
    pub mono_font_page: usize,
    pub term_font_page: usize,
    // Keybinds editor state
    pub kb_scroll: usize,
    pub capturing_row: Option<Option<usize>>, // Some(None) = new bind, Some(Some(i)) = edit row i
    pub new_combo_label: &'a str,
    pub new_action_kind: NewActionKind,
    pub new_cmd_focused: bool,
    // Page scroll & modals
    pub page_scroll: f32,
    pub sidebar_scroll: f32,
    pub confirm_discard: bool,
    pub dragging_scrollbar: bool,
    pub search_query: &'a str,
    // Interaction
    pub hovered: Option<&'a SettingsHit>,
    pub status_msg: &'a str,
}

pub struct SettingsRenderer {
    hits: Vec<HitRect>,
    wallpaper_thumbs: HashMap<String, Canvas>,
    pub volume_slider_rect: Option<(f32, f32, f32, f32)>,
    pub kb_visible_rows: usize,
    pub content_max_scroll: f32,
    pub sidebar_max_scroll: f32,
    pub content_scrollbar: Option<ScrollbarMetrics>,
    pub kb_scrollbar: Option<ScrollbarMetrics>,
    pub hovered_scrollbar: bool,
    pub hovered_confirm: Option<bool>,
    pub confirm_rects: Option<(UiRect, UiRect)>,
    pub cmd_input_draw: Option<TextInputDrawResult>,
    pub search_input_draw: Option<TextInputDrawResult>,
    content_clip_top: f32,
    content_clip_bottom: f32,
    content_raw_bottom: f32,
}

impl SettingsRenderer {
    pub fn new() -> Self {
        Self {
            hits: Vec::with_capacity(96),
            wallpaper_thumbs: HashMap::with_capacity(8),
            volume_slider_rect: None,
            kb_visible_rows: 10,
            content_max_scroll: 0.0,
            sidebar_max_scroll: 0.0,
            content_scrollbar: None,
            kb_scrollbar: None,
            hovered_scrollbar: false,
            hovered_confirm: None,
            confirm_rects: None,
            cmd_input_draw: None,
            search_input_draw: None,
            content_clip_top: 0.0,
            content_clip_bottom: 10000.0,
            content_raw_bottom: 0.0,
        }
    }

    pub fn hit_test(&self, px: f32, py: f32) -> Option<SettingsHit> {
        for h in self.hits.iter().rev() {
            if px >= h.x && px <= h.x + h.w && py >= h.y && py <= h.y + h.h {
                return Some(h.hit.clone());
            }
        }
        None
    }

    /// Returns the physical-pixel bounding box `(x, y, w, h)` of a hit target so hover-only
    /// repaints can emit minimal `wl_surface.damage_buffer` rects instead of full-window uploads.
    pub fn hit_rect_for(&self, target: &SettingsHit) -> Option<(i32, i32, i32, i32)> {
        let mut min_x = f32::MAX;
        let mut min_y = f32::MAX;
        let mut max_x = f32::MIN;
        let mut max_y = f32::MIN;
        let mut found = false;
        for h in &self.hits {
            if &h.hit == target {
                min_x = min_x.min(h.x);
                min_y = min_y.min(h.y);
                max_x = max_x.max(h.x + h.w);
                max_y = max_y.max(h.y + h.h);
                found = true;
            }
        }
        if !found {
            return None;
        }
        let pad = 6;
        let x0 = (min_x.floor() as i32 - pad).max(0);
        let y0 = (min_y.floor() as i32 - pad).max(0);
        let x1 = max_x.ceil() as i32 + pad;
        let y1 = max_y.ceil() as i32 + pad;
        Some((x0, y0, (x1 - x0).max(1), (y1 - y0).max(1)))
    }

    pub fn hit_test_scrollbar(&self, px: f32, py: f32, scale: f32) -> Option<(bool, ScrollbarMetrics, ScrollbarHit)> {
        let slop = 5.0 * scale;
        if let Some(sb) = self.kb_scrollbar {
            let hit = sb.hit_test(px, py, slop);
            if hit != ScrollbarHit::None {
                return Some((true, sb, hit));
            }
        }
        if let Some(sb) = self.content_scrollbar {
            let hit = sb.hit_test(px, py, slop);
            if hit != ScrollbarHit::None {
                return Some((false, sb, hit));
            }
        }
        None
    }

    pub fn volume_from_px(&self, px: f32) -> Option<u8> {
        let (rx, _, rw, _) = self.volume_slider_rect?;
        let frac = ((px - rx) / rw.max(1.0)).clamp(0.0, 1.0);
        Some((frac * 100.0).round() as u8)
    }

    pub(crate) fn track_bottom(&mut self, bottom_y: f32) {
        self.content_raw_bottom = self.content_raw_bottom.max(bottom_y);
    }

    pub(crate) fn push_hit(&mut self, x: f32, y: f32, w: f32, h: f32, hit: SettingsHit) {
        let is_chrome = matches!(hit, SettingsHit::Nav(_) | SettingsHit::SaveAndApply);
        if !is_chrome {
            self.content_raw_bottom = self.content_raw_bottom.max(y + h);
            if y + h <= self.content_clip_top || y >= self.content_clip_bottom {
                return;
            }
            let cy0 = y.max(self.content_clip_top);
            let cy1 = (y + h).min(self.content_clip_bottom);
            if cy1 > cy0 {
                self.hits.push(HitRect {
                    x,
                    y: cy0,
                    w,
                    h: cy1 - cy0,
                    hit,
                });
            }
            return;
        }
        self.hits.push(HitRect { x, y, w, h, hit });
    }

    pub fn render(
        &mut self,
        canvas: &mut Canvas,
        text: &mut TextEngine,
        scale: f32,
        st: &UiState<'_>,
        search_input: &mut TextInput,
        new_cmd_input: &mut TextInput,
    ) {
        self.hits.clear();
        self.volume_slider_rect = None;
        self.content_scrollbar = None;
        self.kb_scrollbar = None;
        self.confirm_rects = None;
        self.cmd_input_draw = None;
        self.search_input_draw = None;
        self.content_raw_bottom = 0.0;

        let w = canvas.width() as f32;
        let h = canvas.height() as f32;
        let s = vexel_ui::ui_layout_scale(scale);

        let c_bg = Color::from_hex_or(&st.theme.colors.bg, Color::rgba(19, 22, 29, 255));
        let c_surface =
            Color::from_hex_or(&st.theme.colors.surface, Color::rgba(28, 32, 42, 255));
        let c_title =
            Color::from_hex_or(&st.theme.colors.titlebar, Color::rgba(23, 27, 35, 255));
        let c_border =
            Color::from_hex_or(&st.theme.colors.border, Color::rgba(50, 56, 70, 255));
        let c_accent =
            Color::from_hex_or(&st.theme.colors.accent, Color::rgba(92, 162, 255, 255));
        let c_accent_txt = Color::from_hex_or(&st.theme.colors.accent_text, Color::WHITE);
        let c_text =
            Color::from_hex_or(&st.theme.colors.text_primary, Color::rgba(235, 240, 248, 255));
        let c_text_sec = Color::from_hex_or(
            &st.theme.colors.text_secondary,
            Color::rgba(165, 176, 195, 255),
        );
        let c_muted =
            Color::from_hex_or(&st.theme.colors.text_muted, Color::rgba(115, 125, 145, 255));
        let c_ok = Color::from_hex_or(&st.theme.colors.ok, Color::rgba(82, 206, 142, 255));
        let c_warn = Color::from_hex_or(&st.theme.colors.warn, Color::rgba(242, 188, 72, 255));
        let c_err = Color::from_hex_or(&st.theme.colors.err, Color::rgba(235, 92, 102, 255));

        let ui_font = Some(st.theme.typography.ui_font.as_str());
        let mono_font = Some(st.theme.typography.mono_font.as_str());

        canvas.clear(c_bg);

        let sb_w = (SIDEBAR_W * s).round();
        let foot_h = (FOOTER_H * s).round();
        let body_h = (h - foot_h).max(60.0);

        self.content_clip_top = 0.0;
        self.content_clip_bottom = body_h;

        // 2. Main Content Pane (rendered first so sidebar & footer cleanly mask any vertical scroll overflow)
        let cx = sb_w + 20.0 * s;
        let cw = (w - sb_w - 46.0 * s).max(260.0);
        let scroll_px = if st.page == SettingsPage::Keybinds {
            0.0
        } else {
            st.page_scroll.max(0.0) * s
        };
        let cy = 18.0 * s - scroll_px;
        let ch = (body_h - 28.0 * s).max(120.0);

        match st.page {
            SettingsPage::Appearance => self.render_appearance(
                canvas, text, s, cx, cy, cw, ch, st, c_surface, c_border, c_accent, c_accent_txt,
                c_text, c_text_sec, c_muted, c_ok,
            ),
            SettingsPage::Fonts => self.render_fonts(
                canvas, text, s, cx, cy, cw, ch, st, c_surface, c_border, c_accent, c_accent_txt,
                c_text, c_text_sec, c_muted,
            ),
            SettingsPage::Terminal => self.render_terminal(
                canvas, text, s, cx, cy, cw, ch, st, c_surface, c_border, c_accent, c_accent_txt,
                c_text, c_text_sec, c_muted,
            ),
            SettingsPage::Displays => self.render_displays(
                canvas, text, s, cx, cy, cw, ch, st, c_surface, c_border, c_accent, c_accent_txt,
                c_text, c_text_sec, c_muted, c_ok,
            ),
            SettingsPage::Input => self.render_input(
                canvas, text, s, cx, cy, cw, ch, st, c_surface, c_border, c_accent, c_accent_txt,
                c_text, c_text_sec, c_muted,
            ),
            SettingsPage::Desktop => self.render_desktop(
                canvas, text, s, cx, cy, cw, ch, st, c_surface, c_border, c_accent, c_accent_txt,
                c_text, c_text_sec, c_muted, c_err,
            ),
            SettingsPage::Keybinds => self.render_keybinds(
                canvas, text, s, cx, cy, cw, ch, st, new_cmd_input, c_surface, c_border, c_accent,
                c_accent_txt, c_text, c_text_sec, c_muted, c_warn, c_err,
            ),
            SettingsPage::Network => self.render_network(
                canvas, text, s, cx, cy, cw, ch, st, c_bg, c_surface, c_border, c_accent,
                c_accent_txt, c_text, c_text_sec, c_muted, c_ok, c_err,
            ),
            SettingsPage::Bluetooth => self.render_bluetooth(
                canvas, text, s, cx, cy, cw, ch, st, c_bg, c_surface, c_border, c_accent,
                c_accent_txt, c_text, c_text_sec, c_muted, c_ok, c_err,
            ),
            SettingsPage::Audio => self.render_audio(
                canvas, text, s, cx, cy, cw, ch, st, c_bg, c_surface, c_border, c_accent,
                c_accent_txt, c_text, c_text_sec, c_muted, c_ok, c_warn,
            ),
            SettingsPage::Power => self.render_power(
                canvas, text, s, cx, cy, cw, ch, st, c_bg, c_surface, c_border, c_accent,
                c_accent_txt, c_text, c_text_sec, c_muted, c_ok, c_warn,
            ),
            SettingsPage::DateTime => self.render_datetime(
                canvas, text, s, cx, cy, cw, ch, st, c_bg, c_surface, c_border, c_accent,
                c_accent_txt, c_text, c_text_sec, c_muted, c_ok,
            ),
            SettingsPage::Apps => self.render_apps(
                canvas, text, s, cx, cy, cw, ch, st, c_bg, c_surface, c_border, c_accent,
                c_accent_txt, c_text, c_text_sec, c_muted, c_err,
            ),
            SettingsPage::Printers => self.render_printers(
                canvas, text, s, cx, cy, cw, ch, st, c_bg, c_surface, c_border, c_accent,
                c_accent_txt, c_text, c_text_sec, c_muted, c_ok, c_err,
            ),
            SettingsPage::Disks => self.render_disks(
                canvas, text, s, cx, cy, cw, ch, st, c_bg, c_surface, c_border, c_accent,
                c_accent_txt, c_text, c_text_sec, c_muted, c_ok, c_warn,
            ),
            SettingsPage::System => self.render_system(
                canvas, text, s, cx, cy, cw, ch, st, c_surface, c_border, c_accent, c_accent_txt,
                c_text, c_text_sec, c_muted, c_ok, c_err,
            ),
        }

        // Compute content scrollbar for scrollable pages (all pages except Keybinds which has its own table scrollbar)
        if st.page != SettingsPage::Keybinds {
            let total_content_px = (self.content_raw_bottom + scroll_px + 28.0 * s).max(body_h);
            let max_scroll_logical = ((total_content_px - body_h) / s).max(0.0);
            self.content_max_scroll = max_scroll_logical;
            if max_scroll_logical > 1.0 {
                let sw = 6.0 * s;
                let sx = w - sw - 6.0 * s;
                let total_units = (total_content_px / s).round() as usize;
                let vis_units = (body_h / s).round() as usize;
                let off_units = st.page_scroll.round() as usize;
                if let Some(sb) = ScrollbarMetrics::compute(
                    sx,
                    10.0 * s,
                    sw,
                    (body_h - 20.0 * s).max(24.0),
                    total_units,
                    vis_units,
                    off_units,
                    28.0 * s,
                ) {
                    sb.render(canvas, self.hovered_scrollbar, st.dragging_scrollbar, st.theme);
                    self.content_scrollbar = Some(sb);
                }
            }
        } else {
            self.content_max_scroll = 0.0;
        }

        // 1. Left Sidebar (painted over content area so nothing bleeds left)
        canvas.fill_rect_fast(0, 0, sb_w as i32, body_h as i32, c_title);
        canvas.fill_rect_fast(sb_w as i32 - 1, 0, 1, body_h as i32, c_border);

        text.draw_text(
            canvas,
            "VEXEL DE",
            (16.0 * s) as i32,
            (12.0 * s) as i32,
            (sb_w - 32.0 * s) as i32,
            (20.0 * s) as i32,
            TextStyle {
                font_family: ui_font,
                size: 14.5 * s,
                bold: true,
                color: c_text,
                align: TextAlign::Left,
                ..Default::default()
            },
        );
        let subtitle_lbl = vexel_i18n::t("settings.subtitle");
        text.draw_text(
            canvas,
            &subtitle_lbl,
            (16.0 * s) as i32,
            (31.0 * s) as i32,
            (sb_w - 32.0 * s) as i32,
            (15.0 * s) as i32,
            TextStyle {
                font_family: ui_font,
                size: 10.5 * s,
                color: c_muted,
                align: TextAlign::Left,
                ..Default::default()
            },
        );

        // Quick Settings Search Box in Sidebar
        let search_y = 50.0 * s;
        let search_h = 26.0 * s;
        let search_ph = vexel_i18n::t("common.search");
        self.search_input_draw = Some(search_input.render(
            canvas,
            text,
            10.0 * s,
            search_y,
            sb_w - 20.0 * s,
            search_h,
            s,
            st.theme,
            &search_ph,
            11.0 * s,
            None,
        ));

        let nav_items: [(SettingsPage, &str, String, &str); 16] = [
            (SettingsPage::Appearance, "TH", vexel_i18n::t("settings.nav_appearance"), "theme wallpaper scale color dark light design"),
            (SettingsPage::Fonts, "FN", vexel_i18n::t("settings.nav_fonts"), "font typography sans mono schrift"),
            (SettingsPage::Terminal, "TM", vexel_i18n::t("settings.nav_terminal"), "terminal shell cursor opacity padding"),
            (SettingsPage::Displays, "DP", vexel_i18n::t("settings.nav_displays"), "display monitor screen vrr night light scale resolution rotation"),
            (SettingsPage::Input, "IN", vexel_i18n::t("settings.nav_input"), "keyboard mouse touchpad layout repeat accel"),
            (SettingsPage::Desktop, "WM", vexel_i18n::t("settings.nav_desktop"), "desktop taskbar panel workspaces window rules focus mouse telemetry"),
            (SettingsPage::Keybinds, "KB", vexel_i18n::t("settings.nav_keybinds"), "keybinds shortcuts hotkeys bindings tasten"),
            (SettingsPage::Network, "NW", vexel_i18n::t("settings.nav_network"), "network wifi wlan vpn ethernet ip dns hotspot"),
            (SettingsPage::Bluetooth, "BT", vexel_i18n::t("settings.nav_bluetooth"), "bluetooth headphones mouse keyboard pair device"),
            (SettingsPage::Audio, "AU", vexel_i18n::t("settings.nav_audio"), "audio volume mute sound speaker mic pipewire"),
            (SettingsPage::Power, "PW", vexel_i18n::t("settings.nav_power"), "power battery energie akku suspend lock profile"),
            (SettingsPage::DateTime, "DT", vexel_i18n::t("settings.nav_time"), "date time clock uhrzeit datum zeitzone timezone ntp"),
            (SettingsPage::Apps, "AP", vexel_i18n::t("settings.nav_apps"), "apps autostart default browser editor mime standard"),
            (SettingsPage::Printers, "PR", vexel_i18n::t("settings.nav_printers"), "printer drucker cups print queue scan"),
            (SettingsPage::Disks, "DK", vexel_i18n::t("settings.nav_disks"), "disks storage laufwerke datenträger usb mount eject"),
            (SettingsPage::System, "SY", vexel_i18n::t("settings.nav_system"), "system language locale lock reload defaults sprache"),
        ];

        let q_lower = st.search_query.trim().to_ascii_lowercase();
        let filtered_nav: Vec<_> = nav_items
            .into_iter()
            .filter(|(_, _, lbl, kw)| {
                q_lower.is_empty()
                    || lbl.to_ascii_lowercase().contains(&q_lower)
                    || kw.contains(&q_lower)
            })
            .collect();

        let nav_top = search_y + search_h + 8.0 * s;
        let stats_reserve = if st.stats.is_some() { 58.0 * s } else { 10.0 * s };
        let nav_bottom = (body_h - stats_reserve).max(nav_top + 120.0 * s);
        let avail_nav_h = (nav_bottom - nav_top).max(120.0 * s);
        let nav_count = filtered_nav.len().max(1) as f32;
        let nav_gap = 3.0 * s;
        let nav_h = ((avail_nav_h - nav_gap * (nav_count - 1.0)) / nav_count).clamp(26.0 * s, 32.0 * s);
        let total_nav_h = nav_count * nav_h + (nav_count - 1.0).max(0.0) * nav_gap;
        self.sidebar_max_scroll = ((total_nav_h - avail_nav_h).max(0.0)) / s;
        let sb_scroll_px = (st.sidebar_scroll * s).clamp(0.0, (total_nav_h - avail_nav_h).max(0.0));
        let mut ny = nav_top - sb_scroll_px;

        for (page, badge, label, _) in filtered_nav {
            let item_bottom = ny + nav_h;
            if item_bottom < nav_top || ny > nav_bottom {
                ny += nav_h + nav_gap;
                continue;
            }
            let active = st.page == page;
            let hit = SettingsHit::Nav(page);
            let hovered = st.hovered == Some(&hit);
            let nx = 10.0 * s;
            let nw = sb_w - 20.0 * s;

            let bg = if active {
                c_accent.with_alpha(48)
            } else if hovered {
                c_surface
            } else {
                Color::rgba(0, 0, 0, 0)
            };
            if bg.a > 0 {
                canvas.fill_rounded_rect(nx, ny, nw, nav_h, 7.0 * s, bg);
            }
            if active {
                canvas.fill_rounded_rect(
                    nx,
                    ny + 6.0 * s,
                    3.0 * s,
                    (nav_h - 12.0 * s).max(8.0),
                    1.5 * s,
                    c_accent,
                );
            }

            // Mini badge chip
            let bx = nx + 8.0 * s;
            let bh = (20.0 * s).min(nav_h - 4.0 * s);
            let by = ny + (nav_h - bh) * 0.5;
            let bw = 24.0 * s;
            canvas.fill_rounded_rect(
                bx,
                by,
                bw,
                bh,
                5.0 * s,
                if active { c_accent } else { c_surface },
            );
            text.draw_text(
                canvas,
                badge,
                bx as i32,
                by as i32,
                bw as i32,
                bh as i32,
                TextStyle {
                    font_family: mono_font,
                    monospace: true,
                    size: 9.5 * s,
                    bold: true,
                    color: if active { c_accent_txt } else { c_text_sec },
                    align: TextAlign::Center,
                },
            );

            text.draw_text_ellipsized(
                canvas,
                &label,
                (bx + bw + 8.0 * s) as i32,
                ny as i32,
                (nw - bw - 22.0 * s) as i32,
                nav_h as i32,
                TextStyle {
                    font_family: ui_font,
                    size: 12.0 * s,
                    bold: active,
                    color: if active { c_text } else { c_text_sec },
                    align: TextAlign::Left,
                    ..Default::default()
                },
            );
            self.push_hit(nx, ny.max(nav_top), nw, (item_bottom.min(nav_bottom) - ny.max(nav_top)).max(0.0), hit);
            ny += nav_h + nav_gap;
        }
        // Subtle sidebar scroll indicator when scrollable
        if self.sidebar_max_scroll > 1.0 {
            let track_x = sb_w - 4.0 * s;
            let thumb_frac = (avail_nav_h / total_nav_h).clamp(0.15, 1.0);
            let thumb_h = (avail_nav_h * thumb_frac).max(18.0 * s);
            let scroll_frac = (sb_scroll_px / (total_nav_h - avail_nav_h).max(1.0)).clamp(0.0, 1.0);
            let thumb_y = nav_top + (avail_nav_h - thumb_h) * scroll_frac;
            canvas.fill_rounded_rect(track_x, thumb_y, 2.5 * s, thumb_h, 1.5 * s, c_border);
        }

        // Sidebar bottom quick summary
        if let Some(stats) = st.stats {
            let info_y = body_h - 50.0 * s;
            canvas.fill_rounded_rect(
                10.0 * s,
                info_y,
                sb_w - 20.0 * s,
                40.0 * s,
                6.0 * s,
                c_surface,
            );
            text.draw_text(
                canvas,
                &format!("WM PSS: {:.1} MiB", stats.wm_pss_kib as f64 / 1024.0),
                (18.0 * s) as i32,
                (info_y + 4.0 * s) as i32,
                (sb_w - 36.0 * s) as i32,
                (16.0 * s) as i32,
                TextStyle {
                    font_family: mono_font,
                    monospace: true,
                    size: 10.5 * s,
                    bold: true,
                    color: c_ok,
                    align: TextAlign::Left,
                },
            );
            text.draw_text(
                canvas,
                &vexel_i18n::tf(
                    "settings.sidebar_scale_windows",
                    &[
                        ("scale", &format!("{:.0}", stats.ui_scale * 100.0)),
                        ("count", &stats.window_count.to_string()),
                    ],
                ),
                (18.0 * s) as i32,
                (info_y + 20.0 * s) as i32,
                (sb_w - 36.0 * s) as i32,
                (15.0 * s) as i32,
                TextStyle {
                    font_family: mono_font,
                    monospace: true,
                    size: 10.0 * s,
                    color: c_muted,
                    align: TextAlign::Left,
                    ..Default::default()
                },
            );
        }

        // 3. Persistent Footer Bar (Config path + Unsaved badge + Save & Apply button)
        let fy = h - foot_h;
        canvas.fill_rect_fast(0, fy as i32, w as i32, foot_h as i32, c_title);
        canvas.fill_rect_fast(0, fy as i32, w as i32, 1, c_border);

        let save_w = 172.0 * s;
        let save_h = 28.0 * s;
        let save_x = w - save_w - 14.0 * s;
        let save_y = fy + (foot_h - save_h) * 0.5;
        let save_hit = SettingsHit::SaveAndApply;
        let save_hov = st.hovered == Some(&save_hit);

        let save_bg = if st.unsaved {
            if save_hov {
                c_accent
            } else {
                c_accent.with_alpha(225)
            }
        } else if save_hov {
            c_surface
        } else {
            c_surface.with_alpha(180)
        };
        canvas.fill_rounded_rect(save_x, save_y, save_w, save_h, 6.0 * s, save_bg);
        canvas.stroke_rounded_rect(
            save_x,
            save_y,
            save_w,
            save_h,
            6.0 * s,
            1.0,
            if st.unsaved { c_accent } else { c_border },
        );
        let save_lbl = if st.unsaved {
            vexel_i18n::t("settings.save_unsaved")
        } else {
            vexel_i18n::t("settings.save_saved")
        };
        text.draw_text(
            canvas,
            &save_lbl,
            save_x as i32,
            save_y as i32,
            save_w as i32,
            save_h as i32,
            TextStyle {
                font_family: ui_font,
                size: 11.5 * s,
                bold: st.unsaved,
                color: if st.unsaved { c_accent_txt } else { c_text },
                align: TextAlign::Center,
                ..Default::default()
            },
        );
        self.push_hit(save_x, save_y, save_w, save_h, save_hit);

        // Status or config path on left of footer
        let left_w = (save_x - 28.0 * s).max(100.0);
        let dot_col = if !st.status_msg.is_empty() {
            c_accent
        } else if st.unsaved {
            c_warn
        } else {
            c_ok
        };
        canvas.fill_rounded_rect(
            14.0 * s,
            fy + (foot_h - 8.0 * s) * 0.5,
            8.0 * s,
            8.0 * s,
            4.0 * s,
            dot_col,
        );
        let foot_txt = if !st.status_msg.is_empty() {
            st.status_msg.to_string()
        } else if st.unsaved {
            vexel_i18n::tf(
                "settings.footer_unsaved",
                &[("path", &st.config_path.display().to_string())],
            )
        } else {
            vexel_i18n::tf(
                "settings.footer_saved",
                &[("path", &st.config_path.display().to_string())],
            )
        };
        text.draw_text(
            canvas,
            &foot_txt,
            (28.0 * s) as i32,
            fy as i32,
            left_w as i32,
            foot_h as i32,
            TextStyle {
                font_family: mono_font,
                monospace: true,
                size: 11.0 * s,
                color: if !st.status_msg.is_empty() {
                    c_text
                } else {
                    c_text_sec
                },
                align: TextAlign::Left,
                ..Default::default()
            },
        );

        // 4. Unsaved Changes Confirmation Modal
        if st.confirm_discard {
            let title = vexel_i18n::t("ux.confirm_unsaved_title");
            let msg = vexel_i18n::t("ux.confirm_unsaved_msg");
            let ok_lbl = vexel_i18n::t("ux.btn_discard");
            let cancel_lbl = vexel_i18n::t("ux.btn_cancel");
            let rects = draw_confirm_modal(
                canvas,
                text,
                w,
                h,
                s,
                st.theme,
                &title,
                &msg,
                &ok_lbl,
                &cancel_lbl,
                true,
                self.hovered_confirm == Some(true),
                self.hovered_confirm == Some(false),
            );
            self.confirm_rects = Some(rects);
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn render_appearance(
        &mut self,
        canvas: &mut Canvas,
        text: &mut TextEngine,
        s: f32,
        x: f32,
        y: f32,
        w: f32,
        _h: f32,
        st: &UiState<'_>,
        c_surface: Color,
        c_border: Color,
        c_accent: Color,
        c_accent_txt: Color,
        c_text: Color,
        c_text_sec: Color,
        c_muted: Color,
        c_ok: Color,
    ) {
        let ui_font = Some(st.theme.typography.ui_font.as_str());
        let mono_font = Some(st.theme.typography.mono_font.as_str());

        let app_title = vexel_i18n::t("settings.appearance.title");
        text.draw_text(
            canvas,
            &app_title,
            x as i32,
            y as i32,
            w as i32,
            (26.0 * s) as i32,
            TextStyle {
                font_family: ui_font,
                size: 18.0 * s,
                bold: true,
                color: c_text,
                align: TextAlign::Left,
                ..Default::default()
            },
        );
        let app_sub = vexel_i18n::t("settings.appearance.subtitle");
        text.draw_text(
            canvas,
            &app_sub,
            x as i32,
            (y + 26.0 * s) as i32,
            w as i32,
            (18.0 * s) as i32,
            TextStyle {
                font_family: ui_font,
                size: 11.5 * s,
                color: c_muted,
                align: TextAlign::Left,
                ..Default::default()
            },
        );

        // Theme Visual Preview Cards (responsive multi-row grid: 4 columns)
        let cards_y = y + 50.0 * s;
        let gap = 10.0 * s;
        let cols: usize = if st.themes.len() > 3 { 4 } else { st.themes.len().max(1) };
        let card_w = ((w - gap * (cols.saturating_sub(1) as f32)) / cols as f32).max(116.0);
        let card_h = 118.0 * s;
        let rows = st.themes.len().div_ceil(cols).max(1);

        for (i, choice) in st.themes.iter().enumerate() {
            let col = i % cols;
            let row = i / cols;
            let cx = x + col as f32 * (card_w + gap);
            let cy = cards_y + row as f32 * (card_h + gap);
            let active = st.config.theme == choice.id || st.theme.meta.id == choice.id;
            let hit = SettingsHit::SelectTheme(i);
            let hovered = st.hovered == Some(&hit);

            canvas.fill_rounded_rect(cx, cy, card_w, card_h, 9.0 * s, c_surface);
            canvas.stroke_rounded_rect(
                cx,
                cy,
                card_w,
                card_h,
                9.0 * s,
                if active { 2.0 * s } else { 1.0 },
                if active {
                    c_accent
                } else if hovered {
                    c_text_sec
                } else {
                    c_border
                },
            );

            // Mini desktop mockup inside card
            let px = cx + 8.0 * s;
            let py = cy + 8.0 * s;
            let pw = card_w - 16.0 * s;
            let ph = 62.0 * s;
            let t_bg = Color::from_hex_or(&choice.theme.colors.bg, Color::rgba(20, 22, 28, 255));
            let t_surf =
                Color::from_hex_or(&choice.theme.colors.surface, Color::rgba(30, 34, 44, 255));
            let t_tb =
                Color::from_hex_or(&choice.theme.colors.titlebar, Color::rgba(24, 28, 36, 255));
            let t_bar =
                Color::from_hex_or(&choice.theme.colors.taskbar, Color::rgba(16, 18, 24, 255));
            let t_acc =
                Color::from_hex_or(&choice.theme.colors.accent, Color::rgba(76, 139, 245, 255));
            let t_txt =
                Color::from_hex_or(&choice.theme.colors.text_primary, Color::WHITE);

            if !self.wallpaper_thumbs.contains_key(choice.id) {
                if let Some(wp) = render_theme_wallpaper(120, 68, choice.id, t_bg, t_acc, 0.5) {
                    self.wallpaper_thumbs.insert(choice.id.to_string(), wp);
                }
            }
            if let Some(wp) = self.wallpaper_thumbs.get(choice.id) {
                canvas.draw_rgba_scaled(
                    wp.as_rgba_bytes(),
                    wp.width(),
                    wp.height(),
                    px as i32,
                    py as i32,
                    pw as i32,
                    ph as i32,
                );
            } else {
                canvas.fill_rounded_rect(px, py, pw, ph, 6.0 * s, t_bg);
            }
            // Mini window
            let wx = px + 10.0 * s;
            let wy = py + 8.0 * s;
            let ww = pw - 20.0 * s;
            let wh = ph - 22.0 * s;
            canvas.fill_rounded_rect(wx, wy, ww, wh, 4.0 * s, t_surf);
            canvas.fill_rounded_rect(wx, wy, ww, 10.0 * s, 3.0 * s, t_tb);
            canvas.fill_rounded_rect(wx + 5.0 * s, wy + 15.0 * s, ww * 0.45, 4.0 * s, 2.0 * s, t_acc);
            canvas.fill_rounded_rect(
                wx + 5.0 * s,
                wy + 23.0 * s,
                ww * 0.72,
                3.5 * s,
                2.0 * s,
                t_txt.with_alpha(120),
            );
            // Mini bottom taskbar
            canvas.fill_rect_fast(
                px as i32,
                (py + ph - 10.0 * s) as i32,
                pw as i32,
                (10.0 * s) as i32,
                t_bar,
            );
            canvas.fill_rounded_rect(
                px + 4.0 * s,
                py + ph - 7.5 * s,
                14.0 * s,
                5.0 * s,
                2.0 * s,
                t_acc,
            );

            // Theme title + subtitle
            text.draw_text(
                canvas,
                choice.name,
                (cx + 8.0 * s) as i32,
                (cy + 75.0 * s) as i32,
                (card_w - 16.0 * s) as i32,
                (18.0 * s) as i32,
                TextStyle {
                    font_family: ui_font,
                    size: 11.8 * s,
                    bold: true,
                    color: if active { c_accent } else { c_text },
                    align: TextAlign::Left,
                    ..Default::default()
                },
            );
            let sub_txt = vexel_i18n::t(choice.subtitle_key);
            text.draw_text(
                canvas,
                &sub_txt,
                (cx + 8.0 * s) as i32,
                (cy + 94.0 * s) as i32,
                (card_w - 16.0 * s) as i32,
                (16.0 * s) as i32,
                TextStyle {
                    font_family: ui_font,
                    size: 9.8 * s,
                    color: c_muted,
                    align: TextAlign::Left,
                    ..Default::default()
                },
            );

            self.push_hit(cx, cy, card_w, card_h, hit);
        }

        // Card 2: Global UI Scaling
        let cards_total_h = rows as f32 * card_h + rows.saturating_sub(1) as f32 * gap;
        let scale_y = cards_y + cards_total_h + 14.0 * s;
        let scale_h = 104.0 * s;
        canvas.fill_rounded_rect(x, scale_y, w, scale_h, 9.0 * s, c_surface);
        canvas.stroke_rounded_rect(x, scale_y, w, scale_h, 9.0 * s, 1.0, c_border);

        let cur_scale = st.config.ui_scale.unwrap_or(st.theme.typography.ui_scale);
        text.draw_text(
            canvas,
            &vexel_i18n::tf(
                "settings.appearance.global_scale",
                &[("pct", &format!("{:.0}", cur_scale * 100.0))],
            ),
            (x + 14.0 * s) as i32,
            (scale_y + 12.0 * s) as i32,
            (w - 28.0 * s) as i32,
            (20.0 * s) as i32,
            TextStyle {
                font_family: ui_font,
                size: 13.5 * s,
                bold: true,
                color: c_text,
                align: TextAlign::Left,
                ..Default::default()
            },
        );
        let scale_sub = vexel_i18n::t("settings.appearance.global_scale_sub");
        text.draw_text(
            canvas,
            &scale_sub,
            (x + 14.0 * s) as i32,
            (scale_y + 32.0 * s) as i32,
            (w - 28.0 * s) as i32,
            (16.0 * s) as i32,
            TextStyle {
                font_family: ui_font,
                size: 11.0 * s,
                color: c_muted,
                align: TextAlign::Left,
                ..Default::default()
            },
        );

        let presets: [u32; 6] = [100, 115, 125, 150, 175, 200];
        let mut px = x + 14.0 * s;
        let py = scale_y + 58.0 * s;
        let ph = 30.0 * s;
        let cur_pct = (cur_scale * 100.0).round() as u32;

        // Minus button
        self.draw_pill_btn(
            canvas,
            text,
            s,
            px,
            py,
            34.0 * s,
            ph,
            "−",
            false,
            st.hovered == Some(&SettingsHit::ScaleStep(-5)),
            c_surface,
            c_border,
            c_accent,
            c_accent_txt,
            c_text,
            mono_font,
            SettingsHit::ScaleStep(-5),
        );
        px += 40.0 * s;

        for pct in presets {
            let active = cur_pct.abs_diff(pct) <= 2;
            let hit = SettingsHit::SetGlobalScale(pct);
            let pw = 58.0 * s;
            self.draw_pill_btn(
                canvas,
                text,
                s,
                px,
                py,
                pw,
                ph,
                &format!("{pct}%"),
                active,
                st.hovered == Some(&hit),
                c_surface,
                c_border,
                c_accent,
                c_accent_txt,
                c_text,
                mono_font,
                hit,
            );
            px += pw + 6.0 * s;
        }

        // Plus button
        self.draw_pill_btn(
            canvas,
            text,
            s,
            px,
            py,
            34.0 * s,
            ph,
            "+",
            false,
            st.hovered == Some(&SettingsHit::ScaleStep(5)),
            c_surface,
            c_border,
            c_accent,
            c_accent_txt,
            c_text,
            mono_font,
            SettingsHit::ScaleStep(5),
        );

        // Card 3: System / App Color Scheme Override (xdg-desktop-portal: Zed, Firefox, GTK4)
        let cs_y = scale_y + scale_h + 12.0 * s;
        let cs_h = 94.0 * s;
        canvas.fill_rounded_rect(x, cs_y, w, cs_h, 9.0 * s, c_surface);
        canvas.stroke_rounded_rect(x, cs_y, w, cs_h, 9.0 * s, 1.0, c_border);

        let effective_app = st.config.color_scheme.resolve(st.theme.meta.appearance);
        let eff_lbl = match effective_app {
            Appearance::Dark => vexel_i18n::t("settings.appearance.color_scheme_eff_dark"),
            Appearance::Light => vexel_i18n::t("settings.appearance.color_scheme_eff_light"),
        };
        let cs_title = vexel_i18n::t("settings.appearance.color_scheme_title");
        text.draw_text(
            canvas,
            &cs_title,
            (x + 14.0 * s) as i32,
            (cs_y + 11.0 * s) as i32,
            (w - 28.0 * s) as i32,
            (19.0 * s) as i32,
            TextStyle {
                font_family: ui_font,
                size: 13.5 * s,
                bold: true,
                color: c_text,
                align: TextAlign::Left,
                ..Default::default()
            },
        );
        let cs_sub = vexel_i18n::tf(
            "settings.appearance.color_scheme_sub",
            &[("effective", &eff_lbl)],
        );
        text.draw_text(
            canvas,
            &cs_sub,
            (x + 14.0 * s) as i32,
            (cs_y + 30.0 * s) as i32,
            (w - 28.0 * s) as i32,
            (16.0 * s) as i32,
            TextStyle {
                font_family: ui_font,
                size: 10.8 * s,
                color: c_muted,
                align: TextAlign::Left,
                ..Default::default()
            },
        );

        let cs_opts = [
            (
                ColorSchemePreference::Auto,
                vexel_i18n::t("settings.appearance.color_scheme_auto"),
            ),
            (
                ColorSchemePreference::Dark,
                vexel_i18n::t("settings.appearance.color_scheme_dark"),
            ),
            (
                ColorSchemePreference::Light,
                vexel_i18n::t("settings.appearance.color_scheme_light"),
            ),
        ];
        let mut cs_px = x + 14.0 * s;
        let cs_py = cs_y + 54.0 * s;
        let cs_ph = 28.0 * s;
        let cs_pw = ((w - 28.0 * s - 16.0 * s) / 3.0).clamp(112.0 * s, 168.0 * s);
        for (pref, label) in cs_opts {
            let hit = SettingsHit::SetColorScheme(pref);
            let active = st.config.color_scheme == pref;
            self.draw_pill_btn(
                canvas,
                text,
                s,
                cs_px,
                cs_py,
                cs_pw,
                cs_ph,
                &label,
                active,
                st.hovered == Some(&hit),
                c_surface,
                c_border,
                c_accent,
                c_accent_txt,
                c_text,
                ui_font,
                hit,
            );
            cs_px += cs_pw + 8.0 * s;
        }

        // Card 4: Cursor Theme Selector (Bibata / Catppuccin / Adwaita)
        let cur_y = cs_y + cs_h + 12.0 * s;
        let cur_h = 124.0 * s;
        canvas.fill_rounded_rect(x, cur_y, w, cur_h, 9.0 * s, c_surface);
        canvas.stroke_rounded_rect(x, cur_y, w, cur_h, 9.0 * s, 1.0, c_border);

        let eff_cursor = st
            .theme
            .effective_cursor_theme(st.config.cursor_theme.as_deref());
        let cur_title = vexel_i18n::t("settings.appearance.cursor_theme_title");
        text.draw_text(
            canvas,
            &cur_title,
            (x + 14.0 * s) as i32,
            (cur_y + 11.0 * s) as i32,
            (w - 28.0 * s) as i32,
            (19.0 * s) as i32,
            TextStyle {
                font_family: ui_font,
                size: 13.5 * s,
                bold: true,
                color: c_text,
                align: TextAlign::Left,
                ..Default::default()
            },
        );
        let cur_sub = vexel_i18n::tf(
            "settings.appearance.cursor_theme_sub",
            &[("effective", &eff_cursor)],
        );
        text.draw_text(
            canvas,
            &cur_sub,
            (x + 14.0 * s) as i32,
            (cur_y + 30.0 * s) as i32,
            (w - 28.0 * s) as i32,
            (16.0 * s) as i32,
            TextStyle {
                font_family: ui_font,
                size: 10.8 * s,
                color: c_muted,
                align: TextAlign::Left,
                ..Default::default()
            },
        );

        let cur_opts: [(Option<&str>, String); 7] = [
            (None, vexel_i18n::t("settings.appearance.cursor_theme_auto")),
            (Some("Bibata-Modern-Classic"), "Bibata Classic".to_string()),
            (Some("Bibata-Modern-Ice"), "Bibata Ice".to_string()),
            (
                Some("catppuccin-mocha-mauve-cursors"),
                "Catppuccin Mauve".to_string(),
            ),
            (
                Some("catppuccin-mocha-dark-cursors"),
                "Catppuccin Mocha".to_string(),
            ),
            (
                Some("catppuccin-latte-dark-cursors"),
                "Catppuccin Latte".to_string(),
            ),
            (Some("Adwaita"), "Adwaita".to_string()),
        ];
        let cur_cols = 4usize;
        let cur_gap = 8.0 * s;
        let cur_pw = ((w - 28.0 * s - cur_gap * (cur_cols as f32 - 1.0)) / cur_cols as f32)
            .clamp(98.0 * s, 160.0 * s);
        let cur_ph = 26.0 * s;
        for (idx, (val, label)) in cur_opts.iter().enumerate() {
            let col = idx % cur_cols;
            let row = idx / cur_cols;
            let px = x + 14.0 * s + (col as f32) * (cur_pw + cur_gap);
            let py = cur_y + 54.0 * s + (row as f32) * (cur_ph + 6.0 * s);
            let hit = SettingsHit::SetCursorTheme(val.map(str::to_string));
            let active = st.config.cursor_theme.as_deref() == *val;
            self.draw_pill_btn(
                canvas,
                text,
                s,
                px,
                py,
                cur_pw,
                cur_ph,
                label,
                active,
                st.hovered == Some(&hit),
                c_surface,
                c_border,
                c_accent,
                c_accent_txt,
                c_text,
                ui_font,
                hit,
            );
        }

        // Card 5: Custom Wallpaper + GTK/Qt/Portal Theme Sync (side by side)
        let sync_y = cur_y + cur_h + 12.0 * s;
        let sync_h = 80.0 * s;
        let half_gap = 12.0 * s;
        let half_w = (w - half_gap) * 0.5;

        // Left: Custom Wallpaper
        canvas.fill_rounded_rect(x, sync_y, half_w, sync_h, 9.0 * s, c_surface);
        canvas.stroke_rounded_rect(x, sync_y, half_w, sync_h, 9.0 * s, 1.0, c_border);
        let default_wp = vexel_i18n::t("settings.appearance.default_wallpaper");
        let wp_label = st
            .config
            .wallpaper
            .as_deref()
            .and_then(|p| Path::new(p).file_name().and_then(|f| f.to_str()))
            .unwrap_or(&default_wp);
        let wp_hdr = vexel_i18n::t("settings.appearance.custom_wallpaper");
        text.draw_text(
            canvas,
            &wp_hdr,
            (x + 12.0 * s) as i32,
            (sync_y + 10.0 * s) as i32,
            (half_w - 24.0 * s) as i32,
            (18.0 * s) as i32,
            TextStyle {
                font_family: ui_font,
                size: 13.0 * s,
                bold: true,
                color: c_text,
                align: TextAlign::Left,
                ..Default::default()
            },
        );
        text.draw_text(
            canvas,
            wp_label,
            (x + 12.0 * s) as i32,
            (sync_y + 28.0 * s) as i32,
            (half_w - 24.0 * s) as i32,
            (15.0 * s) as i32,
            TextStyle {
                font_family: mono_font,
                monospace: true,
                size: 10.0 * s,
                color: c_muted,
                align: TextAlign::Left,
                ..Default::default()
            },
        );
        let pick_hit = SettingsHit::PickWallpaper;
        let pick_lbl = vexel_i18n::t("settings.appearance.choose_image");
        self.draw_pill_btn(
            canvas,
            text,
            s,
            x + 12.0 * s,
            sync_y + 47.0 * s,
            106.0 * s,
            24.0 * s,
            &pick_lbl,
            false,
            st.hovered == Some(&pick_hit),
            c_accent.with_alpha(38),
            c_accent,
            c_accent,
            c_accent_txt,
            c_text,
            ui_font,
            pick_hit,
        );
        let clr_hit = SettingsHit::ClearWallpaper;
        let def_lbl = vexel_i18n::t("settings.appearance.default_btn");
        self.draw_pill_btn(
            canvas,
            text,
            s,
            x + 126.0 * s,
            sync_y + 47.0 * s,
            104.0 * s,
            24.0 * s,
            &def_lbl,
            st.config.wallpaper.is_none(),
            st.hovered == Some(&clr_hit),
            c_surface,
            c_border,
            c_accent,
            c_accent_txt,
            c_text_sec,
            ui_font,
            clr_hit,
        );

        // Right: GTK/Qt/Portal Theme Sync
        let rx = x + half_w + half_gap;
        canvas.fill_rounded_rect(rx, sync_y, half_w, sync_h, 9.0 * s, c_surface);
        canvas.stroke_rounded_rect(rx, sync_y, half_w, sync_h, 9.0 * s, 1.0, c_border);
        let sync_title = vexel_i18n::t("settings.appearance.theme_sync_title");
        text.draw_text(
            canvas,
            &sync_title,
            (rx + 12.0 * s) as i32,
            (sync_y + 10.0 * s) as i32,
            (half_w - 24.0 * s) as i32,
            (18.0 * s) as i32,
            TextStyle {
                font_family: ui_font,
                size: 13.0 * s,
                bold: true,
                color: c_text,
                align: TextAlign::Left,
                ..Default::default()
            },
        );
        let sync_sub = vexel_i18n::t("settings.appearance.theme_sync_sub");
        text.draw_text(
            canvas,
            &sync_sub,
            (rx + 12.0 * s) as i32,
            (sync_y + 28.0 * s) as i32,
            (half_w - 24.0 * s) as i32,
            (15.0 * s) as i32,
            TextStyle {
                font_family: ui_font,
                size: 10.2 * s,
                color: c_muted,
                align: TextAlign::Left,
                ..Default::default()
            },
        );
        let hit = SettingsHit::RunThemeSync;
        let sync_btn = vexel_i18n::t("settings.appearance.theme_sync_btn");
        self.draw_pill_btn(
            canvas,
            text,
            s,
            rx + 12.0 * s,
            sync_y + 47.0 * s,
            162.0 * s,
            24.0 * s,
            &sync_btn,
            false,
            st.hovered == Some(&hit),
            c_ok.with_alpha(45),
            c_ok,
            c_ok,
            c_accent_txt,
            c_text,
            ui_font,
            hit,
        );
    }

    #[allow(clippy::too_many_arguments)]
    fn render_displays(
        &mut self,
        canvas: &mut Canvas,
        text: &mut TextEngine,
        s: f32,
        x: f32,
        y: f32,
        w: f32,
        _h: f32,
        st: &UiState<'_>,
        c_surface: Color,
        c_border: Color,
        c_accent: Color,
        c_accent_txt: Color,
        c_text: Color,
        c_text_sec: Color,
        c_muted: Color,
        c_ok: Color,
    ) {
        let ui_font = Some(st.theme.typography.ui_font.as_str());
        let mono_font = Some(st.theme.typography.mono_font.as_str());

        let disp_title = vexel_i18n::t("settings.displays.title");
        text.draw_text(
            canvas,
            &disp_title,
            x as i32,
            y as i32,
            (w - 150.0 * s) as i32,
            (26.0 * s) as i32,
            TextStyle {
                font_family: ui_font,
                size: 18.0 * s,
                bold: true,
                color: c_text,
                align: TextAlign::Left,
                ..Default::default()
            },
        );

        let ref_hit = SettingsHit::RefreshOutputs;
        let ref_lbl = vexel_i18n::t("settings.displays.refresh");
        self.draw_pill_btn(
            canvas,
            text,
            s,
            x + w - 134.0 * s,
            y,
            134.0 * s,
            28.0 * s,
            &ref_lbl,
            false,
            st.hovered == Some(&ref_hit),
            c_surface,
            c_border,
            c_accent,
            c_accent_txt,
            c_text,
            ui_font,
            ref_hit,
        );

        // Visual Multi-Monitor Arrangement Canvas
        let map_y = y + 38.0 * s;
        let map_h = 148.0 * s;
        canvas.fill_rounded_rect(x, map_y, w, map_h, 9.0 * s, c_surface);
        canvas.stroke_rounded_rect(x, map_y, w, map_h, 9.0 * s, 1.0, c_border);

        if st.outputs.is_empty() {
            let no_out = vexel_i18n::t("settings.displays.no_outputs");
            text.draw_text(
                canvas,
                &no_out,
                x as i32,
                map_y as i32,
                w as i32,
                map_h as i32,
                TextStyle {
                    font_family: ui_font,
                    size: 12.5 * s,
                    color: c_muted,
                    align: TextAlign::Center,
                    ..Default::default()
                },
            );
        } else {
            // Compute bounding box of logical monitor rects
            let mut min_x = i32::MAX;
            let mut min_y = i32::MAX;
            let mut max_x = i32::MIN;
            let mut max_y = i32::MIN;
            for o in st.outputs {
                min_x = min_x.min(o.x);
                min_y = min_y.min(o.y);
                max_x = max_x.max(o.x + o.logical_width.max(320));
                max_y = max_y.max(o.y + o.logical_height.max(200));
            }
            let span_w = (max_x - min_x).max(1) as f32;
            let span_h = (max_y - min_y).max(1) as f32;
            let pad = 26.0 * s;
            let fit = ((w - pad * 2.0) / span_w).min((map_h - pad * 2.0) / span_h);
            let total_px_w = span_w * fit;
            let total_px_h = span_h * fit;
            let ox = x + (w - total_px_w) * 0.5;
            let oy = map_y + (map_h - total_px_h) * 0.5;

            for (idx, o) in st.outputs.iter().enumerate() {
                let rx = ox + (o.x - min_x) as f32 * fit + 4.0 * s;
                let ry = oy + (o.y - min_y) as f32 * fit + 4.0 * s;
                let rw = (o.logical_width.max(320) as f32 * fit - 8.0 * s).max(80.0 * s);
                let rh = (o.logical_height.max(200) as f32 * fit - 8.0 * s).max(58.0 * s);
                let sel = idx == st.selected_output;
                let hit = SettingsHit::SelectOutput(idx);
                let hov = st.hovered == Some(&hit);

                canvas.fill_rounded_rect(
                    rx,
                    ry,
                    rw,
                    rh,
                    7.0 * s,
                    if sel {
                        c_accent.with_alpha(58)
                    } else if hov {
                        c_accent.with_alpha(28)
                    } else {
                        Color::rgba(0, 0, 0, 75)
                    },
                );
                canvas.stroke_rounded_rect(
                    rx,
                    ry,
                    rw,
                    rh,
                    7.0 * s,
                    if sel { 2.0 * s } else { 1.0 },
                    if sel { c_accent } else { c_border },
                );

                // Monitor badge number + name + primary star + resolution + scale
                let mon_hdr = if o.primary {
                    format!("★ {} ({})", o.name, idx + 1)
                } else {
                    format!("{} ({})", o.name, idx + 1)
                };
                text.draw_text(
                    canvas,
                    &mon_hdr,
                    (rx + 8.0 * s) as i32,
                    (ry + rh * 0.24) as i32,
                    (rw - 16.0 * s) as i32,
                    (20.0 * s) as i32,
                    TextStyle {
                        font_family: ui_font,
                        size: 13.0 * s,
                        bold: true,
                        color: if sel { c_accent } else { c_text },
                        align: TextAlign::Center,
                        ..Default::default()
                    },
                );
                text.draw_text(
                    canvas,
                    &format!("{}×{} @ {:.0}%", o.width, o.height, o.scale * 100.0),
                    (rx + 8.0 * s) as i32,
                    (ry + rh * 0.54) as i32,
                    (rw - 16.0 * s) as i32,
                    (18.0 * s) as i32,
                    TextStyle {
                        font_family: mono_font,
                        monospace: true,
                        size: 11.0 * s,
                        color: c_text_sec,
                        align: TextAlign::Center,
                        ..Default::default()
                    },
                );
                self.push_hit(rx, ry, rw, rh, hit);
            }
        }

        // Selected Monitor Detail, Scale, Rotation, Arrangement & Modes Card
        let det_y = map_y + map_h + 12.0 * s;
        let has_modes = st
            .outputs
            .get(st.selected_output)
            .map(|o| !o.available_modes.is_empty())
            .unwrap_or(false);
        let has_multi = st.outputs.len() > 1;
        let mut det_h = 184.0 * s;
        if has_multi {
            det_h += 42.0 * s;
        }
        if has_modes {
            det_h += 58.0 * s;
        }
        canvas.fill_rounded_rect(x, det_y, w, det_h, 9.0 * s, c_surface);
        canvas.stroke_rounded_rect(x, det_y, w, det_h, 9.0 * s, 1.0, c_border);

        if let Some(out) = st.outputs.get(st.selected_output) {
            let hz = out.refresh_mhz as f32 / 1000.0;
            let override_scale = st.config.output_scales.get(&out.name).copied();
            text.draw_text(
                canvas,
                &vexel_i18n::tf("settings.displays.selected_monitor", &[("name", &out.name)]),
                (x + 14.0 * s) as i32,
                (det_y + 12.0 * s) as i32,
                (w - 190.0 * s).max(120.0 * s) as i32,
                (22.0 * s) as i32,
                TextStyle {
                    font_family: ui_font,
                    size: 14.0 * s,
                    bold: true,
                    color: c_text,
                    align: TextAlign::Left,
                    ..Default::default()
                },
            );
            let prim_hit = SettingsHit::SetOutputPrimary;
            let prim_lbl = if out.primary {
                vexel_i18n::t("settings.displays.primary_active")
            } else {
                vexel_i18n::t("settings.displays.set_primary")
            };
            self.draw_pill_btn(
                canvas, text, s, x + w - 166.0 * s, det_y + 10.0 * s, 152.0 * s, 26.0 * s, &prim_lbl,
                out.primary, st.hovered == Some(&prim_hit), c_surface, c_border, c_ok,
                Color::rgba(15, 18, 24, 255), c_text, ui_font, prim_hit,
            );
            text.draw_text(
                canvas,
                &vexel_i18n::tf(
                    "settings.displays.monitor_metrics",
                    &[
                        ("pw", &out.width.to_string()),
                        ("ph", &out.height.to_string()),
                        ("hz", &vexel_i18n::format_decimal(hz as f64, 1)),
                        ("lw", &out.logical_width.to_string()),
                        ("lh", &out.logical_height.to_string()),
                        ("x", &out.x.to_string()),
                        ("y", &out.y.to_string()),
                    ],
                ),
                (x + 14.0 * s) as i32,
                (det_y + 38.0 * s) as i32,
                (w - 28.0 * s) as i32,
                (18.0 * s) as i32,
                TextStyle {
                    font_family: mono_font,
                    monospace: true,
                    size: 11.0 * s,
                    color: c_text_sec,
                    align: TextAlign::Left,
                    ..Default::default()
                },
            );
            let mode_txt = if let Some(sc) = override_scale {
                vexel_i18n::tf(
                    "settings.displays.override_active",
                    &[("pct", &format!("{:.0}", sc * 100.0))],
                )
            } else {
                vexel_i18n::tf(
                    "settings.displays.scale_global",
                    &[("pct", &format!("{:.0}", out.scale * 100.0))],
                )
            };
            text.draw_text(
                canvas,
                &mode_txt,
                (x + 14.0 * s) as i32,
                (det_y + 62.0 * s) as i32,
                (w - 28.0 * s) as i32,
                (18.0 * s) as i32,
                TextStyle {
                    font_family: ui_font,
                    size: 11.5 * s,
                    color: if override_scale.is_some() { c_ok } else { c_muted },
                    align: TextAlign::Left,
                    ..Default::default()
                },
            );

            let auto_lbl = vexel_i18n::t("settings.displays.auto");
            let opts: [(u32, &str); 7] = [
                (0, &auto_lbl),
                (100, "100%"),
                (115, "115%"),
                (125, "125%"),
                (150, "150%"),
                (175, "175%"),
                (200, "200%"),
            ];
            let mut px = x + 14.0 * s;
            let mut py = det_y + 90.0 * s;
            let ph = 30.0 * s;
            for (val, lbl) in opts {
                let active = match (val, override_scale) {
                    (0, None) => true,
                    (v, Some(sc)) if v > 0 => ((sc * 100.0).round() as u32).abs_diff(v) <= 2,
                    _ => false,
                };
                let hit = SettingsHit::SetOutputScale(val);
                let pw = if val == 0 { 66.0 * s } else { 58.0 * s };
                self.draw_pill_btn(
                    canvas, text, s, px, py, pw, ph, lbl, active, st.hovered == Some(&hit),
                    c_surface, c_border, c_accent, c_accent_txt, c_text, mono_font, hit,
                );
                px += pw + 6.0 * s;
            }

            // Rotation / Transform row
            py += 42.0 * s;
            let rot_lbl = vexel_i18n::t("settings.displays.rotation");
            text.draw_text(
                canvas,
                &rot_lbl,
                (x + 14.0 * s) as i32,
                py as i32,
                (116.0 * s) as i32,
                (28.0 * s) as i32,
                TextStyle {
                    font_family: ui_font,
                    size: 12.0 * s,
                    bold: true,
                    color: c_text_sec,
                    align: TextAlign::Left,
                    ..Default::default()
                },
            );
            let mut rx = x + 134.0 * s;
            for (tr, lbl) in [
                (OutputTransform::Normal, "0°"),
                (OutputTransform::Rotate90, "90°"),
                (OutputTransform::Rotate180, "180°"),
                (OutputTransform::Rotate270, "270°"),
            ] {
                let hit = SettingsHit::SetOutputTransform(tr);
                self.draw_pill_btn(
                    canvas, text, s, rx, py, 56.0 * s, 28.0 * s, lbl, out.transform == tr,
                    st.hovered == Some(&hit), c_surface, c_border, c_accent, c_accent_txt, c_text,
                    mono_font, hit,
                );
                rx += 62.0 * s;
            }

            // Multi-monitor relative positioning row
            if has_multi {
                py += 40.0 * s;
                let arr_lbl = vexel_i18n::t("settings.displays.position");
                text.draw_text(
                    canvas,
                    &arr_lbl,
                    (x + 14.0 * s) as i32,
                    py as i32,
                    (116.0 * s) as i32,
                    (28.0 * s) as i32,
                    TextStyle {
                        font_family: ui_font,
                        size: 12.0 * s,
                        bold: true,
                        color: c_text_sec,
                        align: TextAlign::Left,
                        ..Default::default()
                    },
                );
                let mut ax = x + 134.0 * s;
                let places = [
                    ((-1, 0), vexel_i18n::t("settings.displays.pos_left")),
                    ((1, 0), vexel_i18n::t("settings.displays.pos_right")),
                    ((0, -1), vexel_i18n::t("settings.displays.pos_above")),
                    ((0, 1), vexel_i18n::t("settings.displays.pos_below")),
                    ((0, 0), vexel_i18n::t("settings.displays.pos_reset")),
                ];
                for ((dx, dy), lbl) in places {
                    let hit = SettingsHit::PlaceOutput(dx, dy);
                    let bw = 72.0 * s;
                    self.draw_pill_btn(
                        canvas, text, s, ax, py, bw, 28.0 * s, &lbl, false,
                        st.hovered == Some(&hit), c_surface, c_border, c_accent, c_accent_txt,
                        c_text, ui_font, hit,
                    );
                    ax += bw + 6.0 * s;
                }
            }

            // Available resolutions & refresh rates
            if has_modes {
                py += 40.0 * s;
                let m_lbl = vexel_i18n::t("settings.displays.resolution");
                text.draw_text(
                    canvas,
                    &m_lbl,
                    (x + 14.0 * s) as i32,
                    py as i32,
                    (w - 28.0 * s) as i32,
                    (18.0 * s) as i32,
                    TextStyle {
                        font_family: ui_font,
                        size: 12.0 * s,
                        bold: true,
                        color: c_text_sec,
                        align: TextAlign::Left,
                        ..Default::default()
                    },
                );
                py += 22.0 * s;
                let mut mx = x + 14.0 * s;
                for m in out.available_modes.iter().take(5) {
                    let mw = 114.0 * s;
                    if mx + mw > x + w - 10.0 * s {
                        break;
                    }
                    let is_cur = m.width == out.width
                        && m.height == out.height
                        && (m.refresh_mhz - out.refresh_mhz).abs() <= 1000;
                    let lbl = format!("{}×{} {:.0}Hz", m.width, m.height, m.refresh_mhz as f32 / 1000.0);
                    let hit = SettingsHit::SetOutputMode(m.width, m.height, m.refresh_mhz);
                    self.draw_pill_btn(
                        canvas, text, s, mx, py, mw, 26.0 * s, &lbl, is_cur,
                        st.hovered == Some(&hit), c_surface, c_border, c_accent, c_accent_txt,
                        c_text, mono_font, hit,
                    );
                    mx += mw + 6.0 * s;
                }
            }
        }
        self.track_bottom(det_y + det_h);

        // Card 3: Night-Light (DRM Gamma-LUT) & Variable Refresh Rate (VRR)
        let nl_y = det_y + det_h + 12.0 * s;
        let nl_h = 156.0 * s;
        canvas.fill_rounded_rect(x, nl_y, w, nl_h, 9.0 * s, c_surface);
        canvas.stroke_rounded_rect(x, nl_y, w, nl_h, 9.0 * s, 1.0, c_border);

        text.draw_text(
            canvas,
            &vexel_i18n::tf(
                "settings.displays.night_light_hdr",
                &[("temp", &st.config.night_light_temp_k.to_string())],
            ),
            (x + 14.0 * s) as i32,
            (nl_y + 10.0 * s) as i32,
            (w - 28.0 * s) as i32,
            (20.0 * s) as i32,
            TextStyle {
                font_family: ui_font,
                size: 13.0 * s,
                bold: true,
                color: c_text,
                align: TextAlign::Left,
                ..Default::default()
            },
        );
        text.draw_text_ellipsized(
            canvas,
            &vexel_i18n::t("settings.displays.night_light_desc"),
            (x + 14.0 * s) as i32,
            (nl_y + 30.0 * s) as i32,
            (w - 28.0 * s) as i32,
            (16.0 * s) as i32,
            TextStyle {
                font_family: ui_font,
                size: 10.8 * s,
                color: c_muted,
                align: TextAlign::Left,
                ..Default::default()
            },
        );

        let nl_toggle = SettingsHit::ToggleNightLight;
        let mut nx = x + 14.0 * s;
        let ny1 = nl_y + 52.0 * s;
        let nl_lbl = if st.config.night_light_enabled {
            vexel_i18n::t("settings.displays.night_light_on")
        } else {
            vexel_i18n::t("settings.displays.night_light_off")
        };
        self.draw_pill_btn(
            canvas, text, s, nx, ny1, 134.0 * s, 26.0 * s,
            &nl_lbl,
            st.config.night_light_enabled, st.hovered == Some(&nl_toggle),
            c_surface, c_border, c_accent, c_accent_txt, c_text, ui_font, nl_toggle,
        );
        nx += 142.0 * s;
        for &temp in &[3400u32, 4200, 5000, 6500] {
            let hit = SettingsHit::SetNightLightTemp(temp);
            let lbl = format!("{temp}K");
            self.draw_pill_btn(
                canvas, text, s, nx, ny1, 62.0 * s, 26.0 * s, &lbl,
                st.config.night_light_temp_k == temp, st.hovered == Some(&hit),
                c_surface, c_border, c_accent, c_accent_txt, c_text, mono_font, hit,
            );
            nx += 68.0 * s;
        }

        let ny2 = nl_y + 92.0 * s;
        let vrr_lbl = vexel_i18n::t("settings.displays.vrr_label");
        text.draw_text(
            canvas,
            &vrr_lbl,
            (x + 14.0 * s) as i32,
            ny2 as i32,
            (150.0 * s) as i32,
            (26.0 * s) as i32,
            TextStyle {
                font_family: ui_font,
                size: 11.5 * s,
                bold: true,
                color: c_text_sec,
                align: TextAlign::Left,
                ..Default::default()
            },
        );
        let mut vx = x + 168.0 * s;
        for (mode, lbl) in [
            (VrrMode::Off, vexel_i18n::t("settings.displays.vrr_off")),
            (VrrMode::OnDemand, vexel_i18n::t("settings.displays.vrr_on_demand")),
            (VrrMode::Always, vexel_i18n::t("settings.displays.vrr_always")),
        ] {
            let hit = SettingsHit::SetVrrMode(mode);
            let pw = 92.0 * s;
            self.draw_pill_btn(
                canvas, text, s, vx, ny2, pw, 26.0 * s, &lbl,
                st.config.vrr == mode, st.hovered == Some(&hit),
                c_surface, c_border, c_accent, c_accent_txt, c_text, ui_font, hit,
            );
            vx += pw + 8.0 * s;
        }
        text.draw_text_ellipsized(
            canvas,
            &vexel_i18n::t("settings.displays.vrr_desc"),
            (x + 14.0 * s) as i32,
            (nl_y + 124.0 * s) as i32,
            (w - 28.0 * s) as i32,
            (18.0 * s) as i32,
            TextStyle {
                font_family: ui_font,
                size: 10.8 * s,
                color: c_muted,
                align: TextAlign::Left,
                ..Default::default()
            },
        );
        self.track_bottom(nl_y + nl_h);
    }

    #[allow(clippy::too_many_arguments)]
    fn render_keybinds(
        &mut self,
        canvas: &mut Canvas,
        text: &mut TextEngine,
        s: f32,
        x: f32,
        y: f32,
        w: f32,
        h: f32,
        st: &UiState<'_>,
        new_cmd_input: &mut TextInput,
        c_surface: Color,
        c_border: Color,
        c_accent: Color,
        c_accent_txt: Color,
        c_text: Color,
        c_text_sec: Color,
        c_muted: Color,
        c_warn: Color,
        c_err: Color,
    ) {
        let ui_font = Some(st.theme.typography.ui_font.as_str());
        let mono_font = Some(st.theme.typography.mono_font.as_str());

        let kb_title = vexel_i18n::t("settings.keybinds.title");
        text.draw_text(
            canvas,
            &kb_title,
            x as i32,
            y as i32,
            w as i32,
            (24.0 * s) as i32,
            TextStyle {
                font_family: ui_font,
                size: 18.0 * s,
                bold: true,
                color: c_text,
                align: TextAlign::Left,
                ..Default::default()
            },
        );

        // Quick Add-Keybind Composer Card
        let add_y = y + 34.0 * s;
        let add_h = 74.0 * s;
        canvas.fill_rounded_rect(x, add_y, w, add_h, 8.0 * s, c_surface);
        canvas.stroke_rounded_rect(x, add_y, w, add_h, 8.0 * s, 1.0, c_border);

        let add_hint = vexel_i18n::t("settings.keybinds.add_hint");
        text.draw_text(
            canvas,
            &add_hint,
            (x + 12.0 * s) as i32,
            (add_y + 8.0 * s) as i32,
            (w - 24.0 * s) as i32,
            (16.0 * s) as i32,
            TextStyle {
                font_family: ui_font,
                size: 11.0 * s,
                color: c_muted,
                align: TextAlign::Left,
                ..Default::default()
            },
        );

        let ry = add_y + 32.0 * s;
        let rh = 30.0 * s;
        let cap_new = st.capturing_row == Some(None);

        // 1. Combo capture button
        let combo_w = 148.0 * s;
        let combo_lbl = if cap_new {
            vexel_i18n::t("settings.keybinds.press_key")
        } else if st.new_combo_label.is_empty() {
            vexel_i18n::t("settings.keybinds.choose_combo")
        } else {
            st.new_combo_label.to_string()
        };
        let cap_hit = SettingsHit::StartCaptureNew;
        self.draw_pill_btn(
            canvas,
            text,
            s,
            x + 12.0 * s,
            ry,
            combo_w,
            rh,
            &combo_lbl,
            cap_new,
            st.hovered == Some(&cap_hit),
            c_surface,
            if cap_new { c_warn } else { c_border },
            c_warn,
            Color::rgba(15, 18, 24, 255),
            c_text,
            mono_font,
            cap_hit,
        );

        // 2. Action kind cycler
        let kind_x = x + 12.0 * s + combo_w + 8.0 * s;
        let kind_w = 132.0 * s;
        let kind_hit = SettingsHit::CycleNewActionKind;
        let kind_lbl = st.new_action_kind.label();
        self.draw_pill_btn(
            canvas,
            text,
            s,
            kind_x,
            ry,
            kind_w,
            rh,
            &kind_lbl,
            false,
            st.hovered == Some(&kind_hit),
            c_surface,
            c_border,
            c_accent,
            c_accent_txt,
            c_text,
            ui_font,
            kind_hit,
        );

        // 3. Command input (if Spawn) + Add button
        let add_btn_w = 96.0 * s;
        let add_btn_x = x + w - add_btn_w - 12.0 * s;
        if st.new_action_kind == NewActionKind::Spawn {
            let cmd_x = kind_x + kind_w + 8.0 * s;
            let cmd_w = (add_btn_x - cmd_x - 8.0 * s).max(80.0);
            new_cmd_input.focused = st.new_cmd_focused;
            let ph = vexel_i18n::t("settings.keybinds.cmd_placeholder");
            let draw_res = new_cmd_input.render(
                canvas,
                text,
                cmd_x,
                ry,
                cmd_w,
                rh,
                s,
                st.theme,
                &ph,
                11.5 * s,
                None,
            );
            self.cmd_input_draw = Some(draw_res);
            self.push_hit(cmd_x, ry, cmd_w, rh, SettingsHit::FocusNewCmd);
        }

        let add_hit = SettingsHit::AddKeybind;
        let add_lbl = vexel_i18n::t("settings.keybinds.add_btn");
        self.draw_pill_btn(
            canvas,
            text,
            s,
            add_btn_x,
            ry,
            add_btn_w,
            rh,
            &add_lbl,
            true,
            st.hovered == Some(&add_hit),
            c_accent,
            c_accent,
            c_accent,
            c_accent_txt,
            c_text,
            ui_font,
            add_hit,
        );

        // Scrollable Keybinds Table
        let tbl_y = add_y + add_h + 12.0 * s;
        let tbl_h = (y + h - tbl_y).max(80.0);
        canvas.fill_rounded_rect(x, tbl_y, w, tbl_h, 8.0 * s, c_surface);
        canvas.stroke_rounded_rect(x, tbl_y, w, tbl_h, 8.0 * s, 1.0, c_border);

        let row_h = 32.0 * s;
        let vis = (((tbl_h - 8.0 * s) / row_h).floor() as usize).max(1);
        self.kb_visible_rows = vis;

        let total = st.config.keybinds.len();
        let start = st.kb_scroll.min(total.saturating_sub(vis));
        let end = (start + vis).min(total);

        for (slot, idx) in (start..end).enumerate() {
            let bind = &st.config.keybinds[idx];
            let by = tbl_y + 4.0 * s + slot as f32 * row_h;
            if slot % 2 == 1 {
                canvas.fill_rect_fast(
                    (x + 2.0 * s) as i32,
                    by as i32,
                    (w - 4.0 * s) as i32,
                    row_h as i32,
                    Color::rgba(255, 255, 255, 8),
                );
            }

            let is_capturing = st.capturing_row == Some(Some(idx));
            let combo_txt = if is_capturing {
                vexel_i18n::t("settings.keybinds.press_key")
            } else {
                bind.combo_string()
            };
            let chip_w = 166.0 * s;
            let chip_h = 24.0 * s;
            let chip_y = by + (row_h - chip_h) * 0.5;
            let rec_hit = SettingsHit::RecaptureRow(idx);
            self.draw_pill_btn(
                canvas,
                text,
                s,
                x + 10.0 * s,
                chip_y,
                chip_w,
                chip_h,
                &combo_txt,
                is_capturing,
                st.hovered == Some(&rec_hit),
                Color::rgba(0, 0, 0, 55),
                if is_capturing { c_warn } else { c_border },
                c_warn,
                Color::rgba(15, 18, 24, 255),
                c_text,
                mono_font,
                rec_hit,
            );

            // Action description
            let del_w = 64.0 * s;
            let del_x = x + w - del_w - 18.0 * s;
            let act_x = x + 10.0 * s + chip_w + 14.0 * s;
            let act_w = (del_x - act_x - 10.0 * s).max(60.0);
            let act_desc = describe_action(&bind.action);
            text.draw_text_ellipsized(
                canvas,
                &act_desc,
                act_x as i32,
                by as i32,
                act_w as i32,
                row_h as i32,
                TextStyle {
                    font_family: ui_font,
                    size: 12.0 * s,
                    color: c_text_sec,
                    align: TextAlign::Left,
                    ..Default::default()
                },
            );

            // Delete button
            let del_hit = SettingsHit::DeleteRow(idx);
            let del_hov = st.hovered == Some(&del_hit);
            let del_lbl = vexel_i18n::t("settings.keybinds.delete_short");
            self.draw_pill_btn(
                canvas,
                text,
                s,
                del_x,
                chip_y,
                del_w,
                chip_h,
                &del_lbl,
                false,
                del_hov,
                if del_hov { c_err.with_alpha(180) } else { Color::rgba(0, 0, 0, 35) },
                if del_hov { c_err } else { c_border },
                c_err,
                Color::WHITE,
                if del_hov { Color::WHITE } else { c_muted },
                ui_font,
                del_hit,
            );
        }

        if total > vis {
            let sw = 5.0 * s;
            let sx = x + w - sw - 4.0 * s;
            if let Some(sb) = ScrollbarMetrics::compute(
                sx,
                tbl_y + 4.0 * s,
                sw,
                (tbl_h - 8.0 * s).max(20.0),
                total,
                vis,
                start,
                24.0 * s,
            ) {
                sb.render(canvas, self.hovered_scrollbar, st.dragging_scrollbar, st.theme);
                self.kb_scrollbar = Some(sb);
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    #[allow(dead_code, clippy::too_many_arguments)]
    fn render_audio_net(
        &mut self,
        canvas: &mut Canvas,
        text: &mut TextEngine,
        s: f32,
        x: f32,
        y: f32,
        w: f32,
        _h: f32,
        st: &UiState<'_>,
        c_surface: Color,
        c_border: Color,
        c_accent: Color,
        c_accent_txt: Color,
        c_text: Color,
        c_text_sec: Color,
        c_muted: Color,
        c_ok: Color,
        c_warn: Color,
    ) {
        let ui_font = Some(st.theme.typography.ui_font.as_str());
        let mono_font = Some(st.theme.typography.mono_font.as_str());

        let an_title = vexel_i18n::t("settings.audionet.title");
        text.draw_text(
            canvas,
            &an_title,
            x as i32,
            y as i32,
            (w - 150.0 * s) as i32,
            (26.0 * s) as i32,
            TextStyle {
                font_family: ui_font,
                size: 18.0 * s,
                bold: true,
                color: c_text,
                align: TextAlign::Left,
                ..Default::default()
            },
        );
        let ref_hit = SettingsHit::RefreshAudioNet;
        let ref_lbl = vexel_i18n::t("settings.displays.refresh");
        self.draw_pill_btn(
            canvas,
            text,
            s,
            x + w - 134.0 * s,
            y,
            134.0 * s,
            28.0 * s,
            &ref_lbl,
            false,
            st.hovered == Some(&ref_hit),
            c_surface,
            c_border,
            c_accent,
            c_accent_txt,
            c_text,
            ui_font,
            ref_hit,
        );

        // Audio Card
        let ay = y + 44.0 * s;
        let ah = 112.0 * s;
        canvas.fill_rounded_rect(x, ay, w, ah, 9.0 * s, c_surface);
        canvas.stroke_rounded_rect(x, ay, w, ah, 9.0 * s, 1.0, c_border);

        let vol_lbl = if st.audio_net.muted {
            vexel_i18n::tf(
                "settings.audionet.volume_muted",
                &[("pct", &st.audio_net.volume_pct.to_string())],
            )
        } else {
            vexel_i18n::tf(
                "settings.audionet.volume",
                &[("pct", &st.audio_net.volume_pct.to_string())],
            )
        };
        text.draw_text(
            canvas,
            &vol_lbl,
            (x + 14.0 * s) as i32,
            (ay + 14.0 * s) as i32,
            (w - 160.0 * s) as i32,
            (22.0 * s) as i32,
            TextStyle {
                font_family: ui_font,
                size: 14.0 * s,
                bold: true,
                color: c_text,
                align: TextAlign::Left,
                ..Default::default()
            },
        );

        let mute_hit = SettingsHit::ToggleMute;
        let mute_lbl = if st.audio_net.muted {
            vexel_i18n::t("settings.audionet.unmute")
        } else {
            vexel_i18n::t("settings.audionet.mute")
        };
        self.draw_pill_btn(
            canvas,
            text,
            s,
            x + w - 136.0 * s,
            ay + 14.0 * s,
            122.0 * s,
            28.0 * s,
            &mute_lbl,
            st.audio_net.muted,
            st.hovered == Some(&mute_hit),
            c_surface,
            c_border,
            c_warn,
            Color::rgba(15, 18, 24, 255),
            c_text,
            ui_font,
            mute_hit,
        );

        // Interactive Volume Slider
        let sl_x = x + 14.0 * s;
        let sl_y = ay + 62.0 * s;
        let sl_w = w - 28.0 * s;
        let sl_h = 24.0 * s;
        let track_h = 8.0 * s;
        let track_y = sl_y + (sl_h - track_h) * 0.5;
        let frac = (st.audio_net.volume_pct as f32 / 100.0).clamp(0.0, 1.0);

        canvas.fill_rounded_rect(sl_x, track_y, sl_w, track_h, 4.0 * s, c_border.with_alpha(120));
        if frac > 0.005 {
            canvas.fill_rounded_rect(
                sl_x,
                track_y,
                (sl_w * frac).max(8.0 * s),
                track_h,
                4.0 * s,
                if st.audio_net.muted { c_muted } else { c_accent },
            );
        }
        let knob_r = 9.0 * s;
        let knob_x = sl_x + sl_w * frac - knob_r;
        let knob_y = track_y + track_h * 0.5 - knob_r;
        canvas.fill_rounded_rect(knob_x, knob_y, knob_r * 2.0, knob_r * 2.0, knob_r, c_text);
        self.volume_slider_rect = Some((sl_x, sl_y, sl_w, sl_h));
        self.push_hit(sl_x, sl_y, sl_w, sl_h, SettingsHit::VolumeSlider);

        // Network Card
        let ny = ay + ah + 16.0 * s;
        let nh = 92.0 * s;
        canvas.fill_rounded_rect(x, ny, w, nh, 9.0 * s, c_surface);
        canvas.stroke_rounded_rect(x, ny, w, nh, 9.0 * s, 1.0, c_border);

        let net_hdr = vexel_i18n::t("settings.audionet.network_title");
        text.draw_text(
            canvas,
            &net_hdr,
            (x + 14.0 * s) as i32,
            (ny + 14.0 * s) as i32,
            (w - 180.0 * s) as i32,
            (22.0 * s) as i32,
            TextStyle {
                font_family: ui_font,
                size: 14.0 * s,
                bold: true,
                color: c_text,
                align: TextAlign::Left,
                ..Default::default()
            },
        );
        text.draw_text(
            canvas,
            &st.audio_net.net_label,
            (x + 14.0 * s) as i32,
            (ny + 44.0 * s) as i32,
            (w - 180.0 * s) as i32,
            (20.0 * s) as i32,
            TextStyle {
                font_family: mono_font,
                monospace: true,
                size: 12.0 * s,
                bold: true,
                color: if st.audio_net.net_online { c_ok } else { c_warn },
                align: TextAlign::Left,
            },
        );
        let wifi_hit = SettingsHit::ToggleWifi;
        let wifi_lbl = if st.audio_net.wifi_enabled {
            vexel_i18n::t("settings.audionet.wifi_on")
        } else {
            vexel_i18n::t("settings.audionet.wifi_off")
        };
        self.draw_pill_btn(
            canvas,
            text,
            s,
            x + w - 136.0 * s,
            ny + 30.0 * s,
            122.0 * s,
            32.0 * s,
            &wifi_lbl,
            st.audio_net.wifi_enabled,
            st.hovered == Some(&wifi_hit),
            c_surface,
            c_border,
            c_ok,
            Color::rgba(15, 18, 24, 255),
            c_text,
            ui_font,
            wifi_hit,
        );

        // Quick link to Task Manager
        let ty = ny + nh + 16.0 * s;
        let th = 68.0 * s;
        canvas.fill_rounded_rect(x, ty, w, th, 9.0 * s, c_surface);
        canvas.stroke_rounded_rect(x, ty, w, th, 9.0 * s, 1.0, c_border);
        let res_hint = vexel_i18n::t("settings.audionet.resources_hint");
        text.draw_text(
            canvas,
            &res_hint,
            (x + 14.0 * s) as i32,
            ty as i32,
            (w - 210.0 * s) as i32,
            th as i32,
            TextStyle {
                font_family: ui_font,
                size: 13.0 * s,
                color: c_text_sec,
                align: TextAlign::Left,
                ..Default::default()
            },
        );
        let tm_hit = SettingsHit::OpenTaskMgr;
        let tm_lbl = vexel_i18n::t("settings.audionet.open_taskmgr");
        self.draw_pill_btn(
            canvas,
            text,
            s,
            x + w - 184.0 * s,
            ty + (th - 32.0 * s) * 0.5,
            170.0 * s,
            32.0 * s,
            &tm_lbl,
            false,
            st.hovered == Some(&tm_hit),
            c_accent.with_alpha(48),
            c_accent,
            c_accent,
            c_accent_txt,
            c_text,
            ui_font,
            tm_hit,
        );
    }

    #[allow(clippy::too_many_arguments)]
    fn render_system(
        &mut self,
        canvas: &mut Canvas,
        text: &mut TextEngine,
        s: f32,
        x: f32,
        y: f32,
        w: f32,
        _h: f32,
        st: &UiState<'_>,
        c_surface: Color,
        c_border: Color,
        c_accent: Color,
        c_accent_txt: Color,
        c_text: Color,
        c_text_sec: Color,
        c_muted: Color,
        c_ok: Color,
        c_err: Color,
    ) {
        let ui_font = Some(st.theme.typography.ui_font.as_str());
        let mono_font = Some(st.theme.typography.mono_font.as_str());

        let sys_title = vexel_i18n::t("settings.system.title");
        text.draw_text(
            canvas,
            &sys_title,
            x as i32,
            y as i32,
            w as i32,
            (26.0 * s) as i32,
            TextStyle {
                font_family: ui_font,
                size: 18.0 * s,
                bold: true,
                color: c_text,
                align: TextAlign::Left,
                ..Default::default()
            },
        );

        // Card 1: Language & Region (live i18n/l10n selector)
        let lang_y = y + 34.0 * s;
        let lang_h = 98.0 * s;
        canvas.fill_rounded_rect(x, lang_y, w, lang_h, 9.0 * s, c_surface);
        canvas.stroke_rounded_rect(x, lang_y, w, lang_h, 9.0 * s, 1.0, c_border);

        let cur_meta = vexel_i18n::current_meta();
        let lang_hdr = vexel_i18n::tf(
            "settings.system.language_hdr",
            &[("name", &cur_meta.name), ("code", &cur_meta.code)],
        );
        text.draw_text(
            canvas,
            &lang_hdr,
            (x + 14.0 * s) as i32,
            (lang_y + 10.0 * s) as i32,
            (w - 28.0 * s) as i32,
            (20.0 * s) as i32,
            TextStyle {
                font_family: ui_font,
                size: 13.0 * s,
                bold: true,
                color: c_text,
                align: TextAlign::Left,
                ..Default::default()
            },
        );
        let preview_txt = vexel_i18n::tf(
            "settings.system.language_preview",
            &[
                ("date", &vexel_i18n::format_date(2026, 12, 12)),
                ("time", &vexel_i18n::format_time(14, 30)),
                ("number", &vexel_i18n::format_decimal(12.5, 1)),
            ],
        );
        text.draw_text(
            canvas,
            &preview_txt,
            (x + 14.0 * s) as i32,
            (lang_y + 30.0 * s) as i32,
            (w - 28.0 * s) as i32,
            (16.0 * s) as i32,
            TextStyle {
                font_family: mono_font,
                monospace: true,
                size: 10.5 * s,
                color: c_muted,
                align: TextAlign::Left,
                ..Default::default()
            },
        );

        let mut lx = x + 14.0 * s;
        let ly = lang_y + 54.0 * s;
        let configured_loc = st.config.locale.as_deref().unwrap_or("auto");
        let auto_hit = SettingsHit::SetLocale("auto".to_string());
        let auto_lbl = vexel_i18n::t("settings.system.language_auto");
        let auto_w = 82.0 * s;
        self.draw_pill_btn(
            canvas,
            text,
            s,
            lx,
            ly,
            auto_w,
            28.0 * s,
            &auto_lbl,
            configured_loc.eq_ignore_ascii_case("auto") || configured_loc.is_empty(),
            st.hovered == Some(&auto_hit),
            c_surface,
            c_border,
            c_accent,
            c_accent_txt,
            c_text,
            ui_font,
            auto_hit,
        );
        lx += auto_w + 8.0 * s;

        for loc in vexel_i18n::available_locales() {
            let hit = SettingsHit::SetLocale(loc.code.clone());
            let lbl = format!("{} ({})", loc.name, loc.code);
            let pw = 122.0 * s;
            let active = configured_loc.eq_ignore_ascii_case(&loc.code);
            self.draw_pill_btn(
                canvas,
                text,
                s,
                lx,
                ly,
                pw,
                28.0 * s,
                &lbl,
                active,
                st.hovered == Some(&hit),
                c_surface,
                c_border,
                c_accent,
                c_accent_txt,
                c_text,
                ui_font,
                hit,
            );
            lx += pw + 8.0 * s;
            if lx + pw > x + w - 10.0 * s {
                break;
            }
        }

        // Card 2: Host / About VEXEL DE
        let card_y = lang_y + lang_h + 12.0 * s;
        let rows: Vec<(String, String)> = vec![
            (
                vexel_i18n::t("settings.system.row_desktop"),
                "VEXEL DE 0.1.0 (Rust + Smithay 0.7 Wayland)".into(),
            ),
            (vexel_i18n::t("settings.system.row_os"), st.host.os_name.clone()),
            (vexel_i18n::t("settings.system.row_hostname"), st.host.hostname.clone()),
            (vexel_i18n::t("settings.system.row_kernel"), st.host.kernel.clone()),
            (
                vexel_i18n::t("settings.system.row_cpu"),
                vexel_i18n::tf(
                    "settings.system.cpu_cores",
                    &[
                        ("model", &st.host.cpu_model),
                        ("cores", &st.host.cpu_cores.to_string()),
                    ],
                ),
            ),
            (
                vexel_i18n::t("settings.system.row_ram"),
                format!("{} GiB RAM", vexel_i18n::format_decimal(st.host.ram_total_gib, 1)),
            ),
            (
                vexel_i18n::t("settings.system.row_display"),
                st.host.wayland_display.clone(),
            ),
            (
                vexel_i18n::t("settings.system.row_config"),
                st.config_path.display().to_string(),
            ),
        ];

        let row_h = 24.0 * s;
        let card_h = rows.len() as f32 * row_h + 14.0 * s;
        canvas.fill_rounded_rect(x, card_y, w, card_h, 9.0 * s, c_surface);
        canvas.stroke_rounded_rect(x, card_y, w, card_h, 9.0 * s, 1.0, c_border);

        for (i, (k, v)) in rows.iter().enumerate() {
            let ry = card_y + 7.0 * s + i as f32 * row_h;
            text.draw_text(
                canvas,
                k,
                (x + 14.0 * s) as i32,
                ry as i32,
                (150.0 * s) as i32,
                row_h as i32,
                TextStyle {
                    font_family: ui_font,
                    size: 11.5 * s,
                    bold: true,
                    color: c_muted,
                    align: TextAlign::Left,
                    ..Default::default()
                },
            );
            text.draw_text(
                canvas,
                v,
                (x + 170.0 * s) as i32,
                ry as i32,
                (w - 184.0 * s) as i32,
                row_h as i32,
                TextStyle {
                    font_family: mono_font,
                    monospace: true,
                    size: 11.0 * s,
                    color: if i == 0 { c_ok } else { c_text },
                    align: TextAlign::Left,
                    ..Default::default()
                },
            );
        }

        // Action buttons row
        let act_y = card_y + card_h + 12.0 * s;
        let bh = 32.0 * s;
        let mut bx = x;

        let rel_hit = SettingsHit::ReloadWm;
        let rel_lbl = vexel_i18n::t("settings.system.reload_wm");
        self.draw_pill_btn(
            canvas,
            text,
            s,
            bx,
            act_y,
            162.0 * s,
            bh,
            &rel_lbl,
            false,
            st.hovered == Some(&rel_hit),
            c_surface,
            c_border,
            c_accent,
            c_accent_txt,
            c_text,
            ui_font,
            rel_hit,
        );
        bx += 172.0 * s;

        let dir_hit = SettingsHit::OpenConfigDir;
        let dir_lbl = vexel_i18n::t("settings.system.open_config_dir");
        self.draw_pill_btn(
            canvas,
            text,
            s,
            bx,
            act_y,
            162.0 * s,
            bh,
            &dir_lbl,
            false,
            st.hovered == Some(&dir_hit),
            c_surface,
            c_border,
            c_accent,
            c_accent_txt,
            c_text,
            ui_font,
            dir_hit,
        );
        bx += 172.0 * s;

        let rst_hit = SettingsHit::ResetDefaults;
        let rst_hov = st.hovered == Some(&rst_hit);
        let rst_lbl = vexel_i18n::t("settings.system.reset_defaults");
        self.draw_pill_btn(
            canvas,
            text,
            s,
            bx,
            act_y,
            156.0 * s,
            bh,
            &rst_lbl,
            false,
            rst_hov,
            if rst_hov { c_err.with_alpha(150) } else { c_surface },
            if rst_hov { c_err } else { c_border },
            c_err,
            Color::WHITE,
            if rst_hov { Color::WHITE } else { c_text_sec },
            ui_font,
            rst_hit,
        );

        // Idle Auto-Lock Card
        let idle_y = act_y + bh + 12.0 * s;
        let idle_h = 80.0 * s;
        canvas.fill_rounded_rect(x, idle_y, w, idle_h, 9.0 * s, c_surface);
        canvas.stroke_rounded_rect(x, idle_y, w, idle_h, 9.0 * s, 1.0, c_border);
        let cur_idle = st.config.idle_lock_secs.unwrap_or(0);
        let idle_hdr = if cur_idle == 0 {
            vexel_i18n::t("settings.system.idle_lock_off")
        } else {
            vexel_i18n::tf(
                "settings.system.idle_lock_min",
                &[("mins", &(cur_idle / 60).to_string())],
            )
        };
        text.draw_text(
            canvas,
            &idle_hdr,
            (x + 14.0 * s) as i32,
            (idle_y + 10.0 * s) as i32,
            (w - 28.0 * s) as i32,
            (20.0 * s) as i32,
            TextStyle {
                font_family: ui_font,
                size: 13.0 * s,
                bold: true,
                color: c_text,
                align: TextAlign::Left,
                ..Default::default()
            },
        );
        let idle_presets: [u64; 6] = [0, 120, 300, 600, 900, 1800];
        let mut ix = x + 14.0 * s;
        let iy = idle_y + 40.0 * s;
        for secs in idle_presets {
            let hit = SettingsHit::SetIdleLock(secs);
            let lbl = if secs == 0 {
                vexel_i18n::t("settings.system.idle_off")
            } else {
                vexel_i18n::tf(
                    "settings.system.idle_min_fmt",
                    &[("mins", &(secs / 60).to_string())],
                )
            };
            let pw = 74.0 * s;
            self.draw_pill_btn(
                canvas,
                text,
                s,
                ix,
                iy,
                pw,
                28.0 * s,
                &lbl,
                cur_idle == secs,
                st.hovered == Some(&hit),
                c_surface,
                c_border,
                c_accent,
                c_accent_txt,
                c_text,
                mono_font,
                hit,
            );
            ix += pw + 8.0 * s;
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn render_input(
        &mut self,
        canvas: &mut Canvas,
        text: &mut TextEngine,
        s: f32,
        x: f32,
        y: f32,
        w: f32,
        _h: f32,
        st: &UiState<'_>,
        c_surface: Color,
        c_border: Color,
        c_accent: Color,
        c_accent_txt: Color,
        c_text: Color,
        c_text_sec: Color,
        c_muted: Color,
    ) {
        let ui_font = Some(st.theme.typography.ui_font.as_str());
        let mono_font = Some(st.theme.typography.mono_font.as_str());

        let in_title = vexel_i18n::t("settings.input.title");
        text.draw_text(
            canvas,
            &in_title,
            x as i32,
            y as i32,
            w as i32,
            (26.0 * s) as i32,
            TextStyle {
                font_family: ui_font,
                size: 18.0 * s,
                bold: true,
                color: c_text,
                align: TextAlign::Left,
                ..Default::default()
            },
        );
        let in_sub = vexel_i18n::t("settings.input.subtitle");
        text.draw_text(
            canvas,
            &in_sub,
            x as i32,
            (y + 26.0 * s) as i32,
            w as i32,
            (18.0 * s) as i32,
            TextStyle {
                font_family: ui_font,
                size: 11.5 * s,
                color: c_muted,
                align: TextAlign::Left,
                ..Default::default()
            },
        );

        // Card 1: Keyboard XKB
        let kb_y = y + 54.0 * s;
        let kb_h = 188.0 * s;
        canvas.fill_rounded_rect(x, kb_y, w, kb_h, 8.0 * s, c_surface);
        canvas.stroke_rounded_rect(x, kb_y, w, kb_h, 8.0 * s, 1.0, c_border);

        let kb = &st.config.input.keyboard;
        let active_lbl = if kb.variant.is_empty() {
            kb.layout.clone()
        } else {
            format!("{} ({})", kb.layout, kb.variant)
        };
        text.draw_text(
            canvas,
            &vexel_i18n::tf("settings.input.keyboard_hdr", &[("active", &active_lbl)]),
            (x + 14.0 * s) as i32,
            (kb_y + 12.0 * s) as i32,
            (w - 28.0 * s) as i32,
            (20.0 * s) as i32,
            TextStyle {
                font_family: ui_font,
                size: 13.0 * s,
                bold: true,
                color: c_text,
                align: TextAlign::Left,
                ..Default::default()
            },
        );
        text.draw_text_ellipsized(
            canvas,
            &vexel_i18n::t("settings.input.keyboard_desc"),
            (x + 14.0 * s) as i32,
            (kb_y + 32.0 * s) as i32,
            (w - 28.0 * s) as i32,
            (16.0 * s) as i32,
            TextStyle {
                font_family: ui_font,
                size: 10.8 * s,
                color: c_muted,
                align: TextAlign::Left,
                ..Default::default()
            },
        );

        let layouts: &[(&str, &str, &str)] = &[
            ("us", "altgr-intl", "US AltGr-Intl"),
            ("de,us", "", "DE + US"),
            ("de", "", "Deutsch (DE)"),
            ("us", "", "English (US)"),
        ];
        let mut lx = x + 14.0 * s;
        let ly = kb_y + 56.0 * s;
        for &(lay, var, lbl) in layouts {
            let hit = SettingsHit::SetKbLayout(lay, var);
            let pw = 108.0 * s;
            let active = kb.layout == lay && kb.variant == var;
            self.draw_pill_btn(
                canvas, text, s, lx, ly, pw, 28.0 * s, lbl,
                active, st.hovered == Some(&hit),
                c_surface, c_border, c_accent, c_accent_txt, c_text, ui_font, hit,
            );
            lx += pw + 8.0 * s;
        }

        // Repeat delay & rate steppers + Caps Lock -> Escape option
        let row2_y = kb_y + 102.0 * s;
        text.draw_text(
            canvas,
            &vexel_i18n::tf(
                "settings.input.repeat_delay",
                &[("ms", &kb.repeat_delay.to_string())],
            ),
            (x + 14.0 * s) as i32,
            row2_y as i32,
            (230.0 * s) as i32,
            (26.0 * s) as i32,
            TextStyle {
                font_family: mono_font,
                monospace: true,
                size: 11.5 * s,
                color: c_text_sec,
                align: TextAlign::Left,
                ..Default::default()
            },
        );
        let d_minus = SettingsHit::StepRepeatDelay(-50);
        let d_plus = SettingsHit::StepRepeatDelay(50);
        self.draw_pill_btn(
            canvas, text, s, x + 252.0 * s, row2_y, 34.0 * s, 26.0 * s, "-",
            false, st.hovered == Some(&d_minus), c_surface, c_border, c_accent, c_accent_txt, c_text, mono_font, d_minus,
        );
        self.draw_pill_btn(
            canvas, text, s, x + 292.0 * s, row2_y, 34.0 * s, 26.0 * s, "+",
            false, st.hovered == Some(&d_plus), c_surface, c_border, c_accent, c_accent_txt, c_text, mono_font, d_plus,
        );

        let caps_esc_on = kb.options.split(',').any(|o| o.trim() == "caps:escape");
        let caps_hit = SettingsHit::ToggleCapsEscape;
        let caps_lbl = if caps_esc_on {
            vexel_i18n::t("settings.input.caps_esc_on")
        } else {
            vexel_i18n::t("settings.input.caps_esc_off")
        };
        self.draw_pill_btn(
            canvas,
            text,
            s,
            x + 340.0 * s,
            row2_y,
            156.0 * s,
            26.0 * s,
            &caps_lbl,
            caps_esc_on,
            st.hovered == Some(&caps_hit),
            c_surface,
            c_border,
            c_accent,
            c_accent_txt,
            c_text,
            ui_font,
            caps_hit,
        );

        let row3_y = kb_y + 140.0 * s;
        text.draw_text(
            canvas,
            &vexel_i18n::tf(
                "settings.input.repeat_rate",
                &[("rate", &kb.repeat_rate.to_string())],
            ),
            (x + 14.0 * s) as i32,
            row3_y as i32,
            (230.0 * s) as i32,
            (26.0 * s) as i32,
            TextStyle {
                font_family: mono_font,
                monospace: true,
                size: 11.5 * s,
                color: c_text_sec,
                align: TextAlign::Left,
                ..Default::default()
            },
        );
        let r_minus = SettingsHit::StepRepeatRate(-5);
        let r_plus = SettingsHit::StepRepeatRate(5);
        self.draw_pill_btn(
            canvas, text, s, x + 252.0 * s, row3_y, 34.0 * s, 26.0 * s, "-",
            false, st.hovered == Some(&r_minus), c_surface, c_border, c_accent, c_accent_txt, c_text, mono_font, r_minus,
        );
        self.draw_pill_btn(
            canvas, text, s, x + 292.0 * s, row3_y, 34.0 * s, 26.0 * s, "+",
            false, st.hovered == Some(&r_plus), c_surface, c_border, c_accent, c_accent_txt, c_text, mono_font, r_plus,
        );

        // Card 2: Pointer / Touchpad (libinput)
        let ptr_y = kb_y + kb_h + 14.0 * s;
        let ptr_h = 174.0 * s;
        canvas.fill_rounded_rect(x, ptr_y, w, ptr_h, 8.0 * s, c_surface);
        canvas.stroke_rounded_rect(x, ptr_y, w, ptr_h, 8.0 * s, 1.0, c_border);

        let ptr = &st.config.input.pointer;
        let ptr_hdr = vexel_i18n::t("settings.input.pointer_hdr");
        text.draw_text(
            canvas,
            &ptr_hdr,
            (x + 14.0 * s) as i32,
            (ptr_y + 12.0 * s) as i32,
            (w - 28.0 * s) as i32,
            (20.0 * s) as i32,
            TextStyle {
                font_family: ui_font,
                size: 13.0 * s,
                bold: true,
                color: c_text,
                align: TextAlign::Left,
                ..Default::default()
            },
        );
        text.draw_text_ellipsized(
            canvas,
            &vexel_i18n::t("settings.input.pointer_desc"),
            (x + 14.0 * s) as i32,
            (ptr_y + 32.0 * s) as i32,
            (w - 28.0 * s) as i32,
            (16.0 * s) as i32,
            TextStyle {
                font_family: ui_font,
                size: 10.8 * s,
                color: c_muted,
                align: TextAlign::Left,
                ..Default::default()
            },
        );

        let toggles: [(SettingsHit, String, bool); 3] = [
            (
                SettingsHit::ToggleTapToClick,
                if ptr.tap_to_click {
                    vexel_i18n::t("settings.input.tap_on")
                } else {
                    vexel_i18n::t("settings.input.tap_off")
                },
                ptr.tap_to_click,
            ),
            (
                SettingsHit::ToggleNaturalScroll,
                if ptr.natural_scroll {
                    vexel_i18n::t("settings.input.natural_on")
                } else {
                    vexel_i18n::t("settings.input.natural_off")
                },
                ptr.natural_scroll,
            ),
            (
                SettingsHit::ToggleFlatAccel,
                if ptr.flat_accel {
                    vexel_i18n::t("settings.input.profile_flat")
                } else {
                    vexel_i18n::t("settings.input.profile_adaptive")
                },
                ptr.flat_accel,
            ),
        ];
        let mut tx = x + 14.0 * s;
        let ty = ptr_y + 56.0 * s;
        for (hit, lbl, active) in toggles {
            let pw = 148.0 * s;
            self.draw_pill_btn(
                canvas, text, s, tx, ty, pw, 30.0 * s, &lbl,
                active, st.hovered == Some(&hit), c_surface, c_border, c_accent, c_accent_txt, c_text, ui_font, hit,
            );
            tx += pw + 8.0 * s;
        }

        let sp_y = ptr_y + 108.0 * s;
        text.draw_text(
            canvas,
            &vexel_i18n::tf(
                "settings.input.pointer_speed",
                &[("speed", &format!("{:+.2}", ptr.accel_speed))],
            ),
            (x + 14.0 * s) as i32,
            sp_y as i32,
            (230.0 * s) as i32,
            (28.0 * s) as i32,
            TextStyle {
                font_family: mono_font,
                monospace: true,
                size: 11.5 * s,
                color: c_text_sec,
                align: TextAlign::Left,
                ..Default::default()
            },
        );
        let sp_minus = SettingsHit::StepAccelSpeed(-10);
        let sp_zero = SettingsHit::StepAccelSpeed(0);
        let sp_plus = SettingsHit::StepAccelSpeed(10);
        self.draw_pill_btn(
            canvas, text, s, x + 252.0 * s, sp_y, 36.0 * s, 28.0 * s, "-",
            false, st.hovered == Some(&sp_minus), c_surface, c_border, c_accent, c_accent_txt, c_text, mono_font, sp_minus,
        );
        self.draw_pill_btn(
            canvas, text, s, x + 294.0 * s, sp_y, 56.0 * s, 28.0 * s, "0.0",
            ptr.accel_speed.abs() < 0.01, st.hovered == Some(&sp_zero), c_surface, c_border, c_accent, c_accent_txt, c_text, mono_font, sp_zero,
        );
        self.draw_pill_btn(
            canvas, text, s, x + 356.0 * s, sp_y, 36.0 * s, 28.0 * s, "+",
            false, st.hovered == Some(&sp_plus), c_surface, c_border, c_accent, c_accent_txt, c_text, mono_font, sp_plus,
        );
    }

    #[allow(clippy::too_many_arguments)]
    fn render_desktop(
        &mut self,
        canvas: &mut Canvas,
        text: &mut TextEngine,
        s: f32,
        x: f32,
        y: f32,
        w: f32,
        _h: f32,
        st: &UiState<'_>,
        c_surface: Color,
        c_border: Color,
        c_accent: Color,
        c_accent_txt: Color,
        c_text: Color,
        c_text_sec: Color,
        c_muted: Color,
        c_err: Color,
    ) {
        let ui_font = Some(st.theme.typography.ui_font.as_str());
        let mono_font = Some(st.theme.typography.mono_font.as_str());

        let desk_title = vexel_i18n::t("settings.desktop.title");
        text.draw_text(
            canvas,
            &desk_title,
            x as i32,
            y as i32,
            w as i32,
            (26.0 * s) as i32,
            TextStyle {
                font_family: ui_font,
                size: 18.0 * s,
                bold: true,
                color: c_text,
                align: TextAlign::Left,
                ..Default::default()
            },
        );
        let desk_sub = vexel_i18n::t("settings.desktop.subtitle");
        text.draw_text(
            canvas,
            &desk_sub,
            x as i32,
            (y + 26.0 * s) as i32,
            w as i32,
            (18.0 * s) as i32,
            TextStyle {
                font_family: ui_font,
                size: 11.5 * s,
                color: c_muted,
                align: TextAlign::Left,
                ..Default::default()
            },
        );

        // Card 1: Focus & Virtual Desktops
        let c1_y = y + 54.0 * s;
        let c1_h = 152.0 * s;
        canvas.fill_rounded_rect(x, c1_y, w, c1_h, 8.0 * s, c_surface);
        canvas.stroke_rounded_rect(x, c1_y, w, c1_h, 8.0 * s, 1.0, c_border);

        let ffm_hit = SettingsHit::ToggleFocusFollowsMouse;
        let ffm_lbl = if st.config.focus_follows_mouse {
            vexel_i18n::t("settings.desktop.ffm_on")
        } else {
            vexel_i18n::t("settings.desktop.ffm_off")
        };
        self.draw_pill_btn(
            canvas, text, s, x + 14.0 * s, c1_y + 14.0 * s, 270.0 * s, 30.0 * s, &ffm_lbl,
            st.config.focus_follows_mouse, st.hovered == Some(&ffm_hit),
            c_surface, c_border, c_accent, c_accent_txt, c_text, ui_font, ffm_hit,
        );
        text.draw_text_ellipsized(
            canvas,
            &vexel_i18n::t("settings.desktop.ffm_desc"),
            (x + 14.0 * s) as i32,
            (c1_y + 48.0 * s) as i32,
            (w - 28.0 * s) as i32,
            (16.0 * s) as i32,
            TextStyle {
                font_family: ui_font,
                size: 10.8 * s,
                color: c_muted,
                align: TextAlign::Left,
                ..Default::default()
            },
        );

        text.draw_text(
            canvas,
            &vexel_i18n::tf(
                "settings.desktop.virtual_desktops",
                &[("count", &st.config.desktops.to_string())],
            ),
            (x + 14.0 * s) as i32,
            (c1_y + 78.0 * s) as i32,
            (170.0 * s) as i32,
            (28.0 * s) as i32,
            TextStyle {
                font_family: ui_font,
                size: 12.5 * s,
                bold: true,
                color: c_text,
                align: TextAlign::Left,
                ..Default::default()
            },
        );
        let mut dx = x + 190.0 * s;
        for &cnt in &[1u8, 2, 4, 6, 8, 9] {
            let hit = SettingsHit::SetDesktopCount(cnt);
            let lbl = cnt.to_string();
            self.draw_pill_btn(
                canvas, text, s, dx, c1_y + 78.0 * s, 38.0 * s, 28.0 * s, &lbl,
                st.config.desktops == cnt, st.hovered == Some(&hit),
                c_surface, c_border, c_accent, c_accent_txt, c_text, mono_font, hit,
            );
            dx += 44.0 * s;
        }
        text.draw_text_ellipsized(
            canvas,
            &vexel_i18n::t("settings.desktop.desktops_desc"),
            (x + 14.0 * s) as i32,
            (c1_y + 114.0 * s) as i32,
            (w - 28.0 * s) as i32,
            (18.0 * s) as i32,
            TextStyle {
                font_family: ui_font,
                size: 10.8 * s,
                color: c_muted,
                align: TextAlign::Left,
                ..Default::default()
            },
        );

        // Card 1b: Taskbar Configuration
        let tb_y = c1_y + c1_h + 14.0 * s;
        let tb_h = 166.0 * s;
        canvas.fill_rounded_rect(x, tb_y, w, tb_h, 8.0 * s, c_surface);
        canvas.stroke_rounded_rect(x, tb_y, w, tb_h, 8.0 * s, 1.0, c_border);

        let tb_hdr = vexel_i18n::t("settings.desktop.taskbar_hdr");
        text.draw_text(
            canvas,
            &tb_hdr,
            (x + 14.0 * s) as i32,
            (tb_y + 12.0 * s) as i32,
            (w - 28.0 * s) as i32,
            (20.0 * s) as i32,
            TextStyle {
                font_family: ui_font,
                size: 13.0 * s,
                bold: true,
                color: c_text,
                align: TextAlign::Left,
                ..Default::default()
            },
        );

        let tb = &st.config.taskbar;
        let half_w = ((w - 38.0 * s) * 0.5).max(160.0 * s);
        let row1_y = tb_y + 40.0 * s;
        let row2_y = tb_y + 76.0 * s;
        let row3_y = tb_y + 114.0 * s;

        let desk_btn_lbl = if tb.show_desktops {
            vexel_i18n::t("settings.desktop.tb_desktops_on")
        } else {
            vexel_i18n::t("settings.desktop.tb_desktops_off")
        };
        let hit_tb_desk = SettingsHit::ToggleTaskbarDesktops;
        self.draw_pill_btn(
            canvas, text, s, x + 14.0 * s, row1_y, half_w, 28.0 * s, &desk_btn_lbl,
            tb.show_desktops, st.hovered == Some(&hit_tb_desk),
            c_surface, c_border, c_accent, c_accent_txt, c_text, ui_font, hit_tb_desk,
        );

        let tele_btn_lbl = if tb.show_telemetry {
            vexel_i18n::t("settings.desktop.tb_telemetry_on")
        } else {
            vexel_i18n::t("settings.desktop.tb_telemetry_off")
        };
        let hit_tb_tele = SettingsHit::ToggleTaskbarTelemetry;
        self.draw_pill_btn(
            canvas, text, s, x + 24.0 * s + half_w, row1_y, half_w, 28.0 * s, &tele_btn_lbl,
            tb.show_telemetry, st.hovered == Some(&hit_tb_tele),
            c_surface, c_border, c_accent, c_accent_txt, c_text, ui_font, hit_tb_tele,
        );

        let third_w = ((w - 48.0 * s) / 3.0).max(110.0 * s);
        let search_lbl = if tb.show_search {
            vexel_i18n::t("settings.desktop.tb_search_on")
        } else {
            vexel_i18n::t("settings.desktop.tb_search_off")
        };
        let hit_tb_search = SettingsHit::ToggleTaskbarSearch;
        self.draw_pill_btn(
            canvas, text, s, x + 14.0 * s, row2_y, third_w, 28.0 * s, &search_lbl,
            tb.show_search, st.hovered == Some(&hit_tb_search),
            c_surface, c_border, c_accent, c_accent_txt, c_text, ui_font, hit_tb_search,
        );

        let date_lbl = if tb.show_date {
            vexel_i18n::t("settings.desktop.tb_date_on")
        } else {
            vexel_i18n::t("settings.desktop.tb_date_off")
        };
        let hit_tb_date = SettingsHit::ToggleTaskbarDate;
        self.draw_pill_btn(
            canvas, text, s, x + 24.0 * s + third_w, row2_y, third_w, 28.0 * s, &date_lbl,
            tb.show_date, st.hovered == Some(&hit_tb_date),
            c_surface, c_border, c_accent, c_accent_txt, c_text, ui_font, hit_tb_date,
        );

        let sliver_lbl = if tb.show_desktop_sliver {
            vexel_i18n::t("settings.desktop.tb_sliver_on")
        } else {
            vexel_i18n::t("settings.desktop.tb_sliver_off")
        };
        let hit_tb_sliver = SettingsHit::ToggleTaskbarSliver;
        self.draw_pill_btn(
            canvas, text, s, x + 34.0 * s + third_w * 2.0, row2_y, third_w, 28.0 * s, &sliver_lbl,
            tb.show_desktop_sliver, st.hovered == Some(&hit_tb_sliver),
            c_surface, c_border, c_accent, c_accent_txt, c_text, ui_font, hit_tb_sliver,
        );

        let kb_lbl = vexel_i18n::t("settings.desktop.tb_kb_layout");
        text.draw_text(
            canvas,
            &kb_lbl,
            (x + 14.0 * s) as i32,
            row3_y as i32,
            (190.0 * s) as i32,
            (28.0 * s) as i32,
            TextStyle {
                font_family: ui_font,
                size: 12.0 * s,
                bold: true,
                color: c_text_sec,
                align: TextAlign::Left,
                ..Default::default()
            },
        );
        let kb_modes = [
            (KeyboardLayoutVisibility::Auto, vexel_i18n::t("settings.desktop.tb_kb_auto")),
            (KeyboardLayoutVisibility::Always, vexel_i18n::t("settings.desktop.tb_kb_always")),
            (KeyboardLayoutVisibility::Never, vexel_i18n::t("settings.desktop.tb_kb_never")),
        ];
        let mut kx = x + 210.0 * s;
        for (mode, lbl) in kb_modes {
            let hit = SettingsHit::SetTaskbarKbLayout(mode);
            let kw = 96.0 * s;
            self.draw_pill_btn(
                canvas, text, s, kx, row3_y, kw, 28.0 * s, &lbl,
                tb.show_keyboard_layout == mode, st.hovered == Some(&hit),
                c_surface, c_border, c_accent, c_accent_txt, c_text, ui_font, hit,
            );
            kx += kw + 8.0 * s;
        }
        self.content_raw_bottom = self.content_raw_bottom.max(tb_y + tb_h);

        // Card 2: Window Rules (dynamically sized, scrollable via page scroll)
        let c2_y = tb_y + tb_h + 14.0 * s;
        let rules_rows = st.config.window_rules.len().max(1);
        let c2_h = (88.0 + rules_rows as f32 * 30.0).max(160.0) * s;
        canvas.fill_rounded_rect(x, c2_y, w, c2_h, 8.0 * s, c_surface);
        canvas.stroke_rounded_rect(x, c2_y, w, c2_h, 8.0 * s, 1.0, c_border);

        text.draw_text(
            canvas,
            &vexel_i18n::tf(
                "settings.desktop.window_rules",
                &[("count", &st.config.window_rules.len().to_string())],
            ),
            (x + 14.0 * s) as i32,
            (c2_y + 12.0 * s) as i32,
            (w - 28.0 * s) as i32,
            (20.0 * s) as i32,
            TextStyle {
                font_family: ui_font,
                size: 13.0 * s,
                bold: true,
                color: c_text,
                align: TextAlign::Left,
                ..Default::default()
            },
        );

        let presets: [(u8, &str); 3] = [
            (0, "+ pavucontrol (Center)"),
            (1, "+ vexel-taskmgr (Desk 2)"),
            (2, "+ vexel-clip (Sticky)"),
        ];
        let mut px = x + 14.0 * s;
        let py = c2_y + 40.0 * s;
        for (pid, lbl) in presets {
            let hit = SettingsHit::AddPresetRule(pid);
            let pw = 152.0 * s;
            self.draw_pill_btn(
                canvas, text, s, px, py, pw, 26.0 * s, lbl,
                false, st.hovered == Some(&hit), c_surface, c_border, c_accent, c_accent_txt, c_text, mono_font, hit,
            );
            px += pw + 8.0 * s;
        }

        let mut ry = c2_y + 78.0 * s;
        if st.config.window_rules.is_empty() {
            let no_rules = vexel_i18n::t("settings.desktop.no_rules");
            text.draw_text(
                canvas,
                &no_rules,
                (x + 14.0 * s) as i32,
                ry as i32,
                (w - 28.0 * s) as i32,
                (24.0 * s) as i32,
                TextStyle {
                    font_family: ui_font,
                    size: 11.5 * s,
                    color: c_muted,
                    align: TextAlign::Left,
                    ..Default::default()
                },
            );
        } else {
            for (idx, rule) in st.config.window_rules.iter().enumerate() {
                let summary = describe_window_rule(rule);
                text.draw_text(
                    canvas,
                    &summary,
                    (x + 16.0 * s) as i32,
                    ry as i32,
                    (w - 64.0 * s) as i32,
                    (26.0 * s) as i32,
                    TextStyle {
                        font_family: mono_font,
                        monospace: true,
                        size: 11.0 * s,
                        color: c_text_sec,
                        align: TextAlign::Left,
                        ..Default::default()
                    },
                );
                let del_hit = SettingsHit::DeleteWindowRule(idx);
                self.draw_pill_btn(
                    canvas, text, s, x + w - 42.0 * s, ry, 28.0 * s, 24.0 * s, "×",
                    false, st.hovered == Some(&del_hit), c_surface, c_border, c_err, c_accent_txt, c_err, mono_font, del_hit,
                );
                ry += 30.0 * s;
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn render_fonts(
        &mut self,
        canvas: &mut Canvas,
        text: &mut TextEngine,
        s: f32,
        x: f32,
        y: f32,
        w: f32,
        _h: f32,
        st: &UiState<'_>,
        c_surface: Color,
        c_border: Color,
        c_accent: Color,
        c_accent_txt: Color,
        c_text: Color,
        c_text_sec: Color,
        c_muted: Color,
    ) {
        let ui_font = Some(st.theme.typography.ui_font.as_str());
        let mono_font = Some(st.theme.typography.mono_font.as_str());

        let title = vexel_i18n::t("settings.fonts.title");
        text.draw_text(
            canvas,
            &title,
            x as i32,
            y as i32,
            w as i32,
            (26.0 * s) as i32,
            TextStyle {
                font_family: ui_font,
                size: 18.0 * s,
                bold: true,
                color: c_text,
                align: TextAlign::Left,
                ..Default::default()
            },
        );
        let sub = vexel_i18n::t("settings.fonts.subtitle");
        text.draw_text(
            canvas,
            &sub,
            x as i32,
            (y + 25.0 * s) as i32,
            w as i32,
            (18.0 * s) as i32,
            TextStyle {
                font_family: ui_font,
                size: 11.2 * s,
                color: c_muted,
                align: TextAlign::Left,
                ..Default::default()
            },
        );

        let cur_ui_font = st
            .config
            .fonts
            .ui_font
            .as_deref()
            .unwrap_or(&st.theme.typography.ui_font);
        let cur_mono_font = st
            .config
            .fonts
            .mono_font
            .as_deref()
            .unwrap_or(&st.theme.typography.mono_font);

        // Card 1: Global UI Font (Sans-Serif)
        let c1_y = y + 48.0 * s;
        let card_h = 166.0 * s;
        self.render_font_picker_card(
            canvas,
            text,
            s,
            x,
            c1_y,
            w,
            card_h,
            &vexel_i18n::t("settings.fonts.ui_font_hdr"),
            &vexel_i18n::t("settings.fonts.theme_default"),
            &vexel_i18n::t("settings.fonts.ui_preview"),
            st.config.fonts.ui_font.as_deref(),
            cur_ui_font,
            st.config.fonts.ui_size,
            st.theme.typography.base_size,
            st.ui_fonts,
            st.ui_font_page,
            false,
            st,
            c_surface,
            c_border,
            c_accent,
            c_accent_txt,
            c_text,
            c_text_sec,
            c_muted,
        );

        // Card 2: Global Monospace Font (Terminal & Code)
        let c2_y = c1_y + card_h + 12.0 * s;
        self.render_font_picker_card(
            canvas,
            text,
            s,
            x,
            c2_y,
            w,
            card_h,
            &vexel_i18n::t("settings.fonts.mono_font_hdr"),
            &vexel_i18n::t("settings.fonts.theme_default"),
            &vexel_i18n::t("settings.fonts.mono_preview"),
            st.config.fonts.mono_font.as_deref(),
            cur_mono_font,
            st.config.fonts.mono_size,
            st.theme.typography.mono_size,
            st.mono_fonts,
            st.mono_font_page,
            true,
            st,
            c_surface,
            c_border,
            c_accent,
            c_accent_txt,
            c_text,
            c_text_sec,
            c_muted,
        );

        // Card 3: Info + Reset to Theme defaults
        let c3_y = c2_y + card_h + 12.0 * s;
        let c3_h = 56.0 * s;
        canvas.fill_rounded_rect(x, c3_y, w, c3_h, 9.0 * s, c_surface);
        canvas.stroke_rounded_rect(x, c3_y, w, c3_h, 9.0 * s, 1.0, c_border);

        let rst_w = 156.0 * s;
        let rst_h = 28.0 * s;
        let rst_x = x + w - rst_w - 14.0 * s;
        let rst_y = c3_y + (c3_h - rst_h) * 0.5;
        let hint = vexel_i18n::t("settings.fonts.reset_hint");
        text.draw_text(
            canvas,
            &hint,
            (x + 14.0 * s) as i32,
            c3_y as i32,
            (w - rst_w - 38.0 * s) as i32,
            c3_h as i32,
            TextStyle {
                font_family: ui_font,
                size: 11.2 * s,
                color: c_text_sec,
                align: TextAlign::Left,
                ..Default::default()
            },
        );
        let rst_hit = SettingsHit::ResetFonts;
        let rst_lbl = vexel_i18n::t("settings.fonts.reset_btn");
        self.draw_pill_btn(
            canvas,
            text,
            s,
            rst_x,
            rst_y,
            rst_w,
            rst_h,
            &rst_lbl,
            false,
            st.hovered == Some(&rst_hit),
            c_surface,
            c_border,
            c_accent,
            c_accent_txt,
            c_text,
            mono_font,
            rst_hit,
        );
    }

    #[allow(clippy::too_many_arguments)]
    fn render_font_picker_card(
        &mut self,
        canvas: &mut Canvas,
        text: &mut TextEngine,
        s: f32,
        x: f32,
        y: f32,
        w: f32,
        h: f32,
        header: &str,
        default_lbl: &str,
        preview_txt: &str,
        configured: Option<&str>,
        effective: &str,
        configured_size: Option<f32>,
        effective_size: f32,
        fonts: &[String],
        page: usize,
        is_mono: bool,
        st: &UiState<'_>,
        c_surface: Color,
        c_border: Color,
        c_accent: Color,
        c_accent_txt: Color,
        c_text: Color,
        c_text_sec: Color,
        c_muted: Color,
    ) {
        let ui_font = Some(st.theme.typography.ui_font.as_str());
        let mono_font = Some(st.theme.typography.mono_font.as_str());
        canvas.fill_rounded_rect(x, y, w, h, 9.0 * s, c_surface);
        canvas.stroke_rounded_rect(x, y, w, h, 9.0 * s, 1.0, c_border);

        let hdr_text = format!("{header}  ·  {effective}");
        text.draw_text(
            canvas,
            &hdr_text,
            (x + 14.0 * s) as i32,
            (y + 10.0 * s) as i32,
            (w - 260.0 * s).max(120.0) as i32,
            (22.0 * s) as i32,
            TextStyle {
                font_family: ui_font,
                size: 13.0 * s,
                bold: true,
                color: c_text,
                align: TextAlign::Left,
                ..Default::default()
            },
        );

        // Right-aligned size controls (Auto / - / 13.0pt / +) + pagination
        let mut rx = x + w - 12.0 * s;
        let ctrl_y = y + 9.0 * s;
        let ctrl_h = 24.0 * s;

        let per_page = 7usize;
        let total_pages = fonts.len().div_ceil(per_page).max(1);
        let cur_page = page.min(total_pages.saturating_sub(1));

        if total_pages > 1 {
            rx -= 24.0 * s;
            let next_hit = if is_mono {
                SettingsHit::PageMonoFonts(1)
            } else {
                SettingsHit::PageUiFonts(1)
            };
            self.draw_pill_btn(
                canvas, text, s, rx, ctrl_y, 24.0 * s, ctrl_h, "›", false,
                st.hovered == Some(&next_hit), c_surface, c_border, c_accent, c_accent_txt, c_text, mono_font, next_hit,
            );
            rx -= 36.0 * s;
            let pg_lbl = format!("{}/{}", cur_page + 1, total_pages);
            text.draw_text(
                canvas,
                &pg_lbl,
                rx as i32,
                ctrl_y as i32,
                (34.0 * s) as i32,
                ctrl_h as i32,
                TextStyle {
                    font_family: mono_font,
                    monospace: true,
                    size: 10.0 * s,
                    color: c_muted,
                    align: TextAlign::Center,
                    ..Default::default()
                },
            );
            rx -= 26.0 * s;
            let prev_hit = if is_mono {
                SettingsHit::PageMonoFonts(-1)
            } else {
                SettingsHit::PageUiFonts(-1)
            };
            self.draw_pill_btn(
                canvas, text, s, rx, ctrl_y, 24.0 * s, ctrl_h, "‹", false,
                st.hovered == Some(&prev_hit), c_surface, c_border, c_accent, c_accent_txt, c_text, mono_font, prev_hit,
            );
            rx -= 10.0 * s;
        }

        // Size + / readout / - / Auto
        rx -= 24.0 * s;
        let plus_hit = if is_mono {
            SettingsHit::StepGlobalMonoSize(5)
        } else {
            SettingsHit::StepGlobalUiSize(5)
        };
        self.draw_pill_btn(
            canvas, text, s, rx, ctrl_y, 24.0 * s, ctrl_h, "+", false,
            st.hovered == Some(&plus_hit), c_surface, c_border, c_accent, c_accent_txt, c_text, mono_font, plus_hit,
        );
        rx -= 52.0 * s;
        let sz_val = configured_size.unwrap_or(effective_size);
        let sz_lbl = format!("{sz_val:.1}pt");
        text.draw_text(
            canvas,
            &sz_lbl,
            rx as i32,
            ctrl_y as i32,
            (50.0 * s) as i32,
            ctrl_h as i32,
            TextStyle {
                font_family: mono_font,
                monospace: true,
                size: 10.8 * s,
                bold: configured_size.is_some(),
                color: if configured_size.is_some() { c_accent } else { c_text_sec },
                align: TextAlign::Center,
            },
        );
        rx -= 26.0 * s;
        let minus_hit = if is_mono {
            SettingsHit::StepGlobalMonoSize(-5)
        } else {
            SettingsHit::StepGlobalUiSize(-5)
        };
        self.draw_pill_btn(
            canvas, text, s, rx, ctrl_y, 24.0 * s, ctrl_h, "−", false,
            st.hovered == Some(&minus_hit), c_surface, c_border, c_accent, c_accent_txt, c_text, mono_font, minus_hit,
        );
        rx -= 46.0 * s;
        let auto_hit = if is_mono {
            SettingsHit::StepGlobalMonoSize(0)
        } else {
            SettingsHit::StepGlobalUiSize(0)
        };
        let auto_lbl = vexel_i18n::t("settings.fonts.size_auto");
        self.draw_pill_btn(
            canvas, text, s, rx, ctrl_y, 42.0 * s, ctrl_h, &auto_lbl, configured_size.is_none(),
            st.hovered == Some(&auto_hit), c_surface, c_border, c_accent, c_accent_txt, c_text, ui_font, auto_hit,
        );

        // 2x4 grid of clickable font pills (slot 0 = Theme Default, slots 1..=7 = page slice)
        let grid_y = y + 42.0 * s;
        let cols = 4usize;
        let gap = 7.0 * s;
        let pill_w = (w - 28.0 * s - gap * (cols as f32 - 1.0)) / cols as f32;
        let pill_h = 28.0 * s;

        let start = cur_page * per_page;
        let slice = &fonts[start.min(fonts.len())..(start + per_page).min(fonts.len())];

        let mut items: Vec<(Option<String>, String)> = Vec::with_capacity(8);
        items.push((None, default_lbl.to_string()));
        for f in slice {
            items.push((Some(f.clone()), f.clone()));
        }

        for (idx, (val, lbl)) in items.into_iter().enumerate() {
            let col = idx % cols;
            let row = idx / cols;
            let bx = x + 14.0 * s + col as f32 * (pill_w + gap);
            let by = grid_y + row as f32 * (pill_h + 6.0 * s);
            let active = configured == val.as_deref();
            let hit = if is_mono {
                SettingsHit::SetGlobalMonoFont(val.clone())
            } else {
                SettingsHit::SetGlobalUiFont(val.clone())
            };
            self.draw_pill_btn(
                canvas,
                text,
                s,
                bx,
                by,
                pill_w,
                pill_h,
                &lbl,
                active,
                st.hovered == Some(&hit),
                c_surface,
                c_border,
                c_accent,
                c_accent_txt,
                c_text,
                ui_font,
                hit,
            );
        }

        // Live preview strip rendered in the selected font & size
        let prev_y = y + 114.0 * s;
        let prev_h = 40.0 * s;
        let bg_box = Color::from_hex_or(&st.theme.colors.bg, Color::rgba(18, 21, 29, 255));
        canvas.fill_rounded_rect(x + 14.0 * s, prev_y, w - 28.0 * s, prev_h, 6.0 * s, bg_box);
        canvas.stroke_rounded_rect(x + 14.0 * s, prev_y, w - 28.0 * s, prev_h, 6.0 * s, 1.0, c_border);
        text.draw_text(
            canvas,
            preview_txt,
            (x + 24.0 * s) as i32,
            prev_y as i32,
            (w - 48.0 * s) as i32,
            prev_h as i32,
            TextStyle {
                font_family: Some(effective),
                monospace: is_mono,
                size: (sz_val.clamp(9.0, 20.0) * s),
                bold: false,
                color: c_text,
                align: TextAlign::Left,
            },
        );
    }

    #[allow(clippy::too_many_arguments)]
    fn render_terminal(
        &mut self,
        canvas: &mut Canvas,
        text: &mut TextEngine,
        s: f32,
        x: f32,
        y: f32,
        w: f32,
        _h: f32,
        st: &UiState<'_>,
        c_surface: Color,
        c_border: Color,
        c_accent: Color,
        c_accent_txt: Color,
        c_text: Color,
        c_text_sec: Color,
        c_muted: Color,
    ) {
        let ui_font = Some(st.theme.typography.ui_font.as_str());
        let mono_font = Some(st.theme.typography.mono_font.as_str());
        let tcfg = &st.config.terminal;
        let eff_term_font = tcfg
            .font_family
            .as_deref()
            .filter(|f| !f.trim().is_empty())
            .or(st.config.fonts.mono_font.as_deref())
            .unwrap_or(&st.theme.typography.mono_font);

        let title = vexel_i18n::t("settings.terminal.title");
        text.draw_text(
            canvas,
            &title,
            x as i32,
            y as i32,
            (w - 110.0 * s) as i32,
            (24.0 * s) as i32,
            TextStyle {
                font_family: ui_font,
                size: 18.0 * s,
                bold: true,
                color: c_text,
                align: TextAlign::Left,
                ..Default::default()
            },
        );
        let rst_hit = SettingsHit::ResetTerminal;
        let rst_lbl = vexel_i18n::t("settings.terminal.reset_btn");
        self.draw_pill_btn(
            canvas, text, s, x + w - 92.0 * s, y, 92.0 * s, 24.0 * s, &rst_lbl, false,
            st.hovered == Some(&rst_hit), c_surface, c_border, c_accent, c_accent_txt, c_text, ui_font, rst_hit,
        );
        let sub = vexel_i18n::t("settings.terminal.subtitle");
        text.draw_text(
            canvas,
            &sub,
            x as i32,
            (y + 24.0 * s) as i32,
            w as i32,
            (16.0 * s) as i32,
            TextStyle {
                font_family: ui_font,
                size: 11.0 * s,
                color: c_muted,
                align: TextAlign::Left,
                ..Default::default()
            },
        );

        // Card 1: Live Mini-Terminal Preview
        let prev_y = y + 44.0 * s;
        let prev_h = 104.0 * s;
        let (p_bg, p_fg, p_tab, p_acc, p_green, p_blue, p_yellow, p_cur) =
            terminal_preview_colors(tcfg.theme.as_deref(), st.theme);
        // Subtle backing behind semi-transparent terminal preview so opacity is visibly felt
        canvas.fill_rounded_rect(x, prev_y, w, prev_h, 9.0 * s, c_accent.with_alpha(44));
        let bg_alpha = (tcfg.opacity.clamp(0.50, 1.00) * 255.0).round() as u8;
        canvas.fill_rounded_rect(x, prev_y, w, prev_h, 9.0 * s, p_bg.with_alpha(bg_alpha));
        canvas.fill_rounded_rect(x, prev_y, w, 22.0 * s, 9.0 * s, p_tab);
        canvas.stroke_rounded_rect(x, prev_y, w, prev_h, 9.0 * s, 1.0, c_border);

        let tab_lbl = format!(
            "Shell 1  ·  {}  ·  {:.1}pt  ·  {}%  ·  pad {}px",
            eff_term_font,
            tcfg.font_size,
            (tcfg.opacity * 100.0).round() as u32,
            tcfg.padding
        );
        text.draw_text(
            canvas,
            &tab_lbl,
            (x + 12.0 * s) as i32,
            prev_y as i32,
            (w - 24.0 * s) as i32,
            (22.0 * s) as i32,
            TextStyle {
                font_family: Some(eff_term_font),
                monospace: true,
                size: 10.0 * s,
                color: p_fg.with_alpha(190),
                align: TextAlign::Left,
                ..Default::default()
            },
        );

        let pad_px = (tcfg.padding.clamp(0, 24) as f32) * s * 0.75;
        let tx = x + 10.0 * s + pad_px;
        let ty = prev_y + 24.0 * s + (pad_px * 0.35);
        let p_sz = (tcfg.font_size.clamp(9.0, 16.0) * s).min(15.0 * s);
        let row_step = (p_sz * 1.25 * tcfg.line_height.clamp(0.85, 1.5)).min(24.0 * s);

        text.draw_text(
            canvas,
            "ml@vexel",
            tx as i32,
            ty as i32,
            (96.0 * s) as i32,
            row_step as i32,
            TextStyle {
                font_family: Some(eff_term_font),
                monospace: true,
                size: p_sz,
                bold: true,
                color: p_green,
                align: TextAlign::Left,
            },
        );
        text.draw_text(
            canvas,
            "~/Code/vexel-de",
            (tx + 82.0 * s) as i32,
            ty as i32,
            (160.0 * s) as i32,
            row_step as i32,
            TextStyle {
                font_family: Some(eff_term_font),
                monospace: true,
                size: p_sz,
                bold: false,
                color: p_blue,
                align: TextAlign::Left,
            },
        );
        text.draw_text(
            canvas,
            "$ cargo test --workspace",
            (tx + 226.0 * s) as i32,
            ty as i32,
            (w - 260.0 * s).max(120.0) as i32,
            row_step as i32,
            TextStyle {
                font_family: Some(eff_term_font),
                monospace: true,
                size: p_sz,
                bold: false,
                color: p_fg,
                align: TextAlign::Left,
            },
        );

        let line2_y = ty + row_step;
        if line2_y + row_step <= prev_y + prev_h - 4.0 * s {
            text.draw_text(
                canvas,
                "   Compiling vexel-term v0.1.0  ·  17 passed; 0 failed",
                tx as i32,
                line2_y as i32,
                (w - 24.0 * s - pad_px) as i32,
                row_step as i32,
                TextStyle {
                    font_family: Some(eff_term_font),
                    monospace: true,
                    size: p_sz,
                    bold: false,
                    color: p_yellow,
                    align: TextAlign::Left,
                },
            );
        }

        let line3_y = ty + row_step * 2.0;
        if line3_y + p_sz <= prev_y + prev_h - 2.0 * s {
            let prompt3 = "$ _";
            let prompt_prefix = "$ ";
            let pref_style = TextStyle {
                font_family: Some(eff_term_font),
                monospace: true,
                size: p_sz,
                bold: false,
                color: p_acc,
                align: TextAlign::Left,
            };
            let pref_w = text.measure_width(prompt_prefix, pref_style);
            text.draw_text(
                canvas,
                prompt_prefix,
                tx as i32,
                line3_y as i32,
                (40.0 * s) as i32,
                row_step as i32,
                pref_style,
            );
            let cx = (tx + pref_w + 1.0 * s) as i32;
            let cy = (line3_y + 2.0 * s) as i32;
            let cw = (p_sz * 0.62).round().max(6.0) as i32;
            let ch = (row_step - 4.0 * s).round().max(10.0) as i32;
            match tcfg.cursor_style {
                CursorStyle::Block => canvas.fill_rect_fast(cx, cy, cw, ch, p_cur),
                CursorStyle::Beam => {
                    canvas.fill_rect_fast(cx, cy, (2.0 * s).round().max(2.0) as i32, ch, p_cur)
                }
                CursorStyle::Underline => {
                    let th = (2.0 * s).round().max(2.0) as i32;
                    canvas.fill_rect_fast(cx, cy + ch - th, cw, th, p_cur);
                }
            }
            let _ = prompt3;
        }

        // Card 2: Terminal Color Scheme (12 presets in 2x6 grid)
        let c2_y = prev_y + prev_h + 10.0 * s;
        let c2_h = 100.0 * s;
        canvas.fill_rounded_rect(x, c2_y, w, c2_h, 9.0 * s, c_surface);
        canvas.stroke_rounded_rect(x, c2_y, w, c2_h, 9.0 * s, 1.0, c_border);

        let th_hdr = vexel_i18n::t("settings.terminal.theme_hdr");
        text.draw_text(
            canvas,
            &th_hdr,
            (x + 14.0 * s) as i32,
            (c2_y + 8.0 * s) as i32,
            (w - 28.0 * s) as i32,
            (18.0 * s) as i32,
            TextStyle {
                font_family: ui_font,
                size: 12.5 * s,
                bold: true,
                color: c_text,
                align: TextAlign::Left,
                ..Default::default()
            },
        );

        let sys_lbl = vexel_i18n::t("settings.terminal.theme_system");
        let term_themes: [(Option<&str>, &str, &str); 12] = [
            (None, &sys_lbl, &st.theme.colors.accent),
            (Some("slate-carbon"), "Slate Carbon", "#4c8bf5"),
            (Some("catppuccin-mocha"), "Mocha", "#cba6f7"),
            (Some("catppuccin-macchiato"), "Macchiato", "#c6a0f6"),
            (Some("catppuccin-frappe"), "Frappé", "#ca9ee6"),
            (Some("catppuccin-latte"), "Latte", "#8839ef"),
            (Some("tokyo-night"), "Tokyo Night", "#7aa2f7"),
            (Some("gruvbox-dark"), "Gruvbox", "#fe8019"),
            (Some("nord"), "Nord", "#88c0d0"),
            (Some("dracula"), "Dracula", "#bd93f9"),
            (Some("one-dark"), "One Dark", "#61afef"),
            (Some("crisp-daylight"), "Daylight", "#2563eb"),
        ];
        let t_cols = 6usize;
        let t_gap = 6.0 * s;
        let t_pw = (w - 28.0 * s - t_gap * (t_cols as f32 - 1.0)) / t_cols as f32;
        let t_ph = 28.0 * s;
        for (i, (id, lbl, dot_hex)) in term_themes.iter().enumerate() {
            let col = i % t_cols;
            let row = i / t_cols;
            let bx = x + 14.0 * s + col as f32 * (t_pw + t_gap);
            let by = c2_y + 32.0 * s + row as f32 * (t_ph + 6.0 * s);
            let active = tcfg.theme.as_deref() == *id;
            let hit = SettingsHit::SetTermTheme(id.map(str::to_string));
            let hov = st.hovered == Some(&hit);
            let bg = if active {
                c_accent
            } else if hov {
                c_accent.with_alpha(55)
            } else {
                c_surface
            };
            canvas.fill_rounded_rect(bx, by, t_pw, t_ph, 6.0 * s, bg);
            canvas.stroke_rounded_rect(
                bx,
                by,
                t_pw,
                t_ph,
                6.0 * s,
                1.0,
                if active || hov { c_accent } else { c_border },
            );
            let dot_col = Color::from_hex_or(dot_hex, c_accent);
            canvas.fill_rounded_rect(
                bx + 7.0 * s,
                by + (t_ph - 8.0 * s) * 0.5,
                8.0 * s,
                8.0 * s,
                4.0 * s,
                if active { c_accent_txt } else { dot_col },
            );
            text.draw_text(
                canvas,
                lbl,
                (bx + 19.0 * s) as i32,
                by as i32,
                (t_pw - 23.0 * s) as i32,
                t_ph as i32,
                TextStyle {
                    font_family: ui_font,
                    size: 10.8 * s,
                    bold: active,
                    color: if active { c_accent_txt } else { c_text },
                    align: TextAlign::Left,
                    ..Default::default()
                },
            );
            self.push_hit(bx, by, t_pw, t_ph, hit);
        }

        // Card 3: Terminal Font Family Override
        let c3_y = c2_y + c2_h + 10.0 * s;
        let c3_h = 96.0 * s;
        canvas.fill_rounded_rect(x, c3_y, w, c3_h, 9.0 * s, c_surface);
        canvas.stroke_rounded_rect(x, c3_y, w, c3_h, 9.0 * s, 1.0, c_border);

        let tf_hdr = format!(
            "{}  ·  {}",
            vexel_i18n::t("settings.terminal.font_hdr"),
            eff_term_font
        );
        text.draw_text(
            canvas,
            &tf_hdr,
            (x + 14.0 * s) as i32,
            (c3_y + 8.0 * s) as i32,
            (w - 130.0 * s).max(160.0) as i32,
            (18.0 * s) as i32,
            TextStyle {
                font_family: ui_font,
                size: 12.5 * s,
                bold: true,
                color: c_text,
                align: TextAlign::Left,
                ..Default::default()
            },
        );

        let per_page = 7usize;
        let total_pages = st.mono_fonts.len().div_ceil(per_page).max(1);
        let cur_page = st.term_font_page.min(total_pages.saturating_sub(1));
        if total_pages > 1 {
            let mut rx = x + w - 12.0 * s;
            let py = c3_y + 6.0 * s;
            let ph = 22.0 * s;
            rx -= 24.0 * s;
            let next_hit = SettingsHit::PageTermFonts(1);
            self.draw_pill_btn(
                canvas, text, s, rx, py, 24.0 * s, ph, "›", false,
                st.hovered == Some(&next_hit), c_surface, c_border, c_accent, c_accent_txt, c_text, mono_font, next_hit,
            );
            rx -= 34.0 * s;
            text.draw_text(
                canvas,
                &format!("{}/{}", cur_page + 1, total_pages),
                rx as i32,
                py as i32,
                (32.0 * s) as i32,
                ph as i32,
                TextStyle {
                    font_family: mono_font,
                    monospace: true,
                    size: 10.0 * s,
                    color: c_muted,
                    align: TextAlign::Center,
                    ..Default::default()
                },
            );
            rx -= 26.0 * s;
            let prev_hit = SettingsHit::PageTermFonts(-1);
            self.draw_pill_btn(
                canvas, text, s, rx, py, 24.0 * s, ph, "‹", false,
                st.hovered == Some(&prev_hit), c_surface, c_border, c_accent, c_accent_txt, c_text, mono_font, prev_hit,
            );
        }

        let start = cur_page * per_page;
        let slice = &st.mono_fonts[start.min(st.mono_fonts.len())..(start + per_page).min(st.mono_fonts.len())];
        let mut f_items: Vec<(Option<String>, String)> = Vec::with_capacity(8);
        f_items.push((None, vexel_i18n::t("settings.terminal.font_inherit")));
        for f in slice {
            f_items.push((Some(f.clone()), f.clone()));
        }
        let f_cols = 4usize;
        let f_gap = 7.0 * s;
        let f_pw = (w - 28.0 * s - f_gap * (f_cols as f32 - 1.0)) / f_cols as f32;
        let f_ph = 26.0 * s;
        for (i, (val, lbl)) in f_items.into_iter().enumerate() {
            let col = i % f_cols;
            let row = i / f_cols;
            let bx = x + 14.0 * s + col as f32 * (f_pw + f_gap);
            let by = c3_y + 32.0 * s + row as f32 * (f_ph + 6.0 * s);
            let active = tcfg.font_family.as_deref() == val.as_deref();
            let hit = SettingsHit::SetTermFont(val.clone());
            self.draw_pill_btn(
                canvas,
                text,
                s,
                bx,
                by,
                f_pw,
                f_ph,
                &lbl,
                active,
                st.hovered == Some(&hit),
                c_surface,
                c_border,
                c_accent,
                c_accent_txt,
                c_text,
                ui_font,
                hit,
            );
        }

        // Card 4: Font Size, Line Height, Cursor Style, Padding, Opacity, Bold=Bright
        let c4_y = c3_y + c3_h + 10.0 * s;
        let c4_h = 148.0 * s;
        canvas.fill_rounded_rect(x, c4_y, w, c4_h, 9.0 * s, c_surface);
        canvas.stroke_rounded_rect(x, c4_y, w, c4_h, 9.0 * s, 1.0, c_border);

        let bh = 26.0 * s;

        // Row 1: Font size + Line height
        let r1_y = c4_y + 12.0 * s;
        let sz_lbl = vexel_i18n::t("settings.terminal.size_label");
        text.draw_text(
            canvas, &sz_lbl, (x + 14.0 * s) as i32, r1_y as i32, (62.0 * s) as i32, bh as i32,
            TextStyle { font_family: ui_font, size: 11.5 * s, bold: true, color: c_text_sec, align: TextAlign::Left, ..Default::default() },
        );
        let mut px = x + 72.0 * s;
        self.draw_pill_btn(
            canvas, text, s, px, r1_y, 26.0 * s, bh, "−", false,
            st.hovered == Some(&SettingsHit::StepTermFontSize(-5)), c_surface, c_border, c_accent, c_accent_txt, c_text, mono_font,
            SettingsHit::StepTermFontSize(-5),
        );
        px += 30.0 * s;
        for (tenths, lbl) in [(100u32, "10"), (115, "11.5"), (125, "12.5"), (140, "14"), (160, "16")] {
            let active = ((tcfg.font_size * 10.0).round() as u32).abs_diff(tenths) <= 2;
            let hit = SettingsHit::SetTermFontSize(tenths);
            let pw = 42.0 * s;
            self.draw_pill_btn(
                canvas, text, s, px, r1_y, pw, bh, lbl, active,
                st.hovered == Some(&hit), c_surface, c_border, c_accent, c_accent_txt, c_text, mono_font, hit,
            );
            px += pw + 4.0 * s;
        }
        self.draw_pill_btn(
            canvas, text, s, px, r1_y, 26.0 * s, bh, "+", false,
            st.hovered == Some(&SettingsHit::StepTermFontSize(5)), c_surface, c_border, c_accent, c_accent_txt, c_text, mono_font,
            SettingsHit::StepTermFontSize(5),
        );

        // Right half Row 1: Line height
        let mid_x = x + w * 0.54;
        let lh_lbl = vexel_i18n::t("settings.terminal.line_height_label");
        text.draw_text(
            canvas, &lh_lbl, mid_x as i32, r1_y as i32, (82.0 * s) as i32, bh as i32,
            TextStyle { font_family: ui_font, size: 11.5 * s, bold: true, color: c_text_sec, align: TextAlign::Left, ..Default::default() },
        );
        let mut lx = mid_x + 84.0 * s;
        for (h_val, lbl) in [(95u32, "0.95×"), (100, "1.0×"), (110, "1.1×"), (120, "1.2×"), (135, "1.35×")] {
            let pw = 44.0 * s;
            if lx + pw > x + w - 10.0 * s {
                break;
            }
            let active = ((tcfg.line_height * 100.0).round() as u32).abs_diff(h_val) <= 2;
            let hit = SettingsHit::SetTermLineHeight(h_val);
            self.draw_pill_btn(
                canvas, text, s, lx, r1_y, pw, bh, lbl, active,
                st.hovered == Some(&hit), c_surface, c_border, c_accent, c_accent_txt, c_text, mono_font, hit,
            );
            lx += pw + 4.0 * s;
        }

        // Row 2: Cursor Style + Bold=Bright toggle
        let r2_y = c4_y + 58.0 * s;
        let cur_lbl = vexel_i18n::t("settings.terminal.cursor_label");
        text.draw_text(
            canvas, &cur_lbl, (x + 14.0 * s) as i32, r2_y as i32, (62.0 * s) as i32, bh as i32,
            TextStyle { font_family: ui_font, size: 11.5 * s, bold: true, color: c_text_sec, align: TextAlign::Left, ..Default::default() },
        );
        let mut cx_btn = x + 72.0 * s;
        for (style, key) in [
            (CursorStyle::Block, "settings.terminal.cursor_block"),
            (CursorStyle::Beam, "settings.terminal.cursor_beam"),
            (CursorStyle::Underline, "settings.terminal.cursor_underline"),
        ] {
            let lbl = vexel_i18n::t(key);
            let hit = SettingsHit::SetTermCursorStyle(style);
            let pw = 84.0 * s;
            self.draw_pill_btn(
                canvas, text, s, cx_btn, r2_y, pw, bh, &lbl, tcfg.cursor_style == style,
                st.hovered == Some(&hit), c_surface, c_border, c_accent, c_accent_txt, c_text, ui_font, hit,
            );
            cx_btn += pw + 6.0 * s;
        }

        let bb_hit = SettingsHit::ToggleTermBoldBright;
        let bb_lbl = if tcfg.bold_is_bright {
            vexel_i18n::t("settings.terminal.bold_bright_on")
        } else {
            vexel_i18n::t("settings.terminal.bold_bright_off")
        };
        self.draw_pill_btn(
            canvas, text, s, mid_x, r2_y, (x + w - 14.0 * s - mid_x).min(176.0 * s), bh, &bb_lbl,
            tcfg.bold_is_bright, st.hovered == Some(&bb_hit), c_surface, c_border, c_accent, c_accent_txt, c_text, ui_font, bb_hit,
        );

        // Row 3: Padding + Opacity
        let r3_y = c4_y + 104.0 * s;
        let pad_lbl = vexel_i18n::t("settings.terminal.padding_label");
        text.draw_text(
            canvas, &pad_lbl, (x + 14.0 * s) as i32, r3_y as i32, (62.0 * s) as i32, bh as i32,
            TextStyle { font_family: ui_font, size: 11.5 * s, bold: true, color: c_text_sec, align: TextAlign::Left, ..Default::default() },
        );
        let mut pdx = x + 72.0 * s;
        for pad in [0i32, 6, 10, 14, 20] {
            let hit = SettingsHit::SetTermPadding(pad);
            let pw = 46.0 * s;
            self.draw_pill_btn(
                canvas, text, s, pdx, r3_y, pw, bh, &format!("{pad}px"), tcfg.padding == pad,
                st.hovered == Some(&hit), c_surface, c_border, c_accent, c_accent_txt, c_text, mono_font, hit,
            );
            pdx += pw + 5.0 * s;
        }

        let op_lbl = vexel_i18n::t("settings.terminal.opacity_label");
        text.draw_text(
            canvas, &op_lbl, mid_x as i32, r3_y as i32, (82.0 * s) as i32, bh as i32,
            TextStyle { font_family: ui_font, size: 11.5 * s, bold: true, color: c_text_sec, align: TextAlign::Left, ..Default::default() },
        );
        let mut opx = mid_x + 84.0 * s;
        let cur_op_pct = (tcfg.opacity * 100.0).round() as u32;
        for pct in [80u32, 85, 90, 95, 100] {
            let pw = 44.0 * s;
            if opx + pw > x + w - 10.0 * s {
                break;
            }
            let hit = SettingsHit::SetTermOpacity(pct);
            self.draw_pill_btn(
                canvas, text, s, opx, r3_y, pw, bh, &format!("{pct}%"), cur_op_pct.abs_diff(pct) <= 2,
                st.hovered == Some(&hit), c_surface, c_border, c_accent, c_accent_txt, c_text, mono_font, hit,
            );
            opx += pw + 4.0 * s;
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn draw_pill_btn(
        &mut self,
        canvas: &mut Canvas,
        text: &mut TextEngine,
        s: f32,
        x: f32,
        y: f32,
        w: f32,
        h: f32,
        label: &str,
        active: bool,
        hovered: bool,
        base_bg: Color,
        border: Color,
        accent: Color,
        accent_txt: Color,
        fg: Color,
        font: Option<&str>,
        hit: SettingsHit,
    ) {
        let bg = if active {
            accent
        } else if hovered {
            accent.with_alpha(55)
        } else {
            base_bg
        };
        let bcol = if active || hovered { accent } else { border };
        canvas.fill_rounded_rect(x, y, w, h, 6.0 * s, bg);
        canvas.stroke_rounded_rect(x, y, w, h, 6.0 * s, 1.0, bcol);
        text.draw_text(
            canvas,
            label,
            (x + 4.0 * s) as i32,
            y as i32,
            (w - 8.0 * s) as i32,
            h as i32,
            TextStyle {
                font_family: font,
                monospace: false,
                size: 11.5 * s,
                bold: active,
                color: if active { accent_txt } else { fg },
                align: TextAlign::Center,
            },
        );
        self.push_hit(x, y, w, h, hit);
    }
}

fn terminal_preview_colors(
    preset: Option<&str>,
    theme: &Theme,
) -> (Color, Color, Color, Color, Color, Color, Color, Color) {
    let hex = |s: &str| Color::from_hex_or(s, Color::WHITE);
    match preset.map(|s| s.to_ascii_lowercase()).as_deref() {
        Some("catppuccin-mocha") => (
            hex("#1e1e2e"), hex("#cdd6f4"), hex("#11111b"), hex("#cba6f7"),
            hex("#a6e3a1"), hex("#89b4fa"), hex("#f9e2af"), hex("#f5e0dc"),
        ),
        Some("catppuccin-macchiato") => (
            hex("#24273a"), hex("#cad3f5"), hex("#181926"), hex("#c6a0f6"),
            hex("#a6da95"), hex("#8aadf4"), hex("#eed49f"), hex("#f4dbd6"),
        ),
        Some("catppuccin-frappe") => (
            hex("#303446"), hex("#c6d0f5"), hex("#232634"), hex("#ca9ee6"),
            hex("#a6d189"), hex("#8caaee"), hex("#e5c890"), hex("#f2d5cf"),
        ),
        Some("catppuccin-latte") => (
            hex("#eff1f5"), hex("#4c4f69"), hex("#dce0e8"), hex("#8839ef"),
            hex("#40a02b"), hex("#1e66f5"), hex("#df8e1d"), hex("#dc8a78"),
        ),
        Some("tokyo-night") => (
            hex("#1a1b26"), hex("#c0caf5"), hex("#16161e"), hex("#7aa2f7"),
            hex("#9ece6a"), hex("#7aa2f7"), hex("#e0af68"), hex("#7aa2f7"),
        ),
        Some("gruvbox-dark") => (
            hex("#282828"), hex("#ebdbb2"), hex("#1d2021"), hex("#fe8019"),
            hex("#b8bb26"), hex("#83a598"), hex("#fabd2f"), hex("#fabd2f"),
        ),
        Some("nord") => (
            hex("#2e3440"), hex("#eceff4"), hex("#242933"), hex("#88c0d0"),
            hex("#a3be8c"), hex("#81a1c1"), hex("#ebcb8b"), hex("#88c0d0"),
        ),
        Some("dracula") => (
            hex("#282a36"), hex("#f8f8f2"), hex("#1e1f29"), hex("#bd93f9"),
            hex("#50fa7b"), hex("#8be9fd"), hex("#f1fa8c"), hex("#bd93f9"),
        ),
        Some("one-dark") => (
            hex("#282c34"), hex("#abb2bf"), hex("#21252b"), hex("#61afef"),
            hex("#98c379"), hex("#61afef"), hex("#e5c07b"), hex("#528bff"),
        ),
        Some("slate-carbon") => (
            hex("#14171f"), hex("#e8ecf4"), hex("#111319"), hex("#4c8bf5"),
            hex("#3fcf8e"), hex("#5c9cf8"), hex("#ebb052"), hex("#4c8bf5"),
        ),
        Some("crisp-daylight") => (
            hex("#f8fafc"), hex("#1e293b"), hex("#e2e8f0"), hex("#2563eb"),
            hex("#168a56"), hex("#2563eb"), hex("#b57212"), hex("#2563eb"),
        ),
        _ => (
            hex(&theme.colors.bg),
            hex(&theme.colors.text_primary),
            hex(&theme.colors.taskbar),
            hex(&theme.colors.accent),
            hex(&theme.colors.ok),
            hex(&theme.colors.info),
            hex(&theme.colors.warn),
            hex(&theme.colors.accent),
        ),
    }
}

fn describe_action(action: &BindAction) -> String {
    match action {
        BindAction::Spawn(cmd) => vexel_i18n::tf("settings.keybinds.desc_spawn", &[("cmd", cmd)]),
        BindAction::Snap(z) => match z {
            SnapZone::Left => vexel_i18n::t("settings.keybinds.desc_snap_left"),
            SnapZone::Right => vexel_i18n::t("settings.keybinds.desc_snap_right"),
            SnapZone::Maximize => vexel_i18n::t("settings.keybinds.desc_snap_max"),
            SnapZone::TopLeft => vexel_i18n::t("settings.keybinds.desc_snap_tl"),
            SnapZone::TopRight => vexel_i18n::t("settings.keybinds.desc_snap_tr"),
            SnapZone::BottomLeft => vexel_i18n::t("settings.keybinds.desc_snap_bl"),
            SnapZone::BottomRight => vexel_i18n::t("settings.keybinds.desc_snap_br"),
        },
        BindAction::ToggleMaximize => vexel_i18n::t("settings.keybinds.desc_toggle_max"),
        BindAction::UnmaximizeOrMinimize => format!(
            "{} / {}",
            vexel_i18n::t("shell.win_restore"),
            vexel_i18n::t("shell.win_minimize")
        ),
        BindAction::MinimizeFocused => vexel_i18n::t("shell.win_minimize"),
        BindAction::CloseFocused => vexel_i18n::t("settings.keybinds.desc_close"),
        BindAction::ToggleLauncher => vexel_i18n::t("settings.keybinds.desc_launcher"),
        BindAction::ToggleStartMenu => vexel_i18n::t("settings.keybinds.desc_start"),
        BindAction::ToggleEmoji => vexel_i18n::t("settings.keybinds.desc_emoji"),
        BindAction::SetTheme(t) => vexel_i18n::tf("settings.keybinds.desc_theme", &[("theme", t)]),
        BindAction::SetScale(sc) => vexel_i18n::tf(
            "settings.keybinds.desc_scale",
            &[("pct", &format!("{:.0}", sc * 100.0))],
        ),
        BindAction::SwitchDesktop(d) => vexel_i18n::tf(
            "settings.keybinds.desc_desktop",
            &[("desktop", &d.to_string())],
        ),
        BindAction::MoveWindowToDesktop(d) => vexel_i18n::tf(
            "settings.keybinds.desc_move_desktop",
            &[("desktop", &d.to_string())],
        ),
        BindAction::MoveWindowToDesktopDelta(delta) => {
            if *delta >= 0 {
                format!("→ {}", vexel_i18n::t("settings.keybinds.desc_desktop_next"))
            } else {
                format!("→ {}", vexel_i18n::t("settings.keybinds.desc_desktop_prev"))
            }
        }
        BindAction::MoveWindowToMonitor(delta) => {
            if *delta >= 0 {
                "Move Window → Next Monitor".to_string()
            } else {
                "Move Window → Prev Monitor".to_string()
            }
        }
        BindAction::SwitchDesktopDelta(delta) => {
            if *delta >= 0 {
                vexel_i18n::t("settings.keybinds.desc_desktop_next")
            } else {
                vexel_i18n::t("settings.keybinds.desc_desktop_prev")
            }
        }
        BindAction::ToggleSticky => vexel_i18n::t("settings.keybinds.desc_sticky"),
        BindAction::SwitchKeyboardLayout => vexel_i18n::t("settings.keybinds.desc_layout"),
        BindAction::Reload => vexel_i18n::t("settings.keybinds.desc_reload"),
    }
}

fn describe_window_rule(rule: &WindowRule) -> String {
    let target = rule
        .app_id
        .as_deref()
        .or(rule.title.as_deref())
        .unwrap_or("*");
    let mut attrs: Vec<String> = Vec::new();
    if rule.floating == Some(true) {
        attrs.push("floating".into());
    }
    if rule.center == Some(true) {
        attrs.push("center".into());
    }
    if let Some(d) = rule.desktop {
        attrs.push(format!("desk={d}"));
    }
    if rule.sticky == Some(true) {
        attrs.push("sticky".into());
    }
    if let (Some(w), Some(h)) = (rule.width, rule.height) {
        attrs.push(format!("{w}x{h}"));
    }
    format!("{target} -> {}", attrs.join(", "))
}
