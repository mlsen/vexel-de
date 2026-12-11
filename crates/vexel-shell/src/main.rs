mod apps;
mod calc;
mod ipc_client;
mod notifications;
mod overlay;
mod quick_settings;
mod system;
mod taskbar;
mod time;
mod tray;

use std::fs;
use std::io::{BufRead, BufReader, ErrorKind};
use std::os::fd::AsRawFd;
use std::os::unix::net::UnixListener;
use std::time::{Duration, Instant};

use smithay_client_toolkit::{
    compositor::{CompositorHandler, CompositorState},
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
use vexel_protocol::{Theme, WindowInfo};
use vexel_ui::{Canvas, KeyRepeater, TextEngine};
use wayland_client::{
    globals::registry_queue_init,
    protocol::{wl_keyboard, wl_output, wl_pointer, wl_seat, wl_shm, wl_surface},
    Connection, QueueHandle,
};

use crate::apps::{scan_desktop_apps, DesktopApp};
use crate::notifications::{
    start_notification_daemon, NotificationDaemonHandle, NotificationEvent, NotificationStore,
    Urgency,
};
use crate::overlay::{execute_action, OverlayKind, OverlayState};
use crate::quick_settings::{QuickSettingsHit, QuickSettingsState, QS_HEIGHT, QS_WIDTH};
use crate::system::{NetKind, SystemStatus, SystemWorker};
use crate::taskbar::{TaskbarHit, TaskbarState};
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
    configured: bool,
    dirty: bool,
    taskbar: TaskbarState,
}

struct ActiveOverlay {
    layer: LayerSurface,
    pool: SlotPool,
    width: u32,
    height: u32,
    configured: bool,
    dirty: bool,
    state: OverlayState,
}

struct ActiveQuickSettings {
    layer: LayerSurface,
    pool: SlotPool,
    width: u32,
    height: u32,
    configured: bool,
    dirty: bool,
    state: QuickSettingsState,
}

struct ActiveToastStack {
    layer: LayerSurface,
    pool: SlotPool,
    width: u32,
    height: u32,
    configured: bool,
    dirty: bool,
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
    wm_pss_kib: u64,
    shell_pss_kib: u64,
    clock_time: String,
    clock_date: String,

    /// On-Demand Quick Launcher or Start Menu Overlay
    overlay: Option<ActiveOverlay>,
    /// On-Demand Quick Settings & Notification Center Flyout (bottom-right)
    quick_settings: Option<ActiveQuickSettings>,
    /// Floating Desktop Notification Toasts (top-right, auto-created/destroyed on demand)
    toast_stack: Option<ActiveToastStack>,
    notifications: NotificationStore,
    notify_daemon: NotificationDaemonHandle,
    system_status: SystemStatus,
    sys_worker: SystemWorker,
    tray_items: Vec<TrayItem>,
    tray_worker: TrayWorker,

    apps: Vec<DesktopApp>,

    pointer: Option<wl_pointer::WlPointer>,
    keyboard: Option<wl_keyboard::WlKeyboard>,
    key_repeater: KeyRepeater<(u32, Keysym, Option<String>)>,
    exit: bool,

    text_engine: TextEngine,
    last_ipc_poll: Instant,
    last_stats_poll: Instant,
    last_toast_tick: Instant,
}

impl ShellApp {
    fn create_bar_for_output(&mut self, output: wl_output::WlOutput, qh: &QueueHandle<Self>) {
        if self.bars.iter().any(|b| b.wl_output == output) {
            return;
        }
        let output_name = self
            .output_state
            .info(&output)
            .and_then(|i| i.name)
            .unwrap_or_default();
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

        let pool = SlotPool::new((1920 * bar_h * 4 * 2) as usize, &self.shm)
            .expect("failed to create taskbar wl_shm pool");

        let mut tb = TaskbarState::new(
            self.theme.clone(),
            self.clock_time.clone(),
            self.clock_date.clone(),
            is_primary,
        );
        tb.wm_pss_kib = self.wm_pss_kib;
        tb.shell_pss_kib = self.shell_pss_kib;
        tb.volume_pct = self.system_status.volume_pct;
        tb.muted = self.system_status.muted;
        tb.net_online = self.system_status.net_kind != NetKind::Offline;
        tb.dnd = self.notifications.dnd;
        tb.notification_count = self.notifications.items.len();
        tb.quick_settings_open = self.quick_settings.is_some();
        tb.tray_items = self.tray_items.clone();

        info!(output = %output_name, primary = is_primary, height = bar_h, "created per-monitor taskbar");

        self.bars.push(OutputTaskbar {
            wl_output: output,
            output_name,
            layer,
            pool,
            width: 1280,
            height: bar_h,
            configured: false,
            dirty: true,
            taskbar: tb,
        });
        self.apply_window_filters();
    }

    fn apply_window_filters(&mut self) {
        let multi = self.bars.len() > 1;
        for bar in &mut self.bars {
            let filtered: Vec<WindowInfo> = if multi && !bar.output_name.is_empty() {
                self.all_windows
                    .iter()
                    .filter(|w| w.output == bar.output_name)
                    .cloned()
                    .collect()
            } else {
                self.all_windows.clone()
            };
            if serde_json::to_string(&filtered).ok() != serde_json::to_string(&bar.taskbar.windows).ok() {
                bar.taskbar.windows = filtered;
                bar.dirty = true;
            }
        }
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
        self.sync_from_wm();

        let state = OverlayState::new(kind, &self.apps, &self.all_windows);
        let (w, h) = state.logical_size();
        let bar_h = self.theme.geometry.taskbar_height.max(32);

        let surface = self.compositor_state.create_surface(qh);
        let ns = match kind {
            OverlayKind::Launcher => "vexel-launcher",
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
            OverlayKind::Launcher => {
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

        let pool = SlotPool::new((w * h * 4 * 4) as usize, &self.shm)
            .expect("failed to allocate overlay wl_shm pool");

        self.overlay = Some(ActiveOverlay {
            layer,
            pool,
            width: w,
            height: h,
            configured: false,
            dirty: true,
            state,
        });
        for bar in &mut self.bars {
            bar.taskbar.start_open = kind == OverlayKind::StartMenu;
            bar.taskbar.launcher_open = kind == OverlayKind::Launcher;
            bar.dirty = true;
        }
    }

    fn close_overlay(&mut self) {
        self.key_repeater.clear();
        if self.overlay.take().is_some() {
            for bar in &mut self.bars {
                bar.taskbar.start_open = false;
                bar.taskbar.launcher_open = false;
                bar.dirty = true;
            }
        }
    }

    fn open_or_toggle_quick_settings(
        &mut self,
        target_output: Option<&wl_output::WlOutput>,
        qh: &QueueHandle<Self>,
    ) {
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
        layer.set_anchor(Anchor::BOTTOM | Anchor::RIGHT);
        layer.set_margin(0, 10, (bar_h as i32) + 8, 0);
        layer.set_size(QS_WIDTH, QS_HEIGHT);
        layer.set_exclusive_zone(-1);
        layer.set_keyboard_interactivity(KeyboardInteractivity::Exclusive);
        layer.commit();

        let pool = SlotPool::new((QS_WIDTH * QS_HEIGHT * 4 * 4) as usize, &self.shm)
            .expect("failed to allocate quick settings wl_shm pool");

        self.quick_settings = Some(ActiveQuickSettings {
            layer,
            pool,
            width: QS_WIDTH,
            height: QS_HEIGHT,
            configured: false,
            dirty: true,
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
        }
    }

    fn sync_taskbar_status_fields(&mut self) {
        let net_online = self.system_status.net_kind != NetKind::Offline;
        let count = self.notifications.items.len();
        let dnd = self.notifications.dnd;
        let vol = self.system_status.volume_pct;
        let muted = self.system_status.muted;

        for bar in &mut self.bars {
            if bar.taskbar.volume_pct != vol
                || bar.taskbar.muted != muted
                || bar.taskbar.net_online != net_online
                || bar.taskbar.dnd != dnd
                || bar.taskbar.notification_count != count
            {
                bar.taskbar.volume_pct = vol;
                bar.taskbar.muted = muted;
                bar.taskbar.net_online = net_online;
                bar.taskbar.dnd = dnd;
                bar.taskbar.notification_count = count;
                bar.dirty = true;
            }
        }
    }

    fn drain_system_status(&mut self) {
        if let Some(next) = self.sys_worker.poll_latest() {
            if next != self.system_status {
                self.system_status = next;
                self.sync_taskbar_status_fields();
                if let Some(qs) = &mut self.quick_settings {
                    qs.dirty = true;
                }
            }
        }
        if let Some(items) = self.tray_worker.poll_latest() {
            if items != self.tray_items {
                self.tray_items = items.clone();
                for bar in &mut self.bars {
                    bar.taskbar.tray_items = items.clone();
                    if bar.taskbar.show_telemetry {
                        bar.dirty = true;
                    }
                }
            }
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

                    let pool = SlotPool::new((w * h * 4 * 4) as usize, &self.shm)
                        .expect("failed to allocate toast wl_shm pool");

                    self.toast_stack = Some(ActiveToastStack {
                        layer,
                        pool,
                        width: w,
                        height: h,
                        configured: false,
                        dirty: true,
                    });
                } else if let Some(ts) = &mut self.toast_stack {
                    ts.dirty = true;
                }
            }
        }
    }

    fn push_local_notification(&mut self, app_name: &str, summary: &str, body: &str, qh: &QueueHandle<Self>) {
        let id = self.notify_daemon.alloc_id();
        self.notifications.push(
            id,
            0,
            app_name.to_string(),
            summary.to_string(),
            body.to_string(),
            Urgency::Normal,
            5000,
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
                    timeout_ms,
                } => {
                    self.notifications
                        .push(id, replaces_id, app_name, summary, body, urgency, timeout_ms);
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
            && self.last_toast_tick.elapsed() >= Duration::from_millis(250)
        {
            self.last_toast_tick = Instant::now();
            if let Some(ts) = &mut self.toast_stack {
                ts.dirty = true;
            }
        }
    }

    fn sync_from_wm(&mut self) {
        if let Some(windows) = ipc_client::list_windows() {
            if serde_json::to_string(&windows).ok() != serde_json::to_string(&self.all_windows).ok() {
                self.all_windows = windows;
                self.apply_window_filters();
            }
        }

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
            }
        }

        let (t, d) = local_clock_strings();
        if t != self.clock_time || d != self.clock_date {
            self.clock_time = t.clone();
            self.clock_date = d.clone();
            for bar in &mut self.bars {
                bar.taskbar.clock_time = t.clone();
                bar.taskbar.clock_date = d.clone();
                bar.dirty = true;
            }
        }

        if self.last_stats_poll.elapsed() >= Duration::from_secs(1) {
            self.last_stats_poll = Instant::now();
            let sh_pss = ipc_client::read_self_pss_kib();
            let wm_pss = ipc_client::get_stats()
                .map(|s| s.wm_pss_kib)
                .unwrap_or(self.wm_pss_kib);
            if sh_pss != self.shell_pss_kib || wm_pss != self.wm_pss_kib {
                self.shell_pss_kib = sh_pss;
                self.wm_pss_kib = wm_pss;
                for bar in &mut self.bars {
                    bar.taskbar.shell_pss_kib = sh_pss;
                    bar.taskbar.wm_pss_kib = wm_pss;
                    if bar.taskbar.show_telemetry {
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

        let buf_scale: u32 = 2;
        let phys_w = bar.width * buf_scale;
        let phys_h = bar.height * buf_scale;
        let stride = phys_w as i32 * 4;

        let Ok((buffer, shm_canvas)) = bar.pool.create_buffer(
            phys_w as i32,
            phys_h as i32,
            stride,
            wl_shm::Format::Argb8888,
        ) else {
            warn!("failed to allocate wl_shm buffer for taskbar");
            return;
        };

        if let Some(mut canvas) = Canvas::new(phys_w, phys_h) {
            bar.taskbar
                .render(&mut canvas, &mut self.text_engine, buf_scale as f32);
            canvas.write_wl_shm_argb8888(shm_canvas);
        }

        let surface = bar.layer.wl_surface();
        surface.set_buffer_scale(buf_scale as i32);
        surface.damage_buffer(0, 0, phys_w as i32, phys_h as i32);
        surface.frame(qh, surface.clone());
        if let Err(err) = buffer.attach_to(surface) {
            warn!(error = ?err, "failed to attach taskbar buffer");
            return;
        }
        surface.commit();
        bar.dirty = false;
    }

    fn draw_overlay(&mut self, qh: &QueueHandle<Self>) {
        let Some(ov) = &mut self.overlay else {
            return;
        };
        if !ov.configured || ov.width == 0 || ov.height == 0 {
            return;
        }

        let buf_scale: u32 = 2;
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

        if let Some(mut canvas) = Canvas::new(phys_w, phys_h) {
            ov.state
                .render(&mut canvas, &mut self.text_engine, &self.theme, buf_scale as f32);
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
    }

    fn draw_quick_settings(&mut self, qh: &QueueHandle<Self>) {
        let Some(qs) = &mut self.quick_settings else {
            return;
        };
        if !qs.configured || qs.width == 0 || qs.height == 0 {
            return;
        }

        let buf_scale: u32 = 2;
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

        if let Some(mut canvas) = Canvas::new(phys_w, phys_h) {
            qs.state.render(
                &mut canvas,
                &mut self.text_engine,
                &self.theme,
                &self.system_status,
                self.notifications.dnd,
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
    }

    fn draw_toast_stack(&mut self, qh: &QueueHandle<Self>) {
        let Some(ts) = &mut self.toast_stack else {
            return;
        };
        if !ts.configured || ts.width == 0 || ts.height == 0 {
            return;
        }

        let buf_scale: u32 = 2;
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

        if let Some(mut canvas) = Canvas::new(phys_w, phys_h) {
            self.notifications.render_toasts(
                &mut canvas,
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

    fn apply_overlay_key(&mut self, sym: Keysym, utf8: Option<&str>, qh: &QueueHandle<Self>) -> bool {
        if self.overlay.is_none() {
            return false;
        }
        match sym {
            Keysym::Down | Keysym::Tab => {
                if let Some(ov) = &mut self.overlay {
                    ov.state.move_selection(1);
                    ov.dirty = true;
                }
                self.draw_dirty(qh);
                return true;
            }
            Keysym::Up => {
                if let Some(ov) = &mut self.overlay {
                    ov.state.move_selection(-1);
                    ov.dirty = true;
                }
                self.draw_dirty(qh);
                return true;
            }
            Keysym::BackSpace => {
                if let Some(ov) = &mut self.overlay {
                    ov.state.query.pop();
                    ov.state.rebuild_items(&self.apps, &self.all_windows);
                    ov.dirty = true;
                }
                self.draw_dirty(qh);
                return true;
            }
            _ => {}
        }
        if let Some(txt) = utf8 {
            let printable: String = txt.chars().filter(|c| !c.is_control()).collect();
            if !printable.is_empty() {
                if let Some(ov) = &mut self.overlay {
                    ov.state.query.push_str(&printable);
                    ov.state.rebuild_items(&self.apps, &self.all_windows);
                    ov.dirty = true;
                }
                self.draw_dirty(qh);
                return true;
            }
        }
        false
    }

    fn draw_dirty(&mut self, qh: &QueueHandle<Self>) {
        for idx in 0..self.bars.len() {
            if self.bars[idx].dirty {
                self.draw_bar_idx(idx, qh);
            }
        }
        if self.overlay.as_ref().map(|o| o.dirty).unwrap_or(false) {
            self.draw_overlay(qh);
        }
        if self.quick_settings.as_ref().map(|q| q.dirty).unwrap_or(false) {
            self.draw_quick_settings(qh);
        }
        if self.toast_stack.as_ref().map(|t| t.dirty).unwrap_or(false) {
            self.draw_toast_stack(qh);
        }
    }

    fn trigger_overlay_action(&mut self, action: crate::overlay::OverlayAction, qh: &QueueHandle<Self>) {
        let mut query_buf = self
            .overlay
            .as_ref()
            .map(|o| o.state.query.clone())
            .unwrap_or_default();

        let next_kind = execute_action(action, &mut query_buf);
        match next_kind {
            Some(kind) => {
                if self.overlay.as_ref().map(|o| o.state.kind) == Some(kind) {
                    if let Some(ov) = &mut self.overlay {
                        ov.state.query = query_buf;
                        ov.state.rebuild_items(&self.apps, &self.all_windows);
                        ov.dirty = true;
                    }
                } else {
                    self.open_or_toggle_overlay(kind, None, qh);
                }
            }
            None => {
                self.close_overlay();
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
        _qh: &QueueHandle<Self>,
        _surface: &wl_surface::WlSurface,
        _new_factor: i32,
    ) {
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
        _surface: &wl_surface::WlSurface,
        _time: u32,
    ) {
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
            first.taskbar.show_telemetry = true;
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
            if self.bars.is_empty() {
                self.exit = true;
            }
        } else if self
            .quick_settings
            .as_ref()
            .map(|q| q.layer.wl_surface() == layer.wl_surface())
            .unwrap_or(false)
        {
            self.close_quick_settings();
        } else if self
            .toast_stack
            .as_ref()
            .map(|t| t.layer.wl_surface() == layer.wl_surface())
            .unwrap_or(false)
        {
            self.toast_stack = None;
        } else {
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
    }

    fn press_key(
        &mut self,
        _conn: &Connection,
        qh: &QueueHandle<Self>,
        _keyboard: &wl_keyboard::WlKeyboard,
        _serial: u32,
        event: KeyEvent,
    ) {
        if self.quick_settings.is_some() {
            if event.keysym == Keysym::Escape {
                self.close_quick_settings();
                self.draw_dirty(qh);
            }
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
        _modifiers: Modifiers,
        _layout: u32,
    ) {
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
            let is_qs = self
                .quick_settings
                .as_ref()
                .map(|q| q.layer.wl_surface() == &event.surface)
                .unwrap_or(false);

            if is_qs {
                match event.kind {
                    PointerEventKind::Enter { .. } | PointerEventKind::Motion { .. } => {
                        let dragging = self
                            .quick_settings
                            .as_ref()
                            .map(|q| q.state.dragging_volume)
                            .unwrap_or(false);
                        if dragging {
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
                            if qs.state.hovered.is_some() {
                                qs.state.hovered = None;
                                qs.dirty = true;
                            }
                        }
                    }
                    PointerEventKind::Release { button: BTN_LEFT, .. } => {
                        if let Some(qs) = &mut self.quick_settings {
                            qs.state.dragging_volume = false;
                        }
                    }
                    PointerEventKind::Press { button: BTN_LEFT, .. } => {
                        let hit = self
                            .quick_settings
                            .as_ref()
                            .and_then(|q| q.state.hit_test(event.position.0, event.position.1));
                        match hit {
                            Some(QuickSettingsHit::Close) => self.close_quick_settings(),
                            Some(QuickSettingsHit::OpenSettings) => {
                                self.close_quick_settings();
                                ipc_client::spawn("vexel-settings");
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
                                self.sys_worker.toggle_wifi(self.system_status.wifi_enabled);
                                self.system_status.wifi_enabled = !self.system_status.wifi_enabled;
                                if let Some(qs) = &mut self.quick_settings {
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
                            Some(QuickSettingsHit::SendTestToast) => {
                                self.push_local_notification(
                                    "VEXEL DE",
                                    "Benachrichtigung funktioniert!",
                                    "D-Bus org.freedesktop.Notifications + Toast-Stack aktiv.",
                                    qh,
                                );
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
                            Some(QuickSettingsHit::SetScale(pct)) => {
                                ipc_client::set_scale((pct as f32) / 100.0);
                                self.sync_from_wm();
                            }
                            Some(QuickSettingsHit::SetTheme(id)) => {
                                ipc_client::set_theme(id);
                                self.sync_from_wm();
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
                                self.notifications.close(id);
                                self.sync_taskbar_status_fields();
                                self.sync_toast_surface(qh);
                                if let Some(qs) = &mut self.quick_settings {
                                    qs.dirty = true;
                                }
                            }
                            None => {}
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
                if let PointerEventKind::Press { button: BTN_LEFT, .. } = event.kind {
                    if let Some(id) = self
                        .notifications
                        .hit_test_toast(event.position.0, event.position.1)
                    {
                        self.notifications.dismiss_toast(id);
                        self.sync_toast_surface(qh);
                    }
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
                        if let Some(ov) = &mut self.overlay {
                            if let Some(idx) = ov.state.hit_test_item(event.position.0, event.position.1) {
                                if ov.state.selected != idx || ov.state.hovered_right.is_some() {
                                    ov.state.selected = idx;
                                    ov.state.hovered_right = None;
                                    ov.dirty = true;
                                }
                            } else {
                                let r_idx = ov.state.hit_test_right(event.position.0, event.position.1);
                                if r_idx != ov.state.hovered_right {
                                    ov.state.hovered_right = r_idx;
                                    ov.dirty = true;
                                }
                            }
                        }
                    }
                    PointerEventKind::Press { button: BTN_LEFT, .. } => {
                        let left_act = self.overlay.as_ref().and_then(|ov| {
                            ov.state
                                .hit_test_item(event.position.0, event.position.1)
                                .and_then(|idx| ov.state.items.get(idx))
                                .map(|i| i.action.clone())
                        });
                        if let Some(act) = left_act {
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
                        let next = self.bars[bar_idx]
                            .taskbar
                            .hit_test(event.position.0, event.position.1);
                        if next != self.bars[bar_idx].taskbar.hovered {
                            self.bars[bar_idx].taskbar.hovered = next;
                            self.bars[bar_idx].dirty = true;
                        }
                    }
                    PointerEventKind::Leave { .. } => {
                        if self.bars[bar_idx].taskbar.hovered.is_some() {
                            self.bars[bar_idx].taskbar.hovered = None;
                            self.bars[bar_idx].dirty = true;
                        }
                    }
                    PointerEventKind::Press { button, .. } => {
                        let hit = self.bars[bar_idx]
                            .taskbar
                            .hit_test(event.position.0, event.position.1);
                        let bar_out = self.bars[bar_idx].wl_output.clone();
                        match (hit, button) {
                            (Some(TaskbarHit::TaskBtn(id)), BTN_LEFT) => {
                                self.close_overlay();
                                ipc_client::toggle_window(id);
                                self.sync_from_wm();
                            }
                            (Some(TaskbarHit::TaskBtn(id)), BTN_MIDDLE) => {
                                ipc_client::close_window(id);
                                self.sync_from_wm();
                            }
                            (Some(TaskbarHit::StartBtn), BTN_LEFT) => {
                                self.open_or_toggle_overlay(
                                    OverlayKind::StartMenu,
                                    Some(&bar_out),
                                    qh,
                                );
                            }
                            (Some(TaskbarHit::LauncherBtn), BTN_LEFT) => {
                                self.open_or_toggle_overlay(
                                    OverlayKind::Launcher,
                                    Some(&bar_out),
                                    qh,
                                );
                            }
                            (Some(TaskbarHit::TrayBtn(idx)), BTN_LEFT) => {
                                self.close_overlay();
                                self.close_quick_settings();
                                if let Some(item) = self.tray_items.get(idx) {
                                    self.tray_worker.activate(
                                        item,
                                        event.position.0.round() as i32,
                                        event.position.1.round() as i32,
                                    );
                                }
                            }
                            (Some(TaskbarHit::TrayBtn(idx)), BTN_RIGHT) => {
                                self.close_overlay();
                                self.close_quick_settings();
                                if let Some(item) = self.tray_items.get(idx) {
                                    self.tray_worker.secondary_activate(
                                        item,
                                        event.position.0.round() as i32,
                                        event.position.1.round() as i32,
                                    );
                                }
                            }
                            (Some(TaskbarHit::TelemetryBtn), BTN_LEFT) => {
                                self.close_overlay();
                                self.close_quick_settings();
                                ipc_client::spawn("vexel-taskmgr --tab vexel");
                            }
                            (Some(TaskbarHit::QuickSettingsBtn), BTN_LEFT) => {
                                self.open_or_toggle_quick_settings(Some(&bar_out), qh);
                            }
                            (Some(TaskbarHit::ShowDesktop), BTN_LEFT) => {
                                self.close_overlay();
                                self.close_quick_settings();
                                ipc_client::show_desktop();
                                self.sync_from_wm();
                            }
                            _ => {
                                self.close_overlay();
                                self.close_quick_settings();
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
    Theme::from_file("themes/slate-carbon.toml").unwrap_or_else(|e| {
        eprintln!("Failed to load initial theme from IPC or themes/slate-carbon.toml: {e}");
        std::process::exit(1);
    })
}

fn bind_shell_control_socket() -> Option<UnixListener> {
    let path = default_shell_socket_path();
    if path.exists() {
        let _ = fs::remove_file(&path);
    }
    let listener = UnixListener::bind(&path).ok()?;
    listener.set_nonblocking(true).ok()?;
    info!(socket = %path.display(), "vexel-shell control socket listening");
    Some(listener)
}

fn drain_control_socket(listener: &UnixListener, app: &mut ShellApp, qh: &QueueHandle<ShellApp>) {
    loop {
        match listener.accept() {
            Ok((stream, _)) => {
                let _ = stream.set_read_timeout(Some(Duration::from_millis(50)));
                let reader = BufReader::new(stream);
                for line in reader.lines().map_while(Result::ok) {
                    let trimmed = line.trim();
                    if trimmed == "toggle_launcher" {
                        app.open_or_toggle_overlay(OverlayKind::Launcher, None, qh);
                    } else if trimmed == "toggle_start" {
                        app.open_or_toggle_overlay(OverlayKind::StartMenu, None, qh);
                    } else if trimmed == "toggle_quick_settings" {
                        app.open_or_toggle_quick_settings(None, qh);
                    } else if let Some(rest) = trimmed.strip_prefix("notify ") {
                        let (title, body) = rest
                            .split_once('|')
                            .map(|(t, b)| (t.trim(), b.trim()))
                            .unwrap_or((rest.trim(), ""));
                        if !title.is_empty() {
                            app.push_local_notification("VEXEL", title, body, qh);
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
    tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info")),
        )
        .init();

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
    let tray_worker = TrayWorker::spawn();
    let system_status = SystemStatus::default();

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
        wm_pss_kib: 0,
        shell_pss_kib: 0,
        clock_time,
        clock_date,
        overlay: None,
        quick_settings: None,
        toast_stack: None,
        notifications: NotificationStore::new(),
        notify_daemon,
        system_status,
        sys_worker,
        tray_items: Vec::new(),
        tray_worker,
        apps,
        pointer: None,
        keyboard: None,
        key_repeater: KeyRepeater::desktop_default(),
        exit: false,
        text_engine: TextEngine::new(),
        last_ipc_poll: Instant::now() - Duration::from_secs(1),
        last_stats_poll: Instant::now() - Duration::from_secs(2),
        last_toast_tick: Instant::now(),
    };

    // Initial roundtrip discovers all connected wl_outputs and creates one taskbar per monitor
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

        if let Some((_, sym, utf8)) = app.key_repeater.poll() {
            app.apply_overlay_key(sym, utf8.as_deref(), &qh);
        }

        if let Some(ref listener) = ctrl_socket {
            drain_control_socket(listener, &mut app, &qh);
        }

        app.drain_notifications(&qh);
        app.drain_system_status();

        if app.last_ipc_poll.elapsed() >= Duration::from_millis(180) {
            app.last_ipc_poll = Instant::now();
            app.sync_from_wm();
        }
        app.draw_dirty(&qh);

        if conn.flush().is_err() {
            break;
        }

        if let Some(guard) = event_queue.prepare_read() {
            let mut fds = vec![libc::pollfd {
                fd: guard.connection_fd().as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            }];
            if let Some((_, sym, utf8)) = app.key_repeater.poll() {
            app.apply_overlay_key(sym, utf8.as_deref(), &qh);
        }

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
            let idle_ms = if app.toast_stack.is_some() { 120 } else { 180 };
            let poll_ms = app.key_repeater.poll_timeout_ms(idle_ms);
            let ret = unsafe { libc::poll(fds.as_mut_ptr(), fds.len() as libc::nfds_t, poll_ms) };
            if ret > 0 && (fds[0].revents & libc::POLLIN) != 0 {
                if guard.read().is_err() {
                    break;
                }
            } else {
                drop(guard);
            }
        }
    }
}
