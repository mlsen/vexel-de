mod backend;
mod firmware;
mod ui;
mod updates;

use std::collections::HashSet;
use std::os::fd::AsRawFd;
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
use vexel_protocol::Theme;
use vexel_ui::{
    query_wm_locale, query_wm_theme, write_clipboard_text, AxisInput, ButtonFocus, Canvas,
    InputKey, KeyRepeater, ModalFocus, ModalKey, ScrollAccumulator, ScrollbarHit, TextEngine,
    TextInput, TextInputEvent,
};
use wayland_client::{
    globals::registry_queue_init,
    protocol::{wl_keyboard, wl_output, wl_pointer, wl_seat, wl_shm, wl_surface},
    Connection, QueueHandle,
};

use crate::backend::{
    apply_install_state, curated_catalog, detect_system_binaries, infer_category, Category,
    InstalledProfilePkg, NixSystemInfo, PackageEntry, StoreWorker, WorkerCmd, WorkerEvent,
};
use crate::ui::{ModalInfo, RenderView, StoreHit, StoreRenderer, StoreTab};

const BTN_LEFT: u32 = 0x110;
const FALLBACK_THEME_TOML: &str = include_str!("../../../themes/catppuccin-frappe.toml");
/// Busy spinner frame interval (~8 fps).
const SPINNER_FRAME: Duration = Duration::from_millis(125);
/// Poll cap when nothing is pending (all wakeups come from fds).
const IDLE_BLOCK_MS: i32 = 60_000;

#[derive(Debug, Clone)]
enum PendingConfirm {
    RemovePkg {
        package: InstalledProfilePkg,
        name: String,
    },
    GarbageCollect,
    SystemUpdate {
        boot_only: bool,
    },
    SystemRollback,
    InstallFirmware(firmware::FirmwareUpdate),
}

impl PendingConfirm {
    /// Whether its dialog starts on Cancel. Only a system update may start on the button that
    /// does it: it can be rolled back.
    fn starts_on_cancel(&self) -> bool {
        !matches!(self, Self::SystemUpdate { .. })
    }
}

#[derive(Debug, Clone, Copy)]
enum SbDrag {
    List { grab_offset_y: f32 },
    Log { grab_offset_y: f32 },
}

/// A search can finish after the user edits or clears the field, or changes
/// tabs. Never show (or act on) the packages of a different query.
#[derive(Default)]
struct CatalogSearch {
    query: String,
    results: Vec<PackageEntry>,
    fallback: bool,
    manual_pending: bool,
}

impl CatalogSearch {
    fn text_changed(&mut self, text: &str) {
        self.manual_pending = false;
        if self.query != text {
            *self = Self::default();
        }
    }

    fn complete(&mut self, query: &str, results: Vec<PackageEntry>, fallback: bool) -> bool {
        if query != self.query || query.is_empty() {
            return false;
        }
        self.results = results;
        self.fallback = fallback;
        true
    }
}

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
    scale: vexel_ui::SurfaceScale,
    configured: bool,
    dirty: bool,
    exit: bool,

    theme: Theme,
    tab: StoreTab,
    category: Category,
    search_input: TextInput,
    search_debounce: Option<Instant>,
    search: CatalogSearch,

    curated: Vec<PackageEntry>,
    installed_profile: Vec<InstalledProfilePkg>,
    sys_bins: HashSet<String>,
    sys_info: NixSystemInfo,
    update_report: Option<updates::UpdateCheckReport>,
    firmware: firmware::FirmwareStatus,

    visible_packages: Vec<PackageEntry>,
    selected: Option<usize>,
    scroll_row: usize,
    hovered: Option<StoreHit>,
    /// The button of the System tab with the keyboard.
    button_focus: ButtonFocus<StoreHit>,
    scroll: ScrollAccumulator,
    sb_drag: Option<SbDrag>,
    list_sb_hovered: bool,
    log_sb_hovered: bool,

    worker: StoreWorker,
    busy_label: Option<String>,
    busy_started: Option<Instant>,
    last_spinner_tick: Instant,
    /// Only the busy spinner advanced: re-render but damage just its rect.
    spinner_tick: bool,
    last_spinner_rect: Option<(i32, i32, i32, i32)>,
    logs: Vec<String>,
    log_scroll: Option<usize>,
    status_msg: String,
    status_is_err: bool,
    status_until: Option<Instant>,
    pending_confirm: Option<PendingConfirm>,
    modal_focus: ModalFocus,
    /// inotify watch on the WM appearance stamp (replaces 2-4 s GetTheme/GetLocale IPC polls).
    appearance: vexel_ui::AppearanceWatcher,
    frame_pending_since: Option<Instant>,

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
    /// Closes the window and leaves the worker with the label of what it is doing.
    fn into_worker(self) -> (StoreWorker, Option<String>) {
        (self.worker, self.busy_label)
    }

    fn set_status(&mut self, msg: impl Into<String>, is_err: bool) {
        self.status_msg = msg.into();
        self.status_is_err = is_err;
        // Errors stay visible until dismissed or superseded by a new action.
        self.status_until = if is_err {
            None
        } else {
            Some(Instant::now() + Duration::from_secs(6))
        };
        self.dirty = true;
    }

    fn clear_status(&mut self) {
        if !self.status_msg.is_empty() {
            self.status_msg.clear();
            self.status_is_err = false;
            self.status_until = None;
            self.dirty = true;
        }
    }

    fn clear_logs(&mut self) {
        self.logs.clear();
        self.log_scroll = None;
    }

    fn push_log(&mut self, line: String) {
        if self.logs.len() >= 240 {
            let drain = 60;
            self.logs.drain(..drain);
            if let Some(off) = self.log_scroll.as_mut() {
                *off = off.saturating_sub(drain);
            }
        }
        self.logs.push(line);
        self.dirty = true;
    }

    fn rebuild_visible_packages(&mut self) {
        let q_lower = self.search_input.text().trim().to_ascii_lowercase();
        let matches_query = |p: &PackageEntry| -> bool {
            q_lower.is_empty()
                || p.attr.to_ascii_lowercase().contains(&q_lower)
                || p.name.to_ascii_lowercase().contains(&q_lower)
                || p.description.to_ascii_lowercase().contains(&q_lower)
        };

        let mut list: Vec<PackageEntry> = match self.tab {
            StoreTab::Discover => self
                .curated
                .iter()
                .filter(|p| {
                    (self.category == Category::All || p.category == self.category)
                        && matches_query(p)
                })
                .cloned()
                .collect(),
            StoreTab::Search => self.search.results.clone(),
            StoreTab::Installed => self
                .installed_profile
                .iter()
                .map(|ip| {
                    let mut row = if let Some(c) = self.curated.iter().find(|c| c.attr == ip.attr) {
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
                    };
                    if ip.managed() {
                        row.name = format!("{} (VEXEL OS)", row.name);
                    } else if ip.element_key != ip.attr {
                        row.name = format!("{} ({})", row.name, ip.element_key);
                    }
                    row
                })
                .filter(matches_query)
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

    /// Searches for the text in the field; `asked` when the user pressed Enter or the button,
    /// not when it starts by itself.
    fn trigger_search(&mut self, asked: bool) {
        self.search_debounce = None;
        let q = self.search_input.text().trim().to_string();
        if q.is_empty() {
            self.search = CatalogSearch::default();
            if self.tab == StoreTab::Search {
                self.tab = StoreTab::Discover;
            }
            self.rebuild_visible_packages();
            return;
        }
        self.tab = StoreTab::Search;
        if asked {
            self.search_input.focused = false;
        }
        self.search.text_changed(&q);
        self.rebuild_visible_packages();
        if self.busy_label.is_some() {
            // Explicit submissions, including a one-letter query, wait for
            // the running job. Repeated Enter does not enqueue duplicates.
            self.search.manual_pending = asked && self.search.query != q;
            return;
        }
        self.search.query = q.clone();
        // A search that starts by itself, say right after a failed install, must not wipe
        // away how that ended.
        if asked {
            self.clear_status();
        }
        if asked || !self.status_is_err {
            self.clear_logs();
        }
        self.busy_label = Some(vexel_i18n::tf("store.status.searching", &[("query", &q)]));
        self.worker.send(WorkerCmd::Search(q));
        self.dirty = true;
    }

    /// Starts the search that is still missing for the typed text, unless something runs:
    /// then its end does.
    fn catch_up_search(&mut self) {
        if self.tab != StoreTab::Search || self.busy_label.is_some() {
            return;
        }
        if self.search.manual_pending {
            self.trigger_search(true);
        } else if self.search_debounce.is_none()
            && search_is_due(self.search_input.text().trim(), &self.search.query)
        {
            self.search_debounce = Some(Instant::now());
        }
    }

    fn on_search_text_changed(&mut self) {
        let q = self.search_input.text().trim();
        self.search.text_changed(q);
        self.search_debounce = (self.tab == StoreTab::Search
            && search_is_due(q, &self.search.query))
        .then(|| Instant::now() + Duration::from_millis(420));
        if self.tab != StoreTab::System {
            self.scroll_row = 0;
            self.rebuild_visible_packages();
        }
        self.dirty = true;
    }

    fn execute_confirmed_action(&mut self) {
        let Some(pending) = self.pending_confirm.take() else {
            return;
        };
        if self.busy_label.is_some() {
            self.dirty = true;
            return;
        }
        self.clear_status();
        self.clear_logs();
        match pending {
            PendingConfirm::RemovePkg { package, .. } => {
                self.busy_label = Some(package.removing_message());
                self.busy_started = Some(Instant::now());
                self.last_spinner_tick = Instant::now();
                self.hovered = None;
                self.worker.send(WorkerCmd::Remove(package));
            }
            PendingConfirm::GarbageCollect => {
                self.worker.send(WorkerCmd::GarbageCollect);
            }
            PendingConfirm::SystemUpdate { boot_only } => {
                self.worker.send(WorkerCmd::SystemUpdate { boot_only });
            }
            PendingConfirm::SystemRollback => {
                self.worker.send(WorkerCmd::SystemRollback);
            }
            PendingConfirm::InstallFirmware(upd) => {
                self.worker.send(WorkerCmd::InstallFirmware {
                    device_id: upd.device_id,
                    name: upd.name,
                    needs_reboot: upd.needs_reboot,
                });
            }
        }
        self.dirty = true;
    }

    fn handle_hit(&mut self, hit: StoreHit) {
        if self.pending_confirm.is_some() {
            match hit {
                StoreHit::ModalConfirm => self.execute_confirmed_action(),
                StoreHit::ModalCancel => {
                    self.pending_confirm = None;
                    self.dirty = true;
                }
                _ => {}
            }
            return;
        }

        match hit {
            StoreHit::SelectTab(tab) => {
                self.tab = tab;
                self.search_input.focused = false;
                self.button_focus.clear();
                self.selected = Some(0);
                self.scroll_row = 0;
                if tab == StoreTab::System {
                    self.worker.send(WorkerCmd::RefreshSystemInfo);
                    self.worker.send(WorkerCmd::CheckFirmware);
                }
                self.rebuild_visible_packages();
                self.catch_up_search();
            }
            StoreHit::SelectCategory(cat) => {
                self.tab = StoreTab::Discover;
                self.category = cat;
                self.selected = Some(0);
                self.scroll_row = 0;
                self.rebuild_visible_packages();
            }
            StoreHit::SearchInput => {
                self.search_input.focused = true;
                self.dirty = true;
            }
            StoreHit::SearchClear => {
                self.search_input.clear();
                self.search_input.focused = true;
                self.on_search_text_changed();
            }
            StoreHit::RunSearch => {
                self.trigger_search(true);
            }
            StoreHit::Refresh => {
                self.clear_status();
                self.sys_bins = detect_system_binaries();
                self.worker.send(WorkerCmd::RefreshInstalled);
                if self.tab == StoreTab::System {
                    self.worker.send(WorkerCmd::RefreshSystemInfo);
                }
                self.set_status(vexel_i18n::t("store.status.refreshed"), false);
            }
            StoreHit::SelectRow(idx) => {
                if idx < self.visible_packages.len() {
                    self.selected = Some(idx);
                    self.search_input.focused = false;
                    self.dirty = true;
                }
            }
            StoreHit::InstallPkg => {
                if self.busy_label.is_some() {
                    return;
                }
                if let Some(pkg) = self.selected.and_then(|i| self.visible_packages.get(i)) {
                    let attr = pkg.attr.clone();
                    self.clear_status();
                    self.clear_logs();
                    self.busy_label =
                        Some(vexel_i18n::tf("store.status.installing", &[("pkg", &attr)]));
                    self.busy_started = Some(Instant::now());
                    self.last_spinner_tick = Instant::now();
                    self.hovered = None;
                    self.worker.send(WorkerCmd::Install(attr));
                    self.dirty = true;
                }
            }
            StoreHit::RemovePkg => {
                if self.busy_label.is_some() {
                    return;
                }
                if let Some(pkg) = self.selected.and_then(|i| self.visible_packages.get(i)) {
                    if let Some(package) = self.installed_profile.iter().find(|p| {
                        pkg.profile_element.as_ref() == Some(&p.element_key) && pkg.attr == p.attr
                    }) {
                        self.ask(PendingConfirm::RemovePkg {
                            package: package.clone(),
                            name: pkg.name.clone(),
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
                    self.clear_status();
                    self.busy_label =
                        Some(vexel_i18n::tf("store.status.running", &[("pkg", &attr)]));
                    self.dirty = true;
                    self.worker.send(WorkerCmd::RunOnce(attr));
                }
            }
            StoreHit::CopySnippet => {
                if let Some(pkg) = self.selected.and_then(|i| self.visible_packages.get(i)) {
                    let snip = pkg.nix_snippet();
                    if write_clipboard_text(&snip) {
                        self.set_status(
                            vexel_i18n::tf("store.status.copied", &[("snippet", &snip)]),
                            false,
                        );
                    } else {
                        self.set_status(vexel_i18n::t("store.status.copy_failed"), true);
                    }
                }
            }
            StoreHit::CopyLogs => {
                if !self.logs.is_empty() {
                    let joined = self.logs.join("\n");
                    if write_clipboard_text(&joined) {
                        self.set_status(vexel_i18n::t("ux.copied_toast"), false);
                    } else {
                        self.set_status(vexel_i18n::t("ux.copy_failed"), true);
                    }
                }
            }
            StoreHit::SystemUpdateSwitch => {
                if self.busy_label.is_some() || !self.sys_info.config_mode.can_update_system() {
                    return;
                }
                self.ask(PendingConfirm::SystemUpdate { boot_only: false });
            }
            StoreHit::SystemUpdateBoot => {
                if self.busy_label.is_some() || !self.sys_info.config_mode.can_update_system() {
                    return;
                }
                self.ask(PendingConfirm::SystemUpdate { boot_only: true });
            }
            StoreHit::SystemRollback => {
                if self.busy_label.is_some() || !self.sys_info.can_rollback {
                    return;
                }
                self.ask(PendingConfirm::SystemRollback);
            }
            StoreHit::CheckUpdates => {
                if self.busy_label.is_some() {
                    return;
                }
                self.clear_status();
                self.busy_label = Some(vexel_i18n::t("store.updates.checking"));
                self.dirty = true;
                self.worker.send(WorkerCmd::CheckUpdates {
                    force: true,
                    notify: false,
                });
            }
            StoreHit::UpgradeAll => {
                if self.busy_label.is_some() {
                    return;
                }
                self.clear_status();
                self.clear_logs();
                self.busy_label = Some(vexel_i18n::t("store.status.upgrading"));
                self.dirty = true;
                self.worker.send(WorkerCmd::UpgradeAll);
            }
            StoreHit::GarbageCollect => {
                if self.busy_label.is_some() {
                    return;
                }
                self.ask(PendingConfirm::GarbageCollect);
            }
            StoreHit::FirmwareRefresh => {
                if self.busy_label.is_some() {
                    return;
                }
                self.clear_status();
                self.clear_logs();
                self.busy_label = Some(vexel_i18n::t("store.fw.refreshing"));
                self.dirty = true;
                self.worker.send(WorkerCmd::RefreshFirmware);
            }
            StoreHit::FirmwareInstall(idx) => {
                if self.busy_label.is_some() {
                    return;
                }
                if let Some(upd) = self.firmware.updates().get(idx) {
                    self.ask(PendingConfirm::InstallFirmware(upd.clone()));
                }
            }
            StoreHit::DismissStatus => {
                self.clear_status();
            }
            StoreHit::ModalConfirm | StoreHit::ModalCancel => {}
        }
    }

    fn poll_worker(&mut self) {
        let events = self.worker.drain_events();
        for ev in events {
            match ev {
                WorkerEvent::InstalledLoaded(list) => {
                    self.installed_profile = list;
                    self.sys_info.profile_pkg_count = self.installed_profile.len();
                    self.sys_bins = detect_system_binaries();
                    self.hovered = None;
                    self.rebuild_visible_packages();
                }
                WorkerEvent::SystemInfoLoaded(info) => {
                    self.sys_info = info;
                    self.update_report = updates::load_cached_report();
                    self.dirty = true;
                }
                WorkerEvent::UpdatesChecked(rep) => {
                    self.update_report = Some(rep);
                    self.dirty = true;
                }
                WorkerEvent::FirmwareChecked(status) => {
                    self.firmware = status;
                    self.hovered = None;
                    self.dirty = true;
                }
                WorkerEvent::SearchResults {
                    query,
                    results,
                    fallback_error,
                } => {
                    if !self
                        .search
                        .complete(&query, results, fallback_error.is_some())
                        || self.tab != StoreTab::Search
                    {
                        continue;
                    }
                    if let Some(err) = fallback_error {
                        self.push_log(err);
                    }
                    self.selected = None;
                    self.hovered = None;
                    self.scroll_row = 0;
                    self.rebuild_visible_packages();
                }
                WorkerEvent::TaskStarted(label) => {
                    self.busy_label = Some(label);
                    self.busy_started = Some(Instant::now());
                    self.last_spinner_tick = Instant::now();
                    self.dirty = true;
                }
                WorkerEvent::TaskLog(line) => {
                    self.push_log(line);
                }
                WorkerEvent::TaskFinished { ok, message } => {
                    self.busy_label = None;
                    self.busy_started = None;
                    if !message.is_empty() {
                        self.set_status(message, !ok);
                    } else {
                        self.dirty = true;
                    }
                    // Typed on while this was running: the search waited for it.
                    self.catch_up_search();
                }
            }
        }
    }

    /// Opens the confirmation dialog for `action`.
    fn ask(&mut self, action: PendingConfirm) {
        self.modal_focus = ModalFocus::initial(action.starts_on_cancel());
        self.pending_confirm = Some(action);
        self.hovered = None;
        self.dirty = true;
    }

    fn handle_key_action(&mut self, sym: Keysym, utf8: Option<&str>) {
        // The confirmation dialog takes all keys.
        if self.pending_confirm.is_some() {
            match self.modal_focus.handle_keysym(sym.raw()) {
                ModalKey::Confirm => self.execute_confirmed_action(),
                ModalKey::Cancel => {
                    self.pending_confirm = None;
                    self.dirty = true;
                }
                ModalKey::Moved => self.dirty = true,
                ModalKey::Ignored => {}
            }
            return;
        }

        if self.modifiers.ctrl && (sym == Keysym::q || sym == Keysym::Q) {
            self.exit = true;
            return;
        }
        if self.modifiers.ctrl && (sym == Keysym::f || sym == Keysym::F) {
            self.search_input.focused = true;
            self.search_input.select_all();
            self.dirty = true;
            return;
        }
        if !self.search_input.focused && sym == Keysym::slash {
            self.search_input.focused = true;
            self.dirty = true;
            return;
        }

        if self.tab == StoreTab::System && matches!(sym, Keysym::Tab | Keysym::ISO_Left_Tab) {
            let back = self.modifiers.shift || sym == Keysym::ISO_Left_Tab;
            self.search_input.focused = false;
            self.button_focus
                .step(&self.renderer.system_buttons(), back);
            self.dirty = true;
            return;
        }

        if self.search_input.focused {
            let key = keysym_to_input_key(sym);
            match self.search_input.handle_key(
                key,
                utf8,
                self.modifiers.ctrl,
                self.modifiers.shift,
                self.modifiers.alt,
            ) {
                TextInputEvent::Changed => self.on_search_text_changed(),
                TextInputEvent::Moved => self.dirty = true,
                TextInputEvent::Submitted => self.trigger_search(true),
                TextInputEvent::Cancelled => {
                    if !self.search_input.text().is_empty() {
                        self.search_input.clear();
                        self.on_search_text_changed();
                    }
                    self.search_input.focused = false;
                    self.dirty = true;
                }
                TextInputEvent::Ignored => {}
            }
            return;
        }

        match sym {
            Keysym::Escape => {
                self.button_focus.clear();
                self.dirty = true;
                if self.status_is_err {
                    self.clear_status();
                }
            }
            Keysym::_1 => self.handle_hit(StoreHit::SelectTab(StoreTab::Discover)),
            Keysym::_2 => self.handle_hit(StoreHit::SelectTab(StoreTab::Search)),
            Keysym::_3 => self.handle_hit(StoreHit::SelectTab(StoreTab::Installed)),
            Keysym::_4 => self.handle_hit(StoreHit::SelectTab(StoreTab::System)),
            Keysym::Return | Keysym::KP_Enter | Keysym::space if self.tab == StoreTab::System => {
                let drawn = self.renderer.system_buttons();
                if let Some(hit) = self.button_focus.target().filter(|t| drawn.contains(t)) {
                    self.handle_hit(hit.clone());
                }
            }
            Keysym::Return | Keysym::KP_Enter => {
                if self.busy_label.is_none() {
                    if let Some(pkg) = self.selected.and_then(|i| self.visible_packages.get(i)) {
                        if pkg.profile_element.is_some() {
                            self.handle_hit(StoreHit::RemovePkg);
                        } else {
                            self.handle_hit(StoreHit::InstallPkg);
                        }
                    }
                }
            }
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
            Keysym::Home => {
                if !self.visible_packages.is_empty() {
                    self.selected = Some(0);
                    self.clamp_scroll();
                    self.dirty = true;
                }
            }
            Keysym::End => {
                if !self.visible_packages.is_empty() {
                    self.selected = Some(self.visible_packages.len() - 1);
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
                    self.selected =
                        Some((sel + step).min(self.visible_packages.len().saturating_sub(1)));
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
        if !self.appearance.changed() {
            return;
        }
        if let Some(new_theme) = query_wm_theme() {
            if new_theme.meta.id != self.theme.meta.id
                || new_theme.typography.ui_font != self.theme.typography.ui_font
                || new_theme.typography.mono_font != self.theme.typography.mono_font
                || (new_theme.typography.ui_scale - self.theme.typography.ui_scale).abs() > 0.01
            {
                self.theme = new_theme;
                self.dirty = true;
            }
        }
        if let Some(loc) = query_wm_locale() {
            if loc.active != vexel_i18n::current_locale() {
                vexel_i18n::set_locale(&loc.active);
                self.window.set_title(vexel_i18n::t("store.window_title"));
                self.dirty = true;
            }
        }
    }

    fn can_draw_now(&self) -> bool {
        self.frame_pending_since
            .map(|t| t.elapsed() >= Duration::from_millis(33))
            .unwrap_or(true)
    }

    fn render(&mut self, qh: &QueueHandle<Self>) {
        let (bw, bh) = self.scale.buffer_size(self.width, self.height);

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

        let modal_strings: Option<(String, String, String, String, bool)> =
            self.pending_confirm.as_ref().map(|p| match p {
                PendingConfirm::RemovePkg { name, package } => (
                    vexel_i18n::t("ux.confirm_remove_pkg_title"),
                    vexel_i18n::tf(
                        if package.managed() {
                            "ux.confirm_remove_managed_pkg_msg"
                        } else {
                            "ux.confirm_remove_pkg_msg"
                        },
                        &[("pkg", name)],
                    ),
                    vexel_i18n::t("ux.btn_remove"),
                    vexel_i18n::t("ux.btn_cancel"),
                    true,
                ),
                PendingConfirm::GarbageCollect => (
                    vexel_i18n::t("ux.confirm_gc_title"),
                    if self.sys_info.config_mode.can_update_system() {
                        vexel_i18n::t("ux.confirm_gc_nixos_msg")
                    } else {
                        vexel_i18n::t("ux.confirm_gc_msg")
                    },
                    vexel_i18n::t("ux.btn_apply"),
                    vexel_i18n::t("ux.btn_cancel"),
                    true,
                ),
                PendingConfirm::SystemUpdate { boot_only } => (
                    if *boot_only {
                        vexel_i18n::t("ux.confirm_sys_boot_title")
                    } else {
                        vexel_i18n::t("ux.confirm_sys_switch_title")
                    },
                    if *boot_only {
                        vexel_i18n::t("ux.confirm_sys_boot_msg")
                    } else {
                        vexel_i18n::t("ux.confirm_sys_switch_msg")
                    },
                    vexel_i18n::t("ux.btn_apply"),
                    vexel_i18n::t("ux.btn_cancel"),
                    false,
                ),
                PendingConfirm::SystemRollback => (
                    vexel_i18n::t("ux.confirm_sys_rollback_title"),
                    vexel_i18n::t("ux.confirm_sys_rollback_msg"),
                    vexel_i18n::t("ux.btn_apply"),
                    vexel_i18n::t("ux.btn_cancel"),
                    true,
                ),
                PendingConfirm::InstallFirmware(upd) => (
                    vexel_i18n::t("store.fw.confirm_title"),
                    vexel_i18n::tf(
                        if upd.needs_reboot {
                            "store.fw.confirm_msg_reboot"
                        } else {
                            "store.fw.confirm_msg"
                        },
                        &[
                            ("device", &upd.name),
                            ("from", &upd.current_version),
                            ("to", &upd.new_version),
                        ],
                    ),
                    vexel_i18n::t("store.fw.btn_install"),
                    vexel_i18n::t("ux.btn_cancel"),
                    false,
                ),
            });
        let modal = modal_strings
            .as_ref()
            .map(|(title, message, confirm, cancel, destructive)| ModalInfo {
                title,
                message,
                confirm_label: confirm,
                cancel_label: cancel,
                destructive: *destructive,
                focus: self.modal_focus,
            });

        let busy_elapsed_secs = self
            .busy_started
            .map(|t| t.elapsed().as_secs_f32())
            .unwrap_or(0.0);

        let view = RenderView {
            theme: &self.theme,
            tab: self.tab,
            category: self.category,
            packages: &self.visible_packages,
            selected: self.selected,
            scroll_row: self.scroll_row,
            hovered: self.hovered.as_ref(),
            focused: self
                .button_focus
                .target()
                .filter(|_| !self.search_input.focused),
            sys_info: &self.sys_info,
            update_report: self.update_report.as_ref(),
            firmware: &self.firmware,
            busy_label: self.busy_label.as_deref(),
            busy_elapsed_secs,
            logs: &self.logs,
            log_scroll: self.log_scroll,
            status_msg: &self.status_msg,
            status_is_err: self.status_is_err,
            last_search_fallback: self.search.fallback,
            list_sb_hovered: self.list_sb_hovered,
            list_sb_dragging: matches!(self.sb_drag, Some(SbDrag::List { .. })),
            log_sb_hovered: self.log_sb_hovered,
            log_sb_dragging: matches!(self.sb_drag, Some(SbDrag::Log { .. })),
            modal,
        };

        self.renderer.render(
            canvas,
            &mut self.text_engine,
            &mut self.search_input,
            &view,
            self.scale.factor() as f32,
        );

        let stride = (bw * 4) as i32;
        if let Ok((buffer, shm_slice)) =
            self.pool
                .create_buffer(bw as i32, bh as i32, stride, wl_shm::Format::Xrgb8888)
        {
            canvas.write_wl_shm_argb8888(shm_slice);
            let surface = self.window.wl_surface();
            self.scale.apply(surface, self.width, self.height);
            let _ = buffer.attach_to(surface);
            let rect = self.renderer.spinner_rect;
            let spinner_only = self.spinner_tick && !self.dirty && rect == self.last_spinner_rect;
            match rect.filter(|_| spinner_only) {
                Some((x, y, w, h)) => surface.damage_buffer(x, y, w, h),
                None => surface.damage_buffer(0, 0, bw as i32, bh as i32),
            }
            self.last_spinner_rect = rect;
            surface.frame(qh, surface.clone());
            surface.commit();
            self.frame_pending_since = Some(Instant::now());
        }
        self.dirty = false;
        self.spinner_tick = false;
    }
}

/// Whether the text in the search field needs a new search by itself. Enter also searches
/// for a single letter.
fn search_is_due(typed: &str, last_searched: &str) -> bool {
    typed.chars().nth(1).is_some() && typed != last_searched
}

/// After the window is closed: lets an install, update or the like come to its end, because
/// quitting now would stop it halfway. Tells the user that it goes on, and how it ended.
fn finish_in_background(worker: &StoreWorker, label: Option<String>) {
    if !worker.is_changing() {
        return;
    }
    let app_name = vexel_i18n::t("store.window_title");
    vexel_ui::send_desktop_notification(
        &app_name,
        label.as_deref().unwrap_or(&app_name),
        &vexel_i18n::t("store.status.background"),
    );
    if let Some((_, message)) = worker.wait_for_changes() {
        vexel_ui::send_desktop_notification_and_wait(&app_name, &app_name, &message);
    }
}

fn keysym_to_input_key(sym: Keysym) -> InputKey {
    match sym {
        Keysym::Return | Keysym::KP_Enter => InputKey::Return,
        Keysym::Escape => InputKey::Escape,
        Keysym::BackSpace => InputKey::BackSpace,
        Keysym::Delete => InputKey::Delete,
        Keysym::Left => InputKey::Left,
        Keysym::Right => InputKey::Right,
        Keysym::Home => InputKey::Home,
        Keysym::End => InputKey::End,
        Keysym::a | Keysym::A => InputKey::Char('a'),
        Keysym::c | Keysym::C => InputKey::Char('c'),
        Keysym::x | Keysym::X => InputKey::Char('x'),
        Keysym::v | Keysym::V => InputKey::Char('v'),
        Keysym::u | Keysym::U => InputKey::Char('u'),
        Keysym::k | Keysym::K => InputKey::Char('k'),
        Keysym::w | Keysym::W => InputKey::Char('w'),
        _ => InputKey::Other,
    }
}

impl CompositorHandler for StoreApp {
    fn scale_factor_changed(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &wl_surface::WlSurface,
        new_factor: i32,
    ) {
        if self.scale.set_integer_scale(new_factor) {
            self.dirty = true;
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
    fn frame(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_surface::WlSurface, _: u32) {
        self.frame_pending_since = None;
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
        let s = self.renderer.render_scale;
        for ev in events {
            self.pointer_pos = ev.position;
            let px = (ev.position.0 as f32) * s;
            let py = (ev.position.1 as f32) * s;

            match ev.kind {
                PointerEventKind::Enter { .. } | PointerEventKind::Motion { .. } => {
                    if let Some(drag) = self.sb_drag {
                        match drag {
                            SbDrag::List { grab_offset_y } => {
                                if let Some(sb) = self.renderer.list_scrollbar {
                                    let off = sb.offset_for_pointer(py, grab_offset_y);
                                    if off != self.scroll_row {
                                        self.scroll_row = off;
                                        self.dirty = true;
                                    }
                                }
                            }
                            SbDrag::Log { grab_offset_y } => {
                                if let Some(sb) = self.renderer.log_scrollbar {
                                    let off = sb.offset_for_pointer(py, grab_offset_y);
                                    let next = if off >= sb.max_offset {
                                        None
                                    } else {
                                        Some(off)
                                    };
                                    if next != self.log_scroll {
                                        self.log_scroll = next;
                                        self.dirty = true;
                                    }
                                }
                            }
                        }
                        continue;
                    }

                    let list_hov = self
                        .renderer
                        .list_scrollbar
                        .is_some_and(|sb| sb.hit_test(px, py, 4.0 * s) != ScrollbarHit::None);
                    let log_hov = self
                        .renderer
                        .log_scrollbar
                        .is_some_and(|sb| sb.hit_test(px, py, 4.0 * s) != ScrollbarHit::None);
                    if list_hov != self.list_sb_hovered || log_hov != self.log_sb_hovered {
                        self.list_sb_hovered = list_hov;
                        self.log_sb_hovered = log_hov;
                        self.dirty = true;
                    }

                    let next = self.renderer.hit_test(ev.position.0, ev.position.1);
                    if next != self.hovered {
                        self.hovered = next;
                        self.dirty = true;
                    }
                }
                PointerEventKind::Leave { .. } => {
                    if self.sb_drag.is_none()
                        && (self.hovered.is_some() || self.list_sb_hovered || self.log_sb_hovered)
                    {
                        self.hovered = None;
                        self.list_sb_hovered = false;
                        self.log_sb_hovered = false;
                        self.dirty = true;
                    }
                }
                PointerEventKind::Press {
                    button: BTN_LEFT, ..
                } => {
                    // Check scrollbars first (when no confirmation modal is open).
                    if self.pending_confirm.is_none() {
                        if let Some(sb) = self.renderer.list_scrollbar {
                            match sb.hit_test(px, py, 4.0 * s) {
                                ScrollbarHit::Thumb => {
                                    self.sb_drag = Some(SbDrag::List {
                                        grab_offset_y: py - sb.thumb.y,
                                    });
                                    self.dirty = true;
                                    continue;
                                }
                                ScrollbarHit::TrackAbove => {
                                    self.scroll_row =
                                        self.scroll_row.saturating_sub(sb.visible_items.max(1));
                                    self.dirty = true;
                                    continue;
                                }
                                ScrollbarHit::TrackBelow => {
                                    self.scroll_row = (self.scroll_row + sb.visible_items.max(1))
                                        .min(sb.max_offset);
                                    self.dirty = true;
                                    continue;
                                }
                                ScrollbarHit::None => {}
                            }
                        }
                        if let Some(sb) = self.renderer.log_scrollbar {
                            match sb.hit_test(px, py, 4.0 * s) {
                                ScrollbarHit::Thumb => {
                                    self.sb_drag = Some(SbDrag::Log {
                                        grab_offset_y: py - sb.thumb.y,
                                    });
                                    self.dirty = true;
                                    continue;
                                }
                                ScrollbarHit::TrackAbove => {
                                    let cur = self.log_scroll.unwrap_or(sb.max_offset);
                                    self.log_scroll =
                                        Some(cur.saturating_sub(sb.visible_items.max(1)));
                                    self.dirty = true;
                                    continue;
                                }
                                ScrollbarHit::TrackBelow => {
                                    let cur = self.log_scroll.unwrap_or(sb.max_offset);
                                    let next = (cur + sb.visible_items.max(1)).min(sb.max_offset);
                                    self.log_scroll = if next >= sb.max_offset {
                                        None
                                    } else {
                                        Some(next)
                                    };
                                    self.dirty = true;
                                    continue;
                                }
                                ScrollbarHit::None => {}
                            }
                        }
                    }

                    if let Some(hit) = self.renderer.hit_test(ev.position.0, ev.position.1) {
                        self.button_focus
                            .clicked(&self.renderer.system_buttons(), &hit);
                        self.handle_hit(hit);
                    } else if self.pending_confirm.is_some() {
                        // Clicking outside modal cancels it cleanly.
                        self.pending_confirm = None;
                        self.dirty = true;
                    } else if self.search_input.focused {
                        self.search_input.focused = false;
                        self.dirty = true;
                    }
                }
                PointerEventKind::Release {
                    button: BTN_LEFT, ..
                } => {
                    if self.sb_drag.take().is_some() {
                        self.dirty = true;
                    }
                }
                PointerEventKind::Axis {
                    vertical, source, ..
                } => {
                    if self.pending_confirm.is_some() {
                        self.scroll.reset();
                        continue;
                    }
                    let over_log = self.renderer.is_over_log_box(ev.position.0, ev.position.1)
                        && !self.logs.is_empty();
                    let row_px = if over_log {
                        self.renderer.log_line_step
                    } else {
                        self.renderer.row_step
                    } / self.renderer.render_scale;
                    let axis =
                        AxisInput::new(vertical.absolute, vertical.discrete, vertical.stop, source);
                    let delta = self.scroll.rows(axis, row_px as f64, 3.0);
                    if delta == 0 {
                        continue;
                    }

                    // Route scroll wheel to log box when pointer is over it.
                    if over_log {
                        let vis = self.renderer.visible_log_lines.max(1);
                        let max_off = self.logs.len().saturating_sub(vis);
                        let cur = self.log_scroll.unwrap_or(max_off);
                        let next = if delta > 0 {
                            (cur + delta as usize).min(max_off)
                        } else {
                            cur.saturating_sub((-delta) as usize)
                        };
                        self.log_scroll = if next >= max_off { None } else { Some(next) };
                        self.dirty = true;
                    } else if !self.visible_packages.is_empty() {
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
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &wl_keyboard::WlKeyboard,
        _: u32,
        event: KeyEvent,
    ) {
        let in_dialog = self.pending_confirm.is_some();
        self.handle_key_action(event.keysym, event.utf8.as_deref());
        // Never repeated: holding Enter or Space must not answer a dialog, and what answered one
        // must not go on in the window behind it.
        let presses = event.keysym == Keysym::space && !self.search_input.focused;
        if !in_dialog
            && !presses
            && !matches!(
                event.keysym,
                Keysym::Return | Keysym::KP_Enter | Keysym::Escape
            )
        {
            self.key_repeater
                .on_press((event.raw_code, event.keysym, event.utf8));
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

impl ShmHandler for StoreApp {
    fn shm_state(&mut self) -> &mut Shm {
        &mut self.shm
    }
}

delegate_compositor!(StoreApp);
vexel_ui::delegate_fractional_scale!(StoreApp);

impl vexel_ui::FractionalScaleHandler for StoreApp {
    fn fractional_scale_changed(&mut self, _surface: &wl_surface::WlSurface, _factor: f64) {
        self.dirty = true;
    }
}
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

fn parse_cli_tab(arg: &str) -> Option<StoreTab> {
    match arg.trim().to_ascii_lowercase().as_str() {
        "discover" | "entdecken" => Some(StoreTab::Discover),
        "search" | "suche" => Some(StoreTab::Search),
        "installed" | "installiert" | "apps" => Some(StoreTab::Installed),
        "system" | "updates" => Some(StoreTab::System),
        _ => None,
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
    if let Some(loc) = query_wm_locale() {
        vexel_i18n::set_locale(&loc.active);
    }

    let args: Vec<String> = std::env::args().skip(1).collect();
    let mut initial_tab = StoreTab::Discover;
    let mut check_updates = false;
    let mut do_notify = false;
    let mut force_check = false;
    let mut output_json = false;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--check-updates" => check_updates = true,
            "--notify" => do_notify = true,
            "--force" => force_check = true,
            "--json" => output_json = true,
            "--tab" => {
                if let Some(val) = args.get(i + 1) {
                    if let Some(tab) = parse_cli_tab(val) {
                        initial_tab = tab;
                    }
                    i += 1;
                }
            }
            s if s.starts_with("--tab=") => {
                if let Some(tab) = parse_cli_tab(&s["--tab=".len()..]) {
                    initial_tab = tab;
                }
            }
            _ => {}
        }
        i += 1;
    }

    if check_updates {
        let mut rep = updates::run_update_check(force_check);
        if do_notify {
            updates::notify_if_updates(&mut rep, force_check);
        }
        if output_json {
            if let Ok(json) = serde_json::to_string_pretty(&rep) {
                println!("{json}");
            }
        } else if let Some(ref err) = rep.error {
            eprintln!("update check warning: {err}");
        } else if rep.has_updates() {
            println!(
                "updates available: {} system input(s), {} profile package(s)",
                rep.system_updates.len(),
                rep.profile_updates.len()
            );
        } else {
            println!(
                "up to date (checked {} system input(s), {} profile package(s))",
                rep.checked_system_inputs, rep.checked_profile_pkgs
            );
        }
        return;
    }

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
    let scale = vexel_ui::FractionalScaling::bind(&globals, &qh).surface(&surface, &qh);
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
        scale,
        configured: false,
        dirty: true,
        exit: false,

        theme,
        tab: initial_tab,
        category: Category::All,
        search_input: TextInput::new(),
        search_debounce: None,
        search: CatalogSearch::default(),

        curated,
        installed_profile: Vec::new(),
        sys_bins,
        sys_info: NixSystemInfo::default(),
        update_report: updates::load_cached_report(),
        firmware: firmware::FirmwareStatus::Unknown,

        visible_packages: Vec::new(),
        selected: Some(0),
        scroll_row: 0,
        hovered: None,
        button_focus: ButtonFocus::default(),
        scroll: ScrollAccumulator::default(),
        sb_drag: None,
        list_sb_hovered: false,
        log_sb_hovered: false,

        worker: StoreWorker::spawn(),
        busy_label: None,
        busy_started: None,
        last_spinner_tick: Instant::now(),
        spinner_tick: false,
        last_spinner_rect: None,
        logs: Vec::new(),
        log_scroll: None,
        status_msg: String::new(),
        status_is_err: false,
        status_until: None,
        pending_confirm: None,
        modal_focus: ModalFocus::Cancel,
        appearance: vexel_ui::AppearanceWatcher::new(),
        frame_pending_since: None,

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

        if let Some(due) = app.search_debounce {
            if Instant::now() >= due {
                // While something is running, its end starts the search.
                app.search_debounce = None;
                if app.tab == StoreTab::Search && app.busy_label.is_none() {
                    app.trigger_search(false);
                }
            }
        }

        // Busy spinner: ~8 fps, spinner-rect damage only, and only once the previous frame
        // was shown (no frame callback = hidden window = no animation).
        if app.busy_label.is_some()
            && app.frame_pending_since.is_none()
            && app.last_spinner_tick.elapsed() >= SPINNER_FRAME
        {
            app.last_spinner_tick = Instant::now();
            app.spinner_tick = true;
        }

        if let Some(until) = app.status_until {
            if Instant::now() >= until {
                app.status_until = None;
                app.status_msg.clear();
                app.dirty = true;
            }
        }

        app.poll_theme();

        if (app.dirty || app.spinner_tick) && app.configured && app.can_draw_now() {
            app.render(&qh);
        }

        let _ = conn.flush();
        if app.exit {
            break;
        }

        // Sleep until the next real deadline; Wayland, worker and appearance fds wake us.
        let now = Instant::now();
        let mut deadlines: Vec<Instant> = Vec::with_capacity(4);
        if let Some(since) = app.frame_pending_since.filter(|_| app.dirty) {
            // Fallback re-render when the frame callback does not come back.
            deadlines.push(since + Duration::from_millis(33));
        }
        if app.busy_label.is_some() && app.frame_pending_since.is_none() {
            deadlines.push(app.last_spinner_tick + SPINNER_FRAME);
        }
        deadlines.extend(app.search_debounce);
        deadlines.extend(app.status_until);
        let mut base_timeout = if app.worker.wake_fd().is_none() {
            300
        } else if app.appearance.fd().is_none() {
            4_000
        } else {
            IDLE_BLOCK_MS
        };
        if let Some(next) = deadlines.into_iter().min() {
            let ms = next.saturating_duration_since(now).as_millis() as i32 + 1;
            base_timeout = base_timeout.min(ms);
        }
        let timeout_ms = app.key_repeater.poll_timeout_ms(base_timeout);

        if let Some(guard) = event_queue.prepare_read() {
            let wake_fd = app.worker.wake_fd();
            let mut pfds = [
                libc::pollfd {
                    fd: guard.connection_fd().as_raw_fd(),
                    events: libc::POLLIN,
                    revents: 0,
                },
                libc::pollfd {
                    fd: wake_fd.unwrap_or(-1),
                    events: libc::POLLIN,
                    revents: 0,
                },
                libc::pollfd {
                    fd: app.appearance.fd().unwrap_or(-1),
                    events: libc::POLLIN,
                    revents: 0,
                },
            ];
            let nfds = pfds.len() as libc::nfds_t;
            let ret = unsafe { libc::poll(pfds.as_mut_ptr(), nfds, timeout_ms) };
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

    let (worker, label) = app.into_worker();
    let _ = conn.flush();
    drop((qh, globals, event_queue, conn));
    finish_in_background(&worker, label);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn text_typed_during_a_search_is_searched_for_afterwards() {
        // "fire" is being searched, meanwhile the field says "firefox".
        assert!(search_is_due("firefox", "fire"));
        assert!(!search_is_due("firefox", "firefox"));
        // Cleared, or too short to search without Enter.
        assert!(!search_is_due("", "fire"));
        assert!(!search_is_due("f", "fire"));
        assert!(!search_is_due("ü", "fire"));
    }

    #[test]
    fn late_search_results_do_not_restore_cleared_or_superseded_packages() {
        let mut search = CatalogSearch {
            query: "fire".into(),
            ..CatalogSearch::default()
        };
        assert!(search.complete("fire", curated_catalog(), true));
        assert!(!search.results.is_empty());
        search.text_changed("f");
        assert!(search.results.is_empty());
        assert!(!search.fallback);
        assert!(!search.complete("fire", curated_catalog(), true));
        search.query = "fd".into();
        assert!(!search.complete("fire", curated_catalog(), true));
        search.text_changed("");
        assert!(!search.complete("fd", curated_catalog(), true));
        assert!(search.results.is_empty() && !search.fallback);
    }
}
