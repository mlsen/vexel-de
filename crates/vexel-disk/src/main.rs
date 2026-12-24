mod scanner;
mod trash;
mod ui;
mod viz;

use std::os::fd::AsRawFd;
use std::path::{Path, PathBuf};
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
use vexel_i18n::format_bytes;
use vexel_protocol::Theme;
use vexel_ui::{
    query_wm_locale, query_wm_theme, AxisInput, ButtonFocus, Canvas, KeyRepeater, ModalFocus,
    ModalKey, ScrollAccumulator, ScrollbarHit, TextEngine,
};
use wayland_client::{
    globals::registry_queue_init,
    protocol::{wl_keyboard, wl_output, wl_pointer, wl_seat, wl_shm, wl_surface},
    Connection, QueueHandle,
};

use crate::scanner::{
    open_in_files, open_in_terminal, CleanupEntry, CleanupKind, DiskTree, DiskWorker, HomeSnapshot,
    VolumeInfo, WorkerCmd, WorkerEvent,
};
use crate::ui::{DiskHit, DiskRenderer, DiskTab, ModalInfo, RenderView, ScanProgressView};
use crate::viz::VizMode;

const BTN_LEFT: u32 = 0x110;
const FALLBACK_THEME_TOML: &str = include_str!("../../../themes/catppuccin-frappe.toml");
/// Busy spinner / scan progress frame interval (~8 fps).
const SPINNER_FRAME: Duration = Duration::from_millis(125);
/// Poll cap when nothing is pending (all wakeups come from fds).
const IDLE_BLOCK_MS: i32 = 60_000;

#[derive(Debug, Clone)]
enum PendingConfirm {
    Remove {
        path: PathBuf,
        size: u64,
        /// Deleted for good instead of moved to the trash.
        permanent: bool,
    },
    RunCleanup {
        kind: CleanupKind,
        size: u64,
    },
    DeleteSnapshot {
        id: u64,
        date: String,
    },
}

impl PendingConfirm {
    /// Whether it deletes something that does not come back by itself.
    fn is_destructive(&self) -> bool {
        match self {
            Self::Remove { permanent, .. } => *permanent,
            Self::RunCleanup { kind, .. } => {
                matches!(kind, CleanupKind::Trash | CleanupKind::UserCache)
            }
            Self::DeleteSnapshot { .. } => true,
        }
    }
}

/// `path` for a dialog: complete unless it would fill the window; then the middle goes.
fn path_label(path: &Path) -> String {
    const MAX: usize = 240;
    let full = path.display().to_string();
    let len = full.chars().count();
    if len <= MAX {
        return full;
    }
    let head: String = full.chars().take(MAX / 4).collect();
    let tail: String = full.chars().skip(len - MAX * 3 / 4).collect();
    format!("{head}…{tail}")
}

/// The buttons of the Cleanup tab that can be pressed, from top to bottom, whether they are in
/// view or not. `busy` while something is running.
fn cleanup_buttons(entries: &[CleanupEntry], busy: bool) -> Vec<DiskHit> {
    if busy {
        return Vec::new();
    }
    let clean = entries.iter().filter(|e| e.can_clean());
    std::iter::once(DiskHit::RefreshCleanup)
        .chain(clean.map(|e| DiskHit::RunCleanup(e.kind)))
        .collect()
}

/// The scroll position, changed as little as needed to show `row` among `visible` ones.
fn scroll_to_show(row: usize, scroll: usize, visible: usize) -> usize {
    scroll.clamp((row + 1).saturating_sub(visible.max(1)), row)
}

/// What F5 does in `tab`.
fn refresh_hit(tab: DiskTab) -> DiskHit {
    match tab {
        DiskTab::Analyze => DiskHit::Rescan,
        DiskTab::Cleanup => DiskHit::RefreshCleanup,
        DiskTab::Snapshots => DiskHit::RefreshSnapshots,
    }
}

struct ScanProgress {
    path: PathBuf,
    bytes: u64,
    files: u64,
    dirs: u64,
    started: Instant,
}

struct DiskApp {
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
    tab: DiskTab,
    viz_mode: VizMode,
    home_path: Option<PathBuf>,
    volumes: Vec<VolumeInfo>,
    active_scan_root: PathBuf,
    tree: Option<DiskTree>,
    current_node: usize,
    selected_node: Option<usize>,
    hovered_node: Option<usize>,
    scroll_row: usize,
    cleanup_scroll: usize,
    snapshot_scroll: usize,
    scroll: ScrollAccumulator,
    hovered: Option<DiskHit>,
    /// The button of the Cleanup tab with the keyboard.
    button_focus: ButtonFocus<DiskHit>,
    last_click: Option<(usize, Instant)>,

    list_sb_hovered: bool,
    list_sb_drag_offset: Option<f32>,

    worker: DiskWorker,
    scanning: Option<ScanProgress>,
    removed_while_scanning: Vec<PathBuf>,
    /// What the worker is deleting or moving to the trash right now, or will next.
    removing: Vec<PathBuf>,
    removing_since: Instant,
    cleanup_entries: Vec<CleanupEntry>,
    cleanup_loaded: bool,
    cleanup_busy: Option<(String, Instant)>,
    snapshots: Vec<HomeSnapshot>,
    snapshots_loaded: bool,
    last_spinner_tick: Instant,
    /// Only the footer (spinner / scan counters) changed: re-render, damage just the footer.
    footer_tick: bool,
    last_footer_rect: Option<(i32, i32, i32, i32)>,

    status_msg: String,
    status_is_err: bool,
    status_until: Option<Instant>,
    pending_confirm: Option<PendingConfirm>,
    modal_focus: ModalFocus,
    /// inotify watch on the WM appearance stamp (replaces 2-4 s GetTheme/GetLocale IPC polls).
    appearance: vexel_ui::AppearanceWatcher,
    frame_pending_since: Option<Instant>,

    text_engine: TextEngine,
    renderer: DiskRenderer,
    canvas: Option<Canvas>,

    pointer: Option<wl_pointer::WlPointer>,
    keyboard: Option<wl_keyboard::WlKeyboard>,
    modifiers: Modifiers,
    pointer_pos: (f64, f64),
    key_repeater: KeyRepeater<(u32, Keysym, Option<String>)>,
}

impl DiskApp {
    fn set_status(&mut self, msg: impl Into<String>, is_err: bool) {
        self.status_msg = msg.into();
        self.status_is_err = is_err;
        self.status_until = if is_err {
            None
        } else {
            Some(Instant::now() + Duration::from_secs(6))
        };
        self.dirty = true;
    }

    fn start_scan(&mut self, path: PathBuf) {
        self.tab = DiskTab::Analyze;
        self.active_scan_root = path.clone();
        self.tree = None;
        self.current_node = 0;
        self.selected_node = None;
        self.hovered_node = None;
        self.scroll_row = 0;
        self.removed_while_scanning.clear();
        self.scanning = Some(ScanProgress {
            path: path.clone(),
            bytes: 0,
            files: 0,
            dirs: 0,
            started: Instant::now(),
        });
        self.worker.scan_path(path);
        self.dirty = true;
    }

    fn navigate_to_node(&mut self, node_id: usize) {
        let Some(ref tree) = self.tree else { return };
        let Some(node) = tree.node(node_id) else {
            return;
        };
        // A double click can still hit the row of a folder that was removed just now.
        if node.is_dir && tree.full_path(node_id).is_some() {
            self.current_node = node_id;
            self.selected_node = node.children.first().copied();
            self.hovered_node = None;
            self.scroll_row = 0;
            self.dirty = true;
        }
    }

    fn navigate_up(&mut self) {
        let parent = self
            .tree
            .as_ref()
            .and_then(|t| t.node(self.current_node))
            .and_then(|n| n.parent);
        if let Some(pid) = parent {
            let prev = self.current_node;
            self.current_node = pid;
            self.selected_node = Some(prev);
            self.hovered_node = None;
            self.ensure_selected_visible();
            self.dirty = true;
        }
    }

    /// Rows or cards in the list of the current tab.
    fn list_len(&self) -> usize {
        match self.tab {
            DiskTab::Analyze => self
                .tree
                .as_ref()
                .and_then(|t| t.node(self.current_node))
                .map_or(0, |n| n.children.len()),
            DiskTab::Cleanup => self.cleanup_entries.len(),
            DiskTab::Snapshots => self.snapshots.len(),
        }
    }

    /// Shows the list of the current tab from `row` on, as far as there is something to show.
    fn scroll_to(&mut self, row: usize) {
        let max = self
            .list_len()
            .saturating_sub(self.renderer.page_rows.max(1));
        let scroll = match self.tab {
            DiskTab::Analyze => &mut self.scroll_row,
            DiskTab::Cleanup => &mut self.cleanup_scroll,
            DiskTab::Snapshots => &mut self.snapshot_scroll,
        };
        let row = row.min(max);
        if *scroll != row {
            *scroll = row;
            // Something else is under the pointer now.
            self.hovered = None;
            self.hovered_node = None;
            self.dirty = true;
        }
    }

    fn scroll_by(&mut self, rows: isize) {
        let now = match self.tab {
            DiskTab::Analyze => self.scroll_row,
            DiskTab::Cleanup => self.cleanup_scroll,
            DiskTab::Snapshots => self.snapshot_scroll,
        };
        let max = self
            .list_len()
            .saturating_sub(self.renderer.page_rows.max(1));
        self.scroll_to(now.min(max).saturating_add_signed(rows));
    }

    /// Tab, or Shift+Tab with `back`, in the Cleanup tab: the ring goes to the next button, and
    /// its card comes into view.
    fn move_button_focus(&mut self, back: bool) {
        let buttons = cleanup_buttons(&self.cleanup_entries, self.cleanup_busy.is_some());
        self.button_focus.step(&buttons, back);
        self.reveal_focused_card();
        self.dirty = true;
    }

    fn reveal_focused_card(&mut self) {
        let Some(DiskHit::RunCleanup(kind)) = self.button_focus.target() else {
            return;
        };
        if let Some(row) = self.cleanup_entries.iter().position(|e| e.kind == *kind) {
            let visible = self.renderer.page_rows;
            self.scroll_to(scroll_to_show(row, self.cleanup_scroll, visible));
        }
    }

    /// Enter or Space in the Cleanup tab.
    fn press_focused_button(&mut self) {
        let buttons = cleanup_buttons(&self.cleanup_entries, self.cleanup_busy.is_some());
        let target = self.button_focus.target().cloned();
        if let Some(hit) = target.filter(|t| buttons.contains(t)) {
            self.reveal_focused_card();
            self.handle_click(hit);
        }
    }

    /// Arrow and page keys: move the selection in the file list, scroll the other tabs.
    fn move_in_list(&mut self, rows: isize) {
        if self.tab == DiskTab::Analyze {
            self.move_selection(rows);
        } else {
            self.scroll_by(rows);
        }
    }

    fn ensure_selected_visible(&mut self) {
        let Some(sel) = self.selected_node else {
            return;
        };
        let Some(cur) = self.tree.as_ref().and_then(|t| t.node(self.current_node)) else {
            return;
        };
        let Some(pos) = cur.children.iter().position(|&c| c == sel) else {
            return;
        };
        let vis = self.renderer.visible_rows.max(1);
        if pos < self.scroll_row {
            self.scroll_row = pos;
        } else if pos >= self.scroll_row + vis {
            self.scroll_row = pos + 1 - vis;
        }
    }

    fn move_selection(&mut self, delta: isize) {
        let Some(cur) = self.tree.as_ref().and_then(|t| t.node(self.current_node)) else {
            return;
        };
        if cur.children.is_empty() {
            return;
        }
        let cur_idx = self
            .selected_node
            .and_then(|sel| cur.children.iter().position(|&c| c == sel))
            .unwrap_or(0);
        let next_idx = (cur_idx as isize)
            .saturating_add(delta)
            .clamp(0, (cur.children.len() - 1) as isize) as usize;
        self.selected_node = Some(cur.children[next_idx]);
        self.ensure_selected_visible();
        self.dirty = true;
    }

    fn selected_path(&self) -> Option<PathBuf> {
        self.tree.as_ref()?.full_path(self.selected_node?)
    }

    /// Asks before moving the selected entry to the trash or deleting it for good.
    fn request_remove_selected(&mut self, permanent: bool) {
        let Some((node_id, tree)) = self.selected_node.zip(self.tree.as_ref()) else {
            return;
        };
        let (Some(node), Some(path)) = (tree.node(node_id), tree.full_path(node_id)) else {
            return;
        };
        if self.removing.iter().any(|r| path.starts_with(r)) {
            return;
        }
        self.ask(PendingConfirm::Remove {
            path,
            size: node.size_bytes,
            permanent,
        });
    }

    /// Takes a removed entry out of the scanned tree and the view.
    fn forget_removed(&mut self, path: &Path) {
        let Some(tree) = self.tree.as_mut() else {
            return;
        };
        let Some(node_id) = tree.find_path(path) else {
            return;
        };
        tree.remove_and_follow(node_id, &mut self.current_node, &mut self.selected_node);
        if self
            .hovered_node
            .is_some_and(|id| tree.full_path(id).is_none())
        {
            self.hovered_node = None;
        }
        // A question about something inside the removed folder has become pointless.
        if matches!(&self.pending_confirm,
            Some(PendingConfirm::Remove { path: asked, .. }) if asked.starts_with(path))
        {
            self.pending_confirm = None;
        }
        let rows = tree.node(self.current_node).map_or(0, |n| n.children.len());
        self.scroll_row = self
            .scroll_row
            .min(rows.saturating_sub(self.renderer.visible_rows.max(1)));
        self.dirty = true;
    }

    fn execute_confirmed(&mut self) {
        let Some(action) = self.pending_confirm.take() else {
            return;
        };
        match action {
            // Runs on the worker: a cross-device move to the trash or deleting a large
            // tree can take minutes and must not freeze the window. The result arrives as
            // `WorkerEvent::PathRemoved`.
            PendingConfirm::Remove {
                path, permanent, ..
            } => {
                if self.removing.is_empty() {
                    self.removing_since = Instant::now();
                }
                self.removing.push(path.clone());
                self.worker.send(WorkerCmd::RemovePath { path, permanent });
                self.dirty = true;
            }
            PendingConfirm::RunCleanup { kind, .. } => {
                let lbl = vexel_i18n::tf(
                    "disk.clean.running",
                    &[("name", &vexel_i18n::t(kind.title_key()))],
                );
                self.cleanup_busy = Some((lbl, Instant::now()));
                self.worker.send(WorkerCmd::RunCleanup(kind));
                self.dirty = true;
            }
            PendingConfirm::DeleteSnapshot { id, .. } => {
                self.cleanup_busy = Some((vexel_i18n::t("disk.snap.loading"), Instant::now()));
                self.worker.send(WorkerCmd::DeleteSnapshot(id));
                self.dirty = true;
            }
        }
    }

    fn handle_click(&mut self, hit: DiskHit) {
        match hit {
            DiskHit::ModalCancel => {
                self.pending_confirm = None;
                self.dirty = true;
            }
            DiskHit::ModalConfirm => {
                self.execute_confirmed();
            }
            DiskHit::SelectTab(tab) => {
                if self.tab != tab {
                    self.tab = tab;
                    self.button_focus.clear();
                    if tab == DiskTab::Cleanup && !self.cleanup_loaded {
                        self.cleanup_busy =
                            Some((vexel_i18n::t("disk.clean.scanning"), Instant::now()));
                        self.worker.send(WorkerCmd::ScanCleanup);
                    }
                    if tab == DiskTab::Snapshots && !self.snapshots_loaded {
                        self.worker.send(WorkerCmd::ListSnapshots);
                    }
                    self.dirty = true;
                }
            }
            DiskHit::ScanPath(path) => {
                self.start_scan(path);
            }
            DiskHit::GoUp | DiskHit::VizHub => {
                self.navigate_up();
            }
            DiskHit::Rescan => {
                let p = self.active_scan_root.clone();
                self.start_scan(p);
            }
            DiskHit::Breadcrumb(nid) => {
                self.navigate_to_node(nid);
            }
            DiskHit::SetVizMode(mode) => {
                if self.viz_mode != mode {
                    self.viz_mode = mode;
                    self.dirty = true;
                }
            }
            DiskHit::VizNode(nid) => {
                let is_dir = self
                    .tree
                    .as_ref()
                    .and_then(|t| t.node(nid))
                    .map(|n| n.is_dir)
                    .unwrap_or(false);
                if is_dir && self.selected_node == Some(nid) {
                    self.navigate_to_node(nid);
                } else {
                    self.selected_node = Some(nid);
                    self.ensure_selected_visible();
                    self.dirty = true;
                }
            }
            DiskHit::TableRow(nid) => {
                let now = Instant::now();
                let is_double = self
                    .last_click
                    .map(|(prev_id, at)| {
                        prev_id == nid && now.duration_since(at) <= Duration::from_millis(380)
                    })
                    .unwrap_or(false);
                self.last_click = Some((nid, now));
                if is_double {
                    self.navigate_to_node(nid);
                } else {
                    self.selected_node = Some(nid);
                    self.dirty = true;
                }
            }
            DiskHit::OpenFiles => {
                if let Some(path) = self.selected_path() {
                    open_in_files(&path);
                }
            }
            DiskHit::OpenTerm => {
                if let Some(path) = self.selected_path() {
                    open_in_terminal(&path);
                }
            }
            DiskHit::MoveToTrash => self.request_remove_selected(false),
            DiskHit::DeletePerm => self.request_remove_selected(true),
            DiskHit::RefreshCleanup => {
                self.cleanup_busy = Some((vexel_i18n::t("disk.clean.scanning"), Instant::now()));
                self.worker.send(WorkerCmd::ScanCleanup);
                self.dirty = true;
            }
            DiskHit::RunCleanup(kind) => {
                let sz = self
                    .cleanup_entries
                    .iter()
                    .find(|e| e.kind == kind)
                    .map(|e| e.size_bytes)
                    .unwrap_or(0);
                self.ask(PendingConfirm::RunCleanup { kind, size: sz });
            }
            DiskHit::RefreshSnapshots => {
                self.snapshots_loaded = false;
                self.worker.send(WorkerCmd::ListSnapshots);
                self.dirty = true;
            }
            DiskHit::CreateSnapshot => {
                self.cleanup_busy = Some((vexel_i18n::t("disk.snap.loading"), Instant::now()));
                self.worker.send(WorkerCmd::CreateSnapshot(String::new()));
                self.dirty = true;
            }
            DiskHit::OpenSnapshot(path) => {
                open_in_files(&path);
            }
            DiskHit::DeleteSnapshot(id) => {
                let date = self
                    .snapshots
                    .iter()
                    .find(|s| s.id == id)
                    .map(|s| s.date.clone())
                    .unwrap_or_default();
                self.ask(PendingConfirm::DeleteSnapshot { id, date });
            }
            DiskHit::DismissStatus => {
                self.status_msg.clear();
                self.status_is_err = false;
                self.status_until = None;
                self.dirty = true;
            }
        }
    }

    fn poll_worker(&mut self) {
        for ev in self.worker.drain_events() {
            match ev {
                WorkerEvent::VolumesLoaded(vols) => {
                    self.volumes = vols;
                    self.dirty = true;
                }
                WorkerEvent::PathRemoved {
                    path,
                    permanent,
                    result,
                } => {
                    self.removing.retain(|r| *r != path);
                    self.dirty = true;
                    match result {
                        Ok(()) => {
                            self.forget_removed(&path);
                            if self.scanning.is_some() {
                                self.removed_while_scanning.push(path.clone());
                            }
                            let name = path
                                .file_name()
                                .map(|n| n.to_string_lossy().into_owned())
                                .unwrap_or_else(|| path.display().to_string());
                            let key = if permanent {
                                "disk.status.deleted"
                            } else {
                                "disk.status.trashed"
                            };
                            self.set_status(vexel_i18n::tf(key, &[("name", &name)]), false);
                        }
                        Err(err) => self.set_status(err, true),
                    }
                }
                WorkerEvent::ScanProgress {
                    path,
                    bytes,
                    files,
                    dirs,
                } => {
                    // Shown with the next (throttled) footer tick, not as a full repaint.
                    if let Some(ref mut prog) = self.scanning {
                        if prog.path == path {
                            prog.bytes = bytes;
                            prog.files = files;
                            prog.dirs = dirs;
                        }
                    }
                }
                WorkerEvent::ScanFinished(tree) => {
                    if tree.root_path == self.active_scan_root {
                        self.scanning = None;
                        self.current_node = 0;
                        self.selected_node = tree.node(0).and_then(|n| n.children.first().copied());
                        self.hovered_node = None;
                        self.scroll_row = 0;
                        self.pending_confirm = None;
                        self.tree = Some(tree);
                        // The scan may have read a folder just before it was removed.
                        for path in std::mem::take(&mut self.removed_while_scanning) {
                            if path.symlink_metadata().is_err() {
                                self.forget_removed(&path);
                            }
                        }
                        self.dirty = true;
                    }
                }
                WorkerEvent::CleanupLoaded(entries) => {
                    self.cleanup_entries = entries;
                    self.cleanup_loaded = true;
                    self.cleanup_busy = None;
                    self.dirty = true;
                }
                WorkerEvent::CleanupFinished { ok, message } => {
                    self.set_status(message, !ok);
                }
                WorkerEvent::SnapshotsLoaded(res) => {
                    self.cleanup_busy = None;
                    self.snapshots_loaded = true;
                    match res {
                        Ok(list) => self.snapshots = list,
                        Err(err) => self.set_status(err, true),
                    }
                    self.dirty = true;
                }
                WorkerEvent::SnapshotOpFinished { ok, message } => {
                    self.cleanup_busy = None;
                    self.set_status(message, !ok);
                }
            }
        }
    }

    fn poll_theme(&mut self) {
        if !self.appearance.changed() {
            return;
        }
        if let Some(theme) = query_wm_theme() {
            if theme.meta.name != self.theme.meta.name
                || theme.colors.bg != self.theme.colors.bg
                || theme.colors.accent != self.theme.colors.accent
                || theme.typography.ui_font != self.theme.typography.ui_font
            {
                self.theme = theme;
                self.dirty = true;
            }
        }
        if let Some(loc) = query_wm_locale() {
            if loc.active != vexel_i18n::current_locale() {
                vexel_i18n::set_locale(&loc.active);
                self.window.set_title(vexel_i18n::t("disk.window_title"));
                // The drives in the sidebar have translated names.
                self.worker.send(WorkerCmd::ListVolumes);
                self.dirty = true;
            }
        }
    }

    fn can_draw_now(&self) -> bool {
        match self.frame_pending_since {
            None => true,
            Some(since) => since.elapsed() >= Duration::from_millis(33),
        }
    }

    fn render(&mut self, qh: &QueueHandle<Self>) {
        let (pw, ph) = self.scale.buffer_size(self.width, self.height);
        let scale = self.scale.factor() as f32;

        let stride = (pw * 4) as i32;
        let Ok((buffer, shm_slice)) =
            self.pool
                .create_buffer(pw as i32, ph as i32, stride, wl_shm::Format::Argb8888)
        else {
            return;
        };

        let need_new = self
            .canvas
            .as_ref()
            .map(|c| c.width() != pw || c.height() != ph)
            .unwrap_or(true);
        if need_new {
            self.canvas = Canvas::new(pw, ph);
        }
        let Some(ref mut canvas) = self.canvas else {
            return;
        };

        let modal_strings = self.pending_confirm.as_ref().map(|p| match p {
            PendingConfirm::Remove {
                path,
                size,
                permanent,
            } => {
                let (title, message, action) = if *permanent {
                    (
                        "disk.modal.delete_title",
                        "disk.modal.delete_msg",
                        "disk.action.delete",
                    )
                } else {
                    (
                        "disk.modal.trash_title",
                        "disk.modal.trash_msg",
                        "disk.action.trash",
                    )
                };
                (
                    vexel_i18n::t(title),
                    vexel_i18n::tf(
                        message,
                        &[("path", &path_label(path)), ("size", &format_bytes(*size))],
                    ),
                    vexel_i18n::t(action),
                    vexel_i18n::t("common.cancel"),
                    p.is_destructive(),
                )
            }
            PendingConfirm::RunCleanup { kind, size } => (
                vexel_i18n::t(kind.title_key()),
                vexel_i18n::tf(
                    "disk.modal.clean_msg",
                    &[
                        ("name", &vexel_i18n::t(kind.title_key())),
                        ("size", &format_bytes(*size)),
                    ],
                ),
                vexel_i18n::t("disk.clean.btn_clean"),
                vexel_i18n::t("common.cancel"),
                p.is_destructive(),
            ),
            PendingConfirm::DeleteSnapshot { id, date } => (
                vexel_i18n::t("disk.snap.delete_title"),
                vexel_i18n::tf(
                    "disk.snap.delete_msg",
                    &[("id", &id.to_string()), ("date", date)],
                ),
                vexel_i18n::t("disk.snap.btn_delete"),
                vexel_i18n::t("common.cancel"),
                p.is_destructive(),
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

        let scanning = self.scanning.as_ref().map(|p| ScanProgressView {
            bytes: p.bytes,
            files: p.files,
            dirs: p.dirs,
            elapsed_secs: p.started.elapsed().as_secs_f32(),
        });
        let (cleanup_busy, cleanup_elapsed_secs) = match &self.cleanup_busy {
            Some((lbl, st)) => (Some(lbl.as_str()), st.elapsed().as_secs_f32()),
            None => (None, 0.0),
        };

        // Looked up each time: the ids change with every scan.
        let removing: Vec<usize> = match &self.tree {
            Some(tree) => (self.removing.iter())
                .filter_map(|path| tree.find_path(path))
                .collect(),
            None => Vec::new(),
        };
        let removing_label = self.removing.first().map(|path| {
            let name = path.file_name().unwrap_or(path.as_os_str());
            vexel_i18n::tf("disk.status.removing", &[("name", &name.to_string_lossy())])
        });

        let view = RenderView {
            theme: &self.theme,
            tab: self.tab,
            viz_mode: self.viz_mode,
            volumes: &self.volumes,
            home_path: self.home_path.as_ref(),
            active_scan_root: &self.active_scan_root,
            tree: self.tree.as_ref(),
            current_node: self.current_node,
            selected_node: self.selected_node,
            hovered_node: self.hovered_node,
            scroll_row: self.scroll_row,
            card_scroll: match self.tab {
                DiskTab::Snapshots => self.snapshot_scroll,
                _ => self.cleanup_scroll,
            },
            hovered: self.hovered.as_ref(),
            focused: self.button_focus.target(),
            scanning,
            cleanup_entries: &self.cleanup_entries,
            cleanup_busy,
            cleanup_elapsed_secs,
            removing: &removing,
            removing_label: removing_label.as_deref(),
            removing_elapsed_secs: self.removing_since.elapsed().as_secs_f32(),
            snapshots: &self.snapshots,
            snapshots_loaded: self.snapshots_loaded,
            status_msg: &self.status_msg,
            status_is_err: self.status_is_err,
            list_sb_hovered: self.list_sb_hovered,
            list_sb_dragging: self.list_sb_drag_offset.is_some(),
            modal,
        };

        self.renderer
            .render(canvas, &mut self.text_engine, &view, scale);
        canvas.write_wl_shm_argb8888(shm_slice);

        let surf = self.window.wl_surface();
        self.scale.apply(surf, self.width, self.height);
        surf.attach(Some(buffer.wl_buffer()), 0, 0);
        let rect = self.renderer.footer_rect;
        let footer_only = self.footer_tick && !self.dirty && rect == self.last_footer_rect;
        match rect.filter(|_| footer_only) {
            Some((x, y, w, h)) => surf.damage_buffer(x, y, w, h),
            None => surf.damage_buffer(0, 0, pw as i32, ph as i32),
        }
        self.last_footer_rect = rect;
        surf.frame(qh, surf.clone());
        surf.commit();
        self.dirty = false;
        self.footer_tick = false;
        self.frame_pending_since = Some(Instant::now());
    }

    /// Opens the confirmation dialog for `action`.
    fn ask(&mut self, action: PendingConfirm) {
        self.modal_focus = ModalFocus::initial(action.is_destructive());
        self.pending_confirm = Some(action);
        self.hovered = None;
        self.dirty = true;
    }

    fn handle_key_action(&mut self, keysym: Keysym) {
        if self.pending_confirm.is_some() {
            match self.modal_focus.handle_keysym(keysym.raw()) {
                ModalKey::Confirm => self.execute_confirmed(),
                ModalKey::Cancel => {
                    self.pending_confirm = None;
                    self.dirty = true;
                }
                ModalKey::Moved => self.dirty = true,
                ModalKey::Ignored => {}
            }
            return;
        }

        match keysym {
            Keysym::q | Keysym::Q if self.modifiers.ctrl => self.exit = true,
            Keysym::Escape => {
                if self.tab == DiskTab::Analyze {
                    self.navigate_up();
                }
                self.button_focus.clear();
                self.dirty = true;
            }
            Keysym::Tab | Keysym::ISO_Left_Tab if self.tab == DiskTab::Cleanup => {
                self.move_button_focus(self.modifiers.shift || keysym == Keysym::ISO_Left_Tab);
            }
            Keysym::Return | Keysym::KP_Enter | Keysym::space if self.tab == DiskTab::Cleanup => {
                self.press_focused_button();
            }
            Keysym::_1 => self.handle_click(DiskHit::SelectTab(DiskTab::Analyze)),
            Keysym::_2 => self.handle_click(DiskHit::SelectTab(DiskTab::Cleanup)),
            Keysym::_3 => self.handle_click(DiskHit::SelectTab(DiskTab::Snapshots)),
            Keysym::v | Keysym::V => {
                self.viz_mode = match self.viz_mode {
                    VizMode::Treemap => VizMode::Sunburst,
                    VizMode::Sunburst => VizMode::Treemap,
                };
                self.dirty = true;
            }
            Keysym::r | Keysym::R | Keysym::F5 => {
                // Like the buttons, which are off while something is running.
                if self.tab == DiskTab::Analyze || self.cleanup_busy.is_none() {
                    self.handle_click(refresh_hit(self.tab));
                }
            }
            Keysym::BackSpace => {
                if self.tab == DiskTab::Analyze {
                    self.navigate_up();
                }
            }
            Keysym::Return | Keysym::KP_Enter => {
                if self.tab == DiskTab::Analyze {
                    if let Some(nid) = self.selected_node {
                        self.navigate_to_node(nid);
                    }
                }
            }
            Keysym::Up => self.move_in_list(-1),
            Keysym::Down => self.move_in_list(1),
            Keysym::Page_Up => self.move_in_list(-(self.renderer.page_rows.max(1) as isize)),
            Keysym::Page_Down => self.move_in_list(self.renderer.page_rows.max(1) as isize),
            Keysym::Home => self.move_in_list(isize::MIN),
            Keysym::End => self.move_in_list(isize::MAX),
            Keysym::Delete if self.tab == DiskTab::Analyze => {
                self.request_remove_selected(self.modifiers.shift);
            }
            _ => {}
        }
    }
}

impl CompositorHandler for DiskApp {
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
        output: &wl_output::WlOutput,
    ) {
        if let Some(info) = self.output_state.info(output) {
            if self.scale.set_integer_scale(info.scale_factor) {
                self.dirty = true;
            }
        }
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

impl OutputHandler for DiskApp {
    fn output_state(&mut self) -> &mut OutputState {
        &mut self.output_state
    }
    fn new_output(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_output::WlOutput) {}
    fn update_output(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_output::WlOutput) {}
    fn output_destroyed(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_output::WlOutput) {}
}

impl WindowHandler for DiskApp {
    fn request_close(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &Window) {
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
            self.width = w.get().max(680);
        }
        if let Some(h) = nh {
            self.height = h.get().max(460);
        }
        self.configured = true;
        self.dirty = true;
    }
}

impl SeatHandler for DiskApp {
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
        if capability == Capability::Pointer && self.pointer.is_none() {
            self.pointer = self.seat_state.get_pointer(qh, &seat).ok();
        }
        if capability == Capability::Keyboard && self.keyboard.is_none() {
            self.keyboard = self.seat_state.get_keyboard(qh, &seat, None).ok();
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

    fn remove_seat(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_seat::WlSeat) {}
}

impl KeyboardHandler for DiskApp {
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
        let in_dialog = self.pending_confirm.is_some();
        self.handle_key_action(event.keysym);
        // Never repeated: holding Enter or Space must not answer a dialog, and what answered one
        // must not go on in the window behind it.
        if !in_dialog
            && !matches!(
                event.keysym,
                Keysym::Return | Keysym::KP_Enter | Keysym::space | Keysym::Escape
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
        self.key_repeater.on_release_if(|k| k.0 == event.raw_code);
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

impl PointerHandler for DiskApp {
    fn pointer_frame(
        &mut self,
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
        _pointer: &wl_pointer::WlPointer,
        events: &[PointerEvent],
    ) {
        for ev in events {
            match ev.kind {
                PointerEventKind::Enter { .. } | PointerEventKind::Motion { .. } => {
                    self.pointer_pos = ev.position;
                    let s = self.renderer.render_scale;
                    let px = ev.position.0 as f32 * s;
                    let py = ev.position.1 as f32 * s;

                    if let Some(grab_off) = self.list_sb_drag_offset {
                        if let Some(sb) = self.renderer.list_scrollbar {
                            self.scroll_to(sb.offset_for_pointer(py, grab_off));
                        }
                        continue;
                    }

                    let sb_hov = self
                        .renderer
                        .list_scrollbar
                        .map(|sb| sb.hit_test(px, py, 4.0 * s) != ScrollbarHit::None)
                        .unwrap_or(false);
                    if sb_hov != self.list_sb_hovered {
                        self.list_sb_hovered = sb_hov;
                        self.dirty = true;
                    }

                    let next_hit = self.renderer.hit_test(ev.position.0, ev.position.1);
                    let next_hov_node = match &next_hit {
                        Some(DiskHit::VizNode(id)) | Some(DiskHit::TableRow(id)) => Some(*id),
                        _ => None,
                    };
                    if next_hit != self.hovered || next_hov_node != self.hovered_node {
                        self.hovered = next_hit;
                        self.hovered_node = next_hov_node;
                        self.dirty = true;
                    }
                }
                PointerEventKind::Leave { .. } => {
                    if self.hovered.is_some() || self.hovered_node.is_some() || self.list_sb_hovered
                    {
                        self.hovered = None;
                        self.hovered_node = None;
                        self.list_sb_hovered = false;
                        self.dirty = true;
                    }
                }
                PointerEventKind::Press {
                    button: BTN_LEFT, ..
                } => {
                    let s = self.renderer.render_scale;
                    let px = ev.position.0 as f32 * s;
                    let py = ev.position.1 as f32 * s;
                    if let Some(sb) = self.renderer.list_scrollbar {
                        match sb.hit_test(px, py, 4.0 * s) {
                            ScrollbarHit::Thumb => {
                                self.list_sb_drag_offset = Some(py - sb.thumb.y);
                                self.dirty = true;
                                continue;
                            }
                            ScrollbarHit::TrackAbove => {
                                self.scroll_by(-(self.renderer.page_rows.max(1) as isize));
                                continue;
                            }
                            ScrollbarHit::TrackBelow => {
                                self.scroll_by(self.renderer.page_rows.max(1) as isize);
                                continue;
                            }
                            ScrollbarHit::None => {}
                        }
                    }

                    if let Some(hit) = self.renderer.hit_test(ev.position.0, ev.position.1) {
                        let busy = self.cleanup_busy.is_some();
                        self.button_focus
                            .clicked(&cleanup_buttons(&self.cleanup_entries, busy), &hit);
                        self.handle_click(hit);
                    }
                }
                PointerEventKind::Release {
                    button: BTN_LEFT, ..
                } => {
                    if self.list_sb_drag_offset.take().is_some() {
                        self.dirty = true;
                    }
                }
                PointerEventKind::Axis {
                    vertical, source, ..
                } => {
                    if self.pending_confirm.is_some()
                        || !self
                            .renderer
                            .is_over_table(self.pointer_pos.0, self.pointer_pos.1)
                    {
                        self.scroll.reset();
                        continue;
                    }
                    let axis =
                        AxisInput::new(vertical.absolute, vertical.discrete, vertical.stop, source);
                    let row_px = self.renderer.row_step / self.renderer.render_scale;
                    let rows = self.scroll.rows(axis, row_px as f64, 3.0);
                    self.scroll_by(rows as isize);
                }
                _ => {}
            }
        }
    }
}

impl ShmHandler for DiskApp {
    fn shm_state(&mut self) -> &mut Shm {
        &mut self.shm
    }
}

delegate_compositor!(DiskApp);
vexel_ui::delegate_fractional_scale!(DiskApp);

impl vexel_ui::FractionalScaleHandler for DiskApp {
    fn fractional_scale_changed(&mut self, _surface: &wl_surface::WlSurface, _factor: f64) {
        self.dirty = true;
    }
}
delegate_output!(DiskApp);
delegate_shm!(DiskApp);
delegate_seat!(DiskApp);
delegate_keyboard!(DiskApp);
delegate_pointer!(DiskApp);
delegate_xdg_shell!(DiskApp);
delegate_xdg_window!(DiskApp);
delegate_registry!(DiskApp);

impl ProvidesRegistryState for DiskApp {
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
    if let Some(loc) = query_wm_locale() {
        vexel_i18n::set_locale(&loc.active);
    }

    let home_path = std::env::var("HOME")
        .ok()
        .filter(|h| !h.trim().is_empty())
        .map(PathBuf::from);
    let initial_path = std::env::args()
        .nth(1)
        .map(PathBuf::from)
        .filter(|p| p.is_dir())
        .or_else(|| home_path.clone())
        .unwrap_or_else(|| PathBuf::from("/"));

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
    let pool = SlotPool::new(1120 * 740 * 4 * 4, &shm).expect("failed to create shm pool");

    let surface = compositor_state.create_surface(&qh);
    let scale = vexel_ui::FractionalScaling::bind(&globals, &qh).surface(&surface, &qh);
    let window = xdg_shell.create_window(surface, WindowDecorations::RequestServer, &qh);
    window.set_title(vexel_i18n::t("disk.window_title"));
    window.set_app_id("vexel-disk");
    window.set_min_size(Some((720, 480)));
    window.commit();

    let theme = query_wm_theme().unwrap_or_else(|| {
        Theme::from_toml_str(FALLBACK_THEME_TOML).expect("valid embedded theme")
    });

    let worker = DiskWorker::spawn(initial_path.clone());

    let mut app = DiskApp {
        registry_state: RegistryState::new(&globals),
        compositor_state,
        output_state: OutputState::new(&globals, &qh),
        seat_state: SeatState::new(&globals, &qh),
        shm,
        xdg_shell,

        window,
        pool,
        width: 1060,
        height: 680,
        scale,
        configured: false,
        dirty: true,
        exit: false,

        theme,
        tab: DiskTab::Analyze,
        viz_mode: VizMode::Treemap,
        home_path,
        volumes: Vec::new(),
        active_scan_root: initial_path.clone(),
        tree: None,
        current_node: 0,
        selected_node: None,
        hovered_node: None,
        scroll_row: 0,
        cleanup_scroll: 0,
        snapshot_scroll: 0,
        scroll: ScrollAccumulator::default(),
        hovered: None,
        button_focus: ButtonFocus::default(),
        last_click: None,

        list_sb_hovered: false,
        list_sb_drag_offset: None,

        worker,
        scanning: Some(ScanProgress {
            path: initial_path,
            bytes: 0,
            files: 0,
            dirs: 0,
            started: Instant::now(),
        }),
        removed_while_scanning: Vec::new(),
        removing: Vec::new(),
        removing_since: Instant::now(),
        cleanup_entries: Vec::new(),
        cleanup_loaded: false,
        cleanup_busy: None,
        snapshots: Vec::new(),
        snapshots_loaded: false,
        last_spinner_tick: Instant::now(),
        footer_tick: false,
        last_footer_rect: None,

        status_msg: String::new(),
        status_is_err: false,
        status_until: None,
        pending_confirm: None,
        modal_focus: ModalFocus::Cancel,
        appearance: vexel_ui::AppearanceWatcher::new(),
        frame_pending_since: None,

        text_engine: TextEngine::new(),
        renderer: DiskRenderer::new(),
        canvas: None,

        pointer: None,
        keyboard: None,
        modifiers: Modifiers::default(),
        pointer_pos: (0.0, 0.0),
        key_repeater: KeyRepeater::desktop_default(),
    };

    info!("vexel-disk started");

    while !app.exit {
        if let Err(e) = event_queue.dispatch_pending(&mut app) {
            error!("Wayland dispatch error: {e}");
            break;
        }
        if app.exit {
            break;
        }

        if let Some((_, sym, _)) = app.key_repeater.poll() {
            app.handle_key_action(sym);
        }

        app.poll_worker();

        // Spinner + scan counters: ~8 fps, footer damage only, and only once the previous
        // frame was shown (no frame callback = hidden window = no animation).
        let busy = app.scanning.is_some() || app.cleanup_busy.is_some() || !app.removing.is_empty();
        if busy
            && app.frame_pending_since.is_none()
            && app.last_spinner_tick.elapsed() >= SPINNER_FRAME
        {
            app.last_spinner_tick = Instant::now();
            app.footer_tick = true;
        }

        if let Some(until) = app.status_until {
            if Instant::now() >= until {
                app.status_until = None;
                app.status_msg.clear();
                app.dirty = true;
            }
        }

        app.poll_theme();

        if (app.dirty || app.footer_tick) && app.configured && app.can_draw_now() {
            app.render(&qh);
        }

        let _ = conn.flush();
        if app.exit {
            break;
        }

        // Sleep until the next real deadline; Wayland, worker and appearance fds wake us.
        let now = Instant::now();
        let mut deadlines: Vec<Instant> = Vec::with_capacity(3);
        if let Some(since) = app.frame_pending_since.filter(|_| app.dirty) {
            // Fallback re-render when the frame callback does not come back.
            deadlines.push(since + Duration::from_millis(33));
        }
        if busy && app.frame_pending_since.is_none() {
            deadlines.push(app.last_spinner_tick + SPINNER_FRAME);
        }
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
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn f5_refreshes_the_open_tab() {
        assert_eq!(refresh_hit(DiskTab::Analyze), DiskHit::Rescan);
        assert_eq!(refresh_hit(DiskTab::Cleanup), DiskHit::RefreshCleanup);
        assert_eq!(refresh_hit(DiskTab::Snapshots), DiskHit::RefreshSnapshots);
    }

    #[test]
    fn tab_reaches_every_cleanup_that_has_something_to_do() {
        let entry = |kind, size_bytes, available| CleanupEntry {
            kind,
            size_bytes,
            detail: String::new(),
            available,
        };
        let entries = [
            entry(CleanupKind::Trash, 5, true),
            entry(CleanupKind::UserCache, 0, true),
            entry(CleanupKind::NixStore, 7, true),
        ];
        assert_eq!(
            cleanup_buttons(&entries, false),
            [
                DiskHit::RefreshCleanup,
                DiskHit::RunCleanup(CleanupKind::Trash),
                DiskHit::RunCleanup(CleanupKind::NixStore),
            ]
        );
        assert!(cleanup_buttons(&entries, true).is_empty());
        // The dialog for what cannot be undone starts on Cancel.
        for kind in [CleanupKind::Trash, CleanupKind::UserCache] {
            assert!(PendingConfirm::RunCleanup { kind, size: 5 }.is_destructive());
        }
    }

    #[test]
    fn the_card_with_the_keyboard_comes_into_view() {
        assert_eq!(scroll_to_show(1, 0, 3), 0);
        assert_eq!(scroll_to_show(3, 0, 3), 1);
        assert_eq!(scroll_to_show(0, 2, 3), 0);
        assert_eq!(scroll_to_show(2, 2, 0), 2);
    }

    #[test]
    fn dialogs_name_the_whole_path() {
        let path = Path::new("/home/u/Alt/Dokumente/Brief.odt");
        assert_eq!(path_label(path), "/home/u/Alt/Dokumente/Brief.odt");
        let deep = PathBuf::from("/home/u").join("ü".repeat(300)).join("x.txt");
        let label = path_label(&deep);
        assert!(label.chars().count() <= 241);
        assert!(label.starts_with("/home/u/") && label.ends_with("/x.txt"));
        for loc in ["de", "en"] {
            vexel_i18n::set_locale(loc);
            for key in ["disk.modal.trash_msg", "disk.modal.delete_msg"] {
                let msg = vexel_i18n::tf(key, &[("path", "/a/b"), ("size", "1 B")]);
                assert!(msg.contains("/a/b") && msg.contains("1 B"), "{msg}");
            }
        }
    }
}
