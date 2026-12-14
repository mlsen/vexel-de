mod apps;
mod calc;
mod calendar;
mod emoji;
mod ipc_client;
mod notifications;
mod osd;
mod overlay;
mod popup_menu;
mod quick_settings;
mod sys_events;
mod system;
mod taskbar;
mod time;
mod tray;
mod wake;

use std::collections::HashMap;
use std::env;
use std::fs;
use std::io::{BufRead, BufReader, ErrorKind};
use std::os::fd::AsRawFd;
use std::os::unix::net::UnixListener;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use smithay_client_toolkit::{
    compositor::{CompositorHandler, CompositorState, Region},
    delegate_compositor, delegate_keyboard, delegate_layer, delegate_output, delegate_pointer,
    delegate_registry, delegate_seat, delegate_shm,
    output::{OutputHandler, OutputState},
    registry::{ProvidesRegistryState, RegistryState},
    registry_handlers,
    seat::{
        keyboard::{KeyEvent, KeyboardHandler, Keysym, Modifiers},
        pointer::{AxisScroll, PointerEvent, PointerEventKind, PointerHandler},
        Capability, SeatHandler, SeatState,
    },
    shell::{
        wlr_layer::{
            Anchor, KeyboardInteractivity, Layer, LayerShell, LayerShellHandler, LayerSurface,
            LayerSurfaceConfigure,
        },
        WaylandSurface,
    },
    shm::{slot::SlotPool, Shm, ShmHandler},
};
use tracing::{error, info, warn};
use tracing_subscriber::EnvFilter;
use vexel_protocol::ipc::default_shell_socket_path;
use vexel_protocol::{Appearance, TaskbarConfig, Theme, VexelConfig, WindowInfo};
use vexel_ui::{Canvas, Color, IconLoader, KeyRepeater, TextEngine};
use wayland_client::{
    globals::registry_queue_init,
    protocol::{wl_keyboard, wl_output, wl_pointer, wl_seat, wl_shm, wl_surface},
    Connection, QueueHandle,
};

use crate::apps::{find_app_for_id, scan_desktop_apps, DesktopApp};
use crate::calendar::{CalendarHit, CalendarState, CAL_HEIGHT, CAL_WIDTH};
use crate::notifications::{
    start_notification_daemon, NotificationDaemonHandle, NotificationEvent, NotificationStore,
    ToastHit, Urgency,
};
use crate::osd::{render_osd, OsdKind, OSD_HEIGHT, OSD_WIDTH};
use crate::overlay::{execute_action, OverlayKind, OverlayState};
use crate::popup_menu::{render_tooltip, PopupMenuAction, PopupMenuEntry, PopupMenuState};
use crate::quick_settings::{
    quick_settings_height, QuickSettingsHit, QuickSettingsState, QuickSettingsView, QS_WIDTH,
};
use crate::system::{NetKind, SystemStatus, SystemWorker};
use crate::taskbar::{PinnedAppEntry, TaskbarDragVisual, TaskbarHit, TaskbarState};
use crate::time::local_clock_strings;
use crate::tray::{TrayItem, TrayMenuEntry, TrayWorker};

const BTN_LEFT: u32 = 0x110;
const BTN_RIGHT: u32 = 0x111;
const BTN_MIDDLE: u32 = 0x112;

struct OutputTaskbar {
    wl_output: wl_output::WlOutput,
    output_name: String,
    layer: LayerSurface,
    pool: SlotPool,
    width: u32,
    height: u32,
    buf_scale: u32,
    configured: bool,
    dirty: bool,
    frame_pending_since: Option<Instant>,
    canvas: Option<Canvas>,
    taskbar: TaskbarState,
}

struct ActiveOverlay {
    layer: LayerSurface,
    target_output: Option<wl_output::WlOutput>,
    pool: SlotPool,
    width: u32,
    height: u32,
    buf_scale: u32,
    configured: bool,
    dirty: bool,
    frame_pending_since: Option<Instant>,
    canvas: Option<Canvas>,
    state: OverlayState,
}

enum TaskbarDrag {
    Task {
        bar_idx: usize,
        win_id: u64,
        start_x: f64,
        active: bool,
    },
    Pinned {
        bar_idx: usize,
        idx: usize,
        start_x: f64,
        active: bool,
    },
}

struct StartMenuDrag {
    item_idx: usize,
    name: String,
    exec: String,
    start_pos: (f64, f64),
    active: bool,
    drop_target: Option<(usize, usize)>,
}

const DRAG_THRESHOLD_PX: f64 = 6.0;

struct ActiveQuickSettings {
    layer: LayerSurface,
    pool: SlotPool,
    width: u32,
    height: u32,
    buf_scale: u32,
    configured: bool,
    dirty: bool,
    frame_pending_since: Option<Instant>,
    canvas: Option<Canvas>,
    state: QuickSettingsState,
}

struct ActiveCalendar {
    layer: LayerSurface,
    pool: SlotPool,
    width: u32,
    height: u32,
    buf_scale: u32,
    configured: bool,
    dirty: bool,
    canvas: Option<Canvas>,
    state: CalendarState,
}

struct ActiveToastStack {
    layer: LayerSurface,
    pool: SlotPool,
    width: u32,
    height: u32,
    buf_scale: u32,
    configured: bool,
    dirty: bool,
    canvas: Option<Canvas>,
}

struct ActivePopupMenu {
    layer: LayerSurface,
    pool: SlotPool,
    width: u32,
    height: u32,
    buf_scale: u32,
    configured: bool,
    dirty: bool,
    canvas: Option<Canvas>,
    state: PopupMenuState,
}

struct ActiveTooltip {
    layer: LayerSurface,
    pool: SlotPool,
    width: u32,
    height: u32,
    buf_scale: u32,
    configured: bool,
    dirty: bool,
    canvas: Option<Canvas>,
    label: String,
}

struct ActiveOsd {
    layer: LayerSurface,
    pool: SlotPool,
    width: u32,
    height: u32,
    buf_scale: u32,
    configured: bool,
    dirty: bool,
    canvas: Option<Canvas>,
    kind: OsdKind,
    expires_at: Instant,
}

fn frame_ready(pending_since: Option<Instant>) -> bool {
    match pending_since {
        None => true,
        Some(since) => since.elapsed() >= Duration::from_millis(33),
    }
}

struct ShellApp {
    registry_state: RegistryState,
    compositor_state: CompositorState,
    layer_shell: LayerShell,
    seat_state: SeatState,
    output_state: OutputState,
    shm: Shm,

    /// One bottom taskbar per connected monitor (`per-monitor` window list!)
    bars: Vec<OutputTaskbar>,
    theme: Theme,
    all_windows: Vec<WindowInfo>,
    window_order: Vec<u64>,
    taskbar_drag: Option<TaskbarDrag>,
    start_menu_drag: Option<StartMenuDrag>,
    desktop_state: vexel_protocol::DesktopStateInfo,
    wm_pss_kib: u64,
    shell_pss_kib: u64,
    clock_time: String,
    clock_date: String,
    kb_layout_short: String,
    kb_layout_count: usize,
    taskbar_config: TaskbarConfig,
    night_light_enabled: bool,
    night_light_temp_k: u32,

    /// On-Demand Quick Launcher or Start Menu Overlay
    overlay: Option<ActiveOverlay>,
    /// On-Demand Quick Settings & Notification Center Flyout (bottom-right)
    quick_settings: Option<ActiveQuickSettings>,
    /// On-Demand Interactive Calendar Popup (anchored to Taskbar Clock)
    calendar: Option<ActiveCalendar>,
    /// Floating Desktop Notification Toasts (top-right, auto-created/destroyed on demand)
    toast_stack: Option<ActiveToastStack>,
    /// On-Demand Context Menu (SNI DBusMenu, Taskbar Right-Click, Desktop Right-Click)
    popup_menu: Option<ActivePopupMenu>,
    /// Lightweight Hover Tooltip Pill (Tray icons / Pinned apps)
    tooltip: Option<ActiveTooltip>,
    /// Floating Volume / Brightness Hardware OSD Pill (auto-hides after 1.6s)
    osd: Option<ActiveOsd>,
    notifications: NotificationStore,
    notify_daemon: NotificationDaemonHandle,
    system_status: SystemStatus,
    sys_worker: SystemWorker,
    tray_items: Vec<TrayItem>,
    tray_worker: TrayWorker,

    apps: Vec<DesktopApp>,
    pinned_execs: Vec<String>,
    pinned_apps: Vec<PinnedAppEntry>,
    icon_loader: IconLoader,

    pointer: Option<wl_pointer::WlPointer>,
    keyboard: Option<wl_keyboard::WlKeyboard>,
    modifiers: Modifiers,
    key_repeater: KeyRepeater<(u32, Keysym, Option<String>)>,
    scroll_accum: f64,
    exit: bool,

    text_engine: TextEngine,
    last_ipc_poll: Instant,
    last_theme_poll: Instant,
    last_stats_poll: Instant,
    last_toast_tick: Instant,
    /// Wall-clock minute (`time() / 60`) the taskbar clock was last rendered for.
    clock_minute: i64,
}

impl ShellApp {
    fn output_buf_scale(&self, target_output: Option<&wl_output::WlOutput>) -> u32 {
        if let Some(out) = target_output {
            if let Some(info) = self.output_state.info(out) {
                return info.scale_factor.clamp(1, 3) as u32;
            }
        }
        self.bars
            .first()
            .map(|b| b.buf_scale)
            .unwrap_or(1)
            .clamp(1, 3)
    }

    fn consume_scroll_steps(&mut self, vertical: AxisScroll) -> i32 {
        if vertical.discrete != 0 {
            self.scroll_accum = 0.0;
            return vertical.discrete;
        }
        if vertical.stop {
            self.scroll_accum = 0.0;
            return 0;
        }
        self.scroll_accum += vertical.absolute;
        const STEP_PX: f64 = 15.0;
        let steps = (self.scroll_accum / STEP_PX).trunc() as i32;
        if steps != 0 {
            self.scroll_accum -= (steps as f64) * STEP_PX;
        }
        steps
    }

    fn create_bar_for_output(&mut self, output: wl_output::WlOutput, qh: &QueueHandle<Self>) {
        if self.bars.iter().any(|b| b.wl_output == output) {
            return;
        }
        let info = self.output_state.info(&output);
        let output_name = info
            .as_ref()
            .and_then(|i| i.name.clone())
            .unwrap_or_default();
        let buf_scale = info
            .as_ref()
            .map(|i| i.scale_factor.clamp(1, 3) as u32)
            .unwrap_or(1);
        let is_primary = self.bars.is_empty();
        let bar_h = self.theme.geometry.taskbar_height.max(32);

        let surface = self.compositor_state.create_surface(qh);
        let layer = self.layer_shell.create_layer_surface(
            qh,
            surface,
            Layer::Top,
            Some("vexel-taskbar"),
            Some(&output),
        );
        layer.set_anchor(Anchor::BOTTOM | Anchor::LEFT | Anchor::RIGHT);
        layer.set_size(0, bar_h);
        layer.set_exclusive_zone(bar_h as i32);
        layer.set_keyboard_interactivity(KeyboardInteractivity::None);
        layer.commit();

        let init_pool_bytes = (1920 * bar_h * 4 * buf_scale * buf_scale * 2) as usize;
        let Ok(pool) = SlotPool::new(init_pool_bytes, &self.shm) else {
            warn!(output = %output_name, "failed to create taskbar wl_shm pool");
            return;
        };

        let mut tb = TaskbarState::new(
            self.theme.clone(),
            self.clock_time.clone(),
            self.clock_date.clone(),
            is_primary,
        );
        tb.wm_pss_kib = self.wm_pss_kib;
        tb.shell_pss_kib = self.shell_pss_kib;
        tb.kb_layout_short = self.kb_layout_short.clone();
        tb.kb_layout_count = self.kb_layout_count;
        tb.config = self.taskbar_config.clone();
        tb.volume_pct = self.system_status.volume_pct;
        tb.muted = self.system_status.muted;
        tb.net_online = self.system_status.net_kind != NetKind::Offline;
        tb.battery = self.system_status.battery.clone();
        tb.dnd = self.notifications.dnd;
        tb.notification_count = self.notifications.items.len();
        tb.quick_settings_open = self.quick_settings.is_some();
        tb.calendar_open = self.calendar.is_some();
        tb.tray_items = self.tray_items.clone();
        tb.pinned_apps = self.pinned_apps.clone();

        info!(output = %output_name, primary = is_primary, height = bar_h, scale = buf_scale, "created per-monitor taskbar");

        self.bars.push(OutputTaskbar {
            wl_output: output,
            output_name,
            layer,
            pool,
            width: 1280,
            height: bar_h,
            buf_scale,
            configured: false,
            dirty: true,
            frame_pending_since: None,
            canvas: None,
            taskbar: tb,
        });
        self.apply_window_filters();
    }

    fn apply_window_filters(&mut self) {
        let multi = self.bars.len() > 1;
        let active_desk = self.desktop_state.active;
        for bar in &mut self.bars {
            let filtered: Vec<WindowInfo> = self
                .all_windows
                .iter()
                .filter(|w| w.sticky || w.desktop == active_desk)
                .filter(|w| !multi || bar.output_name.is_empty() || w.output == bar.output_name)
                .cloned()
                .collect();
            if filtered != bar.taskbar.windows {
                bar.taskbar.windows = filtered;
                bar.dirty = true;
            }
            if bar.taskbar.desktop_state != self.desktop_state {
                bar.taskbar.desktop_state = self.desktop_state.clone();
                bar.dirty = true;
            }
        }
        self.refresh_window_icons();
    }

    fn reload_shell_config(&mut self) {
        let cfg = load_shell_config();
        self.pinned_execs = cfg.pinned_apps;
        if self.taskbar_config != cfg.taskbar {
            self.taskbar_config = cfg.taskbar.clone();
            for bar in &mut self.bars {
                bar.taskbar.config = cfg.taskbar.clone();
                bar.dirty = true;
            }
        }
        self.rebuild_pinned_entries();
    }

    fn rebuild_pinned_entries(&mut self) {
        let is_dark = self.theme.meta.appearance == Appearance::Dark;
        let text_col = Color::from_hex_or(&self.theme.colors.text_primary, Color::WHITE);
        let mut entries = Vec::with_capacity(self.pinned_execs.len());
        for exec in &self.pinned_execs {
            if let Some(app) = find_app_for_id(&self.apps, exec) {
                let icon = if !app.icon.is_empty() {
                    self.icon_loader.load(&app.icon, None, is_dark, false, 48, text_col)
                } else {
                    None
                };
                let fill_ratio_milli = icon
                    .as_ref()
                    .map(|p| (p.opaque_fill_ratio() * 1000.0).round().clamp(0.0, 1000.0) as u16)
                    .unwrap_or(0);
                entries.push(PinnedAppEntry {
                    config_key: exec.clone(),
                    name: app.name.clone(),
                    exec: app.exec.clone(),
                    badge: app.badge.clone(),
                    icon,
                    fill_ratio_milli,
                });
            } else {
                let icon = self.icon_loader.load(exec, None, is_dark, false, 48, text_col);
                let fill_ratio_milli = icon
                    .as_ref()
                    .map(|p| (p.opaque_fill_ratio() * 1000.0).round().clamp(0.0, 1000.0) as u16)
                    .unwrap_or(0);
                let badge: String = exec
                    .chars()
                    .filter(|c| c.is_ascii_alphanumeric())
                    .take(2)
                    .collect::<String>()
                    .to_ascii_uppercase();
                entries.push(PinnedAppEntry {
                    config_key: exec.clone(),
                    name: exec.clone(),
                    exec: exec.clone(),
                    badge: if badge.is_empty() { "AP".into() } else { badge },
                    icon,
                    fill_ratio_milli,
                });
            }
        }
        self.pinned_apps = entries.clone();
        for bar in &mut self.bars {
            bar.taskbar.pinned_apps = entries.clone();
            bar.dirty = true;
        }
    }

    fn refresh_window_icons(&mut self) {
        let is_dark = self.theme.meta.appearance == Appearance::Dark;
        let text_col = Color::from_hex_or(&self.theme.colors.text_primary, Color::WHITE);
        let mut map: HashMap<String, (vexel_ui::IconPixmap, u16)> = HashMap::new();
        for win in &self.all_windows {
            let key = win.app_id.to_ascii_lowercase();
            if key.is_empty() || map.contains_key(&key) {
                continue;
            }
            let icon_name = find_app_for_id(&self.apps, &win.app_id)
                .map(|a| a.icon.as_str())
                .filter(|s| !s.is_empty())
                .unwrap_or(&win.app_id);
            if let Some(pix) = self.icon_loader.load(icon_name, None, is_dark, false, 48, text_col) {
                let ratio = (pix.opaque_fill_ratio() * 1000.0).round().clamp(0.0, 1000.0) as u16;
                map.insert(key, (pix, ratio));
            }
        }
        for bar in &mut self.bars {
            if bar.taskbar.window_icons != map {
                bar.taskbar.window_icons = map.clone();
                bar.dirty = true;
            }
        }
    }

    fn save_pinned_execs(&mut self) {
        let mut cfg = load_shell_config();
        cfg.pinned_apps = self.pinned_execs.clone();
        if let Some(path) = user_config_path() {
            let _ = cfg.save_to_file(&path);
        }
        self.rebuild_pinned_entries();
    }

    fn open_desktop_context_menu(&mut self, x: i32, y: i32, qh: &QueueHandle<Self>) {
        let entries = vec![
            PopupMenuEntry::Item {
                label: vexel_i18n::t("shell.menu.open_terminal"),
                shortcut: Some("Sup+Ret".into()),
                enabled: true,
                checked: false,
                danger: false,
                action: PopupMenuAction::Spawn("vexel-term".into()),
            },
            PopupMenuEntry::Item {
                label: vexel_i18n::t("shell.menu.open_files"),
                shortcut: Some("Sup+E".into()),
                enabled: true,
                checked: false,
                danger: false,
                action: PopupMenuAction::Spawn("vexel-files".into()),
            },
            PopupMenuEntry::Item {
                label: vexel_i18n::t("shell.menu.open_editor"),
                shortcut: None,
                enabled: true,
                checked: false,
                danger: false,
                action: PopupMenuAction::Spawn("vexel-edit".into()),
            },
            PopupMenuEntry::Item {
                label: vexel_i18n::t("shell.menu.take_screenshot"),
                shortcut: Some("Print".into()),
                enabled: true,
                checked: false,
                danger: false,
                action: PopupMenuAction::Spawn("vexel-shot".into()),
            },
            PopupMenuEntry::Separator,
            PopupMenuEntry::Item {
                label: vexel_i18n::t("shell.menu.settings_themes"),
                shortcut: Some("Sup+I".into()),
                enabled: true,
                checked: false,
                danger: false,
                action: PopupMenuAction::Spawn("vexel-settings".into()),
            },
            PopupMenuEntry::Separator,
            PopupMenuEntry::Item {
                label: vexel_i18n::t("shell.menu.show_desktop"),
                shortcut: None,
                enabled: true,
                checked: false,
                danger: false,
                action: PopupMenuAction::ShowDesktop,
            },
            PopupMenuEntry::Item {
                label: vexel_i18n::t("shell.menu.reload_config"),
                shortcut: Some("Sup+Sh+R".into()),
                enabled: true,
                checked: false,
                danger: false,
                action: PopupMenuAction::Reload,
            },
            PopupMenuEntry::Separator,
            PopupMenuEntry::Item {
                label: vexel_i18n::t("shell.menu.lock_screen"),
                shortcut: Some("Sup+L".into()),
                enabled: true,
                checked: false,
                danger: false,
                action: PopupMenuAction::PowerAction("lock"),
            },
        ];
        let primary_out = self.bars.first().map(|b| b.wl_output.clone());
        self.open_popup_menu(entries, x, Some(y), primary_out.as_ref(), qh);
    }

    fn close_all_popups(&mut self) {
        self.close_overlay();
        self.close_quick_settings();
        self.close_calendar();
        self.close_popup_menu();
        self.hide_tooltip();
    }

    fn output_logical_size(&self, target_output: Option<&wl_output::WlOutput>) -> (i32, i32) {
        if let Some(out) = target_output {
            if let Some(info) = self.output_state.info(out) {
                if let Some((w, h)) = info.logical_size {
                    if w > 0 && h > 0 {
                        return (w, h);
                    }
                }
            }
            if let Some(bar) = self.bars.iter().find(|b| &b.wl_output == out) {
                if bar.width > 0 {
                    return (bar.width as i32, 900);
                }
            }
        }
        let bar_w = self.bars.first().map(|b| b.width as i32).unwrap_or(1280);
        let first_h = self
            .bars
            .first()
            .and_then(|b| self.output_state.info(&b.wl_output))
            .and_then(|i| i.logical_size)
            .map(|(_, h)| h)
            .filter(|&h| h > 0)
            .unwrap_or(900);
        (bar_w, first_h)
    }

    fn open_or_toggle_overlay(
        &mut self,
        kind: OverlayKind,
        target_output: Option<&wl_output::WlOutput>,
        qh: &QueueHandle<Self>,
    ) {
        if let Some(active) = &self.overlay {
            if active.state.kind == kind {
                self.close_overlay();
                return;
            }
        }
        self.close_overlay();
        self.close_quick_settings();
        self.close_calendar();
        self.close_popup_menu();
        self.hide_tooltip();
        self.sync_from_wm();

        let state = OverlayState::new(kind, &self.apps, &self.all_windows);
        let (w, h) = state.logical_size();
        let bar_h = self.theme.geometry.taskbar_height.max(32);

        let surface = self.compositor_state.create_surface(qh);
        let ns = match kind {
            OverlayKind::Launcher => "vexel-launcher",
            OverlayKind::Emoji => "vexel-emoji",
            OverlayKind::StartMenu => "vexel-start-menu",
        };
        let layer = self.layer_shell.create_layer_surface(
            qh,
            surface,
            Layer::Overlay,
            Some(ns),
            target_output,
        );

        match kind {
            OverlayKind::Launcher | OverlayKind::Emoji => {
                layer.set_anchor(Anchor::TOP);
                layer.set_margin(88, 0, 0, 0);
            }
            OverlayKind::StartMenu => {
                layer.set_anchor(Anchor::BOTTOM | Anchor::LEFT);
                layer.set_margin(0, 0, (bar_h as i32) + 6, 6);
            }
        }
        layer.set_size(w, h);
        layer.set_exclusive_zone(-1);
        layer.set_keyboard_interactivity(KeyboardInteractivity::Exclusive);
        layer.commit();

        let buf_scale = self.output_buf_scale(target_output);
        let pool_bytes = (w * h * 4 * buf_scale * buf_scale * 2) as usize;
        let Ok(pool) = SlotPool::new(pool_bytes, &self.shm) else {
            warn!("failed to allocate overlay wl_shm pool");
            return;
        };

        self.overlay = Some(ActiveOverlay {
            layer,
            target_output: target_output.cloned(),
            pool,
            width: w,
            height: h,
            buf_scale,
            configured: false,
            dirty: true,
            frame_pending_since: None,
            canvas: None,
            state,
        });
        for bar in &mut self.bars {
            bar.taskbar.start_open = kind == OverlayKind::StartMenu;
            bar.taskbar.launcher_open = kind == OverlayKind::Launcher;
            bar.dirty = true;
        }
    }

    fn clear_bar_drag_visuals(&mut self) {
        for bar in &mut self.bars {
            if bar.taskbar.drag_visual.is_some() {
                bar.taskbar.drag_visual = None;
                bar.dirty = true;
            }
        }
    }

    fn overlay_target_bar_index(&self) -> Option<usize> {
        if let Some(ref ov) = self.overlay {
            if let Some(ref out) = ov.target_output {
                if let Some(idx) = self.bars.iter().position(|b| &b.wl_output == out) {
                    return Some(idx);
                }
            }
        }
        if self.bars.is_empty() {
            None
        } else {
            Some(0)
        }
    }

    fn close_overlay(&mut self) {
        self.key_repeater.clear();
        if self.start_menu_drag.take().is_some() {
            self.clear_bar_drag_visuals();
        }
        if self.overlay.take().is_some() {
            for bar in &mut self.bars {
                bar.taskbar.start_open = false;
                bar.taskbar.launcher_open = false;
                bar.dirty = true;
            }
            // The start menu / launcher canvas + shm pool are several MiB, and its many app
            // labels filled the glyph caches: give both back (taskbar labels re-raster lazily).
            self.text_engine.trim();
            vexel_ui::mem::trim();
        }
    }

    fn open_or_toggle_quick_settings(
        &mut self,
        target_output: Option<&wl_output::WlOutput>,
        qh: &QueueHandle<Self>,
    ) {
        self.close_popup_menu();
        self.close_calendar();
        self.hide_tooltip();
        if self.quick_settings.is_some() {
            self.close_quick_settings();
            return;
        }
        self.close_overlay();
        self.sys_worker.request_refresh();
        self.sync_from_wm();

        let bar_h = self.theme.geometry.taskbar_height.max(32);
        let surface = self.compositor_state.create_surface(qh);
        let layer = self.layer_shell.create_layer_surface(
            qh,
            surface,
            Layer::Overlay,
            Some("vexel-quick-settings"),
            target_output,
        );
        let qs_h = quick_settings_height(&self.system_status);
        layer.set_anchor(Anchor::BOTTOM | Anchor::RIGHT);
        layer.set_margin(0, 10, (bar_h as i32) + 8, 0);
        layer.set_size(QS_WIDTH, qs_h);
        layer.set_exclusive_zone(-1);
        layer.set_keyboard_interactivity(KeyboardInteractivity::Exclusive);
        layer.commit();

        let buf_scale = self.output_buf_scale(target_output);
        let pool_bytes = (QS_WIDTH * qs_h * 4 * buf_scale * buf_scale * 2) as usize;
        let Ok(pool) = SlotPool::new(pool_bytes, &self.shm) else {
            warn!("failed to allocate quick settings wl_shm pool");
            return;
        };

        self.quick_settings = Some(ActiveQuickSettings {
            layer,
            pool,
            width: QS_WIDTH,
            height: qs_h,
            buf_scale,
            configured: false,
            dirty: true,
            frame_pending_since: None,
            canvas: None,
            state: QuickSettingsState::new(),
        });
        for bar in &mut self.bars {
            bar.taskbar.quick_settings_open = true;
            bar.dirty = true;
        }
    }

    fn close_quick_settings(&mut self) {
        if self.quick_settings.take().is_some() {
            for bar in &mut self.bars {
                bar.taskbar.quick_settings_open = false;
                bar.dirty = true;
            }
            vexel_ui::mem::trim();
        }
    }

    fn open_or_toggle_calendar(
        &mut self,
        target_output: Option<&wl_output::WlOutput>,
        qh: &QueueHandle<Self>,
    ) {
        self.close_popup_menu();
        self.hide_tooltip();
        if self.calendar.is_some() {
            self.close_calendar();
            return;
        }
        self.close_overlay();
        self.close_quick_settings();

        let bar_h = self.theme.geometry.taskbar_height.max(32);
        let surface = self.compositor_state.create_surface(qh);
        let layer = self.layer_shell.create_layer_surface(
            qh,
            surface,
            Layer::Overlay,
            Some("vexel-calendar"),
            target_output,
        );
        layer.set_anchor(Anchor::BOTTOM | Anchor::RIGHT);
        layer.set_margin(0, 10, (bar_h as i32) + 8, 0);
        layer.set_size(CAL_WIDTH, CAL_HEIGHT);
        layer.set_exclusive_zone(-1);
        layer.set_keyboard_interactivity(KeyboardInteractivity::Exclusive);
        layer.commit();

        let buf_scale = self.output_buf_scale(target_output);
        let pool_bytes = (CAL_WIDTH * CAL_HEIGHT * 4 * buf_scale * buf_scale * 2) as usize;
        let Ok(pool) = SlotPool::new(pool_bytes, &self.shm) else {
            warn!("failed to allocate calendar wl_shm pool");
            return;
        };

        self.calendar = Some(ActiveCalendar {
            layer,
            pool,
            width: CAL_WIDTH,
            height: CAL_HEIGHT,
            buf_scale,
            configured: false,
            dirty: true,
            canvas: None,
            state: CalendarState::new_today(),
        });
        for bar in &mut self.bars {
            bar.taskbar.calendar_open = true;
            bar.dirty = true;
        }
    }

    fn close_calendar(&mut self) {
        if self.calendar.take().is_some() {
            for bar in &mut self.bars {
                bar.taskbar.calendar_open = false;
                bar.dirty = true;
            }
            vexel_ui::mem::trim();
        }
    }

    fn open_popup_menu(
        &mut self,
        entries: Vec<PopupMenuEntry>,
        anchor_x: i32,
        anchor_top_y: Option<i32>,
        target_output: Option<&wl_output::WlOutput>,
        qh: &QueueHandle<Self>,
    ) {
        self.close_overlay();
        self.close_quick_settings();
        self.close_calendar();
        self.close_popup_menu();
        self.hide_tooltip();

        let state = PopupMenuState::new(entries);
        if state.entries.is_empty() {
            return;
        }
        let (mw, mh) = state.logical_size();
        let (out_w, out_h) = self.output_logical_size(target_output);
        let bar_h = self.theme.geometry.taskbar_height.max(32) as i32;
        let max_left = (out_w - mw as i32 - 8).max(8);
        let left = (anchor_x - (mw as i32 / 2)).clamp(8, max_left);

        let surface = self.compositor_state.create_surface(qh);
        let layer = self.layer_shell.create_layer_surface(
            qh,
            surface,
            Layer::Overlay,
            Some("vexel-popup-menu"),
            target_output,
        );
        if let Some(top_y) = anchor_top_y {
            let max_top = (out_h - bar_h - mh as i32 - 8).max(6);
            layer.set_anchor(Anchor::TOP | Anchor::LEFT);
            layer.set_margin(top_y.clamp(6, max_top), 0, 0, anchor_x.clamp(8, max_left));
        } else {
            layer.set_anchor(Anchor::BOTTOM | Anchor::LEFT);
            layer.set_margin(0, 0, bar_h + 6, left);
        }
        layer.set_size(mw, mh);
        layer.set_exclusive_zone(-1);
        layer.set_keyboard_interactivity(KeyboardInteractivity::Exclusive);
        layer.commit();

        let buf_scale = self.output_buf_scale(target_output);
        let pool_bytes = (mw * mh * 4 * buf_scale * buf_scale * 2) as usize;
        let Ok(pool) = SlotPool::new(pool_bytes, &self.shm) else {
            warn!("failed to allocate popup menu wl_shm pool");
            return;
        };

        self.popup_menu = Some(ActivePopupMenu {
            layer,
            pool,
            width: mw,
            height: mh,
            buf_scale,
            configured: false,
            dirty: true,
            canvas: None,
            state,
        });
    }

    fn close_popup_menu(&mut self) {
        self.popup_menu = None;
    }

    fn show_tooltip(
        &mut self,
        label: String,
        anchor_x: i32,
        target_output: Option<&wl_output::WlOutput>,
        qh: &QueueHandle<Self>,
    ) {
        if label.trim().is_empty()
            || self.popup_menu.is_some()
            || self.overlay.is_some()
            || self.quick_settings.is_some()
            || self.calendar.is_some()
        {
            self.hide_tooltip();
            return;
        }
        if self.tooltip.as_ref().map(|t| t.label.as_str()) == Some(label.as_str()) {
            return;
        }
        self.hide_tooltip();

        let tw = vexel_ui::scale_logical_u32(((label.chars().count() as u32) * 7 + 22).clamp(64, 320));
        let th: u32 = vexel_ui::scale_logical_u32(26);
        let (out_w, _) = self.output_logical_size(target_output);
        let bar_h = self.theme.geometry.taskbar_height.max(32) as i32;
        let max_left = (out_w - tw as i32 - 8).max(8);
        let left = (anchor_x - (tw as i32 / 2)).clamp(8, max_left);

        let surface = self.compositor_state.create_surface(qh);
        let layer = self.layer_shell.create_layer_surface(
            qh,
            surface,
            Layer::Overlay,
            Some("vexel-tooltip"),
            target_output,
        );
        layer.set_anchor(Anchor::BOTTOM | Anchor::LEFT);
        layer.set_margin(0, 0, bar_h + 6, left);
        layer.set_size(tw, th);
        layer.set_exclusive_zone(-1);
        layer.set_keyboard_interactivity(KeyboardInteractivity::None);
        layer.commit();

        let buf_scale = self.output_buf_scale(target_output);
        let pool_bytes = (tw * th * 4 * buf_scale * buf_scale * 2) as usize;
        let Ok(pool) = SlotPool::new(pool_bytes, &self.shm) else {
            warn!("failed to allocate tooltip wl_shm pool");
            return;
        };

        self.tooltip = Some(ActiveTooltip {
            layer,
            pool,
            width: tw,
            height: th,
            buf_scale,
            configured: false,
            dirty: true,
            canvas: None,
            label,
        });
    }

    fn hide_tooltip(&mut self) {
        self.tooltip = None;
    }

    fn execute_popup_action(&mut self, action: PopupMenuAction, qh: &QueueHandle<Self>) {
        self.close_popup_menu();
        match action {
            PopupMenuAction::TrayMenuEvent {
                service,
                menu_path,
                item_id,
            } => {
                self.tray_worker.trigger_menu_item(service, menu_path, item_id);
            }
            PopupMenuAction::ToggleWindow(id) => {
                ipc_client::toggle_window(id);
                self.sync_from_wm();
            }
            PopupMenuAction::MaximizeWindow(id) => {
                ipc_client::focus_window(id);
                ipc_client::toggle_maximize();
                self.sync_from_wm();
            }
            PopupMenuAction::ToggleSticky(id) => {
                ipc_client::toggle_window_sticky(id);
                self.sync_windows_from_wm();
            }
            PopupMenuAction::MoveToDesktop { id, desktop } => {
                ipc_client::move_window_to_desktop(id, desktop);
                self.sync_windows_from_wm();
            }
            PopupMenuAction::CloseWindow(id) => {
                ipc_client::close_window(id);
                self.sync_from_wm();
            }
            PopupMenuAction::PinApp { exec, .. } => {
                if !exec.is_empty() && !self.is_exec_pinned(&exec) {
                    self.pinned_execs.push(exec);
                    self.save_pinned_execs();
                }
            }
            PopupMenuAction::UnpinApp(exec) => {
                let before = self.pinned_execs.len();
                let target_bin = exec.split_whitespace().next().unwrap_or(&exec);
                let resolved_exec = find_app_for_id(&self.apps, &exec)
                    .map(|a| a.exec.clone())
                    .unwrap_or_default();
                self.pinned_execs.retain(|e| {
                    let e_bin = e.split_whitespace().next().unwrap_or(e);
                    let e_resolved = find_app_for_id(&self.apps, e)
                        .map(|a| a.exec.clone())
                        .unwrap_or_default();
                    !e.eq_ignore_ascii_case(&exec)
                        && !e_bin.eq_ignore_ascii_case(target_bin)
                        && (resolved_exec.is_empty() || !e_resolved.eq_ignore_ascii_case(&resolved_exec))
                });
                if self.pinned_execs.len() != before {
                    self.save_pinned_execs();
                }
            }
            PopupMenuAction::Spawn(cmd) => {
                ipc_client::spawn(&cmd);
            }
            PopupMenuAction::ShowDesktop => {
                ipc_client::show_desktop();
                self.sync_from_wm();
            }
            PopupMenuAction::Reload => {
                ipc_client::reload();
                self.sync_from_wm();
            }
            PopupMenuAction::PowerAction(cmd) => {
                run_power_action(cmd);
            }
        }
        self.draw_dirty(qh);
    }

    fn sync_taskbar_status_fields(&mut self) {
        let net_online = self.system_status.net_kind != NetKind::Offline;
        let count = self.notifications.items.len();
        let dnd = self.notifications.dnd;
        let vol = self.system_status.volume_pct;
        let muted = self.system_status.muted;
        let battery = &self.system_status.battery;

        for bar in &mut self.bars {
            if bar.taskbar.volume_pct != vol
                || bar.taskbar.muted != muted
                || bar.taskbar.net_online != net_online
                || bar.taskbar.dnd != dnd
                || bar.taskbar.notification_count != count
                || &bar.taskbar.battery != battery
            {
                bar.taskbar.volume_pct = vol;
                bar.taskbar.muted = muted;
                bar.taskbar.net_online = net_online;
                bar.taskbar.dnd = dnd;
                bar.taskbar.notification_count = count;
                bar.taskbar.battery = battery.clone();
                bar.dirty = true;
            }
        }
    }

    fn drain_system_status(&mut self, qh: &QueueHandle<Self>) {
        if let Some(next) = self.sys_worker.poll_latest() {
            if next != self.system_status {
                self.system_status = next;
                self.sync_taskbar_status_fields();
                let desired_h = quick_settings_height(&self.system_status);
                if let Some(qs) = &mut self.quick_settings {
                    if qs.height != desired_h {
                        qs.height = desired_h;
                        qs.layer.set_size(QS_WIDTH, desired_h);
                        qs.layer.commit();
                    }
                    qs.dirty = true;
                }
            }
        }
        if let Some(upd) = self.sys_worker.poll_net_update() {
            if let Some(qs) = &mut self.quick_settings {
                qs.state.net_snapshot = upd.snapshot;
                qs.state.net_loading = false;
                if let Some(msg) = upd.message {
                    qs.state.net_status_msg = Some(msg);
                }
                qs.dirty = true;
            }
        }
        if let Some(upd) = self.sys_worker.poll_bt_update() {
            if let Some(qs) = &mut self.quick_settings {
                qs.state.bt_snapshot = upd.snapshot;
                qs.state.bt_loading = false;
                if let Some(msg) = upd.message {
                    qs.state.bt_status_msg = Some(msg);
                }
                qs.dirty = true;
            }
        }
        if let Some(snap) = self.sys_worker.poll_audio_snapshot() {
            if let Some(qs) = &mut self.quick_settings {
                qs.state.audio_snapshot = snap;
                qs.state.audio_loading = false;
                qs.dirty = true;
            }
        }
        if let Some(items) = self.tray_worker.poll_latest() {
            if items != self.tray_items {
                self.tray_items = items.clone();
                for bar in &mut self.bars {
                    bar.taskbar.tray_items = items.clone();
                    if bar.taskbar.is_primary {
                        bar.dirty = true;
                    }
                }
            }
        }
        if let Some(resp) = self.tray_worker.poll_menu() {
            let service = resp.service.clone();
            let menu_path = resp.menu_path.clone();
            let entries: Vec<PopupMenuEntry> = resp
                .entries
                .into_iter()
                .map(|e| match e {
                    TrayMenuEntry::Separator => PopupMenuEntry::Separator,
                    TrayMenuEntry::Item {
                        id,
                        label,
                        enabled,
                        checked,
                    } => {
                        let lower = label.to_ascii_lowercase();
                        let danger = lower == "quit" || lower == "exit" || lower == "beenden";
                        PopupMenuEntry::Item {
                            label,
                            shortcut: None,
                            enabled,
                            checked,
                            danger,
                            action: PopupMenuAction::TrayMenuEvent {
                                service: service.clone(),
                                menu_path: menu_path.clone(),
                                item_id: id,
                            },
                        }
                    }
                })
                .collect();
            let primary_out = self.bars.first().map(|b| b.wl_output.clone());
            self.open_popup_menu(entries, resp.anchor_x, None, primary_out.as_ref(), qh);
        }
    }

    fn sync_toast_surface(&mut self, qh: &QueueHandle<Self>) {
        let desired = self.notifications.desired_toast_surface_size();
        match desired {
            None => {
                self.toast_stack = None;
            }
            Some((w, h)) => {
                let needs_recreate = match &self.toast_stack {
                    None => true,
                    Some(ts) => ts.width != w || ts.height != h,
                };
                if needs_recreate {
                    self.toast_stack = None;
                    let surface = self.compositor_state.create_surface(qh);
                    let primary_out = self.bars.first().map(|b| b.wl_output.clone());
                    let layer = self.layer_shell.create_layer_surface(
                        qh,
                        surface,
                        Layer::Overlay,
                        Some("vexel-notifications"),
                        primary_out.as_ref(),
                    );
                    layer.set_anchor(Anchor::TOP | Anchor::RIGHT);
                    layer.set_margin(12, 12, 0, 0);
                    layer.set_size(w, h);
                    layer.set_exclusive_zone(-1);
                    layer.set_keyboard_interactivity(KeyboardInteractivity::None);
                    layer.commit();

                    let buf_scale = self.output_buf_scale(primary_out.as_ref());
                    let pool_bytes = (w * h * 4 * buf_scale * buf_scale * 2) as usize;
                    let Ok(pool) = SlotPool::new(pool_bytes, &self.shm) else {
                        warn!("failed to allocate toast wl_shm pool");
                        return;
                    };

                    self.toast_stack = Some(ActiveToastStack {
                        layer,
                        pool,
                        width: w,
                        height: h,
                        buf_scale,
                        configured: false,
                        dirty: true,
                        canvas: None,
                    });
                } else if let Some(ts) = &mut self.toast_stack {
                    ts.dirty = true;
                }
            }
        }
    }

    fn push_local_notification(
        &mut self,
        app_name: &str,
        summary: &str,
        body: &str,
        action: Option<(String, String)>,
        qh: &QueueHandle<Self>,
    ) {
        let id = self.notify_daemon.alloc_id();
        let timeout_ms = if action.is_some() { 9000 } else { 5000 };
        self.notifications.push(
            id,
            0,
            app_name.to_string(),
            summary.to_string(),
            body.to_string(),
            Urgency::Normal,
            action,
            timeout_ms,
        );
        self.sync_taskbar_status_fields();
        if let Some(qs) = &mut self.quick_settings {
            qs.dirty = true;
        }
        self.sync_toast_surface(qh);
    }

    fn drain_notifications(&mut self, qh: &QueueHandle<Self>) {
        if let Some(ref wake_rx) = self.notify_daemon.wake_rx {
            let mut buf = [0u8; 32];
            while wake_rx.recv(&mut buf).is_ok() {}
        }
        let mut changed = false;
        while let Ok(evt) = self.notify_daemon.rx.try_recv() {
            match evt {
                NotificationEvent::Added {
                    id,
                    replaces_id,
                    app_name,
                    summary,
                    body,
                    urgency,
                    action,
                    timeout_ms,
                } => {
                    self.notifications.push(
                        id,
                        replaces_id,
                        app_name,
                        summary,
                        body,
                        urgency,
                        action,
                        timeout_ms,
                    );
                    changed = true;
                }
                NotificationEvent::Closed { id } => {
                    if self.notifications.close(id) {
                        changed = true;
                    }
                }
            }
        }
        if self.notifications.expire_toasts() {
            changed = true;
        }
        if changed {
            self.sync_taskbar_status_fields();
            if let Some(qs) = &mut self.quick_settings {
                qs.dirty = true;
            }
            self.sync_toast_surface(qh);
            self.last_toast_tick = Instant::now();
        } else if self.toast_stack.is_some()
            && self.last_toast_tick.elapsed() >= Duration::from_millis(500)
        {
            self.last_toast_tick = Instant::now();
            if let Some(ts) = &mut self.toast_stack {
                ts.dirty = true;
            }
        }
    }

    fn sync_windows_from_wm(&mut self) {
        let mut changed = false;
        if let Some(ds) = ipc_client::get_desktops() {
            if ds != self.desktop_state {
                self.desktop_state = ds;
                changed = true;
            }
        }
        if let Some(mut windows) = ipc_client::list_windows() {
            sync_window_order(&mut self.window_order, &mut windows);
            if windows != self.all_windows {
                self.all_windows = windows;
                changed = true;
            }
        }
        if changed {
            self.apply_window_filters();
        }
    }

    fn sync_kb_layout_from_wm(&mut self) {
        if let Some(info) = ipc_client::get_keyboard_layout() {
            let count = info.layouts.len().max(1);
            if info.active_short != self.kb_layout_short || count != self.kb_layout_count {
                self.kb_layout_short = info.active_short.clone();
                self.kb_layout_count = count;
                for bar in &mut self.bars {
                    bar.taskbar.kb_layout_short = info.active_short.clone();
                    bar.taskbar.kb_layout_count = count;
                    bar.dirty = true;
                }
            }
        }
    }

    fn sync_theme_from_wm(&mut self) {
        if let Some(theme) = ipc_client::get_theme() {
            let new_h = theme.geometry.taskbar_height.max(32);
            let old_key = (
                self.theme.meta.id.clone(),
                (self.theme.typography.ui_scale * 1000.0).round() as u32,
            );
            let new_key = (
                theme.meta.id.clone(),
                (theme.typography.ui_scale * 1000.0).round() as u32,
            );
            if old_key != new_key {
                self.theme = theme.clone();
                for bar in &mut self.bars {
                    bar.taskbar.theme = theme.clone();
                    if new_h != bar.height {
                        bar.height = new_h;
                        bar.layer.set_size(0, new_h);
                        bar.layer.set_exclusive_zone(new_h as i32);
                        bar.layer.commit();
                    }
                    bar.dirty = true;
                }
                if let Some(ov) = &mut self.overlay {
                    ov.dirty = true;
                }
                if let Some(qs) = &mut self.quick_settings {
                    qs.dirty = true;
                }
                if let Some(ts) = &mut self.toast_stack {
                    ts.dirty = true;
                }
                if let Some(pm) = &mut self.popup_menu {
                    pm.dirty = true;
                }
                if let Some(cal) = &mut self.calendar {
                    cal.dirty = true;
                }
                if let Some(tt) = &mut self.tooltip {
                    tt.dirty = true;
                }
                if let Some(osd) = &mut self.osd {
                    osd.dirty = true;
                }
                let is_dark = theme.meta.appearance == Appearance::Dark;
                let text_col = Color::from_hex_or(&theme.colors.text_primary, Color::WHITE);
                let icon_theme = Some(theme.effective_icon_theme(theme.meta.appearance));
                self.tray_worker
                    .set_appearance(is_dark, text_col, icon_theme.clone());
                self.icon_loader.set_preferred_theme(icon_theme);
                self.icon_loader.clear_cache();
                self.rebuild_pinned_entries();
                self.refresh_window_icons();
            }
        }
    }

    fn sync_from_wm(&mut self) {
        self.sync_windows_from_wm();
        self.periodic_tick();
    }

    /// Timer-driven housekeeping, called once per main-loop iteration. Everything here is
    /// gated by its own deadline so mouse-move bursts don't redo work, and
    /// [`Self::next_timer_ms`] lets the loop sleep until the earliest deadline.
    fn periodic_tick(&mut self) {
        // The WM pushes `windows_changed` / `theme_changed`; these polls only recover from a
        // dropped push (bounded notify queue) and are therefore rare.
        if self.last_ipc_poll.elapsed() >= WM_FALLBACK_POLL {
            self.last_ipc_poll = Instant::now();
            self.sync_windows_from_wm();
        }
        if self.last_theme_poll.elapsed() >= THEME_FALLBACK_POLL {
            self.last_theme_poll = Instant::now();
            self.sync_theme_from_wm();
        }
        // Wall clock (not Instant): stays correct across suspend/resume and time jumps.
        if wall_clock_secs() / 60 != self.clock_minute {
            self.update_clock();
        }
        self.update_telemetry();
    }

    /// Milliseconds until the next [`Self::periodic_tick`] deadline (for `poll()`).
    fn next_timer_ms(&self) -> i32 {
        let now = Instant::now();
        let to_next_minute = 60 - wall_clock_secs().rem_euclid(60) as u64;
        let mut next = now + Duration::from_secs(to_next_minute) + Duration::from_millis(50);
        next = next.min(self.last_ipc_poll + WM_FALLBACK_POLL);
        next = next.min(self.last_theme_poll + THEME_FALLBACK_POLL);
        if self.taskbar_config.show_telemetry {
            next = next.min(self.last_stats_poll + TELEMETRY_POLL);
        }
        next.saturating_duration_since(now).as_millis().min(i32::MAX as u128) as i32
    }

    fn update_clock(&mut self) {
        self.clock_minute = wall_clock_secs() / 60;
        let (t, d) = local_clock_strings();
        if t != self.clock_time || d != self.clock_date {
            self.clock_time = t.clone();
            self.clock_date = d.clone();
            for bar in &mut self.bars {
                bar.taskbar.clock_time = t.clone();
                bar.taskbar.clock_date = d.clone();
                bar.dirty = true;
            }
            if let Some(cal) = &mut self.calendar {
                cal.state.refresh_today();
                cal.dirty = true;
            }
        }
    }

    fn update_telemetry(&mut self) {
        if self.taskbar_config.show_telemetry && self.last_stats_poll.elapsed() >= TELEMETRY_POLL {
            self.last_stats_poll = Instant::now();
            let sh_pss = ipc_client::read_self_pss_kib();
            let wm_pss = ipc_client::get_stats()
                .map(|s| s.wm_pss_kib)
                .unwrap_or(self.wm_pss_kib);
            if sh_pss / 1024 != self.shell_pss_kib / 1024 || wm_pss / 1024 != self.wm_pss_kib / 1024 {
                self.shell_pss_kib = sh_pss;
                self.wm_pss_kib = wm_pss;
                for bar in &mut self.bars {
                    bar.taskbar.shell_pss_kib = sh_pss;
                    bar.taskbar.wm_pss_kib = wm_pss;
                    if bar.taskbar.is_primary {
                        bar.dirty = true;
                    }
                }
            }
        }
    }

    fn draw_bar_idx(&mut self, idx: usize, qh: &QueueHandle<Self>) {
        let Some(bar) = self.bars.get_mut(idx) else {
            return;
        };
        if !bar.configured || bar.width == 0 || bar.height == 0 {
            return;
        }

        let is_opaque = self.theme.effects.blur_radius == 0;
        let buf_scale = bar.buf_scale.clamp(1, 3);
        let phys_w = bar.width * buf_scale;
        let phys_h = bar.height * buf_scale;
        let stride = phys_w as i32 * 4;
        let format = if is_opaque {
            wl_shm::Format::Xrgb8888
        } else {
            wl_shm::Format::Argb8888
        };

        let Ok((buffer, shm_canvas)) = bar.pool.create_buffer(
            phys_w as i32,
            phys_h as i32,
            stride,
            format,
        ) else {
            warn!("failed to allocate wl_shm buffer for taskbar");
            return;
        };

        let need_new = bar
            .canvas
            .as_ref()
            .map(|c| c.width() != phys_w || c.height() != phys_h)
            .unwrap_or(true);
        if need_new {
            bar.canvas = Canvas::new(phys_w, phys_h);
        }
        if let Some(ref mut canvas) = bar.canvas {
            bar.taskbar
                .render(canvas, &mut self.text_engine, buf_scale as f32);
            canvas.write_wl_shm_argb8888(shm_canvas);
        }

        let surface = bar.layer.wl_surface();
        if is_opaque {
            if let Ok(region) = Region::new(&self.compositor_state) {
                region.add(0, 0, bar.width as i32, bar.height as i32);
                surface.set_opaque_region(Some(region.wl_region()));
            }
        } else {
            surface.set_opaque_region(None);
        }
        surface.set_buffer_scale(buf_scale as i32);
        surface.damage_buffer(0, 0, phys_w as i32, phys_h as i32);
        surface.frame(qh, surface.clone());
        if let Err(err) = buffer.attach_to(surface) {
            warn!(error = ?err, "failed to attach taskbar buffer");
            return;
        }
        surface.commit();
        bar.dirty = false;
        bar.frame_pending_since = Some(Instant::now());
    }

    fn draw_overlay(&mut self, qh: &QueueHandle<Self>) {
        let Some(ov) = &mut self.overlay else {
            return;
        };
        if !ov.configured || ov.width == 0 || ov.height == 0 {
            return;
        }

        let buf_scale = ov.buf_scale.clamp(1, 3);
        let phys_w = ov.width * buf_scale;
        let phys_h = ov.height * buf_scale;
        let stride = phys_w as i32 * 4;

        let Ok((buffer, shm_canvas)) = ov.pool.create_buffer(
            phys_w as i32,
            phys_h as i32,
            stride,
            wl_shm::Format::Argb8888,
        ) else {
            warn!("failed to allocate wl_shm buffer for overlay");
            return;
        };

        let need_new = ov
            .canvas
            .as_ref()
            .map(|c| c.width() != phys_w || c.height() != phys_h)
            .unwrap_or(true);
        if need_new {
            ov.canvas = Canvas::new(phys_w, phys_h);
        }
        if let Some(ref mut canvas) = ov.canvas {
            ov.state
                .render(canvas, &mut self.text_engine, &mut self.icon_loader, &self.theme, buf_scale as f32);
            canvas.write_wl_shm_argb8888(shm_canvas);
        }

        let surface = ov.layer.wl_surface();
        surface.set_buffer_scale(buf_scale as i32);
        surface.damage_buffer(0, 0, phys_w as i32, phys_h as i32);
        surface.frame(qh, surface.clone());
        if let Err(err) = buffer.attach_to(surface) {
            warn!(error = ?err, "failed to attach overlay buffer");
            return;
        }
        surface.commit();
        ov.dirty = false;
        ov.frame_pending_since = Some(Instant::now());
    }

    fn draw_quick_settings(&mut self, qh: &QueueHandle<Self>) {
        let Some(qs) = &mut self.quick_settings else {
            return;
        };
        if !qs.configured || qs.width == 0 || qs.height == 0 {
            return;
        }

        let buf_scale = qs.buf_scale.clamp(1, 3);
        let phys_w = qs.width * buf_scale;
        let phys_h = qs.height * buf_scale;
        let stride = phys_w as i32 * 4;

        let Ok((buffer, shm_canvas)) = qs.pool.create_buffer(
            phys_w as i32,
            phys_h as i32,
            stride,
            wl_shm::Format::Argb8888,
        ) else {
            warn!("failed to allocate wl_shm buffer for quick settings");
            return;
        };

        let need_new = qs
            .canvas
            .as_ref()
            .map(|c| c.width() != phys_w || c.height() != phys_h)
            .unwrap_or(true);
        if need_new {
            qs.canvas = Canvas::new(phys_w, phys_h);
        }
        if let Some(ref mut canvas) = qs.canvas {
            qs.state.render(
                canvas,
                &mut self.text_engine,
                &self.theme,
                &self.system_status,
                self.notifications.dnd,
                self.night_light_enabled,
                self.night_light_temp_k,
                &self.notifications.items,
                buf_scale as f32,
            );
            canvas.write_wl_shm_argb8888(shm_canvas);
        }

        let surface = qs.layer.wl_surface();
        surface.set_buffer_scale(buf_scale as i32);
        surface.damage_buffer(0, 0, phys_w as i32, phys_h as i32);
        surface.frame(qh, surface.clone());
        if let Err(err) = buffer.attach_to(surface) {
            warn!(error = ?err, "failed to attach quick settings buffer");
            return;
        }
        surface.commit();
        qs.dirty = false;
        qs.frame_pending_since = Some(Instant::now());
    }

    fn draw_calendar(&mut self, qh: &QueueHandle<Self>) {
        let Some(cal) = &mut self.calendar else {
            return;
        };
        if !cal.configured || cal.width == 0 || cal.height == 0 {
            return;
        }

        let buf_scale = cal.buf_scale.clamp(1, 3);
        let phys_w = cal.width * buf_scale;
        let phys_h = cal.height * buf_scale;
        let stride = phys_w as i32 * 4;

        let Ok((buffer, shm_canvas)) = cal.pool.create_buffer(
            phys_w as i32,
            phys_h as i32,
            stride,
            wl_shm::Format::Argb8888,
        ) else {
            warn!("failed to allocate wl_shm buffer for calendar");
            return;
        };

        let need_new = cal
            .canvas
            .as_ref()
            .map(|c| c.width() != phys_w || c.height() != phys_h)
            .unwrap_or(true);
        if need_new {
            cal.canvas = Canvas::new(phys_w, phys_h);
        }
        if let Some(ref mut canvas) = cal.canvas {
            cal.state.render(
                canvas,
                &mut self.text_engine,
                &self.theme,
                &self.clock_time,
                &self.clock_date,
                buf_scale as f32,
            );
            canvas.write_wl_shm_argb8888(shm_canvas);
        }

        let surface = cal.layer.wl_surface();
        surface.set_buffer_scale(buf_scale as i32);
        surface.damage_buffer(0, 0, phys_w as i32, phys_h as i32);
        surface.frame(qh, surface.clone());
        if let Err(err) = buffer.attach_to(surface) {
            warn!(error = ?err, "failed to attach calendar buffer");
            return;
        }
        surface.commit();
        cal.dirty = false;
    }

    fn draw_toast_stack(&mut self, qh: &QueueHandle<Self>) {
        let Some(ts) = &mut self.toast_stack else {
            return;
        };
        if !ts.configured || ts.width == 0 || ts.height == 0 {
            return;
        }

        let buf_scale = ts.buf_scale.clamp(1, 3);
        let phys_w = ts.width * buf_scale;
        let phys_h = ts.height * buf_scale;
        let stride = phys_w as i32 * 4;

        let Ok((buffer, shm_canvas)) = ts.pool.create_buffer(
            phys_w as i32,
            phys_h as i32,
            stride,
            wl_shm::Format::Argb8888,
        ) else {
            warn!("failed to allocate wl_shm buffer for toasts");
            return;
        };

        let need_new = ts
            .canvas
            .as_ref()
            .map(|c| c.width() != phys_w || c.height() != phys_h)
            .unwrap_or(true);
        if need_new {
            ts.canvas = Canvas::new(phys_w, phys_h);
        }
        if let Some(ref mut canvas) = ts.canvas {
            self.notifications.render_toasts(
                canvas,
                &mut self.text_engine,
                &self.theme,
                buf_scale as f32,
            );
            canvas.write_wl_shm_argb8888(shm_canvas);
        }

        let surface = ts.layer.wl_surface();
        surface.set_buffer_scale(buf_scale as i32);
        surface.damage_buffer(0, 0, phys_w as i32, phys_h as i32);
        surface.frame(qh, surface.clone());
        if let Err(err) = buffer.attach_to(surface) {
            warn!(error = ?err, "failed to attach toast buffer");
            return;
        }
        surface.commit();
        ts.dirty = false;
    }

    fn draw_popup_menu(&mut self, qh: &QueueHandle<Self>) {
        let Some(pm) = &mut self.popup_menu else {
            return;
        };
        if !pm.configured || pm.width == 0 || pm.height == 0 {
            return;
        }
        let buf_scale = pm.buf_scale.clamp(1, 3);
        let phys_w = pm.width * buf_scale;
        let phys_h = pm.height * buf_scale;
        let stride = phys_w as i32 * 4;
        let Ok((buffer, shm_canvas)) = pm.pool.create_buffer(
            phys_w as i32,
            phys_h as i32,
            stride,
            wl_shm::Format::Argb8888,
        ) else {
            return;
        };
        let need_new = pm
            .canvas
            .as_ref()
            .map(|c| c.width() != phys_w || c.height() != phys_h)
            .unwrap_or(true);
        if need_new {
            pm.canvas = Canvas::new(phys_w, phys_h);
        }
        if let Some(ref mut canvas) = pm.canvas {
            pm.state
                .render(canvas, &mut self.text_engine, &self.theme, buf_scale as f32);
            canvas.write_wl_shm_argb8888(shm_canvas);
        }
        let surface = pm.layer.wl_surface();
        surface.set_buffer_scale(buf_scale as i32);
        surface.damage_buffer(0, 0, phys_w as i32, phys_h as i32);
        surface.frame(qh, surface.clone());
        if buffer.attach_to(surface).is_ok() {
            surface.commit();
            pm.dirty = false;
        }
    }

    fn draw_tooltip(&mut self, qh: &QueueHandle<Self>) {
        let Some(tt) = &mut self.tooltip else {
            return;
        };
        if !tt.configured || tt.width == 0 || tt.height == 0 {
            return;
        }
        let buf_scale = tt.buf_scale.clamp(1, 3);
        let phys_w = tt.width * buf_scale;
        let phys_h = tt.height * buf_scale;
        let stride = phys_w as i32 * 4;
        let Ok((buffer, shm_canvas)) = tt.pool.create_buffer(
            phys_w as i32,
            phys_h as i32,
            stride,
            wl_shm::Format::Argb8888,
        ) else {
            return;
        };
        let need_new = tt
            .canvas
            .as_ref()
            .map(|c| c.width() != phys_w || c.height() != phys_h)
            .unwrap_or(true);
        if need_new {
            tt.canvas = Canvas::new(phys_w, phys_h);
        }
        if let Some(ref mut canvas) = tt.canvas {
            render_tooltip(
                canvas,
                &mut self.text_engine,
                &self.theme,
                &tt.label,
                buf_scale as f32,
            );
            canvas.write_wl_shm_argb8888(shm_canvas);
        }
        let surface = tt.layer.wl_surface();
        surface.set_buffer_scale(buf_scale as i32);
        surface.damage_buffer(0, 0, phys_w as i32, phys_h as i32);
        surface.frame(qh, surface.clone());
        if buffer.attach_to(surface).is_ok() {
            surface.commit();
            tt.dirty = false;
        }
    }

    fn show_osd(&mut self, kind: OsdKind, qh: &QueueHandle<Self>) {
        let expires_at = Instant::now() + Duration::from_millis(1600);
        if let Some(osd) = &mut self.osd {
            osd.kind = kind;
            osd.expires_at = expires_at;
            osd.dirty = true;
            return;
        }
        let w = OSD_WIDTH;
        let h = OSD_HEIGHT;
        let bar_h = self.theme.geometry.taskbar_height.max(32);
        let surface = self.compositor_state.create_surface(qh);
        let layer = self.layer_shell.create_layer_surface(
            qh,
            surface,
            Layer::Overlay,
            Some("vexel-osd"),
            None,
        );
        layer.set_anchor(Anchor::BOTTOM);
        layer.set_margin(0, 0, (bar_h as i32) + 28, 0);
        layer.set_size(w, h);
        layer.set_exclusive_zone(-1);
        layer.set_keyboard_interactivity(KeyboardInteractivity::None);
        layer.commit();

        let buf_scale = self.output_buf_scale(None);
        if let Ok(pool) = SlotPool::new((w * h * 4 * buf_scale * buf_scale * 2) as usize, &self.shm) {
            self.osd = Some(ActiveOsd {
                layer,
                pool,
                width: w,
                height: h,
                buf_scale,
                configured: false,
                dirty: true,
                canvas: None,
                kind,
                expires_at,
            });
        }
    }

    fn handle_osd_command(&mut self, cmd: &str, qh: &QueueHandle<Self>) {
        match cmd {
            "vol_up" => {
                let next = self.system_status.volume_pct.saturating_add(5).min(100);
                self.system_status.volume_pct = next;
                self.system_status.muted = false;
                self.sys_worker.set_volume(next);
                self.sync_taskbar_status_fields();
                self.show_osd(OsdKind::Volume { pct: next, muted: false }, qh);
            }
            "vol_down" => {
                let next = self.system_status.volume_pct.saturating_sub(5);
                self.system_status.volume_pct = next;
                self.system_status.muted = false;
                self.sys_worker.set_volume(next);
                self.sync_taskbar_status_fields();
                self.show_osd(OsdKind::Volume { pct: next, muted: false }, qh);
            }
            "vol_mute" => {
                self.system_status.muted = !self.system_status.muted;
                self.sys_worker.toggle_mute();
                self.sync_taskbar_status_fields();
                self.show_osd(
                    OsdKind::Volume {
                        pct: self.system_status.volume_pct,
                        muted: self.system_status.muted,
                    },
                    qh,
                );
            }
            "mic_mute" => {
                self.sys_worker.toggle_mic_mute();
                self.show_osd(OsdKind::MicToggle, qh);
            }
            "media_play_pause" => {
                self.sys_worker.media_control("play-pause");
                self.show_osd(OsdKind::Media("Play / Pause"), qh);
            }
            "media_next" => {
                self.sys_worker.media_control("next");
                self.show_osd(OsdKind::Media("Next Track"), qh);
            }
            "media_prev" => {
                self.sys_worker.media_control("previous");
                self.show_osd(OsdKind::Media("Previous Track"), qh);
            }
            "bright_up" => {
                if let Some(cur) = self.system_status.brightness_pct {
                    let next = cur.saturating_add(5).clamp(5, 100);
                    self.system_status.brightness_pct = Some(next);
                    self.sys_worker.set_brightness(next);
                    self.show_osd(OsdKind::Brightness { pct: next }, qh);
                }
            }
            "bright_down" => {
                if let Some(cur) = self.system_status.brightness_pct {
                    let next = cur.saturating_sub(5).clamp(5, 100);
                    self.system_status.brightness_pct = Some(next);
                    self.sys_worker.set_brightness(next);
                    self.show_osd(OsdKind::Brightness { pct: next }, qh);
                }
            }
            other => {
                if let Some(rest) = other.strip_prefix("desktop ") {
                    if let Some((c, t)) = rest.split_once('/') {
                        if let (Ok(current), Ok(total)) = (c.parse::<u8>(), t.parse::<u8>()) {
                            self.show_osd(OsdKind::Desktop { current, total }, qh);
                        }
                    }
                } else if let Some(code) = other.strip_prefix("layout ") {
                    self.show_osd(OsdKind::layout(code.trim()), qh);
                }
            }
        }
    }

    fn draw_osd(&mut self, qh: &QueueHandle<Self>) {
        let Some(osd) = &mut self.osd else {
            return;
        };
        if !osd.configured || osd.width == 0 || osd.height == 0 {
            return;
        }
        let buf_scale = osd.buf_scale.clamp(1, 3);
        let phys_w = osd.width * buf_scale;
        let phys_h = osd.height * buf_scale;
        let stride = phys_w as i32 * 4;
        let Ok((buffer, shm_canvas)) = osd.pool.create_buffer(
            phys_w as i32,
            phys_h as i32,
            stride,
            wl_shm::Format::Argb8888,
        ) else {
            return;
        };
        let need_new = osd
            .canvas
            .as_ref()
            .map(|c| c.width() != phys_w || c.height() != phys_h)
            .unwrap_or(true);
        if need_new {
            osd.canvas = Canvas::new(phys_w, phys_h);
        }
        if let Some(ref mut canvas) = osd.canvas {
            render_osd(
                canvas,
                &mut self.text_engine,
                &self.theme,
                osd.kind,
                buf_scale as f32,
            );
            canvas.write_wl_shm_argb8888(shm_canvas);
        }
        let surface = osd.layer.wl_surface();
        surface.set_buffer_scale(buf_scale as i32);
        surface.damage_buffer(0, 0, phys_w as i32, phys_h as i32);
        surface.frame(qh, surface.clone());
        if buffer.attach_to(surface).is_ok() {
            surface.commit();
            osd.dirty = false;
        }
    }

    fn apply_overlay_key(&mut self, sym: Keysym, utf8: Option<&str>, qh: &QueueHandle<Self>) -> bool {
        if self.overlay.is_none() {
            return false;
        }
        match sym {
            Keysym::Down | Keysym::Tab => {
                if let Some(ov) = &mut self.overlay {
                    let delta = if self.modifiers.shift { -1 } else { 1 };
                    ov.state.move_selection(delta);
                    ov.dirty = true;
                }
                self.draw_dirty(qh);
                return true;
            }
            Keysym::ISO_Left_Tab | Keysym::Up => {
                if let Some(ov) = &mut self.overlay {
                    ov.state.move_selection(-1);
                    ov.dirty = true;
                }
                self.draw_dirty(qh);
                return true;
            }
            Keysym::Page_Down => {
                if let Some(ov) = &mut self.overlay {
                    let step = ov.state.visible_rows() as isize;
                    ov.state.move_selection(step);
                    ov.dirty = true;
                }
                self.draw_dirty(qh);
                return true;
            }
            Keysym::Page_Up => {
                if let Some(ov) = &mut self.overlay {
                    let step = ov.state.visible_rows() as isize;
                    ov.state.move_selection(-step);
                    ov.dirty = true;
                }
                self.draw_dirty(qh);
                return true;
            }
            _ => {}
        }

        let input_key = match sym {
            Keysym::Left => vexel_ui::InputKey::Left,
            Keysym::Right => vexel_ui::InputKey::Right,
            Keysym::Home => vexel_ui::InputKey::Home,
            Keysym::End => vexel_ui::InputKey::End,
            Keysym::BackSpace => vexel_ui::InputKey::BackSpace,
            Keysym::Delete => vexel_ui::InputKey::Delete,
            _ => {
                if let Some(ch) = sym.key_char() {
                    vexel_ui::InputKey::Char(ch)
                } else {
                    vexel_ui::InputKey::Other
                }
            }
        };

        let ev = if let Some(ov) = &mut self.overlay {
            let e = ov.state.input.handle_key(
                input_key,
                utf8,
                self.modifiers.ctrl,
                self.modifiers.shift,
                self.modifiers.alt,
            );
            match e {
                vexel_ui::TextInputEvent::Changed => {
                    ov.state.rebuild_items(&self.apps, &self.all_windows);
                    ov.dirty = true;
                }
                vexel_ui::TextInputEvent::Moved => {
                    ov.dirty = true;
                }
                _ => {}
            }
            e
        } else {
            vexel_ui::TextInputEvent::Ignored
        };

        if matches!(ev, vexel_ui::TextInputEvent::Changed | vexel_ui::TextInputEvent::Moved) {
            self.draw_dirty(qh);
            return true;
        }
        false
    }

    fn draw_dirty(&mut self, qh: &QueueHandle<Self>) {
        for idx in 0..self.bars.len() {
            if self.bars[idx].dirty && frame_ready(self.bars[idx].frame_pending_since) {
                self.draw_bar_idx(idx, qh);
            }
        }
        if self
            .overlay
            .as_ref()
            .map(|o| o.dirty && frame_ready(o.frame_pending_since))
            .unwrap_or(false)
        {
            self.draw_overlay(qh);
        }
        if self
            .quick_settings
            .as_ref()
            .map(|q| q.dirty && frame_ready(q.frame_pending_since))
            .unwrap_or(false)
        {
            self.draw_quick_settings(qh);
        }
        if self.calendar.as_ref().map(|c| c.dirty).unwrap_or(false) {
            self.draw_calendar(qh);
        }
        if self.toast_stack.as_ref().map(|t| t.dirty).unwrap_or(false) {
            self.draw_toast_stack(qh);
        }
        if self.popup_menu.as_ref().map(|p| p.dirty).unwrap_or(false) {
            self.draw_popup_menu(qh);
        }
        if self.tooltip.as_ref().map(|t| t.dirty).unwrap_or(false) {
            self.draw_tooltip(qh);
        }
        if self.osd.as_ref().map(|o| o.dirty).unwrap_or(false) {
            self.draw_osd(qh);
        }
    }

    fn find_pinned_index(&self, exec: &str) -> Option<usize> {
        if exec.is_empty() {
            return None;
        }
        let target_bin = exec.split_whitespace().next().unwrap_or(exec);
        let resolved_exec = find_app_for_id(&self.apps, exec)
            .map(|a| a.exec.clone())
            .unwrap_or_default();
        self.pinned_execs.iter().position(|e| {
            let e_bin = e.split_whitespace().next().unwrap_or(e);
            let e_resolved = find_app_for_id(&self.apps, e)
                .map(|a| a.exec.clone())
                .unwrap_or_default();
            e.eq_ignore_ascii_case(exec)
                || e_bin.eq_ignore_ascii_case(target_bin)
                || (!resolved_exec.is_empty() && e_resolved.eq_ignore_ascii_case(&resolved_exec))
        })
    }

    fn is_exec_pinned(&self, exec: &str) -> bool {
        self.find_pinned_index(exec).is_some()
    }

    fn open_window_context_menu(
        &mut self,
        id: u64,
        anchor_x: i32,
        anchor_top_y: Option<i32>,
        target_output: Option<&wl_output::WlOutput>,
        qh: &QueueHandle<Self>,
    ) {
        if let Some(win) = self.all_windows.iter().find(|w| w.id == id).cloned() {
            let toggle_lbl = if win.minimized {
                vexel_i18n::t("shell.menu.restore")
            } else {
                vexel_i18n::t("shell.menu.minimize")
            };
            let max_lbl = if win.snap == Some(vexel_protocol::SnapZone::Maximize) {
                vexel_i18n::t("shell.menu.unmaximize")
            } else {
                vexel_i18n::t("shell.menu.maximize")
            };
            let app_exec = find_app_for_id(&self.apps, &win.app_id)
                .map(|a| a.exec.clone())
                .unwrap_or_else(|| win.app_id.clone());
            let is_pinned = self.is_exec_pinned(&app_exec);
            let mut entries = vec![
                PopupMenuEntry::Item {
                    label: toggle_lbl,
                    shortcut: None,
                    enabled: true,
                    checked: false,
                    danger: false,
                    action: PopupMenuAction::ToggleWindow(id),
                },
                PopupMenuEntry::Item {
                    label: max_lbl,
                    shortcut: Some("Sup+↑".into()),
                    enabled: true,
                    checked: false,
                    danger: false,
                    action: PopupMenuAction::MaximizeWindow(id),
                },
                PopupMenuEntry::Item {
                    label: vexel_i18n::t("shell.menu.all_desktops"),
                    shortcut: Some("Sup+Ctl+S".into()),
                    enabled: true,
                    checked: win.sticky,
                    danger: false,
                    action: PopupMenuAction::ToggleSticky(id),
                },
            ];
            if self.desktop_state.count > 1 {
                entries.push(PopupMenuEntry::Separator);
                for d in 1..=self.desktop_state.count.min(9) {
                    if d != win.desktop || win.sticky {
                        entries.push(PopupMenuEntry::Item {
                            label: vexel_i18n::tf(
                                "shell.menu.move_to_desktop",
                                &[("desktop", &d.to_string())],
                            ),
                            shortcut: None,
                            enabled: true,
                            checked: false,
                            danger: false,
                            action: PopupMenuAction::MoveToDesktop { id, desktop: d },
                        });
                    }
                }
            }
            if !app_exec.is_empty() {
                entries.push(PopupMenuEntry::Separator);
                if is_pinned {
                    entries.push(PopupMenuEntry::Item {
                        label: vexel_i18n::t("shell.menu.unpin_taskbar"),
                        shortcut: None,
                        enabled: true,
                        checked: false,
                        danger: false,
                        action: PopupMenuAction::UnpinApp(app_exec),
                    });
                } else {
                    entries.push(PopupMenuEntry::Item {
                        label: vexel_i18n::t("shell.menu.pin_taskbar"),
                        shortcut: None,
                        enabled: true,
                        checked: false,
                        danger: false,
                        action: PopupMenuAction::PinApp {
                            name: win.title.clone(),
                            exec: app_exec,
                            icon: win.app_id.clone(),
                        },
                    });
                }
            }
            entries.push(PopupMenuEntry::Separator);
            entries.push(PopupMenuEntry::Item {
                label: vexel_i18n::t("shell.menu.close"),
                shortcut: Some("Alt+F4".into()),
                enabled: true,
                checked: false,
                danger: true,
                action: PopupMenuAction::CloseWindow(id),
            });
            self.open_popup_menu(entries, anchor_x, anchor_top_y, target_output, qh);
        }
    }

    fn trigger_overlay_action(&mut self, action: crate::overlay::OverlayAction, qh: &QueueHandle<Self>) {
        if let crate::overlay::OverlayAction::PowerAction(cmd) = action {
            let confirmed = self
                .overlay
                .as_mut()
                .map(|ov| ov.state.check_or_arm_power_confirm(cmd))
                .unwrap_or(true);
            if !confirmed {
                if let Some(ov) = &mut self.overlay {
                    ov.dirty = true;
                }
                self.draw_dirty(qh);
                return;
            }
        }

        let is_calc = matches!(action, crate::overlay::OverlayAction::CalcResult(_));
        let mut query_buf = self
            .overlay
            .as_ref()
            .map(|o| o.state.input.text().to_string())
            .unwrap_or_default();

        let next_kind = execute_action(action, &mut query_buf);
        match next_kind {
            Some(kind) => {
                if self.overlay.as_ref().map(|o| o.state.kind) == Some(kind) {
                    if let Some(ov) = &mut self.overlay {
                        ov.state.input.set_text(query_buf);
                        ov.state.rebuild_items(&self.apps, &self.all_windows);
                        ov.dirty = true;
                    }
                } else {
                    self.open_or_toggle_overlay(kind, None, qh);
                }
            }
            None => {
                self.close_overlay();
                if is_calc {
                    self.show_osd(OsdKind::Copied, qh);
                }
                self.sync_from_wm();
            }
        }
        self.draw_dirty(qh);
    }
}

impl CompositorHandler for ShellApp {
    fn scale_factor_changed(
        &mut self,
        _conn: &Connection,
        qh: &QueueHandle<Self>,
        surface: &wl_surface::WlSurface,
        new_factor: i32,
    ) {
        let scale = new_factor.clamp(1, 3) as u32;
        for bar in &mut self.bars {
            if bar.layer.wl_surface() == surface && bar.buf_scale != scale {
                bar.buf_scale = scale;
                bar.dirty = true;
            }
        }
        if let Some(ov) = &mut self.overlay {
            if ov.layer.wl_surface() == surface && ov.buf_scale != scale {
                ov.buf_scale = scale;
                ov.dirty = true;
            }
        }
        if let Some(qs) = &mut self.quick_settings {
            if qs.layer.wl_surface() == surface && qs.buf_scale != scale {
                qs.buf_scale = scale;
                qs.dirty = true;
            }
        }
        if let Some(cal) = &mut self.calendar {
            if cal.layer.wl_surface() == surface && cal.buf_scale != scale {
                cal.buf_scale = scale;
                cal.dirty = true;
            }
        }
        if let Some(ts) = &mut self.toast_stack {
            if ts.layer.wl_surface() == surface && ts.buf_scale != scale {
                ts.buf_scale = scale;
                ts.dirty = true;
            }
        }
        if let Some(pm) = &mut self.popup_menu {
            if pm.layer.wl_surface() == surface && pm.buf_scale != scale {
                pm.buf_scale = scale;
                pm.dirty = true;
            }
        }
        if let Some(tt) = &mut self.tooltip {
            if tt.layer.wl_surface() == surface && tt.buf_scale != scale {
                tt.buf_scale = scale;
                tt.dirty = true;
            }
        }
        if let Some(osd) = &mut self.osd {
            if osd.layer.wl_surface() == surface && osd.buf_scale != scale {
                osd.buf_scale = scale;
                osd.dirty = true;
            }
        }
        self.draw_dirty(qh);
    }

    fn transform_changed(
        &mut self,
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
        _surface: &wl_surface::WlSurface,
        _new_transform: wl_output::Transform,
    ) {
    }

    fn frame(
        &mut self,
        _conn: &Connection,
        qh: &QueueHandle<Self>,
        surface: &wl_surface::WlSurface,
        _time: u32,
    ) {
        for bar in &mut self.bars {
            if bar.layer.wl_surface() == surface {
                bar.frame_pending_since = None;
            }
        }
        if let Some(ov) = &mut self.overlay {
            if ov.layer.wl_surface() == surface {
                ov.frame_pending_since = None;
            }
        }
        if let Some(qs) = &mut self.quick_settings {
            if qs.layer.wl_surface() == surface {
                qs.frame_pending_since = None;
            }
        }
        self.draw_dirty(qh);
    }

    fn surface_enter(
        &mut self,
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
        _surface: &wl_surface::WlSurface,
        _output: &wl_output::WlOutput,
    ) {
    }

    fn surface_leave(
        &mut self,
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
        _surface: &wl_surface::WlSurface,
        _output: &wl_output::WlOutput,
    ) {
    }
}

impl OutputHandler for ShellApp {
    fn output_state(&mut self) -> &mut OutputState {
        &mut self.output_state
    }

    fn new_output(&mut self, _conn: &Connection, qh: &QueueHandle<Self>, output: wl_output::WlOutput) {
        self.create_bar_for_output(output, qh);
    }

    fn update_output(&mut self, _conn: &Connection, _qh: &QueueHandle<Self>, output: wl_output::WlOutput) {
        if let Some(name) = self.output_state.info(&output).and_then(|i| i.name) {
            if let Some(bar) = self.bars.iter_mut().find(|b| b.wl_output == output) {
                if bar.output_name != name {
                    bar.output_name = name;
                    self.apply_window_filters();
                }
            }
        }
    }

    fn output_destroyed(&mut self, _conn: &Connection, _qh: &QueueHandle<Self>, output: wl_output::WlOutput) {
        self.bars.retain(|b| b.wl_output != output);
        if let Some(first) = self.bars.first_mut() {
            first.taskbar.is_primary = true;
            first.dirty = true;
        }
        self.apply_window_filters();
    }
}

impl LayerShellHandler for ShellApp {
    fn closed(&mut self, _conn: &Connection, _qh: &QueueHandle<Self>, layer: &LayerSurface) {
        if let Some(idx) = self
            .bars
            .iter()
            .position(|b| b.layer.wl_surface() == layer.wl_surface())
        {
            self.bars.remove(idx);
            if let Some(first) = self.bars.first_mut() {
                first.taskbar.is_primary = true;
                first.dirty = true;
            }
            self.apply_window_filters();
        } else if self
            .quick_settings
            .as_ref()
            .map(|q| q.layer.wl_surface() == layer.wl_surface())
            .unwrap_or(false)
        {
            self.close_quick_settings();
        } else if self
            .calendar
            .as_ref()
            .map(|c| c.layer.wl_surface() == layer.wl_surface())
            .unwrap_or(false)
        {
            self.close_calendar();
        } else if self
            .toast_stack
            .as_ref()
            .map(|t| t.layer.wl_surface() == layer.wl_surface())
            .unwrap_or(false)
        {
            self.toast_stack = None;
        } else if self
            .popup_menu
            .as_ref()
            .map(|p| p.layer.wl_surface() == layer.wl_surface())
            .unwrap_or(false)
        {
            self.close_popup_menu();
        } else if self
            .tooltip
            .as_ref()
            .map(|t| t.layer.wl_surface() == layer.wl_surface())
            .unwrap_or(false)
        {
            self.hide_tooltip();
        } else if self
            .osd
            .as_ref()
            .map(|o| o.layer.wl_surface() == layer.wl_surface())
            .unwrap_or(false)
        {
            self.osd = None;
        } else if self
            .overlay
            .as_ref()
            .map(|o| o.layer.wl_surface() == layer.wl_surface())
            .unwrap_or(false)
        {
            self.close_overlay();
        }
    }

    fn configure(
        &mut self,
        _conn: &Connection,
        qh: &QueueHandle<Self>,
        layer: &LayerSurface,
        configure: LayerSurfaceConfigure,
        _serial: u32,
    ) {
        if let Some(idx) = self
            .bars
            .iter()
            .position(|b| b.layer.wl_surface() == layer.wl_surface())
        {
            let bar = &mut self.bars[idx];
            if configure.new_size.0 > 0 {
                bar.width = configure.new_size.0;
            }
            if configure.new_size.1 > 0 {
                bar.height = configure.new_size.1;
            }
            bar.configured = true;
            bar.dirty = true;
            self.draw_bar_idx(idx, qh);
        } else if let Some(ov) = &mut self.overlay {
            if layer.wl_surface() == ov.layer.wl_surface() {
                if configure.new_size.0 > 0 {
                    ov.width = configure.new_size.0;
                }
                if configure.new_size.1 > 0 {
                    ov.height = configure.new_size.1;
                }
                ov.configured = true;
                ov.dirty = true;
                self.draw_overlay(qh);
                return;
            }
        }
        if let Some(qs) = &mut self.quick_settings {
            if layer.wl_surface() == qs.layer.wl_surface() {
                if configure.new_size.0 > 0 {
                    qs.width = configure.new_size.0;
                }
                if configure.new_size.1 > 0 {
                    qs.height = configure.new_size.1;
                }
                qs.configured = true;
                qs.dirty = true;
                self.draw_quick_settings(qh);
                return;
            }
        }
        if let Some(cal) = &mut self.calendar {
            if layer.wl_surface() == cal.layer.wl_surface() {
                if configure.new_size.0 > 0 {
                    cal.width = configure.new_size.0;
                }
                if configure.new_size.1 > 0 {
                    cal.height = configure.new_size.1;
                }
                cal.configured = true;
                cal.dirty = true;
                self.draw_calendar(qh);
                return;
            }
        }
        if let Some(ts) = &mut self.toast_stack {
            if layer.wl_surface() == ts.layer.wl_surface() {
                if configure.new_size.0 > 0 {
                    ts.width = configure.new_size.0;
                }
                if configure.new_size.1 > 0 {
                    ts.height = configure.new_size.1;
                }
                ts.configured = true;
                ts.dirty = true;
                self.draw_toast_stack(qh);
                return;
            }
        }
        if let Some(pm) = &mut self.popup_menu {
            if layer.wl_surface() == pm.layer.wl_surface() {
                if configure.new_size.0 > 0 {
                    pm.width = configure.new_size.0;
                }
                if configure.new_size.1 > 0 {
                    pm.height = configure.new_size.1;
                }
                pm.configured = true;
                pm.dirty = true;
                self.draw_popup_menu(qh);
                return;
            }
        }
        if let Some(tt) = &mut self.tooltip {
            if layer.wl_surface() == tt.layer.wl_surface() {
                if configure.new_size.0 > 0 {
                    tt.width = configure.new_size.0;
                }
                if configure.new_size.1 > 0 {
                    tt.height = configure.new_size.1;
                }
                tt.configured = true;
                tt.dirty = true;
                self.draw_tooltip(qh);
            }
        }
        if let Some(osd) = &mut self.osd {
            if layer.wl_surface() == osd.layer.wl_surface() {
                if configure.new_size.0 > 0 {
                    osd.width = configure.new_size.0;
                }
                if configure.new_size.1 > 0 {
                    osd.height = configure.new_size.1;
                }
                osd.configured = true;
                osd.dirty = true;
                self.draw_osd(qh);
            }
        }
    }
}

impl SeatHandler for ShellApp {
    fn seat_state(&mut self) -> &mut SeatState {
        &mut self.seat_state
    }

    fn new_seat(&mut self, _conn: &Connection, _qh: &QueueHandle<Self>, _seat: wl_seat::WlSeat) {}

    fn new_capability(
        &mut self,
        _conn: &Connection,
        qh: &QueueHandle<Self>,
        seat: wl_seat::WlSeat,
        capability: Capability,
    ) {
        if capability == Capability::Pointer && self.pointer.is_none() {
            if let Ok(pointer) = self.seat_state.get_pointer(qh, &seat) {
                self.pointer = Some(pointer);
            }
        }
        if capability == Capability::Keyboard && self.keyboard.is_none() {
            if let Ok(keyboard) = self.seat_state.get_keyboard(qh, &seat, None) {
                self.keyboard = Some(keyboard);
            }
        }
    }

    fn remove_capability(
        &mut self,
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
        _seat: wl_seat::WlSeat,
        capability: Capability,
    ) {
        if capability == Capability::Pointer {
            if let Some(p) = self.pointer.take() {
                p.release();
            }
        }
        if capability == Capability::Keyboard {
            if let Some(k) = self.keyboard.take() {
                k.release();
            }
        }
    }

    fn remove_seat(&mut self, _conn: &Connection, _qh: &QueueHandle<Self>, _seat: wl_seat::WlSeat) {}
}

impl KeyboardHandler for ShellApp {
    fn enter(
        &mut self,
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
        _keyboard: &wl_keyboard::WlKeyboard,
        _surface: &wl_surface::WlSurface,
        _serial: u32,
        _raw: &[u32],
        _keysyms: &[Keysym],
    ) {
    }

    fn leave(
        &mut self,
        _conn: &Connection,
        qh: &QueueHandle<Self>,
        _keyboard: &wl_keyboard::WlKeyboard,
        surface: &wl_surface::WlSurface,
        _serial: u32,
    ) {
        let is_overlay = self
            .overlay
            .as_ref()
            .map(|o| o.layer.wl_surface() == surface)
            .unwrap_or(false);
        self.key_repeater.clear();
        if is_overlay {
            self.close_overlay();
            self.draw_dirty(qh);
        }
        let is_qs = self
            .quick_settings
            .as_ref()
            .map(|q| q.layer.wl_surface() == surface)
            .unwrap_or(false);
        if is_qs {
            self.close_quick_settings();
            self.draw_dirty(qh);
        }
        let is_cal = self
            .calendar
            .as_ref()
            .map(|c| c.layer.wl_surface() == surface)
            .unwrap_or(false);
        if is_cal {
            self.close_calendar();
            self.draw_dirty(qh);
        }
        let is_pm = self
            .popup_menu
            .as_ref()
            .map(|p| p.layer.wl_surface() == surface)
            .unwrap_or(false);
        if is_pm {
            self.close_popup_menu();
            self.draw_dirty(qh);
        }
    }

    fn press_key(
        &mut self,
        _conn: &Connection,
        qh: &QueueHandle<Self>,
        _keyboard: &wl_keyboard::WlKeyboard,
        _serial: u32,
        event: KeyEvent,
    ) {
        if self.popup_menu.is_some() {
            match event.keysym {
                Keysym::Escape => {
                    self.close_popup_menu();
                    self.draw_dirty(qh);
                }
                Keysym::Down | Keysym::Tab => {
                    if let Some(pm) = &mut self.popup_menu {
                        pm.state.move_selection(if self.modifiers.shift { -1 } else { 1 });
                        pm.dirty = true;
                    }
                    self.draw_dirty(qh);
                }
                Keysym::ISO_Left_Tab | Keysym::Up => {
                    if let Some(pm) = &mut self.popup_menu {
                        pm.state.move_selection(-1);
                        pm.dirty = true;
                    }
                    self.draw_dirty(qh);
                }
                Keysym::Home => {
                    if let Some(pm) = &mut self.popup_menu {
                        pm.state.select_edge(true);
                        pm.dirty = true;
                    }
                    self.draw_dirty(qh);
                }
                Keysym::End => {
                    if let Some(pm) = &mut self.popup_menu {
                        pm.state.select_edge(false);
                        pm.dirty = true;
                    }
                    self.draw_dirty(qh);
                }
                Keysym::Return | Keysym::KP_Enter => {
                    let act = self.popup_menu.as_ref().and_then(|p| p.state.selected_action());
                    if let Some(action) = act {
                        self.execute_popup_action(action, qh);
                    }
                }
                _ => {}
            }
            return;
        }
        if let Some(qs) = &mut self.quick_settings {
            if qs.state.view == QuickSettingsView::Network && qs.state.net_pw_ssid.is_some() {
                match event.keysym {
                    Keysym::Escape => {
                        qs.state.net_pw_ssid = None;
                        qs.state.net_pw_input.clear();
                        qs.dirty = true;
                    }
                    Keysym::BackSpace => {
                        qs.state.net_pw_input.pop();
                        qs.dirty = true;
                    }
                    Keysym::Return | Keysym::KP_Enter => {
                        if let Some(ssid) = qs.state.net_pw_ssid.take() {
                            let pw = std::mem::take(&mut qs.state.net_pw_input);
                            qs.state.net_loading = true;
                            qs.state.net_status_msg = Some((
                                true,
                                vexel_i18n::tf("shell.quick_settings.net_connecting", &[("ssid", &ssid)]),
                            ));
                            qs.dirty = true;
                            self.sys_worker.connect_wifi(ssid, Some(pw));
                        }
                    }
                    _ => {
                        if let Some(ref utf8) = event.utf8 {
                            for ch in utf8.chars() {
                                if !ch.is_control() && qs.state.net_pw_input.len() < 128 {
                                    qs.state.net_pw_input.push(ch);
                                    qs.dirty = true;
                                }
                            }
                        }
                    }
                }
                self.draw_dirty(qh);
                return;
            }
            if event.keysym == Keysym::Escape {
                if qs.state.view != QuickSettingsView::Main {
                    qs.state.view = QuickSettingsView::Main;
                    qs.state.sub_scroll = 0;
                    qs.dirty = true;
                } else {
                    self.close_quick_settings();
                }
                self.draw_dirty(qh);
            }
            return;
        }
        if self.calendar.is_some() {
            match event.keysym {
                Keysym::Escape => self.close_calendar(),
                Keysym::Left | Keysym::Page_Up => {
                    if let Some(cal) = &mut self.calendar {
                        if self.modifiers.shift {
                            cal.state.prev_year();
                        } else {
                            cal.state.prev_month();
                        }
                        cal.dirty = true;
                    }
                }
                Keysym::Right | Keysym::Page_Down => {
                    if let Some(cal) = &mut self.calendar {
                        if self.modifiers.shift {
                            cal.state.next_year();
                        } else {
                            cal.state.next_month();
                        }
                        cal.dirty = true;
                    }
                }
                Keysym::Up => {
                    if let Some(cal) = &mut self.calendar {
                        cal.state.prev_year();
                        cal.dirty = true;
                    }
                }
                Keysym::Down => {
                    if let Some(cal) = &mut self.calendar {
                        cal.state.next_year();
                        cal.dirty = true;
                    }
                }
                Keysym::Home => {
                    if let Some(cal) = &mut self.calendar {
                        cal.state.jump_today();
                        cal.dirty = true;
                    }
                }
                _ => {}
            }
            self.draw_dirty(qh);
            return;
        }
        if self.overlay.is_none() {
            return;
        }

        match event.keysym {
            Keysym::Escape => {
                self.close_overlay();
                self.draw_dirty(qh);
                return;
            }
            Keysym::Return | Keysym::KP_Enter => {
                let action = self
                    .overlay
                    .as_ref()
                    .and_then(|ov| ov.state.items.get(ov.state.selected))
                    .map(|item| item.action.clone());
                if let Some(act) = action {
                    self.trigger_overlay_action(act, qh);
                }
                return;
            }
            _ => {}
        }

        if self.apply_overlay_key(event.keysym, event.utf8.as_deref(), qh) {
            self.key_repeater.on_press((event.raw_code, event.keysym, event.utf8));
        }
    }

    fn release_key(
        &mut self,
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
        _keyboard: &wl_keyboard::WlKeyboard,
        _serial: u32,
        event: KeyEvent,
    ) {
        self.key_repeater.on_release_if(|(code, _, _)| *code == event.raw_code);
    }

    fn update_modifiers(
        &mut self,
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
        _keyboard: &wl_keyboard::WlKeyboard,
        _serial: u32,
        modifiers: Modifiers,
        _layout: u32,
    ) {
        self.modifiers = modifiers;
    }
}

impl PointerHandler for ShellApp {
    fn pointer_frame(
        &mut self,
        _conn: &Connection,
        qh: &QueueHandle<Self>,
        _pointer: &wl_pointer::WlPointer,
        events: &[PointerEvent],
    ) {
        for event in events {
            let is_cal = self
                .calendar
                .as_ref()
                .map(|c| c.layer.wl_surface() == &event.surface)
                .unwrap_or(false);

            if is_cal {
                match event.kind {
                    PointerEventKind::Enter { .. } | PointerEventKind::Motion { .. } => {
                        if let Some(cal) = &mut self.calendar {
                            let next = cal.state.hit_test(event.position.0, event.position.1);
                            if next != cal.state.hovered {
                                cal.state.hovered = next;
                                cal.dirty = true;
                            }
                        }
                    }
                    PointerEventKind::Leave { .. } => {
                        if let Some(cal) = &mut self.calendar {
                            if cal.state.hovered.is_some() {
                                cal.state.hovered = None;
                                cal.dirty = true;
                            }
                        }
                    }
                    PointerEventKind::Press { button: BTN_LEFT, .. } => {
                        let hit = self
                            .calendar
                            .as_ref()
                            .and_then(|c| c.state.hit_test(event.position.0, event.position.1));
                        match hit {
                            Some(CalendarHit::PrevMonth) => {
                                if let Some(cal) = &mut self.calendar {
                                    cal.state.prev_month();
                                    cal.dirty = true;
                                }
                            }
                            Some(CalendarHit::NextMonth) => {
                                if let Some(cal) = &mut self.calendar {
                                    cal.state.next_month();
                                    cal.dirty = true;
                                }
                            }
                            Some(CalendarHit::Today) => {
                                if let Some(cal) = &mut self.calendar {
                                    cal.state.jump_today();
                                    cal.dirty = true;
                                }
                            }
                            Some(CalendarHit::OpenDateTimeSettings) => {
                                self.close_calendar();
                                ipc_client::spawn("vexel-settings --page time");
                            }
                            Some(CalendarHit::Close) => self.close_calendar(),
                            None => {}
                        }
                    }
                    PointerEventKind::Axis { vertical, .. } => {
                        let steps = self.consume_scroll_steps(vertical);
                        if steps != 0 {
                            if let Some(cal) = &mut self.calendar {
                                for _ in 0..steps.abs().min(6) {
                                    if steps > 0 {
                                        cal.state.next_month();
                                    } else {
                                        cal.state.prev_month();
                                    }
                                }
                                cal.dirty = true;
                            }
                        }
                    }
                    _ => {}
                }
                continue;
            }

            let is_qs = self
                .quick_settings
                .as_ref()
                .map(|q| q.layer.wl_surface() == &event.surface)
                .unwrap_or(false);

            if is_qs {
                match event.kind {
                    PointerEventKind::Enter { .. } | PointerEventKind::Motion { .. } => {
                        let (dragging_vol, dragging_br) = self
                            .quick_settings
                            .as_ref()
                            .map(|q| (q.state.dragging_volume, q.state.dragging_brightness))
                            .unwrap_or((false, false));
                        if dragging_vol {
                            if let Some(pct) = self
                                .quick_settings
                                .as_ref()
                                .and_then(|q| q.state.volume_pct_from_x(event.position.0))
                            {
                                if pct != self.system_status.volume_pct {
                                    self.system_status.volume_pct = pct;
                                    self.system_status.muted = false;
                                    self.sys_worker.set_volume(pct);
                                    self.sync_taskbar_status_fields();
                                    if let Some(qs) = &mut self.quick_settings {
                                        qs.dirty = true;
                                    }
                                }
                            }
                        } else if dragging_br {
                            if let Some(pct) = self
                                .quick_settings
                                .as_ref()
                                .and_then(|q| q.state.brightness_pct_from_x(event.position.0))
                            {
                                if self.system_status.brightness_pct != Some(pct) {
                                    self.system_status.brightness_pct = Some(pct);
                                    self.sys_worker.set_brightness(pct);
                                    if let Some(qs) = &mut self.quick_settings {
                                        qs.dirty = true;
                                    }
                                }
                            }
                        } else if let Some(qs) = &mut self.quick_settings {
                            let next = qs.state.hit_test(event.position.0, event.position.1);
                            if next != qs.state.hovered {
                                qs.state.hovered = next;
                                qs.dirty = true;
                            }
                        }
                    }
                    PointerEventKind::Leave { .. } => {
                        if let Some(qs) = &mut self.quick_settings {
                            qs.state.dragging_volume = false;
                            qs.state.dragging_brightness = false;
                            if qs.state.hovered.is_some() {
                                qs.state.hovered = None;
                                qs.dirty = true;
                            }
                        }
                    }
                    PointerEventKind::Release { button: BTN_LEFT, .. } => {
                        if let Some(qs) = &mut self.quick_settings {
                            qs.state.dragging_volume = false;
                            qs.state.dragging_brightness = false;
                        }
                    }
                    PointerEventKind::Press { button: BTN_LEFT, .. } => {
                        let hit = self
                            .quick_settings
                            .as_ref()
                            .and_then(|q| q.state.hit_test(event.position.0, event.position.1));
                        match hit {
                            Some(QuickSettingsHit::Close) => self.close_quick_settings(),
                            Some(QuickSettingsHit::BackToMain) => {
                                if let Some(qs) = &mut self.quick_settings {
                                    qs.state.view = QuickSettingsView::Main;
                                    qs.state.sub_scroll = 0;
                                    qs.state.net_pw_ssid = None;
                                    qs.state.net_pw_input.clear();
                                    qs.dirty = true;
                                }
                            }
                            Some(QuickSettingsHit::OpenSubView(view)) => {
                                if let Some(qs) = &mut self.quick_settings {
                                    qs.state.view = view;
                                    qs.state.sub_scroll = 0;
                                    qs.state.hovered = None;
                                    if view == QuickSettingsView::Network {
                                        qs.state.net_loading = true;
                                        qs.state.net_status_msg = None;
                                        self.sys_worker.refresh_network(false);
                                    } else if view == QuickSettingsView::Bluetooth {
                                        qs.state.bt_loading = true;
                                        qs.state.bt_status_msg = None;
                                        self.sys_worker.refresh_bluetooth(false);
                                    } else if view == QuickSettingsView::Audio {
                                        qs.state.audio_loading = true;
                                        self.sys_worker.refresh_audio_devices();
                                    }
                                    qs.dirty = true;
                                }
                            }
                            Some(QuickSettingsHit::OpenSettings) => {
                                self.close_quick_settings();
                                ipc_client::spawn("vexel-settings");
                            }
                            Some(QuickSettingsHit::OpenSettingsPage(page)) => {
                                self.close_quick_settings();
                                ipc_client::spawn(&format!("vexel-settings --page {page}"));
                            }
                            Some(QuickSettingsHit::ToggleMute) => {
                                self.sys_worker.toggle_mute();
                                self.system_status.muted = !self.system_status.muted;
                                self.sync_taskbar_status_fields();
                                if let Some(qs) = &mut self.quick_settings {
                                    qs.dirty = true;
                                }
                            }
                            Some(QuickSettingsHit::ToggleWifi) => {
                                let in_net_subview = self
                                    .quick_settings
                                    .as_ref()
                                    .map(|q| q.state.view == QuickSettingsView::Network)
                                    .unwrap_or(false);
                                if !in_net_subview
                                    && (self.system_status.net_kind == NetKind::Ethernet
                                        || (self.system_status.net_kind == NetKind::Offline
                                            && self.system_status.wifi_enabled))
                                {
                                    // Ethernet active, or Wi-Fi is ON but disconnected -> open Network sub-view
                                    if let Some(qs) = &mut self.quick_settings {
                                        qs.state.view = QuickSettingsView::Network;
                                        qs.state.sub_scroll = 0;
                                        qs.state.net_loading = true;
                                        qs.state.net_status_msg = None;
                                        qs.dirty = true;
                                    }
                                    self.sys_worker.refresh_network(false);
                                } else {
                                    let next = !self.system_status.wifi_enabled;
                                    self.sys_worker.toggle_wifi(self.system_status.wifi_enabled);
                                    self.system_status.wifi_enabled = next;
                                    if let Some(qs) = &mut self.quick_settings {
                                        qs.state.net_snapshot.wifi_enabled = next;
                                        if in_net_subview {
                                            qs.state.net_loading = true;
                                            self.sys_worker.refresh_network(false);
                                        }
                                        qs.dirty = true;
                                    }
                                }
                            }
                            Some(QuickSettingsHit::NetRescan) => {
                                if let Some(qs) = &mut self.quick_settings {
                                    qs.state.net_loading = true;
                                    qs.state.net_status_msg = None;
                                    qs.dirty = true;
                                }
                                self.sys_worker.refresh_network(true);
                            }
                            Some(QuickSettingsHit::NetConnectWifi(idx)) => {
                                let net_opt = self
                                    .quick_settings
                                    .as_ref()
                                    .and_then(|q| q.state.net_snapshot.wifi_networks.get(idx).cloned());
                                if let Some(net) = net_opt {
                                    if net.in_use {
                                        if let Some(dev) = self
                                            .quick_settings
                                            .as_ref()
                                            .and_then(|q| q.state.net_snapshot.wifi_device.clone())
                                        {
                                            if let Some(qs) = &mut self.quick_settings {
                                                qs.state.net_loading = true;
                                                qs.dirty = true;
                                            }
                                            self.sys_worker.disconnect_net_device(dev);
                                        }
                                    } else if net.saved || !net.is_secured() {
                                        if let Some(qs) = &mut self.quick_settings {
                                            qs.state.net_pw_ssid = None;
                                            qs.state.net_pw_input.clear();
                                            qs.state.net_loading = true;
                                            qs.state.net_status_msg = Some((
                                                true,
                                                vexel_i18n::tf(
                                                    "shell.quick_settings.net_connecting",
                                                    &[("ssid", &net.ssid)],
                                                ),
                                            ));
                                            qs.dirty = true;
                                        }
                                        self.sys_worker.connect_wifi(net.ssid, None);
                                    } else if let Some(qs) = &mut self.quick_settings {
                                        qs.state.net_pw_ssid = Some(net.ssid);
                                        qs.state.net_pw_input.clear();
                                        qs.state.net_pw_reveal = false;
                                        qs.state.net_status_msg = None;
                                        qs.dirty = true;
                                    }
                                }
                            }
                            Some(QuickSettingsHit::NetDisconnectDevice(dev)) => {
                                if let Some(qs) = &mut self.quick_settings {
                                    qs.state.net_loading = true;
                                    qs.dirty = true;
                                }
                                self.sys_worker.disconnect_net_device(dev);
                            }
                            Some(QuickSettingsHit::NetToggleVpn(uuid, active)) => {
                                if let Some(qs) = &mut self.quick_settings {
                                    qs.state.net_loading = true;
                                    qs.dirty = true;
                                }
                                self.sys_worker.toggle_vpn(uuid, active);
                            }
                            Some(QuickSettingsHit::NetPwSubmit) => {
                                if let Some(qs) = &mut self.quick_settings {
                                    if let Some(ssid) = qs.state.net_pw_ssid.take() {
                                        let pw = std::mem::take(&mut qs.state.net_pw_input);
                                        qs.state.net_loading = true;
                                        qs.state.net_status_msg = Some((
                                            true,
                                            vexel_i18n::tf(
                                                "shell.quick_settings.net_connecting",
                                                &[("ssid", &ssid)],
                                            ),
                                        ));
                                        qs.dirty = true;
                                        self.sys_worker.connect_wifi(ssid, Some(pw));
                                    }
                                }
                            }
                            Some(QuickSettingsHit::NetPwCancel) => {
                                if let Some(qs) = &mut self.quick_settings {
                                    qs.state.net_pw_ssid = None;
                                    qs.state.net_pw_input.clear();
                                    qs.dirty = true;
                                }
                            }
                            Some(QuickSettingsHit::NetPwToggleReveal) => {
                                if let Some(qs) = &mut self.quick_settings {
                                    qs.state.net_pw_reveal = !qs.state.net_pw_reveal;
                                    qs.dirty = true;
                                }
                            }
                            Some(QuickSettingsHit::ToggleDnd) => {
                                self.notifications.dnd = !self.notifications.dnd;
                                self.sync_taskbar_status_fields();
                                if let Some(qs) = &mut self.quick_settings {
                                    qs.dirty = true;
                                }
                            }
                            Some(QuickSettingsHit::ToggleNightLight) => {
                                let next = !self.night_light_enabled;
                                if let Some(info) = ipc_client::set_night_light(next, None) {
                                    self.night_light_enabled = info.enabled;
                                    self.night_light_temp_k = info.temp_k;
                                } else {
                                    self.night_light_enabled = next;
                                }
                                if let Some(qs) = &mut self.quick_settings {
                                    qs.dirty = true;
                                }
                            }
                            Some(QuickSettingsHit::ToggleBluetooth) => {
                                let cur = self.system_status.bluetooth.powered;
                                self.sys_worker.toggle_bluetooth(cur);
                                self.system_status.bluetooth.powered = !cur;
                                if cur {
                                    self.system_status.bluetooth.connected_name = None;
                                }
                                if let Some(qs) = &mut self.quick_settings {
                                    qs.state.bt_snapshot.powered = !cur;
                                    if qs.state.view == QuickSettingsView::Bluetooth {
                                        qs.state.bt_loading = true;
                                        self.sys_worker.refresh_bluetooth(false);
                                    }
                                    qs.dirty = true;
                                }
                            }
                            Some(QuickSettingsHit::BtRescan) => {
                                if let Some(qs) = &mut self.quick_settings {
                                    qs.state.bt_loading = true;
                                    qs.state.bt_status_msg = None;
                                    qs.dirty = true;
                                }
                                self.sys_worker.refresh_bluetooth(true);
                            }
                            Some(QuickSettingsHit::BtDeviceAction(idx)) => {
                                let dev_opt = self
                                    .quick_settings
                                    .as_ref()
                                    .and_then(|q| q.state.bt_snapshot.devices.get(idx).cloned());
                                if let Some(dev) = dev_opt {
                                    if let Some(qs) = &mut self.quick_settings {
                                        qs.state.bt_loading = true;
                                        qs.dirty = true;
                                    }
                                    if dev.connected {
                                        self.sys_worker.disconnect_bt(dev.mac);
                                    } else if dev.paired {
                                        self.sys_worker.connect_bt(dev.mac);
                                    } else {
                                        self.sys_worker.pair_bt(dev.mac);
                                    }
                                }
                            }
                            Some(QuickSettingsHit::AudioRefresh) => {
                                if let Some(qs) = &mut self.quick_settings {
                                    qs.state.audio_loading = true;
                                    qs.dirty = true;
                                }
                                self.sys_worker.refresh_audio_devices();
                            }
                            Some(QuickSettingsHit::AudioSelectSink(name)) => {
                                if let Some(qs) = &mut self.quick_settings {
                                    qs.state.audio_loading = true;
                                    qs.dirty = true;
                                }
                                self.sys_worker.set_default_sink(name);
                            }
                            Some(QuickSettingsHit::AudioSelectSource(name)) => {
                                if let Some(qs) = &mut self.quick_settings {
                                    qs.state.audio_loading = true;
                                    qs.dirty = true;
                                }
                                self.sys_worker.set_default_source(name);
                            }
                            Some(QuickSettingsHit::AudioToggleMicMute) => {
                                self.sys_worker.toggle_mic_mute();
                                self.sys_worker.refresh_audio_devices();
                            }
                            Some(QuickSettingsHit::MediaPrev) => {
                                self.sys_worker.media_control("previous");
                            }
                            Some(QuickSettingsHit::MediaPlayPause) => {
                                self.sys_worker.media_control("play-pause");
                                if let Some(ref mut media) = self.system_status.media {
                                    media.playing = !media.playing;
                                }
                                if let Some(qs) = &mut self.quick_settings {
                                    qs.dirty = true;
                                }
                            }
                            Some(QuickSettingsHit::MediaNext) => {
                                self.sys_worker.media_control("next");
                            }
                            Some(QuickSettingsHit::VolumeSlider) => {
                                if let Some(qs) = &mut self.quick_settings {
                                    qs.state.dragging_volume = true;
                                }
                                if let Some(pct) = self
                                    .quick_settings
                                    .as_ref()
                                    .and_then(|q| q.state.volume_pct_from_x(event.position.0))
                                {
                                    self.system_status.volume_pct = pct;
                                    self.system_status.muted = false;
                                    self.sys_worker.set_volume(pct);
                                    self.sync_taskbar_status_fields();
                                    if let Some(qs) = &mut self.quick_settings {
                                        qs.dirty = true;
                                    }
                                }
                            }
                            Some(QuickSettingsHit::BrightnessSlider) => {
                                if let Some(qs) = &mut self.quick_settings {
                                    qs.state.dragging_brightness = true;
                                }
                                if let Some(pct) = self
                                    .quick_settings
                                    .as_ref()
                                    .and_then(|q| q.state.brightness_pct_from_x(event.position.0))
                                {
                                    self.system_status.brightness_pct = Some(pct);
                                    self.sys_worker.set_brightness(pct);
                                    if let Some(qs) = &mut self.quick_settings {
                                        qs.dirty = true;
                                    }
                                }
                            }
                            Some(QuickSettingsHit::SetScale(pct)) => {
                                ipc_client::set_scale((pct as f32) / 100.0);
                                self.sync_theme_from_wm();
                                self.sync_from_wm();
                            }
                            Some(QuickSettingsHit::SetPowerProfile(prof)) => {
                                self.system_status.power_profile = Some(prof);
                                self.sys_worker.set_power_profile(prof);
                                if let Some(qs) = &mut self.quick_settings {
                                    qs.dirty = true;
                                }
                            }
                            Some(QuickSettingsHit::ClearNotifications) => {
                                self.notifications.clear_all();
                                self.sync_taskbar_status_fields();
                                self.sync_toast_surface(qh);
                                if let Some(qs) = &mut self.quick_settings {
                                    qs.dirty = true;
                                }
                            }
                            Some(QuickSettingsHit::DismissNotification(id)) => {
                                if let Some(cmd) = self.notifications.action_cmd_for(id) {
                                    self.notifications.close(id);
                                    self.sync_taskbar_status_fields();
                                    self.sync_toast_surface(qh);
                                    self.close_quick_settings();
                                    ipc_client::spawn(&cmd);
                                } else {
                                    self.notifications.close(id);
                                    self.sync_taskbar_status_fields();
                                    self.sync_toast_surface(qh);
                                    if let Some(qs) = &mut self.quick_settings {
                                        qs.dirty = true;
                                    }
                                }
                            }
                            None => {}
                        }
                    }
                    PointerEventKind::Axis { vertical, .. } => {
                        let steps = self.consume_scroll_steps(vertical);
                        if steps != 0 {
                            let step: i32 = -5 * steps.clamp(-4, 4);
                            let hit = self
                                .quick_settings
                                .as_ref()
                                .and_then(|q| q.state.hit_test(event.position.0, event.position.1));
                            let over_notifs = self
                                .quick_settings
                                .as_ref()
                                .map(|q| q.state.is_over_notifications(event.position.0, event.position.1))
                                .unwrap_or(false);
                            if matches!(hit, Some(QuickSettingsHit::VolumeSlider)) {
                                let next = (self.system_status.volume_pct as i32 + step).clamp(0, 100) as u8;
                                self.system_status.volume_pct = next;
                                self.system_status.muted = false;
                                self.sys_worker.set_volume(next);
                                self.sync_taskbar_status_fields();
                                if let Some(qs) = &mut self.quick_settings {
                                    qs.dirty = true;
                                }
                            } else if matches!(hit, Some(QuickSettingsHit::BrightnessSlider)) {
                                if let Some(cur) = self.system_status.brightness_pct {
                                    let next = (cur as i32 + step).clamp(5, 100) as u8;
                                    self.system_status.brightness_pct = Some(next);
                                    self.sys_worker.set_brightness(next);
                                    if let Some(qs) = &mut self.quick_settings {
                                        qs.dirty = true;
                                    }
                                }
                            } else if over_notifs {
                                let delta = steps.clamp(-4, 4) as isize;
                                if let Some(qs) = &mut self.quick_settings {
                                    match qs.state.view {
                                        QuickSettingsView::Main => {
                                            let total = self.notifications.items.len();
                                            qs.state.scroll_notifications(delta, total);
                                        }
                                        QuickSettingsView::Network => {
                                            let total = qs.state.net_snapshot.wifi_networks.len();
                                            qs.state.scroll_sublist(delta, total, 5);
                                        }
                                        QuickSettingsView::Bluetooth => {
                                            let total = qs.state.bt_snapshot.devices.len();
                                            qs.state.scroll_sublist(delta, total, 6);
                                        }
                                        QuickSettingsView::Audio => {}
                                    }
                                    qs.dirty = true;
                                }
                            }
                        }
                    }
                    _ => {}
                }
                continue;
            }

            let is_toast = self
                .toast_stack
                .as_ref()
                .map(|t| t.layer.wl_surface() == &event.surface)
                .unwrap_or(false);

            if is_toast {
                match event.kind {
                    PointerEventKind::Enter { .. } | PointerEventKind::Motion { .. } => {
                        self.notifications.hovered_toast_id = self
                            .notifications
                            .hit_test_toast(event.position.0, event.position.1)
                            .map(ToastHit::id);
                    }
                    PointerEventKind::Leave { .. } => {
                        self.notifications.hovered_toast_id = None;
                    }
                    PointerEventKind::Press { button: BTN_LEFT, .. } => {
                        if let Some(hit) = self
                            .notifications
                            .hit_test_toast(event.position.0, event.position.1)
                        {
                            match hit {
                                ToastHit::Action(id) => {
                                    let cmd = self.notifications.action_cmd_for(id);
                                    self.notifications.close(id);
                                    self.notifications.hovered_toast_id = None;
                                    self.sync_taskbar_status_fields();
                                    self.sync_toast_surface(qh);
                                    if let Some(cmd) = cmd {
                                        ipc_client::spawn(&cmd);
                                    }
                                }
                                ToastHit::Dismiss(id) => {
                                    self.notifications.dismiss_toast(id);
                                    self.notifications.hovered_toast_id = None;
                                    self.sync_toast_surface(qh);
                                }
                            }
                        }
                    }
                    PointerEventKind::Press { button: BTN_MIDDLE, .. } => {
                        if let Some(hit) = self
                            .notifications
                            .hit_test_toast(event.position.0, event.position.1)
                        {
                            self.notifications.close(hit.id());
                            self.notifications.hovered_toast_id = None;
                            self.sync_taskbar_status_fields();
                            self.sync_toast_surface(qh);
                        }
                    }
                    _ => {}
                }
                continue;
            }

            let is_popup_menu = self
                .popup_menu
                .as_ref()
                .map(|p| p.layer.wl_surface() == &event.surface)
                .unwrap_or(false);

            if is_popup_menu {
                match event.kind {
                    PointerEventKind::Enter { .. } | PointerEventKind::Motion { .. } => {
                        if let Some(pm) = &mut self.popup_menu {
                            let next = pm.state.hit_test(event.position.0, event.position.1);
                            if next != pm.state.hovered {
                                pm.state.hovered = next;
                                pm.dirty = true;
                            }
                        }
                    }
                    PointerEventKind::Leave { .. } => {
                        if let Some(pm) = &mut self.popup_menu {
                            if pm.state.hovered.is_some() {
                                pm.state.hovered = None;
                                pm.dirty = true;
                            }
                        }
                    }
                    PointerEventKind::Press { button: BTN_LEFT, .. } => {
                        let act = self.popup_menu.as_ref().and_then(|pm| {
                            let idx = pm.state.hit_test(event.position.0, event.position.1)?;
                            match pm.state.entries.get(idx) {
                                Some(PopupMenuEntry::Item {
                                    enabled: true,
                                    action,
                                    ..
                                }) => Some(action.clone()),
                                _ => None,
                            }
                        });
                        if let Some(action) = act {
                            self.execute_popup_action(action, qh);
                        } else {
                            self.close_popup_menu();
                        }
                    }
                    PointerEventKind::Press { button: BTN_RIGHT, .. } => {
                        self.close_popup_menu();
                    }
                    PointerEventKind::Axis { vertical, .. } => {
                        let steps = self.consume_scroll_steps(vertical);
                        if steps != 0 {
                            if let Some(pm) = &mut self.popup_menu {
                                pm.state.scroll_by((steps.clamp(-4, 4) * 2) as isize);
                                pm.dirty = true;
                            }
                        }
                    }
                    _ => {}
                }
                continue;
            }

            let is_overlay = self
                .overlay
                .as_ref()
                .map(|o| o.layer.wl_surface() == &event.surface)
                .unwrap_or(false);

            if is_overlay {
                match event.kind {
                    PointerEventKind::Enter { .. } | PointerEventKind::Motion { .. } => {
                        if let Some(mut drag) = self.start_menu_drag.take() {
                            let dx = event.position.0 - drag.start_pos.0;
                            let dy = event.position.1 - drag.start_pos.1;
                            if !drag.active && (dx * dx + dy * dy).sqrt() >= DRAG_THRESHOLD_PX {
                                drag.active = true;
                                if let Some(ov) = &mut self.overlay {
                                    ov.state.dragging_item = Some(drag.item_idx);
                                    ov.dirty = true;
                                }
                            }
                            if drag.active {
                                let ov_h = self.overlay.as_ref().map(|o| o.height).unwrap_or(0);
                                let bar_x = event.position.0 + 6.0;
                                let bar_y = event.position.1 - (ov_h as f64 + 6.0);
                                let mut next_target = None;
                                if let Some(b_idx) = self.overlay_target_bar_index() {
                                    let bar_h = self.bars[b_idx].height;
                                    let insert_idx = self.bars[b_idx]
                                        .taskbar
                                        .hit_pinned_drop_zone(bar_x, bar_y, bar_h);
                                    next_target = insert_idx.map(|ins| (b_idx, ins));
                                    let next_vis = Some(TaskbarDragVisual::ExternalPin {
                                        label: drag.name.clone(),
                                        insert_idx,
                                    });
                                    for (i, bar) in self.bars.iter_mut().enumerate() {
                                        let want = if i == b_idx { next_vis.clone() } else { None };
                                        if bar.taskbar.drag_visual != want {
                                            bar.taskbar.drag_visual = want;
                                            bar.dirty = true;
                                        }
                                    }
                                }
                                drag.drop_target = next_target;
                            }
                            self.start_menu_drag = Some(drag);
                        } else if let Some(ov) = &mut self.overlay {
                            if let Some(idx) = ov.state.hit_test_item(event.position.0, event.position.1) {
                                if ov.state.selected != idx
                                    || ov.state.hovered_right.is_some()
                                    || ov.state.hovered_power.is_some()
                                {
                                    ov.state.selected = idx;
                                    ov.state.hovered_right = None;
                                    ov.state.hovered_power = None;
                                    ov.dirty = true;
                                }
                            } else if let Some(p_idx) = ov.state.hit_test_power(event.position.0, event.position.1) {
                                if ov.state.hovered_power != Some(p_idx) || ov.state.hovered_right.is_some() {
                                    ov.state.hovered_power = Some(p_idx);
                                    ov.state.hovered_right = None;
                                    ov.dirty = true;
                                }
                            } else {
                                let r_idx = ov.state.hit_test_right(event.position.0, event.position.1);
                                if r_idx != ov.state.hovered_right || ov.state.hovered_power.is_some() {
                                    ov.state.hovered_right = r_idx;
                                    ov.state.hovered_power = None;
                                    ov.dirty = true;
                                }
                            }
                        }
                    }
                    PointerEventKind::Leave { .. } => {
                        if let Some(ov) = &mut self.overlay {
                            if ov.state.hovered_right.is_some() || ov.state.hovered_power.is_some() {
                                ov.state.hovered_right = None;
                                ov.state.hovered_power = None;
                                ov.dirty = true;
                            }
                        }
                    }
                    PointerEventKind::Axis { vertical, .. } => {
                        let steps = self.consume_scroll_steps(vertical);
                        if steps != 0 {
                            if let Some(ov) = &mut self.overlay {
                                ov.state.scroll_by((steps.clamp(-4, 4) * 2) as isize);
                                ov.dirty = true;
                            }
                        }
                    }
                    PointerEventKind::Press { button: BTN_RIGHT, .. } => {
                        let item_info = self.overlay.as_ref().and_then(|ov| {
                            let idx = ov.state.hit_test_item(event.position.0, event.position.1)?;
                            let item = ov.state.items.get(idx)?;
                            if let crate::overlay::OverlayAction::Spawn(ref exec) = item.action {
                                Some((item.title.clone(), exec.clone(), item.icon_name.clone()))
                            } else {
                                None
                            }
                        });
                        if let Some((name, exec, icon)) = item_info {
                            let pinned = self.is_exec_pinned(&exec);
                            let entry = if pinned {
                                PopupMenuEntry::Item {
                                    label: vexel_i18n::t("shell.menu.unpin_taskbar"),
                                    shortcut: None,
                                    enabled: true,
                                    checked: false,
                                    danger: false,
                                    action: PopupMenuAction::UnpinApp(exec),
                                }
                            } else {
                                PopupMenuEntry::Item {
                                    label: vexel_i18n::t("shell.menu.pin_taskbar"),
                                    shortcut: None,
                                    enabled: true,
                                    checked: false,
                                    danger: false,
                                    action: PopupMenuAction::PinApp { name, exec, icon },
                                }
                            };
                            self.open_popup_menu(
                                vec![entry],
                                event.position.0.round() as i32,
                                None,
                                None,
                                qh,
                            );
                        }
                    }
                    PointerEventKind::Press { button: BTN_LEFT, .. } => {
                        let power_act = self.overlay.as_ref().and_then(|ov| {
                            ov.state
                                .hit_test_power(event.position.0, event.position.1)
                                .and_then(|idx| ov.state.power_items.get(idx))
                                .map(|(_, cmd, _)| crate::overlay::OverlayAction::PowerAction(cmd))
                        });
                        if let Some(act) = power_act {
                            self.trigger_overlay_action(act, qh);
                            continue;
                        }
                        let left_hit = self.overlay.as_ref().and_then(|ov| {
                            let idx = ov.state.hit_test_item(event.position.0, event.position.1)?;
                            let item = ov.state.items.get(idx)?;
                            Some((ov.state.kind, idx, item.title.clone(), item.action.clone()))
                        });
                        if let Some((kind, idx, title, act)) = left_hit {
                            if kind == OverlayKind::StartMenu {
                                if let crate::overlay::OverlayAction::Spawn(exec) = act {
                                    self.start_menu_drag = Some(StartMenuDrag {
                                        item_idx: idx,
                                        name: title,
                                        exec,
                                        start_pos: event.position,
                                        active: false,
                                        drop_target: None,
                                    });
                                    continue;
                                }
                            }
                            self.trigger_overlay_action(act, qh);
                            continue;
                        }
                        let right_act = self.overlay.as_ref().and_then(|ov| {
                            ov.state
                                .hit_test_right(event.position.0, event.position.1)
                                .and_then(|idx| ov.state.right_items.get(idx))
                                .map(|(_, _, a)| a.clone())
                        });
                        if let Some(act) = right_act {
                            self.trigger_overlay_action(act, qh);
                            continue;
                        }
                    }
                    PointerEventKind::Release { button: BTN_LEFT, .. } => {
                        if let Some(drag) = self.start_menu_drag.take() {
                            if let Some(ov) = &mut self.overlay {
                                if ov.state.dragging_item.take().is_some() {
                                    ov.dirty = true;
                                }
                            }
                            self.clear_bar_drag_visuals();
                            if !drag.active {
                                self.trigger_overlay_action(
                                    crate::overlay::OverlayAction::Spawn(drag.exec),
                                    qh,
                                );
                            } else if let Some((_, insert_idx)) = drag.drop_target {
                                let existing = self.find_pinned_index(&drag.exec);
                                if insert_or_move_pinned(
                                    &mut self.pinned_execs,
                                    existing,
                                    drag.exec,
                                    insert_idx,
                                ) {
                                    self.save_pinned_execs();
                                }
                            }
                        }
                    }
                    _ => {}
                }
                continue;
            }

            if let Some(bar_idx) = self
                .bars
                .iter()
                .position(|b| b.layer.wl_surface() == &event.surface)
            {
                match event.kind {
                    PointerEventKind::Enter { .. } | PointerEventKind::Motion { .. } => {
                        if let Some(mut drag) = self.taskbar_drag.take() {
                            match &mut drag {
                                TaskbarDrag::Task {
                                    bar_idx: drag_bar,
                                    win_id,
                                    start_x,
                                    active,
                                } if *drag_bar == bar_idx => {
                                    if !*active
                                        && (event.position.0 - *start_x).abs() >= DRAG_THRESHOLD_PX
                                    {
                                        *active = true;
                                        self.hide_tooltip();
                                        self.close_all_popups();
                                        self.bars[bar_idx].taskbar.drag_visual =
                                            Some(TaskbarDragVisual::Task(*win_id));
                                        self.bars[bar_idx].dirty = true;
                                    }
                                    if *active {
                                        if let Some(target_vis_idx) = self.bars[bar_idx]
                                            .taskbar
                                            .task_drop_index(event.position.0)
                                        {
                                            let vis_ids: Vec<u64> = self.bars[bar_idx]
                                                .taskbar
                                                .task_rects
                                                .iter()
                                                .map(|(id, _)| *id)
                                                .collect();
                                            if reorder_visible_window(
                                                &mut self.window_order,
                                                &vis_ids,
                                                *win_id,
                                                target_vis_idx,
                                            ) {
                                                sync_window_order(
                                                    &mut self.window_order,
                                                    &mut self.all_windows,
                                                );
                                                self.apply_window_filters();
                                                self.bars[bar_idx].dirty = true;
                                            }
                                        }
                                    }
                                }
                                TaskbarDrag::Pinned {
                                    bar_idx: drag_bar,
                                    idx,
                                    start_x,
                                    active,
                                } if *drag_bar == bar_idx => {
                                    if !*active
                                        && (event.position.0 - *start_x).abs() >= DRAG_THRESHOLD_PX
                                    {
                                        *active = true;
                                        self.hide_tooltip();
                                        self.close_all_popups();
                                        self.bars[bar_idx].taskbar.drag_visual =
                                            Some(TaskbarDragVisual::Pinned(*idx));
                                        self.bars[bar_idx].dirty = true;
                                    }
                                    if *active {
                                        if let Some(target_idx) = self.bars[bar_idx]
                                            .taskbar
                                            .pinned_reorder_index(event.position.0)
                                        {
                                            if target_idx != *idx
                                                && *idx < self.pinned_execs.len()
                                                && target_idx < self.pinned_execs.len()
                                            {
                                                let moved = self.pinned_execs.remove(*idx);
                                                self.pinned_execs.insert(target_idx, moved);
                                                *idx = target_idx;
                                                self.rebuild_pinned_entries();
                                                self.bars[bar_idx].taskbar.drag_visual =
                                                    Some(TaskbarDragVisual::Pinned(target_idx));
                                                self.bars[bar_idx].dirty = true;
                                            }
                                        }
                                    }
                                }
                                _ => {}
                            }
                            self.taskbar_drag = Some(drag);
                        } else {
                            let next = self.bars[bar_idx]
                                .taskbar
                                .hit_test(event.position.0, event.position.1);
                            let bar_out = self.bars[bar_idx].wl_output.clone();
                            if next != self.bars[bar_idx].taskbar.hovered {
                                self.bars[bar_idx].taskbar.hovered = next;
                                self.bars[bar_idx].dirty = true;
                                match next {
                                    Some(TaskbarHit::TrayBtn(idx)) => {
                                        if let Some(item) = self.tray_items.get(idx) {
                                            let lbl = item.display_title();
                                            let ax = event.position.0.round() as i32;
                                            self.show_tooltip(lbl, ax, Some(&bar_out), qh);
                                        }
                                    }
                                    Some(TaskbarHit::PinnedBtn(idx)) => {
                                        if let Some(pin) = self.pinned_apps.get(idx) {
                                            let lbl = pin.name.clone();
                                            let ax = event.position.0.round() as i32;
                                            self.show_tooltip(lbl, ax, Some(&bar_out), qh);
                                        }
                                    }
                                    Some(TaskbarHit::TaskBtn(id)) => {
                                        if let Some(win) = self.all_windows.iter().find(|w| w.id == id) {
                                            let lbl = if !win.title.is_empty() {
                                                win.title.clone()
                                            } else {
                                                win.app_id.clone()
                                            };
                                            let ax = event.position.0.round() as i32;
                                            self.show_tooltip(lbl, ax, Some(&bar_out), qh);
                                        }
                                    }
                                    _ => {
                                        self.hide_tooltip();
                                    }
                                }
                            }
                        }
                    }
                    PointerEventKind::Leave { .. } => {
                        // In Wayland, implicit pointer grab keeps Leave suppressed until button release;
                        // receiving Leave while a drag is still active means release happened off-surface.
                        if let Some(drag) = self.taskbar_drag.take() {
                            self.clear_bar_drag_visuals();
                            if let TaskbarDrag::Pinned { active: true, .. } = drag {
                                self.save_pinned_execs();
                            }
                        }
                        if self.bars[bar_idx].taskbar.hovered.is_some() {
                            self.bars[bar_idx].taskbar.hovered = None;
                            self.bars[bar_idx].dirty = true;
                        }
                        self.hide_tooltip();
                    }
                    PointerEventKind::Press { button, .. } => {
                        self.hide_tooltip();
                        let hit = self.bars[bar_idx]
                            .taskbar
                            .hit_test(event.position.0, event.position.1);
                        let bar_out = self.bars[bar_idx].wl_output.clone();
                        let click_x = event.position.0.round() as i32;
                        match (hit, button) {
                            (Some(TaskbarHit::TaskBtn(id)), BTN_LEFT) => {
                                self.taskbar_drag = Some(TaskbarDrag::Task {
                                    bar_idx,
                                    win_id: id,
                                    start_x: event.position.0,
                                    active: false,
                                });
                            }
                            (Some(TaskbarHit::TaskBtn(id)), BTN_MIDDLE) => {
                                self.close_popup_menu();
                                ipc_client::close_window(id);
                                self.sync_from_wm();
                            }
                            (Some(TaskbarHit::OverflowBtn), BTN_LEFT) => {
                                let overflow = self.bars[bar_idx].taskbar.overflow_windows.clone();
                                if !overflow.is_empty() {
                                    let entries: Vec<PopupMenuEntry> = overflow
                                        .into_iter()
                                        .map(|w| {
                                            let lbl = if !w.title.is_empty() {
                                                w.title
                                            } else {
                                                w.app_id
                                            };
                                            PopupMenuEntry::Item {
                                                label: lbl,
                                                shortcut: None,
                                                enabled: true,
                                                checked: w.focused && !w.minimized,
                                                danger: false,
                                                action: PopupMenuAction::ToggleWindow(w.id),
                                            }
                                        })
                                        .collect();
                                    self.open_popup_menu(entries, click_x, None, Some(&bar_out), qh);
                                }
                            }
                            (Some(TaskbarHit::PinnedBtn(idx)), BTN_LEFT) => {
                                self.taskbar_drag = Some(TaskbarDrag::Pinned {
                                    bar_idx,
                                    idx,
                                    start_x: event.position.0,
                                    active: false,
                                });
                            }
                            (Some(TaskbarHit::PinnedBtn(idx)), BTN_MIDDLE) => {
                                self.close_all_popups();
                                if let Some(pin) = self.pinned_apps.get(idx).cloned() {
                                    ipc_client::spawn(&pin.exec);
                                }
                            }
                            (Some(TaskbarHit::PinnedBtn(idx)), BTN_RIGHT) => {
                                if let Some(pin) = self.pinned_apps.get(idx).cloned() {
                                    let entries = vec![
                                        PopupMenuEntry::Item {
                                            label: vexel_i18n::tf("shell.menu.launch_pinned", &[("name", &pin.name)]),
                                            shortcut: None,
                                            enabled: true,
                                            checked: false,
                                            danger: false,
                                            action: PopupMenuAction::Spawn(pin.exec.clone()),
                                        },
                                        PopupMenuEntry::Separator,
                                        PopupMenuEntry::Item {
                                            label: vexel_i18n::t("shell.menu.unpin_taskbar"),
                                            shortcut: None,
                                            enabled: true,
                                            checked: false,
                                            danger: true,
                                            action: PopupMenuAction::UnpinApp(pin.config_key),
                                        },
                                    ];
                                    self.open_popup_menu(entries, click_x, None, Some(&bar_out), qh);
                                }
                            }
                            (Some(TaskbarHit::TaskBtn(id)), BTN_RIGHT) => {
                                self.open_window_context_menu(id, click_x, None, Some(&bar_out), qh);
                            }
                            (Some(TaskbarHit::StartBtn), BTN_LEFT) => {
                                self.close_popup_menu();
                                self.open_or_toggle_overlay(
                                    OverlayKind::StartMenu,
                                    Some(&bar_out),
                                    qh,
                                );
                            }
                            (Some(TaskbarHit::LauncherBtn), BTN_LEFT) => {
                                self.close_popup_menu();
                                self.open_or_toggle_overlay(
                                    OverlayKind::Launcher,
                                    Some(&bar_out),
                                    qh,
                                );
                            }
                            (Some(TaskbarHit::DesktopBtn(d)), BTN_LEFT) => {
                                self.close_all_popups();
                                ipc_client::switch_desktop(d);
                                self.sync_windows_from_wm();
                            }
                            (Some(TaskbarHit::TrayBtn(idx)), BTN_LEFT) => {
                                self.close_all_popups();
                                if let Some(item) = self.tray_items.get(idx) {
                                    self.tray_worker.activate(
                                        item,
                                        click_x,
                                        event.position.1.round() as i32,
                                    );
                                }
                            }
                            (Some(TaskbarHit::TrayBtn(idx)), BTN_MIDDLE) => {
                                self.close_all_popups();
                                if let Some(item) = self.tray_items.get(idx) {
                                    self.tray_worker.secondary_activate(
                                        item,
                                        click_x,
                                        event.position.1.round() as i32,
                                    );
                                }
                            }
                            (Some(TaskbarHit::TrayBtn(idx)), BTN_RIGHT) => {
                                self.close_all_popups();
                                if let Some(item) = self.tray_items.get(idx) {
                                    self.tray_worker.open_context_menu(
                                        item,
                                        click_x,
                                        click_x,
                                        event.position.1.round() as i32,
                                    );
                                }
                            }
                            (Some(TaskbarHit::TelemetryBtn), BTN_LEFT) => {
                                self.close_all_popups();
                                ipc_client::spawn("vexel-taskmgr --tab vexel");
                            }
                            (Some(TaskbarHit::LayoutBtn), BTN_LEFT) => {
                                self.close_all_popups();
                                if let Some(info) = ipc_client::switch_keyboard_layout() {
                                    let count = info.layouts.len().max(1);
                                    self.kb_layout_short = info.active_short.clone();
                                    self.kb_layout_count = count;
                                    for bar in &mut self.bars {
                                        bar.taskbar.kb_layout_short = info.active_short.clone();
                                        bar.taskbar.kb_layout_count = count;
                                        bar.dirty = true;
                                    }
                                }
                            }
                            (Some(TaskbarHit::QuickSettingsBtn), BTN_LEFT) => {
                                self.close_popup_menu();
                                self.open_or_toggle_quick_settings(Some(&bar_out), qh);
                            }
                            (Some(TaskbarHit::ClockBtn), BTN_LEFT) => {
                                self.close_popup_menu();
                                self.open_or_toggle_calendar(Some(&bar_out), qh);
                            }
                            (Some(TaskbarHit::ShowDesktop), BTN_LEFT) => {
                                self.close_overlay();
                                self.close_quick_settings();
                                self.close_calendar();
                                self.close_popup_menu();
                                ipc_client::show_desktop();
                                self.sync_from_wm();
                            }
                            _ => {
                                self.close_all_popups();
                            }
                        }
                    }
                    PointerEventKind::Release { button: BTN_LEFT, .. } => {
                        if let Some(drag) = self.taskbar_drag.take() {
                            self.clear_bar_drag_visuals();
                            match drag {
                                TaskbarDrag::Task { win_id, active, .. } => {
                                    if !active {
                                        self.close_all_popups();
                                        ipc_client::toggle_window(win_id);
                                        self.sync_from_wm();
                                    }
                                }
                                TaskbarDrag::Pinned { idx, active, .. } => {
                                    if active {
                                        self.save_pinned_execs();
                                    } else {
                                        self.close_all_popups();
                                        if let Some(pin) = self.pinned_apps.get(idx).cloned() {
                                            let bin =
                                                pin.exec.split_whitespace().next().unwrap_or(&pin.exec);
                                            if let Some(win) = self.all_windows.iter().find(|w| {
                                                w.app_id.eq_ignore_ascii_case(bin)
                                                    || w.app_id.eq_ignore_ascii_case(&pin.exec)
                                                    || w.app_id.eq_ignore_ascii_case(&pin.config_key)
                                            }) {
                                                ipc_client::toggle_window(win.id);
                                            } else {
                                                ipc_client::spawn(&pin.exec);
                                            }
                                            self.sync_from_wm();
                                        }
                                    }
                                }
                            }
                        }
                    }
                    PointerEventKind::Axis { vertical, .. } => {
                        let steps = self.consume_scroll_steps(vertical);
                        if steps != 0 {
                            let hit = self.bars[bar_idx]
                                .taskbar
                                .hit_test(event.position.0, event.position.1);
                            match hit {
                                Some(TaskbarHit::QuickSettingsBtn) => {
                                    let cmd = if steps < 0 { "vol_up" } else { "vol_down" };
                                    self.handle_osd_command(cmd, qh);
                                }
                                Some(TaskbarHit::DesktopBtn(_)) => {
                                    let count = self.desktop_state.count.clamp(1, 9) as i16;
                                    let cur = self.desktop_state.active as i16;
                                    let delta = if steps > 0 { 1 } else { -1 };
                                    let next = ((cur - 1 + delta).rem_euclid(count) + 1) as u8;
                                    ipc_client::switch_desktop(next);
                                    self.sync_windows_from_wm();
                                }
                                Some(TaskbarHit::TrayBtn(idx)) => {
                                    if let Some(item) = self.tray_items.get(idx) {
                                        self.tray_worker.scroll(item, if steps < 0 { 15 } else { -15 });
                                    }
                                }
                                Some(TaskbarHit::TaskBtn(id)) => {
                                    let wins = &self.bars[bar_idx].taskbar.windows;
                                    if wins.len() > 1 {
                                        if let Some(pos) = wins.iter().position(|w| w.id == id) {
                                            let next_idx = if steps > 0 {
                                                (pos + 1) % wins.len()
                                            } else {
                                                (pos + wins.len() - 1) % wins.len()
                                            };
                                            let next_id = wins[next_idx].id;
                                            ipc_client::focus_window(next_id);
                                            self.sync_from_wm();
                                        }
                                    }
                                }
                                _ => {}
                            }
                        }
                    }
                    _ => {}
                }
            }
        }

        self.draw_dirty(qh);
    }
}

impl ShmHandler for ShellApp {
    fn shm_state(&mut self) -> &mut Shm {
        &mut self.shm
    }
}

delegate_compositor!(ShellApp);
delegate_output!(ShellApp);
delegate_shm!(ShellApp);
delegate_seat!(ShellApp);
delegate_pointer!(ShellApp);
delegate_keyboard!(ShellApp);
delegate_layer!(ShellApp);
delegate_registry!(ShellApp);

impl ProvidesRegistryState for ShellApp {
    fn registry(&mut self) -> &mut RegistryState {
        &mut self.registry_state
    }
    registry_handlers![OutputState, SeatState];
}

fn load_initial_theme() -> Theme {
    if let Some(theme) = ipc_client::get_theme() {
        return theme;
    }
    if let Ok(theme) = Theme::from_file("themes/catppuccin-frappe.toml") {
        return theme;
    }
    Theme::from_toml_str(include_str!("../../../themes/catppuccin-frappe.toml")).unwrap_or_else(|e| {
        eprintln!("Failed to load built-in fallback theme: {e}");
        std::process::exit(1);
    })
}

fn peer_uid_matches(stream: &std::os::unix::net::UnixStream) -> bool {
    let mut cred = libc::ucred {
        pid: 0,
        uid: u32::MAX,
        gid: u32::MAX,
    };
    let mut len = std::mem::size_of::<libc::ucred>() as libc::socklen_t;
    let rc = unsafe {
        libc::getsockopt(
            stream.as_raw_fd(),
            libc::SOL_SOCKET,
            libc::SO_PEERCRED,
            (&mut cred as *mut libc::ucred).cast(),
            &mut len,
        )
    };
    rc == 0 && cred.uid == unsafe { libc::geteuid() }
}

fn bind_shell_control_socket() -> Option<UnixListener> {
    use std::os::unix::fs::PermissionsExt;
    let path = default_shell_socket_path();
    if path.exists() {
        let _ = fs::remove_file(&path);
    }
    let listener = UnixListener::bind(&path).ok()?;
    let _ = fs::set_permissions(&path, fs::Permissions::from_mode(0o600));
    listener.set_nonblocking(true).ok()?;
    info!(socket = %path.display(), "vexel-shell control socket listening");
    Some(listener)
}

fn drain_control_socket(listener: &UnixListener, app: &mut ShellApp, qh: &QueueHandle<ShellApp>) {
    loop {
        match listener.accept() {
            Ok((stream, _)) => {
                if !peer_uid_matches(&stream) {
                    warn!("rejected vexel-shell control socket connection from mismatched peer UID");
                    continue;
                }
                let _ = stream.set_read_timeout(Some(Duration::from_millis(50)));
                let reader = BufReader::new(stream);
                for line in reader.lines().map_while(Result::ok) {
                    let trimmed = line.trim();
                    if trimmed == "toggle_launcher" {
                        app.open_or_toggle_overlay(OverlayKind::Launcher, None, qh);
                    } else if trimmed == "toggle_emoji" {
                        app.open_or_toggle_overlay(OverlayKind::Emoji, None, qh);
                    } else if trimmed == "toggle_start" {
                        app.open_or_toggle_overlay(OverlayKind::StartMenu, None, qh);
                    } else if trimmed == "toggle_quick_settings" {
                        app.open_or_toggle_quick_settings(None, qh);
                    } else if trimmed == "close_popups" {
                        app.close_overlay();
                        app.close_quick_settings();
                        app.close_calendar();
                        app.close_popup_menu();
                        app.hide_tooltip();
                    } else if trimmed == "apps_changed" {
                        app.apps = scan_desktop_apps();
                        app.icon_loader.clear_cache();
                        app.rebuild_pinned_entries();
                        app.refresh_window_icons();
                        for bar in &mut app.bars {
                            bar.dirty = true;
                        }
                        if let Some(ov) = &mut app.overlay {
                            ov.state.rebuild_items(&app.apps, &app.all_windows);
                            ov.dirty = true;
                        }
                    } else if trimmed == "reload_config" {
                        vexel_i18n::reload();
                        app.apps = scan_desktop_apps();
                        app.icon_loader.clear_cache();
                        app.reload_shell_config();
                        app.refresh_window_icons();
                        let (ct, cd) = local_clock_strings();
                        app.clock_time = ct;
                        app.clock_date = cd;
                        for bar in &mut app.bars {
                            bar.taskbar.clock_time = app.clock_time.clone();
                            bar.taskbar.clock_date = app.clock_date.clone();
                            bar.dirty = true;
                        }
                        if let Some(qs) = &mut app.quick_settings {
                            qs.dirty = true;
                        }
                        if let Some(cal) = &mut app.calendar {
                            cal.dirty = true;
                        }
                        app.sync_theme_from_wm();
                        app.sync_kb_layout_from_wm();
                        app.last_theme_poll = Instant::now();
                    } else if let Some(rest) = trimmed.strip_prefix("locale_changed") {
                        let spec = rest.trim();
                        if spec.is_empty() {
                            vexel_i18n::reload();
                        } else {
                            vexel_i18n::set_locale(spec);
                        }
                        app.apps = scan_desktop_apps();
                        app.rebuild_pinned_entries();
                        let (ct, cd) = local_clock_strings();
                        app.clock_time = ct;
                        app.clock_date = cd;
                        for bar in &mut app.bars {
                            bar.taskbar.clock_time = app.clock_time.clone();
                            bar.taskbar.clock_date = app.clock_date.clone();
                            bar.dirty = true;
                        }
                        if let Some(qs) = &mut app.quick_settings {
                            qs.dirty = true;
                        }
                        if let Some(cal) = &mut app.calendar {
                            cal.dirty = true;
                        }
                    } else if trimmed == "layout_changed" {
                        app.sync_kb_layout_from_wm();
                    } else if trimmed == "nightlight_changed" {
                        if let Some(nl) = ipc_client::get_night_light() {
                            app.night_light_enabled = nl.enabled;
                            app.night_light_temp_k = nl.temp_k;
                            if let Some(qs) = &mut app.quick_settings {
                                qs.dirty = true;
                            }
                        }
                    } else if trimmed == "theme_changed" {
                        app.sync_theme_from_wm();
                        app.last_theme_poll = Instant::now();
                    } else if trimmed == "windows_changed" {
                        app.sync_windows_from_wm();
                        app.last_ipc_poll = Instant::now();
                    } else if let Some(rest) = trimmed.strip_prefix("desktop_menu ") {
                        let mut parts = rest.split_whitespace();
                        if let (Some(xs), Some(ys)) = (parts.next(), parts.next()) {
                            if let (Ok(x), Ok(y)) = (xs.parse::<i32>(), ys.parse::<i32>()) {
                                app.open_desktop_context_menu(x, y, qh);
                            }
                        }
                    } else if let Some(rest) = trimmed.strip_prefix("window_menu ") {
                        let mut parts = rest.split_whitespace();
                        if let (Some(ids), Some(xs), Some(ys)) =
                            (parts.next(), parts.next(), parts.next())
                        {
                            if let (Ok(id), Ok(x), Ok(y)) =
                                (ids.parse::<u64>(), xs.parse::<i32>(), ys.parse::<i32>())
                            {
                                app.sync_windows_from_wm();
                                app.open_window_context_menu(id, x, Some(y), None, qh);
                            }
                        }
                    } else if let Some(rest) = trimmed.strip_prefix("osd ") {
                        app.handle_osd_command(rest.trim(), qh);
                    } else if let Some(rest) = trimmed.strip_prefix("notify_action ") {
                        let parts: Vec<&str> = rest.split('\t').collect();
                        if parts.len() >= 5 {
                            let app_name = parts[0].trim();
                            let title = parts[1].trim();
                            let body = parts[2].trim();
                            let action_lbl = parts[3].trim();
                            let action_cmd = parts[4].trim();
                            if !title.is_empty() {
                                let act = if !action_lbl.is_empty() && !action_cmd.is_empty() {
                                    Some((action_lbl.to_string(), action_cmd.to_string()))
                                } else {
                                    None
                                };
                                app.push_local_notification(
                                    if app_name.is_empty() { "VEXEL" } else { app_name },
                                    title,
                                    body,
                                    act,
                                    qh,
                                );
                            }
                        }
                    } else if let Some(rest) = trimmed.strip_prefix("notify ") {
                        let (title, body) = rest
                            .split_once('|')
                            .map(|(t, b)| (t.trim(), b.trim()))
                            .unwrap_or((rest.trim(), ""));
                        if !title.is_empty() {
                            app.push_local_notification("VEXEL", title, body, None, qh);
                        }
                    }
                }
                app.draw_dirty(qh);
            }
            Err(e) if e.kind() == ErrorKind::WouldBlock => break,
            Err(_) => break,
        }
    }
}

fn main() {
    vexel_ui::mem::tune_allocator();
    tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info")),
        )
        .init();

    vexel_i18n::init();

    let conn = Connection::connect_to_env().unwrap_or_else(|e| {
        error!(error = %e, "failed to connect to WAYLAND_DISPLAY");
        std::process::exit(1);
    });

    let (globals, mut event_queue) = registry_queue_init(&conn).unwrap_or_else(|e| {
        error!(error = %e, "failed to initialize Wayland registry");
        std::process::exit(1);
    });
    let qh = event_queue.handle();

    let compositor_state = CompositorState::bind(&globals, &qh).expect("wl_compositor unavailable");
    let layer_shell = LayerShell::bind(&globals, &qh).expect("zwlr_layer_shell_v1 unavailable");
    let shm = Shm::bind(&globals, &qh).expect("wl_shm unavailable");

    let theme = load_initial_theme();
    let (clock_time, clock_date) = local_clock_strings();
    let apps = scan_desktop_apps();
    let ctrl_socket = bind_shell_control_socket();
    let notify_daemon = start_notification_daemon();
    let sys_worker = SystemWorker::spawn();
    system::spawn_sleep_lock_watcher();
    let initial_icon_theme = Some(theme.effective_icon_theme(theme.meta.appearance));
    let tray_worker = TrayWorker::spawn(
        theme.meta.appearance == Appearance::Dark,
        Color::from_hex_or(&theme.colors.text_primary, Color::WHITE),
        initial_icon_theme.clone(),
    );
    let mut initial_icon_loader = IconLoader::new();
    initial_icon_loader.set_preferred_theme(initial_icon_theme);
    let system_status = SystemStatus::default();

    let night_light_init = ipc_client::get_night_light();
    let kb_init = ipc_client::get_keyboard_layout();
    let initial_cfg = load_shell_config();
    let mut app = ShellApp {
        registry_state: RegistryState::new(&globals),
        compositor_state,
        layer_shell,
        seat_state: SeatState::new(&globals, &qh),
        output_state: OutputState::new(&globals, &qh),
        shm,
        bars: Vec::new(),
        theme,
        all_windows: Vec::new(),
        window_order: Vec::new(),
        taskbar_drag: None,
        start_menu_drag: None,
        desktop_state: vexel_protocol::DesktopStateInfo {
            active: 1,
            count: 4,
            occupied: Vec::new(),
        },
        wm_pss_kib: 0,
        shell_pss_kib: 0,
        clock_time,
        clock_date,
        kb_layout_short: kb_init
            .as_ref()
            .map(|l| l.active_short.clone())
            .unwrap_or_else(|| "US".to_string()),
        kb_layout_count: kb_init.as_ref().map(|l| l.layouts.len().max(1)).unwrap_or(1),
        taskbar_config: initial_cfg.taskbar,
        night_light_enabled: night_light_init.as_ref().map(|n| n.enabled).unwrap_or(false),
        night_light_temp_k: night_light_init.as_ref().map(|n| n.temp_k).unwrap_or(4200),
        overlay: None,
        quick_settings: None,
        calendar: None,
        toast_stack: None,
        popup_menu: None,
        tooltip: None,
        osd: None,
        notifications: NotificationStore::new(),
        notify_daemon,
        system_status,
        sys_worker,
        tray_items: Vec::new(),
        tray_worker,
        apps,
        pinned_execs: Vec::new(),
        pinned_apps: Vec::new(),
        icon_loader: initial_icon_loader,
        pointer: None,
        keyboard: None,
        modifiers: Modifiers::default(),
        key_repeater: KeyRepeater::desktop_default(),
        scroll_accum: 0.0,
        exit: false,
        text_engine: TextEngine::new(),
        last_ipc_poll: Instant::now() - Duration::from_secs(1),
        last_theme_poll: Instant::now() - Duration::from_secs(10),
        last_stats_poll: Instant::now() - Duration::from_secs(2),
        last_toast_tick: Instant::now(),
        clock_minute: -1,
    };

    // Initial roundtrip discovers all connected wl_outputs and creates one taskbar per monitor
    app.reload_shell_config();
    if let Err(err) = event_queue.roundtrip(&mut app) {
        error!(error = %err, "initial Wayland roundtrip failed");
        std::process::exit(1);
    }

    info!(
        outputs = app.bars.len(),
        apps_found = app.apps.len(),
        "vexel-shell started (multi-monitor per-monitor taskbars + launcher + start menu)"
    );

    while !app.exit {
        if let Err(err) = event_queue.dispatch_pending(&mut app) {
            error!(error = %err, "Wayland dispatch error — exiting vexel-shell");
            break;
        }
        if app.exit {
            break;
        }

        if let Some((_, sym, utf8)) = app.key_repeater.poll() {
            app.apply_overlay_key(sym, utf8.as_deref(), &qh);
        }

        if let Some(ref listener) = ctrl_socket {
            drain_control_socket(listener, &mut app, &qh);
        }

        wake::drain();
        app.drain_notifications(&qh);
        app.drain_system_status(&qh);
        if app.osd.as_ref().map(|o| Instant::now() >= o.expires_at).unwrap_or(false) {
            app.osd = None;
        }

        // WM pushes windows_changed/theme_changed/layout_changed over vexel-shell.sock;
        // clock, telemetry and the rare fallback polls run on their own deadlines.
        app.periodic_tick();
        app.draw_dirty(&qh);

        if conn.flush().is_err() || app.exit {
            break;
        }

        if let Some(guard) = event_queue.prepare_read() {
            let mut fds = vec![libc::pollfd {
                fd: guard.connection_fd().as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            }];
            if let Some(ref listener) = ctrl_socket {
                fds.push(libc::pollfd {
                    fd: listener.as_raw_fd(),
                    events: libc::POLLIN,
                    revents: 0,
                });
            }
            if let Some(ref wake_rx) = app.notify_daemon.wake_rx {
                fds.push(libc::pollfd {
                    fd: wake_rx.as_raw_fd(),
                    events: libc::POLLIN,
                    revents: 0,
                });
            }
            // System-status / tray workers wake the loop as soon as they have results.
            if let Some(fd) = wake::fd() {
                fds.push(libc::pollfd {
                    fd,
                    events: libc::POLLIN,
                    revents: 0,
                });
            }
            let waiting_for_frame = app.bars.iter().any(|b| b.dirty && b.frame_pending_since.is_some())
                || app.overlay.as_ref().map(|o| o.dirty && o.frame_pending_since.is_some()).unwrap_or(false)
                || app.quick_settings.as_ref().map(|q| q.dirty && q.frame_pending_since.is_some()).unwrap_or(false);
            let mut idle_ms = if waiting_for_frame {
                16
            } else {
                // Deep idle: Wayland, control-socket, notification and worker events wake
                // poll() in 0ms; otherwise sleep until the next clock/fallback deadline.
                app.next_timer_ms()
            };
            if app.toast_stack.is_some() {
                let since = app.last_toast_tick.elapsed().as_millis() as i32;
                idle_ms = idle_ms.min((500 - since).max(10));
            }
            if let Some(osd) = &app.osd {
                let left = osd.expires_at.saturating_duration_since(Instant::now()).as_millis() as i32;
                idle_ms = idle_ms.min(left.max(10));
            }
            let poll_ms = app.key_repeater.poll_timeout_ms(idle_ms);
            let ret = unsafe { libc::poll(fds.as_mut_ptr(), fds.len() as libc::nfds_t, poll_ms) };
            if ret > 0 {
                if (fds[0].revents & (libc::POLLHUP | libc::POLLERR | libc::POLLNVAL)) != 0 {
                    drop(guard);
                    break;
                }
                if (fds[0].revents & libc::POLLIN) != 0 {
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
}

fn wall_clock_secs() -> i64 {
    unsafe { libc::time(std::ptr::null_mut()) as i64 }
}

/// Fallback re-sync of windows/desktops in case a WM push was dropped.
const WM_FALLBACK_POLL: Duration = Duration::from_secs(30);
/// Fallback theme re-sync (the WM pushes `theme_changed`).
const THEME_FALLBACK_POLL: Duration = Duration::from_secs(120);
/// PSS telemetry refresh (only while `show-telemetry` is enabled).
const TELEMETRY_POLL: Duration = Duration::from_secs(3);

fn user_config_path() -> Option<PathBuf> {
    env::var("HOME")
        .ok()
        .map(|h| PathBuf::from(h).join(".config/vexel/vexel.kdl"))
}

fn load_shell_config() -> VexelConfig {
    if let Some(p) = user_config_path() {
        if p.exists() {
            if let Ok(cfg) = VexelConfig::from_file(&p) {
                return cfg;
            }
        }
    }
    let repo_cfg = PathBuf::from("config/vexel.kdl");
    if repo_cfg.exists() {
        if let Ok(cfg) = VexelConfig::from_file(&repo_cfg) {
            return cfg;
        }
    }
    let etc_cfg = PathBuf::from("/etc/vexel/vexel.kdl");
    if etc_cfg.exists() {
        if let Ok(cfg) = VexelConfig::from_file(&etc_cfg) {
            return cfg;
        }
    }
    VexelConfig::default()
}

pub(crate) fn run_power_action(action: &str) {
    match action {
        "lock" => ipc_client::spawn("vexel-lock"),
        "logout" => {
            std::thread::spawn(|| {
                let ok = std::process::Command::new("loginctl")
                    .args(["terminate-session", ""])
                    .status()
                    .map(|s| s.success())
                    .unwrap_or(false);
                if !ok {
                    let _ = std::process::Command::new("pkill")
                        .args(["-TERM", "vexel-wm"])
                        .status();
                }
            });
        }
        "suspend" => {
            ipc_client::spawn("vexel-lock");
            std::thread::spawn(|| {
                // Give vexel-lock time to acquire ext-session-lock-v1 (in addition to logind PrepareForSleep delay lock)
                std::thread::sleep(Duration::from_millis(650));
                let _ = std::process::Command::new("systemctl")
                    .arg("suspend")
                    .status();
            });
        }
        "reboot" => {
            std::thread::spawn(|| {
                let _ = std::process::Command::new("systemctl")
                    .arg("reboot")
                    .status();
            });
        }
        "poweroff" => {
            std::thread::spawn(|| {
                let _ = std::process::Command::new("systemctl")
                    .arg("poweroff")
                    .status();
            });
        }
        _ => {}
    }
}

/// Synchronizes the shell's custom `window_order` with the live WM window list and
/// sorts `windows` according to the user's taskbar order.
fn sync_window_order(order: &mut Vec<u64>, windows: &mut [WindowInfo]) {
    order.retain(|id| windows.iter().any(|w| w.id == *id));
    for w in windows.iter() {
        if !order.contains(&w.id) {
            order.push(w.id);
        }
    }
    windows.sort_by_key(|w| {
        order
            .iter()
            .position(|id| *id == w.id)
            .unwrap_or(usize::MAX)
    });
}

/// Moves `dragged_id` to `target_vis_idx` within the currently visible `visible_ids` slice
/// while preserving the relative slots of windows on other desktops/monitors.
fn reorder_visible_window(
    order: &mut [u64],
    visible_ids: &[u64],
    dragged_id: u64,
    target_vis_idx: usize,
) -> bool {
    if visible_ids.len() < 2 || target_vis_idx >= visible_ids.len() {
        return false;
    }
    let Some(cur_vis_idx) = visible_ids.iter().position(|id| *id == dragged_id) else {
        return false;
    };
    if cur_vis_idx == target_vis_idx {
        return false;
    }
    let mut new_visible = visible_ids.to_vec();
    let moved = new_visible.remove(cur_vis_idx);
    new_visible.insert(target_vis_idx, moved);

    let mut vis_iter = new_visible.into_iter();
    for slot in order.iter_mut() {
        if visible_ids.contains(slot) {
            if let Some(next_id) = vis_iter.next() {
                *slot = next_id;
            }
        }
    }
    true
}

/// Inserts a newly dragged app into `pinned` at `insert_idx`, or moves an already-pinned app
/// from `existing_idx` to `insert_idx`. Returns `true` if `pinned` changed.
fn insert_or_move_pinned(
    pinned: &mut Vec<String>,
    existing_idx: Option<usize>,
    exec: String,
    insert_idx: usize,
) -> bool {
    if exec.is_empty() {
        return false;
    }
    match existing_idx {
        Some(old_idx) if old_idx < pinned.len() => {
            let mut dest = insert_idx.min(pinned.len());
            if old_idx < dest {
                dest = dest.saturating_sub(1);
            }
            if dest == old_idx {
                return false;
            }
            let item = pinned.remove(old_idx);
            pinned.insert(dest.min(pinned.len()), item);
            true
        }
        _ => {
            let dest = insert_idx.min(pinned.len());
            pinned.insert(dest, exec);
            true
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dummy_win(id: u64) -> WindowInfo {
        WindowInfo {
            id,
            app_id: format!("app-{id}"),
            title: format!("Win {id}"),
            output: "eDP-1".into(),
            desktop: 1,
            focused: false,
            minimized: false,
            sticky: false,
            snap: None,
            x: 0,
            y: 0,
            width: 800,
            height: 600,
        }
    }

    #[test]
    fn sync_and_reorder_windows_preserves_custom_and_hidden_slots() {
        let mut order = vec![1, 2, 3, 4];
        // Suppose windows 1, 3, 4 are visible on desktop 1 and window 2 is on desktop 2.
        assert!(reorder_visible_window(&mut order, &[1, 3, 4], 4, 0));
        assert_eq!(order, vec![4, 2, 1, 3]);

        // Closing window 2 and opening window 5 retains custom order [4, 1, 3] and appends 5.
        let mut wins = vec![dummy_win(1), dummy_win(3), dummy_win(4), dummy_win(5)];
        sync_window_order(&mut order, &mut wins);
        let ids: Vec<u64> = wins.iter().map(|w| w.id).collect();
        assert_eq!(ids, vec![4, 1, 3, 5]);
    }

    #[test]
    fn insert_or_move_pinned_handles_new_and_existing_entries() {
        let mut pinned = vec!["vexel-term".to_string(), "vexel-files".to_string()];
        // Insert new app in the middle
        assert!(insert_or_move_pinned(&mut pinned, None, "vexel-store".into(), 1));
        assert_eq!(pinned, vec!["vexel-term", "vexel-store", "vexel-files"]);

        // Move existing app (index 0) after last element (insert_idx 3 -> final index 2)
        assert!(insert_or_move_pinned(&mut pinned, Some(0), "vexel-term".into(), 3));
        assert_eq!(pinned, vec!["vexel-store", "vexel-files", "vexel-term"]);

        // No-op move onto own slot
        assert!(!insert_or_move_pinned(&mut pinned, Some(1), "vexel-files".into(), 1));
    }
}
