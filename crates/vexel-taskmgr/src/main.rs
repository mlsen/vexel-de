mod metrics;
mod ui;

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
use tracing::{error, info, warn};
use tracing_subscriber::EnvFilter;
use vexel_protocol::ipc::default_socket_path;
use vexel_protocol::{IpcMethod, IpcRequest, IpcResponse, Theme};
use vexel_ui::{Canvas, KeyRepeater, TextEngine};
use wayland_client::{
    globals::registry_queue_init,
    protocol::{wl_keyboard, wl_output, wl_pointer, wl_seat, wl_shm, wl_surface},
    Connection, QueueHandle,
};

use crate::metrics::{
    control_user_service, list_user_services, send_signal, sort_processes, MetricsSampler,
    ProcSortCol, SystemSnapshot, UserServiceInfo,
};
use crate::ui::{RenderState, TaskMgrHit, TaskMgrRenderer, TaskMgrTab};

const BTN_LEFT: u32 = 0x110;
const BUF_SCALE: u32 = 2;
const SAMPLE_INTERVAL: Duration = Duration::from_millis(1000);
const FALLBACK_THEME_TOML: &str = include_str!("../../../themes/slate-carbon.toml");

fn parse_initial_tab() -> TaskMgrTab {
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        let val = if arg == "--tab" {
            args.next()
        } else {
            arg.strip_prefix("--tab=").map(str::to_string)
        };
        if let Some(v) = val {
            return match v.to_ascii_lowercase().as_str() {
                "performance" | "perf" | "leistung" => TaskMgrTab::Performance,
                "vexel" | "de" | "vexel-de" => TaskMgrTab::VexelDe,
                "services" | "dienste" | "systemd" => TaskMgrTab::Services,
                _ => TaskMgrTab::Processes,
            };
        }
    }
    TaskMgrTab::Processes
}

struct TaskMgrApp {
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
    tab: TaskMgrTab,
    sampler: MetricsSampler,
    snapshot: SystemSnapshot,
    sort_col: ProcSortCol,
    sort_asc: bool,
    filter: String,
    filter_focused: bool,
    selected_pid: Option<i32>,
    services: Vec<UserServiceInfo>,
    selected_service: Option<usize>,
    scroll_row: usize,
    hovered: Option<TaskMgrHit>,

    status_msg: String,
    status_until: Option<Instant>,
    last_sample: Instant,
    last_theme_poll: Instant,

    text_engine: TextEngine,
    renderer: TaskMgrRenderer,
    canvas: Option<Canvas>,

    pointer: Option<wl_pointer::WlPointer>,
    keyboard: Option<wl_keyboard::WlKeyboard>,
    modifiers: Modifiers,
    pointer_pos: (f64, f64),
    key_repeater: KeyRepeater<(u32, Keysym, Option<String>)>,
}

impl TaskMgrApp {
    fn set_status(&mut self, msg: impl Into<String>) {
        self.status_msg = msg.into();
        self.status_until = Some(Instant::now() + Duration::from_secs(4));
        self.dirty = true;
    }

    fn resample_now(&mut self) {
        self.snapshot = self
            .sampler
            .sample(self.sort_col, self.sort_asc, &self.filter);
        self.last_sample = Instant::now();
        self.clamp_selection_and_scroll();
        self.dirty = true;
    }

    fn current_list_pids(&self) -> Vec<i32> {
        match self.tab {
            TaskMgrTab::VexelDe => self
                .snapshot
                .processes
                .iter()
                .filter(|p| p.is_vexel())
                .map(|p| p.pid)
                .collect(),
            _ => self.snapshot.processes.iter().map(|p| p.pid).collect(),
        }
    }

    fn clamp_selection_and_scroll(&mut self) {
        let pids = self.current_list_pids();
        if let Some(sel) = self.selected_pid {
            if !pids.contains(&sel) {
                self.selected_pid = pids.first().copied();
            }
        }
        let vis = self.renderer.visible_rows.max(1);
        let max_scroll = pids.len().saturating_sub(vis);
        self.scroll_row = self.scroll_row.min(max_scroll);
    }

    fn refresh_services(&mut self) {
        self.services = list_user_services();
        if self.services.is_empty() {
            self.selected_service = None;
        } else if self.selected_service.is_none_or(|i| i >= self.services.len()) {
            self.selected_service = Some(0);
        }
        self.dirty = true;
    }

    fn control_selected_service(&mut self, action: &str, label_key: &str) {
        let Some(idx) = self.selected_service else {
            self.set_status(vexel_i18n::t("taskmgr.status_no_service"));
            return;
        };
        let Some(unit) = self.services.get(idx).map(|s| s.unit.clone()) else {
            return;
        };
        match control_user_service(&unit, action) {
            Ok(()) => {
                self.refresh_services();
                let action_lbl = vexel_i18n::t(label_key);
                self.set_status(vexel_i18n::tf(
                    "taskmgr.status_svc_ok",
                    &[("unit", &unit), ("action", &action_lbl)],
                ));
            }
            Err(e) => self.set_status(format!("{unit}: {e}")),
        }
    }

    fn move_selection(&mut self, delta: isize) {
        if self.tab == TaskMgrTab::Services {
            if self.services.is_empty() {
                self.selected_service = None;
                return;
            }
            let cur = self.selected_service.unwrap_or(0) as isize;
            let next = (cur + delta).clamp(0, self.services.len() as isize - 1) as usize;
            self.selected_service = Some(next);
            let vis = self.renderer.visible_rows.max(1);
            if next < self.scroll_row {
                self.scroll_row = next;
            } else if next >= self.scroll_row + vis {
                self.scroll_row = next + 1 - vis;
            }
            self.dirty = true;
            return;
        }
        let pids = self.current_list_pids();
        if pids.is_empty() {
            self.selected_pid = None;
            return;
        }
        let cur_idx = self
            .selected_pid
            .and_then(|pid| pids.iter().position(|&p| p == pid))
            .unwrap_or(0);
        let next_idx = (cur_idx as isize + delta).clamp(0, pids.len() as isize - 1) as usize;
        self.selected_pid = Some(pids[next_idx]);

        let vis = self.renderer.visible_rows.max(1);
        if next_idx < self.scroll_row {
            self.scroll_row = next_idx;
        } else if next_idx >= self.scroll_row + vis {
            self.scroll_row = next_idx + 1 - vis;
        }
        self.dirty = true;
    }

    fn apply_signal(&mut self, sig: i32, sig_name: &str) {
        let Some(pid) = self.selected_pid else {
            self.set_status(vexel_i18n::t("taskmgr.status_no_proc"));
            return;
        };
        let proc_name = self
            .snapshot
            .processes
            .iter()
            .find(|p| p.pid == pid)
            .map(|p| p.name.clone())
            .unwrap_or_else(|| format!("PID {pid}"));

        match send_signal(pid, sig) {
            Ok(()) => {
                self.set_status(vexel_i18n::tf(
                    "taskmgr.status_signal_sent",
                    &[
                        ("signal", sig_name),
                        ("name", &proc_name),
                        ("pid", &pid.to_string()),
                    ],
                ));
                self.resample_now();
            }
            Err(e) => {
                self.set_status(format!("{proc_name} (PID {pid}): {e}"));
            }
        }
    }

    fn toggle_pause_resume(&mut self) {
        let Some(pid) = self.selected_pid else {
            self.set_status(vexel_i18n::t("taskmgr.status_no_proc"));
            return;
        };
        let is_stopped = self
            .snapshot
            .processes
            .iter()
            .find(|p| p.pid == pid)
            .map(|p| p.state == 'T')
            .unwrap_or(false);
        if is_stopped {
            let lbl = vexel_i18n::t("taskmgr.status_sigcont");
            self.apply_signal(libc::SIGCONT, &lbl);
        } else {
            let lbl = vexel_i18n::t("taskmgr.status_sigstop");
            self.apply_signal(libc::SIGSTOP, &lbl);
        }
    }

    fn toggle_sort(&mut self, col: ProcSortCol) {
        if self.sort_col == col {
            self.sort_asc = !self.sort_asc;
        } else {
            self.sort_col = col;
            self.sort_asc = matches!(col, ProcSortCol::Name | ProcSortCol::Pid);
        }
        sort_processes(&mut self.snapshot.processes, self.sort_col, self.sort_asc);
        self.scroll_row = 0;
        self.dirty = true;
    }

    fn handle_repeat_key(&mut self, sym: Keysym, utf8: Option<&str>) {
        let page = (self.renderer.visible_rows.saturating_sub(2)).max(4) as isize;
        match sym {
            Keysym::Up => self.move_selection(-1),
            Keysym::Down => self.move_selection(1),
            Keysym::Page_Up => self.move_selection(-page),
            Keysym::Page_Down => self.move_selection(page),
            Keysym::BackSpace if self.filter_focused => {
                if self.filter.pop().is_some() {
                    self.scroll_row = 0;
                    self.resample_now();
                }
            }
            _ if self.filter_focused => {
                if let Some(txt) = utf8 {
                    let mut changed = false;
                    for ch in txt.chars() {
                        if !ch.is_control() {
                            self.filter.push(ch);
                            changed = true;
                        }
                    }
                    if changed {
                        self.scroll_row = 0;
                        self.resample_now();
                    }
                }
            }
            _ => {}
        }
    }

    fn handle_click(&mut self, hit: TaskMgrHit) {
        match hit {
            TaskMgrHit::Tab(t) => {
                self.tab = t;
                self.filter_focused = false;
                self.scroll_row = 0;
                if t == TaskMgrTab::Services {
                    self.refresh_services();
                } else {
                    self.clamp_selection_and_scroll();
                }
                self.dirty = true;
            }
            TaskMgrHit::FilterBox => {
                self.filter_focused = true;
                self.dirty = true;
            }
            TaskMgrHit::FilterClear => {
                self.filter.clear();
                self.filter_focused = false;
                self.scroll_row = 0;
                self.resample_now();
            }
            TaskMgrHit::BtnTerminate => self.apply_signal(libc::SIGTERM, "SIGTERM"),
            TaskMgrHit::BtnKill => self.apply_signal(libc::SIGKILL, "SIGKILL"),
            TaskMgrHit::BtnPauseResume => self.toggle_pause_resume(),
            TaskMgrHit::SortCol(col) => self.toggle_sort(col),
            TaskMgrHit::ProcRow(pid) => {
                self.filter_focused = false;
                self.selected_pid = Some(pid);
                self.dirty = true;
            }
            TaskMgrHit::SvcRow(idx) => {
                if idx < self.services.len() {
                    self.selected_service = Some(idx);
                    self.dirty = true;
                }
            }
            TaskMgrHit::SvcStart => self.control_selected_service("start", "taskmgr.status_svc_started"),
            TaskMgrHit::SvcStop => self.control_selected_service("stop", "taskmgr.status_svc_stopped"),
            TaskMgrHit::SvcRestart => self.control_selected_service("restart", "taskmgr.status_svc_restarted"),
            TaskMgrHit::SvcRefresh => {
                self.refresh_services();
                self.set_status(vexel_i18n::tf(
                    "taskmgr.status_svc_loaded",
                    &[("count", &self.services.len().to_string())],
                ));
            }
        }
    }

    fn poll_theme(&mut self) {
        if self.last_theme_poll.elapsed() < Duration::from_millis(1500) {
            return;
        }
        self.last_theme_poll = Instant::now();
        if let Some(theme) = query_wm_theme() {
            if theme.meta.id != self.theme.meta.id
                || (theme.typography.ui_scale - self.theme.typography.ui_scale).abs() > 0.01
            {
                self.theme = theme;
                self.dirty = true;
            }
        }
    }

    fn render(&mut self) {
        if !self.configured || self.width < 16 || self.height < 16 {
            return;
        }

        let phys_w = self.width * BUF_SCALE;
        let phys_h = self.height * BUF_SCALE;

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

        let state = RenderState {
            theme: &self.theme,
            tab: self.tab,
            snapshot: &self.snapshot,
            sort_col: self.sort_col,
            sort_asc: self.sort_asc,
            filter: &self.filter,
            filter_focused: self.filter_focused,
            selected_pid: self.selected_pid,
            services: &self.services,
            selected_service: self.selected_service,
            scroll_row: self.scroll_row,
            hovered: self.hovered,
            status_msg: status_now,
        };

        self.renderer
            .render(canvas, &mut self.text_engine, BUF_SCALE as f32, &state);

        let stride = (phys_w * 4) as i32;
        let Ok((buffer, shm_slice)) = self.pool.create_buffer(
            phys_w as i32,
            phys_h as i32,
            stride,
            wl_shm::Format::Xrgb8888,
        ) else {
            warn!("failed to allocate shm buffer for vexel-taskmgr");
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

fn query_wm_theme() -> Option<Theme> {
    let sock = default_socket_path();
    let mut stream = UnixStream::connect(sock).ok()?;
    let _ = stream.set_read_timeout(Some(Duration::from_millis(120)));
    let _ = stream.set_write_timeout(Some(Duration::from_millis(120)));
    let req = IpcRequest::new(1, IpcMethod::GetTheme);
    let line = serde_json::to_string(&req).ok()?;
    writeln!(stream, "{line}").ok()?;
    let mut reader = BufReader::new(stream);
    let mut resp_line = String::new();
    reader.read_line(&mut resp_line).ok()?;
    let resp: IpcResponse = serde_json::from_str(&resp_line).ok()?;
    resp.result.and_then(|v| serde_json::from_value(v).ok())
}

impl CompositorHandler for TaskMgrApp {
    fn scale_factor_changed(
        &mut self,
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
        _surface: &wl_surface::WlSurface,
        _new_factor: i32,
    ) {
        self.dirty = true;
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
        _qh: &QueueHandle<Self>,
        _surface: &wl_surface::WlSurface,
        _time: u32,
    ) {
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

impl OutputHandler for TaskMgrApp {
    fn output_state(&mut self) -> &mut OutputState {
        &mut self.output_state
    }
    fn new_output(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_output::WlOutput) {}
    fn update_output(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_output::WlOutput) {}
    fn output_destroyed(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_output::WlOutput) {}
}

impl WindowHandler for TaskMgrApp {
    fn request_close(&mut self, _conn: &Connection, _qh: &QueueHandle<Self>, _window: &Window) {
        self.exit = true;
    }

    fn configure(
        &mut self,
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
        _window: &Window,
        configure: WindowConfigure,
        _serial: u32,
    ) {
        let (nw, nh) = configure.new_size;
        if let Some(w) = nw {
            self.width = w.get().max(520);
        }
        if let Some(h) = nh {
            self.height = h.get().max(340);
        }
        self.configured = true;
        self.dirty = true;
    }
}

impl SeatHandler for TaskMgrApp {
    fn seat_state(&mut self) -> &mut SeatState {
        &mut self.seat_state
    }
    fn new_seat(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_seat::WlSeat) {}

    fn new_capability(
        &mut self,
        _conn: &Connection,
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
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
        _seat: wl_seat::WlSeat,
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

impl KeyboardHandler for TaskMgrApp {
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
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
        _keyboard: &wl_keyboard::WlKeyboard,
        _serial: u32,
        event: KeyEvent,
    ) {
        let sym = event.keysym;
        let ctrl = self.modifiers.ctrl;
        let shift = self.modifiers.shift;

        if ctrl && (sym == Keysym::q || sym == Keysym::Q) {
            self.exit = true;
            return;
        }
        if ctrl && (sym == Keysym::f || sym == Keysym::F) {
            self.tab = TaskMgrTab::Processes;
            self.filter_focused = true;
            self.dirty = true;
            return;
        }

        if self.filter_focused {
            match sym {
                Keysym::Escape => {
                    if !self.filter.is_empty() {
                        self.filter.clear();
                        self.scroll_row = 0;
                        self.resample_now();
                    }
                    self.filter_focused = false;
                    self.dirty = true;
                }
                Keysym::Return | Keysym::KP_Enter => {
                    self.filter_focused = false;
                    self.dirty = true;
                }
                Keysym::BackSpace | Keysym::Up | Keysym::Down | Keysym::Page_Up | Keysym::Page_Down => {
                    self.handle_repeat_key(sym, None);
                    self.key_repeater.on_press((event.raw_code, sym, None));
                }
                _ => {
                    if let Some(txt) = event.utf8.as_deref() {
                        let clean: String = txt.chars().filter(|c| !c.is_control()).collect();
                        if !clean.is_empty() {
                            self.handle_repeat_key(sym, Some(&clean));
                            self.key_repeater.on_press((event.raw_code, sym, Some(clean)));
                        }
                    }
                }
            }
            return;
        }

        match sym {
            Keysym::Escape | Keysym::q => {
                if !self.filter.is_empty() && sym == Keysym::Escape {
                    self.filter.clear();
                    self.scroll_row = 0;
                    self.resample_now();
                } else {
                    self.exit = true;
                }
            }
            Keysym::_1 => {
                self.tab = TaskMgrTab::Processes;
                self.scroll_row = 0;
                self.dirty = true;
            }
            Keysym::_2 => {
                self.tab = TaskMgrTab::Performance;
                self.dirty = true;
            }
            Keysym::_3 => {
                self.tab = TaskMgrTab::VexelDe;
                self.scroll_row = 0;
                self.clamp_selection_and_scroll();
                self.dirty = true;
            }
            Keysym::_4 => {
                self.tab = TaskMgrTab::Services;
                self.scroll_row = 0;
                self.refresh_services();
            }
            Keysym::Tab => {
                self.tab = match self.tab {
                    TaskMgrTab::Processes => TaskMgrTab::Performance,
                    TaskMgrTab::Performance => TaskMgrTab::VexelDe,
                    TaskMgrTab::VexelDe => TaskMgrTab::Services,
                    TaskMgrTab::Services => TaskMgrTab::Processes,
                };
                self.scroll_row = 0;
                if self.tab == TaskMgrTab::Services {
                    self.refresh_services();
                } else {
                    self.clamp_selection_and_scroll();
                }
                self.dirty = true;
            }
            Keysym::slash => {
                self.tab = TaskMgrTab::Processes;
                self.filter_focused = true;
                self.dirty = true;
            }
            Keysym::Up | Keysym::Down | Keysym::Page_Up | Keysym::Page_Down => {
                self.handle_repeat_key(sym, None);
                self.key_repeater.on_press((event.raw_code, sym, None));
            }
            Keysym::Home => {
                let pids = self.current_list_pids();
                self.selected_pid = pids.first().copied();
                self.scroll_row = 0;
                self.dirty = true;
            }
            Keysym::End => {
                let pids = self.current_list_pids();
                self.selected_pid = pids.last().copied();
                let vis = self.renderer.visible_rows.max(1);
                self.scroll_row = pids.len().saturating_sub(vis);
                self.dirty = true;
            }
            Keysym::Delete => {
                if shift {
                    self.apply_signal(libc::SIGKILL, "SIGKILL");
                } else {
                    self.apply_signal(libc::SIGTERM, "SIGTERM");
                }
            }
            Keysym::k => self.apply_signal(libc::SIGTERM, "SIGTERM"),
            Keysym::K => self.apply_signal(libc::SIGKILL, "SIGKILL"),
            Keysym::p | Keysym::P => self.toggle_pause_resume(),
            Keysym::r | Keysym::F5 => {
                self.resample_now();
                self.set_status(vexel_i18n::t("taskmgr.status_refreshed"));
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

impl PointerHandler for TaskMgrApp {
    fn pointer_frame(
        &mut self,
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
        _pointer: &wl_pointer::WlPointer,
        events: &[PointerEvent],
    ) {
        for ev in events {
            let px = (ev.position.0 * BUF_SCALE as f64) as f32;
            let py = (ev.position.1 * BUF_SCALE as f64) as f32;
            self.pointer_pos = ev.position;

            match ev.kind {
                PointerEventKind::Enter { .. } | PointerEventKind::Motion { .. } => {
                    let hit = self.renderer.hit_test(px, py);
                    if hit != self.hovered {
                        self.hovered = hit;
                        self.dirty = true;
                    }
                }
                PointerEventKind::Leave { .. } => {
                    if self.hovered.is_some() {
                        self.hovered = None;
                        self.dirty = true;
                    }
                }
                PointerEventKind::Press { button, .. } if button == BTN_LEFT => {
                    if let Some(hit) = self.renderer.hit_test(px, py) {
                        self.handle_click(hit);
                    } else if self.filter_focused {
                        self.filter_focused = false;
                        self.dirty = true;
                    }
                }
                PointerEventKind::Axis { vertical, .. } => {
                    let delta = if vertical.discrete != 0 {
                        vertical.discrete * 3
                    } else if vertical.absolute.abs() > 0.1 {
                        if vertical.absolute > 0.0 {
                            3
                        } else {
                            -3
                        }
                    } else {
                        0
                    };
                    if delta != 0 {
                        let total = if self.tab == TaskMgrTab::Services {
                            self.services.len()
                        } else {
                            self.current_list_pids().len()
                        };
                        let vis = self.renderer.visible_rows.max(1);
                        let max_scroll = total.saturating_sub(vis);
                        self.scroll_row = (self.scroll_row as isize + delta as isize)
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

impl ShmHandler for TaskMgrApp {
    fn shm_state(&mut self) -> &mut Shm {
        &mut self.shm
    }
}

delegate_compositor!(TaskMgrApp);
delegate_output!(TaskMgrApp);
delegate_shm!(TaskMgrApp);
delegate_seat!(TaskMgrApp);
delegate_keyboard!(TaskMgrApp);
delegate_pointer!(TaskMgrApp);
delegate_xdg_shell!(TaskMgrApp);
delegate_xdg_window!(TaskMgrApp);
delegate_registry!(TaskMgrApp);

impl ProvidesRegistryState for TaskMgrApp {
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

    let initial_tab = parse_initial_tab();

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
    let pool = SlotPool::new(1040 * 660 * 4 * 4, &shm).expect("failed to create shm pool");

    let surface = compositor_state.create_surface(&qh);
    let window = xdg_shell.create_window(surface, WindowDecorations::RequestServer, &qh);
    window.set_title(vexel_i18n::t("taskmgr.window_title"));
    window.set_app_id("vexel-taskmgr");
    window.set_min_size(Some((580, 380)));
    window.commit();

    let theme = query_wm_theme().unwrap_or_else(|| {
        Theme::from_toml_str(FALLBACK_THEME_TOML).expect("valid embedded theme")
    });
    let mut sampler = MetricsSampler::new();
    let snapshot = sampler.sample(ProcSortCol::Cpu, false, "");
    let first_pid = snapshot.processes.first().map(|p| p.pid);

    let mut app = TaskMgrApp {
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
        tab: initial_tab,
        sampler,
        snapshot,
        sort_col: ProcSortCol::Cpu,
        sort_asc: false,
        filter: String::new(),
        filter_focused: false,
        selected_pid: first_pid,
        services: if initial_tab == TaskMgrTab::Services {
            list_user_services()
        } else {
            Vec::new()
        },
        selected_service: None,
        scroll_row: 0,
        hovered: None,

        status_msg: String::new(),
        status_until: None,
        last_sample: Instant::now(),
        last_theme_poll: Instant::now(),

        text_engine: TextEngine::new(),
        renderer: TaskMgrRenderer::new(),
        canvas: None,

        pointer: None,
        keyboard: None,
        modifiers: Modifiers::default(),
        pointer_pos: (0.0, 0.0),
        key_repeater: KeyRepeater::desktop_default(),
    };

    info!("vexel-taskmgr started (tab={:?})", app.tab);

    while !app.exit {
        if let Err(e) = event_queue.dispatch_pending(&mut app) {
            error!("Wayland dispatch error: {e}");
            break;
        }
        if app.exit {
            break;
        }

        // Held-key repeat for fast typing, backspace & list navigation
        if let Some((_, sym, utf8)) = app.key_repeater.poll() {
            app.handle_repeat_key(sym, utf8.as_deref());
        }

        // Periodic 1s /proc telemetry sample
        if app.last_sample.elapsed() >= SAMPLE_INTERVAL {
            app.resample_now();
        }

        // Expire transient status message cleanly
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

        let rem = SAMPLE_INTERVAL
            .saturating_sub(app.last_sample.elapsed())
            .as_millis() as i32;
        let timeout_ms = app.key_repeater.poll_timeout_ms(rem.clamp(25, 250));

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
