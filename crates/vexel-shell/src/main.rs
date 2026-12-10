mod ipc_client;
mod taskbar;
mod time;

use std::os::fd::AsRawFd;
use std::time::{Duration, Instant};

use smithay_client_toolkit::{
    compositor::{CompositorHandler, CompositorState},
    delegate_compositor, delegate_layer, delegate_output, delegate_pointer, delegate_registry,
    delegate_seat, delegate_shm,
    output::{OutputHandler, OutputState},
    registry::{ProvidesRegistryState, RegistryState},
    registry_handlers,
    seat::{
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
use vexel_protocol::Theme;
use vexel_ui::{Canvas, TextEngine};
use wayland_client::{
    globals::registry_queue_init,
    protocol::{wl_output, wl_pointer, wl_seat, wl_shm, wl_surface},
    Connection, QueueHandle,
};

use crate::taskbar::{TaskbarHit, TaskbarState};
use crate::time::local_clock_strings;

const BTN_LEFT: u32 = 0x110;
const BTN_MIDDLE: u32 = 0x112;

struct ShellApp {
    registry_state: RegistryState,
    seat_state: SeatState,
    output_state: OutputState,
    shm: Shm,
    pool: SlotPool,
    layer: LayerSurface,
    pointer: Option<wl_pointer::WlPointer>,

    width: u32,
    height: u32,
    configured: bool,
    dirty: bool,
    exit: bool,

    text_engine: TextEngine,
    taskbar: TaskbarState,
    last_ipc_poll: Instant,
    last_stats_poll: Instant,
}

impl ShellApp {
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

    fn draw(&mut self, qh: &QueueHandle<Self>) {
        if !self.configured || self.width == 0 || self.height == 0 {
            return;
        }

        // Render at 2x buffer scale for razor-sharp HiDPI text across any fractional output scale!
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
        if self.dirty {
            self.draw(qh);
        }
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
    fn closed(&mut self, _conn: &Connection, _qh: &QueueHandle<Self>, _layer: &LayerSurface) {
        self.exit = true;
    }

    fn configure(
        &mut self,
        _conn: &Connection,
        qh: &QueueHandle<Self>,
        _layer: &LayerSurface,
        configure: LayerSurfaceConfigure,
        _serial: u32,
    ) {
        if configure.new_size.0 > 0 {
            self.width = configure.new_size.0;
        }
        if configure.new_size.1 > 0 {
            self.height = configure.new_size.1;
        }
        self.configured = true;
        self.dirty = true;
        self.draw(qh);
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
    }

    fn remove_seat(&mut self, _conn: &Connection, _qh: &QueueHandle<Self>, _seat: wl_seat::WlSeat) {}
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
                            ipc_client::toggle_window(id);
                            self.sync_from_wm();
                        }
                        (Some(TaskbarHit::TaskBtn(id)), BTN_MIDDLE) => {
                            ipc_client::close_window(id);
                            self.sync_from_wm();
                        }
                        (Some(TaskbarHit::StartBtn), BTN_LEFT)
                        | (Some(TaskbarHit::LauncherBtn), BTN_LEFT) => {
                            // Opens terminal until Etappe 2.3 adds the Start Menu & Quick Launcher overlays
                            ipc_client::spawn("foot -f monospace:size=11");
                            self.sync_from_wm();
                        }
                        (Some(TaskbarHit::ShowDesktop), BTN_LEFT) => {
                            ipc_client::show_desktop();
                            self.sync_from_wm();
                        }
                        _ => {}
                    }
                }
                _ => {}
            }
        }

        if self.dirty {
            self.draw(qh);
        }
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

    let compositor = CompositorState::bind(&globals, &qh).expect("wl_compositor unavailable");
    let layer_shell = LayerShell::bind(&globals, &qh).expect("zwlr_layer_shell_v1 unavailable");
    let shm = Shm::bind(&globals, &qh).expect("wl_shm unavailable");

    let theme = load_initial_theme();
    let bar_h = theme.geometry.taskbar_height.max(32);

    let surface = compositor.create_surface(&qh);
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

    let pool = SlotPool::new((1920 * bar_h * 4 * 2) as usize, &shm).expect("failed to create wl_shm pool");
    let (clock_time, clock_date) = local_clock_strings();

    let mut app = ShellApp {
        registry_state: RegistryState::new(&globals),
        seat_state: SeatState::new(&globals, &qh),
        output_state: OutputState::new(&globals, &qh),
        shm,
        pool,
        layer,
        pointer: None,
        width: 1280,
        height: bar_h,
        configured: false,
        dirty: true,
        exit: false,
        text_engine: TextEngine::new(),
        taskbar: TaskbarState::new(theme, clock_time, clock_date),
        last_ipc_poll: Instant::now() - Duration::from_secs(1),
        last_stats_poll: Instant::now() - Duration::from_secs(2),
    };

    info!(height = bar_h, "vexel-shell taskbar started (wl_shm + tiny-skia)");

    while !app.exit {
        if let Err(err) = event_queue.dispatch_pending(&mut app) {
            error!(error = %err, "Wayland dispatch error — exiting vexel-shell");
            break;
        }

        if app.last_ipc_poll.elapsed() >= Duration::from_millis(180) {
            app.last_ipc_poll = Instant::now();
            app.sync_from_wm();
            if app.dirty {
                app.draw(&qh);
            }
        }

        if conn.flush().is_err() {
            break;
        }

        if let Some(guard) = event_queue.prepare_read() {
            let mut pfd = libc::pollfd {
                fd: guard.connection_fd().as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            };
            let ret = unsafe { libc::poll(&mut pfd, 1, 150) };
            if ret > 0 && (pfd.revents & libc::POLLIN) != 0 {
                if guard.read().is_err() {
                    break;
                }
            } else {
                drop(guard);
            }
        }
    }
}
