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
mod wayland_handlers;

use std::collections::HashMap;
use std::fs;
use std::io::{BufRead, BufReader, ErrorKind};
use std::os::fd::AsRawFd;
use std::os::unix::net::UnixListener;
use std::time::{Duration, Instant};

use smithay_client_toolkit::{
    compositor::{CompositorHandler, CompositorState, Region, SurfaceData},
    delegate_compositor, delegate_keyboard, delegate_layer, delegate_output, delegate_pointer,
    delegate_registry, delegate_seat, delegate_shm,
    output::{OutputHandler, OutputState},
    registry::{ProvidesRegistryState, RegistryState},
    registry_handlers,
    seat::{
        keyboard::{KeyEvent, KeyboardHandler, Keysym, Modifiers},
        pointer::{PointerEvent, PointerEventKind, PointerHandler},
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
    Connection, Proxy, QueueHandle,
};

use crate::apps::{find_app_for_id, same_app, scan_desktop_apps, DesktopApp};
use crate::calendar::{CalendarHit, CalendarState, CAL_HEIGHT, CAL_WIDTH};
use crate::notifications::{
    start_notification_daemon, with_activation_tokens, NotificationDaemonHandle, NotificationStore,
    ToastHit, Urgency,
};
use crate::osd::{render_osd, OsdKind, OSD_HEIGHT, OSD_WIDTH};
use crate::overlay::{execute_action, OverlayKind, OverlayState};
use crate::popup_menu::{
    render_tooltip, tray_menu_entries, tray_overflow_entries, PopupMenuAction, PopupMenuEntry,
    PopupMenuState,
};
use crate::quick_settings::{
    quick_settings_height, QuickSettingsHit, QuickSettingsState, QuickSettingsView, QS_WIDTH,
};
use crate::system::{
    BatteryNews, BatteryWarning, BatteryWatch, NetKind, SystemStatus, SystemWorker,
};
use crate::taskbar::{PinnedAppEntry, TaskbarDragVisual, TaskbarHit, TaskbarState};
use crate::time::local_clock_strings;
use crate::tray::{TrayItem, TrayWorker};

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
    scale: vexel_ui::SurfaceScale,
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
    scale: vexel_ui::SurfaceScale,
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
    /// What the screen it opened on leaves room for.
    max_height: u32,
    scale: vexel_ui::SurfaceScale,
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
    scale: vexel_ui::SurfaceScale,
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
    scale: vexel_ui::SurfaceScale,
    configured: bool,
    dirty: bool,
    canvas: Option<Canvas>,
}

struct ActivePopupMenu {
    layer: LayerSurface,
    pool: SlotPool,
    width: u32,
    height: u32,
    scale: vexel_ui::SurfaceScale,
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
    scale: vexel_ui::SurfaceScale,
    configured: bool,
    dirty: bool,
    canvas: Option<Canvas>,
    label: String,
    window_id: Option<u64>,
    thumbnail: Option<(u32, u32, Vec<u8>)>,
}

/// A taskbar hover preview whose thumbnail the WM has not delivered yet.
struct PendingThumb {
    window_id: u64,
    request: ipc_client::ThumbnailRequest,
    deadline: Instant,
    label: String,
    anchor_x: i32,
    output: Option<wl_output::WlOutput>,
}

struct ActiveOsd {
    layer: LayerSurface,
    pool: SlotPool,
    width: u32,
    height: u32,
    scale: vexel_ui::SurfaceScale,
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
    fractional: vexel_ui::FractionalScaling,
    layer_shell: LayerShell,
    seat_state: SeatState,
    output_state: OutputState,
    shm: Shm,

    /// One bottom taskbar per connected monitor (`per-monitor` window list!)
    bars: Vec<OutputTaskbar>,
    /// Name of the primary monitor as last reported by the WM.
    primary_output: String,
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
    pending_thumb: Option<PendingThumb>,
    /// Floating Volume / Brightness Hardware OSD Pill (auto-hides after 1.6s)
    osd: Option<ActiveOsd>,
    notifications: NotificationStore,
    notify_daemon: NotificationDaemonHandle,
    system_status: SystemStatus,
    sys_worker: SystemWorker,
    battery_watch: BatteryWatch,
    /// Id of the battery warning shown last, 0 if there is none.
    battery_notification: u32,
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
    scroll: vexel_ui::ScrollAccumulator,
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
            .map(|b| b.scale.factor().ceil() as u32)
            .unwrap_or(1)
            .clamp(1, 3)
    }

    /// The room for a panel between the top of the screen and the taskbar. Without a known
    /// output the compositor picks one, so the shortest screen counts.
    fn flyout_max_height(&self, target_output: Option<&wl_output::WlOutput>) -> u32 {
        let screen_h = match target_output {
            Some(out) => self.output_logical_size(Some(out)).1,
            None => self
                .bars
                .iter()
                .map(|b| self.output_logical_size(Some(&b.wl_output)).1)
                .min()
                .unwrap_or_else(|| self.output_logical_size(None).1),
        };
        let bar_h = self.theme.geometry.taskbar_height.max(32) as i32;
        (screen_h - bar_h - 8 - 8).max(240) as u32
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

        let scale = self.fractional.surface(&surface, qh);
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
            scale: scale.with_integer_scale(buf_scale as i32),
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
                    self.icon_loader
                        .load(&app.icon, None, is_dark, false, 48, text_col)
                } else {
                    None
                };
                let fill_ratio_milli = icon
                    .as_ref()
                    .map(|p| (p.opaque_fill_ratio() * 1000.0).round().clamp(0.0, 1000.0) as u16)
                    .unwrap_or(0);
                // A bare id / name (`firefox`, `org.gnome.Nautilus`) launches the app's own
                // command; a pin with arguments (`foot -e tmux`) is launched as written and
                // only borrows the app's name and icon.
                let launch = if exec.trim().contains(char::is_whitespace) {
                    exec.clone()
                } else {
                    app.exec.clone()
                };
                entries.push(PinnedAppEntry {
                    config_key: exec.clone(),
                    name: app.name.clone(),
                    exec: launch,
                    desktop_id: app.desktop_id.clone(),
                    badge: app.badge.clone(),
                    icon,
                    fill_ratio_milli,
                });
            } else {
                let icon = self
                    .icon_loader
                    .load(exec, None, is_dark, false, 48, text_col);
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
                    desktop_id: String::new(),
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
            if let Some(pix) = self
                .icon_loader
                .load(icon_name, None, is_dark, false, 48, text_col)
            {
                let ratio = (pix.opaque_fill_ratio() * 1000.0)
                    .round()
                    .clamp(0.0, 1000.0) as u16;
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
        let layered = VexelConfig::load_layered();
        match (&layered.user_path, &layered.user_error) {
            (Some(path), None) => {
                let mut cfg = layered.config;
                cfg.pinned_apps = self.pinned_execs.clone();
                if let Err(err) = cfg.save_to_file_over(path, &layered.base) {
                    warn!(error = %err, "failed to save pinned apps");
                }
            }
            // Never overwrite a file we could not parse.
            (_, Some(err)) => warn!(error = %err, "not saving pinned apps: vexel.kdl is invalid"),
            (None, None) => {}
        }
        self.rebuild_pinned_entries();
    }

    /// The taskbar on the primary monitor: the one with the tray, next to which the
    /// notifications appear.
    fn primary_bar(&self) -> Option<&OutputTaskbar> {
        self.bars
            .iter()
            .find(|b| b.taskbar.is_primary)
            .or(self.bars.first())
    }

    /// Asks the WM which monitor is the primary one and moves tray and notifications there.
    fn sync_primary_output(&mut self, qh: &QueueHandle<Self>) {
        if let Some(name) = ipc_client::get_primary_output() {
            self.primary_output = name;
        }
        let names = self.bars.iter().map(|b| b.output_name.as_str());
        let primary = primary_bar_index(names, &self.primary_output);
        let mut moved = false;
        for (idx, bar) in self.bars.iter_mut().enumerate() {
            let is_primary = Some(idx) == primary;
            if bar.taskbar.is_primary != is_primary {
                bar.taskbar.is_primary = is_primary;
                bar.dirty = true;
                moved = true;
            }
        }
        if moved {
            // The surface may be gone already, along with the monitor it was on.
            self.toast_stack = None;
            self.sync_toast_surface(qh);
        }
    }

    /// The output the WM means by `name`.
    fn output_by_name(&self, name: &str) -> Option<wl_output::WlOutput> {
        self.bars
            .iter()
            .find(|b| !name.is_empty() && b.output_name == name)
            .map(|b| b.wl_output.clone())
    }

    fn open_desktop_context_menu(&mut self, at: &MenuAnchor, qh: &QueueHandle<Self>) {
        let entries = vec![
            PopupMenuEntry::Item {
                label: vexel_i18n::t("shell.menu.open_terminal"),
                shortcut: Some("Super+Return".into()),
                enabled: true,
                checked: false,
                danger: false,
                action: PopupMenuAction::Spawn("vexel-term".into()),
            },
            PopupMenuEntry::Item {
                label: vexel_i18n::t("shell.menu.open_files"),
                shortcut: Some("Super+E".into()),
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
                shortcut: Some("Super+I".into()),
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
                shortcut: Some("Super+Shift+R".into()),
                enabled: true,
                checked: false,
                danger: false,
                action: PopupMenuAction::Reload,
            },
            PopupMenuEntry::Separator,
            PopupMenuEntry::Item {
                label: vexel_i18n::t("shell.menu.lock_screen"),
                shortcut: Some("Super+L".into()),
                enabled: true,
                checked: false,
                danger: false,
                action: PopupMenuAction::PowerAction("lock"),
            },
        ];
        let output = self
            .output_by_name(&at.output)
            .or_else(|| self.primary_bar().map(|b| b.wl_output.clone()));
        self.open_popup_menu(entries, at.x, Some(at.y), output.as_ref(), qh);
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

        let scale = self.fractional.surface(&surface, qh);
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
                layer.set_margin(LAUNCHER_TOP, 0, 0, 0);
            }
            OverlayKind::StartMenu => {
                layer.set_anchor(Anchor::BOTTOM | Anchor::LEFT);
                layer.set_margin(0, 0, (bar_h as i32) + START_MENU_GAP, START_MENU_GAP);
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
            scale: scale.with_integer_scale(buf_scale as i32),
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

    /// The output the overlay is on, and where on it `pos` (relative to the overlay) is.
    fn overlay_point_on_output(
        &self,
        pos: (f64, f64),
    ) -> Option<(i32, i32, Option<wl_output::WlOutput>)> {
        let ov = self.overlay.as_ref()?;
        // Without a target the WM has picked the output.
        let output = ov.target_output.clone().or_else(|| {
            let data = ov.layer.wl_surface().data::<SurfaceData>()?;
            data.outputs().next()
        });
        let origin = overlay_origin(
            ov.state.kind,
            (ov.width as i32, ov.height as i32),
            self.output_logical_size(output.as_ref()),
            self.theme.geometry.taskbar_height.max(32) as i32,
        );
        Some((
            origin.0 + pos.0.round() as i32,
            origin.1 + pos.1.round() as i32,
            output,
        ))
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
        let scale = self.fractional.surface(&surface, qh);
        let layer = self.layer_shell.create_layer_surface(
            qh,
            surface,
            Layer::Overlay,
            Some("vexel-quick-settings"),
            target_output,
        );
        let max_h = self.flyout_max_height(target_output);
        let qs_h = quick_settings_height(&self.system_status, max_h);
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
            max_height: max_h,
            scale: scale.with_integer_scale(buf_scale as i32),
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
        let scale = self.fractional.surface(&surface, qh);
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
            scale: scale.with_integer_scale(buf_scale as i32),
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
        let (mw, mh) = state.logical_size(&mut self.text_engine, &self.theme);
        let (out_w, out_h) = self.output_logical_size(target_output);
        let bar_h = self.theme.geometry.taskbar_height.max(32) as i32;
        let max_left = (out_w - mw as i32 - 8).max(8);
        let left = (anchor_x - (mw as i32 / 2)).clamp(8, max_left);

        let surface = self.compositor_state.create_surface(qh);

        let scale = self.fractional.surface(&surface, qh);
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
            scale: scale.with_integer_scale(buf_scale as i32),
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
        self.show_tooltip_inner(label, None, None, anchor_x, target_output, qh);
    }

    fn show_window_preview_tooltip(
        &mut self,
        window_id: u64,
        label: String,
        minimized: bool,
        anchor_x: i32,
        target_output: Option<&wl_output::WlOutput>,
        qh: &QueueHandle<Self>,
    ) {
        if self.tooltip.as_ref().and_then(|t| t.window_id) == Some(window_id) {
            return;
        }
        // Show the plain label right away; the thumbnail is swapped in by
        // `poll_pending_thumb` once the WM has rendered it (never block the shell loop).
        self.show_tooltip_inner(
            label.clone(),
            Some(window_id),
            None,
            anchor_x,
            target_output,
            qh,
        );
        if minimized || self.tooltip.is_none() {
            return;
        }
        let deadline = Instant::now() + Duration::from_millis(400);
        if let Some(request) = ipc_client::request_window_thumbnail(window_id, deadline) {
            self.pending_thumb = Some(PendingThumb {
                window_id,
                request,
                deadline,
                label,
                anchor_x,
                output: target_output.cloned(),
            });
        }
    }

    /// Swap a delivered window thumbnail into the hover tooltip; gives up after the deadline.
    fn poll_pending_thumb(&mut self, qh: &QueueHandle<Self>) {
        let Some(pending) = self.pending_thumb.as_ref() else {
            return;
        };
        if self.tooltip.as_ref().and_then(|t| t.window_id) != Some(pending.window_id) {
            self.pending_thumb = None;
            return;
        }
        let result = pending.request.result.try_recv();
        if matches!(result, Err(std::sync::mpsc::TryRecvError::Empty))
            && Instant::now() < pending.deadline
        {
            return;
        }
        if let (Ok(Some(thumb)), Some(p)) = (result, self.pending_thumb.take()) {
            self.show_tooltip_inner(
                p.label,
                Some(p.window_id),
                Some(thumb),
                p.anchor_x,
                p.output.as_ref(),
                qh,
            );
        }
    }

    fn show_tooltip_inner(
        &mut self,
        label: String,
        window_id: Option<u64>,
        thumbnail: Option<(u32, u32, Vec<u8>)>,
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
        if window_id.is_none()
            && self.tooltip.as_ref().map(|t| t.label.as_str()) == Some(label.as_str())
        {
            return;
        }
        self.hide_tooltip();

        let (tw, th) = if thumbnail.is_some() {
            (
                vexel_ui::scale_logical_u32(236),
                vexel_ui::scale_logical_u32(164),
            )
        } else {
            (
                vexel_ui::scale_logical_u32(
                    ((label.chars().count() as u32) * 7 + 22).clamp(64, 320),
                ),
                vexel_ui::scale_logical_u32(26),
            )
        };
        let (out_w, _) = self.output_logical_size(target_output);
        let bar_h = self.theme.geometry.taskbar_height.max(32) as i32;
        let max_left = (out_w - tw as i32 - 8).max(8);
        let left = (anchor_x - (tw as i32 / 2)).clamp(8, max_left);

        let surface = self.compositor_state.create_surface(qh);

        let scale = self.fractional.surface(&surface, qh);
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
            scale: scale.with_integer_scale(buf_scale as i32),
            configured: false,
            dirty: true,
            canvas: None,
            label,
            window_id,
            thumbnail,
        });
    }

    fn hide_tooltip(&mut self) {
        self.tooltip = None;
        self.pending_thumb = None;
    }

    fn execute_popup_action(&mut self, action: PopupMenuAction, qh: &QueueHandle<Self>) {
        // The menu stays until its submenu is there to take its place.
        if let PopupMenuAction::TraySubmenu {
            service,
            menu_path,
            anchor_x,
            path,
            ..
        } = action
        {
            self.tray_worker
                .open_submenu(service, menu_path, anchor_x, path);
            return;
        }
        self.close_popup_menu();
        match action {
            PopupMenuAction::TraySubmenu { .. } => {}
            PopupMenuAction::TrayItem { key, anchor_x } => {
                if let Some(item) = self.tray_items.iter().find(|i| i.key == key) {
                    self.tray_worker.activate(item, anchor_x, 0);
                }
            }
            PopupMenuAction::TrayMenuEvent {
                service,
                menu_path,
                item_id,
            } => {
                self.tray_worker
                    .trigger_menu_item(service, menu_path, item_id);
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
                let apps = &self.apps;
                self.pinned_execs.retain(|e| !same_app(apps, e, &exec));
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
        if let Some(next) = self.sys_worker.poll_latest(&self.system_status) {
            if next != self.system_status {
                self.system_status = next;
                self.sync_taskbar_status_fields();
                self.warn_about_battery(qh);
                if let Some(qs) = &mut self.quick_settings {
                    let desired_h = quick_settings_height(&self.system_status, qs.max_height);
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
            if let Some(uuid) = &upd.vpn_login {
                self.close_quick_settings();
                ipc_client::spawn(&format!("vexel-settings --page vpn:{uuid}"));
            }
            if let Some(qs) = &mut self.quick_settings {
                qs.state.net_snapshot = upd.snapshot;
                qs.state.net_loading = false;
                if let Some(msg) = upd.message {
                    qs.state.net_status_msg = Some(msg);
                }
                if let Some(ssid) = upd.wifi_failed {
                    qs.state.ask_wifi_password_after_failure(&ssid);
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
        if let Some(muted) = self.sys_worker.poll_mic_muted() {
            self.show_osd(OsdKind::Mic { muted }, qh);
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
        // What was asked for in a menu that was closed in the meantime is no longer wanted.
        let open_menu = self.popup_menu.as_ref().map(|p| &p.state);
        if let Some(resp) = self.tray_worker.poll_menu().filter(|m| {
            !m.in_place || open_menu.is_some_and(|p| p.shows_tray_menu(&m.service, &m.menu_path))
        }) {
            let anchor_x = resp.anchor_x;
            let entries = tray_menu_entries(resp);
            let primary_out = self.primary_bar().map(|b| b.wl_output.clone());
            self.open_popup_menu(entries, anchor_x, None, primary_out.as_ref(), qh);
        }
    }

    fn sync_toast_surface(&mut self, qh: &QueueHandle<Self>) {
        let desired = self
            .notifications
            .desired_toast_surface_size(&mut self.text_engine, &self.theme);
        match desired {
            None => {
                self.toast_stack = None;
                self.notifications.forget_hover();
            }
            Some((w, h)) => {
                let needs_recreate = match &self.toast_stack {
                    None => true,
                    Some(ts) => ts.width != w || ts.height != h,
                };
                if needs_recreate {
                    self.toast_stack = None;
                    self.notifications.forget_hover();
                    let surface = self.compositor_state.create_surface(qh);
                    let scale = self.fractional.surface(&surface, qh);
                    let primary_out = self.primary_bar().map(|b| b.wl_output.clone());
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
                        scale: scale.with_integer_scale(buf_scale as i32),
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

    fn warn_about_battery(&mut self, qh: &QueueHandle<Self>) {
        let news = self
            .battery_watch
            .update(self.system_status.battery.as_ref());
        let Some(news) = news else {
            return;
        };
        // The new notification takes the place of the last one.
        let last = std::mem::take(&mut self.battery_notification);
        match news {
            BatteryNews::Settled => {
                self.notifications.close(last);
            }
            BatteryNews::Warn(level) => {
                let pct = self.system_status.battery.as_ref().map_or(0, |b| b.percent);
                // The second one stays until it is dismissed or the charger is plugged in.
                let (title, body, urgency, timeout_ms) = match level {
                    BatteryWarning::Low => (
                        "shell.battery_low",
                        "shell.battery_low_body",
                        Urgency::Normal,
                        12_000,
                    ),
                    BatteryWarning::Critical => (
                        "shell.battery_critical",
                        "shell.battery_critical_body",
                        Urgency::Critical,
                        0,
                    ),
                };
                let id = self.notify_daemon.alloc_id();
                self.notifications.push(
                    id,
                    last,
                    "VEXEL".to_string(),
                    vexel_i18n::t(title),
                    vexel_i18n::tf(body, &[("pct", &pct.to_string())]),
                    urgency,
                    None,
                    timeout_ms,
                );
                self.battery_notification = id;
            }
        }
        self.sync_taskbar_status_fields();
        if let Some(qs) = &mut self.quick_settings {
            qs.dirty = true;
        }
        self.sync_toast_surface(qh);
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
            changed |= self.notifications.apply_event(evt);
        }
        if self.notifications.expire_toasts() {
            changed = true;
        }
        // `NotificationClosed` / `ActionInvoked` for everything that was dismissed, cleared
        // or clicked since the last iteration (input handlers run before this).
        self.notify_daemon.emit(with_activation_tokens(
            self.notifications.take_signals(),
            ipc_client::create_activation_token,
        ));
        if changed {
            self.sync_taskbar_status_fields();
            if let Some(qs) = &mut self.quick_settings {
                qs.dirty = true;
            }
            self.sync_toast_surface(qh);
            self.last_toast_tick = Instant::now();
        } else if self.toast_stack.is_some()
            && self.notifications.has_timed_toasts()
            && self.last_toast_tick.elapsed() >= Duration::from_millis(500)
        {
            // Countdown bars only: repaint when a bar actually moved by >= 1 px.
            self.last_toast_tick = Instant::now();
            if self.notifications.progress_bars_changed() {
                if let Some(ts) = &mut self.toast_stack {
                    ts.dirty = true;
                }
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
            if !same_theme(&self.theme, &theme) {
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
        // Wall clock (not Instant): stays correct across suspend/resume, time jumps, and
        // live timezone changes (`timedate1` D-Bus signal or `/etc/localtime` update).
        if wall_clock_secs() / 60 != self.clock_minute || crate::time::take_time_or_tz_changed() {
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
        next.saturating_duration_since(now)
            .as_millis()
            .min(i32::MAX as u128) as i32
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
            if sh_pss / 1024 != self.shell_pss_kib / 1024 || wm_pss / 1024 != self.wm_pss_kib / 1024
            {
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
        let (phys_w, phys_h) = bar.scale.buffer_size(bar.width, bar.height);
        let buf_scale = bar.scale.factor() as f32;
        let stride = phys_w as i32 * 4;
        let format = if is_opaque {
            wl_shm::Format::Xrgb8888
        } else {
            wl_shm::Format::Argb8888
        };

        let Ok((buffer, shm_canvas)) =
            bar.pool
                .create_buffer(phys_w as i32, phys_h as i32, stride, format)
        else {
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
            bar.taskbar.render(canvas, &mut self.text_engine, buf_scale);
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
        bar.scale.apply(surface, bar.width, bar.height);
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

        let (phys_w, phys_h) = ov.scale.buffer_size(ov.width, ov.height);
        let buf_scale = ov.scale.factor() as f32;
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
            ov.state.render(
                canvas,
                &mut self.text_engine,
                &mut self.icon_loader,
                &self.theme,
                buf_scale,
            );
            canvas.write_wl_shm_argb8888(shm_canvas);
        }

        let surface = ov.layer.wl_surface();
        ov.scale.apply(surface, ov.width, ov.height);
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

        let (phys_w, phys_h) = qs.scale.buffer_size(qs.width, qs.height);
        let buf_scale = qs.scale.factor() as f32;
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
                buf_scale,
            );
            canvas.write_wl_shm_argb8888(shm_canvas);
        }

        let surface = qs.layer.wl_surface();
        qs.scale.apply(surface, qs.width, qs.height);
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

        let (phys_w, phys_h) = cal.scale.buffer_size(cal.width, cal.height);
        let buf_scale = cal.scale.factor() as f32;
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
                buf_scale,
            );
            canvas.write_wl_shm_argb8888(shm_canvas);
        }

        let surface = cal.layer.wl_surface();
        cal.scale.apply(surface, cal.width, cal.height);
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

        let (phys_w, phys_h) = ts.scale.buffer_size(ts.width, ts.height);
        let buf_scale = ts.scale.factor() as f32;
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
            self.notifications
                .render_toasts(canvas, &mut self.text_engine, &self.theme, buf_scale);
            canvas.write_wl_shm_argb8888(shm_canvas);
        }

        let surface = ts.layer.wl_surface();
        ts.scale.apply(surface, ts.width, ts.height);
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
        let (phys_w, phys_h) = pm.scale.buffer_size(pm.width, pm.height);
        let buf_scale = pm.scale.factor() as f32;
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
                .render(canvas, &mut self.text_engine, &self.theme, buf_scale);
            canvas.write_wl_shm_argb8888(shm_canvas);
        }
        let surface = pm.layer.wl_surface();
        pm.scale.apply(surface, pm.width, pm.height);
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
        let (phys_w, phys_h) = tt.scale.buffer_size(tt.width, tt.height);
        let buf_scale = tt.scale.factor() as f32;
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
            let thumb_ref = tt
                .thumbnail
                .as_ref()
                .map(|(w, h, bytes)| (*w, *h, bytes.as_slice()));
            render_tooltip(
                canvas,
                &mut self.text_engine,
                &self.theme,
                &tt.label,
                thumb_ref,
                buf_scale,
            );
            canvas.write_wl_shm_argb8888(shm_canvas);
        }
        let surface = tt.layer.wl_surface();
        tt.scale.apply(surface, tt.width, tt.height);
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
        let scale = self.fractional.surface(&surface, qh);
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
        if let Ok(pool) = SlotPool::new((w * h * 4 * buf_scale * buf_scale * 2) as usize, &self.shm)
        {
            self.osd = Some(ActiveOsd {
                layer,
                pool,
                width: w,
                height: h,
                scale: scale.with_integer_scale(buf_scale as i32),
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
                self.show_osd(
                    OsdKind::Volume {
                        pct: next,
                        muted: false,
                    },
                    qh,
                );
            }
            "vol_down" => {
                let next = self.system_status.volume_pct.saturating_sub(5);
                self.system_status.volume_pct = next;
                self.system_status.muted = false;
                self.sys_worker.set_volume(next);
                self.sync_taskbar_status_fields();
                self.show_osd(
                    OsdKind::Volume {
                        pct: next,
                        muted: false,
                    },
                    qh,
                );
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
                // Shown once it is known whether the microphone is on or off now.
                self.sys_worker.toggle_mic_mute(true);
            }
            "media_play_pause" => {
                self.sys_worker.media_control("play-pause");
                self.show_osd(OsdKind::Media("shell.osd.media_play_pause"), qh);
            }
            "media_next" => {
                self.sys_worker.media_control("next");
                self.show_osd(OsdKind::Media("shell.osd.media_next"), qh);
            }
            "media_prev" => {
                self.sys_worker.media_control("previous");
                self.show_osd(OsdKind::Media("shell.osd.media_previous"), qh);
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
        let (phys_w, phys_h) = osd.scale.buffer_size(osd.width, osd.height);
        let buf_scale = osd.scale.factor() as f32;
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
                buf_scale,
            );
            canvas.write_wl_shm_argb8888(shm_canvas);
        }
        let surface = osd.layer.wl_surface();
        osd.scale.apply(surface, osd.width, osd.height);
        surface.damage_buffer(0, 0, phys_w as i32, phys_h as i32);
        surface.frame(qh, surface.clone());
        if buffer.attach_to(surface).is_ok() {
            surface.commit();
            osd.dirty = false;
        }
    }

    fn apply_overlay_key(
        &mut self,
        sym: Keysym,
        utf8: Option<&str>,
        qh: &QueueHandle<Self>,
    ) -> bool {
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
                    ov.state.query_changed(&self.apps, &self.all_windows);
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

        if matches!(
            ev,
            vexel_ui::TextInputEvent::Changed | vexel_ui::TextInputEvent::Moved
        ) {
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
        self.pinned_execs
            .iter()
            .position(|e| same_app(&self.apps, e, exec))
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

    fn trigger_overlay_action(
        &mut self,
        action: crate::overlay::OverlayAction,
        qh: &QueueHandle<Self>,
    ) {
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

/// Distance of the launcher from the top of the screen.
const LAUNCHER_TOP: i32 = 88;
/// Distance of the start menu from the left edge and the taskbar.
const START_MENU_GAP: i32 = 6;

/// Top left corner of an overlay on its output, as `open_or_toggle_overlay` anchors it.
fn overlay_origin(
    kind: OverlayKind,
    (w, h): (i32, i32),
    (out_w, out_h): (i32, i32),
    bar_h: i32,
) -> (i32, i32) {
    match kind {
        OverlayKind::Launcher | OverlayKind::Emoji => ((out_w - w) / 2, LAUNCHER_TOP),
        OverlayKind::StartMenu => (START_MENU_GAP, out_h - bar_h - START_MENU_GAP - h),
    }
}

/// Where the WM asks for a menu: `<x> <y> [<output>]`, relative to that output.
#[derive(Debug, PartialEq, Eq)]
struct MenuAnchor {
    x: i32,
    y: i32,
    output: String,
}

impl MenuAnchor {
    fn parse(args: &str) -> Option<Self> {
        let mut parts = args.trim().splitn(3, ' ');
        Some(Self {
            x: parts.next()?.parse().ok()?,
            y: parts.next()?.parse().ok()?,
            output: parts.next().unwrap_or_default().trim().to_string(),
        })
    }
}

fn load_initial_theme() -> Theme {
    if let Some(theme) = ipc_client::get_theme() {
        return theme;
    }
    if let Ok(theme) = Theme::from_file("themes/catppuccin-frappe.toml") {
        return theme;
    }
    Theme::from_toml_str(include_str!("../../../themes/catppuccin-frappe.toml")).unwrap_or_else(
        |e| {
            eprintln!("Failed to load built-in fallback theme: {e}");
            std::process::exit(1);
        },
    )
}

/// Whether two themes look the same. Fonts, colors and sizes can change under the same theme
/// id (settings, an edited theme file), so everything counts.
fn same_theme(a: &Theme, b: &Theme) -> bool {
    match (serde_json::to_value(a), serde_json::to_value(b)) {
        (Ok(a), Ok(b)) => a == b,
        _ => false,
    }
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
                    warn!(
                        "rejected vexel-shell control socket connection from mismatched peer UID"
                    );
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
                        app.sync_primary_output(qh);
                        // Another font breaks the lines elsewhere.
                        app.sync_toast_surface(qh);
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
                        // Also sent when monitors were plugged in or arranged differently.
                        app.sync_theme_from_wm();
                        app.sync_primary_output(qh);
                        // Another font breaks the lines elsewhere.
                        app.sync_toast_surface(qh);
                        app.last_theme_poll = Instant::now();
                    } else if trimmed == "windows_changed" {
                        app.sync_windows_from_wm();
                        app.last_ipc_poll = Instant::now();
                    } else if let Some(rest) = trimmed.strip_prefix("desktop_menu ") {
                        if let Some(at) = MenuAnchor::parse(rest) {
                            app.open_desktop_context_menu(&at, qh);
                        }
                    } else if let Some(rest) = trimmed.strip_prefix("window_menu ") {
                        let parsed = rest.split_once(' ').and_then(|(id, at)| {
                            Some((id.parse::<u64>().ok()?, MenuAnchor::parse(at)?))
                        });
                        if let Some((id, at)) = parsed {
                            app.sync_windows_from_wm();
                            let output = app.output_by_name(&at.output);
                            app.open_window_context_menu(id, at.x, Some(at.y), output.as_ref(), qh);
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
                                    if app_name.is_empty() {
                                        "VEXEL"
                                    } else {
                                        app_name
                                    },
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
        fractional: vexel_ui::FractionalScaling::bind(&globals, &qh),
        compositor_state,
        layer_shell,
        seat_state: SeatState::new(&globals, &qh),
        output_state: OutputState::new(&globals, &qh),
        shm,
        bars: Vec::new(),
        primary_output: String::new(),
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
        kb_layout_count: kb_init
            .as_ref()
            .map(|l| l.layouts.len().max(1))
            .unwrap_or(1),
        taskbar_config: initial_cfg.taskbar,
        night_light_enabled: night_light_init
            .as_ref()
            .map(|n| n.enabled)
            .unwrap_or(false),
        night_light_temp_k: night_light_init.as_ref().map(|n| n.temp_k).unwrap_or(4200),
        overlay: None,
        quick_settings: None,
        calendar: None,
        toast_stack: None,
        popup_menu: None,
        tooltip: None,
        pending_thumb: None,
        osd: None,
        notifications: NotificationStore::new(),
        notify_daemon,
        system_status,
        sys_worker,
        battery_watch: BatteryWatch::default(),
        battery_notification: 0,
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
        scroll: vexel_ui::ScrollAccumulator::default(),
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
        if app
            .osd
            .as_ref()
            .map(|o| Instant::now() >= o.expires_at)
            .unwrap_or(false)
        {
            app.osd = None;
        }

        if let Some(ov) = &mut app.overlay {
            ov.dirty |= ov.state.expire_power_confirm();
        }

        // WM pushes windows_changed/theme_changed/layout_changed over vexel-shell.sock;
        // clock, telemetry and the rare fallback polls run on their own deadlines.
        app.periodic_tick();
        app.poll_pending_thumb(&qh);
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
            let waiting_for_frame = app
                .bars
                .iter()
                .any(|b| b.dirty && b.frame_pending_since.is_some())
                || app
                    .overlay
                    .as_ref()
                    .map(|o| o.dirty && o.frame_pending_since.is_some())
                    .unwrap_or(false)
                || app
                    .quick_settings
                    .as_ref()
                    .map(|q| q.dirty && q.frame_pending_since.is_some())
                    .unwrap_or(false);
            let mut idle_ms = if waiting_for_frame {
                16
            } else {
                // Deep idle: Wayland, control-socket, notification and worker events wake
                // poll() in 0ms; otherwise sleep until the next clock/fallback deadline.
                app.next_timer_ms()
            };
            if app.toast_stack.is_some() {
                if app.notifications.has_timed_toasts() {
                    let since = app.last_toast_tick.elapsed().as_millis() as i32;
                    idle_ms = idle_ms.min((500 - since).max(10));
                }
                if let Some(left) = app.notifications.until_next_expiry() {
                    idle_ms = idle_ms.min((left.as_millis().min(i32::MAX as u128) as i32).max(10));
                }
            }
            if let Some(left) = app
                .overlay
                .as_ref()
                .and_then(|o| o.state.power_confirm_left())
            {
                idle_ms = idle_ms.min(left.as_millis() as i32 + 1);
            }
            if let Some(preview) = &app.pending_thumb {
                let left = preview.deadline.saturating_duration_since(Instant::now());
                idle_ms = idle_ms.min(if wake::fd().is_some() {
                    left.as_millis() as i32 + 1
                } else {
                    8
                });
            }
            if let Some(osd) = &app.osd {
                let left = osd
                    .expires_at
                    .saturating_duration_since(Instant::now())
                    .as_millis() as i32;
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

fn load_shell_config() -> VexelConfig {
    VexelConfig::load_layered().config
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

/// Index of the monitor called `primary`, or the first one if the WM named none that is
/// known (yet).
fn primary_bar_index<'a>(
    mut names: impl ExactSizeIterator<Item = &'a str>,
    primary: &str,
) -> Option<usize> {
    let any = names.len() > 0;
    names
        .position(|n| !primary.is_empty() && n == primary)
        .or(any.then_some(0))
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
            toplevel_id: String::new(),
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
    fn overlays_are_where_their_anchors_put_them() {
        let screen = (1920, 1080);
        assert_eq!(
            overlay_origin(OverlayKind::Launcher, (640, 420), screen, 48),
            (640, 88)
        );
        assert_eq!(
            overlay_origin(OverlayKind::StartMenu, (600, 500), screen, 48),
            (6, 526)
        );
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
    fn the_primary_monitor_is_the_one_the_wm_names() {
        let names = ["eDP-1", "DP-3"];
        let idx = |primary: &str| primary_bar_index(names.iter().copied(), primary);
        assert_eq!(idx("DP-3"), Some(1));
        assert_eq!(idx("eDP-1"), Some(0));
        assert_eq!(idx("HDMI-A-1"), Some(0));
        assert_eq!(idx(""), Some(0));
        assert_eq!(primary_bar_index([""; 0].into_iter(), "DP-3"), None);
    }

    #[test]
    fn menu_anchor_names_the_output() {
        let at = |x, y, output: &str| {
            Some(MenuAnchor {
                x,
                y,
                output: output.into(),
            })
        };
        assert_eq!(MenuAnchor::parse("300 200 DP-1"), at(300, 200, "DP-1"));
        assert_eq!(MenuAnchor::parse("-3 0 Virtual 1"), at(-3, 0, "Virtual 1"));
        assert_eq!(MenuAnchor::parse("300 200"), at(300, 200, ""));
        assert_eq!(MenuAnchor::parse("300"), None);
        assert_eq!(MenuAnchor::parse("a b DP-1"), None);
    }

    #[test]
    fn a_font_change_counts_as_a_new_theme() {
        let theme =
            Theme::from_toml_str(include_str!("../../../themes/catppuccin-frappe.toml")).unwrap();
        // The theme arrives as JSON over the WM socket.
        let wire = serde_json::to_string(&theme).unwrap();
        let received: Theme = serde_json::from_str(&wire).unwrap();
        assert!(same_theme(&theme, &received));

        let mut changed = received.clone();
        changed.typography.ui_font = "Another Font".into();
        assert!(!same_theme(&theme, &changed));
        let mut changed = received.clone();
        changed.typography.base_size += 1.0;
        assert!(!same_theme(&theme, &changed));
        let mut changed = received;
        changed.colors.accent = "#123456".into();
        assert!(!same_theme(&theme, &changed));
    }

    #[test]
    fn insert_or_move_pinned_handles_new_and_existing_entries() {
        let mut pinned = vec!["vexel-term".to_string(), "vexel-files".to_string()];
        // Insert new app in the middle
        assert!(insert_or_move_pinned(
            &mut pinned,
            None,
            "vexel-store".into(),
            1
        ));
        assert_eq!(pinned, vec!["vexel-term", "vexel-store", "vexel-files"]);

        // Move existing app (index 0) after last element (insert_idx 3 -> final index 2)
        assert!(insert_or_move_pinned(
            &mut pinned,
            Some(0),
            "vexel-term".into(),
            3
        ));
        assert_eq!(pinned, vec!["vexel-store", "vexel-files", "vexel-term"]);

        // No-op move onto own slot
        assert!(!insert_or_move_pinned(
            &mut pinned,
            Some(1),
            "vexel-files".into(),
            1
        ));
    }
}
