mod backend;
mod ui;

use std::collections::HashSet;
use std::io::{BufRead, BufReader, Write};
use std::os::fd::AsRawFd;
use std::os::unix::net::UnixStream;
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
use tracing::{error, info};
use tracing_subscriber::EnvFilter;
use vexel_protocol::ipc::default_socket_path;
use vexel_protocol::{IpcMethod, IpcRequest, IpcResponse, Theme};
use vexel_ui::{Canvas, KeyRepeater, TextEngine};
use wayland_client::{
    globals::registry_queue_init,
    protocol::{wl_keyboard, wl_output, wl_pointer, wl_seat, wl_shm, wl_surface},
    Connection, QueueHandle,
};

use crate::backend::{
    apply_install_state, copy_to_clipboard, curated_catalog, detect_system_binaries,
    infer_category, Category, InstalledProfilePkg, NixSystemInfo, PackageEntry, StoreWorker,
    WorkerCmd, WorkerEvent,
};
use crate::ui::{RenderView, StoreHit, StoreRenderer, StoreTab};

const BTN_LEFT: u32 = 0x110;
const BUF_SCALE: u32 = 2;
const FALLBACK_THEME_TOML: &str = include_str!("../../../themes/slate-carbon.toml");

struct StoreApp {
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
    tab: StoreTab,
    category: Category,
    query: String,
    search_focused: bool,

    curated: Vec<PackageEntry>,
    search_results: Vec<PackageEntry>,
    installed_profile: Vec<InstalledProfilePkg>,
    sys_bins: HashSet<String>,
    sys_info: NixSystemInfo,
    last_search_fallback: bool,

    visible_packages: Vec<PackageEntry>,
    selected: Option<usize>,
    scroll_row: usize,
    hovered: Option<StoreHit>,

    worker: StoreWorker,
    busy_label: Option<String>,
    logs: Vec<String>,
    status_msg: String,
    status_is_err: bool,
    status_until: Option<Instant>,
    last_theme_poll: Instant,

    text_engine: TextEngine,
    renderer: StoreRenderer,
    canvas: Option<Canvas>,

    pointer: Option<wl_pointer::WlPointer>,
    keyboard: Option<wl_keyboard::WlKeyboard>,
    modifiers: Modifiers,
    pointer_pos: (f64, f64),
    key_repeater: KeyRepeater<(u32, Keysym, Option<String>)>,
}

impl StoreApp {
    fn set_status(&mut self, msg: impl Into<String>, is_err: bool) {
        self.status_msg = msg.into();
        self.status_is_err = is_err;
        self.status_until = Some(Instant::now() + Duration::from_secs(6));
        self.dirty = true;
    }

    fn push_log(&mut self, line: String) {
        if self.logs.len() >= 120 {
            self.logs.drain(..40);
        }
        self.logs.push(line);
        self.dirty = true;
    }

    fn rebuild_visible_packages(&mut self) {
        let mut list: Vec<PackageEntry> = match self.tab {
            StoreTab::Discover => self
                .curated
                .iter()
                .filter(|p| self.category == Category::All || p.category == self.category)
                .cloned()
                .collect(),
            StoreTab::Search => self.search_results.clone(),
            StoreTab::Installed => self
                .installed_profile
                .iter()
                .map(|ip| {
                    if let Some(c) = self
                        .curated
                        .iter()
                        .find(|c| c.attr.eq_ignore_ascii_case(&ip.attr))
                    {
                        let mut cloned = c.clone();
                        cloned.profile_element = Some(ip.element_key.clone());
                        cloned
                    } else {
                        PackageEntry {
                            attr: ip.attr.clone(),
                            name: ip.attr.clone(),
                            version: "profile".to_string(),
                            description: ip.store_path.clone(),
                            category: infer_category(&ip.attr, ""),
                            profile_element: Some(ip.element_key.clone()),
                            in_system: self.sys_bins.contains(&ip.attr.to_ascii_lowercase()),
                        }
                    }
                })
                .collect(),
            StoreTab::System => Vec::new(),
        };

        apply_install_state(&mut list, &self.installed_profile, &self.sys_bins);
        self.visible_packages = list;

        if self.visible_packages.is_empty() {
            self.selected = None;
            self.scroll_row = 0;
        } else {
            let sel = self
                .selected
                .unwrap_or(0)
                .min(self.visible_packages.len().saturating_sub(1));
            self.selected = Some(sel);
            self.clamp_scroll();
        }
        self.dirty = true;
    }

    fn clamp_scroll(&mut self) {
        let vis = self.renderer.visible_rows.max(1);
        let max_scroll = self.visible_packages.len().saturating_sub(vis);
        self.scroll_row = self.scroll_row.min(max_scroll);
        if let Some(sel) = self.selected {
            if sel < self.scroll_row {
                self.scroll_row = sel;
            } else if sel >= self.scroll_row + vis {
                self.scroll_row = sel + 1 - vis;
            }
        }
    }

    fn trigger_search(&mut self) {
        let q = self.query.trim().to_string();
        if q.is_empty() {
            self.tab = StoreTab::Discover;
            self.rebuild_visible_packages();
            return;
        }
        self.tab = StoreTab::Search;
        self.search_focused = false;
        self.logs.clear();
        self.worker.send(WorkerCmd::Search(q));
        self.dirty = true;
    }

    fn handle_hit(&mut self, hit: StoreHit) {
        match hit {
            StoreHit::SelectTab(tab) => {
                self.tab = tab;
                self.search_focused = false;
                self.selected = Some(0);
                self.scroll_row = 0;
                if tab == StoreTab::System {
                    self.worker.send(WorkerCmd::RefreshSystemInfo);
                }
                self.rebuild_visible_packages();
            }
            StoreHit::SelectCategory(cat) => {
                self.tab = StoreTab::Discover;
                self.category = cat;
                self.selected = Some(0);
                self.scroll_row = 0;
                self.rebuild_visible_packages();
            }
            StoreHit::SearchInput => {
                self.search_focused = true;
                self.dirty = true;
            }
            StoreHit::RunSearch => {
                self.trigger_search();
            }
            StoreHit::Refresh => {
                self.sys_bins = detect_system_binaries();
                self.worker.send(WorkerCmd::RefreshInstalled);
                self.set_status(vexel_i18n::t("store.status.refreshed"), false);
            }
            StoreHit::SelectRow(idx) => {
                if idx < self.visible_packages.len() {
                    self.selected = Some(idx);
                    self.search_focused = false;
                    self.dirty = true;
                }
            }
            StoreHit::InstallPkg => {
                if self.busy_label.is_some() {
                    return;
                }
                if let Some(pkg) = self.selected.and_then(|i| self.visible_packages.get(i)) {
                    let attr = pkg.attr.clone();
                    self.logs.clear();
                    self.worker.send(WorkerCmd::Install(attr));
                }
            }
            StoreHit::RemovePkg => {
                if self.busy_label.is_some() {
                    return;
                }
                if let Some(pkg) = self.selected.and_then(|i| self.visible_packages.get(i)) {
                    if let Some(el) = pkg.profile_element.clone() {
                        let attr = pkg.attr.clone();
                        self.logs.clear();
                        self.worker.send(WorkerCmd::Remove {
                            element_key: el,
                            attr,
                        });
                    }
                }
            }
            StoreHit::RunOncePkg => {
                if self.busy_label.is_some() {
                    return;
                }
                if let Some(pkg) = self.selected.and_then(|i| self.visible_packages.get(i)) {
                    let attr = pkg.attr.clone();
                    self.worker.send(WorkerCmd::RunOnce(attr));
                }
            }
            StoreHit::CopySnippet => {
                if let Some(pkg) = self.selected.and_then(|i| self.visible_packages.get(i)) {
                    let snip = pkg.nix_snippet();
                    if copy_to_clipboard(&snip) {
                        self.set_status(
                            vexel_i18n::tf("store.status.copied", &[("snippet", &snip)]),
                            false,
                        );
                    } else {
                        self.set_status(vexel_i18n::t("store.status.copy_failed"), true);
                    }
                }
            }
            StoreHit::UpgradeAll => {
                if self.busy_label.is_some() {
                    return;
                }
                self.logs.clear();
                self.worker.send(WorkerCmd::UpgradeAll);
            }
            StoreHit::GarbageCollect => {
                if self.busy_label.is_some() {
                    return;
                }
                self.logs.clear();
                self.worker.send(WorkerCmd::GarbageCollect);
            }
        }
    }

    fn poll_worker(&mut self) {
        let events = self.worker.drain_events();
        for ev in events {
            match ev {
                WorkerEvent::InstalledLoaded(list) => {
                    self.installed_profile = list;
                    self.rebuild_visible_packages();
                }
                WorkerEvent::SystemInfoLoaded(info) => {
                    self.sys_info = info;
                    self.dirty = true;
                }
                WorkerEvent::SearchResults {
                    results,
                    used_fallback,
                } => {
                    self.search_results = results;
                    self.last_search_fallback = used_fallback;
                    self.selected = if self.search_results.is_empty() {
                        None
                    } else {
                        Some(0)
                    };
                    self.scroll_row = 0;
                    self.rebuild_visible_packages();
                }
                WorkerEvent::TaskStarted(label) => {
                    self.busy_label = Some(label);
                    self.dirty = true;
                }
                WorkerEvent::TaskLog(line) => {
                    self.push_log(line);
                }
                WorkerEvent::TaskFinished { ok, message } => {
                    self.busy_label = None;
                    if !message.is_empty() {
                        self.set_status(message, !ok);
                    } else {
                        self.dirty = true;
                    }
                }
            }
        }
    }

    fn handle_key_action(&mut self, sym: Keysym, utf8: Option<&str>) {
        if self.modifiers.ctrl && (sym == Keysym::f || sym == Keysym::F) {
            self.search_focused = true;
            self.dirty = true;
            return;
        }
        if !self.search_focused && sym == Keysym::slash {
            self.search_focused = true;
            self.dirty = true;
            return;
        }

        if self.search_focused {
            match sym {
                Keysym::Escape => {
                    if !self.query.is_empty() {
                        self.query.clear();
                    }
                    self.search_focused = false;
                    self.dirty = true;
                }
                Keysym::Return | Keysym::KP_Enter => {
                    self.trigger_search();
                }
                Keysym::BackSpace => {
                    self.query.pop();
                    self.dirty = true;
                }
                _ => {
                    if !self.modifiers.ctrl && !self.modifiers.alt {
                        if let Some(txt) = utf8 {
                            for ch in txt.chars() {
                                if !ch.is_control() {
                                    self.query.push(ch);
                                    self.dirty = true;
                                }
                            }
                        }
                    }
                }
            }
            return;
        }

        match sym {
            Keysym::Up | Keysym::k => {
                if let Some(sel) = self.selected {
                    if sel > 0 {
                        self.selected = Some(sel - 1);
                        self.clamp_scroll();
                        self.dirty = true;
                    }
                }
            }
            Keysym::Down | Keysym::j => {
                if let Some(sel) = self.selected {
                    if sel + 1 < self.visible_packages.len() {
                        self.selected = Some(sel + 1);
                        self.clamp_scroll();
                        self.dirty = true;
                    }
                } else if !self.visible_packages.is_empty() {
                    self.selected = Some(0);
                    self.clamp_scroll();
                    self.dirty = true;
                }
            }
            Keysym::Page_Up => {
                let step = self.renderer.visible_rows.max(1);
                if let Some(sel) = self.selected {
                    self.selected = Some(sel.saturating_sub(step));
                    self.clamp_scroll();
                    self.dirty = true;
                }
            }
            Keysym::Page_Down => {
                let step = self.renderer.visible_rows.max(1);
                if let Some(sel) = self.selected {
                    self.selected = Some((sel + step).min(self.visible_packages.len().saturating_sub(1)));
                    self.clamp_scroll();
                    self.dirty = true;
                }
            }
            Keysym::r if self.modifiers.ctrl => {
                self.handle_hit(StoreHit::Refresh);
            }
            Keysym::c if self.modifiers.ctrl => {
                self.handle_hit(StoreHit::CopySnippet);
            }
            _ => {}
        }
    }

    fn poll_theme(&mut self) {
        if self.last_theme_poll.elapsed() < Duration::from_secs(2) {
            return;
        }
        self.last_theme_poll = Instant::now();
        if let Some(new_theme) = query_wm_theme() {
            if new_theme.meta.id != self.theme.meta.id
                || (new_theme.typography.ui_scale - self.theme.typography.ui_scale).abs() > 0.01
            {
                self.theme = new_theme;
                self.dirty = true;
            }
        }
    }

    fn render(&mut self) {
        let bw = (self.width * BUF_SCALE).max(1);
        let bh = (self.height * BUF_SCALE).max(1);

        let needs_new = self
            .canvas
            .as_ref()
            .map(|c| c.width() != bw || c.height() != bh)
            .unwrap_or(true);
        if needs_new {
            self.canvas = Canvas::new(bw, bh);
        }
        let Some(canvas) = self.canvas.as_mut() else {
            return;
        };

        let view = RenderView {
            theme: &self.theme,
            tab: self.tab,
            category: self.category,
            query: &self.query,
            search_focused: self.search_focused,
            packages: &self.visible_packages,
            selected: self.selected,
            scroll_row: self.scroll_row,
            hovered: self.hovered.as_ref(),
            sys_info: &self.sys_info,
            busy_label: self.busy_label.as_deref(),
            logs: &self.logs,
            status_msg: &self.status_msg,
            status_is_err: self.status_is_err,
            last_search_fallback: self.last_search_fallback,
        };

        self.renderer
            .render(canvas, &mut self.text_engine, &view, BUF_SCALE as f32);

        let stride = (bw * 4) as i32;
        if let Ok((buffer, shm_slice)) =
            self.pool
                .create_buffer(bw as i32, bh as i32, stride, wl_shm::Format::Xrgb8888)
        {
            canvas.write_wl_shm_argb8888(shm_slice);
            let surface = self.window.wl_surface();
            surface.set_buffer_scale(BUF_SCALE as i32);
            let _ = buffer.attach_to(surface);
            surface.damage_buffer(0, 0, bw as i32, bh as i32);
            surface.commit();
        }
        self.dirty = false;
    }
}

fn query_wm_theme() -> Option<Theme> {
    let sock = default_socket_path();
    let mut stream = UnixStream::connect(&sock).ok()?;
    let _ = stream.set_read_timeout(Some(Duration::from_millis(80)));
    let _ = stream.set_write_timeout(Some(Duration::from_millis(80)));
    let req = IpcRequest::new(1, IpcMethod::GetTheme);
    let payload = serde_json::to_string(&req).ok()?;
    writeln!(stream, "{payload}").ok()?;
    stream.flush().ok()?;
    let mut line = String::new();
    let mut reader = BufReader::new(stream);
    reader.read_line(&mut line).ok()?;
    let resp: IpcResponse = serde_json::from_str(&line).ok()?;
    serde_json::from_value(resp.result?).ok()
}

impl CompositorHandler for StoreApp {
    fn scale_factor_changed(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_surface::WlSurface, _: i32) {}
    fn transform_changed(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_surface::WlSurface, _: wl_output::Transform) {}
    fn frame(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_surface::WlSurface, _: u32) {}
    fn surface_enter(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_surface::WlSurface, _: &wl_output::WlOutput) {}
    fn surface_leave(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_surface::WlSurface, _: &wl_output::WlOutput) {}
}

impl OutputHandler for StoreApp {
    fn output_state(&mut self) -> &mut OutputState {
        &mut self.output_state
    }
    fn new_output(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_output::WlOutput) {}
    fn update_output(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_output::WlOutput) {}
    fn output_destroyed(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_output::WlOutput) {}
}

impl WindowHandler for StoreApp {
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
        let (w, h) = configure.new_size;
        if let Some(nw) = w {
            self.width = nw.get().max(640);
        }
        if let Some(nh) = h {
            self.height = nh.get().max(420);
        }
        self.configured = true;
        self.dirty = true;
    }
}

impl SeatHandler for StoreApp {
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
        if capability == Capability::Pointer && self.pointer.is_none() {
            if let Ok(p) = self.seat_state.get_pointer(qh, &seat) {
                self.pointer = Some(p);
            }
        }
        if capability == Capability::Keyboard && self.keyboard.is_none() {
            if let Ok(k) = self.seat_state.get_keyboard(qh, &seat, None) {
                self.keyboard = Some(k);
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
    fn remove_seat(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_seat::WlSeat) {}
}

impl PointerHandler for StoreApp {
    fn pointer_frame(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &wl_pointer::WlPointer,
        events: &[PointerEvent],
    ) {
        for ev in events {
            self.pointer_pos = ev.position;
            match ev.kind {
                PointerEventKind::Enter { .. } | PointerEventKind::Motion { .. } => {
                    let next = self.renderer.hit_test(ev.position.0, ev.position.1);
                    if next != self.hovered {
                        self.hovered = next;
                        self.dirty = true;
                    }
                }
                PointerEventKind::Leave { .. } => {
                    if self.hovered.is_some() {
                        self.hovered = None;
                        self.dirty = true;
                    }
                }
                PointerEventKind::Press { button: BTN_LEFT, .. } => {
                    if let Some(hit) = self.renderer.hit_test(ev.position.0, ev.position.1) {
                        self.handle_hit(hit);
                    } else if self.search_focused {
                        self.search_focused = false;
                        self.dirty = true;
                    }
                }
                PointerEventKind::Axis { vertical, .. } => {
                    let delta = if vertical.discrete != 0 {
                        vertical.discrete
                    } else if vertical.absolute.abs() > 0.1 {
                        if vertical.absolute > 0.0 { 1 } else { -1 }
                    } else {
                        0
                    };
                    if delta != 0 && !self.visible_packages.is_empty() {
                        let vis = self.renderer.visible_rows.max(1);
                        let max_scroll = self.visible_packages.len().saturating_sub(vis);
                        if delta > 0 {
                            self.scroll_row = (self.scroll_row + delta as usize).min(max_scroll);
                        } else {
                            self.scroll_row = self.scroll_row.saturating_sub((-delta) as usize);
                        }
                        self.dirty = true;
                    }
                }
                _ => {}
            }
        }
    }
}

impl KeyboardHandler for StoreApp {
    fn enter(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_keyboard::WlKeyboard, _: &wl_surface::WlSurface, _: u32, _: &[u32], _: &[Keysym]) {}
    fn leave(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_keyboard::WlKeyboard, _: &wl_surface::WlSurface, _: u32) {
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
        self.handle_key_action(event.keysym, event.utf8.as_deref());
        self.key_repeater
            .on_press((event.raw_code, event.keysym, event.utf8));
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

impl ShmHandler for StoreApp {
    fn shm_state(&mut self) -> &mut Shm {
        &mut self.shm
    }
}

delegate_compositor!(StoreApp);
delegate_output!(StoreApp);
delegate_shm!(StoreApp);
delegate_seat!(StoreApp);
delegate_keyboard!(StoreApp);
delegate_pointer!(StoreApp);
delegate_xdg_shell!(StoreApp);
delegate_xdg_window!(StoreApp);
delegate_registry!(StoreApp);

impl ProvidesRegistryState for StoreApp {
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
    let pool = SlotPool::new(1120 * 700 * 4 * 4, &shm).expect("failed to create shm pool");

    let surface = compositor_state.create_surface(&qh);
    let window = xdg_shell.create_window(surface, WindowDecorations::RequestServer, &qh);
    window.set_title(vexel_i18n::t("store.window_title"));
    window.set_app_id("vexel-store");
    window.set_min_size(Some((680, 440)));
    window.commit();

    let theme = query_wm_theme().unwrap_or_else(|| {
        Theme::from_toml_str(FALLBACK_THEME_TOML).expect("valid embedded theme")
    });
    let curated = curated_catalog();
    let sys_bins = detect_system_binaries();

    let mut app = StoreApp {
        registry_state: RegistryState::new(&globals),
        compositor_state,
        output_state: OutputState::new(&globals, &qh),
        seat_state: SeatState::new(&globals, &qh),
        shm,
        xdg_shell,

        window,
        pool,
        width: 1020,
        height: 640,
        configured: false,
        dirty: true,
        exit: false,

        theme,
        tab: StoreTab::Discover,
        category: Category::All,
        query: String::new(),
        search_focused: false,

        curated,
        search_results: Vec::new(),
        installed_profile: Vec::new(),
        sys_bins,
        sys_info: NixSystemInfo::default(),
        last_search_fallback: false,

        visible_packages: Vec::new(),
        selected: Some(0),
        scroll_row: 0,
        hovered: None,

        worker: StoreWorker::spawn(),
        busy_label: None,
        logs: Vec::new(),
        status_msg: String::new(),
        status_is_err: false,
        status_until: None,
        last_theme_poll: Instant::now(),

        text_engine: TextEngine::new(),
        renderer: StoreRenderer::new(),
        canvas: None,

        pointer: None,
        keyboard: None,
        modifiers: Modifiers::default(),
        pointer_pos: (0.0, 0.0),
        key_repeater: KeyRepeater::desktop_default(),
    };
    app.rebuild_visible_packages();

    info!("vexel-store started");

    while !app.exit {
        if let Err(e) = event_queue.dispatch_pending(&mut app) {
            error!("Wayland dispatch error: {e}");
            break;
        }
        if app.exit {
            break;
        }

        if let Some((_, sym, utf8)) = app.key_repeater.poll() {
            app.handle_key_action(sym, utf8.as_deref());
        }

        app.poll_worker();

        if let Some(until) = app.status_until {
            if Instant::now() >= until {
                app.status_until = None;
                app.status_msg.clear();
                app.dirty = true;
            }
        }

        app.poll_theme();

        if app.dirty && app.configured {
            app.render();
        }

        let _ = conn.flush();
        if app.exit {
            break;
        }

        let base_timeout = if app.busy_label.is_some() { 40 } else { 100 };
        let timeout_ms = app.key_repeater.poll_timeout_ms(base_timeout);

        if let Some(guard) = event_queue.prepare_read() {
            let mut pfd = libc::pollfd {
                fd: guard.connection_fd().as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            };
            let ret = unsafe { libc::poll(&mut pfd, 1, timeout_ms) };
            if ret > 0 && (pfd.revents & libc::POLLIN) != 0 {
                let _ = guard.read();
            } else {
                drop(guard);
            }
        }
    }
}
