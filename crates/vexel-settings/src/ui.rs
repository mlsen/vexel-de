use std::collections::HashMap;
use std::path::Path;

use vexel_protocol::sys::power::PowerProfile;
use vexel_protocol::{
    BindAction, ColorSchemePreference, KeyboardLayoutVisibility, OutputInfo, OutputTransform,
    SnapZone, SystemStats, Theme, VexelConfig, VrrMode, WindowRule,
};
use vexel_ui::{
    draw_confirm_modal, Canvas, Color, ModalFocus, ScrollbarHit, ScrollbarMetrics, TextAlign,
    TextEngine, TextInput, TextInputDrawResult, TextStyle, UiRect,
};

use crate::backend::{AudioNetStatus, HostInfo, ThemeChoice};
use crate::design_b::{draw_sidebar_icon, DropdownId, PendingDropdown};
use crate::disks::FsKind;
use crate::fields::TextField;
use crate::focus::Focus;
use crate::keyboard::KbLayout;
use crate::pages_audio::AudioPageState;
use crate::pages_backup::BackupPageState;
use crate::pages_bt::BtPageState;
use crate::pages_disks::Pal as DiskPal;
use crate::pages_net::NetPageState;
use crate::pages_power::PowerPageState;
use crate::pages_time::TimePageState;
use crate::pages_tools::ToolsPageState;
use crate::pages_users::{UserForm, UsersPageState};

pub const SIDEBAR_W: f32 = 204.0;
pub const FOOTER_H: f32 = 44.0;
/// A row of the keyboard shortcut list.
pub const KB_ROW_H: f32 = 34.0;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SettingsPage {
    Appearance,
    Fonts,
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
    Backup,
    Users,
    System,
    Welcome,
}

impl SettingsPage {
    pub fn from_arg(val: &str) -> Self {
        match val.trim().to_ascii_lowercase().as_str() {
            "fonts" | "font" | "typography" | "terminal" | "term" => Self::Fonts,
            "displays" | "display" | "monitors" | "monitor" => Self::Displays,
            "input" | "keyboard" | "mouse" | "touchpad" => Self::Input,
            "desktop" | "taskbar" | "panel" | "windows" | "rules" => Self::Desktop,
            "keybinds" | "keys" | "shortcuts" => Self::Keybinds,
            "network" | "wifi" | "vpn" | "net" | "ethernet" => Self::Network,
            arg if arg.starts_with("vpn:") => Self::Network,
            "bluetooth" | "bt" => Self::Bluetooth,
            "audio" | "sound" | "volume" => Self::Audio,
            "power" | "battery" | "energy" | "idle" => Self::Power,
            "time" | "date" | "datetime" | "clock" | "timezone" | "ntp" => Self::DateTime,
            "apps" | "autostart" | "defaults" | "mime" => Self::Apps,
            "printers" | "printer" | "print" | "cups" => Self::Printers,
            "disks" | "disk" | "storage" | "drives" => Self::Disks,
            "backup" | "backups" | "sicherung" | "restore" => Self::Backup,
            "users" | "user" | "accounts" | "account" | "benutzer" => Self::Users,
            "system" | "about" | "language" | "locale" | "region" => Self::System,
            "welcome" | "guide" | "tour" | "quickstart" => Self::Welcome,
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
    #[allow(dead_code)]
    SetGlobalScale(u32), // scale * 100
    #[allow(dead_code)]
    ScaleStep(i32), // -5 or +5
    SetColorScheme(ColorSchemePreference),
    SetCursorTheme(Option<String>),
    PickWallpaper,
    ClearWallpaper,
    RunThemeSync,
    // Global Fonts
    SetGlobalUiFont(Option<String>),
    SetGlobalMonoFont(Option<String>),
    StepGlobalUiSize(i32), // tenths of pt (-5 / +5), 0 = reset to theme default
    StepGlobalMonoSize(i32), // tenths of pt (-5 / +5), 0 = reset to theme default
    #[allow(dead_code)]
    PageUiFonts(i32),
    #[allow(dead_code)]
    PageMonoFonts(i32),
    ResetFonts,
    // Displays
    SelectOutput(usize),
    SetOutputScale(u32), // 0 = Auto (remove override), else scale * 100
    SetOutputPrimary,
    SetOutputTransform(OutputTransform),
    SetOutputMode(i32, i32, i32), // width, height, refresh_mhz
    PlaceOutput(i8, i8), // (-1,0)=left, (1,0)=right, (0,-1)=above, (0,1)=below, (0,0)=reset
    RefreshOutputs,
    // Backup
    BackupPickDrive(usize),
    BackupSetUp,
    BackupChangeTarget,
    BackupCancel,
    BackupRun,
    BackupBrowse,
    BackupToggle,
    BackupInterval(vexel_backup::Interval),
    ToggleNightLight,
    #[allow(dead_code)]
    SetNightLightTemp(u32),
    SetVrrMode(VrrMode),
    // Input (XKB & libinput)
    SetKbLayout(KbLayout),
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
    #[allow(dead_code)]
    CycleNewActionKind,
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
    NetPwSubmit,
    NetPwCancel,
    NetVpnImport,
    NetVpnEdit(String),
    NetVpnSubmit,
    NetVpnCancel,
    NetVpnRemember,
    NetVpnAllTraffic,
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
    TimeSetNtpServer,
    TimeSetTimezone(String),
    TimeSetManual,
    // Apps, Printers, Disks
    AppsRefresh,
    SetDefaultApp(usize, String),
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
    /// Disk path, partition path (`None` = whole disk).
    DiskOpenFormat(String, Option<String>),
    DiskOpenWrite(String),
    DiskSetFs(FsKind),
    DiskToggleErase,
    DiskPickImage,
    DiskFormNext,
    DiskFormCancel,
    DiskConfirm,
    DiskConfirmCancel,
    DiskJobCancel,
    /// Scrim behind the confirmation dialog: swallows clicks.
    DiskModalScrim,
    // Users
    UsersOpen(UserForm),
    /// Click into a text field of the page.
    FocusField(TextField),
    /// The button inside it: show the password, or empty the field.
    FieldButton(TextField),
    /// Login name, new admin state.
    UsersSetAdmin(String, bool),
    UsersToggleNewAdmin,
    UsersToggleRemoveFiles,
    UsersSubmit,
    UsersCancel,
    // System & Language
    SetLocale(String),
    SetIdleLock(u64), // 0 = off, else seconds
    ToggleUpdatesEnabled,
    ToggleUpdatesSystem,
    ToggleUpdatesProfile,
    SetUpdateInterval(u32),
    RunUpdateCheckNow,
    ReloadWm,
    ResetDefaults,
    OpenConfigDir,
    // VEXEL OS Declarative System (vexel-managed.nix)
    ToggleManagedThemeSync,
    ToggleManagedDev,
    ToggleManagedGaming,
    ToggleManagedFlatpak,
    ToggleManagedSnapshots,
    ToggleManagedTpm2,
    ToggleManagedSecureBoot,
    ToggleManagedHibernation,
    ToggleManagedFingerprint,
    ToggleManagedOcr,
    ToggleManagedScreenRec,
    /// Kernel series id from `MANAGED_KERNELS`, or `None` for the NixOS default.
    SetManagedKernel(Option<String>),
    /// Service id from `MANAGED_SERVICES`.
    ToggleManagedService(&'static str),
    /// Answer the prompt of the Bluetooth pairing in progress with yes / the typed code.
    BtPairAccept,
    BtPairCancel,
    /// The PIN/passkey field of the pairing card; it has the keyboard while it is shown.
    BtPairInput,
    ApplyManagedNix,
    /// Show the whole excerpt of a failed rebuild, or only its first lines.
    ToggleRebuildLog,
    CopyRebuildLog,
    DismissRebuildLog,
    EnrollTpm2,
    DismissWelcome,
    LaunchStore,
    // Footer & Design B Overlays / Sliders
    SaveAndApply,
    ToggleDropdown(DropdownId),
    CloseDropdown,
    FocusDropdownFilter,
    ScaleSlider,
    NightLightSlider,
    AccelSlider,
    SetNewActionKind(NewActionKind),
}

/// A question that has to be answered before anything else in the window.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Confirm {
    /// Close the window although there are unsaved changes.
    Discard,
    /// Delete a saved network or VPN connection, which takes its password or key along.
    DeleteConn { uuid: String, name: String },
}

impl Confirm {
    /// Title, message and the label of the button that does it.
    fn texts(&self) -> (String, String, String) {
        match self {
            Self::Discard => (
                vexel_i18n::t("ux.confirm_unsaved_title"),
                vexel_i18n::t("ux.confirm_unsaved_msg"),
                vexel_i18n::t("ux.btn_discard"),
            ),
            Self::DeleteConn { name, .. } => (
                vexel_i18n::t("settings.network.delete_title"),
                vexel_i18n::tf("settings.network.delete_msg", &[("name", name)]),
                vexel_i18n::t("common.delete"),
            ),
        }
    }
}

#[derive(Debug, Clone)]
pub(crate) struct HitRect {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
    pub hit: SettingsHit,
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
    pub night_light_method: Option<vexel_protocol::NightLightMethod>,
    pub stats: Option<&'a SystemStats>,
    pub host: &'a HostInfo,
    pub audio_net: &'a AudioNetStatus,
    pub net: &'a NetPageState,
    pub bt: &'a BtPageState,
    pub audio: &'a AudioPageState,
    pub power: &'a PowerPageState,
    pub time: &'a TimePageState,
    pub tools: &'a ToolsPageState,
    pub users: &'a UsersPageState,
    pub backup: &'a BackupPageState,
    pub managed_nix: &'a vexel_protocol::VexelManagedConfig,
    pub managed_nix_available: bool,
    pub managed_nix_dirty: bool,
    pub managed_nix_busy: bool,
    /// The last rebuild failed and its output has not been dismissed.
    pub managed_nix_failure: Option<&'a vexel_protocol::ManagedApplyFailure>,
    pub managed_nix_failure_expanded: bool,
    // Installed system fonts
    pub ui_fonts: &'a [String],
    pub mono_fonts: &'a [String],
    #[allow(dead_code)]
    pub ui_font_page: usize,
    #[allow(dead_code)]
    pub mono_font_page: usize,
    // Keybinds editor state
    pub kb_scroll: usize,
    pub capturing_row: Option<Option<usize>>, // Some(None) = new bind, Some(Some(i)) = edit row i
    pub new_combo_label: &'a str,
    pub new_action_kind: NewActionKind,
    pub focused_field: Option<TextField>,
    pub focus: Option<&'a Focus>,
    /// The entry of the open dropdown marked with the arrow keys.
    pub dropdown_sel: Option<usize>,
    /// Keyboard layouts used before that are not in the usual list.
    pub other_layouts: &'a [KbLayout],
    // Page scroll, dropdowns & modals
    pub page_scroll: f32,
    pub sidebar_scroll: f32,
    pub open_dropdown: Option<DropdownId>,
    pub dropdown_scroll: f32,
    /// The open question and the button that Enter presses.
    pub confirm: Option<(&'a Confirm, ModalFocus)>,
    pub dragging_scrollbar: bool,
    pub search_query: &'a str,
    // Interaction
    pub hovered: Option<&'a SettingsHit>,
    pub status_msg: &'a str,
}

pub struct SettingsRenderer {
    pub(crate) hits: Vec<HitRect>,
    /// Every target on the page in full, also those scrolled out of view.
    pub(crate) targets: Vec<HitRect>,
    pub(crate) layout_scale: f32,
    /// What the open dropdown lists, and whether it is the current choice.
    pub(crate) dropdown_items: Vec<(SettingsHit, bool)>,
    /// What was typed in the filter when `dropdown_items` was drawn.
    pub(crate) dropdown_items_for: String,
    pub(crate) wallpaper_thumbs: HashMap<String, Canvas>,
    pub volume_slider_rect: Option<(f32, f32, f32, f32)>,
    pub scale_slider_rect: Option<UiRect>,
    pub night_slider_rect: Option<UiRect>,
    pub accel_slider_rect: Option<UiRect>,
    pub(crate) pending_dropdown: Option<PendingDropdown>,
    pub dropdown_max_scroll: f32,
    pub dropdown_filter_draw: Option<TextInputDrawResult>,
    pub kb_visible_rows: usize,
    pub content_max_scroll: f32,
    pub sidebar_max_scroll: f32,
    pub sidebar_nav_step_logical: f32,
    pub sidebar_nav_avail_logical: f32,
    pub content_scrollbar: Option<ScrollbarMetrics>,
    pub kb_scrollbar: Option<ScrollbarMetrics>,
    pub hovered_scrollbar: bool,
    pub hovered_confirm: Option<bool>,
    pub confirm_rects: Option<(UiRect, UiRect)>,
    pub search_input_draw: Option<TextInputDrawResult>,
    /// Physical rect `(x, y, w, h)` of the live clock readout on the Date & Time page
    /// (clipped to the visible content pane), so the 1 Hz tick damages only that strip.
    pub clock_rect: Option<(i32, i32, i32, i32)>,
    pub(crate) content_clip_top: f32,
    pub(crate) content_clip_bottom: f32,
    content_raw_bottom: f32,
}

impl SettingsRenderer {
    pub fn new() -> Self {
        Self {
            hits: Vec::with_capacity(96),
            targets: Vec::with_capacity(96),
            layout_scale: 1.0,
            dropdown_items: Vec::new(),
            dropdown_items_for: String::new(),
            wallpaper_thumbs: HashMap::with_capacity(8),
            volume_slider_rect: None,
            scale_slider_rect: None,
            night_slider_rect: None,
            accel_slider_rect: None,
            pending_dropdown: None,
            dropdown_max_scroll: 0.0,
            dropdown_filter_draw: None,
            kb_visible_rows: 10,
            content_max_scroll: 0.0,
            sidebar_max_scroll: 0.0,
            sidebar_nav_step_logical: 31.0,
            sidebar_nav_avail_logical: 400.0,
            content_scrollbar: None,
            kb_scrollbar: None,
            hovered_scrollbar: false,
            hovered_confirm: None,
            confirm_rects: None,
            search_input_draw: None,
            clock_rect: None,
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

    pub fn hit_test_scrollbar(
        &self,
        px: f32,
        py: f32,
        scale: f32,
    ) -> Option<(bool, ScrollbarMetrics, ScrollbarHit)> {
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

    pub fn scale_pct_from_px(&self, px: f32) -> Option<u32> {
        let r = self.scale_slider_rect?;
        let frac = ((px - r.x) / r.w.max(1.0)).clamp(0.0, 1.0);
        let pct = 100.0 + frac * 100.0;
        let snapped = ((pct / 5.0).round() as u32 * 5).clamp(100, 200);
        Some(snapped)
    }

    pub fn night_temp_from_px(&self, px: f32) -> Option<u32> {
        let r = self.night_slider_rect?;
        let frac = ((px - r.x) / r.w.max(1.0)).clamp(0.0, 1.0);
        let k = 2500.0 + frac * 4000.0;
        let snapped = ((k / 250.0).round() as u32 * 250).clamp(2500, 6500);
        Some(snapped)
    }

    pub fn accel_from_px(&self, px: f32) -> Option<i32> {
        let r = self.accel_slider_rect?;
        let frac = ((px - r.x) / r.w.max(1.0)).clamp(0.0, 1.0);
        let val = -100.0 + frac * 200.0;
        let snapped = ((val / 10.0).round() as i32 * 10).clamp(-100, 100);
        Some(snapped)
    }

    pub(crate) fn push_overlay_hit(&mut self, x: f32, y: f32, w: f32, h: f32, hit: SettingsHit) {
        self.hits.push(HitRect { x, y, w, h, hit });
    }

    pub(crate) fn track_bottom(&mut self, bottom_y: f32) {
        self.content_raw_bottom = self.content_raw_bottom.max(bottom_y);
    }

    /// The scroll offset that brings `target` into view if it now lies outside, given the
    /// `offset` the page was drawn with.
    pub fn scroll_to_show(&self, target: &SettingsHit, offset: f32) -> Option<f32> {
        let t = self.targets.iter().find(|t| &t.hit == target)?;
        let s = self.layout_scale;
        // Room for the heading and caption above and the buttons below.
        let above = self.content_clip_top + 120.0 * s - t.y;
        let below = t.y + t.h + 44.0 * s - self.content_clip_bottom;
        let by = if above > 0.0 { -above } else { below.max(0.0) };
        let next = (offset + by / s).clamp(0.0, self.content_max_scroll.max(0.0));
        ((next - offset).abs() > 0.5).then_some(next)
    }

    pub(crate) fn push_hit(&mut self, x: f32, y: f32, w: f32, h: f32, hit: SettingsHit) {
        let is_chrome = matches!(hit, SettingsHit::Nav(_) | SettingsHit::SaveAndApply);
        if !is_chrome {
            self.content_raw_bottom = self.content_raw_bottom.max(y + h);
            self.targets.push(HitRect {
                x,
                y,
                w,
                h,
                hit: hit.clone(),
            });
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

    #[allow(clippy::too_many_arguments)]
    pub fn render(
        &mut self,
        canvas: &mut Canvas,
        text: &mut TextEngine,
        scale: f32,
        st: &UiState<'_>,
        search_input: &mut TextInput,
        new_cmd_input: &mut TextInput,
        dropdown_filter: &mut TextInput,
    ) {
        self.hits.clear();
        self.targets.clear();
        self.dropdown_items.clear();
        self.volume_slider_rect = None;
        self.scale_slider_rect = None;
        self.night_slider_rect = None;
        self.accel_slider_rect = None;
        self.pending_dropdown = None;
        self.dropdown_max_scroll = 0.0;
        self.dropdown_filter_draw = None;
        self.content_scrollbar = None;
        self.kb_scrollbar = None;
        self.confirm_rects = None;
        self.search_input_draw = None;
        self.clock_rect = None;
        self.content_raw_bottom = 0.0;

        let w = canvas.width() as f32;
        let h = canvas.height() as f32;
        let s = vexel_ui::ui_layout_scale(scale);
        self.layout_scale = s;

        let c_bg = Color::from_hex_or(&st.theme.colors.bg, Color::rgba(19, 22, 29, 255));
        let c_surface = Color::from_hex_or(&st.theme.colors.surface, Color::rgba(28, 32, 42, 255));
        let c_title = Color::from_hex_or(&st.theme.colors.titlebar, Color::rgba(23, 27, 35, 255));
        let c_border = Color::from_hex_or(&st.theme.colors.border, Color::rgba(50, 56, 70, 255));
        let c_accent = Color::from_hex_or(&st.theme.colors.accent, Color::rgba(92, 162, 255, 255));
        let c_accent_txt = Color::from_hex_or(&st.theme.colors.accent_text, Color::WHITE);
        let c_text = Color::from_hex_or(
            &st.theme.colors.text_primary,
            Color::rgba(235, 240, 248, 255),
        );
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
                canvas,
                text,
                s,
                cx,
                cy,
                cw,
                ch,
                st,
                c_bg,
                c_surface,
                c_border,
                c_accent,
                c_accent_txt,
                c_text,
                c_text_sec,
                c_muted,
                c_ok,
                c_err,
            ),
            SettingsPage::Fonts => self.render_fonts(
                canvas,
                text,
                s,
                cx,
                cy,
                cw,
                ch,
                st,
                c_bg,
                c_surface,
                c_border,
                c_accent,
                c_accent_txt,
                c_text,
                c_text_sec,
                c_muted,
                c_ok,
                c_err,
            ),
            SettingsPage::Displays => self.render_displays(
                canvas,
                text,
                s,
                cx,
                cy,
                cw,
                ch,
                st,
                c_bg,
                c_surface,
                c_border,
                c_accent,
                c_accent_txt,
                c_text,
                c_text_sec,
                c_muted,
                c_ok,
                c_err,
            ),
            SettingsPage::Input => self.render_input(
                canvas,
                text,
                s,
                cx,
                cy,
                cw,
                ch,
                st,
                c_bg,
                c_surface,
                c_border,
                c_accent,
                c_accent_txt,
                c_text,
                c_text_sec,
                c_muted,
                c_ok,
                c_err,
            ),
            SettingsPage::Desktop => self.render_desktop(
                canvas,
                text,
                s,
                cx,
                cy,
                cw,
                ch,
                st,
                c_bg,
                c_surface,
                c_border,
                c_accent,
                c_accent_txt,
                c_text,
                c_text_sec,
                c_muted,
                c_ok,
                c_err,
            ),
            SettingsPage::Keybinds => self.render_keybinds(
                canvas,
                text,
                s,
                cx,
                cy,
                cw,
                ch,
                st,
                new_cmd_input,
                c_bg,
                c_surface,
                c_border,
                c_accent,
                c_accent_txt,
                c_text,
                c_text_sec,
                c_muted,
                c_ok,
                c_warn,
                c_err,
            ),
            SettingsPage::Network => self.render_network(
                canvas,
                text,
                s,
                cx,
                cy,
                cw,
                ch,
                st,
                c_bg,
                c_surface,
                c_border,
                c_accent,
                c_accent_txt,
                c_text,
                c_text_sec,
                c_muted,
                c_ok,
                c_err,
            ),
            SettingsPage::Bluetooth => self.render_bluetooth(
                canvas,
                text,
                s,
                cx,
                cy,
                cw,
                ch,
                st,
                c_bg,
                c_surface,
                c_border,
                c_accent,
                c_accent_txt,
                c_text,
                c_text_sec,
                c_muted,
                c_ok,
                c_err,
            ),
            SettingsPage::Audio => self.render_audio(
                canvas,
                text,
                s,
                cx,
                cy,
                cw,
                ch,
                st,
                c_bg,
                c_surface,
                c_border,
                c_accent,
                c_accent_txt,
                c_text,
                c_text_sec,
                c_muted,
                c_ok,
                c_warn,
            ),
            SettingsPage::Power => self.render_power(
                canvas,
                text,
                s,
                cx,
                cy,
                cw,
                ch,
                st,
                c_bg,
                c_surface,
                c_border,
                c_accent,
                c_accent_txt,
                c_text,
                c_text_sec,
                c_muted,
                c_ok,
                c_warn,
            ),
            SettingsPage::DateTime => self.render_datetime(
                canvas,
                text,
                s,
                cx,
                cy,
                cw,
                ch,
                st,
                c_bg,
                c_surface,
                c_border,
                c_accent,
                c_accent_txt,
                c_text,
                c_text_sec,
                c_muted,
                c_ok,
            ),
            SettingsPage::Apps => self.render_apps(
                canvas,
                text,
                s,
                cx,
                cy,
                cw,
                ch,
                st,
                c_bg,
                c_surface,
                c_border,
                c_accent,
                c_accent_txt,
                c_text,
                c_text_sec,
                c_muted,
                c_err,
            ),
            SettingsPage::Printers => self.render_printers(
                canvas,
                text,
                s,
                cx,
                cy,
                cw,
                ch,
                st,
                c_bg,
                c_surface,
                c_border,
                c_accent,
                c_accent_txt,
                c_text,
                c_text_sec,
                c_muted,
                c_ok,
                c_err,
            ),
            SettingsPage::Disks => self.render_disks(
                canvas,
                text,
                s,
                cx,
                cy,
                cw,
                ch,
                st,
                c_bg,
                c_surface,
                c_border,
                c_accent,
                c_accent_txt,
                c_text,
                c_text_sec,
                c_muted,
                c_ok,
                c_warn,
                c_err,
            ),
            SettingsPage::Backup => self.render_backup(
                canvas,
                text,
                s,
                (cx, cy, cw),
                st,
                &DiskPal {
                    bg: c_bg,
                    surface: c_surface,
                    border: c_border,
                    accent: c_accent,
                    accent_txt: c_accent_txt,
                    text: c_text,
                    text_sec: c_text_sec,
                    muted: c_muted,
                    ok: c_ok,
                    err: c_err,
                },
            ),
            SettingsPage::Users => self.render_users(
                canvas,
                text,
                s,
                cx,
                cy,
                cw,
                ch,
                st,
                c_bg,
                c_surface,
                c_border,
                c_accent,
                c_accent_txt,
                c_text,
                c_text_sec,
                c_muted,
                c_ok,
                c_err,
            ),
            SettingsPage::System => self.render_system(
                canvas,
                text,
                s,
                cx,
                cy,
                cw,
                ch,
                st,
                c_bg,
                c_surface,
                c_border,
                c_accent,
                c_accent_txt,
                c_text,
                c_text_sec,
                c_muted,
                c_ok,
                c_err,
            ),
            SettingsPage::Welcome => self.render_welcome(
                canvas,
                text,
                s,
                cx,
                cy,
                cw,
                st,
                c_bg,
                c_surface,
                c_border,
                c_accent,
                c_accent_txt,
                c_text,
                c_text_sec,
                c_muted,
                c_ok,
                c_err,
            ),
        }

        self.draw_page_focus(canvas, st.focus, c_accent);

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
                    sb.render(
                        canvas,
                        self.hovered_scrollbar,
                        st.dragging_scrollbar,
                        st.theme,
                    );
                    self.content_scrollbar = Some(sb);
                }
            }
        } else {
            self.content_max_scroll = 0.0;
        }

        // 1. Left Sidebar (painted over content area so nothing bleeds left)
        canvas.fill_rect_fast(0, 0, sb_w as i32, body_h as i32, c_title);
        canvas.fill_rect_fast(sb_w as i32 - 1, 0, 1, body_h as i32, c_border);

        // Sidebar header + search box are painted *after* the nav list (see below), so
        // partially scrolled-out entries can never bleed over them.
        let search_y = 50.0 * s;
        let search_h = 26.0 * s;

        let filtered_nav = filtered_nav_entries(st.search_query);

        let nav_top = search_y + search_h + 8.0 * s;
        let stats_reserve = if st.stats.is_some() {
            58.0 * s
        } else {
            10.0 * s
        };
        let nav_bottom = (body_h - stats_reserve).max(nav_top + 120.0 * s);
        let avail_nav_h = (nav_bottom - nav_top).max(120.0 * s);
        let nav_count = filtered_nav.len().max(1) as f32;
        let nav_gap = 3.0 * s;
        let nav_h =
            ((avail_nav_h - nav_gap * (nav_count - 1.0)) / nav_count).clamp(26.0 * s, 32.0 * s);
        let total_nav_h = nav_count * nav_h + (nav_count - 1.0).max(0.0) * nav_gap;
        self.sidebar_max_scroll = ((total_nav_h - avail_nav_h).max(0.0)) / s;
        self.sidebar_nav_step_logical = (nav_h + nav_gap) / s;
        self.sidebar_nav_avail_logical = avail_nav_h / s;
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

            // Minimalist Design B sidebar icon (replaces old 2-letter mono pill badge)
            let icon_sz = 14.0 * s;
            let ix = nx + 10.0 * s;
            let iy = ny + (nav_h - icon_sz) * 0.5;
            let _ = badge;
            draw_sidebar_icon(
                canvas,
                page,
                ix,
                iy,
                icon_sz,
                if active {
                    c_accent
                } else if hovered {
                    c_text
                } else {
                    c_muted
                },
            );

            text.draw_text_ellipsized(
                canvas,
                &label,
                (ix + icon_sz + 10.0 * s) as i32,
                ny as i32,
                (nw - icon_sz - 26.0 * s) as i32,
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
            self.push_hit(
                nx,
                ny.max(nav_top),
                nw,
                (item_bottom.min(nav_bottom) - ny.max(nav_top)).max(0.0),
                hit,
            );
            ny += nav_h + nav_gap;
        }
        // Clearly visible sidebar scroll indicator + subtle bottom cue when more items exist below
        if self.sidebar_max_scroll > 1.0 {
            let track_x = sb_w - 6.0 * s;
            let track_w = 3.5 * s;
            let thumb_frac = (avail_nav_h / total_nav_h).clamp(0.15, 1.0);
            let thumb_h = (avail_nav_h * thumb_frac).max(20.0 * s);
            let scroll_frac = (sb_scroll_px / (total_nav_h - avail_nav_h).max(1.0)).clamp(0.0, 1.0);
            let thumb_y = nav_top + (avail_nav_h - thumb_h) * scroll_frac;
            canvas.fill_rounded_rect(
                track_x,
                nav_top + 2.0 * s,
                track_w,
                (avail_nav_h - 4.0 * s).max(1.0),
                track_w * 0.5,
                c_border.with_alpha(95),
            );
            canvas.fill_rounded_rect(
                track_x,
                thumb_y,
                track_w,
                thumb_h,
                track_w * 0.5,
                c_muted.with_alpha(190),
            );
        }

        // Clip the scrolled nav list: repaint the header band above it and the footer band
        // below it, then draw header, search box and summary on top.
        canvas.fill_rect_fast(0, 0, sb_w as i32 - 1, nav_top.floor() as i32, c_title);
        canvas.fill_rect_fast(
            0,
            nav_bottom.ceil() as i32,
            sb_w as i32 - 1,
            (body_h - nav_bottom).max(0.0).ceil() as i32,
            c_title,
        );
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
            let win_summary_key = if stats.window_count == 1 {
                "settings.sidebar_scale_window_one"
            } else {
                "settings.sidebar_scale_windows"
            };
            text.draw_text(
                canvas,
                &vexel_i18n::tf(
                    win_summary_key,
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

        self.draw_footer_focus(canvas, st.focus, c_accent);

        // 3b. Floating Searchable Dropdown Overlay (rendered on top of sidebar, content & footer)
        if let Some(dd) = self.pending_dropdown.clone() {
            self.render_dropdown_overlay(
                canvas,
                text,
                s,
                w,
                h,
                st,
                &dd,
                dropdown_filter,
                c_bg,
                c_title,
                c_surface,
                c_border,
                c_accent,
                c_text,
                c_text_sec,
                c_muted,
            );
        }

        // 3c. Disks: "all data will be lost" dialog
        if st.page == SettingsPage::Disks && st.tools.disk_dlg.confirm {
            let pal = DiskPal {
                bg: c_bg,
                surface: c_surface,
                border: c_border,
                accent: c_accent,
                accent_txt: c_accent_txt,
                text: c_text,
                text_sec: c_text_sec,
                muted: c_muted,
                ok: c_ok,
                err: c_err,
            };
            self.render_disk_confirm(canvas, text, w, h, s, st, &pal);
        }

        // 4. Confirmation Modal
        if let Some((confirm, focus)) = st.confirm {
            let (title, msg, ok_lbl) = confirm.texts();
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
            focus.draw(canvas, rects.0, rects.1, s, st.theme);
            self.confirm_rects = Some(rects);
        }
    }
}

pub(crate) fn describe_action(action: &BindAction) -> String {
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
        BindAction::UnmaximizeOrMinimize => vexel_i18n::t("settings.keybinds.desc_unmax_or_min"),
        BindAction::MinimizeFocused => vexel_i18n::t("settings.keybinds.desc_minimize"),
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
                vexel_i18n::t("settings.keybinds.desc_move_desktop_next")
            } else {
                vexel_i18n::t("settings.keybinds.desc_move_desktop_prev")
            }
        }
        BindAction::MoveWindowToMonitor(delta) => {
            if *delta >= 0 {
                vexel_i18n::t("settings.keybinds.desc_move_monitor_next")
            } else {
                vexel_i18n::t("settings.keybinds.desc_move_monitor_prev")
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

pub(crate) fn describe_window_rule(rule: &WindowRule) -> String {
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

pub(crate) fn filtered_nav_entries(
    search_query: &str,
) -> Vec<(SettingsPage, &'static str, String, &'static str)> {
    let nav_items: [(SettingsPage, &str, String, &str); 18] = [
        (
            SettingsPage::Appearance,
            "TH",
            vexel_i18n::t("settings.nav_appearance"),
            "appearance theme wallpaper scale color dark light design aussehen hintergrund hintergrundbild skalierung farbe farbschema dunkel hell mauszeiger cursor",
        ),
        (
            SettingsPage::Fonts,
            "FN",
            vexel_i18n::t("settings.nav_fonts"),
            "fonts font typography sans mono schrift schriftart schriftgröße",
        ),
        (
            SettingsPage::Displays,
            "DP",
            vexel_i18n::t("settings.nav_displays"),
            "displays display monitor screen vrr night light scale resolution rotation bildschirm anzeige auflösung bildwiederholrate drehung nachtlicht skalierung anordnung",
        ),
        (
            SettingsPage::Input,
            "IN",
            vexel_i18n::t("settings.nav_input"),
            "input keyboard mouse touchpad layout repeat accel tastatur maus tastaturlayout wiederholrate zeigergeschwindigkeit scrollen",
        ),
        (
            SettingsPage::Desktop,
            "WM",
            vexel_i18n::t("settings.nav_desktop"),
            "desktop taskbar panel workspaces window rules focus mouse telemetry taskleiste fenster fensterregeln arbeitsflächen fokus",
        ),
        (
            SettingsPage::Keybinds,
            "KB",
            vexel_i18n::t("settings.nav_keybinds"),
            "keybinds shortcuts hotkeys bindings tasten tastenkombination kürzel",
        ),
        (
            SettingsPage::Network,
            "NW",
            vexel_i18n::t("settings.nav_network"),
            "network wifi wlan vpn ethernet ip dns hotspot netzwerk internet lan verbindung",
        ),
        (
            SettingsPage::Bluetooth,
            "BT",
            vexel_i18n::t("settings.nav_bluetooth"),
            "bluetooth headphones mouse keyboard pair device kopfhörer koppeln gerät",
        ),
        (
            SettingsPage::Audio,
            "AU",
            vexel_i18n::t("settings.nav_audio"),
            "audio volume mute sound speaker mic pipewire lautstärke ton stumm lautsprecher mikrofon",
        ),
        (
            SettingsPage::Power,
            "PW",
            vexel_i18n::t("settings.nav_power"),
            "power battery energie akku suspend lock profile standby energiesparen sperren ladelimit leistung",
        ),
        (
            SettingsPage::DateTime,
            "DT",
            vexel_i18n::t("settings.nav_time"),
            "date time clock uhrzeit datum zeitzone timezone ntp",
        ),
        (
            SettingsPage::Apps,
            "AP",
            vexel_i18n::t("settings.nav_apps"),
            "apps autostart default browser editor mime standard standardprogramme anwendungen",
        ),
        (
            SettingsPage::Printers,
            "PR",
            vexel_i18n::t("settings.nav_printers"),
            "printers printer drucker cups print queue scan drucken druckaufträge",
        ),
        (
            SettingsPage::Disks,
            "DK",
            vexel_i18n::t("settings.nav_disks"),
            "disks storage laufwerke datenträger usb mount eject festplatte stick formatieren abbild iso partition einhängen auswerfen",
        ),
        (
            SettingsPage::Backup,
            "BU",
            vexel_i18n::t("settings.nav_backup"),
            "backup restore restic sicherung sichern datensicherung wiederherstellen nas",
        ),
        (
            SettingsPage::Users,
            "US",
            vexel_i18n::t("settings.nav_users"),
            "users accounts benutzer konten password passwort admin login",
        ),
        (
            SettingsPage::System,
            "SY",
            vexel_i18n::t("settings.nav_system"),
            "system language locale lock reload defaults sprache region updates aktualisierung kernel dienste ssh tailscale firmware flatpak snapshots tpm ruhezustand fingerabdruck hostname",
        ),
        (
            SettingsPage::Welcome,
            "HI",
            vexel_i18n::t("settings.nav_welcome"),
            "welcome guide tour shortcuts quickstart willkommen hilfe",
        ),
    ];
    // Unicode lowercase: "Über", "Größe" and "Kürzel" must match too.
    let q_lower = search_query.trim().to_lowercase();
    nav_items
        .into_iter()
        .filter(|(_, _, lbl, kw)| {
            q_lower.is_empty() || lbl.to_lowercase().contains(&q_lower) || kw.contains(&q_lower)
        })
        .collect()
}

pub fn filtered_nav_pages(search_query: &str) -> Vec<SettingsPage> {
    filtered_nav_entries(search_query)
        .into_iter()
        .map(|(page, _, _, _)| page)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::backend::{bundled_theme_choices, read_host_info};
    use vexel_protocol::sys::network::{NetDeviceInfo, SavedConnection, WifiNetwork};

    /// Everything a page shows, with default content to be changed by the test.
    struct Window {
        themes: Vec<ThemeChoice>,
        config: VexelConfig,
        host: HostInfo,
        audio_net: AudioNetStatus,
        net: NetPageState,
        bt: BtPageState,
        audio: AudioPageState,
        power: PowerPageState,
        time: TimePageState,
        tools: ToolsPageState,
        users: UsersPageState,
        backup: BackupPageState,
        managed_nix: vexel_protocol::VexelManagedConfig,
        text: TextEngine,
        renderer: SettingsRenderer,
    }

    impl Window {
        fn new() -> Self {
            Self {
                themes: bundled_theme_choices(),
                config: VexelConfig::default(),
                host: read_host_info(),
                audio_net: AudioNetStatus::default(),
                net: NetPageState::default(),
                bt: BtPageState::default(),
                audio: AudioPageState::default(),
                power: PowerPageState::default(),
                time: TimePageState::default(),
                tools: ToolsPageState::default(),
                users: UsersPageState::default(),
                backup: BackupPageState::default(),
                managed_nix: vexel_protocol::VexelManagedConfig::default(),
                text: TextEngine::new(),
                renderer: SettingsRenderer::new(),
            }
        }

        /// Draws `page` in a window of `w` x `h` buffer pixels. With `VEXEL_DUMP_PAGES=<dir>`
        /// the picture is saved as `<name>.ppm`.
        fn draw<'a>(
            &'a mut self,
            name: &str,
            (w, h, scale): (u32, u32, f32),
            page: SettingsPage,
            change: impl FnOnce(&mut UiState<'a>),
        ) -> Canvas {
            let mut st = UiState {
                theme: &self.themes[0].theme,
                themes: &self.themes,
                config: &self.config,
                config_path: Path::new("/tmp/vexel.kdl"),
                unsaved: false,
                page,
                outputs: &[],
                selected_output: 0,
                night_light_method: None,
                stats: None,
                host: &self.host,
                audio_net: &self.audio_net,
                net: &self.net,
                bt: &self.bt,
                audio: &self.audio,
                power: &self.power,
                time: &self.time,
                tools: &self.tools,
                users: &self.users,
                backup: &self.backup,
                managed_nix: &self.managed_nix,
                managed_nix_available: true,
                managed_nix_dirty: false,
                managed_nix_busy: false,
                managed_nix_failure: None,
                managed_nix_failure_expanded: false,
                ui_fonts: &[],
                mono_fonts: &[],
                ui_font_page: 0,
                mono_font_page: 0,
                kb_scroll: 0,
                capturing_row: None,
                new_combo_label: "",
                new_action_kind: NewActionKind::Spawn,
                focused_field: None,
                focus: None,
                dropdown_sel: None,
                other_layouts: &[],
                page_scroll: 0.0,
                sidebar_scroll: 0.0,
                open_dropdown: None,
                dropdown_scroll: 0.0,
                confirm: None,
                dragging_scrollbar: false,
                search_query: "",
                hovered: None,
                status_msg: "",
            };
            change(&mut st);
            let mut canvas = Canvas::new(w, h).expect("canvas");
            self.renderer.render(
                &mut canvas,
                &mut self.text,
                scale,
                &st,
                &mut TextInput::new(),
                &mut TextInput::new(),
                &mut TextInput::new(),
            );
            if let Some(dir) = std::env::var_os("VEXEL_DUMP_PAGES") {
                let mut ppm = format!("P6 {w} {h} 255\n").into_bytes();
                for px in canvas.as_rgba_bytes().chunks(4) {
                    ppm.extend_from_slice(&px[..3]);
                }
                std::fs::write(Path::new(&dir).join(format!("{name}.ppm")), ppm).unwrap();
            }
            canvas
        }
    }

    fn device(name: &str) -> NetDeviceInfo {
        NetDeviceInfo {
            device: name.into(),
            kind: "ethernet".into(),
            state: "connected".into(),
            connection: "Kabel".into(),
            ip4: "192.168.1.50/24".into(),
            gateway: "192.168.1.1".into(),
            dns: vec!["192.168.1.1".into()],
            mac: "00:11:22:33:44:55".into(),
        }
    }

    #[test]
    fn the_wifi_password_field_is_scrolled_into_view_and_has_a_show_button() {
        let field = TextField::WifiPassword;
        let mut window = Window::new();
        window.net.snapshot.available = true;
        window.net.snapshot.devices = vec![device("eth0"); 12];
        window.net.ask_password("Büro".into(), false);
        window.net.pw_text.input().paste_text("korrekt-pferd");
        let size = (1040, 740, 1.0);
        let focus = |st: &mut UiState| st.focused_field = Some(field);
        window.draw("wifi-password-below", size, SettingsPage::Network, focus);
        let hit = SettingsHit::FocusField(field);
        assert!(window.renderer.hit_rect_for(&hit).is_none(), "out of view");
        let offset = window.renderer.scroll_to_show(&hit, 0.0).expect("scrolls");

        window.draw("wifi-password", size, SettingsPage::Network, |st| {
            focus(st);
            st.page_scroll = offset;
        });
        assert!(window.renderer.hit_rect_for(&hit).is_some());
        assert_eq!(window.renderer.scroll_to_show(&hit, offset), None);
        let button = SettingsHit::FieldButton(field);
        let (x, y, w, h) = window.renderer.hit_rect_for(&button).expect("button");
        let center = ((x + w / 2) as f32, (y + h / 2) as f32);
        assert_eq!(window.renderer.hit_test(center.0, center.1), Some(button));
    }

    #[test]
    fn the_ring_goes_through_a_page_and_brings_hidden_controls_into_view() {
        let mut window = Window::new();
        let size = (1040, 740, 1.0);
        let page = SettingsPage::Input;
        let plain = window.draw("focus-none", size, page, |_| {});
        let mut focus = None;
        window
            .renderer
            .click_focus(&mut focus, &SettingsHit::ToggleTapToClick);
        let mut focus = focus.expect("a control of the page");
        assert!(!focus.visible, "a click shows no ring");
        focus.visible = true;
        let ringed = window.draw("focus-ring", size, page, |st| st.focus = Some(&focus));
        assert_ne!(plain.as_rgba_bytes(), ringed.as_rgba_bytes());

        let mut gone = Some(Focus::new(SettingsHit::NetPwSubmit));
        window.renderer.refresh_focus(&mut gone);
        assert!(!gone.unwrap().visible);
    }

    #[test]
    fn a_dropdown_lists_its_entries_for_the_arrow_keys() {
        let mut window = Window::new();
        let page = SettingsPage::Input;
        window.draw("focus-dropdown", (1040, 740, 1.0), page, |st| {
            st.open_dropdown = Some(DropdownId::KbLayout);
            st.dropdown_sel = Some(2);
        });
        let items = &window.renderer.dropdown_items;
        assert_eq!(items.iter().filter(|(_, chosen)| *chosen).count(), 1);
        assert!(matches!(items[2].0, SettingsHit::SetKbLayout(_)));
    }

    #[test]
    fn a_new_shortcut_can_be_entered_in_a_narrow_window() {
        let hits = [
            SettingsHit::StartCaptureNew,
            SettingsHit::ToggleDropdown(DropdownId::NewKeybindKind),
            SettingsHit::FocusField(TextField::NewCommand),
            SettingsHit::AddKeybind,
        ];
        let mut window = Window::new();
        // 720 logical pixels is half of a 2560 pixel wide screen at a scale of 1.77.
        for (name, w) in [("keybinds-720", 720), ("keybinds-1040", 1040)] {
            window.draw(name, (w, 740, 1.0), SettingsPage::Keybinds, |_| {});
            let rects = hits.each_ref().map(|hit| {
                let h = window.renderer.hits.iter().find(|h| &h.hit == hit);
                let h = h.unwrap_or_else(|| panic!("{name}: {hit:?}"));
                (h.x, h.y, h.x + h.w, h.y + h.h)
            });
            for (i, a) in rects.iter().enumerate() {
                assert!(a.2 - a.0 > 60.0 && a.2 <= w as f32, "{name}: {a:?}");
                for b in &rects[i + 1..] {
                    let apart = a.2 <= b.0 || b.2 <= a.0 || a.3 <= b.1 || b.3 <= a.1;
                    assert!(apart, "{name}: {a:?} {b:?}");
                }
            }
        }
    }

    /// To look at them: `VEXEL_DUMP_PAGES`. Every page has to fit a docked window.
    #[test]
    fn pages_draw_in_a_narrow_window() {
        let mut window = Window::new();
        for (name, page) in [
            ("narrow-time", SettingsPage::DateTime),
            ("narrow-displays", SettingsPage::Displays),
            ("narrow-apps", SettingsPage::Apps),
            ("narrow-welcome", SettingsPage::Welcome),
        ] {
            window.draw(name, (720, 740, 1.0), page, |_| {});
            let page_hits = &window.renderer.targets;
            assert!(!page_hits.is_empty(), "{name}");
            for t in page_hits {
                assert!(t.x + t.w <= 720.0, "{name}: {:?}", t.hit);
            }
        }
        window.time.snapshot.ntp_enabled = true;
        window.draw(
            "narrow-ntp",
            (720, 740, 1.0),
            SettingsPage::DateTime,
            |_| {},
        );
        let apply = SettingsHit::TimeSetNtpServer;
        assert!(window.renderer.hit_rect_for(&apply).is_some());
    }

    #[test]
    fn every_saved_connection_and_visible_network_can_be_reached() {
        let mut window = Window::new();
        let snap = &mut window.net.snapshot;
        snap.available = true;
        snap.wifi_enabled = true;
        for i in 0..40 {
            snap.saved_connections.push(SavedConnection {
                name: format!("WLAN {i}"),
                uuid: format!("u{i}"),
                kind: "802-11-wireless".into(),
                device: String::new(),
                active: false,
                autoconnect: true,
                is_vpn: false,
                ip4_method: "auto".into(),
                ip4_addr: String::new(),
                ip4_gateway: String::new(),
                ip4_dns: String::new(),
            });
            snap.wifi_networks.push(WifiNetwork {
                ssid: format!("WLAN {i}"),
                bssid: String::new(),
                signal: 60,
                security: if i % 2 == 0 { "WPA2" } else { "" }.into(),
                in_use: false,
                saved: true,
                freq_mhz: 5180,
            });
        }
        let size = (1040, 740, 1.0);
        window.draw("network-full", size, SettingsPage::Network, |_| {});
        for hit in [
            SettingsHit::NetWifiAction(39),
            SettingsHit::NetDeleteConn("u39".into()),
        ] {
            assert!(
                window.renderer.scroll_to_show(&hit, 0.0).is_some(),
                "{hit:?}"
            );
        }
    }

    #[test]
    fn the_ip_editor_cannot_save_before_the_settings_are_known() {
        let mut window = Window::new();
        window.net.snapshot.available = true;
        window.net.open_ip4_editor("u1".into(), "Kabel".into());
        let size = (1040, 740, 1.0);
        window.draw("ip4-loading", size, SettingsPage::Network, |_| {});
        let drawn = |window: &Window, hit| window.renderer.hit_rect_for(&hit).is_some();
        assert!(!drawn(&window, SettingsHit::NetEditSave));
        assert!(drawn(&window, SettingsHit::NetEditClose));
        window.net.edit_loading = false;
        window.draw("ip4-editor", size, SettingsPage::Network, |_| {});
        assert!(drawn(&window, SettingsHit::NetEditSave));
    }

    #[test]
    fn the_form_for_a_new_user_shows_all_its_fields() {
        let mut window = Window::new();
        window.users.open(UserForm::NewUser);
        window.users.password.input().paste_text("geheim");
        let first = TextField::User(window.users.fields()[0]);
        window.draw("new-user", (1040, 740, 1.0), SettingsPage::Users, |st| {
            st.focused_field = Some(first)
        });
        for &f in window.users.fields() {
            let hit = SettingsHit::FocusField(TextField::User(f));
            assert!(window.renderer.hit_rect_for(&hit).is_some(), "{f:?}");
        }
    }

    #[test]
    fn the_backup_page_asks_for_a_target_first_and_then_shows_the_state() {
        use vexel_backup::{Config, Progress, State, Target};
        let mut window = Window::new();
        window.backup.snap.drives = vec!["/run/media/ml/Sicherung".into()];
        let drawn = |window: &Window, hit| window.renderer.hit_rect_for(&hit).is_some();
        for (name, w) in [("backup-setup", 1040), ("backup-setup-720", 720)] {
            window.draw(name, (w, 740, 1.0), SettingsPage::Backup, |_| {});
            for hit in [
                SettingsHit::BackupPickDrive(0),
                SettingsHit::FocusField(TextField::BackupTarget),
                SettingsHit::FocusField(TextField::BackupRepeat),
                SettingsHit::BackupSetUp,
            ] {
                assert!(drawn(&window, hit.clone()), "{name}: {hit:?}");
            }
            assert!(!drawn(&window, SettingsHit::BackupRun));
        }

        window.backup.snap.config = Ok(Config {
            target: Some(Target::parse("ml@nas:/backup").unwrap()),
            ..Config::default()
        });
        window.backup.snap.state = State {
            last_success: Some(vexel_backup::now() - 3 * 60 * 60),
            last_added: 210 << 20,
            last_total: 84 << 30,
            error: "ml@nas:/backup ist nicht erreichbar.".into(),
            missing: true,
            ..State::default()
        };
        for (name, w) in [("backup-state", 1040), ("backup-state-720", 720)] {
            window.draw(name, (w, 740, 1.0), SettingsPage::Backup, |_| {});
            assert!(
                drawn(&window, SettingsHit::BackupRun) && drawn(&window, SettingsHit::BackupBrowse)
            );
            assert!(!drawn(&window, SettingsHit::BackupSetUp));
        }
        // An incomplete snapshot needs a warning of its own. Appending it to
        // the size label used to hide it behind an ellipsis at this width.
        let target_y = |window: &Window| {
            window
                .renderer
                .hit_rect_for(&SettingsHit::BackupChangeTarget)
                .unwrap()
                .1
        };
        let before = target_y(&window);
        window.backup.snap.state.incomplete = true;
        window.draw(
            "backup-incomplete",
            (720, 740, 1.0),
            SettingsPage::Backup,
            |_| {},
        );
        assert!(target_y(&window) > before);
        window.backup.snap.state.incomplete = false;
        window.backup.snap.progress = Some(Progress { percent: 43 });
        let size = (1040, 740, 1.0);
        window.draw("backup-running", size, SettingsPage::Backup, |_| {});
        assert!(!drawn(&window, SettingsHit::BackupRun));

        window.backup.snap.config = Err("backup.toml ist nicht lesbar".into());
        window.draw("backup-broken", size, SettingsPage::Backup, |_| {});
        assert!(!drawn(&window, SettingsHit::BackupSetUp));
    }

    /// To look at them: `VEXEL_DUMP_PAGES`.
    #[test]
    fn the_vpn_form_shows_what_each_step_needs() {
        use crate::pages_vpn::{VpnField, VpnForm, VpnPhase};
        use crate::vpn::{Challenge, Profile};

        let mut window = Window::new();
        let snap = &mut window.net.snapshot;
        snap.available = true;
        for (i, kind) in ["vpn", "wireguard"].iter().enumerate() {
            snap.vpn_connections.push(SavedConnection {
                name: ["Firma mit einem recht langen Namen", "Heimnetz"][i].into(),
                uuid: format!("v{i}"),
                kind: kind.to_string(),
                device: String::new(),
                active: i == 1,
                autoconnect: false,
                is_vpn: true,
                ip4_method: "auto".into(),
                ip4_addr: String::new(),
                ip4_gateway: String::new(),
                ip4_dns: String::new(),
            });
        }
        let page = SettingsPage::Network;
        let drawn = |window: &Window, hit| window.renderer.hit_rect_for(&hit).is_some();
        let field = |f| SettingsHit::FocusField(TextField::Vpn(f));
        let mut form = VpnForm::new(Profile {
            name: "Firma mit einem recht langen Namen".into(),
            openvpn: true,
            user_pass: true,
            key_password: true,
            username: "m.muster".into(),
            ..Profile::default()
        });
        form.error = Some(vexel_i18n::t("settings.vpn.err_login"));
        form.notes = vec![vexel_i18n::t("settings.vpn.note_static_challenge")];
        for (name, w) in [("vpn-login", 1040), ("vpn-login-720", 720)] {
            window.net.vpn.form = Some(form.clone());
            window.draw(name, (w, 1300, 1.0), page, |_| {});
            for hit in [
                SettingsHit::NetVpnImport,
                SettingsHit::NetVpnEdit("v0".into()),
                SettingsHit::NetVpnSubmit,
                SettingsHit::NetVpnCancel,
                SettingsHit::NetVpnRemember,
                SettingsHit::NetVpnAllTraffic,
                field(VpnField::User),
                field(VpnField::Password),
                field(VpnField::Code),
                field(VpnField::KeyPassword),
            ] {
                assert!(drawn(&window, hit.clone()), "{name}: {hit:?}");
            }
            assert!(!drawn(&window, SettingsHit::NetVpnEdit("v1".into())));
            assert!(!drawn(&window, field(VpnField::Answer)));
        }

        form.phase = VpnPhase::Connecting;
        window.net.vpn.form = Some(form.clone());
        window.draw("vpn-connecting", (1040, 740, 1.0), page, |_| {});
        assert!(drawn(&window, SettingsHit::NetVpnCancel));
        assert!(!drawn(&window, SettingsHit::NetVpnSubmit));
        assert!(!drawn(&window, field(VpnField::Password)));

        form.phase = VpnPhase::Challenge(Challenge {
            text: "Enter the code from your phone".into(),
            echo: true,
        });
        window.net.vpn.form = Some(form);
        window.draw("vpn-challenge", (1040, 740, 1.0), page, |_| {});
        assert!(drawn(&window, field(VpnField::Answer)));
        assert!(drawn(&window, SettingsHit::NetVpnSubmit));
    }

    #[test]
    fn deleting_a_connection_asks_first() {
        let question = Confirm::DeleteConn {
            uuid: "u1".into(),
            name: "Firmen-VPN".into(),
        };
        let mut window = Window::new();
        window.draw(
            "confirm-delete-conn",
            (1040, 740, 1.0),
            SettingsPage::Network,
            |st| st.confirm = Some((&question, ModalFocus::Cancel)),
        );
        assert!(window.renderer.confirm_rects.is_some());
    }

    #[test]
    fn sidebar_search_understands_german_terms() {
        let finds = |q: &str, page: SettingsPage| filtered_nav_pages(q).contains(&page);
        assert!(finds("Tastatur", SettingsPage::Input));
        assert!(finds("auflösung", SettingsPage::Displays));
        assert!(finds("Nachtlicht", SettingsPage::Displays));
        assert!(finds("Lautstärke", SettingsPage::Audio));
        assert!(finds("KÜRZEL", SettingsPage::Keybinds));
        assert!(finds("formatieren", SettingsPage::Disks));
        assert!(finds("wiederherstellen", SettingsPage::Backup));
        assert!(finds("ssh", SettingsPage::System));
        assert!(finds("wifi", SettingsPage::Network));
        assert_eq!(filtered_nav_pages("").len(), 18);
        assert!(filtered_nav_pages("gibtesnicht").is_empty());
    }

    #[test]
    fn renders_all_design_b_pages_and_dropdown_without_panic() {
        let themes = bundled_theme_choices();
        let theme = &themes[0].theme;
        let config = VexelConfig::default();
        let host = read_host_info();
        let audio_net = AudioNetStatus::default();
        let net = NetPageState::default();
        // A device that wants its PIN typed here is being paired.
        let mut bt = BtPageState {
            loaded_once: true,
            ..Default::default()
        };
        bt.snapshot.available = true;
        bt.snapshot.powered = true;
        let mut pairing = crate::bt_pair::PairDialog::new("AA:BB:CC:DD:EE:FF", "Keyboard K380");
        pairing.on_prompt(crate::bt_pair::PairPrompt::EnterPin);
        pairing.push_char('0');
        bt.pairing = Some(pairing);
        let audio = AudioPageState::default();
        let power = PowerPageState::default();
        let time = TimePageState::default();
        let tools = ToolsPageState::default();
        let mut users = UsersPageState {
            users: crate::users::parse_users(
                "ml:x:1000:100:Marius:/home/ml:/bin/sh\nanna:x:1001:100::/home/anna:/bin/sh\n",
                "wheel:x:1:ml\n",
                "ml",
                "ml",
            ),
            ..Default::default()
        };
        users.open(UserForm::NewUser);
        let managed_nix = vexel_protocol::VexelManagedConfig::default();
        let rebuild_failure = vexel_protocol::ManagedApplyFailure {
            summary: "error: boom".into(),
            excerpt: std::iter::once(
                "error: The option `services.opensshh' does not exist. Definition values:"
                    .to_string(),
            )
            .chain((1..30).map(|i| format!("- In `/nix/store/abc{i}-source/vexel-managed.nix'")))
            .collect(),
            log_lines: 400,
            log_path: Some("/home/ml/.local/state/vexel/system-rebuild.log".into()),
        };
        let ui_fonts = vec!["Inter".to_string(), "Noto Sans".to_string()];
        let mono_fonts = vec!["JetBrains Mono".to_string(), "Fira Code".to_string()];
        let cfg_path = Path::new("/tmp/vexel.kdl");

        let mut canvas = Canvas::new(1040, 740).expect("canvas");
        let mut text = TextEngine::new();
        let mut renderer = SettingsRenderer::new();
        let mut search_in = TextInput::new();
        let mut cmd_in = TextInput::new();
        let mut dd_filter = TextInput::new();

        // `VEXEL_DUMP_PAGES=<dir>` writes what was drawn, to look at it.
        let dump = |name: &str, canvas: &Canvas| {
            if let Some(dir) = std::env::var_os("VEXEL_DUMP_PAGES") {
                let mut ppm =
                    format!("P6 {} {} 255\n", canvas.width(), canvas.height()).into_bytes();
                for px in canvas.as_rgba_bytes().chunks(4) {
                    ppm.extend_from_slice(&px[..3]);
                }
                std::fs::write(Path::new(&dir).join(format!("{name}.ppm")), ppm).unwrap();
            }
        };

        let all_pages = [
            SettingsPage::Appearance,
            SettingsPage::Fonts,
            SettingsPage::Displays,
            SettingsPage::Input,
            SettingsPage::Desktop,
            SettingsPage::Keybinds,
            SettingsPage::Network,
            SettingsPage::Bluetooth,
            SettingsPage::Audio,
            SettingsPage::Power,
            SettingsPage::DateTime,
            SettingsPage::Apps,
            SettingsPage::Printers,
            SettingsPage::Disks,
            SettingsPage::Backup,
            SettingsPage::Users,
            SettingsPage::System,
            SettingsPage::Welcome,
        ];

        // The System page is longer than the window: it is drawn a second time, scrolled to
        // its end.
        let passes = all_pages
            .iter()
            .map(|&page| (page, false))
            .chain([(SettingsPage::System, false), (SettingsPage::System, true)]);
        for (page, at_end) in passes {
            let page_scroll = if at_end {
                (renderer.content_raw_bottom - 640.0).max(0.0)
            } else {
                0.0
            };
            let st = UiState {
                theme,
                themes: &themes,
                config: &config,
                config_path: cfg_path,
                unsaved: false,
                page,
                outputs: &[],
                selected_output: 0,
                night_light_method: None,
                stats: None,
                host: &host,
                audio_net: &audio_net,
                net: &net,
                bt: &bt,
                audio: &audio,
                power: &power,
                time: &time,
                tools: &tools,
                users: &users,
                backup: &Default::default(),
                managed_nix: &managed_nix,
                managed_nix_available: true,
                managed_nix_dirty: false,
                managed_nix_busy: false,
                managed_nix_failure: (page == SettingsPage::System).then_some(&rebuild_failure),
                managed_nix_failure_expanded: false,
                ui_fonts: &ui_fonts,
                mono_fonts: &mono_fonts,
                ui_font_page: 0,
                mono_font_page: 0,
                kb_scroll: 0,
                capturing_row: None,
                new_combo_label: "",
                new_action_kind: NewActionKind::Spawn,
                focused_field: None,
                focus: None,
                dropdown_sel: None,
                other_layouts: &[],
                page_scroll,
                sidebar_scroll: 0.0,
                open_dropdown: if page == SettingsPage::Appearance {
                    Some(DropdownId::CursorTheme)
                } else {
                    None
                },
                dropdown_scroll: 0.0,
                confirm: None,
                dragging_scrollbar: false,
                search_query: "",
                hovered: None,
                status_msg: "",
            };
            renderer.render(
                &mut canvas,
                &mut text,
                1.0,
                &st,
                &mut search_in,
                &mut cmd_in,
                &mut dd_filter,
            );

            if page == SettingsPage::Appearance {
                assert!(renderer.scale_slider_rect.is_some());
                assert!(renderer.pending_dropdown.is_some());
            }
            if at_end {
                // The output of a failed rebuild sits under the Apply button, with its actions.
                for want in [
                    SettingsHit::ToggleRebuildLog,
                    SettingsHit::CopyRebuildLog,
                    SettingsHit::DismissRebuildLog,
                ] {
                    assert!(renderer.hits.iter().any(|h| h.hit == want), "{want:?}");
                }
                dump("rebuild-failed", &canvas);
            }
            if page == SettingsPage::Bluetooth {
                // The pairing card with its field and both buttons.
                for want in [
                    SettingsHit::BtPairInput,
                    SettingsHit::BtPairAccept,
                    SettingsHit::BtPairCancel,
                ] {
                    assert!(renderer.hits.iter().any(|h| h.hit == want), "{want:?}");
                }
                dump("bt-pairing", &canvas);
            }
        }
    }

    #[test]
    fn disks_page_offers_format_and_write_only_for_non_system_disks() {
        use crate::pages_disks::{DiskForm, DiskJob};
        use vexel_protocol::sys::tools::{DiskDevice, DiskPartition, DisksSnapshot};

        let themes = bundled_theme_choices();
        let theme = &themes[0].theme;
        let config = VexelConfig::default();
        let host = read_host_info();
        let audio_net = AudioNetStatus::default();
        let (net, bt, audio) = (
            NetPageState::default(),
            BtPageState::default(),
            AudioPageState::default(),
        );
        let (power, time) = (PowerPageState::default(), TimePageState::default());
        let users = UsersPageState::default();
        let managed_nix = vexel_protocol::VexelManagedConfig::default();

        let part = |path: &str, label: &str, fstype: &str, mp: &str| DiskPartition {
            name: path.trim_start_matches("/dev/").into(),
            path: path.into(),
            label: label.into(),
            fstype: fstype.into(),
            size_bytes: 16 << 30,
            fsused_bytes: None,
            fssize_bytes: None,
            mountpoint: mp.into(),
            removable: false,
        };
        let mut tools = ToolsPageState {
            disks: DisksSnapshot {
                devices: vec![
                    DiskDevice {
                        name: "nvme0n1".into(),
                        path: "/dev/nvme0n1".into(),
                        model: "Samsung SSD 980".into(),
                        size_bytes: 1 << 40,
                        removable: false,
                        transport: "NVME".into(),
                        partitions: vec![
                            part("/dev/nvme0n1p1", "", "vfat", "/boot"),
                            part("/dev/nvme0n1p2", "", "ext4", "/"),
                        ],
                        system: true,
                        read_only: false,
                    },
                    DiskDevice {
                        name: "sdb".into(),
                        path: "/dev/sdb".into(),
                        model: "SanDisk Ultra".into(),
                        size_bytes: 32 << 30,
                        removable: true,
                        transport: "USB".into(),
                        partitions: vec![part("/dev/sdb1", "STICK", "vfat", "/run/media/ml/STICK")],
                        system: false,
                        read_only: false,
                    },
                ],
            },
            fs_support: FsKind::ALL
                .iter()
                .map(|&f| (f, (f == FsKind::Ntfs).then(|| "mkfs.ntfs".to_string())))
                .collect(),
            ..Default::default()
        };
        let stick = tools.disks.devices[1].clone();
        tools.disk_dlg.open(
            DiskForm::Format {
                disk: "/dev/sdb".into(),
                part: None,
            },
            &stick,
            &tools.fs_support.clone(),
        );

        let mut canvas = Canvas::new(1040, 900).expect("canvas");
        let mut text = TextEngine::new();
        let mut renderer = SettingsRenderer::new();
        let (mut search_in, mut cmd_in, mut dd_filter) =
            (TextInput::new(), TextInput::new(), TextInput::new());
        let is_system_action = |h: &SettingsHit| matches!(h, SettingsHit::DiskOpenFormat(d, _) | SettingsHit::DiskOpenWrite(d) if d == "/dev/nvme0n1");

        for stage in ["form", "write", "confirm", "job"] {
            match stage {
                "write" => {
                    tools.disk_dlg.open(
                        DiskForm::Write {
                            disk: "/dev/sdb".into(),
                        },
                        &stick,
                        &[],
                    );
                    tools.disk_dlg.image =
                        Some(("/home/ml/Downloads/vexel-live.iso".into(), 3 << 30));
                }
                "confirm" => tools.disk_dlg.confirm = true,
                "job" => {
                    tools.disk_dlg.confirm = false;
                    tools.disk_dlg.job = Some(DiskJob {
                        phase: "Wird überschrieben und formatiert…".into(),
                        done: 12 << 30,
                        total: 32 << 30,
                        cancellable: true,
                        ..Default::default()
                    });
                }
                _ => {}
            }
            let st = UiState {
                theme,
                themes: &themes,
                config: &config,
                config_path: Path::new("/tmp/vexel.kdl"),
                unsaved: false,
                page: SettingsPage::Disks,
                outputs: &[],
                selected_output: 0,
                night_light_method: None,
                stats: None,
                host: &host,
                audio_net: &audio_net,
                net: &net,
                bt: &bt,
                audio: &audio,
                power: &power,
                time: &time,
                tools: &tools,
                users: &users,
                backup: &Default::default(),
                managed_nix: &managed_nix,
                managed_nix_available: true,
                managed_nix_dirty: false,
                managed_nix_busy: false,
                managed_nix_failure: None,
                managed_nix_failure_expanded: false,
                ui_fonts: &[],
                mono_fonts: &[],
                ui_font_page: 0,
                mono_font_page: 0,
                kb_scroll: 0,
                capturing_row: None,
                new_combo_label: "",
                new_action_kind: NewActionKind::Spawn,
                focused_field: None,
                focus: None,
                dropdown_sel: None,
                other_layouts: &[],
                page_scroll: 0.0,
                sidebar_scroll: 0.0,
                open_dropdown: None,
                dropdown_scroll: 0.0,
                confirm: None,
                dragging_scrollbar: false,
                search_query: "",
                hovered: None,
                status_msg: "",
            };
            renderer.render(
                &mut canvas,
                &mut text,
                1.0,
                &st,
                &mut search_in,
                &mut cmd_in,
                &mut dd_filter,
            );
            if let Some(dir) = std::env::var_os("VEXEL_DUMP_DISKS") {
                let mut ppm =
                    format!("P6 {} {} 255\n", canvas.width(), canvas.height()).into_bytes();
                for px in canvas.as_rgba_bytes().chunks(4) {
                    ppm.extend_from_slice(&px[..3]);
                }
                std::fs::write(Path::new(&dir).join(format!("disks-{stage}.ppm")), ppm).unwrap();
            }
            let hits: Vec<&SettingsHit> = renderer.hits.iter().map(|h| &h.hit).collect();
            assert!(
                !hits.iter().any(|h| is_system_action(h)),
                "{stage}: {hits:?}"
            );
            let has = |want: &SettingsHit| hits.contains(&want);
            match stage {
                "form" => {
                    assert!(has(&SettingsHit::DiskOpenFormat("/dev/sdb".into(), None)));
                    assert!(has(&SettingsHit::DiskOpenWrite("/dev/sdb".into())));
                    assert!(has(&SettingsHit::DiskOpenFormat(
                        "/dev/sdb".into(),
                        Some("/dev/sdb1".into())
                    )));
                    assert!(has(&SettingsHit::DiskFormNext));
                    assert!(has(&SettingsHit::DiskSetFs(FsKind::Exfat)));
                    assert!(
                        !has(&SettingsHit::DiskSetFs(FsKind::Ntfs)),
                        "mkfs.ntfs missing"
                    );
                }
                "write" => {
                    assert!(has(&SettingsHit::DiskPickImage));
                    assert!(has(&SettingsHit::DiskFormNext));
                }
                "confirm" => {
                    // The scrim covers everything; only the two dialog buttons sit above it.
                    let r = renderer
                        .hits
                        .iter()
                        .find(|h| h.hit == SettingsHit::DiskConfirm)
                        .expect("confirm button");
                    assert_eq!(
                        renderer.hit_test(r.x + 2.0, r.y + 2.0),
                        Some(SettingsHit::DiskConfirm)
                    );
                    assert_eq!(
                        renderer.hit_test(5.0, 5.0),
                        Some(SettingsHit::DiskModalScrim)
                    );
                    assert!(tools.disk_dlg.confirm && !tools.disk_dlg.confirm_on_danger);
                }
                _ => {
                    assert!(has(&SettingsHit::DiskJobCancel));
                    assert!(
                        !hits.iter().any(|h| matches!(
                            h,
                            SettingsHit::DiskOpenFormat(..) | SettingsHit::DiskOpenWrite(_)
                        )),
                        "no new jobs while one runs"
                    );
                }
            }
        }
    }
}
