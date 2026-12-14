mod backend;
mod design_b;
mod pages_audio;
mod pages_bt;
mod pages_core;
mod pages_net;
mod pages_power;
mod pages_time;
mod pages_tools;
mod ui;

use std::io::{BufRead, BufReader, Write};
use std::os::fd::AsRawFd;
use std::os::unix::net::UnixListener;
use std::path::PathBuf;
use std::sync::mpsc::{self, Receiver, Sender};
use std::time::{Duration, Instant};

use smithay_client_toolkit::{
    compositor::{CompositorHandler, CompositorState},
    delegate_compositor, delegate_keyboard, delegate_output, delegate_pointer, delegate_registry,
    delegate_seat, delegate_shm, delegate_xdg_shell, delegate_xdg_window,
    output::{OutputHandler, OutputState},
    registry::{ProvidesRegistryState, RegistryState},
    registry_handlers,
    seat::{
        keyboard::{KeyEvent, KeyboardHandler, Keysym, Modifiers},
        pointer::{PointerEvent, PointerEventKind, PointerHandler},
        Capability, SeatHandler, SeatState,
    },
    shell::{
        xdg::{
            window::{Window, WindowConfigure, WindowDecorations, WindowHandler},
            XdgShell,
        },
        WaylandSurface,
    },
    shm::{slot::SlotPool, Shm, ShmHandler},
};
use tracing::{error, info, warn};
use tracing_subscriber::EnvFilter;
use vexel_protocol::{
    BindAction, FontConfig, Keybind, Modifiers as VexelMods, OutputInfo, SnapZone, SystemStats,
    Theme, VexelConfig, WindowRule,
};
use vexel_ui::{
    query_wm_locale, Canvas, InputKey, KeyRepeater, ScrollbarHit, TextEngine, TextInput,
    TextInputEvent,
};
use wayland_client::{
    globals::registry_queue_init,
    protocol::{wl_keyboard, wl_output, wl_pointer, wl_seat, wl_shm, wl_surface},
    Connection, QueueHandle,
};

use crate::backend::{
    bind_settings_socket, bundled_theme_choices, fallback_theme, ipc_get_stats, ipc_get_theme,
    ipc_list_outputs, ipc_reload, ipc_set_locale, ipc_set_output_config, ipc_set_output_scale,
    ipc_set_scale, ipc_set_theme, ipc_spawn, load_active_config, read_host_info,
    settings_socket_path, try_forward_to_running_instance, AudioNetStatus, AudioWorker,
    BluetoothWorker, BtEvent, HostInfo, NetEvent, NetworkWorker, PowerEvent, PowerWorker,
    SysControlWorker, ThemeChoice, TimeEvent, TimeWorker, ToolsEvent, ToolsWorker,
};
use crate::design_b::DropdownId;
use crate::pages_audio::AudioPageState;
use crate::pages_bt::BtPageState;
use crate::pages_net::{NetPageState, NetTextField};
use crate::pages_power::PowerPageState;
use crate::pages_time::{TimePageState, TimeTextField};
use crate::pages_tools::ToolsPageState;
use crate::ui::{
    filtered_nav_pages, NewActionKind, SettingsHit, SettingsPage, SettingsRenderer, UiState,
    SIDEBAR_W,
};

const BTN_LEFT: u32 = 0x110;

fn parse_page_arg() -> Option<String> {
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        let val = if arg == "--page" {
            args.next()
        } else {
            arg.strip_prefix("--page=").map(str::to_string)
        };
        if val.is_some() {
            return val;
        }
    }
    None
}

fn parse_initial_page(page_arg: Option<&str>) -> SettingsPage {
    page_arg
        .map(SettingsPage::from_arg)
        .unwrap_or(SettingsPage::Appearance)
}

struct SettingsApp {
    registry_state: RegistryState,
    #[allow(dead_code)]
    compositor_state: CompositorState,
    output_state: OutputState,
    seat_state: SeatState,
    shm: Shm,
    #[allow(dead_code)]
    xdg_shell: XdgShell,

    window: Window,
    pool: SlotPool,
    width: u32,
    height: u32,
    buf_scale: u32,
    configured: bool,
    dirty: bool,
    exit: bool,

    theme: Theme,
    themes: Vec<ThemeChoice>,
    config: VexelConfig,
    config_path: PathBuf,
    config_load_error: Option<String>,
    unsaved: bool,
    page: SettingsPage,

    outputs: Vec<OutputInfo>,
    selected_output: usize,
    stats: Option<SystemStats>,
    host: HostInfo,
    audio_net: AudioNetStatus,
    sys_worker: SysControlWorker,
    net_state: NetPageState,
    net_worker: NetworkWorker,
    bt_state: BtPageState,
    bt_worker: BluetoothWorker,
    audio_state: AudioPageState,
    audio_worker: AudioWorker,
    power_state: PowerPageState,
    power_worker: PowerWorker,
    time_state: TimePageState,
    time_worker: TimeWorker,
    tools_state: ToolsPageState,
    tools_worker: ToolsWorker,

    // Discovered installed fonts & pagination (loaded lazily on Fonts page)
    fonts_loaded: bool,
    ui_fonts: Vec<String>,
    mono_fonts: Vec<String>,
    ui_font_page: usize,
    mono_font_page: usize,

    // Keybinds editor state
    kb_scroll: usize,
    capturing_row: Option<Option<usize>>,
    new_mods: VexelMods,
    new_key: String,
    new_action_kind: NewActionKind,
    new_cmd_input: TextInput,
    new_cmd_focused: bool,

    // Search, page scrolling, dropdowns, modals & async wallpaper picker
    search_input: TextInput,
    open_dropdown: Option<DropdownId>,
    dropdown_filter: TextInput,
    dropdown_scroll: f32,
    page_scroll: f32,
    sidebar_scroll: f32,
    confirm_discard: bool,
    dragging_scrollbar: Option<(bool, f32)>,
    wallpaper_tx: Sender<Option<String>>,
    wallpaper_rx: Receiver<Option<String>>,
    wallpaper_picking: bool,

    hovered: Option<SettingsHit>,
    /// Minimal hover-only physical damage rect `(x, y, w, h)` to avoid full-window
    /// SHM uploads when gliding the cursor across dense buttons (eliminates hover lag!).
    hover_damage_only: Option<(i32, i32, i32, i32)>,
    dragging_volume: bool,
    dragging_scale_slider: bool,
    dragging_night_slider: bool,
    dragging_accel_slider: bool,
    status_msg: String,
    status_until: Option<Instant>,
    last_poll: Instant,
    /// inotify watch on the WM appearance stamp (theme / locale changes).
    appearance: vexel_ui::AppearanceWatcher,
    frame_pending: bool,
    last_commit: Instant,

    text_engine: TextEngine,
    renderer: SettingsRenderer,
    canvas: Option<Canvas>,

    pointer: Option<wl_pointer::WlPointer>,
    keyboard: Option<wl_keyboard::WlKeyboard>,
    modifiers: Modifiers,
    key_repeater: KeyRepeater<(u32, Keysym, Option<String>)>,
}

impl SettingsApp {
    fn ensure_fonts_loaded(&mut self) {
        if !self.fonts_loaded {
            let (ui, mono) = self.text_engine.list_installed_fonts();
            self.ui_fonts = ui;
            self.mono_fonts = mono;
            self.fonts_loaded = true;
        }
    }

    fn mark_dirty(&mut self) {
        self.dirty = true;
        self.hover_damage_only = None;
    }

    fn mark_hover_dirty(&mut self, rect: Option<(i32, i32, i32, i32)>) {
        if !self.dirty || self.hover_damage_only.is_some() {
            if let Some(r) = rect {
                self.hover_damage_only = union_damage_rects(self.hover_damage_only, Some(r));
            } else {
                self.hover_damage_only = None;
            }
        }
        self.dirty = true;
    }

    fn set_status(&mut self, msg: impl Into<String>) {
        self.status_msg = msg.into();
        self.status_until = Some(Instant::now() + Duration::from_secs(4));
        self.mark_dirty();
    }

    fn refresh_wm_state(&mut self) {
        if let Some(t) = ipc_get_theme() {
            self.theme = t;
        }
        self.stats = ipc_get_stats();
        let outs = ipc_list_outputs();
        if !outs.is_empty() {
            self.outputs = outs;
            if self.selected_output >= self.outputs.len() {
                self.selected_output = 0;
            }
        }
        self.mark_dirty();
    }

    fn save_and_apply(&mut self) {
        self.config.apply_to_theme(&mut self.theme);
        self.mark_dirty();
        if let Some(ref parse_err) = self.config_load_error {
            let bak = self.config_path.with_extension("kdl.bak");
            let _ = std::fs::copy(&self.config_path, &bak);
            warn!(error = %parse_err, backup = %bak.display(), "backed up unparseable vexel.kdl before saving");
            self.config_load_error = None;
        } else if self.config_path.exists() {
            if let Ok(disk_cfg) = VexelConfig::from_file(&self.config_path) {
                self.config.pinned_apps = disk_cfg.pinned_apps;
            }
        }
        match self.config.save_to_file(&self.config_path) {
            Ok(()) => {
                self.unsaved = false;
                match ipc_reload() {
                    Ok(()) => {
                        self.refresh_wm_state();
                        self.set_status(vexel_i18n::tf(
                            "settings.status.saved_live",
                            &[("path", &self.config_path.display().to_string())],
                        ));
                    }
                    Err(err) => {
                        self.mark_dirty();
                        self.set_status(vexel_i18n::tf(
                            "settings.status.saved_wm_err",
                            &[("error", &err)],
                        ));
                    }
                }
            }
            Err(err) => {
                self.set_status(vexel_i18n::tf(
                    "settings.status.save_failed",
                    &[("error", &err.to_string())],
                ));
            }
        }
    }

    fn new_combo_display(&self) -> String {
        if self.new_key.is_empty() {
            return String::new();
        }
        Keybind {
            mods: self.new_mods,
            key: self.new_key.clone(),
            action: BindAction::Reload,
        }
        .combo_string()
    }

    fn select_page(&mut self, p: SettingsPage) {
        self.page = p;
        self.page_scroll = 0.0;
        self.open_dropdown = None;
        self.dropdown_filter.clear();
        self.dropdown_filter.focused = false;
        self.dropdown_scroll = 0.0;
        self.net_state.focused_field = None;
        self.time_state.focused_field = None;
        self.tools_state.autostart_focused = false;
        if p == SettingsPage::Fonts {
            self.ensure_fonts_loaded();
        } else if p == SettingsPage::Displays {
            self.refresh_wm_state();
        } else if p == SettingsPage::Audio {
            self.sys_worker.refresh();
            self.audio_state.loading = true;
            self.audio_worker.refresh();
        } else if p == SettingsPage::Network {
            self.net_state.loading = true;
            self.net_worker.refresh(false);
        } else if p == SettingsPage::Bluetooth {
            self.bt_state.loading = true;
            self.bt_worker.refresh();
        } else if p == SettingsPage::Power {
            self.power_state.loading = true;
            self.power_worker.refresh();
        } else if p == SettingsPage::DateTime {
            self.time_state.loading = true;
            self.time_worker.refresh(true);
        } else if p == SettingsPage::Apps {
            self.tools_worker.refresh_apps();
        } else if p == SettingsPage::Printers {
            self.tools_state.printers_loading = true;
            self.tools_worker.refresh_printers(false);
        } else if p == SettingsPage::Disks {
            self.tools_state.disks_loading = true;
            self.tools_worker.refresh_disks();
        }
        self.mark_dirty();
    }

    fn ensure_sidebar_index_visible(&mut self, idx: usize) {
        let step = self.renderer.sidebar_nav_step_logical.max(24.0);
        let avail = self.renderer.sidebar_nav_avail_logical.max(step);
        let item_top = idx as f32 * step;
        let item_bot = item_top + step;
        if item_top < self.sidebar_scroll {
            self.sidebar_scroll = item_top;
        } else if item_bot > self.sidebar_scroll + avail {
            self.sidebar_scroll = (item_bot - avail).max(0.0);
        }
        self.sidebar_scroll = self
            .sidebar_scroll
            .clamp(0.0, self.renderer.sidebar_max_scroll);
    }

    fn step_sidebar_page(&mut self, delta: isize, wrap: bool) {
        let pages = filtered_nav_pages(self.search_input.text());
        if pages.is_empty() {
            return;
        }
        let next_idx = match pages.iter().position(|&p| p == self.page) {
            Some(cur) => {
                if wrap {
                    ((cur as isize + delta).rem_euclid(pages.len() as isize)) as usize
                } else {
                    (cur as isize + delta).clamp(0, pages.len() as isize - 1) as usize
                }
            }
            None => {
                if delta >= 0 {
                    0
                } else {
                    pages.len() - 1
                }
            }
        };
        let target = pages[next_idx];
        self.ensure_sidebar_index_visible(next_idx);
        if target != self.page {
            self.select_page(target);
        } else {
            self.mark_dirty();
        }
    }

    fn select_sidebar_edge(&mut self, end: bool) {
        let pages = filtered_nav_pages(self.search_input.text());
        if pages.is_empty() {
            return;
        }
        let idx = if end { pages.len() - 1 } else { 0 };
        let target = pages[idx];
        self.ensure_sidebar_index_visible(idx);
        if target != self.page {
            self.select_page(target);
        } else {
            self.mark_dirty();
        }
    }

    fn request_exit(&mut self) {
        if self.unsaved {
            self.confirm_discard = true;
            self.renderer.hovered_confirm = None;
            self.mark_dirty();
        } else {
            self.exit = true;
        }
    }

    fn handle_click(&mut self, hit: SettingsHit, px: f32) {
        self.capturing_row = None;
        if !matches!(hit, SettingsHit::FocusNewCmd) {
            self.new_cmd_focused = false;
        }
        if !matches!(hit, SettingsHit::NetFocusField(_)) {
            self.net_state.focused_field = None;
        }
        if !matches!(hit, SettingsHit::TimeFocusField(_)) {
            self.time_state.focused_field = None;
        }
        if !matches!(hit, SettingsHit::AutostartFocusInput) {
            self.tools_state.autostart_focused = false;
        }
        self.search_input.focused = false;
        if !matches!(
            hit,
            SettingsHit::ToggleDropdown(_) | SettingsHit::FocusDropdownFilter
        ) {
            self.open_dropdown = None;
            self.dropdown_filter.clear();
            self.dropdown_filter.focused = false;
            self.dropdown_scroll = 0.0;
        }

        match hit {
            SettingsHit::Nav(p) => {
                self.select_page(p);
            }
            SettingsHit::SelectTheme(idx) => {
                if let Some(choice) = self.themes.get(idx).cloned() {
                    self.config.theme = choice.id.to_string();
                    self.theme = choice.theme.clone();
                    self.unsaved = true;
                    match ipc_set_theme(choice.id) {
                        Ok(()) => {
                            if let Some(live) = ipc_get_theme() {
                                self.theme = live;
                            }
                            self.set_status(vexel_i18n::tf(
                                "settings.status.theme_live",
                                &[("name", choice.name)],
                            ));
                        }
                        Err(e) => {
                            self.set_status(vexel_i18n::tf(
                                "settings.status.theme_selected",
                                &[("name", choice.name), ("error", &e)],
                            ));
                        }
                    }
                }
            }
            SettingsHit::SetGlobalScale(pct) => {
                let scale = (pct as f32 / 100.0).clamp(0.5, 3.0);
                self.apply_global_scale(scale);
            }
            SettingsHit::ScaleStep(delta) => {
                let cur = self.config.ui_scale.unwrap_or(self.theme.typography.ui_scale);
                let next_pct = ((cur * 100.0).round() as i32 + delta).clamp(75, 250);
                self.apply_global_scale(next_pct as f32 / 100.0);
            }
            SettingsHit::SetColorScheme(pref) => {
                self.config.color_scheme = pref;
                self.save_and_apply();
            }
            SettingsHit::SetCursorTheme(cur) => {
                self.config.cursor_theme = cur;
                self.save_and_apply();
            }
            SettingsHit::RunThemeSync => {
                let is_nested = match std::env::var("VEXEL_SESSION_BACKEND").as_deref() {
                    Ok("drm") => false,
                    Ok("winit") => true,
                    _ => std::env::var_os("DISPLAY").is_some(),
                };
                match vexel_protocol::sync_theme_with_options(
                    &self.theme,
                    self.config.color_scheme,
                    self.config.cursor_theme.as_deref(),
                    !is_nested,
                ) {
                    Ok(rep) => {
                        let host_lbl = if rep.host_applied {
                            if rep.portal_synced {
                                vexel_i18n::t("settings.status.theme_sync_active_portal")
                            } else {
                                vexel_i18n::t("settings.status.theme_sync_active_no_portal")
                            }
                        } else {
                            vexel_i18n::t("settings.status.theme_sync_nested")
                        };
                        self.set_status(vexel_i18n::tf(
                            "settings.status.theme_sync_ok",
                            &[
                                ("count", &rep.written_files.len().to_string()),
                                ("host", &host_lbl),
                            ],
                        ));
                    }
                    Err(e) => self.set_status(vexel_i18n::tf(
                        "settings.status.theme_sync_err",
                        &[("error", &e.to_string())],
                    )),
                }
            }
            SettingsHit::SetGlobalUiFont(font) => {
                self.config.fonts.ui_font = font;
                self.save_and_apply();
            }
            SettingsHit::SetGlobalMonoFont(font) => {
                self.config.fonts.mono_font = font;
                self.save_and_apply();
            }
            SettingsHit::StepGlobalUiSize(delta_tenths) => {
                if delta_tenths == 0 {
                    self.config.fonts.ui_size = None;
                } else {
                    let cur = self
                        .config
                        .fonts
                        .ui_size
                        .unwrap_or(self.theme.typography.base_size);
                    let next = ((cur * 10.0).round() as i32 + delta_tenths).clamp(90, 220) as f32
                        / 10.0;
                    self.config.fonts.ui_size = Some(next);
                }
                self.save_and_apply();
            }
            SettingsHit::StepGlobalMonoSize(delta_tenths) => {
                if delta_tenths == 0 {
                    self.config.fonts.mono_size = None;
                } else {
                    let cur = self
                        .config
                        .fonts
                        .mono_size
                        .unwrap_or(self.theme.typography.mono_size);
                    let next = ((cur * 10.0).round() as i32 + delta_tenths).clamp(80, 240) as f32
                        / 10.0;
                    self.config.fonts.mono_size = Some(next);
                }
                self.save_and_apply();
            }
            SettingsHit::PageUiFonts(delta) => {
                let pages = self.ui_fonts.len().div_ceil(7).max(1);
                let cur = self.ui_font_page as i32;
                self.ui_font_page = (cur + delta).rem_euclid(pages as i32) as usize;
                self.mark_dirty();
            }
            SettingsHit::PageMonoFonts(delta) => {
                let pages = self.mono_fonts.len().div_ceil(7).max(1);
                let cur = self.mono_font_page as i32;
                self.mono_font_page = (cur + delta).rem_euclid(pages as i32) as usize;
                self.mark_dirty();
            }
            SettingsHit::ResetFonts => {
                self.config.fonts = FontConfig::default();
                self.save_and_apply();
            }
            SettingsHit::SelectOutput(idx) => {
                if idx < self.outputs.len() {
                    self.selected_output = idx;
                    self.mark_dirty();
                }
            }
            SettingsHit::SetOutputScale(pct) => {
                if let Some(out) = self.outputs.get(self.selected_output).cloned() {
                    if pct == 0 {
                        self.config.output_scales.remove(&out.name);
                        if let Some(ocfg) = self.config.outputs.get_mut(&out.name) {
                            ocfg.scale = None;
                        }
                        let global = self
                            .config
                            .ui_scale
                            .unwrap_or(self.theme.typography.ui_scale);
                        let _ = ipc_set_output_scale(&out.name, global);
                        self.save_and_apply();
                        self.set_status(vexel_i18n::tf(
                            "settings.status.output_auto",
                            &[("name", &out.name)],
                        ));
                    } else {
                        let sc = (pct as f32 / 100.0).clamp(0.5, 3.0);
                        self.config.output_scales.insert(out.name.clone(), sc);
                        self.config.outputs.entry(out.name.clone()).or_default().scale = Some(sc);
                        match ipc_set_output_scale(&out.name, sc) {
                            Ok(()) => {
                                self.save_and_apply();
                                self.set_status(vexel_i18n::tf(
                                    "settings.status.output_scale_live",
                                    &[("name", &out.name), ("pct", &pct.to_string())],
                                ));
                            }
                            Err(e) => self.set_status(format!("{}: {e}", out.name)),
                        }
                    }
                }
            }
            SettingsHit::SetOutputPrimary => {
                if let Some(out) = self.outputs.get(self.selected_output).cloned() {
                    for ocfg in self.config.outputs.values_mut() {
                        ocfg.primary = false;
                    }
                    self.config.outputs.entry(out.name.clone()).or_default().primary = true;
                    let _ = ipc_set_output_config(
                        &out.name,
                        None,
                        None,
                        None,
                        Some(true),
                        None,
                        None,
                        None,
                    );
                    self.selected_output = 0;
                    self.save_and_apply();
                    self.refresh_wm_state();
                }
            }
            SettingsHit::SetOutputTransform(tr) => {
                if let Some(out) = self.outputs.get(self.selected_output).cloned() {
                    self.config.outputs.entry(out.name.clone()).or_default().transform = tr;
                    let _ = ipc_set_output_config(
                        &out.name,
                        None,
                        None,
                        Some(tr),
                        None,
                        None,
                        None,
                        None,
                    );
                    self.save_and_apply();
                    self.refresh_wm_state();
                }
            }
            SettingsHit::SetOutputMode(w, h, hz) => {
                if let Some(out) = self.outputs.get(self.selected_output).cloned() {
                    self.config.outputs.entry(out.name.clone()).or_default().mode =
                        Some(format!("{w}x{h}@{:.0}", hz as f32 / 1000.0));
                    let _ = ipc_set_output_config(
                        &out.name,
                        None,
                        None,
                        None,
                        None,
                        Some(w),
                        Some(h),
                        Some(hz),
                    );
                    self.save_and_apply();
                    self.refresh_wm_state();
                }
            }
            SettingsHit::PlaceOutput(dx, dy) => {
                if let Some(out) = self.outputs.get(self.selected_output).cloned() {
                    if dx == 0 && dy == 0 {
                        for ocfg in self.config.outputs.values_mut() {
                            ocfg.x = None;
                            ocfg.y = None;
                        }
                        self.save_and_apply();
                        self.refresh_wm_state();
                    } else if let Some(anchor) = self
                        .outputs
                        .iter()
                        .enumerate()
                        .find(|(i, _)| *i != self.selected_output)
                        .map(|(_, o)| o.clone())
                    {
                        let (nx, ny) = match (dx, dy) {
                            (-1, 0) => (anchor.x - out.logical_width, anchor.y),
                            (1, 0) => (anchor.x + anchor.logical_width, anchor.y),
                            (0, -1) => (anchor.x, anchor.y - out.logical_height),
                            _ => (anchor.x, anchor.y + anchor.logical_height),
                        };
                        let ocfg = self.config.outputs.entry(out.name.clone()).or_default();
                        ocfg.x = Some(nx);
                        ocfg.y = Some(ny);
                        let _ = ipc_set_output_config(
                            &out.name,
                            Some(nx),
                            Some(ny),
                            None,
                            None,
                            None,
                            None,
                            None,
                        );
                        self.save_and_apply();
                        self.refresh_wm_state();
                    }
                }
            }
            SettingsHit::RefreshOutputs => {
                self.refresh_wm_state();
                self.set_status(vexel_i18n::tf(
                    "settings.status.monitors_detected",
                    &[("count", &self.outputs.len().to_string())],
                ));
            }
            SettingsHit::ToggleNightLight => {
                self.config.night_light_enabled = !self.config.night_light_enabled;
                self.save_and_apply();
            }
            SettingsHit::SetNightLightTemp(k) => {
                self.config.night_light_temp_k = k.clamp(2500, 6500);
                self.config.night_light_enabled = k < 6500;
                self.save_and_apply();
            }
            SettingsHit::SetVrrMode(mode) => {
                self.config.vrr = mode;
                self.save_and_apply();
            }
            SettingsHit::StartCaptureNew => {
                self.capturing_row = Some(None);
                self.mark_dirty();
            }
            SettingsHit::CycleNewActionKind => {
                self.new_action_kind = self.new_action_kind.next();
                self.mark_dirty();
            }
            SettingsHit::FocusNewCmd => {
                self.new_cmd_focused = true;
                self.new_cmd_input.focused = true;
                self.mark_dirty();
            }
            SettingsHit::AddKeybind => {
                if self.new_key.is_empty() {
                    self.set_status(vexel_i18n::t("settings.status.capture_first"));
                    return;
                }
                let action = match self.new_action_kind {
                    NewActionKind::Spawn => {
                        let cmd = self.new_cmd_input.text().trim();
                        if cmd.is_empty() {
                            self.set_status(vexel_i18n::t("settings.status.enter_cmd_first"));
                            return;
                        }
                        BindAction::Spawn(cmd.to_string())
                    }
                    NewActionKind::ToggleLauncher => BindAction::ToggleLauncher,
                    NewActionKind::ToggleStartMenu => BindAction::ToggleStartMenu,
                    NewActionKind::ToggleMaximize => BindAction::ToggleMaximize,
                    NewActionKind::CloseFocused => BindAction::CloseFocused,
                    NewActionKind::SnapLeft => BindAction::Snap(SnapZone::Left),
                    NewActionKind::SnapRight => BindAction::Snap(SnapZone::Right),
                    NewActionKind::SwitchKeyboardLayout => BindAction::SwitchKeyboardLayout,
                    NewActionKind::Reload => BindAction::Reload,
                };
                let kb = Keybind {
                    mods: self.new_mods,
                    key: self.new_key.clone(),
                    action,
                };
                let lbl = kb.combo_string();
                let dup = self
                    .config
                    .keybinds
                    .iter()
                    .any(|b| b.mods == kb.mods && b.key.eq_ignore_ascii_case(&kb.key));
                self.config.keybinds.push(kb);
                self.new_key.clear();
                self.new_mods = VexelMods::default();
                self.new_cmd_input.clear();
                self.unsaved = true;
                let mut msg = vexel_i18n::tf("settings.status.keybind_added", &[("combo", &lbl)]);
                if dup {
                    msg.push_str(" (⚠ duplicate)");
                }
                self.set_status(msg);
            }
            SettingsHit::RecaptureRow(idx) => {
                if idx < self.config.keybinds.len() {
                    self.capturing_row = Some(Some(idx));
                    self.mark_dirty();
                }
            }
            SettingsHit::DeleteRow(idx) => {
                if idx < self.config.keybinds.len() {
                    let removed = self.config.keybinds.remove(idx);
                    self.unsaved = true;
                    self.set_status(vexel_i18n::tf(
                        "settings.status.keybind_removed",
                        &[("combo", &removed.combo_string())],
                    ));
                }
            }
            SettingsHit::VolumeSlider => {
                self.dragging_volume = true;
                if let Some(pct) = self.renderer.volume_from_px(px) {
                    self.audio_net.volume_pct = pct;
                    self.audio_net.muted = false;
                    if let Some(s) = self.audio_state.snapshot.sinks.iter_mut().find(|s| s.is_default) {
                        s.volume_pct = pct;
                        s.muted = false;
                    }
                    self.sys_worker.set_volume(pct);
                    self.mark_dirty();
                }
            }
            SettingsHit::ToggleMute => {
                self.audio_net.muted = !self.audio_net.muted;
                if let Some(s) = self.audio_state.snapshot.sinks.iter_mut().find(|s| s.is_default) {
                    s.muted = self.audio_net.muted;
                }
                self.sys_worker.toggle_mute();
                self.audio_worker.refresh();
                self.mark_dirty();
            }
            SettingsHit::AudioRefresh => {
                self.sys_worker.refresh();
                self.audio_state.loading = true;
                self.audio_worker.refresh();
                self.mark_dirty();
            }
            SettingsHit::AudioSelectSink(name) => {
                self.audio_state.loading = true;
                self.audio_worker.select_sink(name);
                self.mark_dirty();
            }
            SettingsHit::AudioSelectSource(name) => {
                self.audio_state.loading = true;
                self.audio_worker.select_source(name);
                self.mark_dirty();
            }
            SettingsHit::AudioStepMic(delta) => {
                let cur = self
                    .audio_state
                    .snapshot
                    .default_source()
                    .map(|d| d.volume_pct as i32)
                    .unwrap_or(100);
                let next = (cur + delta).clamp(0, 100) as u8;
                if let Some(s) = self.audio_state.snapshot.sources.iter_mut().find(|s| s.is_default) {
                    s.volume_pct = next;
                    s.muted = false;
                }
                self.audio_worker.set_mic_vol(next);
                self.mark_dirty();
            }
            SettingsHit::AudioToggleMicMute => {
                if let Some(s) = self.audio_state.snapshot.sources.iter_mut().find(|s| s.is_default) {
                    s.muted = !s.muted;
                }
                self.audio_worker.toggle_mic_mute();
                self.mark_dirty();
            }
            SettingsHit::AudioStepStream(idx, delta) => {
                if let Some(st) = self.audio_state.snapshot.streams.iter_mut().find(|s| s.index == idx) {
                    let next = (st.volume_pct as i32 + delta).clamp(0, 100) as u8;
                    st.volume_pct = next;
                    st.muted = false;
                    self.audio_worker.set_stream_vol(idx, next);
                    self.mark_dirty();
                }
            }
            SettingsHit::AudioMuteStream(idx, mute) => {
                if let Some(st) = self.audio_state.snapshot.streams.iter_mut().find(|s| s.index == idx) {
                    st.muted = mute;
                    self.audio_worker.set_stream_mute(idx, mute);
                    self.mark_dirty();
                }
            }
            SettingsHit::ToggleWifi => {
                let next = !self.net_state.snapshot.wifi_enabled;
                self.audio_net.wifi_enabled = next;
                self.net_state.snapshot.wifi_enabled = next;
                self.net_state.loading = true;
                self.net_worker.set_wifi(next);
                self.mark_dirty();
            }
            SettingsHit::NetRescan => {
                self.net_state.loading = true;
                self.net_worker.refresh(true);
                self.mark_dirty();
            }
            SettingsHit::NetToggleHotspot => {
                let enable = !self.net_state.snapshot.hotspot_active;
                self.net_state.loading = true;
                self.net_worker.toggle_hotspot(
                    enable,
                    format!("{}-Hotspot", self.host.hostname),
                    "vexel-hotspot".to_string(),
                );
                self.mark_dirty();
            }
            SettingsHit::NetWifiAction(idx) => {
                if let Some(ap) = self.net_state.snapshot.wifi_networks.get(idx).cloned() {
                    if ap.in_use {
                        if let Some(dev) = self.net_state.snapshot.wifi_device.clone() {
                            self.net_state.loading = true;
                            self.net_worker.disconnect_device(dev);
                            self.mark_dirty();
                        }
                    } else if ap.saved || !ap.is_secured() {
                        self.net_state.pw_ssid = None;
                        self.net_state.pw_text.clear();
                        self.net_state.loading = true;
                        self.set_status(vexel_i18n::tf(
                            "shell.quick_settings.net_connecting",
                            &[("ssid", &ap.ssid)],
                        ));
                        self.net_worker.connect_wifi(ap.ssid, None);
                    } else {
                        self.net_state.pw_ssid = Some(ap.ssid);
                        self.net_state.pw_text.clear();
                        self.net_state.pw_reveal = false;
                        self.net_state.focused_field = Some(NetTextField::WifiPassword);
                        self.mark_dirty();
                    }
                }
            }
            SettingsHit::NetDisconnectDevice(dev) => {
                self.net_state.loading = true;
                self.net_worker.disconnect_device(dev);
                self.mark_dirty();
            }
            SettingsHit::NetToggleConn(uuid, active) => {
                self.net_state.loading = true;
                if active {
                    self.net_worker.deactivate_conn(uuid);
                } else {
                    self.net_worker.activate_conn(uuid);
                }
                self.mark_dirty();
            }
            SettingsHit::NetDeleteConn(uuid) => {
                if self.net_state.edit_uuid.as_deref() == Some(uuid.as_str()) {
                    self.net_state.edit_uuid = None;
                }
                self.net_state.loading = true;
                self.net_worker.delete_conn(uuid);
                self.mark_dirty();
            }
            SettingsHit::NetToggleAutoconnect(uuid, en) => {
                self.net_state.loading = true;
                self.net_worker.set_autoconnect(uuid, en);
                self.mark_dirty();
            }
            SettingsHit::NetEditConn(uuid, name) => {
                self.net_state.edit_uuid = Some(uuid.clone());
                self.net_state.edit_name = name;
                self.net_state.edit_manual = false;
                self.net_state.edit_addr.clear();
                self.net_state.edit_gateway.clear();
                self.net_state.edit_dns.clear();
                self.net_worker.load_conn_ip4(uuid);
                self.mark_dirty();
            }
            SettingsHit::NetEditSetManual(manual) => {
                self.net_state.edit_manual = manual;
                self.mark_dirty();
            }
            SettingsHit::NetEditSave => {
                if let Some(uuid) = self.net_state.edit_uuid.clone() {
                    self.net_state.loading = true;
                    self.net_worker.save_conn_ip4(
                        uuid,
                        self.net_state.edit_manual,
                        self.net_state.edit_addr.clone(),
                        self.net_state.edit_gateway.clone(),
                        self.net_state.edit_dns.clone(),
                    );
                    self.mark_dirty();
                }
            }
            SettingsHit::NetEditClose => {
                self.net_state.edit_uuid = None;
                self.net_state.focused_field = None;
                self.mark_dirty();
            }
            SettingsHit::NetFocusField(field) => {
                self.net_state.focused_field = Some(field);
                self.mark_dirty();
            }
            SettingsHit::NetTogglePwReveal => {
                self.net_state.pw_reveal = !self.net_state.pw_reveal;
                self.mark_dirty();
            }
            SettingsHit::NetPwSubmit => {
                if let Some(ssid) = self.net_state.pw_ssid.take() {
                    let pw = std::mem::take(&mut self.net_state.pw_text);
                    self.net_state.focused_field = None;
                    self.net_state.loading = true;
                    self.set_status(vexel_i18n::tf(
                        "shell.quick_settings.net_connecting",
                        &[("ssid", &ssid)],
                    ));
                    self.net_worker.connect_wifi(ssid, Some(pw));
                }
            }
            SettingsHit::NetPwCancel => {
                self.net_state.pw_ssid = None;
                self.net_state.pw_text.clear();
                self.net_state.focused_field = None;
                self.mark_dirty();
            }
            SettingsHit::BtScan => {
                self.bt_state.loading = true;
                self.bt_worker.scan();
                self.mark_dirty();
            }
            SettingsHit::BtTogglePower => {
                let next = !self.bt_state.snapshot.powered;
                self.bt_state.snapshot.powered = next;
                self.bt_state.loading = true;
                self.bt_worker.set_power(next);
                self.mark_dirty();
            }
            SettingsHit::BtToggleDiscoverable => {
                let next = !self.bt_state.snapshot.discoverable;
                self.bt_state.snapshot.discoverable = next;
                self.bt_worker.set_discoverable(next);
                self.mark_dirty();
            }
            SettingsHit::BtToggleConnect(mac, connected) => {
                self.bt_state.loading = true;
                if connected {
                    self.bt_worker.disconnect(mac);
                } else {
                    self.bt_worker.connect(mac);
                }
                self.mark_dirty();
            }
            SettingsHit::BtPair(mac) => {
                self.bt_state.loading = true;
                self.bt_worker.pair(mac);
                self.mark_dirty();
            }
            SettingsHit::BtTrust(mac, trusted) => {
                self.bt_worker.trust(mac, trusted);
                self.mark_dirty();
            }
            SettingsHit::BtRemove(mac) => {
                self.bt_state.loading = true;
                self.bt_worker.remove(mac);
                self.mark_dirty();
            }
            SettingsHit::PowerRefresh => {
                self.power_state.loading = true;
                self.power_worker.refresh();
                self.mark_dirty();
            }
            SettingsHit::PowerSetProfile(prof) => {
                self.power_state.snapshot.active_profile = Some(prof);
                self.power_worker.set_profile(prof);
                self.mark_dirty();
            }
            SettingsHit::PowerSetChargeLimit(bat, pct) => {
                self.power_state.loading = true;
                self.power_worker.set_charge_limit(bat, pct);
                self.mark_dirty();
            }
            SettingsHit::PowerSuspendNow => {
                self.power_worker.suspend_now();
            }
            SettingsHit::SetIdleSuspend(secs) => {
                self.config.idle_suspend_secs = if secs > 0 { Some(secs) } else { None };
                self.save_and_apply();
            }
            SettingsHit::TimeRefresh => {
                self.time_state.loading = true;
                self.time_worker.refresh(false);
                self.mark_dirty();
            }
            SettingsHit::TimeToggleNtp => {
                let next = !self.time_state.snapshot.ntp_enabled;
                self.time_state.loading = true;
                self.time_worker.set_ntp(next);
                self.mark_dirty();
            }
            SettingsHit::TimeSetNtpServer => {
                let val = self.time_state.ntp_server_input.trim().to_string();
                self.time_state.focused_field = None;
                self.time_state.loading = true;
                self.time_worker.set_ntp_servers(val);
                self.mark_dirty();
            }
            SettingsHit::TimeSetTimezone(tz) => {
                self.time_state.loading = true;
                self.time_worker.set_timezone(tz);
                self.mark_dirty();
            }
            SettingsHit::TimeFocusField(field) => {
                self.time_state.focused_field = Some(field);
                self.mark_dirty();
            }
            SettingsHit::TimeSetManual => {
                let val = self.time_state.manual_input.trim().to_string();
                if !val.is_empty() {
                    self.time_state.loading = true;
                    self.time_worker.set_manual_time(val);
                    self.mark_dirty();
                }
            }
            SettingsHit::AppsRefresh => {
                self.tools_worker.refresh_apps();
            }
            SettingsHit::SetDefaultApp(slot_idx, desktop_id) => {
                if let Some(slot) = self.tools_state.default_apps.get_mut(slot_idx) {
                    slot.current = desktop_id.clone();
                    let mimes = slot.apply_mimes.clone();
                    self.tools_worker.set_default_app(desktop_id, mimes);
                    self.mark_dirty();
                }
            }
            SettingsHit::AutostartFocusInput => {
                self.tools_state.autostart_focused = true;
                self.mark_dirty();
            }
            SettingsHit::AutostartAdd => {
                let cmd = self.tools_state.autostart_input.trim().to_string();
                if !cmd.is_empty() && !self.config.autostart.iter().any(|c| c == &cmd) {
                    self.config.autostart.push(cmd);
                    self.tools_state.autostart_input.clear();
                    self.tools_state.autostart_focused = false;
                    self.save_and_apply();
                }
            }
            SettingsHit::AutostartRemove(idx) => {
                if idx < self.config.autostart.len() {
                    self.config.autostart.remove(idx);
                    self.save_and_apply();
                }
            }
            SettingsHit::PrintersRefresh => {
                self.tools_state.printers_loading = true;
                self.tools_worker.refresh_printers(false);
                self.mark_dirty();
            }
            SettingsHit::PrintersDiscover => {
                self.tools_state.printers_loading = true;
                self.tools_worker.refresh_printers(true);
                self.mark_dirty();
            }
            SettingsHit::PrinterSetDefault(name) => {
                self.tools_worker.set_default_printer(name);
            }
            SettingsHit::PrinterTestPage(name) => {
                self.tools_worker.print_test_page(name);
            }
            SettingsHit::PrinterCancelJob(id) => {
                self.tools_worker.cancel_job(id);
            }
            SettingsHit::PrinterAddUri(uri) => {
                self.tools_state.printers_loading = true;
                self.tools_worker.add_printer_uri(uri);
                self.mark_dirty();
            }
            SettingsHit::DisksRefresh => {
                self.tools_state.disks_loading = true;
                self.tools_worker.refresh_disks();
                self.mark_dirty();
            }
            SettingsHit::DiskToggleMount(path, mounted) => {
                self.tools_state.disks_loading = true;
                if mounted {
                    self.tools_worker.unmount_part(path);
                } else {
                    self.tools_worker.mount_part(path);
                }
                self.mark_dirty();
            }
            SettingsHit::DiskEject(path) => {
                self.tools_state.disks_loading = true;
                self.tools_worker.eject_disk(path);
                self.mark_dirty();
            }
            SettingsHit::RefreshAudioNet => {
                self.sys_worker.refresh();
                self.set_status(vexel_i18n::t("settings.status.audio_net_refreshed"));
            }
            SettingsHit::OpenTaskMgr => {
                ipc_spawn("vexel-taskmgr");
            }
            SettingsHit::PickWallpaper => {
                if !self.wallpaper_picking {
                    self.wallpaper_picking = true;
                    let tx = self.wallpaper_tx.clone();
                    let title = vexel_i18n::t("ux.settings_pick_wallpaper");
                    let filter = vexel_i18n::t("ux.settings_images_filter");
                    let _ = std::thread::Builder::new()
                        .name("vexel-wallpaper-pick".into())
                        .spawn(move || {
                            let res = pick_wallpaper_dialog(&title, &filter);
                            let _ = tx.send(res);
                        });
                }
            }
            SettingsHit::ClearWallpaper => {
                self.config.wallpaper = None;
                self.save_and_apply();
                self.set_status(vexel_i18n::t("settings.status.wallpaper_default"));
            }
            SettingsHit::SetLocale(spec) => {
                let is_auto = spec.is_empty() || spec.eq_ignore_ascii_case("auto");
                self.config.locale = if is_auto { None } else { Some(spec.clone()) };
                let active = vexel_i18n::set_locale(&spec);
                self.window.set_title(vexel_i18n::t("settings.window_title"));
                let _ = ipc_set_locale(if is_auto { "auto" } else { &spec });
                self.save_and_apply();
                let meta = vexel_i18n::current_meta();
                let lbl = if is_auto {
                    vexel_i18n::t("common.auto")
                } else {
                    meta.name
                };
                self.set_status(vexel_i18n::tf(
                    "settings.status.locale_set",
                    &[("label", &lbl), ("code", &active)],
                ));
            }
            SettingsHit::SetIdleLock(secs) => {
                self.config.idle_lock_secs = if secs > 0 { Some(secs) } else { None };
                self.save_and_apply();
                if secs == 0 {
                    self.set_status(vexel_i18n::t("settings.status.idle_lock_off"));
                } else {
                    self.set_status(vexel_i18n::tf(
                        "settings.status.idle_lock_min",
                        &[("mins", &(secs / 60).to_string())],
                    ));
                }
            }
            SettingsHit::ToggleUpdatesEnabled => {
                self.config.updates.enabled = !self.config.updates.enabled;
                self.save_and_apply();
                self.set_status(vexel_i18n::t("settings.status.updates_saved"));
            }
            SettingsHit::ToggleUpdatesSystem => {
                self.config.updates.check_system = !self.config.updates.check_system;
                self.save_and_apply();
                self.set_status(vexel_i18n::t("settings.status.updates_saved"));
            }
            SettingsHit::ToggleUpdatesProfile => {
                self.config.updates.check_profile = !self.config.updates.check_profile;
                self.save_and_apply();
                self.set_status(vexel_i18n::t("settings.status.updates_saved"));
            }
            SettingsHit::SetUpdateInterval(hours) => {
                self.config.updates.interval_hours = hours.clamp(1, 720);
                self.save_and_apply();
                self.set_status(vexel_i18n::t("settings.status.updates_saved"));
            }
            SettingsHit::RunUpdateCheckNow => {
                let _ = std::process::Command::new("vexel-store")
                    .args(["--check-updates", "--notify", "--force"])
                    .stdin(std::process::Stdio::null())
                    .stdout(std::process::Stdio::null())
                    .stderr(std::process::Stdio::null())
                    .spawn();
                self.set_status(vexel_i18n::t("settings.status.updates_checking"));
            }
            SettingsHit::SetKbLayout(layout, variant) => {
                self.config.input.keyboard.layout = layout.to_string();
                self.config.input.keyboard.variant = variant.to_string();
                self.save_and_apply();
                if variant.is_empty() {
                    self.set_status(vexel_i18n::tf(
                        "settings.status.kb_layout_set",
                        &[("layout", layout)],
                    ));
                } else {
                    self.set_status(vexel_i18n::tf(
                        "settings.status.kb_layout_variant_set",
                        &[("layout", layout), ("variant", variant)],
                    ));
                }
            }
            SettingsHit::ToggleCapsEscape => {
                let mut opts: Vec<String> = self
                    .config
                    .input
                    .keyboard
                    .options
                    .split(',')
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty())
                    .collect();
                if let Some(pos) = opts.iter().position(|o| o == "caps:escape") {
                    opts.remove(pos);
                    self.config.input.keyboard.options = opts.join(",");
                    self.save_and_apply();
                    self.set_status(vexel_i18n::t("settings.status.caps_escape_off"));
                } else {
                    opts.push("caps:escape".to_string());
                    self.config.input.keyboard.options = opts.join(",");
                    self.save_and_apply();
                    self.set_status(vexel_i18n::t("settings.status.caps_escape_on"));
                }
            }
            SettingsHit::StepRepeatDelay(delta) => {
                let next = (self.config.input.keyboard.repeat_delay + delta).clamp(100, 1000);
                self.config.input.keyboard.repeat_delay = next;
                self.save_and_apply();
            }
            SettingsHit::StepRepeatRate(delta) => {
                let next = (self.config.input.keyboard.repeat_rate + delta).clamp(5, 100);
                self.config.input.keyboard.repeat_rate = next;
                self.save_and_apply();
            }
            SettingsHit::ToggleTapToClick => {
                self.config.input.pointer.tap_to_click = !self.config.input.pointer.tap_to_click;
                self.save_and_apply();
            }
            SettingsHit::ToggleNaturalScroll => {
                self.config.input.pointer.natural_scroll = !self.config.input.pointer.natural_scroll;
                self.save_and_apply();
            }
            SettingsHit::ToggleFlatAccel => {
                self.config.input.pointer.flat_accel = !self.config.input.pointer.flat_accel;
                self.save_and_apply();
            }
            SettingsHit::StepAccelSpeed(delta_hundredths) => {
                if delta_hundredths == 0 {
                    self.config.input.pointer.accel_speed = 0.0;
                } else {
                    let next = ((self.config.input.pointer.accel_speed * 100.0).round() as i32
                        + delta_hundredths)
                        .clamp(-100, 100) as f64
                        / 100.0;
                    self.config.input.pointer.accel_speed = next;
                }
                self.save_and_apply();
            }
            SettingsHit::ToggleFocusFollowsMouse => {
                self.config.focus_follows_mouse = !self.config.focus_follows_mouse;
                self.save_and_apply();
            }
            SettingsHit::SetDesktopCount(cnt) => {
                self.config.desktops = cnt.clamp(1, 9);
                self.save_and_apply();
            }
            SettingsHit::ToggleTaskbarTelemetry => {
                self.config.taskbar.show_telemetry = !self.config.taskbar.show_telemetry;
                self.save_and_apply();
            }
            SettingsHit::ToggleTaskbarDesktops => {
                self.config.taskbar.show_desktops = !self.config.taskbar.show_desktops;
                self.save_and_apply();
            }
            SettingsHit::SetTaskbarKbLayout(mode) => {
                self.config.taskbar.show_keyboard_layout = mode;
                self.save_and_apply();
            }
            SettingsHit::ToggleTaskbarSearch => {
                self.config.taskbar.show_search = !self.config.taskbar.show_search;
                self.save_and_apply();
            }
            SettingsHit::ToggleTaskbarDate => {
                self.config.taskbar.show_date = !self.config.taskbar.show_date;
                self.save_and_apply();
            }
            SettingsHit::ToggleTaskbarSliver => {
                self.config.taskbar.show_desktop_sliver = !self.config.taskbar.show_desktop_sliver;
                self.save_and_apply();
            }
            SettingsHit::AddPresetRule(pid) => {
                let rule = match pid {
                    0 => WindowRule {
                        app_id: Some("pavucontrol".into()),
                        floating: Some(true),
                        center: Some(true),
                        width: Some(820),
                        height: Some(540),
                        ..Default::default()
                    },
                    1 => WindowRule {
                        app_id: Some("vexel-taskmgr".into()),
                        desktop: Some(2),
                        ..Default::default()
                    },
                    _ => WindowRule {
                        app_id: Some("vexel-clip".into()),
                        floating: Some(true),
                        center: Some(true),
                        sticky: Some(true),
                        ..Default::default()
                    },
                };
                self.config.window_rules.push(rule);
                self.save_and_apply();
            }
            SettingsHit::DeleteWindowRule(idx) => {
                if idx < self.config.window_rules.len() {
                    self.config.window_rules.remove(idx);
                    self.save_and_apply();
                }
            }
            SettingsHit::ReloadWm => match ipc_reload() {
                Ok(()) => {
                    vexel_i18n::reload();
                    self.window.set_title(vexel_i18n::t("settings.window_title"));
                    self.refresh_wm_state();
                    self.set_status(vexel_i18n::t("settings.status.wm_reloaded"));
                }
                Err(e) => self.set_status(vexel_i18n::tf(
                    "settings.status.reload_failed",
                    &[("error", &e)],
                )),
            },
            SettingsHit::OpenConfigDir => {
                let dir = self
                    .config_path
                    .parent()
                    .map(|p| p.display().to_string())
                    .unwrap_or_else(|| ".".to_string());
                let _ = std::fs::create_dir_all(&dir);
                ipc_spawn(&format!("vexel-files {dir}"));
            }
            SettingsHit::ResetDefaults => {
                self.config = VexelConfig::default();
                self.unsaved = true;
                self.set_status(vexel_i18n::t("settings.status.defaults_loaded"));
            }
            SettingsHit::SaveAndApply => {
                self.save_and_apply();
            }
            SettingsHit::ToggleDropdown(id) => {
                if self.open_dropdown == Some(id) {
                    self.open_dropdown = None;
                    self.dropdown_filter.clear();
                    self.dropdown_filter.focused = false;
                } else {
                    self.open_dropdown = Some(id);
                    self.dropdown_filter.clear();
                    self.dropdown_filter.focused = true;
                    self.dropdown_scroll = 0.0;
                }
                self.mark_dirty();
            }
            SettingsHit::CloseDropdown => {
                self.open_dropdown = None;
                self.dropdown_filter.clear();
                self.dropdown_filter.focused = false;
                self.dropdown_scroll = 0.0;
                self.mark_dirty();
            }
            SettingsHit::FocusDropdownFilter => {
                self.dropdown_filter.focused = true;
                self.mark_dirty();
            }
            SettingsHit::ScaleSlider => {
                self.dragging_scale_slider = true;
                if let Some(pct) = self.renderer.scale_pct_from_px(px) {
                    self.apply_global_scale(pct as f32 / 100.0);
                }
            }
            SettingsHit::NightLightSlider => {
                self.dragging_night_slider = true;
                if let Some(k) = self.renderer.night_temp_from_px(px) {
                    self.config.night_light_temp_k = k;
                    self.config.night_light_enabled = k < 6500;
                    self.unsaved = true;
                    self.mark_dirty();
                }
            }
            SettingsHit::AccelSlider => {
                self.dragging_accel_slider = true;
                if let Some(val) = self.renderer.accel_from_px(px) {
                    self.config.input.pointer.accel_speed = val as f64 / 100.0;
                    self.unsaved = true;
                    self.mark_dirty();
                }
            }
            SettingsHit::SetNewActionKind(kind) => {
                self.new_action_kind = kind;
                self.mark_dirty();
            }
        }
    }

    fn apply_global_scale(&mut self, scale: f32) {
        self.config.ui_scale = Some(scale);
        self.theme.typography.ui_scale = scale;
        self.unsaved = true;
        let pct = format!("{:.0}", scale * 100.0);
        match ipc_set_scale(scale) {
            Ok(()) => {
                self.refresh_wm_state();
                self.set_status(vexel_i18n::tf(
                    "settings.status.scale_live",
                    &[("pct", &pct)],
                ));
            }
            Err(e) => self.set_status(vexel_i18n::tf(
                "settings.status.scale_staged",
                &[("pct", &pct), ("error", &e)],
            )),
        }
    }

    fn render(&mut self, qh: &QueueHandle<Self>) {
        if !self.configured || self.width < 16 || self.height < 16 {
            return;
        }

        let buf_scale = self.buf_scale.clamp(1, 3);
        let phys_w = self.width * buf_scale;
        let phys_h = self.height * buf_scale;

        let new_combo = self.new_combo_display();

        let need_new = self
            .canvas
            .as_ref()
            .map(|c| c.width() != phys_w || c.height() != phys_h)
            .unwrap_or(true);
        if need_new {
            self.canvas = Canvas::new(phys_w, phys_h);
            self.hover_damage_only = None;
        }
        let Some(canvas) = self.canvas.as_mut() else {
            return;
        };

        let status_now = if self
            .status_until
            .map(|t| Instant::now() < t)
            .unwrap_or(false)
        {
            self.status_msg.as_str()
        } else {
            ""
        };

        let search_query = self.search_input.text().to_string();
        let ui_state = UiState {
            theme: &self.theme,
            themes: &self.themes,
            config: &self.config,
            config_path: &self.config_path,
            unsaved: self.unsaved,
            page: self.page,
            outputs: &self.outputs,
            selected_output: self.selected_output,
            stats: self.stats.as_ref(),
            host: &self.host,
            audio_net: &self.audio_net,
            net: &self.net_state,
            bt: &self.bt_state,
            audio: &self.audio_state,
            power: &self.power_state,
            time: &self.time_state,
            tools: &self.tools_state,
            ui_fonts: &self.ui_fonts,
            mono_fonts: &self.mono_fonts,
            ui_font_page: self.ui_font_page,
            mono_font_page: self.mono_font_page,
            kb_scroll: self.kb_scroll,
            capturing_row: self.capturing_row,
            new_combo_label: &new_combo,
            new_action_kind: self.new_action_kind,
            new_cmd_focused: self.new_cmd_focused,
            page_scroll: self.page_scroll,
            sidebar_scroll: self.sidebar_scroll,
            open_dropdown: self.open_dropdown,
            dropdown_scroll: self.dropdown_scroll,
            confirm_discard: self.confirm_discard,
            dragging_scrollbar: self.dragging_scrollbar.is_some(),
            search_query: &search_query,
            hovered: self.hovered.as_ref(),
            status_msg: status_now,
        };

        self.renderer.render(
            canvas,
            &mut self.text_engine,
            buf_scale as f32,
            &ui_state,
            &mut self.search_input,
            &mut self.new_cmd_input,
            &mut self.dropdown_filter,
        );

        let stride = (phys_w * 4) as i32;
        let Ok((buffer, shm_slice)) = self.pool.create_buffer(
            phys_w as i32,
            phys_h as i32,
            stride,
            wl_shm::Format::Xrgb8888,
        ) else {
            warn!("failed to allocate shm buffer for vexel-settings");
            return;
        };

        canvas.write_wl_shm_argb8888(shm_slice);

        let surf = self.window.wl_surface();
        surf.set_buffer_scale(buf_scale as i32);
        let _ = buffer.attach_to(surf);
        if let Some((dx, dy, dw, dh)) = self.hover_damage_only.take() {
            let cx = dx.clamp(0, phys_w as i32);
            let cy = dy.clamp(0, phys_h as i32);
            let cw = dw.min((phys_w as i32 - cx).max(1));
            let ch = dh.min((phys_h as i32 - cy).max(1));
            surf.damage_buffer(cx, cy, cw, ch);
        } else {
            surf.damage_buffer(0, 0, phys_w as i32, phys_h as i32);
        }
        surf.frame(qh, surf.clone());
        self.frame_pending = true;
        self.last_commit = Instant::now();
        surf.commit();
        self.dirty = false;
    }
}

fn keysym_to_config_name(sym: Keysym) -> Option<String> {
    match sym {
        // Ignore pure modifier presses during shortcut capture
        Keysym::Shift_L
        | Keysym::Shift_R
        | Keysym::Control_L
        | Keysym::Control_R
        | Keysym::Alt_L
        | Keysym::Alt_R
        | Keysym::Super_L
        | Keysym::Super_R
        | Keysym::Meta_L
        | Keysym::Meta_R
        | Keysym::Caps_Lock => None,
        Keysym::Return | Keysym::KP_Enter => Some("Return".into()),
        Keysym::space => Some("Space".into()),
        Keysym::Tab => Some("Tab".into()),
        Keysym::Escape => Some("Escape".into()),
        Keysym::BackSpace => Some("BackSpace".into()),
        Keysym::Delete => Some("Delete".into()),
        Keysym::Insert => Some("Insert".into()),
        Keysym::Home => Some("Home".into()),
        Keysym::End => Some("End".into()),
        Keysym::Page_Up => Some("Page_Up".into()),
        Keysym::Page_Down => Some("Page_Down".into()),
        Keysym::Print => Some("Print".into()),
        Keysym::XF86_AudioRaiseVolume => Some("XF86AudioRaiseVolume".into()),
        Keysym::XF86_AudioLowerVolume => Some("XF86AudioLowerVolume".into()),
        Keysym::XF86_AudioMute => Some("XF86AudioMute".into()),
        Keysym::XF86_MonBrightnessUp => Some("XF86MonBrightnessUp".into()),
        Keysym::XF86_MonBrightnessDown => Some("XF86MonBrightnessDown".into()),
        Keysym::minus => Some("minus".into()),
        Keysym::equal => Some("equal".into()),
        Keysym::Left => Some("Left".into()),
        Keysym::Right => Some("Right".into()),
        Keysym::Up => Some("Up".into()),
        Keysym::Down => Some("Down".into()),
        Keysym::F1 => Some("F1".into()),
        Keysym::F2 => Some("F2".into()),
        Keysym::F3 => Some("F3".into()),
        Keysym::F4 => Some("F4".into()),
        Keysym::F5 => Some("F5".into()),
        Keysym::F6 => Some("F6".into()),
        Keysym::F7 => Some("F7".into()),
        Keysym::F8 => Some("F8".into()),
        Keysym::F9 => Some("F9".into()),
        Keysym::F10 => Some("F10".into()),
        Keysym::F11 => Some("F11".into()),
        Keysym::F12 => Some("F12".into()),
        other => {
            let raw = other.raw();
            if (b'a' as u32..=b'z' as u32).contains(&raw)
                || (b'0' as u32..=b'9' as u32).contains(&raw)
            {
                Some((raw as u8 as char).to_string())
            } else if (b'A' as u32..=b'Z' as u32).contains(&raw) {
                Some(((raw as u8 as char).to_ascii_lowercase()).to_string())
            } else {
                None
            }
        }
    }
}

impl CompositorHandler for SettingsApp {
    fn scale_factor_changed(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &wl_surface::WlSurface,
        new_factor: i32,
    ) {
        let next = new_factor.clamp(1, 3) as u32;
        if self.buf_scale != next {
            self.buf_scale = next;
            self.mark_dirty();
        }
    }
    fn transform_changed(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &wl_surface::WlSurface,
        _: wl_output::Transform,
    ) {
    }
    fn frame(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &wl_surface::WlSurface,
        _: u32,
    ) {
        self.frame_pending = false;
    }
    fn surface_enter(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &wl_surface::WlSurface,
        _: &wl_output::WlOutput,
    ) {
    }
    fn surface_leave(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &wl_surface::WlSurface,
        _: &wl_output::WlOutput,
    ) {
    }
}

impl OutputHandler for SettingsApp {
    fn output_state(&mut self) -> &mut OutputState {
        &mut self.output_state
    }
    fn new_output(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_output::WlOutput) {}
    fn update_output(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_output::WlOutput) {}
    fn output_destroyed(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_output::WlOutput) {}
}

impl WindowHandler for SettingsApp {
    fn request_close(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &Window) {
        self.request_exit();
    }

    fn configure(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &Window,
        configure: WindowConfigure,
        _: u32,
    ) {
        let (nw, nh) = configure.new_size;
        if let Some(w) = nw {
            self.width = w.get().max(720);
        }
        if let Some(h) = nh {
            self.height = h.get().max(480);
        }
        self.configured = true;
        self.mark_dirty();
    }
}

impl SeatHandler for SettingsApp {
    fn seat_state(&mut self) -> &mut SeatState {
        &mut self.seat_state
    }
    fn new_seat(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_seat::WlSeat) {}

    fn new_capability(
        &mut self,
        _: &Connection,
        qh: &QueueHandle<Self>,
        seat: wl_seat::WlSeat,
        capability: Capability,
    ) {
        if capability == Capability::Keyboard && self.keyboard.is_none() {
            if let Ok(kb) = self.seat_state.get_keyboard(qh, &seat, None) {
                self.keyboard = Some(kb);
            }
        }
        if capability == Capability::Pointer && self.pointer.is_none() {
            if let Ok(ptr) = self.seat_state.get_pointer(qh, &seat) {
                self.pointer = Some(ptr);
            }
        }
    }

    fn remove_capability(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: wl_seat::WlSeat,
        capability: Capability,
    ) {
        if capability == Capability::Keyboard {
            if let Some(kb) = self.keyboard.take() {
                kb.release();
            }
        }
        if capability == Capability::Pointer {
            if let Some(ptr) = self.pointer.take() {
                ptr.release();
            }
        }
    }

    fn remove_seat(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_seat::WlSeat) {}
}

impl KeyboardHandler for SettingsApp {
    fn enter(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &wl_keyboard::WlKeyboard,
        _: &wl_surface::WlSurface,
        _: u32,
        _: &[u32],
        _: &[Keysym],
    ) {
    }
    fn leave(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &wl_keyboard::WlKeyboard,
        _: &wl_surface::WlSurface,
        _: u32,
    ) {
        self.key_repeater.clear();
    }

    fn press_key(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &wl_keyboard::WlKeyboard,
        _: u32,
        event: KeyEvent,
    ) {
        let sym = event.keysym;

        // 0. Unsaved-changes confirmation modal
        if self.confirm_discard {
            match sym {
                Keysym::Escape => {
                    self.confirm_discard = false;
                    self.mark_dirty();
                }
                Keysym::Return | Keysym::KP_Enter => {
                    self.exit = true;
                }
                _ => {}
            }
            return;
        }

        // 0b. Open Dropdown Filter / Escape dismissal
        if self.open_dropdown.is_some() {
            if sym == Keysym::Escape {
                self.open_dropdown = None;
                self.dropdown_filter.clear();
                self.dropdown_filter.focused = false;
                self.dropdown_scroll = 0.0;
                self.mark_dirty();
                return;
            }
            if self.dropdown_filter.focused {
                let key = keysym_to_input_key(sym, event.utf8.as_deref());
                match self.dropdown_filter.handle_key(
                    key,
                    event.utf8.as_deref(),
                    self.modifiers.ctrl,
                    self.modifiers.shift,
                    self.modifiers.alt,
                ) {
                    TextInputEvent::Changed => {
                        self.dropdown_scroll = 0.0;
                        self.mark_dirty();
                        if !matches!(sym, Keysym::Escape | Keysym::Return | Keysym::KP_Enter) {
                            self.key_repeater.on_press((event.raw_code, sym, event.utf8));
                        }
                    }
                    TextInputEvent::Moved => {
                        self.mark_dirty();
                    }
                    TextInputEvent::Cancelled | TextInputEvent::Submitted => {
                        self.open_dropdown = None;
                        self.dropdown_filter.clear();
                        self.dropdown_filter.focused = false;
                        self.dropdown_scroll = 0.0;
                        self.mark_dirty();
                    }
                    TextInputEvent::Ignored => {}
                }
                return;
            }
        }

        // 1. Live shortcut capture mode
        if let Some(target) = self.capturing_row {
            if sym == Keysym::Escape
                && !self.modifiers.ctrl
                && !self.modifiers.alt
                && !self.modifiers.logo
                && !self.modifiers.shift
            {
                self.capturing_row = None;
                self.mark_dirty();
                return;
            }
            if let Some(key_name) = keysym_to_config_name(sym) {
                let mods = VexelMods {
                    super_key: self.modifiers.logo,
                    alt: self.modifiers.alt,
                    ctrl: self.modifiers.ctrl,
                    shift: self.modifiers.shift,
                };
                match target {
                    None => {
                        self.new_mods = mods;
                        self.new_key = key_name;
                    }
                    Some(row_idx) => {
                        let dup = self.config.keybinds.iter().enumerate().any(|(i, b)| {
                            i != row_idx
                                && b.mods == mods
                                && b.key.eq_ignore_ascii_case(&key_name)
                        });
                        if let Some(kb) = self.config.keybinds.get_mut(row_idx) {
                            kb.mods = mods;
                            kb.key = key_name;
                            let lbl = kb.combo_string();
                            self.unsaved = true;
                            let mut msg = vexel_i18n::tf(
                                "ux.settings_bind_updated",
                                &[("key", &lbl)],
                            );
                            if dup {
                                msg.push_str(" (⚠ duplicate)");
                            }
                            self.set_status(msg);
                        }
                    }
                }
                self.capturing_row = None;
                self.mark_dirty();
            }
            return;
        }

        // Global Save / Quit / Search shortcuts
        if self.modifiers.ctrl && (sym == Keysym::s || sym == Keysym::S) {
            self.save_and_apply();
            return;
        }
        if self.modifiers.ctrl && (sym == Keysym::q || sym == Keysym::Q) {
            self.request_exit();
            return;
        }
        if self.modifiers.ctrl && (sym == Keysym::f || sym == Keysym::F) {
            self.search_input.focused = true;
            self.new_cmd_focused = false;
            self.mark_dirty();
            return;
        }
        if self.modifiers.ctrl && matches!(sym, Keysym::Tab | Keysym::ISO_Left_Tab) {
            let delta = if self.modifiers.shift || sym == Keysym::ISO_Left_Tab {
                -1
            } else {
                1
            };
            self.step_sidebar_page(delta, true);
            return;
        }

        // 2b. Inline Network text input (Wi-Fi password / IPv4 / Gateway / DNS)
        if let Some(field) = self.net_state.focused_field {
            match sym {
                Keysym::Escape => {
                    if field == NetTextField::WifiPassword {
                        self.net_state.pw_ssid = None;
                        self.net_state.pw_text.clear();
                    }
                    self.net_state.focused_field = None;
                    self.mark_dirty();
                }
                Keysym::Return | Keysym::KP_Enter => {
                    if field == NetTextField::WifiPassword {
                        self.handle_click(SettingsHit::NetPwSubmit, 0.0);
                    } else {
                        self.handle_click(SettingsHit::NetEditSave, 0.0);
                    }
                }
                Keysym::Tab => {
                    self.net_state.focused_field = Some(match field {
                        NetTextField::WifiPassword => NetTextField::WifiPassword,
                        NetTextField::Ip4Addr => NetTextField::Ip4Gateway,
                        NetTextField::Ip4Gateway => NetTextField::Ip4Dns,
                        NetTextField::Ip4Dns => NetTextField::Ip4Addr,
                    });
                    self.mark_dirty();
                }
                Keysym::BackSpace => {
                    let target = match field {
                        NetTextField::WifiPassword => &mut self.net_state.pw_text,
                        NetTextField::Ip4Addr => &mut self.net_state.edit_addr,
                        NetTextField::Ip4Gateway => &mut self.net_state.edit_gateway,
                        NetTextField::Ip4Dns => &mut self.net_state.edit_dns,
                    };
                    target.pop();
                    self.mark_dirty();
                }
                _ => {
                    if let Some(ref utf8) = event.utf8 {
                        let target = match field {
                            NetTextField::WifiPassword => &mut self.net_state.pw_text,
                            NetTextField::Ip4Addr => &mut self.net_state.edit_addr,
                            NetTextField::Ip4Gateway => &mut self.net_state.edit_gateway,
                            NetTextField::Ip4Dns => &mut self.net_state.edit_dns,
                        };
                        let mut changed = false;
                        for ch in utf8.chars() {
                            if !ch.is_control() && target.len() < 128 {
                                target.push(ch);
                                changed = true;
                            }
                        }
                        if changed {
                            self.mark_dirty();
                        }
                    }
                }
            }
            return;
        }

        // 2c. Inline Date/Time text input (Manual time / Timezone filter)
        if let Some(field) = self.time_state.focused_field {
            match sym {
                Keysym::Escape => {
                    self.time_state.focused_field = None;
                    self.mark_dirty();
                }
                Keysym::Return | Keysym::KP_Enter => {
                    if field == TimeTextField::ManualTime {
                        self.handle_click(SettingsHit::TimeSetManual, 0.0);
                    } else if field == TimeTextField::NtpServer {
                        self.handle_click(SettingsHit::TimeSetNtpServer, 0.0);
                    } else {
                        self.time_state.focused_field = None;
                        self.mark_dirty();
                    }
                }
                Keysym::BackSpace => {
                    let target = match field {
                        TimeTextField::ManualTime => &mut self.time_state.manual_input,
                        TimeTextField::NtpServer => &mut self.time_state.ntp_server_input,
                        TimeTextField::TzFilter => &mut self.time_state.tz_filter,
                    };
                    target.pop();
                    self.mark_dirty();
                }
                _ => {
                    if let Some(ref utf8) = event.utf8 {
                        let target = match field {
                            TimeTextField::ManualTime => &mut self.time_state.manual_input,
                            TimeTextField::NtpServer => &mut self.time_state.ntp_server_input,
                            TimeTextField::TzFilter => &mut self.time_state.tz_filter,
                        };
                        let mut changed = false;
                        for ch in utf8.chars() {
                            if !ch.is_control() && target.len() < 128 {
                                target.push(ch);
                                changed = true;
                            }
                        }
                        if changed {
                            self.mark_dirty();
                        }
                    }
                }
            }
            return;
        }

        // 2d. Inline Autostart command input
        if self.tools_state.autostart_focused {
            match sym {
                Keysym::Escape => {
                    self.tools_state.autostart_focused = false;
                    self.mark_dirty();
                }
                Keysym::Return | Keysym::KP_Enter => {
                    self.handle_click(SettingsHit::AutostartAdd, 0.0);
                }
                Keysym::BackSpace => {
                    self.tools_state.autostart_input.pop();
                    self.mark_dirty();
                }
                _ => {
                    if let Some(ref utf8) = event.utf8 {
                        for ch in utf8.chars() {
                            if !ch.is_control() && self.tools_state.autostart_input.len() < 160 {
                                self.tools_state.autostart_input.push(ch);
                                self.mark_dirty();
                            }
                        }
                    }
                }
            }
            return;
        }

        // 2a. Sidebar Search Input
        if self.search_input.focused {
            if matches!(sym, Keysym::Down | Keysym::Up) {
                let delta = if sym == Keysym::Down { 1 } else { -1 };
                self.step_sidebar_page(delta, false);
                self.key_repeater.on_press((event.raw_code, sym, event.utf8));
                return;
            }
            let key = keysym_to_input_key(sym, event.utf8.as_deref());
            match self.search_input.handle_key(
                key,
                event.utf8.as_deref(),
                self.modifiers.ctrl,
                self.modifiers.shift,
                self.modifiers.alt,
            ) {
                TextInputEvent::Changed | TextInputEvent::Moved => {
                    self.sidebar_scroll = 0.0;
                    self.mark_dirty();
                    if !matches!(sym, Keysym::Escape | Keysym::Return | Keysym::KP_Enter) {
                        self.key_repeater.on_press((event.raw_code, sym, event.utf8));
                    }
                }
                TextInputEvent::Cancelled => {
                    if !self.search_input.is_empty() {
                        self.search_input.clear();
                        self.sidebar_scroll = 0.0;
                    } else {
                        self.search_input.focused = false;
                    }
                    self.mark_dirty();
                }
                TextInputEvent::Submitted => {
                    let pages = filtered_nav_pages(self.search_input.text());
                    if let Some(&first) = pages.first() {
                        if !pages.contains(&self.page) {
                            self.ensure_sidebar_index_visible(0);
                            self.select_page(first);
                        }
                    }
                    self.search_input.focused = false;
                    self.mark_dirty();
                }
                TextInputEvent::Ignored => {}
            }
            return;
        }

        // 2b. Command input text box
        if self.new_cmd_focused {
            let key = keysym_to_input_key(sym, event.utf8.as_deref());
            match self.new_cmd_input.handle_key(
                key,
                event.utf8.as_deref(),
                self.modifiers.ctrl,
                self.modifiers.shift,
                self.modifiers.alt,
            ) {
                TextInputEvent::Changed | TextInputEvent::Moved => {
                    self.mark_dirty();
                    if !matches!(sym, Keysym::Escape | Keysym::Return | Keysym::KP_Enter) {
                        self.key_repeater.on_press((event.raw_code, sym, event.utf8));
                    }
                }
                TextInputEvent::Cancelled => {
                    self.new_cmd_focused = false;
                    self.new_cmd_input.focused = false;
                    self.mark_dirty();
                }
                TextInputEvent::Submitted => {
                    self.new_cmd_focused = false;
                    self.new_cmd_input.focused = false;
                    self.key_repeater.clear();
                    self.handle_click(SettingsHit::AddKeybind, 0.0);
                }
                TextInputEvent::Ignored => {}
            }
            return;
        }

        // 3. Sidebar keyboard navigation & page shortcuts (never exit on bare Escape!)
        match sym {
            Keysym::Down | Keysym::j => {
                self.step_sidebar_page(1, false);
                if sym == Keysym::Down {
                    self.key_repeater.on_press((event.raw_code, sym, event.utf8));
                }
            }
            Keysym::Up | Keysym::k => {
                self.step_sidebar_page(-1, false);
                if sym == Keysym::Up {
                    self.key_repeater.on_press((event.raw_code, sym, event.utf8));
                }
            }
            Keysym::Home => self.select_sidebar_edge(false),
            Keysym::End => self.select_sidebar_edge(true),
            Keysym::Page_Down => {
                self.page_scroll = (self.page_scroll + 240.0).clamp(0.0, self.renderer.content_max_scroll);
                self.mark_dirty();
            }
            Keysym::Page_Up => {
                self.page_scroll = (self.page_scroll - 240.0).clamp(0.0, self.renderer.content_max_scroll);
                self.mark_dirty();
            }
            Keysym::slash => {
                self.search_input.focused = true;
                self.mark_dirty();
            }
            Keysym::_1 => self.select_page(SettingsPage::Appearance),
            Keysym::_2 => self.select_page(SettingsPage::Fonts),
            Keysym::_3 => self.select_page(SettingsPage::Displays),
            Keysym::_4 => self.select_page(SettingsPage::Input),
            Keysym::_5 => self.select_page(SettingsPage::Desktop),
            Keysym::_6 => self.select_page(SettingsPage::Keybinds),
            Keysym::_7 => self.select_page(SettingsPage::Network),
            Keysym::_8 => self.select_page(SettingsPage::Bluetooth),
            Keysym::_9 => self.select_page(SettingsPage::Audio),
            Keysym::_0 => self.select_page(SettingsPage::System),
            _ => {}
        }
    }

    fn release_key(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &wl_keyboard::WlKeyboard,
        _: u32,
        event: KeyEvent,
    ) {
        self.key_repeater.on_release_if(|(code, _, _)| *code == event.raw_code);
    }

    fn update_modifiers(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &wl_keyboard::WlKeyboard,
        _: u32,
        modifiers: Modifiers,
        _: u32,
    ) {
        self.modifiers = modifiers;
    }
}

impl PointerHandler for SettingsApp {
    fn pointer_frame(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &wl_pointer::WlPointer,
        events: &[PointerEvent],
    ) {
        let bs = self.buf_scale.clamp(1, 3);
        for ev in events {
            let px = (ev.position.0 * bs as f64) as f32;
            let py = (ev.position.1 * bs as f64) as f32;

            match ev.kind {
                PointerEventKind::Enter { .. } | PointerEventKind::Motion { .. } => {
                    if self.confirm_discard {
                        let next_hov = self.renderer.confirm_rects.and_then(|(ok, cancel)| {
                            if ok.contains(px, py) {
                                Some(true)
                            } else if cancel.contains(px, py) {
                                Some(false)
                            } else {
                                None
                            }
                        });
                        if next_hov != self.renderer.hovered_confirm {
                            self.renderer.hovered_confirm = next_hov;
                            self.mark_dirty();
                        }
                        continue;
                    }
                    if let Some((is_kb, grab_off)) = self.dragging_scrollbar {
                        if is_kb {
                            if let Some(sb) = self.renderer.kb_scrollbar {
                                let next = sb.offset_for_pointer(py, grab_off);
                                if next != self.kb_scroll {
                                    self.kb_scroll = next;
                                    self.mark_dirty();
                                }
                            }
                        } else if let Some(sb) = self.renderer.content_scrollbar {
                            let next = (sb.offset_for_pointer(py, grab_off) as f32)
                                .clamp(0.0, self.renderer.content_max_scroll);
                            if (next - self.page_scroll).abs() > 0.25 {
                                self.page_scroll = next;
                                self.mark_dirty();
                            }
                        }
                        continue;
                    }
                    if self.dragging_volume {
                        if let Some(pct) = self.renderer.volume_from_px(px) {
                            if pct != self.audio_net.volume_pct {
                                self.audio_net.volume_pct = pct;
                                self.audio_net.muted = false;
                                if let Some(s) = self.audio_state.snapshot.sinks.iter_mut().find(|s| s.is_default) {
                                    s.volume_pct = pct;
                                    s.muted = false;
                                }
                                self.sys_worker.set_volume(pct);
                                self.mark_dirty();
                            }
                        }
                        continue;
                    }
                    if self.dragging_scale_slider {
                        if let Some(pct) = self.renderer.scale_pct_from_px(px) {
                            let cur = (self.config.ui_scale.unwrap_or(self.theme.typography.ui_scale) * 100.0).round() as u32;
                            if pct != cur {
                                self.apply_global_scale(pct as f32 / 100.0);
                            }
                        }
                        continue;
                    }
                    if self.dragging_night_slider {
                        if let Some(k) = self.renderer.night_temp_from_px(px) {
                            if k != self.config.night_light_temp_k {
                                self.config.night_light_temp_k = k;
                                self.config.night_light_enabled = k < 6500;
                                self.unsaved = true;
                                self.mark_dirty();
                            }
                        }
                        continue;
                    }
                    if self.dragging_accel_slider {
                        if let Some(val) = self.renderer.accel_from_px(px) {
                            let cur = (self.config.input.pointer.accel_speed * 100.0).round() as i32;
                            if val != cur {
                                self.config.input.pointer.accel_speed = val as f64 / 100.0;
                                self.unsaved = true;
                                self.mark_dirty();
                            }
                        }
                        continue;
                    }
                    let sb_hov = self
                        .renderer
                        .hit_test_scrollbar(px, py, bs as f32)
                        .is_some();
                    if sb_hov != self.renderer.hovered_scrollbar {
                        self.renderer.hovered_scrollbar = sb_hov;
                        self.mark_dirty();
                    }
                    let hit = self.renderer.hit_test(px, py);
                    if hit != self.hovered {
                        let r1 = self.hovered.as_ref().and_then(|h| self.renderer.hit_rect_for(h));
                        let r2 = hit.as_ref().and_then(|h| self.renderer.hit_rect_for(h));
                        self.hovered = hit;
                        self.mark_hover_dirty(union_damage_rects(r1, r2));
                    }
                }
                PointerEventKind::Leave { .. } => {
                    // Keep dragging_volume and dragging_scrollbar alive until Release
                    if self.hovered.is_some()
                        || self.renderer.hovered_scrollbar
                        || self.renderer.hovered_confirm.is_some()
                    {
                        let rect = if self.renderer.hovered_scrollbar
                            || self.renderer.hovered_confirm.is_some()
                        {
                            None
                        } else {
                            self.hovered.as_ref().and_then(|h| self.renderer.hit_rect_for(h))
                        };
                        self.hovered = None;
                        self.renderer.hovered_scrollbar = false;
                        self.renderer.hovered_confirm = None;
                        self.mark_hover_dirty(rect);
                    }
                }
                PointerEventKind::Press { button, .. } if button == BTN_LEFT => {
                    if self.confirm_discard {
                        if let Some((ok, cancel)) = self.renderer.confirm_rects {
                            if ok.contains(px, py) {
                                self.exit = true;
                            } else if cancel.contains(px, py) {
                                self.confirm_discard = false;
                                self.mark_dirty();
                            }
                        }
                        continue;
                    }

                    // Active dropdown overlay captures clicks first (filter clear, item pick, or dismiss)
                    if self.open_dropdown.is_some() {
                        if let Some(draw_res) = self.renderer.dropdown_filter_draw {
                            if draw_res.action_rect.is_some_and(|r| r.contains(px, py)) {
                                self.dropdown_filter.clear();
                                self.dropdown_filter.focused = true;
                                self.dropdown_scroll = 0.0;
                                self.mark_dirty();
                                continue;
                            }
                        }
                        if let Some(hit) = self.renderer.hit_test(px, py) {
                            self.hover_damage_only = None;
                            self.handle_click(hit, px);
                        } else {
                            self.open_dropdown = None;
                            self.dropdown_filter.clear();
                            self.dropdown_filter.focused = false;
                            self.mark_dirty();
                        }
                        continue;
                    }

                    // Search box click & clear button
                    if let Some(draw_res) = self.renderer.search_input_draw {
                        if draw_res.action_rect.is_some_and(|r| r.contains(px, py)) {
                            self.search_input.clear();
                            self.search_input.focused = true;
                            self.new_cmd_focused = false;
                            self.mark_dirty();
                            continue;
                        }
                        if draw_res.box_rect.contains(px, py) {
                            self.search_input.focused = true;
                            self.new_cmd_focused = false;
                            self.capturing_row = None;
                            self.mark_dirty();
                            continue;
                        }
                    }

                    // Keybind command clear button
                    if let Some(draw_res) = self.renderer.cmd_input_draw {
                        if draw_res.action_rect.is_some_and(|r| r.contains(px, py)) {
                            self.new_cmd_input.clear();
                            self.new_cmd_focused = true;
                            self.mark_dirty();
                            continue;
                        }
                    }

                    // Scrollbar click/drag
                    if let Some((is_kb, sb, sb_hit)) =
                        self.renderer.hit_test_scrollbar(px, py, bs as f32)
                    {
                        match sb_hit {
                            ScrollbarHit::Thumb => {
                                self.dragging_scrollbar = Some((is_kb, py - sb.thumb.y));
                                self.mark_dirty();
                            }
                            ScrollbarHit::TrackAbove => {
                                if is_kb {
                                    self.kb_scroll = self
                                        .kb_scroll
                                        .saturating_sub(self.renderer.kb_visible_rows.max(1));
                                } else {
                                    self.page_scroll = (self.page_scroll - 160.0).max(0.0);
                                }
                                self.mark_dirty();
                            }
                            ScrollbarHit::TrackBelow => {
                                if is_kb {
                                    let vis = self.renderer.kb_visible_rows.max(1);
                                    let max_s = self.config.keybinds.len().saturating_sub(vis);
                                    self.kb_scroll = (self.kb_scroll + vis).min(max_s);
                                } else {
                                    self.page_scroll = (self.page_scroll + 160.0)
                                        .min(self.renderer.content_max_scroll);
                                }
                                self.mark_dirty();
                            }
                            ScrollbarHit::None => {}
                        }
                        continue;
                    }

                    if let Some(hit) = self.renderer.hit_test(px, py) {
                        self.hover_damage_only = None;
                        self.handle_click(hit, px);
                    } else {
                        self.capturing_row = None;
                        self.new_cmd_focused = false;
                        self.search_input.focused = false;
                        self.mark_dirty();
                    }
                }
                PointerEventKind::Release { button, .. } if button == BTN_LEFT => {
                    self.dragging_volume = false;
                    if self.dragging_scale_slider {
                        self.dragging_scale_slider = false;
                        self.save_and_apply();
                    }
                    if self.dragging_night_slider {
                        self.dragging_night_slider = false;
                        self.save_and_apply();
                    }
                    if self.dragging_accel_slider {
                        self.dragging_accel_slider = false;
                        self.save_and_apply();
                    }
                    if self.dragging_scrollbar.take().is_some() {
                        self.mark_dirty();
                    }
                }
                PointerEventKind::Axis { vertical, .. } => {
                    if self.confirm_discard {
                        continue;
                    }
                    let step = if vertical.discrete != 0 {
                        vertical.discrete
                    } else if vertical.absolute.abs() > 0.1 {
                        if vertical.absolute > 0.0 { 1 } else { -1 }
                    } else {
                        0
                    };
                    if step != 0 {
                        if self.open_dropdown.is_some() {
                            if self.renderer.dropdown_max_scroll > 0.5 {
                                let next = (self.dropdown_scroll + step as f32 * 36.0)
                                    .clamp(0.0, self.renderer.dropdown_max_scroll);
                                if (next - self.dropdown_scroll).abs() > 0.1 {
                                    self.dropdown_scroll = next;
                                    self.mark_dirty();
                                }
                            }
                        } else if ev.position.0 < SIDEBAR_W as f64 && self.renderer.sidebar_max_scroll > 0.5 {
                            let next = (self.sidebar_scroll + step as f32 * 36.0)
                                .clamp(0.0, self.renderer.sidebar_max_scroll);
                            if (next - self.sidebar_scroll).abs() > 0.1 {
                                self.sidebar_scroll = next;
                                self.mark_dirty();
                            }
                        } else if self.page == SettingsPage::Keybinds {
                            let total = self.config.keybinds.len();
                            let vis = self.renderer.kb_visible_rows.max(1);
                            let max_scroll = total.saturating_sub(vis);
                            self.kb_scroll = (self.kb_scroll as isize + (step * 2) as isize)
                                .clamp(0, max_scroll as isize)
                                as usize;
                            self.mark_dirty();
                        } else if self.renderer.content_max_scroll > 0.5 {
                            let next = (self.page_scroll + step as f32 * 44.0)
                                .clamp(0.0, self.renderer.content_max_scroll);
                            if (next - self.page_scroll).abs() > 0.1 {
                                self.page_scroll = next;
                                self.mark_dirty();
                            }
                        }
                    }
                }
                _ => {}
            }
        }
    }
}

impl ShmHandler for SettingsApp {
    fn shm_state(&mut self) -> &mut Shm {
        &mut self.shm
    }
}

delegate_compositor!(SettingsApp);
delegate_output!(SettingsApp);
delegate_shm!(SettingsApp);
delegate_seat!(SettingsApp);
delegate_keyboard!(SettingsApp);
delegate_pointer!(SettingsApp);
delegate_xdg_shell!(SettingsApp);
delegate_xdg_window!(SettingsApp);
delegate_registry!(SettingsApp);

impl ProvidesRegistryState for SettingsApp {
    fn registry(&mut self) -> &mut RegistryState {
        &mut self.registry_state
    }
    registry_handlers![OutputState, SeatState];
}

fn main() {
    vexel_ui::mem::tune_allocator();
    tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info")),
        )
        .init();

    vexel_i18n::init();

    let page_arg = parse_page_arg();
    if try_forward_to_running_instance(page_arg.as_deref()) {
        return;
    }
    let initial_page = parse_initial_page(page_arg.as_deref());
    let ctl_listener: Option<UnixListener> = bind_settings_socket();

    let conn = match Connection::connect_to_env() {
        Ok(c) => c,
        Err(e) => {
            error!("Failed to connect to Wayland display: {e}");
            std::process::exit(1);
        }
    };

    let (globals, mut event_queue) =
        registry_queue_init(&conn).expect("failed to init wayland registry");
    let qh = event_queue.handle();

    let compositor_state =
        CompositorState::bind(&globals, &qh).expect("wl_compositor not available");
    let xdg_shell = XdgShell::bind(&globals, &qh).expect("xdg_shell not available");
    let shm = Shm::bind(&globals, &qh).expect("wl_shm not available");
    let pool = SlotPool::new(1080 * 680 * 4 * 4, &shm).expect("failed to create shm pool");

    let surface = compositor_state.create_surface(&qh);
    let window = xdg_shell.create_window(surface, WindowDecorations::RequestServer, &qh);
    window.set_title(vexel_i18n::t("settings.window_title"));
    window.set_app_id("vexel-settings");
    window.set_min_size(Some((760, 500)));
    window.commit();

    let theme = ipc_get_theme().unwrap_or_else(fallback_theme);
    let (mut config, config_path, config_load_error) = load_active_config();
    let (initial_status_msg, initial_status_until) = if let Some(ref err) = config_load_error {
        (
            format!("vexel.kdl parse error (backup on save): {err}"),
            Some(Instant::now() + Duration::from_secs(12)),
        )
    } else {
        (String::new(), None)
    };
    // Sync active theme from compositor without clobbering unset/auto global ui_scale on multi-monitor setups!
    let initial_stats = ipc_get_stats();
    if let Some(ref stats) = initial_stats {
        config.theme = stats.active_theme.clone();
        if config.ui_scale.is_some() && config.output_scales.is_empty() {
            config.ui_scale = Some(stats.ui_scale);
        }
    }

    let text_engine = TextEngine::new();
    let needs_fonts_now = initial_page == SettingsPage::Fonts;
    let (ui_fonts, mono_fonts) = if needs_fonts_now {
        text_engine.list_installed_fonts()
    } else {
        (Vec::new(), Vec::new())
    };

    let (wallpaper_tx, wallpaper_rx) = mpsc::channel::<Option<String>>();
    let mut search_input = TextInput::new();
    search_input.focused = false;
    let mut new_cmd_input = TextInput::new();
    new_cmd_input.focused = false;

    let mut app = SettingsApp {
        registry_state: RegistryState::new(&globals),
        compositor_state,
        output_state: OutputState::new(&globals, &qh),
        seat_state: SeatState::new(&globals, &qh),
        shm,
        xdg_shell,

        window,
        pool,
        width: 960,
        height: 620,
        buf_scale: 1,
        configured: false,
        dirty: true,
        exit: false,

        theme,
        themes: bundled_theme_choices(),
        config,
        config_path,
        config_load_error,
        unsaved: false,
        page: initial_page,

        outputs: ipc_list_outputs(),
        selected_output: 0,
        stats: initial_stats,
        host: read_host_info(),
        audio_net: AudioNetStatus::default(),
        sys_worker: SysControlWorker::spawn(),
        net_state: NetPageState::default(),
        net_worker: NetworkWorker::spawn(),
        bt_state: BtPageState::default(),
        bt_worker: BluetoothWorker::spawn(),
        audio_state: AudioPageState::default(),
        audio_worker: AudioWorker::spawn(),
        power_state: PowerPageState::default(),
        power_worker: PowerWorker::spawn(),
        time_state: TimePageState::default(),
        time_worker: TimeWorker::spawn(),
        tools_state: ToolsPageState::default(),
        tools_worker: ToolsWorker::spawn(),

        fonts_loaded: needs_fonts_now,
        ui_fonts,
        mono_fonts,
        ui_font_page: 0,
        mono_font_page: 0,

        kb_scroll: 0,
        capturing_row: None,
        new_mods: VexelMods::default(),
        new_key: String::new(),
        new_action_kind: NewActionKind::Spawn,
        new_cmd_input,
        new_cmd_focused: false,

        search_input,
        open_dropdown: None,
        dropdown_filter: TextInput::new(),
        dropdown_scroll: 0.0,
        page_scroll: 0.0,
        sidebar_scroll: 0.0,
        confirm_discard: false,
        dragging_scrollbar: None,
        wallpaper_tx,
        wallpaper_rx,
        wallpaper_picking: false,

        hovered: None,
        hover_damage_only: None,
        dragging_volume: false,
        dragging_scale_slider: false,
        dragging_night_slider: false,
        dragging_accel_slider: false,
        status_msg: initial_status_msg,
        status_until: initial_status_until,
        last_poll: Instant::now(),
        appearance: vexel_ui::AppearanceWatcher::new(),
        frame_pending: false,
        last_commit: Instant::now() - Duration::from_secs(1),

        text_engine,
        renderer: SettingsRenderer::new(),
        canvas: None,

        pointer: None,
        keyboard: None,
        modifiers: Modifiers::default(),
        key_repeater: KeyRepeater::desktop_default(),
    };

    // Pre-warm async hardware probes off-thread so Network/Bluetooth/Printers open without a flash
    app.net_state.loading = true;
    app.net_worker.refresh(false);
    app.bt_state.loading = true;
    app.bt_worker.refresh();
    app.tools_state.printers_loading = true;
    app.tools_worker.refresh_printers(false);

    if app.page == SettingsPage::Audio {
        app.audio_state.loading = true;
        app.audio_worker.refresh();
    } else if app.page == SettingsPage::Power {
        app.power_state.loading = true;
        app.power_worker.refresh();
    } else if app.page == SettingsPage::DateTime {
        app.time_state.loading = true;
        app.time_worker.refresh(true);
    } else if app.page == SettingsPage::Apps {
        app.tools_worker.refresh_apps();
    } else if app.page == SettingsPage::Disks {
        app.tools_state.disks_loading = true;
        app.tools_worker.refresh_disks();
    }

    info!("vexel-settings started (page={:?})", app.page);

    while !app.exit {
        if let Err(e) = event_queue.dispatch_pending(&mut app) {
            error!("Wayland dispatch error: {e}");
            break;
        }
        if app.exit {
            break;
        }

        if let Some((_, sym, utf8)) = app.key_repeater.poll() {
            if matches!(sym, Keysym::Up | Keysym::Down)
                && !app.new_cmd_focused
                && app.open_dropdown.is_none()
                && app.net_state.focused_field.is_none()
                && app.time_state.focused_field.is_none()
                && !app.tools_state.autostart_focused
            {
                let delta = if sym == Keysym::Down { 1 } else { -1 };
                app.step_sidebar_page(delta, false);
            } else {
                let key = keysym_to_input_key(sym, utf8.as_deref());
                if app.search_input.focused {
                    if matches!(
                        app.search_input.handle_key(
                            key,
                            utf8.as_deref(),
                            app.modifiers.ctrl,
                            app.modifiers.shift,
                            app.modifiers.alt,
                        ),
                        TextInputEvent::Changed | TextInputEvent::Moved
                    ) {
                        app.sidebar_scroll = 0.0;
                        app.mark_dirty();
                    }
                } else if app.new_cmd_focused
                    && matches!(
                        app.new_cmd_input.handle_key(
                            key,
                            utf8.as_deref(),
                            app.modifiers.ctrl,
                            app.modifiers.shift,
                            app.modifiers.alt,
                        ),
                        TextInputEvent::Changed | TextInputEvent::Moved
                    )
                {
                    app.mark_dirty();
                }
            }
        }

        if let Ok(picked) = app.wallpaper_rx.try_recv() {
            app.wallpaper_picking = false;
            if let Some(path) = picked {
                app.config.wallpaper = Some(path.clone());
                app.save_and_apply();
                app.set_status(vexel_i18n::tf(
                    "settings.status.wallpaper_set",
                    &[("path", &path)],
                ));
            } else {
                app.set_status(vexel_i18n::t("settings.status.wallpaper_none"));
            }
        }

        if let Some(ref listener) = ctl_listener {
            while let Ok((mut stream, _)) = listener.accept() {
                let _ = stream.set_read_timeout(Some(Duration::from_millis(100)));
                let mut line = String::new();
                let mut reader = BufReader::new(&stream);
                if reader.read_line(&mut line).is_ok() {
                    let trimmed = line.trim();
                    if let Some(page_name) = trimmed.strip_prefix("page ") {
                        let target = SettingsPage::from_arg(page_name);
                        app.handle_click(SettingsHit::Nav(target), 0.0);
                    }
                    let _ = stream.write_all(b"ok\n");
                }
            }
        }

        if let Some(an) = app.sys_worker.poll_latest() {
            app.audio_net = an;
            app.mark_dirty();
        }
        while let Some(ev) = app.net_worker.poll_event() {
            match ev {
                NetEvent::Snapshot(snap, msg) => {
                    app.audio_net.wifi_enabled = snap.wifi_enabled;
                    app.net_state.snapshot = snap;
                    app.net_state.loading = false;
                    app.net_state.loaded_once = true;
                    if let Some(m) = msg {
                        app.set_status(m);
                    }
                    app.mark_dirty();
                }
                NetEvent::ConnectionIp4 {
                    uuid,
                    method,
                    addr,
                    gateway,
                    dns,
                } => {
                    if app.net_state.edit_uuid.as_deref() == Some(uuid.as_str()) {
                        app.net_state.edit_manual = method.eq_ignore_ascii_case("manual");
                        app.net_state.edit_addr = addr;
                        app.net_state.edit_gateway = gateway;
                        app.net_state.edit_dns = dns;
                        app.mark_dirty();
                    }
                }
                NetEvent::Error(err) => {
                    app.net_state.loading = false;
                    app.net_state.loaded_once = true;
                    app.set_status(err);
                }
            }
        }
        while let Some(ev) = app.bt_worker.poll_event() {
            match ev {
                BtEvent::Snapshot(snap, msg) => {
                    app.bt_state.snapshot = snap;
                    app.bt_state.loading = false;
                    app.bt_state.loaded_once = true;
                    if let Some(m) = msg {
                        app.set_status(m);
                    }
                    app.mark_dirty();
                }
                BtEvent::Error(err) => {
                    app.bt_state.loading = false;
                    app.bt_state.loaded_once = true;
                    app.set_status(err);
                }
            }
        }
        if let Some(snap) = app.audio_worker.poll_snapshot() {
            if let Some(sink) = snap.default_sink() {
                app.audio_net.volume_pct = sink.volume_pct;
                app.audio_net.muted = sink.muted;
            }
            app.audio_state.snapshot = snap;
            app.audio_state.loading = false;
            app.mark_dirty();
        }
        while let Some(ev) = app.power_worker.poll_event() {
            match ev {
                PowerEvent::Snapshot(snap, msg) => {
                    app.power_state.snapshot = snap;
                    app.power_state.loading = false;
                    if let Some(m) = msg {
                        app.set_status(m);
                    }
                    app.mark_dirty();
                }
                PowerEvent::Error(err) => {
                    app.power_state.loading = false;
                    app.set_status(err);
                }
            }
        }
        while let Some(ev) = app.time_worker.poll_event() {
            match ev {
                TimeEvent::Snapshot(snap, msg) => {
                    if app.time_state.manual_input.is_empty() && snap.local_time_str.len() >= 16 {
                        app.time_state.manual_input = snap.local_time_str[..16].to_string();
                    }
                    if !app.time_state.ntp_input_synced && !snap.custom_ntp_servers.is_empty() {
                        app.time_state.ntp_server_input = snap.custom_ntp_servers.clone();
                        app.time_state.ntp_input_synced = true;
                    }
                    app.time_state.snapshot = snap;
                    app.time_state.loading = false;
                    if let Some(m) = msg {
                        app.set_status(m);
                    }
                    app.mark_dirty();
                }
                TimeEvent::Error(err) => {
                    app.time_state.loading = false;
                    app.set_status(err);
                }
            }
        }
        while let Some(ev) = app.tools_worker.poll_event() {
            match ev {
                ToolsEvent::DefaultApps(slots, msg) => {
                    app.tools_state.default_apps = slots;
                    if let Some(m) = msg {
                        app.set_status(m);
                    }
                    app.mark_dirty();
                }
                ToolsEvent::Printers(snap, msg) => {
                    app.tools_state.printers = snap;
                    app.tools_state.printers_loading = false;
                    app.tools_state.printers_loaded_once = true;
                    if let Some(m) = msg {
                        app.set_status(m);
                    }
                    app.mark_dirty();
                }
                ToolsEvent::Disks(snap, msg) => {
                    app.tools_state.disks = snap;
                    app.tools_state.disks_loading = false;
                    if let Some(m) = msg {
                        app.set_status(m);
                    }
                    app.mark_dirty();
                }
                ToolsEvent::Error(err) => {
                    app.tools_state.printers_loading = false;
                    app.tools_state.printers_loaded_once = true;
                    app.tools_state.disks_loading = false;
                    app.set_status(err);
                }
            }
        }

        if app.last_poll.elapsed() >= Duration::from_millis(10_000) {
            app.last_poll = Instant::now();
            if let Some(stats) = ipc_get_stats() {
                let changed = app.stats.as_ref().is_none_or(|prev| {
                    prev.window_count != stats.window_count
                        || (prev.wm_pss_kib / 1024) != (stats.wm_pss_kib / 1024)
                        || (prev.ui_scale - stats.ui_scale).abs() > 0.01
                        || prev.active_theme != stats.active_theme
                });
                app.stats = Some(stats);
                if changed {
                    app.mark_dirty();
                }
            }
        }

        // Theme / locale: only re-query when the WM rewrote its appearance stamp.
        if app.appearance.changed() {
            if let Some(t) = ipc_get_theme() {
                if t.meta.id != app.theme.meta.id
                    || t.typography.ui_font != app.theme.typography.ui_font
                    || t.typography.mono_font != app.theme.typography.mono_font
                    || (t.typography.ui_scale - app.theme.typography.ui_scale).abs() > 0.01
                {
                    if !app.unsaved && app.config.output_scales.is_empty() {
                        app.config.ui_scale = Some(t.typography.ui_scale);
                    }
                    app.theme = t;
                    app.mark_dirty();
                }
            }
            if let Some(locale_info) = query_wm_locale() {
                if locale_info.active != vexel_i18n::current_locale() {
                    vexel_i18n::set_locale(&locale_info.active);
                    app.window.set_title(vexel_i18n::t("settings.window_title"));
                    app.mark_dirty();
                }
            }
        }

        if let Some(until) = app.status_until {
            if Instant::now() >= until {
                app.status_until = None;
                app.status_msg.clear();
                app.mark_dirty();
            }
        }

        let can_present =
            !app.frame_pending || app.last_commit.elapsed() >= Duration::from_millis(33);
        if app.dirty && app.configured && can_present {
            app.render(&qh);
        }

        let _ = conn.flush();
        if app.exit {
            break;
        }

        if let Some(guard) = event_queue.prepare_read() {
            let mut pfds = [
                libc::pollfd {
                    fd: guard.connection_fd().as_raw_fd(),
                    events: libc::POLLIN,
                    revents: 0,
                },
                libc::pollfd {
                    fd: ctl_listener.as_ref().map(|l| l.as_raw_fd()).unwrap_or(-1),
                    events: libc::POLLIN,
                    revents: 0,
                },
            ];
            let nfds = if ctl_listener.is_some() { 2 } else { 1 };
            let base_ms = if app.dirty && app.frame_pending { 8 } else { 300 };
            let poll_ms = app.key_repeater.poll_timeout_ms(base_ms);
            let ret = unsafe { libc::poll(pfds.as_mut_ptr(), nfds, poll_ms) };
            if ret > 0 {
                if (pfds[0].revents & (libc::POLLHUP | libc::POLLERR | libc::POLLNVAL)) != 0 {
                    drop(guard);
                    break;
                }
                if (pfds[0].revents & libc::POLLIN) != 0 {
                    if guard.read().is_err() {
                        break;
                    }
                } else {
                    drop(guard);
                }
            } else {
                drop(guard);
            }
        }
    }
    if ctl_listener.is_some() {
        let _ = std::fs::remove_file(settings_socket_path());
    }
}

fn union_damage_rects(
    a: Option<(i32, i32, i32, i32)>,
    b: Option<(i32, i32, i32, i32)>,
) -> Option<(i32, i32, i32, i32)> {
    match (a, b) {
        (None, x) | (x, None) => x,
        (Some((ax, ay, aw, ah)), Some((bx, by, bw, bh))) => {
            let x0 = ax.min(bx);
            let y0 = ay.min(by);
            let x1 = (ax + aw).max(bx + bw);
            let y1 = (ay + ah).max(by + bh);
            Some((x0, y0, (x1 - x0).max(1), (y1 - y0).max(1)))
        }
    }
}

fn keysym_to_input_key(sym: Keysym, utf8: Option<&str>) -> InputKey {
    match sym {
        Keysym::Left => InputKey::Left,
        Keysym::Right => InputKey::Right,
        Keysym::Home => InputKey::Home,
        Keysym::End => InputKey::End,
        Keysym::BackSpace => InputKey::BackSpace,
        Keysym::Delete => InputKey::Delete,
        Keysym::Return | Keysym::KP_Enter => InputKey::Return,
        Keysym::Escape => InputKey::Escape,
        Keysym::Tab | Keysym::ISO_Left_Tab => InputKey::Tab,
        _ => {
            if let Some(ch) = utf8.and_then(|s| s.chars().next()) {
                if !ch.is_control() {
                    return InputKey::Char(ch);
                }
            }
            let raw = sym.raw();
            if (0x20..=0x7e).contains(&raw) {
                InputKey::Char(raw as u8 as char)
            } else {
                InputKey::Other
            }
        }
    }
}

fn pick_wallpaper_dialog(title: &str, filter_label: &str) -> Option<String> {
    let z_title = format!("--title={title}");
    let z_filter = format!("--file-filter={filter_label} | *.png *.jpg *.jpeg *.webp *.bmp");
    if let Ok(out) = std::process::Command::new("zenity")
        .args(["--file-selection", &z_title, &z_filter])
        .output()
    {
        if out.status.success() {
            let p = String::from_utf8_lossy(&out.stdout).trim().to_string();
            if !p.is_empty() {
                return Some(p);
            }
        }
        return None;
    }
    let k_filter = format!("*.png *.jpg *.jpeg *.webp *.bmp | {filter_label}");
    if let Ok(out) = std::process::Command::new("kdialog")
        .args(["--getopenfilename", ".", &k_filter])
        .output()
    {
        if out.status.success() {
            let p = String::from_utf8_lossy(&out.stdout).trim().to_string();
            if !p.is_empty() {
                return Some(p);
            }
        }
    }
    None
}
