mod apps;
mod calc;
mod ipc_client;
mod overlay;
mod taskbar;
mod time;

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
use vexel_protocol::Theme;
use vexel_ui::{Canvas, TextEngine};
use wayland_client::{
    globals::registry_queue_init,
    protocol::{wl_keyboard, wl_output, wl_pointer, wl_seat, wl_shm, wl_surface},
    Connection, QueueHandle,
};

use crate::apps::{scan_desktop_apps, DesktopApp};
use crate::overlay::{execute_action, OverlayKind, OverlayState};
use crate::taskbar::{TaskbarHit, TaskbarState};
use crate::time::local_clock_strings;

const BTN_LEFT: u32 = 0x110;
const BTN_MIDDLE: u32 = 0x112;

struct ActiveOverlay {
    layer: LayerSurface,
    pool: SlotPool,
    width: u32,
    height: u32,
    configured: bool,
    dirty: bool,
    state: OverlayState,
}

struct ShellApp {
    registry_state: RegistryState,
    compositor_state: CompositorState,
    layer_shell: LayerShell,
    seat_state: SeatState,
    output_state: OutputState,
    shm: Shm,

    // Persistent Bottom Taskbar
    pool: SlotPool,
    layer: LayerSurface,
    width: u32,
    height: u32,
    configured: bool,
    dirty: bool,

    // On-Demand Quick Launcher or Start Menu Overlay
    overlay: Option<ActiveOverlay>,
    apps: Vec<DesktopApp>,

    pointer: Option<wl_pointer::WlPointer>,
    keyboard: Option<wl_keyboard::WlKeyboard>,
    exit: bool,

    text_engine: TextEngine,
    taskbar: TaskbarState,
    last_ipc_poll: Instant,
    last_stats_poll: Instant,
}

impl ShellApp {
    fn open_or_toggle_overlay(&mut self, kind: OverlayKind, qh: &QueueHandle<Self>) {
        if let Some(active) = &self.overlay {
            if active.state.kind == kind {
                self.close_overlay();
                return;
            }
        }
        self.close_overlay();
        self.sync_from_wm();

        let state = OverlayState::new(kind, &self.apps, &self.taskbar.windows);
        let (w, h) = state.logical_size();

        let surface = self.compositor_state.create_surface(qh);
        let ns = match kind {
            OverlayKind::Launcher => "vexel-launcher",
            OverlayKind::StartMenu => "vexel-start-menu",
        };
        let layer = self
            .layer_shell
            .create_layer_surface(qh, surface, Layer::Overlay, Some(ns), None);

        match kind {
            OverlayKind::Launcher => {
                layer.set_anchor(Anchor::TOP);
                layer.set_margin(88, 0, 0, 0);
            }
            OverlayKind::StartMenu => {
                layer.set_anchor(Anchor::BOTTOM | Anchor::LEFT);
                layer.set_margin(0, 0, (self.height as i32) + 6, 6);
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
        self.taskbar.start_open = kind == OverlayKind::StartMenu;
        self.taskbar.launcher_open = kind == OverlayKind::Launcher;
        self.dirty = true;
    }

    fn close_overlay(&mut self) {
        if self.overlay.take().is_some() {
            self.taskbar.start_open = false;
            self.taskbar.launcher_open = false;
            self.dirty = true;
        }
    }

    fn sync_from_wm(&mut self) {
        let mut changed = false;

        if let Some(windows) = ipc_client::list_windows() {
            if serde_json::to_string(&windows).ok() != serde_json::to_string(&self.taskbar.windows).ok() {
                self.taskbar.windows = windows;
                changed = true;
            }
        }

        if let Some(theme) = ipc_client::get_theme() {
            let new_h = theme.geometry.taskbar_height.max(32);
            let old_key = (
                self.taskbar.theme.meta.id.clone(),
                (self.taskbar.theme.typography.ui_scale * 1000.0).round() as u32,
            );
            let new_key = (
                theme.meta.id.clone(),
                (theme.typography.ui_scale * 1000.0).round() as u32,
            );
            if old_key != new_key {
                self.taskbar.theme = theme;
                if new_h != self.height {
                    self.height = new_h;
                    self.layer.set_size(0, new_h);
                    self.layer.set_exclusive_zone(new_h as i32);
                    self.layer.commit();
                }
                if let Some(ov) = &mut self.overlay {
                    ov.dirty = true;
                }
                changed = true;
            }
        }

        let (t, d) = local_clock_strings();
        if t != self.taskbar.clock_time || d != self.taskbar.clock_date {
            self.taskbar.clock_time = t;
            self.taskbar.clock_date = d;
            changed = true;
        }

        if self.last_stats_poll.elapsed() >= Duration::from_secs(1) {
            self.last_stats_poll = Instant::now();
            let sh_pss = ipc_client::read_self_pss_kib();
            let wm_pss = ipc_client::get_stats()
                .map(|s| s.wm_pss_kib)
                .unwrap_or(self.taskbar.wm_pss_kib);
            if sh_pss != self.taskbar.shell_pss_kib || wm_pss != self.taskbar.wm_pss_kib {
                self.taskbar.shell_pss_kib = sh_pss;
                self.taskbar.wm_pss_kib = wm_pss;
                changed = true;
            }
        }

        if changed {
            self.dirty = true;
        }
    }

    fn draw_taskbar(&mut self, qh: &QueueHandle<Self>) {
        if !self.configured || self.width == 0 || self.height == 0 {
            return;
        }

        let buf_scale: u32 = 2;
        let phys_w = self.width * buf_scale;
        let phys_h = self.height * buf_scale;
        let stride = phys_w as i32 * 4;

        let Ok((buffer, shm_canvas)) = self.pool.create_buffer(
            phys_w as i32,
            phys_h as i32,
            stride,
            wl_shm::Format::Argb8888,
        ) else {
            warn!("failed to allocate wl_shm buffer for taskbar");
            return;
        };

        if let Some(mut canvas) = Canvas::new(phys_w, phys_h) {
            self.taskbar.render(&mut canvas, &mut self.text_engine, buf_scale as f32);
            canvas.write_wl_shm_argb8888(shm_canvas);
        }

        let surface = self.layer.wl_surface();
        surface.set_buffer_scale(buf_scale as i32);
        surface.damage_buffer(0, 0, phys_w as i32, phys_h as i32);
        surface.frame(qh, surface.clone());
        if let Err(err) = buffer.attach_to(surface) {
            warn!(error = ?err, "failed to attach taskbar buffer");
            return;
        }
        surface.commit();
        self.dirty = false;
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
                .render(&mut canvas, &mut self.text_engine, &self.taskbar.theme, buf_scale as f32);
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

    fn draw_dirty(&mut self, qh: &QueueHandle<Self>) {
        if self.dirty {
            self.draw_taskbar(qh);
        }
        if self.overlay.as_ref().map(|o| o.dirty).unwrap_or(false) {
            self.draw_overlay(qh);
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
                        ov.state.rebuild_items(&self.apps, &self.taskbar.windows);
                        ov.dirty = true;
                    }
                } else {
                    self.open_or_toggle_overlay(kind, qh);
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
    fn new_output(&mut self, _conn: &Connection, _qh: &QueueHandle<Self>, _output: wl_output::WlOutput) {}
    fn update_output(&mut self, _conn: &Connection, _qh: &QueueHandle<Self>, _output: wl_output::WlOutput) {}
    fn output_destroyed(&mut self, _conn: &Connection, _qh: &QueueHandle<Self>, _output: wl_output::WlOutput) {}
}

impl LayerShellHandler for ShellApp {
    fn closed(&mut self, _conn: &Connection, _qh: &QueueHandle<Self>, layer: &LayerSurface) {
        if layer.wl_surface() == self.layer.wl_surface() {
            self.exit = true;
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
        if layer.wl_surface() == self.layer.wl_surface() {
            if configure.new_size.0 > 0 {
                self.width = configure.new_size.0;
            }
            if configure.new_size.1 > 0 {
                self.height = configure.new_size.1;
            }
            self.configured = true;
            self.dirty = true;
            self.draw_taskbar(qh);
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
        // Clicking away onto a window closes the overlay smoothly
        let is_overlay = self
            .overlay
            .as_ref()
            .map(|o| o.layer.wl_surface() == surface)
            .unwrap_or(false);
        if is_overlay {
            self.close_overlay();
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
        if self.overlay.is_none() {
            return;
        }

        match event.keysym {
            Keysym::Escape => {
                self.close_overlay();
                self.draw_dirty(qh);
                return;
            }
            Keysym::Down | Keysym::Tab => {
                if let Some(ov) = &mut self.overlay {
                    ov.state.move_selection(1);
                    ov.dirty = true;
                }
                self.draw_dirty(qh);
                return;
            }
            Keysym::Up => {
                if let Some(ov) = &mut self.overlay {
                    ov.state.move_selection(-1);
                    ov.dirty = true;
                }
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
            Keysym::BackSpace => {
                if let Some(ov) = &mut self.overlay {
                    ov.state.query.pop();
                    ov.state.rebuild_items(&self.apps, &self.taskbar.windows);
                    ov.dirty = true;
                }
                self.draw_dirty(qh);
                return;
            }
            _ => {}
        }

        if let Some(txt) = event.utf8 {
            let printable: String = txt.chars().filter(|c| !c.is_control()).collect();
            if !printable.is_empty() {
                if let Some(ov) = &mut self.overlay {
                    ov.state.query.push_str(&printable);
                    ov.state.rebuild_items(&self.apps, &self.taskbar.windows);
                    ov.dirty = true;
                }
                self.draw_dirty(qh);
            }
        }
    }

    fn release_key(
        &mut self,
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
        _keyboard: &wl_keyboard::WlKeyboard,
        _serial: u32,
        _event: KeyEvent,
    ) {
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
        let taskbar_wl = self.layer.wl_surface().clone();

        for event in events {
            let is_taskbar = event.surface == taskbar_wl;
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
            } else if is_taskbar {
                match event.kind {
                    PointerEventKind::Enter { .. } | PointerEventKind::Motion { .. } => {
                        let next = self.taskbar.hit_test(event.position.0, event.position.1);
                        if next != self.taskbar.hovered {
                            self.taskbar.hovered = next;
                            self.dirty = true;
                        }
                    }
                    PointerEventKind::Leave { .. } => {
                        if self.taskbar.hovered.is_some() {
                            self.taskbar.hovered = None;
                            self.dirty = true;
                        }
                    }
                    PointerEventKind::Press { button, .. } => {
                        let hit = self.taskbar.hit_test(event.position.0, event.position.1);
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
                                self.open_or_toggle_overlay(OverlayKind::StartMenu, qh);
                            }
                            (Some(TaskbarHit::LauncherBtn), BTN_LEFT) => {
                                self.open_or_toggle_overlay(OverlayKind::Launcher, qh);
                            }
                            (Some(TaskbarHit::ShowDesktop), BTN_LEFT) => {
                                self.close_overlay();
                                ipc_client::show_desktop();
                                self.sync_from_wm();
                            }
                            _ => {
                                self.close_overlay();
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
                    match line.trim() {
                        "toggle_launcher" => app.open_or_toggle_overlay(OverlayKind::Launcher, qh),
                        "toggle_start" => app.open_or_toggle_overlay(OverlayKind::StartMenu, qh),
                        _ => {}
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
    let bar_h = theme.geometry.taskbar_height.max(32);

    let surface = compositor_state.create_surface(&qh);
    let layer = layer_shell.create_layer_surface(
        &qh,
        surface,
        Layer::Top,
        Some("vexel-taskbar"),
        None,
    );
    layer.set_anchor(Anchor::BOTTOM | Anchor::LEFT | Anchor::RIGHT);
    layer.set_size(0, bar_h);
    layer.set_exclusive_zone(bar_h as i32);
    layer.set_keyboard_interactivity(KeyboardInteractivity::None);
    layer.commit();

    let pool = SlotPool::new((1920 * bar_h * 4 * 2) as usize, &shm)
        .expect("failed to create wl_shm pool");
    let (clock_time, clock_date) = local_clock_strings();
    let apps = scan_desktop_apps();
    let ctrl_socket = bind_shell_control_socket();

    info!(
        height = bar_h,
        apps_found = apps.len(),
        "vexel-shell started (taskbar + quick launcher + start menu)"
    );

    let mut app = ShellApp {
        registry_state: RegistryState::new(&globals),
        compositor_state,
        layer_shell,
        seat_state: SeatState::new(&globals, &qh),
        output_state: OutputState::new(&globals, &qh),
        shm,
        pool,
        layer,
        width: 1280,
        height: bar_h,
        configured: false,
        dirty: true,
        overlay: None,
        apps,
        pointer: None,
        keyboard: None,
        exit: false,
        text_engine: TextEngine::new(),
        taskbar: TaskbarState::new(theme, clock_time, clock_date),
        last_ipc_poll: Instant::now() - Duration::from_secs(1),
        last_stats_poll: Instant::now() - Duration::from_secs(2),
    };

    while !app.exit {
        if let Err(err) = event_queue.dispatch_pending(&mut app) {
            error!(error = %err, "Wayland dispatch error — exiting vexel-shell");
            break;
        }

        if let Some(ref listener) = ctrl_socket {
            drain_control_socket(listener, &mut app, &qh);
        }

        if app.last_ipc_poll.elapsed() >= Duration::from_millis(180) {
            app.last_ipc_poll = Instant::now();
            app.sync_from_wm();
            app.draw_dirty(&qh);
        }

        if conn.flush().is_err() {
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
            let ret = unsafe { libc::poll(fds.as_mut_ptr(), fds.len() as libc::nfds_t, 150) };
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
