mod backend;
mod ui;

use std::os::fd::AsRawFd;
use std::path::PathBuf;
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
    BindAction, Keybind, Modifiers as VexelMods, OutputInfo, SnapZone, SystemStats, Theme,
    VexelConfig, WindowRule,
};
use vexel_ui::{Canvas, KeyRepeater, TextEngine};
use wayland_client::{
    globals::registry_queue_init,
    protocol::{wl_keyboard, wl_output, wl_pointer, wl_seat, wl_shm, wl_surface},
    Connection, QueueHandle,
};

use crate::backend::{
    bundled_theme_choices, fallback_theme, ipc_get_stats, ipc_get_theme, ipc_list_outputs,
    ipc_reload, ipc_set_locale, ipc_set_output_scale, ipc_set_scale, ipc_set_theme, ipc_spawn,
    load_active_config, read_host_info, AudioNetStatus, HostInfo, SysControlWorker, ThemeChoice,
};
use crate::ui::{NewActionKind, SettingsHit, SettingsPage, SettingsRenderer, UiState};

const BTN_LEFT: u32 = 0x110;
const BUF_SCALE: u32 = 2;

fn parse_initial_page() -> SettingsPage {
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        let val = if arg == "--page" {
            args.next()
        } else {
            arg.strip_prefix("--page=").map(str::to_string)
        };
        if let Some(v) = val {
            return match v.to_ascii_lowercase().as_str() {
                "displays" | "display" | "monitors" => SettingsPage::Displays,
                "input" | "keyboard" | "mouse" => SettingsPage::Input,
                "desktop" | "windows" | "rules" => SettingsPage::Desktop,
                "keybinds" | "keys" | "shortcuts" => SettingsPage::Keybinds,
                "audio" | "network" | "sound" => SettingsPage::AudioNet,
                "system" | "about" | "language" | "locale" | "region" => SettingsPage::System,
                _ => SettingsPage::Appearance,
            };
        }
    }
    SettingsPage::Appearance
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
    configured: bool,
    dirty: bool,
    exit: bool,

    theme: Theme,
    themes: Vec<ThemeChoice>,
    config: VexelConfig,
    config_path: PathBuf,
    unsaved: bool,
    page: SettingsPage,

    outputs: Vec<OutputInfo>,
    selected_output: usize,
    stats: Option<SystemStats>,
    host: HostInfo,
    audio_net: AudioNetStatus,
    sys_worker: SysControlWorker,

    // Keybinds editor state
    kb_scroll: usize,
    capturing_row: Option<Option<usize>>,
    new_mods: VexelMods,
    new_key: String,
    new_action_kind: NewActionKind,
    new_cmd_input: String,
    new_cmd_focused: bool,

    hovered: Option<SettingsHit>,
    dragging_volume: bool,
    status_msg: String,
    status_until: Option<Instant>,
    last_poll: Instant,

    text_engine: TextEngine,
    renderer: SettingsRenderer,
    canvas: Option<Canvas>,

    pointer: Option<wl_pointer::WlPointer>,
    keyboard: Option<wl_keyboard::WlKeyboard>,
    modifiers: Modifiers,
    key_repeater: KeyRepeater<(u32, Keysym, Option<String>)>,
}

impl SettingsApp {
    fn set_status(&mut self, msg: impl Into<String>) {
        self.status_msg = msg.into();
        self.status_until = Some(Instant::now() + Duration::from_secs(4));
        self.dirty = true;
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
        self.dirty = true;
    }

    fn save_and_apply(&mut self) {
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

    fn handle_click(&mut self, hit: SettingsHit, px: f32) {
        self.capturing_row = None;
        if !matches!(hit, SettingsHit::FocusNewCmd) {
            self.new_cmd_focused = false;
        }

        match hit {
            SettingsHit::Nav(p) => {
                self.page = p;
                if p == SettingsPage::Displays {
                    self.refresh_wm_state();
                } else if p == SettingsPage::AudioNet {
                    self.sys_worker.refresh();
                }
                self.dirty = true;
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
            SettingsHit::RunThemeSync => {
                let is_nested = match std::env::var("VEXEL_SESSION_BACKEND").as_deref() {
                    Ok("drm") => false,
                    Ok("winit") => true,
                    _ => std::env::var_os("DISPLAY").is_some(),
                };
                match vexel_protocol::sync_theme_to_system(&self.theme, !is_nested) {
                    Ok(rep) => {
                        let host_lbl = if rep.host_applied {
                            vexel_i18n::t("settings.status.theme_sync_active")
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
            SettingsHit::SelectOutput(idx) => {
                if idx < self.outputs.len() {
                    self.selected_output = idx;
                    self.dirty = true;
                }
            }
            SettingsHit::SetOutputScale(pct) => {
                if let Some(out) = self.outputs.get(self.selected_output).cloned() {
                    if pct == 0 {
                        self.config.output_scales.remove(&out.name);
                        let global = self
                            .config
                            .ui_scale
                            .unwrap_or(self.theme.typography.ui_scale);
                        let _ = ipc_set_output_scale(&out.name, global);
                        self.unsaved = true;
                        self.refresh_wm_state();
                        self.set_status(vexel_i18n::tf(
                            "settings.status.output_auto",
                            &[("name", &out.name)],
                        ));
                    } else {
                        let sc = (pct as f32 / 100.0).clamp(0.5, 3.0);
                        self.config.output_scales.insert(out.name.clone(), sc);
                        self.unsaved = true;
                        match ipc_set_output_scale(&out.name, sc) {
                            Ok(()) => {
                                self.refresh_wm_state();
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
                self.dirty = true;
            }
            SettingsHit::CycleNewActionKind => {
                self.new_action_kind = self.new_action_kind.next();
                self.dirty = true;
            }
            SettingsHit::FocusNewCmd => {
                self.new_cmd_focused = true;
                self.dirty = true;
            }
            SettingsHit::AddKeybind => {
                if self.new_key.is_empty() {
                    self.set_status(vexel_i18n::t("settings.status.capture_first"));
                    return;
                }
                let action = match self.new_action_kind {
                    NewActionKind::Spawn => {
                        let cmd = self.new_cmd_input.trim();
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
                self.config.keybinds.push(kb);
                self.new_key.clear();
                self.new_mods = VexelMods::default();
                self.new_cmd_input.clear();
                self.unsaved = true;
                self.set_status(vexel_i18n::tf(
                    "settings.status.keybind_added",
                    &[("combo", &lbl)],
                ));
            }
            SettingsHit::RecaptureRow(idx) => {
                if idx < self.config.keybinds.len() {
                    self.capturing_row = Some(Some(idx));
                    self.dirty = true;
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
                    self.sys_worker.set_volume(pct);
                    self.dirty = true;
                }
            }
            SettingsHit::ToggleMute => {
                self.audio_net.muted = !self.audio_net.muted;
                self.sys_worker.toggle_mute();
                self.dirty = true;
            }
            SettingsHit::ToggleWifi => {
                self.audio_net.wifi_enabled = !self.audio_net.wifi_enabled;
                self.sys_worker.toggle_wifi();
                self.dirty = true;
            }
            SettingsHit::RefreshAudioNet => {
                self.sys_worker.refresh();
                self.set_status(vexel_i18n::t("settings.status.audio_net_refreshed"));
            }
            SettingsHit::OpenTaskMgr => {
                ipc_spawn("vexel-taskmgr");
            }
            SettingsHit::PickWallpaper => {
                if let Some(path) = pick_wallpaper_dialog() {
                    self.config.wallpaper = Some(path.clone());
                    self.save_and_apply();
                    self.set_status(vexel_i18n::tf(
                        "settings.status.wallpaper_set",
                        &[("path", &path)],
                    ));
                } else {
                    self.set_status(vexel_i18n::t("settings.status.wallpaper_none"));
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

    fn render(&mut self) {
        if !self.configured || self.width < 16 || self.height < 16 {
            return;
        }

        let phys_w = self.width * BUF_SCALE;
        let phys_h = self.height * BUF_SCALE;

        let new_combo = self.new_combo_display();

        let need_new = self
            .canvas
            .as_ref()
            .map(|c| c.width() != phys_w || c.height() != phys_h)
            .unwrap_or(true);
        if need_new {
            self.canvas = Canvas::new(phys_w, phys_h);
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
            kb_scroll: self.kb_scroll,
            capturing_row: self.capturing_row,
            new_combo_label: &new_combo,
            new_action_kind: self.new_action_kind,
            new_cmd_input: &self.new_cmd_input,
            new_cmd_focused: self.new_cmd_focused,
            hovered: self.hovered.as_ref(),
            status_msg: status_now,
        };

        self.renderer
            .render(canvas, &mut self.text_engine, BUF_SCALE as f32, &ui_state);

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
        surf.set_buffer_scale(BUF_SCALE as i32);
        let _ = buffer.attach_to(surf);
        surf.damage_buffer(0, 0, phys_w as i32, phys_h as i32);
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
        _: i32,
    ) {
        self.dirty = true;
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
        self.exit = true;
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
        self.dirty = true;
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

        // 1. Live shortcut capture mode
        if let Some(target) = self.capturing_row {
            if sym == Keysym::Escape
                && !self.modifiers.ctrl
                && !self.modifiers.alt
                && !self.modifiers.logo
                && !self.modifiers.shift
            {
                self.capturing_row = None;
                self.dirty = true;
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
                        if let Some(kb) = self.config.keybinds.get_mut(row_idx) {
                            kb.mods = mods;
                            kb.key = key_name;
                            let lbl = kb.combo_string();
                            self.unsaved = true;
                            self.set_status(format!("Kürzel geändert auf '{lbl}'"));
                        }
                    }
                }
                self.capturing_row = None;
                self.dirty = true;
            }
            return;
        }

        // Global Save / Quit shortcuts
        if self.modifiers.ctrl && (sym == Keysym::s || sym == Keysym::S) {
            self.save_and_apply();
            return;
        }
        if self.modifiers.ctrl && (sym == Keysym::q || sym == Keysym::Q) {
            self.exit = true;
            return;
        }

        // 2. Command input text box
        if self.new_cmd_focused {
            match sym {
                Keysym::Escape => {
                    self.new_cmd_focused = false;
                    self.dirty = true;
                }
                Keysym::BackSpace => {
                    if self.new_cmd_input.pop().is_some() {
                        self.dirty = true;
                    }
                    self.key_repeater.on_press((event.raw_code, sym, None));
                }
                Keysym::Return | Keysym::KP_Enter => {
                    self.new_cmd_focused = false;
                    self.key_repeater.clear();
                    self.handle_click(SettingsHit::AddKeybind, 0.0);
                }
                _ => {
                    if let Some(txt) = event.utf8.as_deref() {
                        let clean: String = txt.chars().filter(|c| !c.is_control()).collect();
                        if !clean.is_empty() {
                            self.new_cmd_input.push_str(&clean);
                            self.dirty = true;
                            self.key_repeater.on_press((event.raw_code, sym, Some(clean)));
                        }
                    }
                }
            }
            return;
        }

        // 3. Page shortcuts 1..5 & Escape
        match sym {
            Keysym::Escape => self.exit = true,
            Keysym::_1 => {
                self.page = SettingsPage::Appearance;
                self.dirty = true;
            }
            Keysym::_2 => {
                self.page = SettingsPage::Displays;
                self.refresh_wm_state();
            }
            Keysym::_3 => {
                self.page = SettingsPage::Keybinds;
                self.dirty = true;
            }
            Keysym::_4 => {
                self.page = SettingsPage::AudioNet;
                self.sys_worker.refresh();
                self.dirty = true;
            }
            Keysym::_5 => {
                self.page = SettingsPage::System;
                self.dirty = true;
            }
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
        for ev in events {
            let px = (ev.position.0 * BUF_SCALE as f64) as f32;
            let py = (ev.position.1 * BUF_SCALE as f64) as f32;

            match ev.kind {
                PointerEventKind::Enter { .. } | PointerEventKind::Motion { .. } => {
                    if self.dragging_volume {
                        if let Some(pct) = self.renderer.volume_from_px(px) {
                            if pct != self.audio_net.volume_pct {
                                self.audio_net.volume_pct = pct;
                                self.sys_worker.set_volume(pct);
                                self.dirty = true;
                            }
                        }
                        continue;
                    }
                    let hit = self.renderer.hit_test(px, py);
                    if hit != self.hovered {
                        self.hovered = hit;
                        self.dirty = true;
                    }
                }
                PointerEventKind::Leave { .. } => {
                    self.dragging_volume = false;
                    if self.hovered.is_some() {
                        self.hovered = None;
                        self.dirty = true;
                    }
                }
                PointerEventKind::Press { button, .. } if button == BTN_LEFT => {
                    if let Some(hit) = self.renderer.hit_test(px, py) {
                        self.handle_click(hit, px);
                    } else {
                        self.capturing_row = None;
                        self.new_cmd_focused = false;
                        self.dirty = true;
                    }
                }
                PointerEventKind::Release { button, .. } if button == BTN_LEFT => {
                    self.dragging_volume = false;
                }
                PointerEventKind::Axis { vertical, .. } if self.page == SettingsPage::Keybinds => {
                    let delta = if vertical.discrete != 0 {
                        vertical.discrete * 2
                    } else if vertical.absolute.abs() > 0.1 {
                        if vertical.absolute > 0.0 { 2 } else { -2 }
                    } else {
                        0
                    };
                    if delta != 0 {
                        let total = self.config.keybinds.len();
                        let vis = self.renderer.kb_visible_rows.max(1);
                        let max_scroll = total.saturating_sub(vis);
                        self.kb_scroll = (self.kb_scroll as isize + delta as isize)
                            .clamp(0, max_scroll as isize)
                            as usize;
                        self.dirty = true;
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
    tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info")),
        )
        .init();

    vexel_i18n::init();

    let initial_page = parse_initial_page();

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
    let (mut config, config_path) = load_active_config();
    // Sync config theme/scale with active compositor if running
    if let Some(stats) = ipc_get_stats() {
        config.theme = stats.active_theme;
        config.ui_scale = Some(stats.ui_scale);
    }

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
        configured: false,
        dirty: true,
        exit: false,

        theme,
        themes: bundled_theme_choices(),
        config,
        config_path,
        unsaved: false,
        page: initial_page,

        outputs: ipc_list_outputs(),
        selected_output: 0,
        stats: ipc_get_stats(),
        host: read_host_info(),
        audio_net: AudioNetStatus::default(),
        sys_worker: SysControlWorker::spawn(),

        kb_scroll: 0,
        capturing_row: None,
        new_mods: VexelMods::default(),
        new_key: String::new(),
        new_action_kind: NewActionKind::Spawn,
        new_cmd_input: String::new(),
        new_cmd_focused: false,

        hovered: None,
        dragging_volume: false,
        status_msg: String::new(),
        status_until: None,
        last_poll: Instant::now(),

        text_engine: TextEngine::new(),
        renderer: SettingsRenderer::new(),
        canvas: None,

        pointer: None,
        keyboard: None,
        modifiers: Modifiers::default(),
        key_repeater: KeyRepeater::desktop_default(),
    };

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
            if app.new_cmd_focused {
                if sym == Keysym::BackSpace {
                    if app.new_cmd_input.pop().is_some() {
                        app.dirty = true;
                    }
                } else if let Some(txt) = utf8 {
                    app.new_cmd_input.push_str(&txt);
                    app.dirty = true;
                }
            }
        }

        if let Some(an) = app.sys_worker.poll_latest() {
            app.audio_net = an;
            app.dirty = true;
        }

        if app.last_poll.elapsed() >= Duration::from_millis(1500) {
            app.last_poll = Instant::now();
            if let Some(stats) = ipc_get_stats() {
                app.stats = Some(stats);
                app.dirty = true;
            }
            if let Some(t) = ipc_get_theme() {
                if t.meta.id != app.theme.meta.id
                    || (t.typography.ui_scale - app.theme.typography.ui_scale).abs() > 0.01
                {
                    app.theme = t;
                    app.dirty = true;
                }
            }
        }

        if let Some(until) = app.status_until {
            if Instant::now() >= until {
                app.status_until = None;
                app.status_msg.clear();
                app.dirty = true;
            }
        }

        if app.dirty && app.configured {
            app.render();
        }

        let _ = conn.flush();
        if app.exit {
            break;
        }

        if let Some(guard) = event_queue.prepare_read() {
            let mut pfd = libc::pollfd {
                fd: guard.connection_fd().as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            };
            let poll_ms = app.key_repeater.poll_timeout_ms(120);
            let ret = unsafe { libc::poll(&mut pfd, 1, poll_ms) };
            if ret > 0 && (pfd.revents & libc::POLLIN) != 0 {
                let _ = guard.read();
            } else {
                drop(guard);
            }
        }
    }
}

fn pick_wallpaper_dialog() -> Option<String> {
    if let Ok(out) = std::process::Command::new("zenity")
        .args([
            "--file-selection",
            "--title=VEXEL Wallpaper wählen",
            "--file-filter=Bilder | *.png *.jpg *.jpeg *.webp *.bmp",
        ])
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
    if let Ok(out) = std::process::Command::new("kdialog")
        .args([
            "--getopenfilename",
            ".",
            "*.png *.jpg *.jpeg *.webp *.bmp | Bilder",
        ])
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
