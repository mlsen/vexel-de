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
use vexel_ui::{
    query_wm_locale, Canvas, InputKey, KeyRepeater, ModalFocus, ModalKey, ScrollbarHit, TextEngine,
    TextInput, TextInputEvent,
};
use wayland_client::{
    globals::registry_queue_init,
    protocol::{wl_keyboard, wl_output, wl_pointer, wl_seat, wl_shm, wl_surface},
    Connection, QueueHandle,
};

use crate::metrics::{
    control_user_service, list_user_services, send_signal, sort_processes, MetricsSampler,
    ProcEntry, ProcSortCol, SystemSnapshot, UserServiceInfo,
};
use crate::ui::{ConfirmSignal, RenderState, TaskMgrHit, TaskMgrRenderer, TaskMgrTab};

const BTN_LEFT: u32 = 0x110;
const SAMPLE_INTERVAL: Duration = Duration::from_millis(1000);
/// No frame callback for this long means the window is not visible (minimised/occluded).
/// Poll cap when nothing is pending (all wakeups come from fds).
const IDLE_BLOCK_MS: i32 = 60_000;
// Longer than vexel-wm's ~1 s frame-callback throttle for hidden windows.
const HIDDEN_AFTER: Duration = Duration::from_millis(3000);
const FALLBACK_THEME_TOML: &str = include_str!("../../../themes/catppuccin-frappe.toml");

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

struct ServiceJobResult {
    action: Option<(String, &'static str, Result<(), String>)>,
    services: Result<Vec<UserServiceInfo>, String>,
}

/// Finger travel on a touchpad that scrolls the lists by one row (logical pixels).
const SCROLL_PX_PER_ROW: f64 = 10.0;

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
    scale: vexel_ui::SurfaceScale,
    configured: bool,
    dirty: bool,
    exit: bool,

    theme: Theme,
    tab: TaskMgrTab,
    sampler: MetricsSampler,
    snapshot: SystemSnapshot,
    all_processes: Vec<ProcEntry>,
    sort_col: ProcSortCol,
    sort_asc: bool,
    filter_input: TextInput,
    filter_focused: bool,
    paused_refresh: bool,
    /// Signal awaiting confirmation: (pid, start time, name, signal number, signal name)
    pending_kill: Option<(i32, u64, String, i32, String)>,
    /// The button Enter presses in the dialog for `pending_kill`.
    kill_focus: ModalFocus,
    dragging_scrollbar: Option<f32>,
    selected_pid: Option<i32>,
    /// Start time of the selected process as listed when it was selected; a different
    /// process that later gets the same pid is not the selection.
    selected_start: u64,
    services: Vec<UserServiceInfo>,
    selected_service: Option<usize>,
    /// One systemctl job at a time: list or control followed by a fresh list.
    service_job: Option<std::sync::mpsc::Receiver<ServiceJobResult>>,
    /// Touchpad scroll distance not yet turned into whole rows.
    scroll_accum: f64,
    scroll_row: usize,
    hovered: Option<TaskMgrHit>,

    status_msg: String,
    status_until: Option<Instant>,
    last_sample: Instant,
    /// inotify watch on the WM appearance stamp (replaces 2-4 s GetTheme/GetLocale IPC polls).
    appearance: vexel_ui::AppearanceWatcher,
    /// When the oldest still-unanswered frame callback was requested. Stays put across
    /// fallback re-renders, so a window that gets no callbacks (minimised / occluded) is
    /// detected after `HIDDEN_AFTER` and stops sampling.
    frame_pending_since: Option<Instant>,
    last_commit: Instant,
    /// The last sample skipped the per-process scan (Services tab).
    procs_stale: bool,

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

    fn set_filter_focus(&mut self, focused: bool) {
        self.filter_focused = focused;
        self.filter_input.focused = focused;
    }

    fn resample_now(&mut self) {
        // The Services tab shows only the header totals: skip the per-process /proc walk.
        let scan_procs = self.tab != TaskMgrTab::Services;
        let mut full = self
            .sampler
            .sample(self.sort_col, self.sort_asc, "", scan_procs);
        if scan_procs {
            // `snapshot.processes` holds the full list while no filter is active, so there
            // is no second copy to clone every second (see `apply_filter_from_cache`).
            self.all_processes.clear();
            self.snapshot = full;
            if !active_filter(self.tab, &self.filter_input).is_empty() {
                self.apply_filter_from_cache();
            }
            self.procs_stale = false;
        } else {
            self.procs_stale = true;
            full.processes = std::mem::take(&mut self.snapshot.processes);
            full.total_procs = self.snapshot.total_procs;
            full.total_threads = self.snapshot.total_threads;
            full.vexel_pss_kib = self.snapshot.vexel_pss_kib;
            full.vexel_core_pss_kib = self.snapshot.vexel_core_pss_kib;
            self.snapshot = full;
        }
        self.last_sample = Instant::now();
        self.clamp_selection_and_scroll();
        self.dirty = true;
    }

    /// `all_processes` is the unfiltered master list only while a filter is active; with no
    /// filter it is empty and `snapshot.processes` is the full list.
    fn apply_filter_from_cache(&mut self) {
        if self.all_processes.is_empty() {
            self.all_processes = std::mem::take(&mut self.snapshot.processes);
        }
        let q = active_filter(self.tab, &self.filter_input).to_ascii_lowercase();
        let mut procs: Vec<ProcEntry> = if q.is_empty() {
            std::mem::take(&mut self.all_processes)
        } else {
            self.all_processes
                .iter()
                .filter(|p| {
                    p.name.to_ascii_lowercase().contains(&q)
                        || p.cmdline.to_ascii_lowercase().contains(&q)
                        || p.pid.to_string().contains(&q)
                })
                .cloned()
                .collect()
        };
        sort_processes(&mut procs, self.sort_col, self.sort_asc);
        self.snapshot.processes = procs;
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

    /// Number of rows in the list of the open tab.
    fn list_len(&self) -> usize {
        if self.tab == TaskMgrTab::Services {
            self.services.len()
        } else {
            self.current_list_pids().len()
        }
    }

    fn open_tab(&mut self, tab: TaskMgrTab) {
        self.tab = tab;
        self.set_filter_focus(false);
        self.scroll_row = 0;
        if tab == TaskMgrTab::Services {
            self.refresh_services();
        }
        self.apply_filter_from_cache();
    }

    fn focus_filter(&mut self) {
        if self.tab != TaskMgrTab::Processes {
            self.open_tab(TaskMgrTab::Processes);
        }
        self.set_filter_focus(true);
        self.dirty = true;
    }

    /// Home and End: selects the first or last row of the open tab's list.
    fn select_edge(&mut self, last: bool) {
        let (row, scroll) = edge_row(self.list_len(), self.renderer.visible_rows, last);
        if self.tab == TaskMgrTab::Services {
            self.selected_service = row;
        } else {
            let pids = self.current_list_pids();
            self.select_pid(row.map(|i| pids[i]));
        }
        self.scroll_row = scroll;
        self.dirty = true;
    }

    fn refresh_now(&mut self) {
        if self.tab == TaskMgrTab::Services {
            self.refresh_services();
        } else {
            self.set_status(vexel_i18n::t("taskmgr.status_refreshed"));
        }
        self.resample_now();
    }

    /// Selects the listed process `pid` (or nothing), remembering its start time.
    fn select_pid(&mut self, pid: Option<i32>) {
        let entry = pid.and_then(|pid| self.snapshot.processes.iter().find(|p| p.pid == pid));
        self.selected_start = entry.map_or(0, |p| p.starttime);
        self.selected_pid = entry.map(|p| p.pid);
    }

    /// Pid, start time and name of the selected process.
    fn selected_process(&self) -> Option<(i32, u64, String)> {
        let pid = self.selected_pid?;
        let name = self
            .snapshot
            .processes
            .iter()
            .find(|p| p.pid == pid)
            .map(|p| p.name.clone())
            .unwrap_or_else(|| format!("PID {pid}"));
        Some((pid, self.selected_start, name))
    }

    fn clamp_selection_and_scroll(&mut self) {
        let pids = self.current_list_pids();
        if let Some(sel) = self.selected_pid {
            let same_process = pids.contains(&sel)
                && self
                    .snapshot
                    .processes
                    .iter()
                    .any(|p| p.pid == sel && p.starttime == self.selected_start);
            if !same_process {
                // Do NOT jump selection to row 0 when a process exits — avoids killing an unintended process!
                // The same goes for a new process that happens to get the old pid.
                self.selected_pid = None;
            }
        }
        let vis = self.renderer.visible_rows.max(1);
        let max_scroll = self.list_len().saturating_sub(vis);
        self.scroll_row = self.scroll_row.min(max_scroll);
    }

    fn request_sigkill(&mut self) {
        let Some((pid, start, proc_name)) = self.selected_process() else {
            self.set_status(vexel_i18n::t("taskmgr.status_no_proc"));
            return;
        };
        self.ask_kill((pid, start, proc_name, libc::SIGKILL, "SIGKILL".to_string()));
    }

    /// Asks before sending a signal that costs unsaved work.
    fn ask_kill(&mut self, kill: (i32, u64, String, i32, String)) {
        self.pending_kill = Some(kill);
        self.kill_focus = ModalFocus::initial(true);
        self.key_repeater.clear();
        self.renderer.hovered_confirm = None;
        self.dirty = true;
    }

    fn execute_pending_kill(&mut self) {
        let Some((pid, start, proc_name, sig, sig_name)) = self.pending_kill.take() else {
            return;
        };
        match send_signal(pid, start, sig) {
            Ok(()) => {
                self.set_status(vexel_i18n::tf(
                    "taskmgr.status_signal_sent",
                    &[
                        ("signal", &sig_name),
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

    fn refresh_services(&mut self) {
        self.start_service_job(None);
    }

    /// Replaces the list, keeping the selection on the same unit: the list is sorted by
    /// state, so a unit that was just stopped or started moves to another row.
    fn set_services(&mut self, services: Vec<UserServiceInfo>) {
        let had_selection = self.selected_service.is_some();
        let selected_unit = self
            .selected_service
            .and_then(|i| self.services.get(i))
            .map(|s| s.unit.clone());
        self.services = services;
        self.selected_service = match selected_unit {
            Some(unit) => self.services.iter().position(|s| s.unit == unit),
            None if !had_selection && !self.services.is_empty() => Some(0),
            None => None,
        };
        self.dirty = true;
    }

    /// Takes the result of a finished `systemctl` call, if any.
    fn poll_service_job(&mut self) {
        let Some(rx) = &self.service_job else {
            return;
        };
        let done = match rx.try_recv() {
            Ok(done) => done,
            Err(std::sync::mpsc::TryRecvError::Empty) => return,
            Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                self.service_job = None;
                self.set_status(vexel_i18n::t("taskmgr.err_service_list"));
                return;
            }
        };
        self.service_job = None;
        let action = done.action.map(|(unit, label_key, result)| match result {
            Ok(()) => vexel_i18n::tf(
                "taskmgr.status_svc_ok",
                &[("unit", &unit), ("action", &vexel_i18n::t(label_key))],
            ),
            Err(e) => format!("{unit}: {e}"),
        });
        let status = match done.services {
            Ok(services) => {
                self.set_services(services);
                if self.tab == TaskMgrTab::Services {
                    self.clamp_selection_and_scroll();
                }
                action.unwrap_or_else(|| {
                    vexel_i18n::tf(
                        "taskmgr.status_svc_loaded",
                        &[("count", &self.services.len().to_string())],
                    )
                })
            }
            // Leave the last successful list in place when the bus is unavailable.
            Err(e) => match action {
                Some(status) => format!("{status} · {e}"),
                None => e,
            },
        };
        self.set_status(status);
    }

    fn control_selected_service(&mut self, action: &'static str, label_key: &'static str) {
        let Some(idx) = self.selected_service else {
            self.set_status(vexel_i18n::t("taskmgr.status_no_service"));
            return;
        };
        let Some(unit) = self.services.get(idx).map(|s| s.unit.clone()) else {
            return;
        };
        self.start_service_job(Some((unit, action, label_key)));
    }

    fn start_service_job(&mut self, control: Option<(String, &'static str, &'static str)>) {
        if self.service_job.is_some() {
            return; // one systemctl call at a time
        }
        // Even a list request can hang waiting for the user bus. Keep the entire
        // operation off the event thread, including initial load and manual refresh.
        let (tx, rx) = std::sync::mpsc::channel();
        let status = match &control {
            Some((unit, action, _)) => format!("systemctl --user {action} {unit} …"),
            None => vexel_i18n::t("taskmgr.svc_loading"),
        };
        let spawned = std::thread::Builder::new()
            .name("vexel-taskmgr-systemctl".into())
            .spawn(move || {
                let action = control.map(|(unit, action, label_key)| {
                    let result = control_user_service(&unit, action);
                    (unit, label_key, result)
                });
                let _ = tx.send(ServiceJobResult {
                    action,
                    services: list_user_services(),
                });
            });
        match spawned {
            Ok(_) => {
                self.service_job = Some(rx);
                self.set_status(status);
            }
            Err(e) => self.set_status(e.to_string()),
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
            .and_then(|pid| pids.iter().position(|&p| p == pid));
        let next_idx = match cur_idx {
            Some(cur) => (cur as isize + delta).clamp(0, pids.len() as isize - 1) as usize,
            // Nothing selected yet: start at the first visible row instead of skipping it.
            None => self.scroll_row.min(pids.len() - 1),
        };
        self.select_pid(Some(pids[next_idx]));

        let vis = self.renderer.visible_rows.max(1);
        if next_idx < self.scroll_row {
            self.scroll_row = next_idx;
        } else if next_idx >= self.scroll_row + vis {
            self.scroll_row = next_idx + 1 - vis;
        }
        self.dirty = true;
    }

    fn apply_signal(&mut self, sig: i32, sig_name: &str) {
        let Some((pid, start, proc_name)) = self.selected_process() else {
            self.set_status(vexel_i18n::t("taskmgr.status_no_proc"));
            return;
        };

        // A stray `k` or Del must not take the whole session down: ask first
        if metrics::is_session_critical(pid, &proc_name) {
            self.ask_kill((pid, start, proc_name, sig, sig_name.to_string()));
            return;
        }

        match send_signal(pid, start, sig) {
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
        sort_processes(&mut self.all_processes, self.sort_col, self.sort_asc);
        sort_processes(&mut self.snapshot.processes, self.sort_col, self.sort_asc);
        self.scroll_row = 0;
        self.dirty = true;
    }

    fn handle_repeat_key(&mut self, sym: Keysym, utf8: Option<&str>) {
        let page = (self.renderer.visible_rows.saturating_sub(2)).max(4) as isize;
        if self.filter_focused
            && !matches!(
                sym,
                Keysym::Up | Keysym::Down | Keysym::Page_Up | Keysym::Page_Down
            )
        {
            let key = keysym_to_input_key(sym, utf8);
            match self.filter_input.handle_key(
                key,
                utf8,
                self.modifiers.ctrl,
                self.modifiers.shift,
                self.modifiers.alt,
            ) {
                TextInputEvent::Changed => {
                    self.scroll_row = 0;
                    self.apply_filter_from_cache();
                }
                TextInputEvent::Moved => {
                    self.dirty = true;
                }
                _ => {}
            }
            return;
        }
        match sym {
            Keysym::Up => self.move_selection(-1),
            Keysym::Down => self.move_selection(1),
            Keysym::Page_Up => self.move_selection(-page),
            Keysym::Page_Down => self.move_selection(page),
            _ => {}
        }
    }

    fn handle_click(&mut self, hit: TaskMgrHit) {
        match hit {
            TaskMgrHit::Tab(t) => self.open_tab(t),
            TaskMgrHit::ToggleFreeze => {
                self.paused_refresh = !self.paused_refresh;
                if !self.paused_refresh {
                    self.resample_now();
                } else {
                    self.dirty = true;
                }
            }
            TaskMgrHit::FilterBox => {
                self.set_filter_focus(true);
                self.dirty = true;
            }
            TaskMgrHit::FilterClear => {
                self.filter_input.clear();
                self.set_filter_focus(false);
                self.scroll_row = 0;
                self.apply_filter_from_cache();
            }
            TaskMgrHit::BtnTerminate => self.apply_signal(libc::SIGTERM, "SIGTERM"),
            TaskMgrHit::BtnKill => self.request_sigkill(),
            TaskMgrHit::BtnPauseResume => self.toggle_pause_resume(),
            TaskMgrHit::SortCol(col) => self.toggle_sort(col),
            TaskMgrHit::ProcRow(pid) => {
                self.set_filter_focus(false);
                self.select_pid(Some(pid));
                self.dirty = true;
            }
            TaskMgrHit::SvcRow(idx) => {
                if idx < self.services.len() {
                    self.selected_service = Some(idx);
                    self.dirty = true;
                }
            }
            TaskMgrHit::SvcStart => {
                self.control_selected_service("start", "taskmgr.status_svc_started")
            }
            TaskMgrHit::SvcStop => {
                self.control_selected_service("stop", "taskmgr.status_svc_stopped")
            }
            TaskMgrHit::SvcRestart => {
                self.control_selected_service("restart", "taskmgr.status_svc_restarted")
            }
            TaskMgrHit::SvcRefresh => self.refresh_services(),
        }
    }

    fn poll_theme(&mut self) {
        if !self.appearance.changed() {
            return;
        }
        if let Some(theme) = query_wm_theme() {
            if theme.meta.id != self.theme.meta.id
                || theme.typography.ui_font != self.theme.typography.ui_font
                || theme.typography.mono_font != self.theme.typography.mono_font
                || (theme.typography.ui_scale - self.theme.typography.ui_scale).abs() > 0.01
            {
                self.theme = theme;
                self.dirty = true;
            }
        }
        if let Some(locale_info) = query_wm_locale() {
            if locale_info.active != vexel_i18n::current_locale() {
                vexel_i18n::set_locale(&locale_info.active);
                self.window.set_title(vexel_i18n::t("taskmgr.window_title"));
                self.dirty = true;
            }
        }
    }

    fn can_draw_now(&self) -> bool {
        self.frame_pending_since.is_none()
            || self.last_commit.elapsed() >= Duration::from_millis(33)
    }

    /// No frame callback for a while: the compositor is not showing the window.
    fn window_hidden(&self) -> bool {
        self.frame_pending_since
            .is_some_and(|t| t.elapsed() >= HIDDEN_AFTER)
    }

    fn render(&mut self, qh: &QueueHandle<Self>) {
        if !self.configured || self.width < 16 || self.height < 16 {
            return;
        }

        let (phys_w, phys_h) = self.scale.buffer_size(self.width, self.height);
        let scale = self.scale.factor() as f32;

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

        let confirm_kill = self
            .pending_kill
            .as_ref()
            .map(|(pid, _, name, _, sig_name)| ConfirmSignal {
                pid: *pid,
                name: name.as_str(),
                signal: sig_name.as_str(),
                session_critical: metrics::is_session_critical(*pid, name),
                focus: self.kill_focus,
            });

        let state = RenderState {
            theme: &self.theme,
            tab: self.tab,
            snapshot: &self.snapshot,
            sort_col: self.sort_col,
            sort_asc: self.sort_asc,
            filter_focused: self.filter_focused,
            paused_refresh: self.paused_refresh,
            dragging_scrollbar: self.dragging_scrollbar.is_some(),
            confirm_kill,
            selected_pid: self.selected_pid,
            services: &self.services,
            service_busy: self.service_job.is_some(),
            selected_service: self.selected_service,
            scroll_row: self.scroll_row,
            hovered: self.hovered,
            status_msg: status_now,
        };

        self.renderer.render(
            canvas,
            &mut self.text_engine,
            scale,
            &state,
            &mut self.filter_input,
        );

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
        self.scale.apply(surf, self.width, self.height);
        let _ = buffer.attach_to(surf);
        surf.damage_buffer(0, 0, phys_w as i32, phys_h as i32);
        surf.frame(qh, surf.clone());
        surf.commit();
        let now = Instant::now();
        self.frame_pending_since.get_or_insert(now);
        self.last_commit = now;
        self.dirty = false;
    }
}

/// The process filter as far as it applies to `tab`: only the Processes tab shows the
/// field, so filtering another list would look like missing processes.
fn active_filter(tab: TaskMgrTab, input: &TextInput) -> &str {
    if tab == TaskMgrTab::Processes {
        input.text().trim()
    } else {
        ""
    }
}

/// First or last of `total` rows and the scroll position that shows it, with `visible`
/// rows on screen.
fn edge_row(total: usize, visible: usize, last: bool) -> (Option<usize>, usize) {
    if last {
        (total.checked_sub(1), total.saturating_sub(visible.max(1)))
    } else {
        ((total > 0).then_some(0), 0)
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
        new_factor: i32,
    ) {
        if self.scale.set_integer_scale(new_factor) {
            self.dirty = true;
        }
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
        self.frame_pending_since = None;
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
    vexel_ui::follow_keyboard_repeat!(key_repeater);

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

        // SIGKILL confirmation modal
        if self.pending_kill.is_some() {
            match self.kill_focus.handle_keysym(sym.raw()) {
                ModalKey::Confirm => self.execute_pending_kill(),
                ModalKey::Cancel => {
                    self.pending_kill = None;
                    self.dirty = true;
                }
                ModalKey::Moved => self.dirty = true,
                ModalKey::Ignored => {}
            }
            return;
        }

        if ctrl && (sym == Keysym::q || sym == Keysym::Q) {
            self.exit = true;
            return;
        }
        if ctrl && (sym == Keysym::f || sym == Keysym::F) {
            self.focus_filter();
            self.filter_input.select_all();
            return;
        }

        if self.filter_focused {
            match sym {
                Keysym::Escape => {
                    if !self.filter_input.is_empty() {
                        self.filter_input.clear();
                        self.scroll_row = 0;
                        self.apply_filter_from_cache();
                    }
                    self.set_filter_focus(false);
                    self.dirty = true;
                }
                Keysym::Return | Keysym::KP_Enter => {
                    self.set_filter_focus(false);
                    self.dirty = true;
                }
                Keysym::Up | Keysym::Down | Keysym::Page_Up | Keysym::Page_Down => {
                    self.handle_repeat_key(sym, None);
                    self.key_repeater.on_press((event.raw_code, sym, None));
                }
                _ => {
                    self.handle_repeat_key(sym, event.utf8.as_deref());
                    self.key_repeater
                        .on_press((event.raw_code, sym, event.utf8));
                }
            }
            return;
        }

        match sym {
            Keysym::Escape => {
                if !self.filter_input.is_empty() {
                    self.filter_input.clear();
                    self.scroll_row = 0;
                    self.apply_filter_from_cache();
                }
            }
            Keysym::space => {
                self.paused_refresh = !self.paused_refresh;
                if !self.paused_refresh {
                    self.resample_now();
                } else {
                    self.dirty = true;
                }
            }
            Keysym::_1 => self.open_tab(TaskMgrTab::Processes),
            Keysym::_2 => self.open_tab(TaskMgrTab::Performance),
            Keysym::_3 => self.open_tab(TaskMgrTab::VexelDe),
            Keysym::_4 => self.open_tab(TaskMgrTab::Services),
            Keysym::Tab => self.open_tab(match self.tab {
                TaskMgrTab::Processes => TaskMgrTab::Performance,
                TaskMgrTab::Performance => TaskMgrTab::VexelDe,
                TaskMgrTab::VexelDe => TaskMgrTab::Services,
                TaskMgrTab::Services => TaskMgrTab::Processes,
            }),
            Keysym::slash => self.focus_filter(),
            Keysym::Up | Keysym::Down | Keysym::Page_Up | Keysym::Page_Down => {
                self.handle_repeat_key(sym, None);
                self.key_repeater.on_press((event.raw_code, sym, None));
            }
            Keysym::Home => self.select_edge(false),
            Keysym::End => self.select_edge(true),
            Keysym::Delete if matches!(self.tab, TaskMgrTab::Processes | TaskMgrTab::VexelDe) => {
                if shift {
                    self.request_sigkill();
                } else {
                    self.apply_signal(libc::SIGTERM, "SIGTERM");
                }
            }
            Keysym::k if matches!(self.tab, TaskMgrTab::Processes | TaskMgrTab::VexelDe) => {
                self.apply_signal(libc::SIGTERM, "SIGTERM");
            }
            Keysym::K if matches!(self.tab, TaskMgrTab::Processes | TaskMgrTab::VexelDe) => {
                self.request_sigkill();
            }
            Keysym::p | Keysym::P
                if matches!(self.tab, TaskMgrTab::Processes | TaskMgrTab::VexelDe) =>
            {
                self.toggle_pause_resume();
            }
            Keysym::r | Keysym::F5 => self.refresh_now(),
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
        self.key_repeater
            .on_release_if(|(code, _, _)| *code == event.raw_code);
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
        let bs = self.scale.factor();
        for ev in events {
            let px = (ev.position.0 * bs) as f32;
            let py = (ev.position.1 * bs) as f32;
            self.pointer_pos = ev.position;

            match ev.kind {
                PointerEventKind::Enter { .. } | PointerEventKind::Motion { .. } => {
                    if self.pending_kill.is_some() {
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
                            self.dirty = true;
                        }
                        continue;
                    }
                    if let Some(grab_off) = self.dragging_scrollbar {
                        if let Some(sb) = self.renderer.scrollbar {
                            let next = sb.offset_for_pointer(py, grab_off);
                            if next != self.scroll_row {
                                self.scroll_row = next;
                                self.dirty = true;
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
                        self.dirty = true;
                    }
                    let hit = self.renderer.hit_test(px, py);
                    if hit != self.hovered {
                        self.hovered = hit;
                        self.dirty = true;
                    }
                }
                PointerEventKind::Leave { .. } => {
                    if self.hovered.is_some()
                        || self.renderer.hovered_scrollbar
                        || self.renderer.hovered_confirm.is_some()
                    {
                        self.hovered = None;
                        self.renderer.hovered_scrollbar = false;
                        self.renderer.hovered_confirm = None;
                        self.dirty = true;
                    }
                }
                PointerEventKind::Press { button, .. } if button == BTN_LEFT => {
                    if self.pending_kill.is_some() {
                        if let Some((ok, cancel)) = self.renderer.confirm_rects {
                            if ok.contains(px, py) {
                                self.execute_pending_kill();
                            } else if cancel.contains(px, py) {
                                self.pending_kill = None;
                                self.dirty = true;
                            }
                        }
                        continue;
                    }
                    if let Some((sb, sb_hit)) = self.renderer.hit_test_scrollbar(px, py, bs as f32)
                    {
                        let total = self.list_len();
                        let vis = self.renderer.visible_rows.max(1);
                        let max_scroll = total.saturating_sub(vis);
                        match sb_hit {
                            ScrollbarHit::Thumb => {
                                self.dragging_scrollbar = Some(py - sb.thumb.y);
                                self.dirty = true;
                            }
                            ScrollbarHit::TrackAbove => {
                                self.scroll_row = self.scroll_row.saturating_sub(vis);
                                self.dirty = true;
                            }
                            ScrollbarHit::TrackBelow => {
                                self.scroll_row = (self.scroll_row + vis).min(max_scroll);
                                self.dirty = true;
                            }
                            ScrollbarHit::None => {}
                        }
                        continue;
                    }
                    if let Some(hit) = self.renderer.hit_test(px, py) {
                        self.handle_click(hit);
                    } else if self.filter_focused {
                        self.set_filter_focus(false);
                        self.dirty = true;
                    }
                }
                PointerEventKind::Release { button, .. } if button == BTN_LEFT => {
                    if self.dragging_scrollbar.take().is_some() {
                        self.dirty = true;
                    }
                }
                PointerEventKind::Axis { vertical, .. } => {
                    let delta = if vertical.discrete != 0 {
                        self.scroll_accum = 0.0;
                        vertical.discrete * 3
                    } else {
                        // A touchpad sends many small pixel deltas per swipe: add them up
                        // instead of jumping three rows for each one.
                        self.scroll_accum += vertical.absolute;
                        let rows = (self.scroll_accum / SCROLL_PX_PER_ROW).trunc();
                        self.scroll_accum -= rows * SCROLL_PX_PER_ROW;
                        rows as i32
                    };
                    if delta != 0 {
                        let total = self.list_len();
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
vexel_ui::delegate_fractional_scale!(TaskMgrApp);

impl vexel_ui::FractionalScaleHandler for TaskMgrApp {
    fn fractional_scale_changed(&mut self, _surface: &wl_surface::WlSurface, _factor: f64) {
        self.dirty = true;
    }
}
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
    vexel_ui::mem::tune_allocator();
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
    let scale = vexel_ui::FractionalScaling::bind(&globals, &qh).surface(&surface, &qh);
    let window = xdg_shell.create_window(surface, WindowDecorations::RequestServer, &qh);
    window.set_title(vexel_i18n::t("taskmgr.window_title"));
    window.set_app_id("vexel-taskmgr");
    window.set_min_size(Some((580, 380)));
    window.commit();

    let theme = query_wm_theme().unwrap_or_else(|| {
        Theme::from_toml_str(FALLBACK_THEME_TOML).expect("valid embedded theme")
    });
    let mut sampler = MetricsSampler::new();
    let scan_procs = initial_tab != TaskMgrTab::Services;
    let snapshot = sampler.sample(ProcSortCol::Cpu, false, "", scan_procs);
    let all_processes = Vec::new();
    let mut filter_input = TextInput::new();
    filter_input.focused = false;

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
        scale,
        configured: false,
        dirty: true,
        exit: false,

        theme,
        tab: initial_tab,
        sampler,
        snapshot,
        all_processes,
        sort_col: ProcSortCol::Cpu,
        sort_asc: false,
        filter_input,
        filter_focused: false,
        paused_refresh: false,
        pending_kill: None,
        kill_focus: ModalFocus::Cancel,
        dragging_scrollbar: None,
        // Nothing is selected until the user picks a row: the list starts sorted by CPU, and
        // a stray `k` or Del would terminate whatever happens to be on top.
        selected_pid: None,
        selected_start: 0,
        services: Vec::new(),
        selected_service: None,
        service_job: None,
        scroll_accum: 0.0,
        scroll_row: 0,
        hovered: None,

        status_msg: String::new(),
        status_until: None,
        last_sample: Instant::now(),
        appearance: vexel_ui::AppearanceWatcher::new(),
        frame_pending_since: None,
        last_commit: Instant::now(),
        procs_stale: !scan_procs,

        text_engine: TextEngine::new(),
        renderer: TaskMgrRenderer::new(),
        canvas: None,

        pointer: None,
        keyboard: None,
        modifiers: Modifiers::default(),
        pointer_pos: (0.0, 0.0),
        key_repeater: KeyRepeater::desktop_default(),
    };

    if initial_tab == TaskMgrTab::Services {
        app.refresh_services();
    }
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

        // Periodic 1s /proc telemetry sample (skipped while paused/frozen or not visible;
        // the first frame callback after being shown again triggers a fresh sample).
        let hidden = app.window_hidden();
        if !app.paused_refresh
            && !hidden
            && (app.last_sample.elapsed() >= SAMPLE_INTERVAL
                || (app.procs_stale && app.tab != TaskMgrTab::Services))
        {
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
        app.poll_service_job();

        if app.dirty && app.configured && app.can_draw_now() {
            app.render(&qh);
        }

        let _ = conn.flush();
        if app.exit {
            break;
        }

        // Sleep until the next real deadline; the Wayland and appearance fds wake us early.
        let mut deadline_ms = if app.appearance.fd().is_some() {
            IDLE_BLOCK_MS
        } else {
            // No inotify: AppearanceWatcher falls back to timed polling.
            4_000
        };
        let mut wait_for = |d: Duration| {
            deadline_ms = deadline_ms.min(d.as_millis().min(i32::MAX as u128) as i32 + 1);
        };
        if app.dirty && app.configured && app.frame_pending_since.is_some() {
            // Fallback re-render if the frame callback does not come back in time.
            wait_for(Duration::from_millis(33).saturating_sub(app.last_commit.elapsed()));
        }
        if let Some(since) = app.frame_pending_since.filter(|_| !hidden) {
            // Re-check visibility once the callback is overdue.
            wait_for(HIDDEN_AFTER.saturating_sub(since.elapsed()));
        }
        if !app.paused_refresh && !hidden {
            wait_for(SAMPLE_INTERVAL.saturating_sub(app.last_sample.elapsed()));
        }
        if let Some(until) = app.status_until {
            wait_for(until.saturating_duration_since(Instant::now()));
        }
        if app.service_job.is_some() {
            wait_for(Duration::from_millis(100));
        }
        let timeout_ms = app.key_repeater.poll_timeout_ms(deadline_ms);

        if let Some(guard) = event_queue.prepare_read() {
            let mut pfds = [
                libc::pollfd {
                    fd: guard.connection_fd().as_raw_fd(),
                    events: libc::POLLIN,
                    revents: 0,
                },
                libc::pollfd {
                    fd: app.appearance.fd().unwrap_or(-1),
                    events: libc::POLLIN,
                    revents: 0,
                },
            ];
            let ret =
                unsafe { libc::poll(pfds.as_mut_ptr(), pfds.len() as libc::nfds_t, timeout_ms) };
            let pfd = pfds[0];
            if ret > 0 {
                if (pfd.revents & (libc::POLLHUP | libc::POLLERR | libc::POLLNVAL)) != 0 {
                    drop(guard);
                    break;
                }
                if (pfd.revents & libc::POLLIN) != 0 {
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn home_and_end_stay_on_full_pages() {
        assert_eq!(edge_row(40, 15, true), (Some(39), 25));
        assert_eq!(edge_row(40, 15, false), (Some(0), 0));
        // Fewer rows than fit, or none.
        assert_eq!(edge_row(3, 15, true), (Some(2), 0));
        assert_eq!(edge_row(0, 15, true), (None, 0));
        assert_eq!(edge_row(0, 15, false), (None, 0));
    }

    #[test]
    fn process_filter_applies_only_where_its_field_is() {
        let mut input = TextInput::new();
        input.insert_str(" firefox ");
        assert_eq!(active_filter(TaskMgrTab::Processes, &input), "firefox");
        assert_eq!(active_filter(TaskMgrTab::VexelDe, &input), "");
        assert_eq!(active_filter(TaskMgrTab::Services, &input), "");
    }
}
