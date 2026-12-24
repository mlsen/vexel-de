mod compose;
mod damage;
mod grid;
mod palette;
mod pty;
mod renderer;
mod settings;
mod split;

use std::io::{BufRead, BufReader, ErrorKind, Read, Write};
use std::os::fd::AsRawFd;
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::time::{Duration, Instant, SystemTime};

use clap::Parser;
use smithay_client_toolkit::{
    compositor::{CompositorHandler, CompositorState},
    data_device_manager::{
        data_device::{DataDevice, DataDeviceHandler},
        data_offer::DataOfferHandler,
        data_source::{CopyPasteSource, DataSourceHandler},
        DataDeviceManagerState, WritePipe,
    },
    delegate_compositor, delegate_data_device, delegate_keyboard, delegate_output,
    delegate_pointer, delegate_registry, delegate_seat, delegate_shm, delegate_xdg_shell,
    delegate_xdg_window,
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
    shm::{
        slot::{Buffer, SlotPool},
        Shm, ShmHandler,
    },
};
use tracing::{error, info, warn};
use tracing_subscriber::EnvFilter;
use vexel_protocol::ipc::default_socket_path;
use vexel_protocol::{
    app_config_display_path, CursorStyle, FontConfig, IpcMethod, IpcRequest, IpcResponse,
    PaneFocusKeys, PaneResizeKeys, TermAppConfig, TerminalConfig, Theme, VexelConfig,
};
use vexel_ui::{
    query_wm_locale, ui_layout_scale, AxisInput, Canvas, KeyRepeater, ModalFocus, ModalKey,
    ScrollAccumulator, ScrollbarHit, SettingRow, SettingsModalHit, SettingsModalState, TextEngine,
    TextInput, TextInputEvent,
};
use wayland_client::{
    globals::registry_queue_init,
    protocol::{
        wl_data_device_manager::DndAction, wl_data_source, wl_keyboard, wl_output, wl_pointer,
        wl_seat, wl_shm, wl_surface,
    },
    Connection, QueueHandle,
};

use crate::damage::{FrameDamage, StaleRegion};
use crate::grid::{GridPos, SearchMatch, TerminalGrid};
use crate::palette::TerminalPalette;
use crate::pty::Pty;
use crate::renderer::{
    SearchOverlay, TabBarHit, TabLabel, TermContextMenu, TermMenuAction, TermRenderer,
};
use crate::settings::SettingsFile;
use crate::split::{
    find_neighbor, FocusDirection, PaneId, RemoveOutcome, SplitAxis, SplitId, SplitNode,
};

/// A paste gives up when the program that owns the clipboard sends nothing for this long …
const CLIPBOARD_STALL: Duration = Duration::from_secs(1);
/// … or is not done after this long. The window stands still meanwhile, so that keys typed
/// after the paste also arrive after it.
const CLIPBOARD_TOTAL: Duration = Duration::from_secs(5);
/// Longest text that can be pasted.
const MAX_PASTE_BYTES: usize = 32 * 1024 * 1024;

const BTN_LEFT: u32 = 0x110;
const BTN_RIGHT: u32 = 0x111;
const BTN_MIDDLE: u32 = 0x112;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CloseTarget {
    /// A pane, by id: the confirmation may be answered after panes or tabs have come and gone.
    Pane(PaneId),
    /// A tab, by [`TabSession::id`].
    Tab(PaneId),
    Window,
}

#[derive(Debug, Parser)]
#[command(
    name = "vexel-term",
    about = "VEXEL DE Native High-Performance Wayland Terminal"
)]
struct Cli {
    /// Initial font size in points (overrides vexel.kdl terminal.font-size)
    #[arg(long)]
    font_size: Option<f32>,

    /// Terminal appearance profile to activate (e.g. Default, Compact, Presentation)
    #[arg(long)]
    profile: Option<String>,

    /// Working directory for the shell
    #[arg(long)]
    cwd: Option<String>,

    /// Command to run instead of $SHELL, with its arguments: `-e htop -d 5`. This is how the
    /// launcher starts `Terminal=true` apps, and what other terminals accept as well.
    #[arg(
        short = 'e',
        long = "execute",
        value_name = "COMMAND",
        num_args = 1..,
        allow_hyphen_values = true
    )]
    execute: Vec<String>,

    /// Optional command to execute instead of $SHELL
    #[arg(trailing_var_arg = true, conflicts_with = "execute")]
    command: Vec<String>,
}

impl Cli {
    /// The command to start in the first tab; empty for the shell.
    fn start_command(&self) -> &[String] {
        if self.execute.is_empty() {
            &self.command
        } else {
            &self.execute
        }
    }
}

struct PaneSession {
    id: PaneId,
    pty: Pty,
    parser: grid::TermParser,
    grid: TerminalGrid,
    /// Value of `grid.bell_count` that has been dealt with.
    bells_seen: u64,
}

impl PaneSession {
    fn spawn(
        id: PaneId,
        cols: usize,
        rows: usize,
        command: Option<&[String]>,
        cwd: Option<&str>,
        own_scheme: Option<&str>,
    ) -> std::io::Result<Self> {
        let pty = Pty::spawn(cols as u16, rows as u16, command, cwd, own_scheme)?;
        Ok(Self {
            id,
            pty,
            parser: grid::new_parser(),
            grid: TerminalGrid::new(cols, rows),
            bells_seen: 0,
        })
    }

    fn drain_pty(&mut self) -> (bool, bool) {
        let mut buf = [0u8; 16384];
        let mut got_data = false;
        let mut eof = false;

        for _ in 0..32 {
            match self.pty.read_nonblocking(&mut buf) {
                Ok(0) => {
                    eof = true;
                    break;
                }
                Ok(n) => {
                    self.parser.advance(&mut self.grid, &buf[..n]);
                    self.grid.touch();
                    got_data = true;
                }
                Err(e) if e.kind() == ErrorKind::WouldBlock => break,
                Err(e) if e.kind() == ErrorKind::Interrupted => continue,
                Err(_) => {
                    eof = true;
                    break;
                }
            }
        }

        // Flush any DSR / DA responses generated by the terminal parser back to the PTY
        if !self.grid.outgoing_responses.is_empty() {
            let responses = std::mem::take(&mut self.grid.outgoing_responses);
            for resp in responses {
                self.write_pty(&resp);
            }
        }
        // What a paste left over, now that the program may have read on.
        let _ = self.pty.flush_unsent();

        if self.pty.try_wait_exited() {
            eof = true;
        }

        (got_data, eof)
    }

    fn send_bytes(&mut self, bytes: &[u8]) {
        if bytes.is_empty() {
            return;
        }
        self.grid.scroll_offset = 0;
        self.write_pty(bytes);
    }

    /// Input for the program that does not move the view (reports, answers to queries).
    fn write_pty(&mut self, bytes: &[u8]) {
        if let Err(err) = self.pty.write(bytes) {
            warn!(error = %err, len = bytes.len(), "input dropped");
        }
    }

    /// Did the bell ring since the last call?
    fn take_bell(&mut self) -> bool {
        std::mem::replace(&mut self.bells_seen, self.grid.bell_count) != self.grid.bell_count
    }

    /// Tells the program that the keyboard is with it now, or no longer, if it asked to know
    /// (`CSI ? 1004 h`): vim then reads files again that changed meanwhile.
    fn report_focus(&mut self, gained: bool) {
        if self.grid.focus_reporting {
            self.write_pty(if gained { b"\x1b[I" } else { b"\x1b[O" });
        }
    }

    fn resize(&mut self, cols: usize, rows: usize) {
        if cols != self.grid.cols || rows != self.grid.rows {
            self.grid.resize(cols, rows);
            self.pty.resize(cols as u16, rows as u16);
        }
    }
}

struct TabSession {
    /// Stable identity of the tab (the id of its first pane); tab indices shift when
    /// another tab closes.
    id: PaneId,
    tree: SplitNode,
    panes: Vec<PaneSession>,
    active_pane: PaneId,
    /// The bell rang while the user was looking elsewhere.
    bell: bool,
}

impl TabSession {
    fn spawn(
        pane_id: PaneId,
        cols: usize,
        rows: usize,
        command: Option<&[String]>,
        cwd: Option<&str>,
        own_scheme: Option<&str>,
    ) -> std::io::Result<Self> {
        let pane = PaneSession::spawn(pane_id, cols, rows, command, cwd, own_scheme)?;
        Ok(Self {
            id: pane_id,
            tree: SplitNode::leaf(pane_id),
            panes: vec![pane],
            active_pane: pane_id,
            bell: false,
        })
    }

    fn pane(&self, id: PaneId) -> Option<&PaneSession> {
        self.panes.iter().find(|p| p.id == id)
    }

    fn pane_mut(&mut self, id: PaneId) -> Option<&mut PaneSession> {
        self.panes.iter_mut().find(|p| p.id == id)
    }

    fn active_pane(&self) -> Option<&PaneSession> {
        self.pane(self.active_pane).or_else(|| self.panes.first())
    }

    fn active_pane_mut(&mut self) -> Option<&mut PaneSession> {
        let id = self.active_pane;
        if let Some(pos) = self.panes.iter().position(|p| p.id == id) {
            return self.panes.get_mut(pos);
        }
        self.panes.first_mut()
    }

    /// Remove a pane from both the split tree and the pane list.
    /// Returns `true` if the tab still has remaining panes, `false` if empty.
    fn remove_pane(&mut self, target_id: PaneId) -> bool {
        self.panes.retain(|p| p.id != target_id);
        match self.tree.remove_leaf(target_id) {
            RemoveOutcome::RemovedLast => false,
            RemoveOutcome::Removed { fallback_focus } => {
                if self.active_pane == target_id || self.pane(self.active_pane).is_none() {
                    self.active_pane = fallback_focus;
                }
                !self.panes.is_empty()
            }
            RemoveOutcome::NotFound => {
                if self.pane(self.active_pane).is_none() {
                    if let Some(first) = self.panes.first() {
                        self.active_pane = first.id;
                    }
                }
                !self.panes.is_empty()
            }
        }
    }
}

/// Updates the bell marks of all tabs. `watched` is the tab the user has in front of them:
/// what happens there needs no mark. Returns whether a mark changed.
fn update_bells(tabs: &mut [TabSession], watched: Option<usize>) -> bool {
    let mut changed = false;
    for (idx, tab) in tabs.iter_mut().enumerate() {
        let mut rang = false;
        for pane in &mut tab.panes {
            rang |= pane.take_bell();
        }
        let bell = (tab.bell || rang) && watched != Some(idx);
        changed |= bell != tab.bell;
        tab.bell = bell;
    }
    changed
}

/// Tells the programs concerned when the keyboard goes from pane `had` to pane `has`.
fn report_focus_change(tabs: &mut [TabSession], had: Option<PaneId>, has: Option<PaneId>) {
    if had == has {
        return;
    }
    for (id, gained) in [(had, false), (has, true)] {
        if let Some(pane) = id.and_then(|id| tabs.iter_mut().find_map(|t| t.pane_mut(id))) {
            pane.report_focus(gained);
        }
    }
}

/// A `wl_shm` buffer kept across frames, so a frame only rewrites what changed in it.
struct ShmBuffer {
    buffer: Buffer,
    /// Canvas regions this buffer hasn't received yet.
    stale: StaleRegion,
}

/// Buffers rotate while the compositor still holds the last one; more than this means it
/// isn't releasing them and we just allocate a fresh one per frame.
const MAX_SHM_BUFFERS: usize = 3;

/// Without a frame callback (the compositor is not showing the window: minimised, other
/// desktop) a dirty terminal still draws, first after this long …
const FRAME_FALLBACK_MIN: Duration = Duration::from_millis(33);
/// … then ever more rarely, down to once per this interval. A build scrolling by in a
/// hidden terminal must not be rendered 30 times a second for nobody.
const FRAME_FALLBACK_MAX: Duration = Duration::from_millis(1000);
/// A frame callback answered within this time means the window is on screen.
const FRAME_PROMPT: Duration = Duration::from_millis(250);

/// The text the search ran over, to notice when its matches are out of date.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct SearchSeen {
    pane: PaneId,
    /// [`TerminalGrid::revision`].
    revision: u64,
    /// The active match: its [`TerminalGrid::stable_line`] and column.
    active: Option<(usize, usize)>,
}

/// Searches `pane` again if `seen` was something else, and finds the active match again among
/// the new ones. Returns `None` if everything is still up to date.
fn refreshed_search(
    pane: PaneId,
    grid: &TerminalGrid,
    query: &str,
    seen: Option<SearchSeen>,
) -> Option<(Vec<SearchMatch>, usize)> {
    if seen.is_some_and(|s| s.pane == pane && s.revision == grid.revision()) {
        return None;
    }
    let matches = grid.search(query);
    let last = matches.len().saturating_sub(1);
    let idx = match seen.filter(|s| s.pane == pane).and_then(|s| s.active) {
        // The same match, or the next one if it is gone.
        Some(active) => matches
            .partition_point(|m| (grid.stable_line(m.abs_line), m.col_start) < active)
            .min(last),
        // Another pane: the newest one, like a search begins.
        None => last,
    };
    Some((matches, idx))
}

struct TermApp {
    registry_state: RegistryState,
    #[allow(dead_code)]
    compositor_state: CompositorState,
    output_state: OutputState,
    seat_state: SeatState,
    shm: Shm,
    #[allow(dead_code)]
    xdg_shell: XdgShell,
    data_device_manager: DataDeviceManagerState,

    window: Window,
    pool: SlotPool,
    shm_buffers: Vec<ShmBuffer>,
    shm_buffers_key: Option<(u32, u32, wl_shm::Format)>,
    width: u32,
    height: u32,
    scale: vexel_ui::SurfaceScale,
    configured: bool,
    focused: bool,
    /// The pane that was last known to have the keyboard, see [`report_focus_change`].
    focused_pane: Option<PaneId>,
    dirty: bool,
    exit: bool,

    theme: Theme,
    fonts_cfg: FontConfig,
    base_term_cfg: TerminalConfig,
    app_cfg: TermAppConfig,
    settings_file: SettingsFile,
    term_cfg: TerminalConfig,
    config_mtime: Option<SystemTime>,
    palette: TerminalPalette,
    font_pt: f32,
    font_pt_manual: bool,
    cwd: Option<String>,
    tabs: Vec<TabSession>,
    active_tab: usize,
    next_pane_id: PaneId,
    next_split_id: SplitId,

    search_open: bool,
    search_input: TextInput,
    search_matches: Vec<SearchMatch>,
    search_idx: usize,
    /// What `search_matches` were found in.
    search_seen: Option<SearchSeen>,
    context_menu: Option<TermContextMenu>,
    pending_close: Option<CloseTarget>,
    /// The button Enter presses in the question about `pending_close`.
    close_focus: ModalFocus,
    settings_modal: SettingsModalState,
    mono_fonts: Option<Vec<String>>,
    dragging_scrollbar: Option<(PaneId, f32)>,

    text_engine: TextEngine,
    renderer: TermRenderer,
    canvas: Option<Canvas>,
    last_title: String,
    /// inotify watch on the WM appearance stamp (replaces 2-4 s GetTheme/GetLocale IPC polls).
    appearance: vexel_ui::AppearanceWatcher,
    /// Time of the last commit while its frame callback is still outstanding.
    frame_pending_since: Option<Instant>,
    /// When the outstanding frame callback was requested (at most one is pending).
    frame_requested_at: Option<Instant>,
    /// How long to wait for a frame callback before drawing without one.
    frame_fallback: Duration,

    pointer: Option<wl_pointer::WlPointer>,
    keyboard: Option<wl_keyboard::WlKeyboard>,
    data_device: Option<DataDevice>,
    clipboard_source: Option<CopyPasteSource>,
    clipboard_text: String,
    modifiers: Modifiers,
    key_repeater: KeyRepeater<(u32, Keysym, Option<String>)>,
    pointer_pos: (f64, f64),
    /// Touchpad scroll distance not yet turned into whole lines (logical pixels).
    scroll_accum: f64,
    /// The same for the tab bar.
    tab_scroll: ScrollAccumulator,
    /// Pane whose program was sent a left-button press and is still owed the release.
    mouse_report_down: Option<PaneId>,
    /// Last cell reported to a program tracking the pointer (one report per cell).
    mouse_report_cell: Option<(PaneId, GridPos)>,
    selecting: bool,
    dragging_divider: Option<SplitId>,
    last_click: Option<(Instant, GridPos, u8)>,
    last_divider_click: Option<(Instant, SplitId)>,
    last_serial: u32,
}

impl TermApp {
    fn alloc_pane_id(&mut self) -> PaneId {
        let id = self.next_pane_id;
        self.next_pane_id += 1;
        id
    }

    fn alloc_split_id(&mut self) -> SplitId {
        let id = self.next_split_id;
        self.next_split_id += 1;
        id
    }

    fn active_pane_mut(&mut self) -> Option<&mut PaneSession> {
        self.tabs
            .get_mut(self.active_tab)
            .and_then(TabSession::active_pane_mut)
    }

    fn active_pane_ref(&self) -> Option<&PaneSession> {
        self.tabs
            .get(self.active_tab)
            .and_then(TabSession::active_pane)
    }

    /// The buffer size `draw` renders into; pane layout and grid sizes must
    /// be computed from exactly this.
    fn phys_size(&self) -> (u32, u32) {
        self.scale.buffer_size(self.width, self.height)
    }

    fn sync_tab_sizes(&mut self, idx: usize) {
        let Some(tab) = self.tabs.get(idx) else {
            return;
        };
        let buf_scale = self.scale.factor() as f32;
        let (w, h) = self.phys_size();
        self.renderer.ensure_font_metrics(
            &mut self.text_engine,
            &self.theme,
            &self.term_cfg,
            self.font_pt,
            buf_scale,
        );
        let (layouts, _) = TermRenderer::compute_layout_for_tree(&tab.tree, w, h, buf_scale);
        let dims: Vec<(PaneId, usize, usize)> = layouts
            .into_iter()
            .map(|l| {
                let (cols, rows) = self.renderer.compute_grid_dims_for_rect(l.rect, buf_scale);
                (l.pane_id, cols, rows)
            })
            .collect();
        if let Some(tab_mut) = self.tabs.get_mut(idx) {
            for (pane_id, cols, rows) in dims {
                if let Some(pane) = tab_mut.pane_mut(pane_id) {
                    pane.resize(cols, rows);
                }
            }
        }
        self.dirty = true;
    }

    fn sync_all_tab_sizes(&mut self) {
        for idx in 0..self.tabs.len() {
            self.sync_tab_sizes(idx);
        }
        self.dirty = true;
    }

    fn spawn_new_tab(&mut self, command: Option<&[String]>) {
        let buf_scale = self.scale.factor() as f32;
        let (w, h) = self.phys_size();
        self.renderer.ensure_font_metrics(
            &mut self.text_engine,
            &self.theme,
            &self.term_cfg,
            self.font_pt,
            buf_scale,
        );
        let bounds = TermRenderer::content_bounds_phys(w, h, buf_scale);
        let (cols, rows) = self.renderer.compute_grid_dims_for_rect(bounds, buf_scale);
        let cwd = if command.is_none() {
            self.active_pane_ref()
                .and_then(|p| p.pty.cwd())
                .or_else(|| self.cwd.clone())
        } else {
            self.cwd.clone()
        };
        let pane_id = self.alloc_pane_id();
        let own_scheme = own_scheme(&self.term_cfg);
        match TabSession::spawn(pane_id, cols, rows, command, cwd.as_deref(), own_scheme) {
            Ok(mut tab) => {
                for pane in &mut tab.panes {
                    pane.grid.set_max_scrollback(self.app_cfg.scrollback_lines);
                }
                self.tabs.push(tab);
                self.active_tab = self.tabs.len() - 1;
                self.dirty = true;
            }
            Err(err) => error!(error = %err, "failed to spawn terminal PTY tab"),
        }
    }

    fn split_active_pane(&mut self, axis: SplitAxis) {
        let buf_scale = self.scale.factor() as f32;
        let (w, h) = self.phys_size();
        self.renderer.ensure_font_metrics(
            &mut self.text_engine,
            &self.theme,
            &self.term_cfg,
            self.font_pt,
            buf_scale,
        );

        let Some(tab) = self.tabs.get(self.active_tab) else {
            return;
        };
        let target_id = tab.active_pane;
        let (layouts, _) = TermRenderer::compute_layout_for_tree(&tab.tree, w, h, buf_scale);
        let Some(target_rect) = layouts
            .iter()
            .find(|l| l.pane_id == target_id)
            .map(|l| l.rect)
        else {
            return;
        };

        let (min_w, min_h) = self.renderer.min_pane_size_phys(buf_scale);
        let div_px = TermRenderer::divider_px(buf_scale);
        let fits = match axis {
            SplitAxis::SideBySide => target_rect.w >= min_w * 2 + div_px,
            SplitAxis::TopBottom => target_rect.h >= min_h * 2 + div_px,
        };
        if !fits {
            warn!(?axis, "active pane is too small to split further");
            return;
        }

        let mut half_rect = target_rect;
        match axis {
            SplitAxis::SideBySide => half_rect.w = ((target_rect.w - div_px) / 2).max(min_w),
            SplitAxis::TopBottom => half_rect.h = ((target_rect.h - div_px) / 2).max(min_h),
        }
        let (cols, rows) = self
            .renderer
            .compute_grid_dims_for_rect(half_rect, buf_scale);
        let cwd = tab
            .pane(target_id)
            .and_then(|p| p.pty.cwd())
            .or_else(|| self.cwd.clone());

        let new_pane_id = self.alloc_pane_id();
        let split_id = self.alloc_split_id();
        let own_scheme = own_scheme(&self.term_cfg);
        match PaneSession::spawn(new_pane_id, cols, rows, None, cwd.as_deref(), own_scheme) {
            Ok(mut pane) => {
                pane.grid.set_max_scrollback(self.app_cfg.scrollback_lines);
                if let Some(tab_mut) = self.tabs.get_mut(self.active_tab) {
                    if tab_mut
                        .tree
                        .split_leaf(target_id, new_pane_id, split_id, axis)
                    {
                        tab_mut.panes.push(pane);
                        tab_mut.active_pane = new_pane_id;
                    }
                }
                self.sync_tab_sizes(self.active_tab);
            }
            Err(err) => error!(error = %err, "failed to spawn split pane PTY"),
        }
    }

    fn active_tab_pane_count(&self) -> usize {
        self.tabs
            .get(self.active_tab)
            .map(|t| t.panes.len())
            .unwrap_or(0)
    }

    fn focus_pane_direction(&mut self, dir: FocusDirection) {
        let Some(tab) = self.tabs.get(self.active_tab) else {
            return;
        };
        if tab.panes.len() <= 1 {
            return;
        }
        let (w, h) = self.phys_size();
        let (layouts, _) =
            TermRenderer::compute_layout_for_tree(&tab.tree, w, h, self.scale.factor() as f32);
        if let Some(next_id) = find_neighbor(&layouts, tab.active_pane, dir) {
            if let Some(tab_mut) = self.tabs.get_mut(self.active_tab) {
                tab_mut.active_pane = next_id;
                self.dirty = true;
            }
        }
    }

    fn resize_active_pane(&mut self, axis: SplitAxis, delta: f32) {
        let changed = self
            .tabs
            .get_mut(self.active_tab)
            .map(|tab| tab.tree.resize_pane(tab.active_pane, axis, delta))
            .unwrap_or(false);
        if changed {
            self.sync_tab_sizes(self.active_tab);
        }
    }

    /// Closes pane `pane_id` wherever it is now, and its tab with it if it was the last one.
    fn close_pane(&mut self, pane_id: PaneId) {
        let Some(idx) = self.tabs.iter().position(|t| t.pane(pane_id).is_some()) else {
            return;
        };
        if self.tabs[idx].remove_pane(pane_id) {
            self.sync_tab_sizes(idx);
        } else {
            self.close_tab(idx);
        }
    }

    fn ask_close(&mut self, target: CloseTarget) {
        self.pending_close = Some(target);
        self.close_focus = ModalFocus::initial(true);
        self.dirty = true;
    }

    fn request_close_active_pane_or_tab(&mut self) {
        let Some(pane) = self.active_pane_ref() else {
            return;
        };
        let pane_id = pane.id;
        if self.app_cfg.confirm_close_busy && pane.pty.has_foreground_process() {
            self.ask_close(CloseTarget::Pane(pane_id));
        } else {
            self.close_pane(pane_id);
        }
    }

    fn request_close_tab(&mut self, idx: usize) {
        let busy = self.app_cfg.confirm_close_busy
            && self
                .tabs
                .get(idx)
                .is_some_and(|t| t.panes.iter().any(|p| p.pty.has_foreground_process()));
        if busy {
            if let Some(id) = self.tabs.get(idx).map(|t| t.id) {
                self.ask_close(CloseTarget::Tab(id));
            }
        } else {
            self.close_tab(idx);
        }
    }

    fn request_close_window(&mut self) {
        let busy = self.app_cfg.confirm_close_busy
            && self
                .tabs
                .iter()
                .any(|t| t.panes.iter().any(|p| p.pty.has_foreground_process()));
        if busy {
            self.ask_close(CloseTarget::Window);
        } else {
            self.exit = true;
        }
    }

    /// Drops the close confirmation when what it asks about has closed by itself.
    fn drop_stale_pending_close(&mut self) {
        let gone = match self.pending_close {
            Some(CloseTarget::Pane(id)) => !self.tabs.iter().any(|t| t.pane(id).is_some()),
            Some(CloseTarget::Tab(id)) => !self.tabs.iter().any(|t| t.id == id),
            Some(CloseTarget::Window) | None => false,
        };
        if gone {
            self.pending_close = None;
            self.dirty = true;
        }
    }

    fn execute_pending_close(&mut self) {
        let Some(target) = self.pending_close.take() else {
            return;
        };
        // The target may have closed by itself while the question was open; then there
        // is nothing left to close (and certainly not whatever took its place).
        match target {
            CloseTarget::Pane(pane_id) => self.close_pane(pane_id),
            CloseTarget::Tab(tab_id) => {
                if let Some(idx) = self.tabs.iter().position(|t| t.id == tab_id) {
                    self.close_tab(idx);
                }
            }
            CloseTarget::Window => self.exit = true,
        }
        self.dirty = true;
    }

    /// Searches for what the field says now and shows the newest match.
    fn update_search_matches(&mut self) {
        self.search_seen = None;
        self.refresh_search();
        self.show_active_match();
        self.dirty = true;
    }

    /// Brings the matches up to date with the active pane, which may be another one or have
    /// new output since.
    fn refresh_search(&mut self) {
        let Some(pane) = self.active_pane_ref() else {
            return;
        };
        let query = self.search_input.text();
        let Some((matches, idx)) = refreshed_search(pane.id, &pane.grid, query, self.search_seen)
        else {
            return;
        };
        self.search_matches = matches;
        self.search_idx = idx;
        self.note_active_match();
    }

    /// Remembers which match is the active one, to find it again after new output.
    fn note_active_match(&mut self) {
        let active = self.search_matches.get(self.search_idx).copied();
        self.search_seen = self.active_pane_ref().map(|pane| SearchSeen {
            pane: pane.id,
            revision: pane.grid.revision(),
            active: active.map(|m| (pane.grid.stable_line(m.abs_line), m.col_start)),
        });
    }

    fn show_active_match(&mut self) {
        if let Some(&m) = self.search_matches.get(self.search_idx) {
            if let Some(p) = self.active_pane_mut() {
                p.grid.scroll_to_abs_line(m.abs_line);
            }
        }
    }

    fn step_search(&mut self, reverse: bool) {
        self.refresh_search();
        let len = self.search_matches.len();
        if len > 0 {
            self.search_idx = if reverse {
                (self.search_idx + len - 1) % len
            } else {
                (self.search_idx + 1) % len
            };
            self.note_active_match();
            self.show_active_match();
        }
        self.dirty = true;
    }

    fn close_tab(&mut self, idx: usize) {
        if idx >= self.tabs.len() {
            return;
        }
        self.dragging_divider = None;
        self.tabs.remove(idx);
        if self.tabs.is_empty() {
            self.exit = true;
            return;
        }
        self.active_tab = active_tab_after_close(self.active_tab, idx, self.tabs.len());
        self.dirty = true;
    }

    /// Follows up on what may have changed since the last turn of the main loop: which pane
    /// has the keyboard, and where the bell rang.
    fn update_attention(&mut self) {
        let has = self
            .active_pane_ref()
            .filter(|_| self.focused)
            .map(|p| p.id);
        report_focus_change(&mut self.tabs, self.focused_pane, has);
        self.focused_pane = has;
        let watched = self.focused.then_some(self.active_tab);
        self.dirty |= update_bells(&mut self.tabs, watched);
    }

    fn update_window_title(&mut self) {
        let raw = self
            .active_pane_ref()
            .map(|p| p.grid.title.clone())
            .unwrap_or_default();
        let trimmed = raw.trim();
        // The grid's default title is "vexel-term" (no OSC title set yet).
        let desired = if trimmed.is_empty() || trimmed == "vexel-term" {
            vexel_i18n::t("term.window_title")
        } else if trimmed.to_ascii_lowercase().contains("terminal") {
            trimmed.to_string()
        } else {
            vexel_i18n::tf("term.window_title_with", &[("title", trimmed)])
        };
        // Also to be seen in the taskbar and the window switcher.
        let desired = if !self.focused && self.tabs.iter().any(|t| t.bell) {
            format!("● {desired}")
        } else {
            desired
        };
        if desired != self.last_title {
            self.last_title = desired.clone();
            self.window.set_title(desired);
        }
    }

    fn apply_scrollback_all_panes(&mut self) {
        let limit = self.app_cfg.scrollback_lines;
        for tab in &mut self.tabs {
            for pane in &mut tab.panes {
                pane.grid.set_max_scrollback(limit);
            }
        }
    }

    /// Takes over what another window changed in the settings.
    fn reload_app_cfg(&mut self) {
        if self.settings_file.refresh(&mut self.app_cfg) {
            self.apply_effective_term_cfg(false);
        }
    }

    /// The user picked, created or deleted a profile in the settings.
    fn apply_chosen_profile(&mut self) {
        self.settings_file.set_start_profile(&self.app_cfg);
        self.font_pt_manual = false;
        self.apply_effective_term_cfg(true);
    }

    fn apply_effective_term_cfg(&mut self, save_app_cfg: bool) {
        let merged = self.app_cfg.resolve_terminal_config(&self.base_term_cfg);
        let desired_pt = resolve_effective_font_pt(&merged, &self.fonts_cfg);
        let metrics_changed = merged.font_family != self.term_cfg.font_family
            || (merged.line_height - self.term_cfg.line_height).abs() > 0.005
            || merged.padding != self.term_cfg.padding
            || (!self.font_pt_manual && (desired_pt - self.font_pt).abs() > 0.05);
        if !self.font_pt_manual {
            self.font_pt = desired_pt;
        }
        self.term_cfg = merged;
        self.palette = TerminalPalette::from_preset_or_theme(
            self.term_cfg.theme.as_deref(),
            &self.theme,
            self.term_cfg.opacity,
        );
        self.apply_scrollback_all_panes();
        if metrics_changed {
            self.sync_all_tab_sizes();
        }
        if save_app_cfg {
            if let Err(err) = self.settings_file.save(&self.app_cfg) {
                warn!(error = %err, "failed to save term.kdl");
            }
        }
        self.dirty = true;
    }

    fn ensure_mono_fonts(&mut self) {
        if self.mono_fonts.is_some() {
            return;
        }
        let mut found: Vec<String> = Vec::new();
        if let Ok(out) = std::process::Command::new("fc-list")
            .args([":spacing=100", "family"])
            .output()
        {
            if out.status.success() {
                let raw = String::from_utf8_lossy(&out.stdout);
                for line in raw.lines() {
                    let first = line.split(',').next().unwrap_or("").trim();
                    if !first.is_empty() && !found.iter().any(|f| f.eq_ignore_ascii_case(first)) {
                        found.push(first.to_string());
                    }
                }
            }
        }
        // Prefer popular coding fonts first, then alphabetically, capped to keep modal crisp
        let preferred = [
            "JetBrains Mono",
            "JetBrainsMono Nerd Font",
            "Fira Code",
            "Cascadia Code",
            "Iosevka",
            "Hack",
            "Source Code Pro",
            "DejaVu Sans Mono",
            "Liberation Mono",
            "Noto Sans Mono",
        ];
        found.sort_by(|a, b| {
            let pa = preferred
                .iter()
                .position(|p| p.eq_ignore_ascii_case(a))
                .unwrap_or(usize::MAX);
            let pb = preferred
                .iter()
                .position(|p| p.eq_ignore_ascii_case(b))
                .unwrap_or(usize::MAX);
            pa.cmp(&pb)
                .then_with(|| a.to_lowercase().cmp(&b.to_lowercase()))
        });
        found.truncate(8);
        self.mono_fonts = Some(found);
    }

    fn build_settings_rows(
        app_cfg: &TermAppConfig,
        term_cfg: &TerminalConfig,
        font_pt: f32,
        mono_fonts: &[String],
    ) -> Vec<SettingRow> {
        let cur_theme = term_cfg
            .theme
            .clone()
            .unwrap_or_else(|| "system".to_string());
        let cur_font = term_cfg
            .font_family
            .clone()
            .unwrap_or_else(|| "system".to_string());
        let eff_pt = font_pt;
        let eff_lh = term_cfg.line_height;
        let eff_pad = term_cfg.padding;
        let eff_op = (term_cfg.opacity * 100.0).round() as i32;

        let profile_opts: Vec<(String, String)> = app_cfg
            .profiles
            .iter()
            .map(|p| (p.name.clone(), p.name.clone()))
            .collect();
        let mut profile_actions = vec![
            ("new".into(), vexel_i18n::t("ux.term_set_profile_new")),
            ("dup".into(), vexel_i18n::t("ux.term_set_profile_dup")),
        ];
        if app_cfg.can_delete_active_profile() {
            profile_actions.push(("del".into(), vexel_i18n::t("ux.term_set_profile_del")));
        }

        let mut font_opts = vec![("system".into(), vexel_i18n::t("ux.app_set_follow_system"))];
        for f in mono_fonts {
            font_opts.push((f.clone(), f.clone()));
        }
        if cur_font != "system" && !font_opts.iter().any(|(v, _)| v == &cur_font) {
            font_opts.push((cur_font.clone(), cur_font.clone()));
        }

        vec![
            SettingRow::Section {
                title: vexel_i18n::t("ux.term_set_sec_profiles"),
            },
            SettingRow::Choice {
                id: 20,
                label: vexel_i18n::t("ux.term_set_profile_active"),
                desc: Some(vexel_i18n::t("ux.term_set_profile_desc")),
                options: profile_opts,
                selected: app_cfg.active_profile.clone(),
            },
            SettingRow::Choice {
                id: 21,
                label: vexel_i18n::t("ux.term_set_profile_actions"),
                desc: None,
                options: profile_actions,
                selected: String::new(),
            },
            SettingRow::Section {
                title: vexel_i18n::t("ux.app_set_sec_appearance"),
            },
            SettingRow::Choice {
                id: 3,
                label: vexel_i18n::t("ux.term_set_theme"),
                desc: None,
                options: vec![
                    ("system".into(), vexel_i18n::t("ux.app_set_follow_system")),
                    ("slate-carbon".into(), "Slate Carbon".into()),
                    ("catppuccin-mocha".into(), "Mocha".into()),
                    ("catppuccin-macchiato".into(), "Macchiato".into()),
                    ("catppuccin-frappe".into(), "Frappé".into()),
                    ("catppuccin-latte".into(), "Latte".into()),
                    ("tokyo-night".into(), "Tokyo Night".into()),
                    ("gruvbox-dark".into(), "Gruvbox".into()),
                    ("nord".into(), "Nord".into()),
                    ("dracula".into(), "Dracula".into()),
                    ("one-dark".into(), "One Dark".into()),
                    ("crisp-daylight".into(), "Daylight".into()),
                ],
                selected: cur_theme,
            },
            SettingRow::Choice {
                id: 22,
                label: vexel_i18n::t("ux.term_set_font"),
                desc: None,
                options: font_opts,
                selected: cur_font,
            },
            SettingRow::Stepper {
                id: 4,
                label: vexel_i18n::t("ux.app_set_font_size"),
                desc: None,
                display: format!("{eff_pt:.1} pt"),
                can_dec: eff_pt > 8.1,
                can_inc: eff_pt < 23.9,
            },
            SettingRow::Stepper {
                id: 5,
                label: vexel_i18n::t("ux.term_set_line_height"),
                desc: None,
                display: format!("{eff_lh:.2}×"),
                can_dec: eff_lh > 0.86,
                can_inc: eff_lh < 1.59,
            },
            SettingRow::Stepper {
                id: 6,
                label: vexel_i18n::t("ux.term_set_padding"),
                desc: None,
                display: format!("{eff_pad} px"),
                can_dec: eff_pad > 0,
                can_inc: eff_pad < 32,
            },
            SettingRow::Choice {
                id: 7,
                label: vexel_i18n::t("ux.term_set_cursor"),
                desc: None,
                options: vec![
                    ("block".into(), vexel_i18n::t("ux.term_set_cursor_block")),
                    ("beam".into(), vexel_i18n::t("ux.term_set_cursor_beam")),
                    (
                        "underline".into(),
                        vexel_i18n::t("ux.term_set_cursor_underline"),
                    ),
                ],
                selected: term_cfg.cursor_style.as_str().to_string(),
            },
            SettingRow::Stepper {
                id: 8,
                label: vexel_i18n::t("ux.term_set_opacity"),
                desc: None,
                display: format!("{eff_op}%"),
                can_dec: eff_op > 50,
                can_inc: eff_op < 100,
            },
            SettingRow::Toggle {
                id: 9,
                label: vexel_i18n::t("ux.term_set_bold_bright"),
                desc: None,
                value: term_cfg.bold_is_bright,
            },
            SettingRow::Section {
                title: vexel_i18n::t("ux.app_set_sec_shortcuts"),
            },
            SettingRow::Choice {
                id: 1,
                label: vexel_i18n::t("ux.term_set_pane_focus"),
                desc: Some(vexel_i18n::t("ux.term_set_pane_focus_desc")),
                options: vec![
                    ("both".into(), vexel_i18n::t("ux.term_set_focus_both")),
                    ("alt-arrows".into(), vexel_i18n::t("ux.term_set_focus_alt")),
                    (
                        "ctrl-shift-arrows".into(),
                        vexel_i18n::t("ux.term_set_focus_ctrl_shift"),
                    ),
                ],
                selected: app_cfg.pane_focus_keys.as_kdl_str().to_string(),
            },
            SettingRow::Choice {
                id: 2,
                label: vexel_i18n::t("ux.term_set_pane_resize"),
                desc: None,
                options: vec![
                    (
                        "ctrl-alt-arrows".into(),
                        vexel_i18n::t("ux.term_set_resize_ctrl_alt"),
                    ),
                    (
                        "alt-shift-arrows".into(),
                        vexel_i18n::t("ux.term_set_resize_alt_shift"),
                    ),
                ],
                selected: app_cfg.pane_resize_keys.as_kdl_str().to_string(),
            },
            SettingRow::Section {
                title: vexel_i18n::t("ux.app_set_sec_behavior"),
            },
            SettingRow::Choice {
                id: 10,
                label: vexel_i18n::t("ux.term_set_scrollback"),
                desc: None,
                options: vec![
                    ("2000".into(), "2 000".into()),
                    ("5000".into(), "5 000".into()),
                    ("10000".into(), "10 000".into()),
                    ("25000".into(), "25 000".into()),
                    ("50000".into(), "50 000".into()),
                ],
                selected: app_cfg.scrollback_lines.to_string(),
            },
            SettingRow::Toggle {
                id: 11,
                label: vexel_i18n::t("ux.term_set_confirm_close"),
                desc: Some(vexel_i18n::t("ux.term_set_confirm_close_desc")),
                value: app_cfg.confirm_close_busy,
            },
        ]
    }

    fn handle_settings_action(&mut self, action: SettingsModalHit) {
        // The file is written whole: first take over what changed in it meanwhile.
        self.reload_app_cfg();
        match action {
            SettingsModalHit::Close => {
                self.settings_modal.close();
                self.dirty = true;
            }
            SettingsModalHit::Reset => {
                self.app_cfg.reset_active_profile();
                self.font_pt_manual = false;
                self.apply_effective_term_cfg(true);
            }
            SettingsModalHit::Choice(20, name) => {
                if self.app_cfg.select_profile(&name) {
                    self.apply_chosen_profile();
                }
            }
            SettingsModalHit::Choice(21, act) => match act.as_str() {
                "new" => {
                    self.app_cfg.create_profile(false);
                    self.apply_chosen_profile();
                }
                "dup" => {
                    self.app_cfg.create_profile(true);
                    self.apply_chosen_profile();
                }
                "del" if self.app_cfg.delete_active_profile() => {
                    self.apply_chosen_profile();
                }
                _ => {}
            },
            SettingsModalHit::Choice(22, val) => {
                self.app_cfg.font_family = if val == "system" { None } else { Some(val) };
                self.app_cfg.sync_to_active_profile();
                self.apply_effective_term_cfg(true);
            }
            SettingsModalHit::Choice(1, val) => {
                self.app_cfg.pane_focus_keys = PaneFocusKeys::from_kdl_str(&val);
                self.apply_effective_term_cfg(true);
            }
            SettingsModalHit::Choice(2, val) => {
                self.app_cfg.pane_resize_keys = PaneResizeKeys::from_kdl_str(&val);
                self.apply_effective_term_cfg(true);
            }
            SettingsModalHit::Choice(3, val) => {
                self.app_cfg.theme = if val == "system" { None } else { Some(val) };
                self.app_cfg.sync_to_active_profile();
                self.apply_effective_term_cfg(true);
            }
            SettingsModalHit::Step(4, dir) => {
                let next = (self.font_pt + (dir as f32) * 0.5).clamp(8.0, 24.0);
                self.app_cfg.font_size = Some((next * 2.0).round() / 2.0);
                self.app_cfg.sync_to_active_profile();
                self.font_pt_manual = false;
                self.apply_effective_term_cfg(true);
            }
            SettingsModalHit::Step(5, dir) => {
                let next = (self.term_cfg.line_height + (dir as f32) * 0.05).clamp(0.85, 1.60);
                self.app_cfg.line_height = Some((next * 20.0).round() / 20.0);
                self.app_cfg.sync_to_active_profile();
                self.apply_effective_term_cfg(true);
            }
            SettingsModalHit::Step(6, dir) => {
                let next = (self.term_cfg.padding + dir * 2).clamp(0, 32);
                self.app_cfg.padding = Some(next);
                self.app_cfg.sync_to_active_profile();
                self.apply_effective_term_cfg(true);
            }
            SettingsModalHit::Choice(7, val) => {
                self.app_cfg.cursor_style = Some(CursorStyle::from_kdl_str(&val));
                self.app_cfg.sync_to_active_profile();
                self.apply_effective_term_cfg(true);
            }
            SettingsModalHit::Step(8, dir) => {
                let cur_pct = (self.term_cfg.opacity * 100.0).round() as i32;
                let next_pct = (cur_pct + dir * 5).clamp(50, 100);
                self.app_cfg.opacity = Some(next_pct as f32 / 100.0);
                self.app_cfg.sync_to_active_profile();
                self.apply_effective_term_cfg(true);
            }
            SettingsModalHit::Toggle(9) => {
                self.app_cfg.bold_is_bright = Some(!self.term_cfg.bold_is_bright);
                self.app_cfg.sync_to_active_profile();
                self.apply_effective_term_cfg(true);
            }
            SettingsModalHit::Choice(10, val) => {
                if let Ok(lines) = val.parse::<usize>() {
                    self.app_cfg.scrollback_lines = lines.clamp(500, 50_000);
                    self.apply_effective_term_cfg(true);
                }
            }
            SettingsModalHit::Toggle(11) => {
                self.app_cfg.confirm_close_busy = !self.app_cfg.confirm_close_busy;
                self.apply_effective_term_cfg(true);
            }
            _ => {}
        }
    }

    fn sync_theme_from_wm(&mut self) {
        let mut metrics_changed = false;
        let mut palette_changed = false;

        if let Some(mut theme) = fetch_theme_from_wm() {
            apply_fonts_override(&mut theme, &self.fonts_cfg);
            let font_changed = theme.typography.mono_font != self.theme.typography.mono_font
                || theme.typography.ui_font != self.theme.typography.ui_font;
            if theme.meta.id != self.theme.meta.id || font_changed {
                self.theme = theme;
                palette_changed = true;
                if font_changed {
                    metrics_changed = true;
                }
            }
        }

        let mut remerge_term = false;

        if let Some((new_base_term, new_fonts, mtime)) =
            load_user_config_if_modified(self.config_mtime)
        {
            self.config_mtime = mtime;
            if new_fonts != self.fonts_cfg {
                self.fonts_cfg = new_fonts;
                let prev_mono = self.theme.typography.mono_font.clone();
                let prev_ui = self.theme.typography.ui_font.clone();
                if let Some(mut fresh) = fetch_theme_from_wm() {
                    apply_fonts_override(&mut fresh, &self.fonts_cfg);
                    self.theme = fresh;
                } else {
                    apply_fonts_override(&mut self.theme, &self.fonts_cfg);
                }
                if self.theme.typography.mono_font != prev_mono
                    || self.theme.typography.ui_font != prev_ui
                {
                    metrics_changed = true;
                }
                remerge_term = true;
                self.dirty = true;
            }
            if new_base_term != self.base_term_cfg {
                self.base_term_cfg = new_base_term;
                remerge_term = true;
            }
        }

        if self.settings_file.refresh(&mut self.app_cfg) {
            self.apply_scrollback_all_panes();
            remerge_term = true;
        }

        if remerge_term {
            let new_term = self.app_cfg.resolve_terminal_config(&self.base_term_cfg);
            let desired_pt = resolve_effective_font_pt(&new_term, &self.fonts_cfg);
            if new_term.font_family != self.term_cfg.font_family
                || (new_term.line_height - self.term_cfg.line_height).abs() > 0.005
                || new_term.padding != self.term_cfg.padding
                || (!self.font_pt_manual && (desired_pt - self.font_pt).abs() > 0.05)
            {
                metrics_changed = true;
            }
            if !self.font_pt_manual {
                self.font_pt = desired_pt;
            }
            self.term_cfg = new_term;
            palette_changed = true;
            self.dirty = true;
        }

        if palette_changed {
            self.palette = TerminalPalette::from_preset_or_theme(
                self.term_cfg.theme.as_deref(),
                &self.theme,
                self.term_cfg.opacity,
            );
            self.dirty = true;
        }
        if metrics_changed {
            self.sync_all_tab_sizes();
        }
        if let Some(locale_info) = query_wm_locale() {
            if locale_info.active != vexel_i18n::current_locale() {
                vexel_i18n::set_locale(&locale_info.active);
                self.dirty = true;
            }
        }
    }

    fn handle_search_key(
        &mut self,
        conn: &Connection,
        sym: Keysym,
        utf8: Option<&str>,
        ctrl: bool,
        shift: bool,
        alt: bool,
    ) -> bool {
        match sym {
            Keysym::Escape => {
                self.search_open = false;
                self.search_matches.clear();
                self.dirty = true;
                return true;
            }
            Keysym::Return | Keysym::KP_Enter | Keysym::F3 => {
                self.step_search(shift);
                return true;
            }
            _ => {}
        }
        let paste = match sym {
            Keysym::v | Keysym::V => ctrl && !alt,
            Keysym::Insert => shift && !ctrl && !alt,
            _ => false,
        };
        let event = if paste {
            // Not the field's own paste: it asks for the clipboard through another process
            // and waits for it. If the text is ours, this thread would have to answer.
            let text = self.clipboard_contents(conn);
            if text.is_some_and(|t| self.search_input.paste_text(&t)) {
                TextInputEvent::Changed
            } else {
                TextInputEvent::Moved
            }
        } else {
            self.search_input
                .handle_keysym(sym.raw(), utf8, ctrl, shift, alt)
        };
        match event {
            TextInputEvent::Changed => {
                self.update_search_matches();
                true
            }
            TextInputEvent::Moved => {
                self.dirty = true;
                true
            }
            TextInputEvent::Submitted => {
                self.step_search(shift);
                true
            }
            TextInputEvent::Cancelled => {
                self.search_open = false;
                self.search_matches.clear();
                self.dirty = true;
                true
            }
            TextInputEvent::Ignored => false,
        }
    }

    fn run_context_menu_action(
        &mut self,
        action: TermMenuAction,
        conn: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        if let Some(menu) = self.context_menu.take() {
            if let Some(tab) = self.tabs.get_mut(self.active_tab) {
                if tab.pane(menu.pane_id).is_some() {
                    tab.active_pane = menu.pane_id;
                }
            }
        }
        match action {
            TermMenuAction::Copy => self.copy_selection(qh),
            TermMenuAction::Paste => self.paste_clipboard(conn),
            TermMenuAction::SplitH => self.split_active_pane(SplitAxis::SideBySide),
            TermMenuAction::SplitV => self.split_active_pane(SplitAxis::TopBottom),
            TermMenuAction::Search => {
                self.search_open = true;
                self.search_input.focused = true;
                self.update_search_matches();
            }
            TermMenuAction::Settings => {
                self.reload_app_cfg();
                self.settings_modal.open();
            }
            TermMenuAction::ClosePane => self.request_close_active_pane_or_tab(),
        }
        self.dirty = true;
    }

    fn copy_selection(&mut self, qh: &QueueHandle<Self>) {
        let text = self
            .active_pane_ref()
            .and_then(|p| p.grid.extract_selected_text());
        let Some(text) = text else {
            return;
        };
        self.clipboard_text = text;
        if let Some(ref dd) = self.data_device {
            let source = self.data_device_manager.create_copy_paste_source(
                qh,
                ["text/plain;charset=utf-8", "UTF8_STRING", "text/plain"],
            );
            source.set_selection(dd, self.last_serial);
            self.clipboard_source = Some(source);
        }
    }

    /// The text in the clipboard. Waits for the program that owns it, see
    /// [`read_clipboard_pipe`].
    fn clipboard_contents(&self, conn: &Connection) -> Option<String> {
        // Our own text directly: this thread would have to write it into the pipe it reads.
        if self.clipboard_source.is_some() {
            return Some(self.clipboard_text.clone()).filter(|t| !t.is_empty());
        }
        let offer = self.data_device.as_ref()?.data().selection_offer()?;
        // An image or the like is not something to paste here.
        let mime = offer.with_mime_types(pick_text_mime)?;
        let pipe = offer.receive(mime).ok()?;
        conn.flush().ok()?;
        match read_clipboard_pipe(pipe, CLIPBOARD_STALL, CLIPBOARD_TOTAL) {
            Ok(raw) if raw.is_empty() => None,
            Ok(raw) => Some(String::from_utf8_lossy(&raw).into_owned()),
            Err(err) => {
                warn!(error = %err, "could not read the clipboard, nothing pasted");
                None
            }
        }
    }

    fn paste_clipboard(&mut self, conn: &Connection) {
        let Some(txt) = self.clipboard_contents(conn) else {
            return;
        };
        if let Some(pane) = self.active_pane_mut() {
            let bytes = encode_paste(&txt, pane.grid.bracketed_paste);
            pane.send_bytes(&bytes);
            self.dirty = true;
        }
    }

    fn can_draw_now(&self) -> bool {
        self.frame_pending_since
            .map(|t| t.elapsed() >= self.frame_fallback)
            .unwrap_or(true)
    }

    fn draw(&mut self, qh: &QueueHandle<Self>) {
        if !self.configured || self.width == 0 || self.height == 0 || !self.can_draw_now() {
            return;
        }
        let (phys_w, phys_h) = self.phys_size();
        let buf_scale = self.scale.factor() as f32;
        let stride = phys_w as i32 * 4;
        let shm_fmt = if self.term_cfg.opacity < 0.999 {
            wl_shm::Format::Argb8888
        } else {
            wl_shm::Format::Xrgb8888
        };

        if self.settings_modal.open {
            self.ensure_mono_fonts();
        }
        if self.search_open {
            self.refresh_search();
        }

        let tab_labels: Vec<TabLabel> = self
            .tabs
            .iter()
            .enumerate()
            .map(|(i, t)| {
                let title = t
                    .active_pane()
                    .map(|p| p.grid.title.as_str())
                    .unwrap_or("vexel-term");
                let base = if title.is_empty() || title == "vexel-term" {
                    vexel_i18n::tf("ux.term_shell_tab", &[("n", &(i + 1).to_string())])
                } else {
                    title.to_string()
                };
                TabLabel {
                    title: if t.panes.len() > 1 {
                        format!("{base} [{}]", t.panes.len())
                    } else {
                        base
                    },
                    bell: t.bell,
                }
            })
            .collect();

        let needs_new_canvas = self
            .canvas
            .as_ref()
            .map(|c| c.width() != phys_w || c.height() != phys_h)
            .unwrap_or(true);
        if needs_new_canvas {
            self.canvas = Canvas::new(phys_w, phys_h);
            self.renderer.invalidate();
        }

        let modal_rows = if self.settings_modal.open {
            let fonts = self.mono_fonts.as_deref().unwrap_or(&[]);
            Self::build_settings_rows(&self.app_cfg, &self.term_cfg, self.font_pt, fonts)
        } else {
            Vec::new()
        };

        let mut damage = FrameDamage::Full;
        if let Some(ref mut canvas) = self.canvas {
            if let Some(tab) = self.tabs.get(self.active_tab) {
                let pane_grids: Vec<(PaneId, &TerminalGrid)> =
                    tab.panes.iter().map(|p| (p.id, &p.grid)).collect();
                let search_ov = if self.search_open {
                    Some(SearchOverlay {
                        input: &mut self.search_input,
                        matches: &self.search_matches,
                        active_idx: self.search_idx,
                    })
                } else {
                    None
                };
                damage = self.renderer.render(
                    canvas,
                    &mut self.text_engine,
                    &self.theme,
                    &self.term_cfg,
                    &self.palette,
                    &tab_labels,
                    self.active_tab,
                    &tab.tree,
                    &pane_grids,
                    tab.active_pane,
                    self.dragging_divider,
                    self.dragging_scrollbar.map(|(pid, _)| pid),
                    search_ov,
                    self.context_menu,
                    self.pending_close.map(|_| self.close_focus),
                    self.font_pt,
                    &self.app_cfg.active_profile,
                    self.focused,
                    buf_scale,
                    // The settings modal is painted over the frame below.
                    self.settings_modal.open,
                );
            }
            if self.settings_modal.open {
                let title = vexel_i18n::t("ux.term_set_title");
                let subtitle = app_config_display_path("term");
                let reset_lbl = vexel_i18n::t("ux.app_set_reset");
                let done_lbl = vexel_i18n::t("ux.app_set_done");
                self.settings_modal.render(
                    canvas,
                    &mut self.text_engine,
                    phys_w as f32,
                    phys_h as f32,
                    ui_layout_scale(buf_scale),
                    &self.theme,
                    &title,
                    &subtitle,
                    &reset_lbl,
                    &done_lbl,
                    &modal_rows,
                );
            }
        }
        let Some(canvas) = self.canvas.as_ref() else {
            return;
        };
        if damage.is_empty() {
            // Nothing visible changed (e.g. a TUI rewrote identical cells): skip the commit.
            self.dirty = false;
            return;
        }

        // Pick a buffer the compositor has released; every kept buffer first learns what this
        // frame changed, since it has to catch up on that before its next use.
        let key = (phys_w, phys_h, shm_fmt);
        if self.shm_buffers_key != Some(key) {
            self.shm_buffers.clear();
            self.shm_buffers_key = Some(key);
        }
        for buf in &mut self.shm_buffers {
            buf.stale.add(&damage);
        }
        let free = self
            .shm_buffers
            .iter()
            .position(|b| b.buffer.canvas(&mut self.pool).is_some());
        let idx = match free {
            Some(idx) => idx,
            None => {
                let Ok((buffer, _)) =
                    self.pool
                        .create_buffer(phys_w as i32, phys_h as i32, stride, shm_fmt)
                else {
                    warn!("failed to allocate wl_shm buffer for vexel-term");
                    // This frame never reaches the screen; don't let the next one assume it did.
                    self.renderer.invalidate();
                    return;
                };
                if self.shm_buffers.len() >= MAX_SHM_BUFFERS {
                    // All still held by the compositor; dropping is safe (destroyed on release).
                    self.shm_buffers.remove(0);
                }
                self.shm_buffers.push(ShmBuffer {
                    buffer,
                    stale: StaleRegion::Full,
                });
                self.shm_buffers.len() - 1
            }
        };
        let shm_buf = &mut self.shm_buffers[idx];
        let stale = std::mem::take(&mut shm_buf.stale);
        let Some(dst) = shm_buf.buffer.canvas(&mut self.pool) else {
            warn!("vexel-term wl_shm buffer unexpectedly busy");
            shm_buf.stale = StaleRegion::Full;
            self.renderer.invalidate();
            return;
        };
        match &stale {
            StaleRegion::Full => canvas.write_wl_shm_argb8888(dst),
            StaleRegion::Rects(rects) => {
                for r in rects {
                    canvas.write_wl_shm_argb8888_rect(dst, r.x, r.y, r.w, r.h);
                }
            }
        }

        let surface = self.window.wl_surface();
        self.scale.apply(surface, self.width, self.height);
        match &damage {
            FrameDamage::Full => surface.damage_buffer(0, 0, phys_w as i32, phys_h as i32),
            FrameDamage::Rects(rects) => {
                for r in rects {
                    surface.damage_buffer(r.x, r.y, r.w, r.h);
                }
            }
        }
        if let Err(err) = shm_buf.buffer.attach_to(surface) {
            warn!(error = ?err, "failed to attach vexel-term buffer");
            shm_buf.stale = StaleRegion::Full;
            self.renderer.invalidate();
            return;
        }
        let now = Instant::now();
        if self.frame_requested_at.is_none() {
            surface.frame(qh, surface.clone());
            self.frame_requested_at = Some(now);
        } else {
            // Drawing although the last frame request is unanswered: nobody is looking.
            // Don't queue another callback, and wait longer before the next such frame.
            self.frame_fallback = (self.frame_fallback * 2).min(FRAME_FALLBACK_MAX);
        }
        surface.commit();
        self.frame_pending_since = Some(now);
        self.dirty = false;
    }
}

impl CompositorHandler for TermApp {
    fn scale_factor_changed(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &wl_surface::WlSurface,
        new_factor: i32,
    ) {
        if self.scale.set_integer_scale(new_factor) {
            self.sync_all_tab_sizes();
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
    fn frame(&mut self, _: &Connection, qh: &QueueHandle<Self>, _: &wl_surface::WlSurface, _: u32) {
        self.frame_pending_since = None;
        // Answered promptly: the window is visible, go back to the short fallback. A late
        // answer (the compositor throttles hidden windows) keeps the slow pace.
        if self
            .frame_requested_at
            .take()
            .is_some_and(|t| t.elapsed() < FRAME_PROMPT)
        {
            self.frame_fallback = FRAME_FALLBACK_MIN;
        }
        if self.dirty {
            self.draw(qh);
        }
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

impl OutputHandler for TermApp {
    fn output_state(&mut self) -> &mut OutputState {
        &mut self.output_state
    }
    fn new_output(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_output::WlOutput) {}
    fn update_output(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_output::WlOutput) {}
    fn output_destroyed(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_output::WlOutput) {}
}

impl WindowHandler for TermApp {
    fn request_close(&mut self, _: &Connection, qh: &QueueHandle<Self>, _: &Window) {
        self.request_close_window();
        if !self.exit && self.dirty {
            self.draw(qh);
        }
    }

    fn configure(
        &mut self,
        _: &Connection,
        qh: &QueueHandle<Self>,
        _: &Window,
        configure: WindowConfigure,
        _: u32,
    ) {
        let new_w = configure
            .new_size
            .0
            .map(|v| v.get())
            .unwrap_or(self.width)
            .max(320);
        let new_h = configure
            .new_size
            .1
            .map(|v| v.get())
            .unwrap_or(self.height)
            .max(200);
        let size_changed = new_w != self.width || new_h != self.height;
        self.width = new_w;
        self.height = new_h;
        self.configured = true;
        if size_changed || self.tabs.is_empty() {
            if self.tabs.is_empty() {
                self.spawn_new_tab(None);
            } else {
                self.sync_all_tab_sizes();
            }
        }
        // Drain any early PTY output (e.g. pre-spawned Fish prompt) before painting Frame #1
        if let Some(pane) = self.active_pane_mut() {
            let _ = pane.drain_pty();
        }
        // A configure must be answered by a commit; repaint fully so there's always damage.
        self.renderer.invalidate();
        self.dirty = true;
        self.draw(qh);
    }
}

impl SeatHandler for TermApp {
    fn seat_state(&mut self) -> &mut SeatState {
        &mut self.seat_state
    }
    fn new_seat(&mut self, _: &Connection, qh: &QueueHandle<Self>, seat: wl_seat::WlSeat) {
        if self.data_device.is_none() {
            self.data_device = Some(self.data_device_manager.get_data_device(qh, &seat));
        }
    }
    fn new_capability(
        &mut self,
        _: &Connection,
        qh: &QueueHandle<Self>,
        seat: wl_seat::WlSeat,
        cap: Capability,
    ) {
        if cap == Capability::Pointer && self.pointer.is_none() {
            self.pointer = self.seat_state.get_pointer(qh, &seat).ok();
        }
        if cap == Capability::Keyboard && self.keyboard.is_none() {
            self.keyboard = self.seat_state.get_keyboard(qh, &seat, None).ok();
        }
        if self.data_device.is_none() {
            self.data_device = Some(self.data_device_manager.get_data_device(qh, &seat));
        }
    }
    fn remove_capability(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: wl_seat::WlSeat,
        cap: Capability,
    ) {
        if cap == Capability::Pointer {
            if let Some(p) = self.pointer.take() {
                p.release();
            }
        }
        if cap == Capability::Keyboard {
            if let Some(k) = self.keyboard.take() {
                k.release();
            }
        }
    }
    fn remove_seat(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_seat::WlSeat) {}
}

impl DataDeviceHandler for TermApp {
    fn enter(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &wayland_client::protocol::wl_data_device::WlDataDevice,
        _: f64,
        _: f64,
        _: &wl_surface::WlSurface,
    ) {
    }
    fn leave(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &wayland_client::protocol::wl_data_device::WlDataDevice,
    ) {
    }
    fn motion(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &wayland_client::protocol::wl_data_device::WlDataDevice,
        _: f64,
        _: f64,
    ) {
    }
    fn selection(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &wayland_client::protocol::wl_data_device::WlDataDevice,
    ) {
    }
    fn drop_performed(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &wayland_client::protocol::wl_data_device::WlDataDevice,
    ) {
    }
}

impl DataOfferHandler for TermApp {
    fn source_actions(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &mut smithay_client_toolkit::data_device_manager::data_offer::DragOffer,
        _: DndAction,
    ) {
    }
    fn selected_action(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &mut smithay_client_toolkit::data_device_manager::data_offer::DragOffer,
        _: DndAction,
    ) {
    }
}

impl DataSourceHandler for TermApp {
    fn accept_mime(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &wl_data_source::WlDataSource,
        _: Option<String>,
    ) {
    }
    fn send_request(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &wl_data_source::WlDataSource,
        _mime: String,
        fd: WritePipe,
    ) {
        write_async(fd, self.clipboard_text.clone().into_bytes());
    }
    fn cancelled(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        source: &wl_data_source::WlDataSource,
    ) {
        // Another program owns the clipboard now (not: our previous source gave way to a
        // newer one of ours).
        if self
            .clipboard_source
            .as_ref()
            .is_some_and(|s| s.inner() == source)
        {
            self.clipboard_source = None;
            self.clipboard_text = String::new();
        }
    }
    fn dnd_dropped(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &wl_data_source::WlDataSource,
    ) {
    }
    fn dnd_finished(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &wl_data_source::WlDataSource,
    ) {
    }
    fn action(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &wl_data_source::WlDataSource,
        _: DndAction,
    ) {
    }
}

impl KeyboardHandler for TermApp {
    vexel_ui::follow_keyboard_repeat!(key_repeater);

    fn enter(
        &mut self,
        _: &Connection,
        qh: &QueueHandle<Self>,
        _: &wl_keyboard::WlKeyboard,
        _: &wl_surface::WlSurface,
        serial: u32,
        _: &[u32],
        _: &[Keysym],
    ) {
        self.last_serial = serial;
        self.focused = true;
        // Perhaps the user comes from another terminal window with its settings open.
        self.reload_app_cfg();
        self.dirty = true;
        self.draw(qh);
    }

    fn leave(
        &mut self,
        _: &Connection,
        qh: &QueueHandle<Self>,
        _: &wl_keyboard::WlKeyboard,
        _: &wl_surface::WlSurface,
        serial: u32,
    ) {
        self.last_serial = serial;
        self.focused = false;
        self.modifiers = Modifiers::default();
        self.key_repeater.clear();
        self.dirty = true;
        self.draw(qh);
    }

    fn press_key(
        &mut self,
        conn: &Connection,
        qh: &QueueHandle<Self>,
        _: &wl_keyboard::WlKeyboard,
        serial: u32,
        mut event: KeyEvent,
    ) {
        event.keysym = without_numpad(event.keysym);
        self.last_serial = serial;
        let ctrl = self.modifiers.ctrl;
        let shift = self.modifiers.shift;
        let alt = self.modifiers.alt;

        // Foreground-process close confirmation modal takes priority
        if self.pending_close.is_some() {
            match self.close_focus.handle_keysym(event.keysym.raw()) {
                ModalKey::Cancel => {
                    self.pending_close = None;
                    self.dirty = true;
                    self.draw(qh);
                }
                ModalKey::Confirm => {
                    self.execute_pending_close();
                    if !self.exit {
                        self.draw(qh);
                    }
                }
                ModalKey::Moved => {
                    self.dirty = true;
                    self.draw(qh);
                }
                ModalKey::Ignored => {}
            }
            return;
        }

        // App Settings modal (`Ctrl+,` toggles, `Esc` closes)
        if ctrl && !alt && !shift && event.keysym == Keysym::comma {
            self.context_menu = None;
            self.reload_app_cfg();
            self.settings_modal.toggle();
            self.dirty = true;
            self.draw(qh);
            return;
        }
        if self.settings_modal.open {
            let redraw = match event.keysym {
                Keysym::Escape => self.settings_modal.dismiss_or_close(),
                Keysym::Down | Keysym::j => self.settings_modal.step_section(1),
                Keysym::Up | Keysym::k => self.settings_modal.step_section(-1),
                Keysym::Home => self.settings_modal.select_section(0),
                Keysym::End => self.settings_modal.select_section(usize::MAX),
                Keysym::Tab | Keysym::ISO_Left_Tab => {
                    let delta = if shift || event.keysym == Keysym::ISO_Left_Tab {
                        -1
                    } else {
                        1
                    };
                    self.settings_modal.step_section(delta)
                }
                _ => false,
            };
            if redraw {
                self.dirty = true;
                self.draw(qh);
            }
            return;
        }

        if self.context_menu.is_some() && event.keysym == Keysym::Escape {
            self.context_menu = None;
            self.dirty = true;
            self.draw(qh);
            return;
        }

        // Scrollback Search Mode (Ctrl+Shift+F)
        if self.search_open
            && !(ctrl && shift && matches!(event.keysym, Keysym::F | Keysym::f))
            && self.handle_search_key(conn, event.keysym, event.utf8.as_deref(), ctrl, shift, alt)
        {
            if !matches!(
                event.keysym,
                Keysym::Escape | Keysym::Return | Keysym::KP_Enter
            ) {
                self.key_repeater
                    .on_press((event.raw_code, event.keysym, event.utf8));
            }
            self.draw(qh);
            return;
        }

        // Terminal shortcuts: Tabs, Split-Panes, Search, Clipboard, Zoom, Scrollback
        if ctrl && shift {
            match event.keysym {
                Keysym::T | Keysym::t => {
                    self.spawn_new_tab(None);
                    self.draw(qh);
                    return;
                }
                Keysym::E | Keysym::e | Keysym::D | Keysym::d => {
                    self.split_active_pane(SplitAxis::SideBySide);
                    self.draw(qh);
                    return;
                }
                Keysym::O | Keysym::o => {
                    self.split_active_pane(SplitAxis::TopBottom);
                    self.draw(qh);
                    return;
                }
                Keysym::Left if self.app_cfg.pane_focus_keys.allows_ctrl_shift_arrows() => {
                    self.focus_pane_direction(FocusDirection::Left);
                    self.draw(qh);
                    return;
                }
                Keysym::Right if self.app_cfg.pane_focus_keys.allows_ctrl_shift_arrows() => {
                    self.focus_pane_direction(FocusDirection::Right);
                    self.draw(qh);
                    return;
                }
                Keysym::Up if self.app_cfg.pane_focus_keys.allows_ctrl_shift_arrows() => {
                    self.focus_pane_direction(FocusDirection::Up);
                    self.draw(qh);
                    return;
                }
                Keysym::Down if self.app_cfg.pane_focus_keys.allows_ctrl_shift_arrows() => {
                    self.focus_pane_direction(FocusDirection::Down);
                    self.draw(qh);
                    return;
                }
                Keysym::F | Keysym::f => {
                    self.search_open = !self.search_open;
                    self.search_input.focused = self.search_open;
                    if self.search_open {
                        self.search_input.select_all();
                        self.update_search_matches();
                    } else {
                        self.search_matches.clear();
                        self.dirty = true;
                    }
                    self.draw(qh);
                    return;
                }
                Keysym::W | Keysym::w => {
                    self.request_close_active_pane_or_tab();
                    if !self.exit {
                        self.draw(qh);
                    }
                    return;
                }
                Keysym::C | Keysym::c => {
                    self.copy_selection(qh);
                    return;
                }
                Keysym::V | Keysym::v => {
                    self.paste_clipboard(conn);
                    self.draw(qh);
                    return;
                }
                Keysym::ISO_Left_Tab | Keysym::Tab => {
                    if self.tabs.len() > 1 {
                        self.active_tab = (self.active_tab + self.tabs.len() - 1) % self.tabs.len();
                        self.dirty = true;
                        self.draw(qh);
                    }
                    return;
                }
                _ => {}
            }
        }

        // Alt + Arrow keys: switch active split pane when the tab is split;
        // pass cleanly through to the shell (Fish/Bash/TUI) when single-pane!
        if alt
            && !ctrl
            && !shift
            && self.app_cfg.pane_focus_keys.allows_alt_arrows()
            && self.active_tab_pane_count() > 1
        {
            match event.keysym {
                Keysym::Left => {
                    self.focus_pane_direction(FocusDirection::Left);
                    self.draw(qh);
                    return;
                }
                Keysym::Right => {
                    self.focus_pane_direction(FocusDirection::Right);
                    self.draw(qh);
                    return;
                }
                Keysym::Up => {
                    self.focus_pane_direction(FocusDirection::Up);
                    self.draw(qh);
                    return;
                }
                Keysym::Down => {
                    self.focus_pane_direction(FocusDirection::Down);
                    self.draw(qh);
                    return;
                }
                _ => {}
            }
        }

        let resize_chord = match self.app_cfg.pane_resize_keys {
            PaneResizeKeys::CtrlAltArrows => ctrl && alt && !shift,
            PaneResizeKeys::AltShiftArrows => alt && shift && !ctrl,
        };
        if resize_chord {
            match event.keysym {
                Keysym::Left => {
                    self.resize_active_pane(SplitAxis::SideBySide, -0.05);
                    self.draw(qh);
                    return;
                }
                Keysym::Right => {
                    self.resize_active_pane(SplitAxis::SideBySide, 0.05);
                    self.draw(qh);
                    return;
                }
                Keysym::Up => {
                    self.resize_active_pane(SplitAxis::TopBottom, -0.05);
                    self.draw(qh);
                    return;
                }
                Keysym::Down => {
                    self.resize_active_pane(SplitAxis::TopBottom, 0.05);
                    self.draw(qh);
                    return;
                }
                _ => {}
            }
        }

        if ctrl {
            match event.keysym {
                Keysym::Tab => {
                    if self.tabs.len() > 1 {
                        self.active_tab = (self.active_tab + 1) % self.tabs.len();
                        self.dirty = true;
                        self.draw(qh);
                    }
                    return;
                }
                Keysym::plus | Keysym::equal | Keysym::KP_Add => {
                    self.font_pt = (self.font_pt + 1.0).min(24.0);
                    self.font_pt_manual = true;
                    self.sync_all_tab_sizes();
                    self.draw(qh);
                    return;
                }
                Keysym::minus | Keysym::KP_Subtract => {
                    self.font_pt = (self.font_pt - 1.0).max(8.0);
                    self.font_pt_manual = true;
                    self.sync_all_tab_sizes();
                    self.draw(qh);
                    return;
                }
                Keysym::_0 | Keysym::KP_0 => {
                    self.font_pt = resolve_effective_font_pt(&self.term_cfg, &self.fonts_cfg);
                    self.font_pt_manual = false;
                    self.sync_all_tab_sizes();
                    self.draw(qh);
                    return;
                }
                _ => {}
            }
        }

        // Scrollback keys. The alternate screen has no scrollback: there Shift+PgUp/PgDn/
        // Home/End belong to the program (selection in editors, paging in pagers).
        let on_alt_screen = self
            .active_pane_ref()
            .is_some_and(|p| p.grid.is_alt_screen());
        if shift && !ctrl && !alt && !on_alt_screen {
            match event.keysym {
                Keysym::Page_Up => {
                    if let Some(pane) = self.active_pane_mut() {
                        let step = (pane.grid.rows / 2).max(4) as isize;
                        pane.grid.scroll_view(step);
                        self.dirty = true;
                    }
                    self.draw(qh);
                    return;
                }
                Keysym::Page_Down => {
                    if let Some(pane) = self.active_pane_mut() {
                        let step = (pane.grid.rows / 2).max(4) as isize;
                        pane.grid.scroll_view(-step);
                        self.dirty = true;
                    }
                    self.draw(qh);
                    return;
                }
                Keysym::Home => {
                    if let Some(pane) = self.active_pane_mut() {
                        pane.grid.scroll_offset = pane.grid.scrollback.len();
                        self.dirty = true;
                    }
                    self.draw(qh);
                    return;
                }
                Keysym::End => {
                    if let Some(pane) = self.active_pane_mut() {
                        pane.grid.scroll_offset = 0;
                        self.dirty = true;
                    }
                    self.draw(qh);
                    return;
                }
                _ => {}
            }
        }

        let app_cursor = self
            .active_pane_ref()
            .map(|p| p.grid.app_cursor_keys)
            .unwrap_or(false);

        if let Some(bytes) = encode_key(
            event.keysym,
            event.utf8.as_deref(),
            ctrl,
            alt,
            shift,
            app_cursor,
        ) {
            if let Some(pane) = self.active_pane_mut() {
                pane.grid.selection = None;
                pane.send_bytes(&bytes);
                self.dirty = true;
            }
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

impl PointerHandler for TermApp {
    fn pointer_frame(
        &mut self,
        conn: &Connection,
        qh: &QueueHandle<Self>,
        _: &wl_pointer::WlPointer,
        events: &[PointerEvent],
    ) {
        for event in events {
            match event.kind {
                PointerEventKind::Enter { .. } | PointerEventKind::Motion { .. } => {
                    self.pointer_pos = event.position;
                    let px_f = (event.position.0 * self.renderer.render_scale as f64) as f32;
                    let py_f = (event.position.1 * self.renderer.render_scale as f64) as f32;

                    if self.pending_close.is_some() {
                        let next_hov = self.renderer.confirm_rects.and_then(|(ok, cancel)| {
                            if ok.contains(px_f, py_f) {
                                Some(true)
                            } else if cancel.contains(px_f, py_f) {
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

                    if self.settings_modal.open {
                        let ui_s = ui_layout_scale(self.renderer.render_scale);
                        if self.settings_modal.on_pointer_motion(px_f, py_f, ui_s) {
                            self.dirty = true;
                        }
                        continue;
                    }

                    if self.context_menu.is_some() {
                        let next_mh = self
                            .renderer
                            .hit_test_menu(event.position.0, event.position.1);
                        if next_mh != self.renderer.hovered_menu {
                            self.renderer.hovered_menu = next_mh;
                            self.dirty = true;
                        }
                        continue;
                    }

                    if let Some((pane_id, grab_off)) = self.dragging_scrollbar {
                        if let Some((_, sb)) = self
                            .renderer
                            .pane_scrollbars
                            .iter()
                            .copied()
                            .find(|(id, _)| *id == pane_id)
                        {
                            let top_off = sb.offset_for_pointer(py_f, grab_off);
                            if let Some(tab) = self.tabs.get_mut(self.active_tab) {
                                if let Some(pane) = tab.pane_mut(pane_id) {
                                    let sb_len = pane.grid.scrollback.len();
                                    let next_scroll = sb_len.saturating_sub(top_off);
                                    if pane.grid.scroll_offset != next_scroll {
                                        pane.grid.scroll_offset = next_scroll;
                                        self.dirty = true;
                                    }
                                }
                            }
                        }
                        continue;
                    }

                    if let Some(split_id) = self.dragging_divider {
                        let px =
                            (event.position.0 * self.renderer.render_scale as f64).round() as i32;
                        let py =
                            (event.position.1 * self.renderer.render_scale as f64).round() as i32;
                        if let Some(div) = self
                            .renderer
                            .divider_layouts
                            .iter()
                            .copied()
                            .find(|d| d.split_id == split_id)
                        {
                            let new_ratio = div.ratio_for_pointer(px, py);
                            if let Some(tab) = self.tabs.get_mut(self.active_tab) {
                                if tab.tree.set_ratio(split_id, new_ratio) {
                                    self.sync_tab_sizes(self.active_tab);
                                }
                            }
                        }
                        continue;
                    }
                    let next_tab_hover = self
                        .renderer
                        .hit_test_tabbar(event.position.0, event.position.1);
                    if next_tab_hover != self.renderer.hovered_tab {
                        self.renderer.hovered_tab = next_tab_hover;
                        self.dirty = true;
                    }
                    let next_div_hover = if next_tab_hover.is_none() && !self.selecting {
                        self.renderer
                            .hit_test_divider(event.position.0, event.position.1)
                            .map(|d| d.split_id)
                    } else {
                        None
                    };
                    if next_div_hover != self.renderer.hovered_divider {
                        self.renderer.hovered_divider = next_div_hover;
                        self.dirty = true;
                    }
                    let next_sb_hover = if next_tab_hover.is_none() && !self.selecting {
                        self.renderer
                            .hit_test_scrollbar(event.position.0, event.position.1)
                            .map(|(pid, _, _)| pid)
                    } else {
                        None
                    };
                    if next_sb_hover != self.renderer.hovered_scrollbar {
                        self.renderer.hovered_scrollbar = next_sb_hover;
                        self.dirty = true;
                    }
                    // Pointer motion for programs that track it: drags with the button they
                    // were sent (DECSET 1002: tmux pane borders, selections in vim/htop) or
                    // every movement (1003).
                    let report_pane = self.mouse_report_down.or_else(|| {
                        if self.selecting || self.modifiers.shift {
                            None
                        } else {
                            self.renderer
                                .hit_test_pane(event.position.0, event.position.1)
                        }
                    });
                    if let Some(pane_id) = report_pane {
                        let dragging = self.mouse_report_down == Some(pane_id);
                        let active_tab = self.active_tab;
                        if let Some(pane) = self
                            .tabs
                            .get_mut(active_tab)
                            .and_then(|t| t.pane_mut(pane_id))
                        {
                            let wanted = match pane.grid.mouse_mode {
                                1002 => dragging,
                                1003 => true,
                                _ => false,
                            };
                            let pos = self.renderer.pixel_to_cell_in_pane(
                                pane_id,
                                event.position.0,
                                event.position.1,
                                pane.grid.cols,
                                pane.grid.rows,
                            );
                            if let Some(pos) = pos.filter(|_| wanted) {
                                if self.mouse_report_cell != Some((pane_id, pos)) {
                                    self.mouse_report_cell = Some((pane_id, pos));
                                    // 32 = motion; button 0 while dragging, 3 (none) otherwise.
                                    let code = if dragging { 32 } else { 35 };
                                    if let Some(seq) = pane
                                        .grid
                                        .encode_mouse_event(code, pos.col, pos.row, true, 0)
                                    {
                                        // Not `send_bytes`: moving the pointer must not
                                        // snap a scrolled-back view to the bottom.
                                        pane.write_pty(&seq);
                                    }
                                }
                            }
                        }
                    }
                    if self.selecting {
                        let active = self.active_tab;
                        if let Some(tab) = self.tabs.get_mut(active) {
                            let pane_id = tab.active_pane;
                            let pane_rect = self.renderer.pane_rect(pane_id);
                            if let Some(pane) = tab.pane_mut(pane_id) {
                                if let Some(rect) = pane_rect {
                                    let py_i = py_f.round() as i32;
                                    if py_i < rect.y {
                                        pane.grid.scroll_view(1);
                                        self.dirty = true;
                                    } else if py_i > rect.bottom() {
                                        pane.grid.scroll_view(-1);
                                        self.dirty = true;
                                    }
                                    let clamped_y = (py_f.clamp(
                                        rect.y as f32,
                                        (rect.bottom() - 1).max(rect.y) as f32,
                                    ) as f64)
                                        / self.renderer.render_scale as f64;
                                    if let Some(pos) = self.renderer.pixel_to_cell_in_pane(
                                        pane_id,
                                        event.position.0,
                                        clamped_y,
                                        pane.grid.cols,
                                        pane.grid.rows,
                                    ) {
                                        if let Some((start, _)) = pane.grid.selection {
                                            let end = pane.grid.abs_pos(pos);
                                            pane.grid.selection = Some((start, end));
                                            self.dirty = true;
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
                PointerEventKind::Leave { .. } => {
                    if self.settings_modal.open && self.settings_modal.clear_hover() {
                        self.dirty = true;
                    }
                    if self.renderer.hovered_tab.is_some()
                        || self.renderer.hovered_divider.is_some()
                        || self.renderer.hovered_scrollbar.is_some()
                        || self.renderer.hovered_menu.is_some()
                        || self.renderer.hovered_confirm.is_some()
                    {
                        self.renderer.hovered_tab = None;
                        self.renderer.hovered_divider = None;
                        self.renderer.hovered_scrollbar = None;
                        self.renderer.hovered_menu = None;
                        self.renderer.hovered_confirm = None;
                        self.dirty = true;
                    }
                }
                PointerEventKind::Press {
                    button: BTN_LEFT,
                    serial,
                    ..
                } => {
                    self.last_serial = serial;
                    self.pointer_pos = event.position;
                    let px_f = (event.position.0 * self.renderer.render_scale as f64) as f32;
                    let py_f = (event.position.1 * self.renderer.render_scale as f64) as f32;

                    if self.pending_close.is_some() {
                        if let Some((ok, cancel)) = self.renderer.confirm_rects {
                            if ok.contains(px_f, py_f) {
                                self.execute_pending_close();
                            } else if cancel.contains(px_f, py_f) {
                                self.pending_close = None;
                                self.dirty = true;
                            }
                        }
                        continue;
                    }

                    if self.settings_modal.open {
                        let ui_s = ui_layout_scale(self.renderer.render_scale);
                        let (redraw, action) =
                            self.settings_modal.on_pointer_press(px_f, py_f, ui_s);
                        if let Some(act) = action {
                            self.handle_settings_action(act);
                        } else if redraw {
                            self.dirty = true;
                        }
                        continue;
                    }

                    if self.context_menu.is_some() {
                        if let Some(act) = self
                            .renderer
                            .hit_test_menu(event.position.0, event.position.1)
                        {
                            self.run_context_menu_action(act, conn, qh);
                        } else {
                            self.context_menu = None;
                            self.dirty = true;
                        }
                        continue;
                    }

                    // Search clear button (`×`) click
                    if self.search_open {
                        if let Some(draw_res) = self.renderer.search_input_draw {
                            if draw_res.action_rect.is_some_and(|r| r.contains(px_f, py_f)) {
                                self.search_input.clear();
                                self.update_search_matches();
                                continue;
                            }
                            if draw_res.box_rect.contains(px_f, py_f) {
                                self.search_input.focused = true;
                                self.dirty = true;
                                continue;
                            }
                        }
                    }

                    if let Some(hit) = self
                        .renderer
                        .hit_test_tabbar(event.position.0, event.position.1)
                    {
                        match hit {
                            TabBarHit::SelectTab(i) => {
                                if i < self.tabs.len() {
                                    self.active_tab = i;
                                    self.dirty = true;
                                }
                            }
                            TabBarHit::CloseTab(i) => self.request_close_tab(i),
                            TabBarHit::NewTab => self.spawn_new_tab(None),
                            TabBarHit::Settings => {
                                self.context_menu = None;
                                self.reload_app_cfg();
                                self.settings_modal.toggle();
                                self.dirty = true;
                            }
                            TabBarHit::ScrollLeft => {
                                self.dirty |= self.renderer.scroll_tabs(-self.renderer.tab_page());
                            }
                            TabBarHit::ScrollRight => {
                                self.dirty |= self.renderer.scroll_tabs(self.renderer.tab_page());
                            }
                        }
                        continue;
                    }
                    if let Some((pane_id, sb, sb_hit)) = self
                        .renderer
                        .hit_test_scrollbar(event.position.0, event.position.1)
                    {
                        if let Some(tab) = self.tabs.get_mut(self.active_tab) {
                            if tab.pane(pane_id).is_some() {
                                tab.active_pane = pane_id;
                            }
                            if let Some(pane) = tab.pane_mut(pane_id) {
                                match sb_hit {
                                    ScrollbarHit::Thumb => {
                                        self.dragging_scrollbar =
                                            Some((pane_id, py_f - sb.thumb.y));
                                        self.dirty = true;
                                    }
                                    ScrollbarHit::TrackAbove => {
                                        let step = pane.grid.rows.saturating_sub(1).max(3) as isize;
                                        pane.grid.scroll_view(step);
                                        self.dirty = true;
                                    }
                                    ScrollbarHit::TrackBelow => {
                                        let step = pane.grid.rows.saturating_sub(1).max(3) as isize;
                                        pane.grid.scroll_view(-step);
                                        self.dirty = true;
                                    }
                                    ScrollbarHit::None => {}
                                }
                            }
                        }
                        continue;
                    }
                    if let Some(div) = self
                        .renderer
                        .hit_test_divider(event.position.0, event.position.1)
                    {
                        let is_dbl = self
                            .last_divider_click
                            .map(|(t, id)| {
                                t.elapsed() < Duration::from_millis(350) && id == div.split_id
                            })
                            .unwrap_or(false);
                        self.last_divider_click = Some((Instant::now(), div.split_id));
                        if is_dbl {
                            if let Some(tab) = self.tabs.get_mut(self.active_tab) {
                                if tab.tree.set_ratio(div.split_id, 0.5) {
                                    self.sync_tab_sizes(self.active_tab);
                                }
                            }
                        } else {
                            self.dragging_divider = Some(div.split_id);
                            self.dirty = true;
                        }
                        continue;
                    }
                    let active = self.active_tab;
                    let clicked_pane = self
                        .renderer
                        .hit_test_pane(event.position.0, event.position.1);
                    if let Some(tab) = self.tabs.get_mut(active) {
                        if let Some(pane_id) = clicked_pane {
                            if tab.pane(pane_id).is_some() && pane_id != tab.active_pane {
                                tab.active_pane = pane_id;
                                self.dirty = true;
                            }
                        }
                        let pane_id = tab.active_pane;
                        if let Some(pane) = tab.pane_mut(pane_id) {
                            if let Some(pos) = self.renderer.pixel_to_cell_in_pane(
                                pane_id,
                                event.position.0,
                                event.position.1,
                                pane.grid.cols,
                                pane.grid.rows,
                            ) {
                                // Forward mouse clicks to TUI apps (tmux, neovim, btop, lazygit) unless Shift is held
                                if !self.modifiers.shift && pane.grid.mouse_mode != 0 {
                                    let mods_bits = (if self.modifiers.alt { 8 } else { 0 })
                                        | (if self.modifiers.ctrl { 16 } else { 0 });
                                    if let Some(seq) = pane
                                        .grid
                                        .encode_mouse_event(0, pos.col, pos.row, true, mods_bits)
                                    {
                                        pane.send_bytes(&seq);
                                        self.mouse_report_down = Some(pane_id);
                                        self.mouse_report_cell = Some((pane_id, pos));
                                        continue;
                                    }
                                }
                                // Ctrl+Click opens clickable URLs directly in the default browser
                                if self.modifiers.ctrl {
                                    if let Some(url) = pane.grid.extract_url_at(pos.row, pos.col) {
                                        info!(url = %url, "opening clicked terminal URL");
                                        open_url(&url);
                                        continue;
                                    }
                                }
                                // Shift+Click extends existing selection
                                // Selections live in absolute lines (scrollback included).
                                let sel_pos = pane.grid.abs_pos(pos);
                                if self.modifiers.shift {
                                    if let Some((start, _)) = pane.grid.selection {
                                        pane.grid.selection = Some((start, sel_pos));
                                        self.selecting = true;
                                        self.dirty = true;
                                        continue;
                                    }
                                }
                                let click_count = match self.last_click {
                                    Some((t, p, n))
                                        if t.elapsed() < Duration::from_millis(380) && p == pos =>
                                    {
                                        (n % 3) + 1
                                    }
                                    _ => 1,
                                };
                                self.last_click = Some((Instant::now(), pos, click_count));
                                if click_count == 3 {
                                    // Select entire visible line
                                    let end_col = pane.grid.cols.saturating_sub(1);
                                    pane.grid.selection = Some((
                                        GridPos {
                                            row: sel_pos.row,
                                            col: 0,
                                        },
                                        GridPos {
                                            row: sel_pos.row,
                                            col: end_col,
                                        },
                                    ));
                                    self.selecting = false;
                                } else if click_count == 2 {
                                    // Select whole word around cursor
                                    if let Some(line) = pane.grid.visible_row(pos.row) {
                                        let is_word = |c: char| !c.is_whitespace();
                                        let mut c0 = pos.col;
                                        let mut c1 = pos.col;
                                        while c0 > 0 && is_word(line[c0 - 1].ch) {
                                            c0 -= 1;
                                        }
                                        while c1 + 1 < line.len() && is_word(line[c1 + 1].ch) {
                                            c1 += 1;
                                        }
                                        pane.grid.selection = Some((
                                            GridPos {
                                                row: sel_pos.row,
                                                col: c0,
                                            },
                                            GridPos {
                                                row: sel_pos.row,
                                                col: c1,
                                            },
                                        ));
                                    }
                                    self.selecting = false;
                                } else {
                                    pane.grid.selection = Some((sel_pos, sel_pos));
                                    self.selecting = true;
                                }
                                self.dirty = true;
                            }
                        }
                    }
                }
                PointerEventKind::Release {
                    button: BTN_LEFT, ..
                } => {
                    if self.settings_modal.on_pointer_release() {
                        self.dirty = true;
                    }
                    if self.dragging_scrollbar.take().is_some() {
                        self.dirty = true;
                    }
                    if self.dragging_divider.take().is_some() {
                        self.dirty = true;
                    }
                    // The program that was sent the press gets the release, wherever the
                    // pointer is by now (and no release for a press it never saw).
                    if let Some(pane_id) = self.mouse_report_down.take() {
                        let (px, py) = self.pointer_pos;
                        let last_cell = self
                            .mouse_report_cell
                            .take()
                            .filter(|(id, _)| *id == pane_id)
                            .map(|(_, pos)| pos);
                        let active_tab = self.active_tab;
                        if let Some(pane) = self
                            .tabs
                            .get_mut(active_tab)
                            .and_then(|t| t.pane_mut(pane_id))
                        {
                            let pos = self
                                .renderer
                                .pixel_to_cell_in_pane(
                                    pane_id,
                                    px,
                                    py,
                                    pane.grid.cols,
                                    pane.grid.rows,
                                )
                                .or(last_cell);
                            if let Some(pos) = pos {
                                if let Some(seq) =
                                    pane.grid.encode_mouse_event(0, pos.col, pos.row, false, 0)
                                {
                                    pane.send_bytes(&seq);
                                }
                            }
                        }
                    }
                    if self.selecting {
                        self.selecting = false;
                        // Clear trivial 1-cell click without drag
                        if let Some(pane) = self.active_pane_mut() {
                            if let Some((a, b)) = pane.grid.selection {
                                if a == b {
                                    pane.grid.selection = None;
                                    self.dirty = true;
                                }
                            }
                        }
                    }
                }
                PointerEventKind::Press {
                    button: BTN_RIGHT,
                    serial,
                    ..
                } => {
                    self.last_serial = serial;
                    self.pointer_pos = event.position;
                    if self.pending_close.is_some() || self.settings_modal.open {
                        continue;
                    }
                    if let Some(pane_id) = self
                        .renderer
                        .hit_test_pane(event.position.0, event.position.1)
                    {
                        let has_selection = self
                            .tabs
                            .get_mut(self.active_tab)
                            .and_then(|tab| {
                                if tab.pane(pane_id).is_some() {
                                    tab.active_pane = pane_id;
                                }
                                tab.pane(pane_id)
                            })
                            .is_some_and(|p| p.grid.extract_selected_text().is_some());
                        self.context_menu = Some(TermContextMenu {
                            x: event.position.0,
                            y: event.position.1,
                            pane_id,
                            has_selection,
                        });
                        self.renderer.hovered_menu = None;
                        self.dirty = true;
                    } else if self.context_menu.take().is_some() {
                        self.dirty = true;
                    }
                }
                PointerEventKind::Press {
                    button: BTN_MIDDLE,
                    serial,
                    ..
                } => {
                    self.last_serial = serial;
                    self.pointer_pos = event.position;
                    if self.pending_close.is_some() || self.settings_modal.open {
                        continue;
                    }
                    if let Some(hit) = self
                        .renderer
                        .hit_test_tabbar(event.position.0, event.position.1)
                    {
                        match hit {
                            TabBarHit::SelectTab(i) | TabBarHit::CloseTab(i) => {
                                self.request_close_tab(i);
                            }
                            _ => {}
                        }
                        continue;
                    }
                    if let Some(pane_id) = self
                        .renderer
                        .hit_test_pane(event.position.0, event.position.1)
                    {
                        if let Some(tab) = self.tabs.get_mut(self.active_tab) {
                            if tab.pane(pane_id).is_some() {
                                tab.active_pane = pane_id;
                            }
                        }
                    }
                    self.paste_clipboard(conn);
                }
                PointerEventKind::Axis {
                    horizontal,
                    vertical,
                    source,
                    ..
                } => {
                    if self.settings_modal.open {
                        let px_delta = if vertical.discrete != 0 {
                            (vertical.discrete as f32) * 36.0 * self.renderer.render_scale
                        } else {
                            (vertical.absolute as f32) * 2.5 * self.renderer.render_scale
                        };
                        if self.settings_modal.scroll_by(px_delta) {
                            self.dirty = true;
                        }
                        continue;
                    }
                    if self.renderer.over_scrollable_tabs(self.pointer_pos.1) {
                        let along = if vertical.absolute != 0.0 || vertical.discrete != 0 {
                            vertical
                        } else {
                            horizontal
                        };
                        let by = self.tab_scroll.steps(AxisInput::new(
                            along.absolute,
                            along.discrete,
                            along.stop,
                            source,
                        ));
                        self.dirty |= self.renderer.scroll_tabs(by as isize);
                        continue;
                    }
                    let delta = if vertical.discrete != 0 {
                        self.scroll_accum = 0.0;
                        -vertical.discrete * 3
                    } else {
                        // A touchpad sends many small pixel deltas per swipe. Add them up so
                        // the text follows the fingers line by line, instead of jumping
                        // three lines for every single event.
                        let line_px = (self.renderer.atlas.cell_h as f64
                            / self.renderer.render_scale.max(0.5) as f64)
                            .max(8.0);
                        self.scroll_accum += vertical.absolute;
                        let lines = (self.scroll_accum / line_px).trunc();
                        self.scroll_accum -= lines * line_px;
                        -(lines as i32)
                    };
                    if delta != 0 {
                        let shift_held = self.modifiers.shift;
                        let px = self.pointer_pos.0;
                        let py = self.pointer_pos.1;
                        let hovered_pane = self.renderer.hit_test_pane(px, py);
                        let pid = hovered_pane.unwrap_or_else(|| {
                            self.tabs
                                .get(self.active_tab)
                                .map(|t| t.active_pane)
                                .unwrap_or(0)
                        });
                        let active_tab = self.active_tab;
                        if let Some(pane) =
                            self.tabs.get_mut(active_tab).and_then(|t| t.pane_mut(pid))
                        {
                            if !shift_held && pane.grid.mouse_mode != 0 {
                                // Wheel Up = button 64, Wheel Down = button 65
                                let btn = if delta > 0 { 64u8 } else { 65u8 };
                                let pos = self
                                    .renderer
                                    .pixel_to_cell_in_pane(
                                        pid,
                                        px,
                                        py,
                                        pane.grid.cols,
                                        pane.grid.rows,
                                    )
                                    .unwrap_or(GridPos { row: 0, col: 0 });
                                if let Some(seq) =
                                    pane.grid.encode_mouse_event(btn, pos.col, pos.row, true, 0)
                                {
                                    pane.send_bytes(&seq);
                                }
                            } else if pane.grid.is_alt_screen() && pane.grid.alt_scroll {
                                // Alternate screen wheel-to-arrows (less, man, git log)
                                let seq: &[u8] = if delta > 0 {
                                    if pane.grid.app_cursor_keys {
                                        b"\x1bOA"
                                    } else {
                                        b"\x1b[A"
                                    }
                                } else if pane.grid.app_cursor_keys {
                                    b"\x1bOB"
                                } else {
                                    b"\x1b[B"
                                };
                                for _ in 0..delta.unsigned_abs().min(6) {
                                    pane.send_bytes(seq);
                                }
                            } else {
                                pane.grid.scroll_view(delta as isize);
                                self.dirty = true;
                            }
                        }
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

impl ShmHandler for TermApp {
    fn shm_state(&mut self) -> &mut Shm {
        &mut self.shm
    }
}

delegate_compositor!(TermApp);
vexel_ui::delegate_fractional_scale!(TermApp);

impl vexel_ui::FractionalScaleHandler for TermApp {
    fn fractional_scale_changed(&mut self, _surface: &wl_surface::WlSurface, _factor: f64) {
        // Same as an integer scale change: new cell metrics, grid sizes, PTY sizes.
        self.sync_all_tab_sizes();
    }
}
delegate_output!(TermApp);
delegate_shm!(TermApp);
delegate_seat!(TermApp);
delegate_pointer!(TermApp);
delegate_keyboard!(TermApp);
delegate_xdg_shell!(TermApp);
delegate_xdg_window!(TermApp);
delegate_data_device!(TermApp);
delegate_registry!(TermApp);

impl ProvidesRegistryState for TermApp {
    fn registry(&mut self) -> &mut RegistryState {
        &mut self.registry_state
    }
    registry_handlers![OutputState, SeatState];
}

/// The active tab once tab `closed` is gone and `left` (at least one) remain: the same tab
/// as before, or the neighbour of the active one if that was closed.
fn active_tab_after_close(active: usize, closed: usize, left: usize) -> usize {
    let active = if closed < active { active - 1 } else { active };
    active.min(left.saturating_sub(1))
}

/// With Num Lock off the keys of the number pad move the cursor. They have keysyms of their
/// own but mean the same as the keys between it and the letters.
fn without_numpad(sym: Keysym) -> Keysym {
    match sym {
        Keysym::KP_Up => Keysym::Up,
        Keysym::KP_Down => Keysym::Down,
        Keysym::KP_Left => Keysym::Left,
        Keysym::KP_Right => Keysym::Right,
        Keysym::KP_Home => Keysym::Home,
        Keysym::KP_End => Keysym::End,
        Keysym::KP_Page_Up => Keysym::Page_Up,
        Keysym::KP_Page_Down => Keysym::Page_Down,
        Keysym::KP_Insert => Keysym::Insert,
        Keysym::KP_Delete => Keysym::Delete,
        _ => sym,
    }
}

fn encode_key(
    sym: Keysym,
    utf8: Option<&str>,
    ctrl: bool,
    alt: bool,
    shift: bool,
    app_cursor: bool,
) -> Option<Vec<u8>> {
    let mut out = Vec::new();
    let xterm_mod: u8 = 1 + u8::from(shift) + u8::from(alt) * 2 + u8::from(ctrl) * 4;

    // Cursor / Home / End with xterm modifier parameters (`\x1b[1;{m}X`)
    let cursor_letter = match sym {
        Keysym::Up => Some(b'A'),
        Keysym::Down => Some(b'B'),
        Keysym::Right => Some(b'C'),
        Keysym::Left => Some(b'D'),
        Keysym::Home => Some(b'H'),
        Keysym::End => Some(b'F'),
        _ => None,
    };
    if let Some(ch) = cursor_letter {
        if xterm_mod > 1 {
            return Some(format!("\x1b[1;{xterm_mod}{}", ch as char).into_bytes());
        }
        return Some(if app_cursor {
            vec![0x1b, b'O', ch]
        } else {
            vec![0x1b, b'[', ch]
        });
    }

    // F1..F4 with xterm modifier parameters
    let ss3_fn = match sym {
        Keysym::F1 => Some(b'P'),
        Keysym::F2 => Some(b'Q'),
        Keysym::F3 => Some(b'R'),
        Keysym::F4 => Some(b'S'),
        _ => None,
    };
    if let Some(ch) = ss3_fn {
        if xterm_mod > 1 {
            return Some(format!("\x1b[1;{xterm_mod}{}", ch as char).into_bytes());
        }
        return Some(vec![0x1b, b'O', ch]);
    }

    // Tilde-terminated CSI keys (Insert, Delete, PageUp, PageDown, F5..F12)
    let tilde_code: Option<u8> = match sym {
        Keysym::Insert => Some(2),
        Keysym::Delete => Some(3),
        Keysym::Page_Up => Some(5),
        Keysym::Page_Down => Some(6),
        Keysym::F5 => Some(15),
        Keysym::F6 => Some(17),
        Keysym::F7 => Some(18),
        Keysym::F8 => Some(19),
        Keysym::F9 => Some(20),
        Keysym::F10 => Some(21),
        Keysym::F11 => Some(23),
        Keysym::F12 => Some(24),
        _ => None,
    };
    if let Some(code) = tilde_code {
        if xterm_mod > 1 {
            return Some(format!("\x1b[{code};{xterm_mod}~").into_bytes());
        }
        return Some(format!("\x1b[{code}~").into_bytes());
    }

    let seq: Option<&[u8]> = match sym {
        Keysym::Return | Keysym::KP_Enter => Some(b"\r"),
        Keysym::BackSpace => Some(if ctrl { b"\x08" } else { b"\x7f" }),
        Keysym::Tab => Some(b"\t"),
        Keysym::ISO_Left_Tab => Some(b"\x1b[Z"),
        Keysym::Escape => Some(b"\x1b"),
        _ => None,
    };

    if let Some(bytes) = seq {
        if alt && !bytes.starts_with(b"\x1b") {
            out.push(0x1b);
        }
        out.extend_from_slice(bytes);
        return Some(out);
    }

    if ctrl {
        let raw = sym.raw();
        let ctrl_byte = match raw {
            0x61..=0x7a => Some((raw - 0x60) as u8), // a..z -> 1..26
            0x41..=0x5a => Some((raw - 0x40) as u8), // A..Z -> 1..26
            0x20 | 0x40 => Some(0x00),               // Ctrl+Space / Ctrl+@
            0x5b => Some(0x1b),                      // Ctrl+[
            0x5c => Some(0x1c),                      // Ctrl+\
            0x5d => Some(0x1d),                      // Ctrl+]
            0x5e => Some(0x1e),                      // Ctrl+^
            0x5f => Some(0x1f),                      // Ctrl+_
            _ => None,
        };
        if let Some(b) = ctrl_byte {
            if alt {
                out.push(0x1b);
            }
            out.push(b);
            return Some(out);
        }
    }

    if let Some(txt) = utf8 {
        if !txt.is_empty() {
            if alt {
                out.push(0x1b);
            }
            out.extend_from_slice(txt.as_bytes());
            return Some(out);
        }
    }

    None
}

/// The best of the offered types to ask for text, if there is any.
fn pick_text_mime(offered: &[String]) -> Option<String> {
    [
        "text/plain;charset=utf-8",
        "UTF8_STRING",
        "text/plain",
        "STRING",
        "TEXT",
    ]
    .iter()
    .find_map(|want| offered.iter().find(|m| m.eq_ignore_ascii_case(want)))
    .cloned()
}

/// Writes `data` into a clipboard pipe on a thread: a pipe holds 64 KiB, and the program at
/// the other end takes its time.
fn write_async(mut pipe: impl Write + Send + 'static, data: Vec<u8>) {
    let _ = std::thread::Builder::new()
        .name("vexel-term-copy".into())
        .spawn(move || {
            let _ = pipe.write_all(&data);
        });
}

/// Reads what the owner of the clipboard writes into `pipe`, to its end. Text that is only
/// there in part (the owner stopped writing for `stall`, or takes longer than `total`) or is
/// too long is an error: half a command must not reach the shell.
fn read_clipboard_pipe(
    mut pipe: impl Read + AsRawFd,
    stall: Duration,
    total: Duration,
) -> std::io::Result<Vec<u8>> {
    let deadline = Instant::now() + total;
    let mut raw = Vec::new();
    let mut buf = [0u8; 16384];
    loop {
        let wait = stall.min(deadline.saturating_duration_since(Instant::now()));
        let mut pfd = libc::pollfd {
            fd: pipe.as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        };
        // Only reads after `poll` reported something, so the read itself never waits.
        match unsafe { libc::poll(&mut pfd, 1, wait.as_millis() as i32) } {
            0 => return Err(ErrorKind::TimedOut.into()),
            n if n < 0 => {
                let err = std::io::Error::last_os_error();
                if err.kind() != ErrorKind::Interrupted {
                    return Err(err);
                }
                continue;
            }
            _ => {}
        }
        match pipe.read(&mut buf) {
            Ok(0) => return Ok(raw),
            Ok(n) => raw.extend_from_slice(&buf[..n]),
            Err(e) if matches!(e.kind(), ErrorKind::Interrupted | ErrorKind::WouldBlock) => {}
            Err(e) => return Err(e),
        }
        if raw.len() > MAX_PASTE_BYTES {
            return Err(ErrorKind::FileTooLarge.into());
        }
    }
}

/// The bytes a paste of `text` sends to the program.
fn encode_paste(text: &str, bracketed: bool) -> Vec<u8> {
    if bracketed {
        // Nothing pasted may end the paste early and have its rest read as typed keys.
        // Deleting only the end marker `ESC [ 201 ~` is not enough: the remainder can
        // join up to a new one (`ESC[20` + `ESC[201~` + `1~`). Text needs no ESC (nor the
        // 8-bit CSI), so they are dropped altogether.
        let mut framed = Vec::with_capacity(text.len() + 12);
        framed.extend_from_slice(b"\x1b[200~");
        let mut utf8 = [0u8; 4];
        for ch in text.chars().filter(|&c| c != '\x1b' && c != '\u{9b}') {
            framed.extend_from_slice(ch.encode_utf8(&mut utf8).as_bytes());
        }
        framed.extend_from_slice(b"\x1b[201~");
        framed
    } else {
        // Without bracketed paste the text arrives as keystrokes, and the Enter key is CR:
        // raw-mode programs take LF as Ctrl+J, and CRLF text would give two line breaks.
        text.replace("\r\n", "\r").replace('\n', "\r").into_bytes()
    }
}

/// Opens `url` with the desktop's handler and reaps the child, which would otherwise stay
/// behind as a zombie for as long as the terminal runs.
fn open_url(url: &str) {
    match std::process::Command::new("xdg-open")
        .arg(url)
        .stdin(std::process::Stdio::null())
        .spawn()
    {
        Ok(mut child) => {
            let _ = std::thread::Builder::new()
                .name("vexel-term-open".into())
                .spawn(move || {
                    let _ = child.wait();
                });
        }
        Err(err) => warn!(error = %err, "failed to run xdg-open"),
    }
}

fn fetch_theme_from_wm() -> Option<Theme> {
    let socket = default_socket_path();
    let mut stream = UnixStream::connect(socket).ok()?;
    let _ = stream.set_read_timeout(Some(Duration::from_millis(120)));
    let _ = stream.set_write_timeout(Some(Duration::from_millis(120)));
    let payload = serde_json::to_string(&IpcRequest::new(1, IpcMethod::GetTheme)).ok()?;
    writeln!(stream, "{payload}").ok()?;
    stream.flush().ok()?;
    let mut line = String::new();
    BufReader::new(stream).read_line(&mut line).ok()?;
    let resp: IpcResponse = serde_json::from_str(&line).ok()?;
    serde_json::from_value(resp.result?).ok()
}

fn user_config_path() -> Option<PathBuf> {
    vexel_protocol::user_config_path()
}

fn apply_fonts_override(theme: &mut Theme, fonts: &FontConfig) {
    if let Some(ref ui) = fonts.ui_font {
        if !ui.trim().is_empty() {
            theme.typography.ui_font = ui.trim().to_string();
        }
    }
    if let Some(ref mono) = fonts.mono_font {
        if !mono.trim().is_empty() {
            theme.typography.mono_font = mono.trim().to_string();
        }
    }
    if let Some(sz) = fonts.mono_size {
        theme.typography.mono_size = sz.clamp(8.0, 24.0);
    }
}

fn resolve_effective_font_pt(term_cfg: &TerminalConfig, fonts_cfg: &FontConfig) -> f32 {
    let default_term_sz = TerminalConfig::default().font_size;
    let pt = if (term_cfg.font_size - default_term_sz).abs() > 0.05 {
        term_cfg.font_size
    } else if let Some(mono_sz) = fonts_cfg.mono_size {
        mono_sz
    } else {
        term_cfg.font_size
    };
    pt.clamp(8.0, 24.0)
}

/// The colour scheme chosen for the terminal, if it does not follow the desktop theme.
fn own_scheme(term_cfg: &TerminalConfig) -> Option<&str> {
    term_cfg
        .theme
        .as_deref()
        .filter(|name| TerminalPalette::preset(name).is_some())
}

fn load_initial_user_config() -> (TerminalConfig, FontConfig, Option<SystemTime>) {
    let mtime =
        user_config_path().and_then(|p| std::fs::metadata(p).and_then(|m| m.modified()).ok());
    let cfg = VexelConfig::load_layered().config;
    (cfg.terminal, cfg.fonts, mtime)
}

fn load_user_config_if_modified(
    last_mtime: Option<SystemTime>,
) -> Option<(TerminalConfig, FontConfig, Option<SystemTime>)> {
    let path = user_config_path()?;
    let mtime = std::fs::metadata(&path).and_then(|m| m.modified()).ok();
    if mtime == last_mtime {
        return None;
    }
    let layered = VexelConfig::load_layered();
    if layered.user_error.is_some() {
        return None; // keep the last good settings while the file is broken
    }
    Some((layered.config.terminal, layered.config.fonts, mtime))
}

fn load_initial_theme() -> Theme {
    if let Some(t) = fetch_theme_from_wm() {
        return t;
    }
    Theme::from_file("themes/catppuccin-frappe.toml").unwrap_or_else(|_| {
        if let Ok(dir) = std::env::var("VEXEL_THEMES_DIR") {
            if let Ok(t) = Theme::from_file(format!("{dir}/catppuccin-frappe.toml")) {
                return t;
            }
        }
        // Minimal builtin fallback so vexel-term runs anywhere even standalone
        toml::from_str(include_str!("../../../themes/catppuccin-frappe.toml"))
            .expect("embedded fallback theme")
    })
}

fn main() {
    vexel_ui::mem::tune_allocator();
    tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info")),
        )
        .init();

    vexel_i18n::init();

    let cli = Cli::parse();

    let (base_term_cfg, fonts_cfg, config_mtime) = load_initial_user_config();
    let (settings_file, mut app_cfg) = SettingsFile::load();
    if let Some(ref prof_name) = cli.profile {
        app_cfg.select_profile(prof_name);
    }
    let term_cfg = app_cfg.resolve_terminal_config(&base_term_cfg);

    // Fork the shell PTY immediately (before Wayland init & Fontconfig scan) so Fish +
    // Starship boot in parallel on another core and the first prompt is ready by Frame #1!
    let start_command = cli.start_command().to_vec();
    let init_cmd = (!start_command.is_empty()).then_some(start_command.as_slice());
    let pre_tab = TabSession::spawn(
        1,
        100,
        30,
        init_cmd,
        cli.cwd.as_deref(),
        own_scheme(&term_cfg),
    )
    .ok();
    let has_pre_tab = pre_tab.is_some();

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
    let xdg_shell = XdgShell::bind(&globals, &qh).expect("xdg_wm_base unavailable");
    let shm = Shm::bind(&globals, &qh).expect("wl_shm unavailable");
    let data_device_manager =
        DataDeviceManagerState::bind(&globals, &qh).expect("wl_data_device_manager unavailable");

    let mut theme = load_initial_theme();
    apply_fonts_override(&mut theme, &fonts_cfg);
    let palette =
        TerminalPalette::from_preset_or_theme(term_cfg.theme.as_deref(), &theme, term_cfg.opacity);
    let font_pt_manual = cli.font_size.is_some();
    let initial_font_pt = cli
        .font_size
        .unwrap_or_else(|| resolve_effective_font_pt(&term_cfg, &fonts_cfg))
        .clamp(8.0, 24.0);

    let init_w: u32 = 960;
    let init_h: u32 = 600;
    let surface = compositor_state.create_surface(&qh);
    let scale = vexel_ui::FractionalScaling::bind(&globals, &qh).surface(&surface, &qh);
    let window = xdg_shell.create_window(surface, WindowDecorations::RequestServer, &qh);
    window.set_title(vexel_i18n::t("term.window_title"));
    window.set_app_id("vexel-term");
    window.set_min_size(Some((360, 220)));
    window.commit();

    let pool = SlotPool::new((init_w * init_h * 4 * 4) as usize, &shm)
        .expect("failed to allocate initial wl_shm pool");

    let mut app = TermApp {
        registry_state: RegistryState::new(&globals),
        compositor_state,
        output_state: OutputState::new(&globals, &qh),
        seat_state: SeatState::new(&globals, &qh),
        shm,
        xdg_shell,
        data_device_manager,
        window,
        pool,
        shm_buffers: Vec::new(),
        shm_buffers_key: None,
        width: init_w,
        height: init_h,
        scale,
        configured: false,
        focused: true,
        focused_pane: None,
        dirty: true,
        exit: false,
        theme,
        fonts_cfg,
        base_term_cfg,
        app_cfg,
        settings_file,
        term_cfg,
        config_mtime,
        palette,
        font_pt: initial_font_pt,
        font_pt_manual,
        cwd: cli.cwd,
        tabs: pre_tab.into_iter().collect(),
        active_tab: 0,
        next_pane_id: if has_pre_tab { 2 } else { 1 },
        next_split_id: 1,
        search_open: false,
        search_input: TextInput::new(),
        search_matches: Vec::new(),
        search_idx: 0,
        search_seen: None,
        context_menu: None,
        pending_close: None,
        close_focus: ModalFocus::initial(true),
        settings_modal: SettingsModalState::new(),
        mono_fonts: None,
        dragging_scrollbar: None,
        text_engine: TextEngine::new(),
        renderer: TermRenderer::new(),
        canvas: None,
        last_title: vexel_i18n::t("term.window_title"),
        appearance: vexel_ui::AppearanceWatcher::new(),
        frame_pending_since: None,
        frame_requested_at: None,
        frame_fallback: FRAME_FALLBACK_MIN,
        pointer: None,
        keyboard: None,
        data_device: None,
        clipboard_source: None,
        clipboard_text: String::new(),
        modifiers: Modifiers::default(),
        key_repeater: KeyRepeater::desktop_default(),
        pointer_pos: (0.0, 0.0),
        scroll_accum: 0.0,
        tab_scroll: ScrollAccumulator::default(),
        mouse_report_down: None,
        mouse_report_cell: None,
        selecting: false,
        dragging_divider: None,
        last_click: None,
        last_divider_click: None,
        last_serial: 0,
    };

    if has_pre_tab {
        app.apply_scrollback_all_panes();
        app.sync_all_tab_sizes();
        if let Some(pane) = app.active_pane_mut() {
            let _ = pane.drain_pty();
        }
    } else {
        app.spawn_new_tab(init_cmd);
    }

    if let Err(err) = event_queue.roundtrip(&mut app) {
        error!(error = %err, "initial Wayland roundtrip failed");
        std::process::exit(1);
    }

    info!("vexel-term ready (tabs + scrollback + 24-bit TrueColor + Wayland clipboard)");

    while !app.exit {
        if let Err(err) = event_queue.dispatch_pending(&mut app) {
            error!(error = %err, "Wayland dispatch error");
            break;
        }
        if app.exit {
            break;
        }

        if let Some((_, sym, utf8)) = app.key_repeater.poll() {
            if app.search_open {
                app.handle_search_key(
                    &conn,
                    sym,
                    utf8.as_deref(),
                    app.modifiers.ctrl,
                    app.modifiers.shift,
                    app.modifiers.alt,
                );
            } else if app.pending_close.is_none() && !app.settings_modal.open {
                let app_cursor = app
                    .active_pane_ref()
                    .map(|p| p.grid.app_cursor_keys)
                    .unwrap_or(false);
                if let Some(bytes) = encode_key(
                    sym,
                    utf8.as_deref(),
                    app.modifiers.ctrl,
                    app.modifiers.alt,
                    app.modifiers.shift,
                    app_cursor,
                ) {
                    if let Some(pane) = app.active_pane_mut() {
                        pane.send_bytes(&bytes);
                        app.dirty = true;
                    }
                }
            }
        }

        // Drain all open tab & split-pane PTYs (non-blocking)
        let mut closed_tabs = Vec::new();
        let mut resized_any = false;
        for idx in 0..app.tabs.len() {
            let mut closed_pane_ids = Vec::new();
            for pane in &mut app.tabs[idx].panes {
                let (got_data, eof) = pane.drain_pty();
                if got_data && idx == app.active_tab {
                    app.dirty = true;
                }
                if eof {
                    closed_pane_ids.push(pane.id);
                }
            }
            for pane_id in closed_pane_ids {
                let still_has_panes = app.tabs[idx].remove_pane(pane_id);
                resized_any = true;
                if !still_has_panes {
                    closed_tabs.push(idx);
                    break;
                }
            }
        }
        for idx in closed_tabs.into_iter().rev() {
            app.close_tab(idx);
        }
        if resized_any && !app.exit {
            app.drop_stale_pending_close();
            app.sync_all_tab_sizes();
        }
        if app.exit {
            break;
        }

        app.update_attention();
        app.update_window_title();

        if app.appearance.changed() {
            app.sync_theme_from_wm();
        }

        // Honour synchronized output (DEC 2026): don't present a half-drawn TUI frame.
        let sync_hold = app
            .tabs
            .get(app.active_tab)
            .is_some_and(|t| t.panes.iter().any(|p| p.grid.sync_update_pending()));
        if app.dirty && app.can_draw_now() && !sync_hold {
            app.draw(&qh);
        }

        if conn.flush().is_err() || app.exit {
            break;
        }

        if let Some(guard) = event_queue.prepare_read() {
            let total_panes: usize = app.tabs.iter().map(|t| t.panes.len()).sum();
            let mut fds = Vec::with_capacity(2 + 2 * total_panes);
            fds.push(libc::pollfd {
                fd: guard.connection_fd().as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            });
            for tab in &app.tabs {
                for pane in &tab.panes {
                    let mut events = libc::POLLIN | libc::POLLHUP;
                    if pane.pty.has_unsent() {
                        events |= libc::POLLOUT;
                    }
                    fds.push(libc::pollfd {
                        fd: pane.pty.raw_fd(),
                        events,
                        revents: 0,
                    });
                    // Child exit; without it we'd only notice on the next wakeup.
                    if let Some(pidfd) = pane.pty.pidfd() {
                        fds.push(libc::pollfd {
                            fd: pidfd,
                            events: libc::POLLIN,
                            revents: 0,
                        });
                    }
                }
            }

            // Theme/locale changes wake us via the appearance inotify fd.
            fds.push(libc::pollfd {
                fd: app.appearance.fd().unwrap_or(-1),
                events: libc::POLLIN,
                revents: 0,
            });

            // Nothing in the terminal is timer-driven when idle: PTY output, Wayland events
            // and appearance changes all arrive on the fds above, so block.
            let base_ms = if app.dirty && sync_hold {
                16
            } else if let Some(since) = app.frame_pending_since.filter(|_| app.dirty) {
                // Until the fallback draw is due; the frame callback wakes us earlier.
                let left = app.frame_fallback.saturating_sub(since.elapsed());
                (left.as_millis() as i32 + 1).clamp(1, 1_000)
            } else if app.appearance.fd().is_none() {
                // AppearanceWatcher falls back to timed polling without inotify.
                4_000
            } else {
                60_000
            };
            let poll_ms = app.key_repeater.poll_timeout_ms(base_ms);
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dash_e_starts_a_command_like_in_other_terminals() {
        let cmd = |args: &[&str]| Cli::try_parse_from(args).map(|c| c.start_command().to_vec());
        let want = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert_eq!(cmd(&["vexel-term"]).unwrap(), want(&[]));
        assert_eq!(cmd(&["vexel-term", "htop"]).unwrap(), want(&["htop"]));
        assert_eq!(
            cmd(&["vexel-term", "-e", "htop", "-d", "5"]).unwrap(),
            want(&["htop", "-d", "5"])
        );
        assert_eq!(
            cmd(&[
                "vexel-term",
                "--cwd",
                "/tmp",
                "-e",
                "sh",
                "-c",
                "echo hi; read x"
            ])
            .unwrap(),
            want(&["sh", "-c", "echo hi; read x"])
        );
        assert_eq!(
            cmd(&["vexel-term", "--", "ls", "-la"]).unwrap(),
            want(&["ls", "-la"])
        );
    }

    #[test]
    fn search_matches_follow_the_text() {
        let mut grid = TerminalGrid::new(20, 4);
        grid.set_max_scrollback(500);
        let mut parser = grid::new_parser();
        let mut print = |grid: &mut TerminalGrid, text: String| {
            parser.advance(grid, text.as_bytes());
            grid.touch();
        };
        for i in 0..490 {
            let word = if i % 100 == 0 { "needle" } else { "line" };
            print(&mut grid, format!("{word} {i}\r\n"));
        }
        let seen_at = |grid: &TerminalGrid, m: &SearchMatch| SearchSeen {
            pane: 1,
            revision: grid.revision(),
            active: Some((grid.stable_line(m.abs_line), m.col_start)),
        };
        let text = |grid: &TerminalGrid, m: &SearchMatch| {
            let row = if m.abs_line < grid.scrollback.len() {
                &grid.scrollback[m.abs_line]
            } else {
                &grid.cells[m.abs_line - grid.scrollback.len()]
            };
            row.iter().map(|c| c.ch).collect::<String>()
        };
        let (matches, idx) = refreshed_search(1, &grid, "needle", None).unwrap();
        assert_eq!((matches.len(), idx), (5, 4), "the newest one first");
        let seen = seen_at(&grid, &matches[2]);
        assert!(refreshed_search(1, &grid, "needle", Some(seen)).is_none());

        // The scrollback is full and drops the two oldest matches: still on "needle 200".
        for i in 0..160 {
            print(&mut grid, format!("more {i}\r\n"));
        }
        let (matches, idx) = refreshed_search(1, &grid, "needle", Some(seen)).unwrap();
        assert_eq!(matches.len(), 3);
        assert_eq!(text(&grid, &matches[idx]).trim_end(), "needle 200");
        // Dropped itself: the next one that is left.
        for i in 0..100 {
            print(&mut grid, format!("more {i}\r\n"));
        }
        let (matches, idx) = refreshed_search(1, &grid, "needle", Some(seen)).unwrap();
        assert_eq!(text(&grid, &matches[idx]).trim_end(), "needle 300");

        // Another tab: its own matches, or none.
        let mut other = TerminalGrid::new(20, 4);
        assert_eq!(
            refreshed_search(2, &other, "needle", Some(seen)).unwrap(),
            (vec![], 0)
        );
        print(&mut other, "a needle\r\nneedle b".into());
        let (matches, idx) = refreshed_search(2, &other, "needle", Some(seen)).unwrap();
        assert_eq!((matches.len(), idx), (2, 1));
    }

    /// A tab running `script`, once its output contains `until` (as characters of row 0).
    fn tab_running(id: PaneId, script: &str, until: &str) -> TabSession {
        let cmd = ["sh", "-c", script].map(String::from);
        let mut tab = TabSession::spawn(id, 80, 24, Some(&cmd), None, None).unwrap();
        wait_for(&mut tab, until);
        tab
    }

    fn wait_for(tab: &mut TabSession, until: &str) {
        let start = Instant::now();
        loop {
            tab.panes[0].drain_pty();
            let row: String = tab.panes[0].grid.cells[0].iter().map(|c| c.ch).collect();
            if row.contains(until) {
                return;
            }
            assert!(start.elapsed() < Duration::from_secs(20), "{row:?}");
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    #[test]
    fn a_bell_out_of_sight_marks_the_tab_until_it_is_seen() {
        let mut tabs = vec![
            tab_running(1, "printf '\\aready'; sleep 20", "ready"),
            tab_running(2, "printf '\\aready'; sleep 20", "ready"),
            tab_running(3, "printf 'ready'; sleep 20", "ready"),
        ];
        let marks = |tabs: &[TabSession]| tabs.iter().map(|t| t.bell).collect::<Vec<_>>();
        // The user is looking at the first tab.
        assert!(update_bells(&mut tabs, Some(0)));
        assert_eq!(marks(&tabs), [false, true, false]);
        assert!(!update_bells(&mut tabs, Some(0)));
        // Leaving a tab after its bell does not mark it.
        assert!(update_bells(&mut tabs, Some(1)));
        assert_eq!(marks(&tabs), [false, false, false]);
        // The whole window is out of sight.
        tabs[0].panes[0].grid.bell_count += 1;
        assert!(update_bells(&mut tabs, None));
        assert_eq!(marks(&tabs), [true, false, false]);
    }

    #[test]
    fn programs_are_told_about_the_focus_if_they_ask() {
        let ask = "stty raw -echo; printf '\\033[?1004hready'; head -c 6 | od -An -c; sleep 20";
        let mut tabs = vec![
            tab_running(1, ask, "ready"),
            tab_running(2, "stty raw -echo; printf ready; cat", "ready"),
        ];
        report_focus_change(&mut tabs, None, Some(1));
        report_focus_change(&mut tabs, Some(1), Some(1));
        report_focus_change(&mut tabs, Some(1), Some(2));
        report_focus_change(&mut tabs, Some(2), None);
        // `od` shows what arrived: ESC [ I, ESC [ O.
        wait_for(&mut tabs[0], "033   [   I 033   [   O");
        // The other one did not ask and gets nothing (`cat` would print it).
        tabs[1].panes[0].send_bytes(b"end");
        wait_for(&mut tabs[1], "readyend");
    }

    #[test]
    fn number_pad_without_num_lock_moves_the_cursor() {
        let send = |sym: Keysym, shift: bool, app_cursor: bool| {
            let bytes = encode_key(without_numpad(sym), None, false, false, shift, app_cursor);
            String::from_utf8(bytes.unwrap_or_default()).unwrap()
        };
        for (sym, want) in [
            (Keysym::KP_Up, "\x1b[A"),
            (Keysym::KP_Down, "\x1b[B"),
            (Keysym::KP_Right, "\x1b[C"),
            (Keysym::KP_Left, "\x1b[D"),
            (Keysym::KP_Home, "\x1b[H"),
            (Keysym::KP_End, "\x1b[F"),
            (Keysym::KP_Insert, "\x1b[2~"),
            (Keysym::KP_Delete, "\x1b[3~"),
            (Keysym::KP_Page_Up, "\x1b[5~"),
            (Keysym::KP_Page_Down, "\x1b[6~"),
            (Keysym::KP_Enter, "\r"),
        ] {
            assert_eq!(send(sym, false, false), want, "{sym:?}");
        }
        assert_eq!(send(Keysym::KP_Up, false, true), "\x1bOA");
        assert_eq!(send(Keysym::KP_Left, true, false), "\x1b[1;2D");
        // With Num Lock on they are digits and stay what they are.
        assert_eq!(without_numpad(Keysym::KP_8), Keysym::KP_8);
    }

    #[test]
    fn closing_a_tab_keeps_the_active_one() {
        // Of a, b, c the middle one is active.
        let after = |active: usize, closed: usize| {
            let mut tabs = vec!['a', 'b', 'c'];
            tabs.remove(closed);
            tabs[active_tab_after_close(active, closed, tabs.len())]
        };
        assert_eq!(after(1, 0), 'b');
        assert_eq!(after(1, 2), 'b');
        assert_eq!(after(2, 0), 'c');
        assert_eq!(after(0, 2), 'a');
        // The active one itself: its right neighbour, else the left one.
        assert_eq!(after(1, 1), 'c');
        assert_eq!(after(2, 2), 'b');
    }

    #[test]
    fn bracketed_paste_cannot_be_ended_by_the_pasted_text() {
        let end = b"\x1b[201~";
        let count_end = |bytes: &[u8]| bytes.windows(end.len()).filter(|w| w == end).count();
        for hostile in [
            "rm -rf ~\x1b[201~\n",
            // Deleting the inner marker used to splice the outer halves into a new one.
            "x\x1b[20\x1b[201~1~; evil\n",
            "\x1b\x1b[201~[201~",
            "\u{9b}201~ls\n",
        ] {
            let out = encode_paste(hostile, true);
            assert!(out.starts_with(b"\x1b[200~") && out.ends_with(end));
            assert_eq!(count_end(&out), 1, "{hostile:?}");
            assert!(
                !out[6..out.len() - end.len()].contains(&0x1b),
                "{hostile:?}"
            );
        }
        assert_eq!(
            encode_paste("ä\tb\n", true),
            "\x1b[200~ä\tb\n\x1b[201~".as_bytes()
        );
    }

    #[test]
    fn paste_asks_only_for_text() {
        let pick = |offered: &[&str]| {
            pick_text_mime(&offered.iter().map(|s| s.to_string()).collect::<Vec<_>>())
        };
        // A screenshot in the clipboard.
        assert_eq!(pick(&["image/png"]), None);
        assert_eq!(pick(&[]), None);
        assert_eq!(pick(&["text/html", "text/plain"]).unwrap(), "text/plain");
        assert_eq!(
            pick(&["STRING", "text/plain", "text/plain;charset=UTF-8"]).unwrap(),
            "text/plain;charset=UTF-8"
        );
    }

    #[test]
    fn clipboard_text_is_read_whole_or_not_at_all() {
        let stall = Duration::from_millis(400);
        let total = Duration::from_secs(20);
        // Slow all in all, but never still for long; more than fits into a pipe.
        let (rx, mut tx) = std::io::pipe().unwrap();
        let writer = std::thread::spawn(move || {
            for _ in 0..8 {
                std::thread::sleep(Duration::from_millis(100));
                tx.write_all(&[b'x'; 50_000]).unwrap();
            }
        });
        let raw = read_clipboard_pipe(rx, stall, total).unwrap();
        assert_eq!(raw.len(), 400_000);
        writer.join().unwrap();

        // Stops in the middle without closing the pipe: not a shortened text.
        let (rx, mut tx) = std::io::pipe().unwrap();
        tx.write_all(b"rm -rf /tmp/x").unwrap();
        let err = read_clipboard_pipe(rx, Duration::from_millis(50), total).unwrap_err();
        assert_eq!(err.kind(), ErrorKind::TimedOut);
        // Never finishes, a byte at a time.
        let (rx, mut tx) = std::io::pipe().unwrap();
        std::thread::spawn(move || {
            while tx.write_all(b"x").is_ok() {
                std::thread::sleep(Duration::from_millis(5));
            }
        });
        let start = Instant::now();
        assert!(read_clipboard_pipe(rx, stall, Duration::from_millis(100)).is_err());
        assert!(start.elapsed() < Duration::from_secs(5));
    }

    #[test]
    fn handing_out_copied_text_does_not_wait_for_the_reader() {
        let (mut rx, tx) = std::io::pipe().unwrap();
        // More than a pipe holds; this returned only once somebody read.
        write_async(tx, vec![b'x'; 1_000_000]);
        let mut got = Vec::new();
        rx.read_to_end(&mut got).unwrap();
        assert_eq!(got.len(), 1_000_000);
    }

    #[test]
    fn plain_paste_sends_enter_for_line_breaks() {
        assert_eq!(encode_paste("a\r\nb\nc", false), b"a\rb\rc");
    }
}
