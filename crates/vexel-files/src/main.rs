mod fs_ops;
mod network;
mod thumbs;
mod ui;

use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::os::fd::AsRawFd;
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, Sender};
use std::time::{Duration, Instant};

use clap::Parser;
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

use crate::fs_ops::{
    compress_to_tar_gz, copy_recursive, discover_sidebar_places, extract_archive, format_size,
    free_space_bytes, home_dir, is_archive_path, move_entry, move_to_trash, open_in_editor,
    open_terminal_in, open_with_default_app, permanent_delete, read_directory, search_recursive,
    unique_dest_path, FileEntry, SidebarPlace, SortColumn,
};
use crate::network::{
    discover_network_mounts, find_network_mount_for_path, load_bookmarks, parse_network_uri,
    save_bookmarks, spawn_discover_shares_task, spawn_mount_task, spawn_unmount_task,
    ConnectRequest, NetworkBookmark, NetworkEvent, NetworkMount, NetworkProtocol,
};
use crate::thumbs::ThumbnailCache;
use crate::ui::{
    ContextAction, ContextMenuEntry, ContextMenuState, FilesRenderer, InputMode, NetField,
    NetworkDialogState, PaneView, UiHit, ViewMode,
};

const BTN_LEFT: u32 = 0x110;
const BTN_RIGHT: u32 = 0x111;

#[derive(Debug, Parser)]
#[command(name = "vexel-files", about = "VEXEL DE Native High-Performance Wayland File Manager")]
struct Cli {
    /// Initial directory to open
    #[arg(default_value = "")]
    path: String,
}

#[derive(Debug, Clone)]
enum FileClipOp {
    Copy(PathBuf),
    Cut(PathBuf),
}

struct PaneState {
    dir: PathBuf,
    history_back: Vec<PathBuf>,
    history_fwd: Vec<PathBuf>,
    entries: Vec<FileEntry>,
    selected: usize,
    /// First visible row index (1 item per row in List mode; `grid_cols` items per row in Icons mode).
    scroll: usize,
    sort_col: SortColumn,
    sort_asc: bool,
    filter: String,
    error: Option<String>,
    view_mode: ViewMode,
}

impl PaneState {
    fn new(dir: PathBuf, show_hidden: bool, view_mode: ViewMode) -> Self {
        let mut p = Self {
            dir,
            history_back: Vec::new(),
            history_fwd: Vec::new(),
            entries: Vec::new(),
            selected: 0,
            scroll: 0,
            sort_col: SortColumn::Name,
            sort_asc: true,
            filter: String::new(),
            error: None,
            view_mode,
        };
        p.reload(show_hidden);
        p
    }

    fn reload(&mut self, show_hidden: bool) {
        let prev_name = self.entries.get(self.selected).map(|e| e.name.clone());
        match read_directory(
            &self.dir,
            show_hidden,
            &self.filter,
            self.sort_col,
            self.sort_asc,
        ) {
            Ok(list) => {
                self.entries = list;
                self.error = None;
                if let Some(name) = prev_name {
                    if let Some(idx) = self.entries.iter().position(|e| e.name == name) {
                        self.selected = idx;
                    } else {
                        self.selected = self.selected.min(self.entries.len().saturating_sub(1));
                    }
                } else {
                    self.selected = self.selected.min(self.entries.len().saturating_sub(1));
                }
            }
            Err(e) => {
                self.entries.clear();
                self.selected = 0;
                self.scroll = 0;
                self.error = Some(e);
            }
        }
    }

    fn navigate(&mut self, target: PathBuf, show_hidden: bool) {
        if !target.is_dir() {
            return;
        }
        if target != self.dir {
            self.history_back.push(self.dir.clone());
            self.history_fwd.clear();
            self.dir = target;
            self.selected = 0;
            self.scroll = 0;
            self.filter.clear();
        }
        self.reload(show_hidden);
    }

    fn go_back(&mut self, show_hidden: bool) {
        if let Some(prev) = self.history_back.pop() {
            self.history_fwd.push(self.dir.clone());
            self.dir = prev;
            self.selected = 0;
            self.scroll = 0;
            self.filter.clear();
            self.reload(show_hidden);
        }
    }

    fn go_forward(&mut self, show_hidden: bool) {
        if let Some(next) = self.history_fwd.pop() {
            self.history_back.push(self.dir.clone());
            self.dir = next;
            self.selected = 0;
            self.scroll = 0;
            self.filter.clear();
            self.reload(show_hidden);
        }
    }

    fn go_up(&mut self, show_hidden: bool) {
        if let Some(parent) = self.dir.parent().map(PathBuf::from) {
            let child_name = self
                .dir
                .file_name()
                .map(|n| n.to_string_lossy().into_owned());
            self.navigate(parent, show_hidden);
            if let Some(name) = child_name {
                if let Some(idx) = self.entries.iter().position(|e| e.name == name) {
                    self.selected = idx;
                }
            }
        }
    }

    fn ensure_selected_visible(&mut self, vis_rows: usize, cols: usize) {
        let cols = cols.max(1);
        if vis_rows == 0 || self.entries.is_empty() {
            self.scroll = 0;
            return;
        }
        let total_rows = self.entries.len().div_ceil(cols);
        let sel_row = self.selected / cols;
        if sel_row < self.scroll {
            self.scroll = sel_row;
        } else if sel_row >= self.scroll + vis_rows {
            self.scroll = sel_row + 1 - vis_rows;
        }
        let max_scroll = total_rows.saturating_sub(vis_rows);
        self.scroll = self.scroll.min(max_scroll);
    }

    fn tab_title(&self) -> String {
        self.dir
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "/".to_string())
    }
}

struct TabData {
    panes: [PaneState; 2],
    active_pane: usize,
    dual_pane: bool,
}

impl TabData {
    fn new(dir: PathBuf, show_hidden: bool, view_mode: ViewMode) -> Self {
        Self {
            panes: [
                PaneState::new(dir.clone(), show_hidden, view_mode),
                PaneState::new(dir, show_hidden, view_mode),
            ],
            active_pane: 0,
            dual_pane: false,
        }
    }

    fn active(&self) -> &PaneState {
        &self.panes[self.active_pane]
    }

    fn active_mut(&mut self) -> &mut PaneState {
        &mut self.panes[self.active_pane]
    }
}

enum ArchiveEvent {
    Extracted {
        dest_dir: PathBuf,
        result: Result<PathBuf, String>,
    },
    Compressed {
        dest_dir: PathBuf,
        result: Result<PathBuf, String>,
    },
}

struct FilesApp {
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
    frame_pending_since: Option<Instant>,
    exit: bool,

    theme: Theme,
    places: Vec<SidebarPlace>,
    net_mounts: Vec<NetworkMount>,
    net_bookmarks: Vec<NetworkBookmark>,
    tabs: Vec<TabData>,
    active_tab: usize,
    show_hidden: bool,
    thumbnails_enabled: bool,
    icon_scale: f32,

    thumbs: ThumbnailCache,
    net_tx: Sender<NetworkEvent>,
    net_rx: Receiver<NetworkEvent>,
    net_busy: bool,
    archive_tx: Sender<ArchiveEvent>,
    archive_rx: Receiver<ArchiveEvent>,
    archive_in_flight: usize,

    input_mode: InputMode,
    input_buf: String,
    clipboard: Option<FileClipOp>,
    context_menu: Option<ContextMenuState>,
    context_target: Option<PathBuf>,
    net_dialog: Option<NetworkDialogState>,
    status_msg: String,
    status_msg_until: Option<Instant>,
    free_space_str: String,
    last_title: String,
    last_theme_poll: Instant,
    last_mounts_poll: Instant,

    text_engine: TextEngine,
    renderer: FilesRenderer,
    canvas: Option<Canvas>,

    pointer: Option<wl_pointer::WlPointer>,
    keyboard: Option<wl_keyboard::WlKeyboard>,
    modifiers: Modifiers,
    key_repeater: KeyRepeater<(u32, Keysym, Option<String>)>,
    last_pointer_pos: (f64, f64),
    last_click: Option<(Instant, usize, usize)>,
    /// Active mouse drag-and-drop source: `(source_pane_idx, source_path, press_logical_pos)`
    drag_source: Option<(usize, PathBuf, (f64, f64))>,
}

impl FilesApp {
    fn active_pane_dims(&self) -> (usize, usize) {
        let p_idx = self.tab().active_pane;
        let vis = self.renderer.visible_rows_per_pane[p_idx].max(1);
        let cols = if self.tab().active().view_mode == ViewMode::Icons {
            self.renderer.grid_cols_per_pane[p_idx].max(1)
        } else {
            1
        };
        (vis, cols)
    }

    fn apply_net_dialog_key(&mut self, sym: Keysym, utf8: Option<&str>) -> bool {
        let Some(ref mut dlg) = self.net_dialog else {
            return false;
        };
        match sym {
            Keysym::BackSpace => {
                dlg.active_buf_mut().pop();
                dlg.error_msg = None;
                self.dirty = true;
                true
            }
            _ => {
                if let Some(txt) = utf8 {
                    let clean: String = txt.chars().filter(|c| !c.is_control()).collect();
                    if !clean.is_empty() {
                        dlg.active_buf_mut().push_str(&clean);
                        dlg.error_msg = None;
                        self.dirty = true;
                        return true;
                    }
                }
                false
            }
        }
    }

    fn apply_input_mode_key(&mut self, sym: Keysym, utf8: Option<&str>) -> bool {
        if self.input_mode == InputMode::None {
            return false;
        }
        match sym {
            Keysym::BackSpace => {
                self.input_buf.pop();
                if self.input_mode == InputMode::Filter {
                    let q = self.input_buf.clone();
                    let show = self.show_hidden;
                    let p = self.tab_mut().active_mut();
                    p.filter = q;
                    p.selected = 0;
                    p.scroll = 0;
                    p.reload(show);
                } else if self.input_mode == InputMode::RecursiveSearch {
                    self.run_recursive_search();
                }
                self.dirty = true;
                true
            }
            _ => {
                if let Some(txt) = utf8 {
                    let clean: String = txt.chars().filter(|c| !c.is_control()).collect();
                    if !clean.is_empty() {
                        self.input_buf.push_str(&clean);
                        if self.input_mode == InputMode::Filter {
                            let q = self.input_buf.clone();
                            let show = self.show_hidden;
                            let p = self.tab_mut().active_mut();
                            p.filter = q;
                            p.selected = 0;
                            p.scroll = 0;
                            p.reload(show);
                        } else if self.input_mode == InputMode::RecursiveSearch {
                            self.run_recursive_search();
                        }
                        self.dirty = true;
                        return true;
                    }
                }
                false
            }
        }
    }

    fn tab(&self) -> &TabData {
        &self.tabs[self.active_tab]
    }

    fn tab_mut(&mut self) -> &mut TabData {
        &mut self.tabs[self.active_tab]
    }

    fn set_status(&mut self, msg: impl Into<String>) {
        self.status_msg = msg.into();
        self.status_msg_until = Some(Instant::now() + Duration::from_secs(5));
        self.dirty = true;
    }

    fn refresh_free_space(&mut self) {
        let dir = self.tab().active().dir.clone();
        self.free_space_str = free_space_bytes(&dir)
            .map(format_size)
            .unwrap_or_else(|| "—".to_string());
    }

    fn refresh_mounts(&mut self) {
        let next_mounts = discover_network_mounts();
        let next_places = discover_sidebar_places();
        if next_mounts != self.net_mounts {
            self.net_mounts = next_mounts;
            self.dirty = true;
        }
        if next_places.len() != self.places.len()
            || next_places
                .iter()
                .zip(self.places.iter())
                .any(|(a, b)| a.path != b.path)
        {
            self.places = next_places;
            self.dirty = true;
        }
    }

    fn navigate_active(&mut self, target: PathBuf) {
        let show = self.show_hidden;
        let (vis, cols) = self.active_pane_dims();
        self.thumbs.bump_generation();
        let p = self.tab_mut().active_mut();
        p.navigate(target, show);
        p.ensure_selected_visible(vis, cols);
        self.refresh_free_space();
        self.dirty = true;
    }

    fn set_active_view_mode(&mut self, mode: ViewMode) {
        if self.tab().active().view_mode == mode {
            return;
        }
        self.tab_mut().active_mut().view_mode = mode;
        self.tab_mut().active_mut().scroll = 0;
        let (vis, cols) = self.active_pane_dims();
        self.tab_mut()
            .active_mut()
            .ensure_selected_visible(vis, cols);
        self.dirty = true;
    }

    fn adjust_zoom(&mut self, pane_idx: usize, dir: i32) {
        const MIN_SCALE: f32 = 0.65;
        const MAX_SCALE: f32 = 1.85;
        const STEP: f32 = 0.12;

        let p_idx = pane_idx.min(1);
        let cur_mode = self.tab().panes[p_idx].view_mode;

        if dir == 0 {
            self.icon_scale = 1.0;
            self.set_status(vexel_i18n::t("files.status.zoom_100"));
            return;
        }

        // Windows-Explorer-style smooth transition between List <-> Icons when zooming with Ctrl+Wheel / Ctrl+/-
        if cur_mode == ViewMode::List {
            if dir > 0 {
                self.tab_mut().panes[p_idx].view_mode = ViewMode::Icons;
                self.tab_mut().panes[p_idx].scroll = 0;
                self.icon_scale = 0.85;
                self.set_status(vexel_i18n::t("files.status.icon_view_85"));
            }
            return;
        }

        if dir < 0 && self.icon_scale <= MIN_SCALE + 0.02 {
            self.tab_mut().panes[p_idx].view_mode = ViewMode::List;
            self.tab_mut().panes[p_idx].scroll = 0;
            self.set_status(vexel_i18n::t("files.status.list_view"));
            return;
        }

        let next = (self.icon_scale + (dir as f32) * STEP).clamp(MIN_SCALE, MAX_SCALE);
        if (next - self.icon_scale).abs() > 0.001 {
            self.icon_scale = next;
            let pct = (self.icon_scale * 100.0).round() as i32;
            self.set_status(vexel_i18n::tf(
                "files.status.icon_zoom",
                &[("pct", &pct.to_string())],
            ));
        }
    }

    fn reload_active_tab(&mut self) {
        let show = self.show_hidden;
        let vis0 = self.renderer.visible_rows_per_pane[0];
        let cols0 = if self.tabs[self.active_tab].panes[0].view_mode == ViewMode::Icons {
            self.renderer.grid_cols_per_pane[0]
        } else {
            1
        };
        let vis1 = self.renderer.visible_rows_per_pane[1];
        let cols1 = if self.tabs[self.active_tab].panes[1].view_mode == ViewMode::Icons {
            self.renderer.grid_cols_per_pane[1]
        } else {
            1
        };
        let tab = &mut self.tabs[self.active_tab];
        tab.panes[0].reload(show);
        tab.panes[0].ensure_selected_visible(vis0, cols0);
        if tab.dual_pane {
            tab.panes[1].reload(show);
            tab.panes[1].ensure_selected_visible(vis1, cols1);
        }
        self.refresh_mounts();
        self.refresh_free_space();
        self.dirty = true;
    }

    fn open_selected_entry(&mut self) {
        let entry = {
            let p = self.tab().active();
            p.entries.get(p.selected).cloned()
        };
        let Some(entry) = entry else {
            return;
        };
        if entry.is_dir {
            self.navigate_active(entry.path);
        } else {
            open_with_default_app(&entry.path);
            self.set_status(vexel_i18n::tf("files.status.opened", &[("name", &entry.name)]));
        }
    }

    fn new_tab(&mut self) {
        let dir = self.tab().active().dir.clone();
        let mode = self.tab().active().view_mode;
        self.tabs.push(TabData::new(dir, self.show_hidden, mode));
        self.active_tab = self.tabs.len() - 1;
        self.refresh_free_space();
        self.dirty = true;
    }

    fn close_tab(&mut self, idx: usize) {
        if idx >= self.tabs.len() {
            return;
        }
        self.tabs.remove(idx);
        if self.tabs.is_empty() {
            self.exit = true;
            return;
        }
        if self.active_tab >= self.tabs.len() {
            self.active_tab = self.tabs.len() - 1;
        }
        self.refresh_free_space();
        self.dirty = true;
    }

    fn copy_or_move_to_other_pane(&mut self, is_move: bool) {
        if !self.tab().dual_pane {
            self.reload_active_tab();
            return;
        }
        let src_pane = self.tab().active_pane;
        let dst_pane = 1 - src_pane;
        let Some(entry) = self.tab().panes[src_pane]
            .entries
            .get(self.tab().panes[src_pane].selected)
            .cloned()
        else {
            return;
        };
        let dst_dir = self.tab().panes[dst_pane].dir.clone();
        let dst = unique_dest_path(&dst_dir, &entry.name);
        let res = if is_move {
            move_entry(&entry.path, &dst)
        } else {
            copy_recursive(&entry.path, &dst)
        };
        match res {
            Ok(()) => {
                self.reload_active_tab();
                let verb = if is_move {
                    vexel_i18n::t("files.status.moved")
                } else {
                    vexel_i18n::t("files.status.copied_verb")
                };
                self.set_status(format!("{verb}: {} → {}", entry.name, dst_dir.display()));
            }
            Err(e) => self.set_status(vexel_i18n::tf("files.status.error", &[("error", &e.to_string())])),
        }
    }

    fn paste_clipboard(&mut self) {
        let Some(op) = self.clipboard.clone() else {
            return;
        };
        let dst_dir = self.tab().active().dir.clone();
        let (src, is_cut) = match op {
            FileClipOp::Copy(p) => (p, false),
            FileClipOp::Cut(p) => (p, true),
        };
        let Some(name) = src.file_name().map(|n| n.to_string_lossy().into_owned()) else {
            return;
        };
        let dst = unique_dest_path(&dst_dir, &name);
        let res = if is_cut {
            move_entry(&src, &dst)
        } else {
            copy_recursive(&src, &dst)
        };
        match res {
            Ok(()) => {
                if is_cut {
                    self.clipboard = None;
                }
                self.reload_active_tab();
                let verb = if is_cut {
                    vexel_i18n::t("files.status.moved")
                } else {
                    vexel_i18n::t("files.status.pasted_verb")
                };
                self.set_status(format!("{verb}: {name}"));
            }
            Err(e) => self.set_status(vexel_i18n::tf("files.status.paste_failed", &[("error", &e.to_string())])),
        }
    }

    fn select_entry_by_name(&mut self, name: &str) {
        let (vis, cols) = self.active_pane_dims();
        let pane = self.tab_mut().active_mut();
        if let Some(idx) = pane.entries.iter().position(|e| e.name == name) {
            pane.selected = idx;
            pane.ensure_selected_visible(vis, cols);
        }
    }

    fn close_context_menu(&mut self) {
        if self.context_menu.take().is_some() {
            self.context_target = None;
            self.renderer.clear_context_menu();
            self.dirty = true;
        }
    }

    fn open_network_dialog(&mut self, dlg: NetworkDialogState) {
        self.close_context_menu();
        self.input_mode = InputMode::None;
        self.input_buf.clear();
        self.key_repeater.clear();
        self.net_dialog = Some(dlg);
        self.dirty = true;
    }

    fn close_network_dialog(&mut self) {
        if self.net_dialog.take().is_some() {
            self.renderer.clear_modal();
            self.key_repeater.clear();
            self.dirty = true;
        }
    }

    fn probe_network_dialog_shares(&mut self) {
        let Some(ref mut dlg) = self.net_dialog else {
            return;
        };
        let host = dlg.host.trim().to_string();
        if host.is_empty() {
            dlg.error_msg = Some("Bitte zuerst Server / IP eingeben.".into());
            self.dirty = true;
            return;
        }
        dlg.error_msg = None;
        dlg.busy_msg = Some(format!("Suche Freigaben auf {host} …"));
        let proto = dlg.protocol;
        let user = dlg.username.clone();
        let dom = dlg.domain.clone();
        let pass = dlg.password.clone();
        self.net_busy = true;
        spawn_discover_shares_task(proto, host, user, dom, pass, self.net_tx.clone());
        self.dirty = true;
    }

    fn submit_network_dialog(&mut self) {
        let Some(ref mut dlg) = self.net_dialog else {
            return;
        };
        let host = dlg.host.trim().to_string();
        let share = dlg.share.trim().to_string();
        if host.is_empty() {
            dlg.error_msg = Some("Bitte einen Server / IP angeben.".into());
            self.dirty = true;
            return;
        }
        if dlg.protocol == NetworkProtocol::Smb && share.is_empty() {
            // Auto-probe shares when user hits Enter with only host filled!
            self.probe_network_dialog_shares();
            return;
        }
        let req = ConnectRequest {
            protocol: dlg.protocol,
            host: host.clone(),
            share: share.clone(),
            subpath: dlg.subpath.clone(),
            username: dlg.username.trim().to_string(),
            domain: dlg.domain.trim().to_string(),
            password: dlg.password.clone(),
            save_bookmark: dlg.save_bookmark,
        };
        dlg.error_msg = None;
        dlg.busy_msg = Some(format!(
            "Verbinde mit {}://{host}/{share} …",
            dlg.protocol.badge().to_ascii_lowercase()
        ));
        self.net_busy = true;
        spawn_mount_task(req, self.net_tx.clone());
        self.dirty = true;
    }

    fn start_unmount_network(&mut self, idx: usize) {
        let Some(mnt) = self.net_mounts.get(idx).cloned() else {
            return;
        };
        // Move any open tab/pane out of the mountpoint so `umount` won't fail with EBUSY!
        let home = home_dir();
        let show = self.show_hidden;
        for tab in &mut self.tabs {
            for pane in &mut tab.panes {
                if pane.dir.starts_with(&mnt.mount_point) {
                    pane.navigate(home.clone(), show);
                }
            }
        }
        self.set_status(vexel_i18n::tf("files.status.unmounting", &[("label", &mnt.label)]));
        self.net_busy = true;
        spawn_unmount_task(mnt, self.net_tx.clone());
    }

    fn connect_bookmark(&mut self, idx: usize) {
        let Some(bm) = self.net_bookmarks.get(idx).cloned() else {
            return;
        };
        if bm.protocol == NetworkProtocol::Smb && !bm.username.is_empty() {
            // Prompt for password cleanly (never stored on disk!)
            let mut dlg = NetworkDialogState::new(NetworkProtocol::Smb);
            dlg.host = bm.host;
            dlg.share = bm.share;
            dlg.username = bm.username;
            dlg.domain = bm.domain;
            dlg.save_bookmark = true;
            dlg.active_field = NetField::Password;
            self.open_network_dialog(dlg);
        } else {
            self.set_status(vexel_i18n::tf("files.status.connecting", &[("uri", &bm.display_uri())]));
            self.net_busy = true;
            let req = ConnectRequest {
                protocol: bm.protocol,
                host: bm.host,
                share: bm.share,
                subpath: String::new(),
                username: bm.username,
                domain: bm.domain,
                password: String::new(),
                save_bookmark: false,
            };
            spawn_mount_task(req, self.net_tx.clone());
        }
    }

    fn drain_network_events(&mut self) {
        while let Ok(ev) = self.net_rx.try_recv() {
            self.net_busy = false;
            match ev {
                NetworkEvent::Mounted {
                    target_path,
                    label,
                    bookmark,
                } => {
                    if let Some(bm) = bookmark {
                        if !self.net_bookmarks.iter().any(|existing| {
                            existing.protocol == bm.protocol
                                && existing.host.eq_ignore_ascii_case(&bm.host)
                                && existing.share.eq_ignore_ascii_case(&bm.share)
                        }) {
                            self.net_bookmarks.push(bm);
                            save_bookmarks(&self.net_bookmarks);
                        }
                    }
                    self.close_network_dialog();
                    self.refresh_mounts();
                    self.navigate_active(target_path);
                    self.set_status(vexel_i18n::tf("files.status.connected", &[("label", &label)]));
                }
                NetworkEvent::MountError(err) => {
                    if let Some(ref mut dlg) = self.net_dialog {
                        dlg.busy_msg = None;
                        dlg.error_msg = Some(err.clone());
                        self.dirty = true;
                    } else {
                        self.set_status(err);
                    }
                }
                NetworkEvent::Unmounted { mount_point, label } => {
                    self.refresh_mounts();
                    let show = self.show_hidden;
                    let home = home_dir();
                    for tab in &mut self.tabs {
                        for pane in &mut tab.panes {
                            if pane.dir.starts_with(&mount_point) {
                                pane.navigate(home.clone(), show);
                            }
                        }
                    }
                    self.refresh_free_space();
                    self.set_status(vexel_i18n::tf("files.status.unmounted", &[("label", &label)]));
                }
                NetworkEvent::UnmountError(err) => {
                    self.set_status(err);
                }
                NetworkEvent::SharesDiscovered {
                    protocol,
                    host,
                    shares,
                } => {
                    if let Some(ref mut dlg) = self.net_dialog {
                        if dlg.protocol == protocol && dlg.host.trim().eq_ignore_ascii_case(&host) {
                            dlg.busy_msg = None;
                            dlg.error_msg = None;
                            if dlg.share.trim().is_empty() {
                                if let Some(first) = shares.first() {
                                    dlg.share = first.clone();
                                }
                            }
                            dlg.discovered_shares = shares;
                            self.dirty = true;
                        }
                    }
                }
                NetworkEvent::DiscoverError(err) => {
                    if let Some(ref mut dlg) = self.net_dialog {
                        dlg.busy_msg = None;
                        dlg.error_msg = Some(err);
                        self.dirty = true;
                    } else {
                        self.set_status(err);
                    }
                }
            }
        }
    }

    fn open_context_menu(
        &mut self,
        pane_idx: usize,
        row_idx: Option<usize>,
        logical_x: f64,
        logical_y: f64,
    ) {
        self.close_context_menu();
        if self.input_mode != InputMode::None {
            self.input_mode = InputMode::None;
            self.input_buf.clear();
        }

        let target_entry = {
            let tab = self.tab_mut();
            if pane_idx < 2 && (pane_idx == 0 || tab.dual_pane) {
                tab.active_pane = pane_idx;
            }
            if let Some(r) = row_idx {
                let pane = tab.active_mut();
                if r < pane.entries.len() {
                    pane.selected = r;
                    pane.entries.get(r).cloned()
                } else {
                    None
                }
            } else {
                None
            }
        };

        let has_clip = self.clipboard.is_some();
        let is_remote =
            find_network_mount_for_path(&self.tab().active().dir, &self.net_mounts).is_some();
        let item = |action: ContextAction,
                    label: &str,
                    shortcut: &'static str,
                    enabled: bool,
                    danger: bool| {
            ContextMenuEntry::Item {
                action,
                label: label.to_string(),
                shortcut,
                enabled,
                danger,
            }
        };

        let entries = if let Some(ref entry) = target_entry {
            self.context_target = Some(entry.path.clone());
            let mut v = Vec::with_capacity(18);
            v.push(item(ContextAction::Open, &vexel_i18n::t("files.ctx.open"), "Enter", true, false));
            if entry.is_dir {
                v.push(item(
                    ContextAction::OpenInNewTab,
                    &vexel_i18n::t("files.ctx.open_new_tab"),
                    "",
                    true,
                    false,
                ));
            } else {
                if is_archive_path(&entry.path) {
                    v.push(item(
                        ContextAction::ExtractArchive,
                        &vexel_i18n::t("files.ctx.extract_here"),
                        "Ctrl+E",
                        true,
                        false,
                    ));
                }
                v.push(item(
                    ContextAction::OpenInEditor,
                    &vexel_i18n::t("files.ctx.open_editor"),
                    "",
                    true,
                    false,
                ));
            }
            v.push(ContextMenuEntry::Separator);
            v.push(item(ContextAction::Copy, &vexel_i18n::t("files.ctx.copy"), "Ctrl+C", true, false));
            v.push(item(ContextAction::Cut, &vexel_i18n::t("files.ctx.cut"), "Ctrl+X", true, false));
            v.push(item(ContextAction::Paste, &vexel_i18n::t("files.ctx.paste"), "Ctrl+V", has_clip, false));
            v.push(item(ContextAction::Duplicate, &vexel_i18n::t("files.ctx.duplicate"), "", true, false));
            v.push(ContextMenuEntry::Separator);
            v.push(item(ContextAction::Rename, &vexel_i18n::t("files.ctx.rename"), "F2", true, false));
            v.push(item(ContextAction::CopyPath, &vexel_i18n::t("files.ctx.copy_path"), "", true, false));
            v.push(item(
                ContextAction::CompressTarGz,
                &vexel_i18n::t("files.ctx.compress_tgz"),
                "",
                true,
                false,
            ));
            if !is_remote {
                v.push(item(
                    ContextAction::Trash,
                    &vexel_i18n::t("files.ctx.trash"),
                    "Del",
                    true,
                    true,
                ));
            }
            v.push(item(
                ContextAction::PermanentDelete,
                &vexel_i18n::t("files.ctx.delete_permanent"),
                "Shift+Del",
                true,
                true,
            ));
            v.push(ContextMenuEntry::Separator);
            v.push(item(
                ContextAction::NewFolder,
                &vexel_i18n::t("files.ctx.new_folder"),
                "Ctrl+Shift+N",
                true,
                false,
            ));
            v.push(item(ContextAction::NewFile, &vexel_i18n::t("files.ctx.new_file"), "", true, false));
            let term_lbl = if entry.is_dir {
                vexel_i18n::t("files.ctx.terminal_in_folder")
            } else {
                vexel_i18n::t("files.ctx.terminal_here")
            };
            v.push(item(
                ContextAction::OpenTerminal,
                &term_lbl,
                "F4",
                true,
                false,
            ));
            v
        } else {
            self.context_target = None;
            let hidden_lbl = if self.show_hidden {
                vexel_i18n::t("files.ctx.hidden_checked")
            } else {
                vexel_i18n::t("files.ctx.hidden_unchecked")
            };
            let view_lbl = match self.tab().active().view_mode {
                ViewMode::List => vexel_i18n::t("files.ctx.icon_view"),
                ViewMode::Icons => vexel_i18n::t("files.ctx.list_view"),
            };
            let view_sc = match self.tab().active().view_mode {
                ViewMode::List => "Ctrl+2",
                ViewMode::Icons => "Ctrl+1",
            };
            let thumb_lbl = if self.thumbnails_enabled {
                vexel_i18n::t("files.ctx.thumbs_checked")
            } else {
                vexel_i18n::t("files.ctx.thumbs_unchecked")
            };
            vec![
                item(
                    ContextAction::NewFolder,
                    &vexel_i18n::t("files.ctx.new_folder"),
                    "Ctrl+Shift+N",
                    true,
                    false,
                ),
                item(ContextAction::NewFile, &vexel_i18n::t("files.ctx.new_file"), "", true, false),
                item(
                    ContextAction::RecursiveSearch,
                    &vexel_i18n::t("files.ctx.recursive_search"),
                    "Ctrl+Shift+F",
                    true,
                    false,
                ),
                item(ContextAction::Paste, &vexel_i18n::t("files.ctx.paste"), "Ctrl+V", has_clip, false),
                ContextMenuEntry::Separator,
                item(ContextAction::ToggleViewMode, &view_lbl, view_sc, true, false),
                item(ContextAction::ToggleThumbnails, &thumb_lbl, "", true, false),
                item(
                    ContextAction::OpenNetworkDialog,
                    &vexel_i18n::t("files.ctx.connect_network"),
                    "Ctrl+K",
                    true,
                    false,
                ),
                ContextMenuEntry::Separator,
                item(
                    ContextAction::OpenTerminal,
                    &vexel_i18n::t("files.ctx.terminal_here"),
                    "F4",
                    true,
                    false,
                ),
                item(ContextAction::CopyPath, &vexel_i18n::t("files.ctx.copy_folder_path"), "", true, false),
                item(ContextAction::ToggleHidden, &hidden_lbl, "Ctrl+H", true, false),
                item(ContextAction::Refresh, &vexel_i18n::t("files.ctx.refresh"), "Ctrl+R", true, false),
            ]
        };

        self.context_menu = Some(ContextMenuState {
            anchor_x: logical_x,
            anchor_y: logical_y,
            entries,
            selected: None,
        });
        self.refresh_free_space();
        self.dirty = true;
    }

    fn duplicate_selected(&mut self) {
        let Some(entry) = self
            .tab()
            .active()
            .entries
            .get(self.tab().active().selected)
            .cloned()
        else {
            return;
        };
        let dst_dir = self.tab().active().dir.clone();
        let dst = unique_dest_path(&dst_dir, &entry.name);
        let new_name = dst
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| entry.name.clone());
        match copy_recursive(&entry.path, &dst) {
            Ok(()) => {
                self.reload_active_tab();
                self.select_entry_by_name(&new_name);
                self.set_status(vexel_i18n::tf("files.status.duplicated", &[("name", &new_name)]));
            }
            Err(e) => self.set_status(vexel_i18n::tf("files.status.duplicate_failed", &[("error", &e.to_string())])),
        }
    }

    fn execute_context_action(&mut self, action: ContextAction) {
        let target = self.context_target.clone();
        self.close_context_menu();

        match action {
            ContextAction::Open => self.open_selected_entry(),
            ContextAction::OpenInNewTab => {
                let dir = target
                    .filter(|p| p.is_dir())
                    .unwrap_or_else(|| self.tab().active().dir.clone());
                let mode = self.tab().active().view_mode;
                self.tabs.push(TabData::new(dir, self.show_hidden, mode));
                self.active_tab = self.tabs.len() - 1;
                self.refresh_free_space();
                self.dirty = true;
            }
            ContextAction::OpenInEditor => {
                if let Some(entry) = self
                    .tab()
                    .active()
                    .entries
                    .get(self.tab().active().selected)
                    .cloned()
                {
                    if open_in_editor(&entry.path) {
                        self.set_status(vexel_i18n::tf("files.status.opened_in_edit", &[("name", &entry.name)]));
                    } else {
                        self.set_status(vexel_i18n::t("files.status.edit_not_found"));
                    }
                }
            }
            ContextAction::Copy => {
                if let Some(e) = self
                    .tab()
                    .active()
                    .entries
                    .get(self.tab().active().selected)
                    .cloned()
                {
                    self.clipboard = Some(FileClipOp::Copy(e.path));
                    self.set_status(vexel_i18n::tf("files.status.copied", &[("name", &e.name)]));
                }
            }
            ContextAction::Cut => {
                if let Some(e) = self
                    .tab()
                    .active()
                    .entries
                    .get(self.tab().active().selected)
                    .cloned()
                {
                    self.clipboard = Some(FileClipOp::Cut(e.path));
                    self.set_status(vexel_i18n::tf("files.status.cut", &[("name", &e.name)]));
                }
            }
            ContextAction::Paste => self.paste_clipboard(),
            ContextAction::Duplicate => self.duplicate_selected(),
            ContextAction::Rename => {
                if let Some(name) = self
                    .tab()
                    .active()
                    .entries
                    .get(self.tab().active().selected)
                    .map(|e| e.name.clone())
                {
                    self.input_mode = InputMode::Rename;
                    self.input_buf = name;
                    self.dirty = true;
                }
            }
            ContextAction::CopyPath => {
                let p = target.unwrap_or_else(|| self.tab().active().dir.clone());
                let path_str = p.to_string_lossy().into_owned();
                if set_wm_clipboard_text(&path_str) {
                    self.set_status(vexel_i18n::tf("files.status.path_copied", &[("path", &path_str)]));
                } else {
                    self.set_status(vexel_i18n::tf("files.status.clipboard_unavailable", &[("path", &path_str)]));
                }
            }
            ContextAction::ExtractArchive => self.extract_selected_archive(),
            ContextAction::CompressTarGz => self.compress_selected_tar_gz(),
            ContextAction::RecursiveSearch => {
                self.input_mode = InputMode::RecursiveSearch;
                self.input_buf.clear();
                self.dirty = true;
            }
            ContextAction::Trash => self.trash_selected(),
            ContextAction::PermanentDelete => self.permanent_delete_selected(),
            ContextAction::NewFolder => {
                self.input_mode = InputMode::NewFolder;
                self.input_buf.clear();
                self.dirty = true;
            }
            ContextAction::NewFile => {
                self.input_mode = InputMode::NewFile;
                self.input_buf.clear();
                self.dirty = true;
            }
            ContextAction::OpenTerminal => {
                let dir = target
                    .filter(|p| p.is_dir())
                    .unwrap_or_else(|| self.tab().active().dir.clone());
                open_terminal_in(&dir);
                self.set_status(vexel_i18n::tf("files.status.terminal_started", &[("dir", &dir.display().to_string())]));
            }
            ContextAction::ToggleViewMode => {
                let next = match self.tab().active().view_mode {
                    ViewMode::List => ViewMode::Icons,
                    ViewMode::Icons => ViewMode::List,
                };
                self.set_active_view_mode(next);
            }
            ContextAction::ToggleThumbnails => {
                self.thumbnails_enabled = !self.thumbnails_enabled;
                if !self.thumbnails_enabled {
                    self.thumbs.bump_generation();
                }
                self.set_status(if self.thumbnails_enabled {
                    vexel_i18n::t("files.status.thumbs_on")
                } else {
                    vexel_i18n::t("files.status.thumbs_off")
                });
            }
            ContextAction::OpenNetworkDialog => {
                self.open_network_dialog(NetworkDialogState::new(NetworkProtocol::Smb));
            }
            ContextAction::ToggleHidden => {
                self.show_hidden = !self.show_hidden;
                self.reload_active_tab();
            }
            ContextAction::Refresh => {
                self.thumbs.clear();
                self.reload_active_tab();
                self.set_status(vexel_i18n::t("files.status.refreshed"));
            }
        }
    }

    fn trash_selected(&mut self) {
        let Some(entry) = self
            .tab()
            .active()
            .entries
            .get(self.tab().active().selected)
            .cloned()
        else {
            return;
        };
        if find_network_mount_for_path(&entry.path, &self.net_mounts).is_some() {
            self.set_status(vexel_i18n::t("files.status.remote_delete_hint"));
            return;
        }
        match move_to_trash(&entry.path) {
            Ok(_) => {
                self.reload_active_tab();
                self.set_status(vexel_i18n::tf("files.status.trashed", &[("name", &entry.name)]));
            }
            Err(e) => self.set_status(e),
        }
    }

    fn permanent_delete_selected(&mut self) {
        let Some(entry) = self
            .tab()
            .active()
            .entries
            .get(self.tab().active().selected)
            .cloned()
        else {
            return;
        };
        match permanent_delete(&entry.path) {
            Ok(()) => {
                self.reload_active_tab();
                self.set_status(vexel_i18n::tf("files.status.deleted_permanent", &[("name", &entry.name)]));
            }
            Err(e) => self.set_status(e),
        }
    }

    fn submit_input_mode(&mut self) {
        let text = self.input_buf.trim().to_string();
        let mode = self.input_mode;
        self.input_mode = InputMode::None;
        self.input_buf.clear();

        match mode {
            InputMode::PathEdit => {
                // Support smb://..., \\host\share, nfs://host/export, host:/export directly in address bar!
                if let Some(parsed) = parse_network_uri(&text) {
                    if parsed.share.is_empty() {
                        let mut dlg = NetworkDialogState::new(parsed.protocol);
                        dlg.host = parsed.host;
                        dlg.username = parsed.username;
                        dlg.domain = parsed.domain;
                        dlg.active_field = NetField::Share;
                        self.open_network_dialog(dlg);
                        self.probe_network_dialog_shares();
                    } else if parsed.protocol == NetworkProtocol::Smb && !parsed.username.is_empty()
                    {
                        let mut dlg = NetworkDialogState::new(NetworkProtocol::Smb);
                        dlg.host = parsed.host;
                        dlg.share = parsed.share;
                        dlg.subpath = parsed.subpath;
                        dlg.username = parsed.username;
                        dlg.domain = parsed.domain;
                        dlg.active_field = NetField::Password;
                        self.open_network_dialog(dlg);
                    } else {
                        self.set_status(vexel_i18n::tf("files.status.connecting", &[("uri", &text)]));
                        self.net_busy = true;
                        let req = ConnectRequest {
                            protocol: parsed.protocol,
                            host: parsed.host,
                            share: parsed.share,
                            subpath: parsed.subpath,
                            username: parsed.username,
                            domain: parsed.domain,
                            password: String::new(),
                            save_bookmark: true,
                        };
                        spawn_mount_task(req, self.net_tx.clone());
                    }
                    self.dirty = true;
                    return;
                }

                let expanded = if text == "~" {
                    home_dir()
                } else if let Some(rest) = text.strip_prefix("~/") {
                    home_dir().join(rest)
                } else {
                    PathBuf::from(&text)
                };
                if expanded.is_dir() {
                    self.navigate_active(expanded);
                } else {
                    self.set_status(vexel_i18n::tf("files.status.path_not_found", &[("path", &text)]));
                }
            }
            InputMode::NewFolder => {
                if !text.is_empty() && !text.contains('/') {
                    let dst = self.tab().active().dir.join(&text);
                    match fs::create_dir(&dst) {
                        Ok(()) => {
                            self.reload_active_tab();
                            self.select_entry_by_name(&text);
                            self.set_status(vexel_i18n::tf("files.status.folder_created", &[("name", &text)]));
                        }
                        Err(e) => self.set_status(vexel_i18n::tf("files.status.folder_error", &[("error", &e.to_string())])),
                    }
                }
            }
            InputMode::NewFile => {
                if !text.is_empty() && !text.contains('/') {
                    let dst = self.tab().active().dir.join(&text);
                    if dst.exists() {
                        self.set_status(vexel_i18n::tf("files.status.already_exists", &[("name", &text)]));
                    } else {
                        match fs::File::create(&dst) {
                            Ok(_) => {
                                self.reload_active_tab();
                                self.select_entry_by_name(&text);
                                self.set_status(vexel_i18n::tf("files.status.file_created", &[("name", &text)]));
                            }
                            Err(e) => self.set_status(vexel_i18n::tf("files.status.file_error", &[("error", &e.to_string())])),
                        }
                    }
                }
            }
            InputMode::Rename => {
                if !text.is_empty() && !text.contains('/') {
                    if let Some(entry) = self
                        .tab()
                        .active()
                        .entries
                        .get(self.tab().active().selected)
                        .cloned()
                    {
                        let dst = self.tab().active().dir.join(&text);
                        match fs::rename(&entry.path, &dst) {
                            Ok(()) => {
                                self.reload_active_tab();
                                self.select_entry_by_name(&text);
                                self.set_status(vexel_i18n::tf("files.status.renamed", &[("old", &entry.name), ("new", &text)]));
                            }
                            Err(e) => self.set_status(vexel_i18n::tf("files.status.rename_error", &[("error", &e.to_string())])),
                        }
                    }
                }
            }
            InputMode::Filter | InputMode::RecursiveSearch | InputMode::None => {}
        }
        self.dirty = true;
    }

    fn run_recursive_search(&mut self) {
        let q = self.input_buf.trim().to_string();
        let show = self.show_hidden;
        if q.is_empty() {
            let p = self.tab_mut().active_mut();
            p.reload(show);
        } else {
            let root = self.tab().active().dir.clone();
            let hits = search_recursive(&root, &q, show, 300);
            let count = hits.len();
            let p = self.tab_mut().active_mut();
            p.entries = hits;
            p.selected = 0;
            p.scroll = 0;
            self.set_status(vexel_i18n::tf(
                "files.status.search_results",
                &[("query", &q), ("count", &count.to_string())],
            ));
        }
    }

    fn extract_selected_archive(&mut self) {
        let Some(entry) = self
            .tab()
            .active()
            .entries
            .get(self.tab().active().selected)
            .cloned()
        else {
            return;
        };
        if entry.is_dir || !is_archive_path(&entry.path) {
            self.set_status(vexel_i18n::t("files.status.no_archive_selected"));
            return;
        }
        let dest_dir = self.tab().active().dir.clone();
        let archive_path = entry.path.clone();
        let name = entry.name.clone();
        self.archive_in_flight += 1;
        self.status_msg = vexel_i18n::tf("files.status.extracting", &[("name", &name)]);
        self.status_msg_until = None;
        self.dirty = true;

        let tx = self.archive_tx.clone();
        let _ = std::thread::Builder::new()
            .name("vexel-extract".into())
            .spawn(move || {
                let result = extract_archive(&archive_path, &dest_dir);
                let _ = tx.send(ArchiveEvent::Extracted { dest_dir, result });
            });
    }

    fn compress_selected_tar_gz(&mut self) {
        let Some(entry) = self
            .tab()
            .active()
            .entries
            .get(self.tab().active().selected)
            .cloned()
        else {
            return;
        };
        let dest_dir = self.tab().active().dir.clone();
        let src_path = entry.path.clone();
        let name = entry.name.clone();
        self.archive_in_flight += 1;
        self.status_msg = vexel_i18n::tf("files.status.archiving", &[("name", &name)]);
        self.status_msg_until = None;
        self.dirty = true;

        let tx = self.archive_tx.clone();
        let _ = std::thread::Builder::new()
            .name("vexel-compress".into())
            .spawn(move || {
                let result = compress_to_tar_gz(&src_path, &dest_dir);
                let _ = tx.send(ArchiveEvent::Compressed { dest_dir, result });
            });
    }

    fn reload_panes_in_dir(&mut self, dir: &Path) {
        let show = self.show_hidden;
        for tab in &mut self.tabs {
            for pane in &mut tab.panes {
                if pane.dir == dir {
                    pane.reload(show);
                }
            }
        }
        self.refresh_free_space();
        self.dirty = true;
    }

    fn drain_archive_events(&mut self) {
        while let Ok(ev) = self.archive_rx.try_recv() {
            self.archive_in_flight = self.archive_in_flight.saturating_sub(1);
            match ev {
                ArchiveEvent::Extracted { dest_dir, result } => match result {
                    Ok(out_dir) => {
                        self.reload_panes_in_dir(&dest_dir);
                        let out_name = out_dir
                            .file_name()
                            .and_then(|n| n.to_str())
                            .unwrap_or("")
                            .to_string();
                        if self.tab().active().dir == dest_dir && !out_name.is_empty() {
                            self.select_entry_by_name(&out_name);
                        }
                        self.set_status(vexel_i18n::tf("files.status.extracted_to", &[("name", &out_name)]));
                    }
                    Err(e) => self.set_status(e),
                },
                ArchiveEvent::Compressed { dest_dir, result } => match result {
                    Ok(out_file) => {
                        self.reload_panes_in_dir(&dest_dir);
                        let out_name = out_file
                            .file_name()
                            .and_then(|n| n.to_str())
                            .unwrap_or("")
                            .to_string();
                        if self.tab().active().dir == dest_dir && !out_name.is_empty() {
                            self.select_entry_by_name(&out_name);
                        }
                        self.set_status(vexel_i18n::tf("files.status.archive_created", &[("name", &out_name)]));
                    }
                    Err(e) => self.set_status(e),
                },
            }
        }
    }

    fn complete_drag_drop(&mut self, src_pane: usize, src_path: PathBuf, dst_dir: PathBuf, is_copy: bool) {
        if src_path == dst_dir || src_path.parent() == Some(dst_dir.as_path()) {
            return;
        }
        if dst_dir.starts_with(&src_path) {
            self.set_status(vexel_i18n::t("files.status.cannot_move_into_self"));
            return;
        }
        let Some(name) = src_path.file_name().and_then(|n| n.to_str()) else {
            return;
        };
        let dest = unique_dest_path(&dst_dir, name);
        let res = if is_copy {
            copy_recursive(&src_path, &dest)
        } else {
            move_entry(&src_path, &dest)
        };
        let _ = src_pane;
        match res {
            Ok(()) => {
                self.reload_active_tab();
                let verb = if is_copy {
                    vexel_i18n::t("files.status.copied_verb")
                } else {
                    vexel_i18n::t("files.status.moved")
                };
                self.set_status(format!(
                    "{}: {} -> {}",
                    verb,
                    name,
                    dst_dir.file_name().and_then(|n| n.to_str()).unwrap_or("")
                ));
            }
            Err(e) => self.set_status(vexel_i18n::tf("files.status.dnd_error", &[("error", &e.to_string())])),
        }
    }

    fn apply_navigation_key(&mut self, sym: Keysym) -> bool {
        let (vis, cols) = self.active_pane_dims();
        let is_icons = self.tab().active().view_mode == ViewMode::Icons;
        let p = self.tab_mut().active_mut();
        let len = p.entries.len();
        if len == 0 {
            return false;
        }
        let prev = p.selected;
        match sym {
            Keysym::Left if is_icons => {
                p.selected = p.selected.saturating_sub(1);
            }
            Keysym::Right if is_icons => {
                if p.selected + 1 < len {
                    p.selected += 1;
                }
            }
            Keysym::Up => {
                p.selected = p.selected.saturating_sub(cols);
            }
            Keysym::Down => {
                p.selected = (p.selected + cols).min(len - 1);
            }
            Keysym::Page_Up => {
                p.selected = p.selected.saturating_sub((vis * cols).max(4));
            }
            Keysym::Page_Down => {
                p.selected = (p.selected + (vis * cols).max(4)).min(len - 1);
            }
            Keysym::Home => {
                p.selected = 0;
            }
            Keysym::End => {
                p.selected = len - 1;
            }
            _ => return false,
        }
        if p.selected != prev {
            p.ensure_selected_visible(vis, cols);
            self.dirty = true;
            true
        } else {
            false
        }
    }

    fn update_title(&mut self) {
        let dir_name = self.tab().active().tab_title();
        let title = format!("VEXEL Files — {dir_name}");
        if title != self.last_title {
            self.last_title = title.clone();
            self.window.set_title(title);
        }
    }

    fn sync_theme_from_wm(&mut self) {
        if let Some(theme) = fetch_theme_from_wm() {
            if theme.meta.id != self.theme.meta.id {
                self.theme = theme;
                self.dirty = true;
            }
        }
    }

    fn can_draw_now(&self) -> bool {
        match self.frame_pending_since {
            None => true,
            Some(since) => since.elapsed() >= Duration::from_millis(34),
        }
    }

    fn draw(&mut self, qh: &QueueHandle<Self>) {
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
            wl_shm::Format::Xrgb8888,
        ) else {
            warn!("failed to allocate wl_shm buffer for vexel-files");
            return;
        };

        let needs_new = self
            .canvas
            .as_ref()
            .map(|c| c.width() != phys_w || c.height() != phys_h)
            .unwrap_or(true);
        if needs_new {
            self.canvas = Canvas::new(phys_w, phys_h);
        }

        let tab_titles: Vec<String> = self.tabs.iter().map(|t| t.active().tab_title()).collect();
        let tab = &self.tabs[self.active_tab];
        let proto0 = find_network_mount_for_path(&tab.panes[0].dir, &self.net_mounts)
            .map(|m| m.protocol);
        let proto1 = find_network_mount_for_path(&tab.panes[1].dir, &self.net_mounts)
            .map(|m| m.protocol);
        let panes = [
            PaneView {
                dir: &tab.panes[0].dir,
                entries: &tab.panes[0].entries,
                selected: tab.panes[0].selected,
                scroll: tab.panes[0].scroll,
                sort_col: tab.panes[0].sort_col,
                sort_asc: tab.panes[0].sort_asc,
                filter: &tab.panes[0].filter,
                error: tab.panes[0].error.as_deref(),
                view_mode: tab.panes[0].view_mode,
                network_proto: proto0,
            },
            PaneView {
                dir: &tab.panes[1].dir,
                entries: &tab.panes[1].entries,
                selected: tab.panes[1].selected,
                scroll: tab.panes[1].scroll,
                sort_col: tab.panes[1].sort_col,
                sort_asc: tab.panes[1].sort_asc,
                filter: &tab.panes[1].filter,
                error: tab.panes[1].error.as_deref(),
                view_mode: tab.panes[1].view_mode,
                network_proto: proto1,
            },
        ];

        let clip_desc = self.clipboard.as_ref().map(|op| match op {
            FileClipOp::Copy(p) => vexel_i18n::tf(
                "files.status.copied",
                &[(
                    "name",
                    &p.file_name()
                        .map(|n| n.to_string_lossy().into_owned())
                        .unwrap_or_default(),
                )],
            ),
            FileClipOp::Cut(p) => vexel_i18n::tf(
                "files.status.clip_cut_short",
                &[(
                    "name",
                    &p.file_name()
                        .map(|n| n.to_string_lossy().into_owned())
                        .unwrap_or_default(),
                )],
            ),
        });

        let can_back = !tab.active().history_back.is_empty();
        let can_fwd = !tab.active().history_fwd.is_empty();

        if let Some(ref mut canvas) = self.canvas {
            self.renderer.render(
                canvas,
                &mut self.text_engine,
                &self.theme,
                &tab_titles,
                self.active_tab,
                &self.places,
                &self.net_mounts,
                &self.net_bookmarks,
                &panes,
                tab.active_pane,
                tab.dual_pane,
                self.show_hidden,
                self.thumbnails_enabled,
                self.icon_scale,
                &self.thumbs,
                can_back,
                can_fwd,
                self.input_mode,
                &self.input_buf,
                &self.status_msg,
                &self.free_space_str,
                clip_desc.as_deref(),
                self.context_menu.as_ref(),
                self.net_dialog.as_ref(),
                buf_scale as f32,
            );
            canvas.write_wl_shm_argb8888(shm_canvas);
        }

        // Dispatch async thumbnail decodes for newly visible image entries (LIFO so top items pop in first!)
        if self.thumbnails_enabled && !self.renderer.visible_thumb_requests.is_empty() {
            let reqs = std::mem::take(&mut self.renderer.visible_thumb_requests);
            for (key, is_remote) in reqs.into_iter().rev() {
                self.thumbs.request(key, is_remote);
            }
        }

        let surface = self.window.wl_surface();
        surface.set_buffer_scale(buf_scale as i32);
        surface.damage_buffer(0, 0, phys_w as i32, phys_h as i32);
        surface.frame(qh, surface.clone());
        if let Err(err) = buffer.attach_to(surface) {
            warn!(error = ?err, "failed to attach vexel-files buffer");
            return;
        }
        surface.commit();
        self.dirty = false;
        self.frame_pending_since = Some(Instant::now());
    }
}

impl CompositorHandler for FilesApp {
    fn scale_factor_changed(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &wl_surface::WlSurface,
        _: i32,
    ) {
    }
    fn transform_changed(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &wl_surface::WlSurface,
        _: wl_output::Transform,
    ) {
    }
    fn frame(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &wl_surface::WlSurface,
        _: u32,
    ) {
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

impl OutputHandler for FilesApp {
    fn output_state(&mut self) -> &mut OutputState {
        &mut self.output_state
    }
    fn new_output(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_output::WlOutput) {}
    fn update_output(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_output::WlOutput) {}
    fn output_destroyed(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_output::WlOutput) {}
}

impl WindowHandler for FilesApp {
    fn request_close(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &Window) {
        self.exit = true;
    }

    fn configure(
        &mut self,
        _: &Connection,
        qh: &QueueHandle<Self>,
        _: &Window,
        configure: WindowConfigure,
        _: u32,
    ) {
        self.width = configure
            .new_size
            .0
            .map(|v| v.get())
            .unwrap_or(self.width)
            .max(480);
        self.height = configure
            .new_size
            .1
            .map(|v| v.get())
            .unwrap_or(self.height)
            .max(300);
        self.configured = true;
        self.dirty = true;
        self.draw(qh);
    }
}

impl SeatHandler for FilesApp {
    fn seat_state(&mut self) -> &mut SeatState {
        &mut self.seat_state
    }
    fn new_seat(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_seat::WlSeat) {}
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

impl KeyboardHandler for FilesApp {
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
        self.modifiers = Modifiers::default();
        self.key_repeater.clear();
    }

    fn press_key(
        &mut self,
        _: &Connection,
        qh: &QueueHandle<Self>,
        _: &wl_keyboard::WlKeyboard,
        _: u32,
        event: KeyEvent,
    ) {
        let ctrl = self.modifiers.ctrl;
        let shift = self.modifiers.shift;
        let alt = self.modifiers.alt;

        // 1. Network Connect Modal Keyboard Handling
        if self.net_dialog.is_some() {
            match event.keysym {
                Keysym::Escape => self.close_network_dialog(),
                Keysym::Return | Keysym::KP_Enter => {
                    self.key_repeater.clear();
                    self.submit_network_dialog();
                }
                Keysym::Tab | Keysym::Down => {
                    if let Some(ref mut dlg) = self.net_dialog {
                        dlg.active_field = if shift {
                            dlg.active_field.prev(dlg.protocol)
                        } else {
                            dlg.active_field.next(dlg.protocol)
                        };
                        self.dirty = true;
                    }
                }
                Keysym::ISO_Left_Tab | Keysym::Up => {
                    if let Some(ref mut dlg) = self.net_dialog {
                        dlg.active_field = dlg.active_field.prev(dlg.protocol);
                        self.dirty = true;
                    }
                }
                _ => {
                    if self.apply_net_dialog_key(event.keysym, event.utf8.as_deref()) {
                        self.key_repeater
                            .on_press((event.raw_code, event.keysym, event.utf8));
                    }
                }
            }
            if self.dirty {
                self.draw(qh);
            }
            return;
        }

        // 2. Context Menu Keyboard Navigation
        if self.context_menu.is_some() {
            match event.keysym {
                Keysym::Escape => {
                    self.close_context_menu();
                }
                Keysym::Up => {
                    if let Some(ref mut menu) = self.context_menu {
                        menu.move_selection(-1);
                        self.dirty = true;
                    }
                }
                Keysym::Down => {
                    if let Some(ref mut menu) = self.context_menu {
                        menu.move_selection(1);
                        self.dirty = true;
                    }
                }
                Keysym::Return | Keysym::KP_Enter => {
                    let action = self
                        .context_menu
                        .as_ref()
                        .and_then(|m| m.selected_action());
                    if let Some(act) = action {
                        self.execute_context_action(act);
                    } else {
                        self.close_context_menu();
                    }
                }
                _ => {
                    self.close_context_menu();
                }
            }
            if self.dirty {
                self.draw(qh);
            }
            return;
        }

        // Open context menu via keyboard (Menu key or Shift+F10)
        if event.keysym == Keysym::Menu || (shift && event.keysym == Keysym::F10) {
            let p_idx = self.tab().active_pane;
            let row_idx = if self.tab().active().entries.is_empty() {
                None
            } else {
                Some(self.tab().active().selected)
            };
            let (ax, ay) = if let Some(r) = self.renderer.pane_rects[p_idx] {
                let s = self.renderer.render_scale.max(1.0) as f64;
                ((r.x as f64 + r.w as f64 * 0.35) / s, (r.y as f64 + 80.0) / s)
            } else {
                (260.0, 140.0)
            };
            self.open_context_menu(p_idx, row_idx, ax, ay);
            self.draw(qh);
            return;
        }

        // 3. Inline Input Modes (Path / Filter / Rename / NewFolder / NewFile)
        if self.input_mode != InputMode::None {
            match event.keysym {
                Keysym::Escape => {
                    if matches!(self.input_mode, InputMode::Filter | InputMode::RecursiveSearch) {
                        let show = self.show_hidden;
                        self.tab_mut().active_mut().filter.clear();
                        self.tab_mut().active_mut().reload(show);
                    }
                    self.input_mode = InputMode::None;
                    self.input_buf.clear();
                    self.key_repeater.clear();
                    self.dirty = true;
                }
                Keysym::Return | Keysym::KP_Enter => {
                    self.key_repeater.clear();
                    self.submit_input_mode();
                }
                _ => {
                    if self.apply_input_mode_key(event.keysym, event.utf8.as_deref()) {
                        self.key_repeater
                            .on_press((event.raw_code, event.keysym, event.utf8));
                    }
                }
            }
            if self.dirty {
                self.draw(qh);
            }
            return;
        }

        // 4. Ctrl / Shift / Alt Shortcuts
        if ctrl && shift && matches!(event.keysym, Keysym::N | Keysym::n) {
            self.input_mode = InputMode::NewFolder;
            self.input_buf.clear();
            self.dirty = true;
            self.draw(qh);
            return;
        }
        if ctrl {
            match event.keysym {
                Keysym::_1 => self.set_active_view_mode(ViewMode::List),
                Keysym::_2 => self.set_active_view_mode(ViewMode::Icons),
                Keysym::plus | Keysym::equal | Keysym::KP_Add => {
                    let p_idx = self.tab().active_pane;
                    self.adjust_zoom(p_idx, 1);
                }
                Keysym::minus | Keysym::KP_Subtract => {
                    let p_idx = self.tab().active_pane;
                    self.adjust_zoom(p_idx, -1);
                }
                Keysym::_0 => {
                    let p_idx = self.tab().active_pane;
                    self.adjust_zoom(p_idx, 0);
                }
                Keysym::k | Keysym::K => {
                    self.open_network_dialog(NetworkDialogState::new(NetworkProtocol::Smb));
                }
                Keysym::t | Keysym::T => self.new_tab(),
                Keysym::w | Keysym::W => self.close_tab(self.active_tab),
                Keysym::Tab => {
                    if self.tabs.len() > 1 {
                        self.active_tab = (self.active_tab + 1) % self.tabs.len();
                        self.refresh_free_space();
                        self.dirty = true;
                    }
                }
                Keysym::h | Keysym::H => {
                    self.show_hidden = !self.show_hidden;
                    self.reload_active_tab();
                }
                Keysym::l | Keysym::L => {
                    self.input_mode = InputMode::PathEdit;
                    self.input_buf = self.tab().active().dir.to_string_lossy().into_owned();
                    self.dirty = true;
                }
                Keysym::f | Keysym::F => {
                    if shift {
                        self.input_mode = InputMode::RecursiveSearch;
                        self.input_buf.clear();
                    } else {
                        self.input_mode = InputMode::Filter;
                        self.input_buf = self.tab().active().filter.clone();
                    }
                    self.dirty = true;
                }
                Keysym::e | Keysym::E => {
                    self.extract_selected_archive();
                }
                Keysym::c | Keysym::C => {
                    if let Some(e) = self
                        .tab()
                        .active()
                        .entries
                        .get(self.tab().active().selected)
                        .cloned()
                    {
                        self.clipboard = Some(FileClipOp::Copy(e.path));
                        self.set_status(vexel_i18n::tf("files.status.copied", &[("name", &e.name)]));
                    }
                }
                Keysym::x | Keysym::X => {
                    if let Some(e) = self
                        .tab()
                        .active()
                        .entries
                        .get(self.tab().active().selected)
                        .cloned()
                    {
                        self.clipboard = Some(FileClipOp::Cut(e.path));
                        self.set_status(vexel_i18n::tf("files.status.cut", &[("name", &e.name)]));
                    }
                }
                Keysym::v | Keysym::V => self.paste_clipboard(),
                Keysym::r | Keysym::R => {
                    self.thumbs.clear();
                    self.reload_active_tab();
                }
                _ => {}
            }
            if self.dirty {
                self.draw(qh);
            }
            return;
        }

        if alt {
            let show = self.show_hidden;
            match event.keysym {
                Keysym::Left => {
                    self.thumbs.bump_generation();
                    self.tab_mut().active_mut().go_back(show);
                    self.refresh_free_space();
                    self.dirty = true;
                }
                Keysym::Right => {
                    self.thumbs.bump_generation();
                    self.tab_mut().active_mut().go_forward(show);
                    self.refresh_free_space();
                    self.dirty = true;
                }
                Keysym::Up => {
                    self.thumbs.bump_generation();
                    self.tab_mut().active_mut().go_up(show);
                    self.refresh_free_space();
                    self.dirty = true;
                }
                _ => {}
            }
            if self.dirty {
                self.draw(qh);
            }
            return;
        }

        let show = self.show_hidden;
        if self.apply_navigation_key(event.keysym) {
            if matches!(
                event.keysym,
                Keysym::Left
                    | Keysym::Right
                    | Keysym::Up
                    | Keysym::Down
                    | Keysym::Page_Up
                    | Keysym::Page_Down
            ) {
                self.key_repeater
                    .on_press((event.raw_code, event.keysym, None));
            }
            if self.dirty {
                self.draw(qh);
            }
            return;
        }

        match event.keysym {
            Keysym::Return | Keysym::KP_Enter => self.open_selected_entry(),
            Keysym::BackSpace => {
                let (vis, cols) = self.active_pane_dims();
                self.thumbs.bump_generation();
                self.tab_mut().active_mut().go_up(show);
                self.tab_mut()
                    .active_mut()
                    .ensure_selected_visible(vis, cols);
                self.refresh_free_space();
                self.dirty = true;
            }
            Keysym::Tab => {
                if self.tab().dual_pane {
                    self.tab_mut().active_pane = 1 - self.tab().active_pane;
                    self.refresh_free_space();
                    self.dirty = true;
                }
            }
            Keysym::F2 => {
                let name = self
                    .tab()
                    .active()
                    .entries
                    .get(self.tab().active().selected)
                    .map(|e| e.name.clone());
                if let Some(name) = name {
                    self.input_mode = InputMode::Rename;
                    self.input_buf = name;
                    self.dirty = true;
                }
            }
            Keysym::F3 => {
                let cur_dir = self.tab().active().dir.clone();
                let cur_mode = self.tab().active().view_mode;
                let tab = self.tab_mut();
                tab.dual_pane = !tab.dual_pane;
                if tab.dual_pane {
                    tab.panes[1].view_mode = cur_mode;
                    tab.panes[1].navigate(cur_dir, show);
                } else {
                    tab.active_pane = 0;
                }
                self.dirty = true;
            }
            Keysym::F4 => {
                let dir = self.tab().active().dir.clone();
                open_terminal_in(&dir);
                self.set_status(vexel_i18n::tf("files.status.terminal_started", &[("dir", &dir.display().to_string())]));
            }
            Keysym::F5 => self.copy_or_move_to_other_pane(false),
            Keysym::F6 => self.copy_or_move_to_other_pane(true),
            Keysym::Delete => {
                if shift {
                    self.permanent_delete_selected();
                } else {
                    self.trash_selected();
                }
            }
            Keysym::slash => {
                self.input_mode = InputMode::Filter;
                self.input_buf = self.tab().active().filter.clone();
                self.dirty = true;
            }
            _ => {}
        }

        if self.dirty {
            self.draw(qh);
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

impl PointerHandler for FilesApp {
    fn pointer_frame(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &wl_pointer::WlPointer,
        events: &[PointerEvent],
    ) {
        for event in events {
            match event.kind {
                PointerEventKind::Enter { .. } | PointerEventKind::Motion { .. } => {
                    self.last_pointer_pos = event.position;
                    let next = self.renderer.hit_test(event.position.0, event.position.1);
                    if matches!(next, Some(UiHit::ContextItem(_))) {
                        if let Some(ref mut menu) = self.context_menu {
                            if menu.selected.is_some() {
                                menu.selected = None;
                                self.dirty = true;
                            }
                        }
                    }
                    if next != self.renderer.hovered {
                        self.renderer.hovered = next;
                        self.dirty = true;
                    }
                }
                PointerEventKind::Leave { .. } => {
                    if self.renderer.hovered.is_some() {
                        self.renderer.hovered = None;
                        self.dirty = true;
                    }
                }
                PointerEventKind::Press {
                    button: BTN_RIGHT, ..
                } => {
                    if self.net_dialog.is_some() {
                        continue;
                    }
                    self.close_context_menu();
                    let hit = self.renderer.hit_test(event.position.0, event.position.1);
                    match hit {
                        Some(UiHit::PaneRow(p_idx, row_idx)) => {
                            self.open_context_menu(
                                p_idx,
                                Some(row_idx),
                                event.position.0,
                                event.position.1,
                            );
                        }
                        Some(UiHit::PaneArea(p_idx)) => {
                            self.open_context_menu(p_idx, None, event.position.0, event.position.1);
                        }
                        _ => {
                            if let Some(p_idx) =
                                self.renderer.pane_under(event.position.0, event.position.1)
                            {
                                self.open_context_menu(
                                    p_idx,
                                    None,
                                    event.position.0,
                                    event.position.1,
                                );
                            }
                        }
                    }
                }
                PointerEventKind::Press {
                    button: BTN_LEFT, ..
                } => {
                    // Modal dialog intercepts all left clicks
                    if self.net_dialog.is_some() {
                        let hit = self.renderer.hit_test(event.position.0, event.position.1);
                        match hit {
                            Some(UiHit::NetDialogProto(proto)) => {
                                if let Some(ref mut dlg) = self.net_dialog {
                                    dlg.protocol = proto;
                                    dlg.discovered_shares.clear();
                                    dlg.error_msg = None;
                                    if proto == NetworkProtocol::Nfs
                                        && matches!(
                                            dlg.active_field,
                                            NetField::Username | NetField::Password
                                        )
                                    {
                                        dlg.active_field = NetField::Host;
                                    }
                                    self.dirty = true;
                                }
                            }
                            Some(UiHit::NetDialogField(field)) => {
                                if let Some(ref mut dlg) = self.net_dialog {
                                    dlg.active_field = field;
                                    self.dirty = true;
                                }
                            }
                            Some(UiHit::NetDialogProbe) => {
                                self.probe_network_dialog_shares();
                            }
                            Some(UiHit::NetDialogPickShare(sh)) => {
                                if let Some(ref mut dlg) = self.net_dialog {
                                    dlg.share = sh;
                                    dlg.error_msg = None;
                                    self.dirty = true;
                                }
                            }
                            Some(UiHit::NetDialogToggleSave) => {
                                if let Some(ref mut dlg) = self.net_dialog {
                                    dlg.save_bookmark = !dlg.save_bookmark;
                                    self.dirty = true;
                                }
                            }
                            Some(UiHit::NetDialogSubmit) => {
                                self.submit_network_dialog();
                            }
                            Some(UiHit::NetDialogCancel) => {
                                self.close_network_dialog();
                            }
                            _ => {
                                if !self
                                    .renderer
                                    .is_inside_modal(event.position.0, event.position.1)
                                {
                                    self.close_network_dialog();
                                }
                            }
                        }
                        continue;
                    }

                    if self.context_menu.is_some() {
                        let hit = self.renderer.hit_test(event.position.0, event.position.1);
                        if let Some(UiHit::ContextItem(action)) = hit {
                            self.execute_context_action(action);
                        } else if !self
                            .renderer
                            .is_inside_context_menu(event.position.0, event.position.1)
                        {
                            self.close_context_menu();
                        }
                        continue;
                    }

                    let hit = self.renderer.hit_test(event.position.0, event.position.1);
                    let show = self.show_hidden;
                    match hit {
                        Some(UiHit::SelectTab(i)) => {
                            if i < self.tabs.len() {
                                self.active_tab = i;
                                self.refresh_free_space();
                                self.dirty = true;
                            }
                        }
                        Some(UiHit::CloseTab(i)) => self.close_tab(i),
                        Some(UiHit::NewTab) => self.new_tab(),
                        Some(UiHit::Back) => {
                            self.thumbs.bump_generation();
                            self.tab_mut().active_mut().go_back(show);
                            self.refresh_free_space();
                            self.dirty = true;
                        }
                        Some(UiHit::Forward) => {
                            self.thumbs.bump_generation();
                            self.tab_mut().active_mut().go_forward(show);
                            self.refresh_free_space();
                            self.dirty = true;
                        }
                        Some(UiHit::Up) => {
                            self.thumbs.bump_generation();
                            self.tab_mut().active_mut().go_up(show);
                            self.refresh_free_space();
                            self.dirty = true;
                        }
                        Some(UiHit::SetViewMode(mode)) => self.set_active_view_mode(mode),
                        Some(UiHit::ToggleHidden) => {
                            self.show_hidden = !self.show_hidden;
                            self.reload_active_tab();
                        }
                        Some(UiHit::ToggleDualPane) => {
                            let cur_dir = self.tab().active().dir.clone();
                            let cur_mode = self.tab().active().view_mode;
                            let tab = self.tab_mut();
                            tab.dual_pane = !tab.dual_pane;
                            if tab.dual_pane {
                                tab.panes[1].view_mode = cur_mode;
                                tab.panes[1].navigate(cur_dir, show);
                            } else {
                                tab.active_pane = 0;
                            }
                            self.dirty = true;
                        }
                        Some(UiHit::NewFolder) => {
                            self.input_mode = InputMode::NewFolder;
                            self.input_buf.clear();
                            self.dirty = true;
                        }
                        Some(UiHit::OpenTerminal) => {
                            let dir = self.tab().active().dir.clone();
                            open_terminal_in(&dir);
                            self.set_status(vexel_i18n::tf("files.status.terminal_started", &[("dir", &dir.display().to_string())]));
                        }
                        Some(UiHit::FocusPathEdit) => {
                            self.input_mode = InputMode::PathEdit;
                            self.input_buf = self.tab().active().dir.to_string_lossy().into_owned();
                            self.dirty = true;
                        }
                        Some(UiHit::Breadcrumb(p)) | Some(UiHit::Sidebar(p)) => {
                            self.navigate_active(p);
                        }
                        Some(UiHit::UnmountNetwork(idx)) => {
                            self.start_unmount_network(idx);
                        }
                        Some(UiHit::ConnectBookmark(idx)) => {
                            self.connect_bookmark(idx);
                        }
                        Some(UiHit::RemoveBookmark(idx)) => {
                            if idx < self.net_bookmarks.len() {
                                let removed = self.net_bookmarks.remove(idx);
                                save_bookmarks(&self.net_bookmarks);
                                self.set_status(vexel_i18n::tf("files.status.bookmark_removed", &[("label", &removed.label)]));
                            }
                        }
                        Some(UiHit::OpenNetworkDialog) => {
                            self.open_network_dialog(NetworkDialogState::new(NetworkProtocol::Smb));
                        }
                        Some(UiHit::SortBy(p_idx, col)) => {
                            let tab = self.tab_mut();
                            tab.active_pane = p_idx;
                            let pane = &mut tab.panes[p_idx];
                            if pane.sort_col == col {
                                pane.sort_asc = !pane.sort_asc;
                            } else {
                                pane.sort_col = col;
                                pane.sort_asc = true;
                            }
                            pane.reload(show);
                            self.dirty = true;
                        }
                        Some(UiHit::PaneRow(p_idx, row_idx)) => {
                            let is_dbl = self
                                .last_click
                                .map(|(t, lp, lr)| {
                                    t.elapsed() < Duration::from_millis(380)
                                        && lp == p_idx
                                        && lr == row_idx
                                })
                                .unwrap_or(false);
                            self.last_click = Some((Instant::now(), p_idx, row_idx));
                            self.tab_mut().active_pane = p_idx;
                            self.tab_mut().panes[p_idx].selected = row_idx;
                            if !is_dbl {
                                if let Some(entry) = self.tab().panes[p_idx].entries.get(row_idx) {
                                    self.drag_source = Some((p_idx, entry.path.clone(), event.position));
                                }
                            } else {
                                self.drag_source = None;
                            }
                            self.dirty = true;
                            if is_dbl {
                                self.open_selected_entry();
                            }
                        }
                        Some(UiHit::PaneArea(p_idx)) if self.tab().active_pane != p_idx => {
                            self.tab_mut().active_pane = p_idx;
                            self.refresh_free_space();
                            self.dirty = true;
                        }
                        _ => {}
                    }
                }
                PointerEventKind::Release { button: BTN_LEFT, .. } => {
                    if let Some((src_pane, src_path, press_pos)) = self.drag_source.take() {
                        let dist = (event.position.0 - press_pos.0).hypot(event.position.1 - press_pos.1);
                        if dist >= 14.0 {
                            let target_dir = match self.renderer.hit_test(event.position.0, event.position.1) {
                                Some(UiHit::PaneRow(dp, dr)) => self
                                    .tab()
                                    .panes
                                    .get(dp)
                                    .and_then(|p| p.entries.get(dr))
                                    .filter(|e| e.is_dir)
                                    .map(|e| e.path.clone())
                                    .or_else(|| {
                                        if dp != src_pane {
                                            Some(self.tab().panes[dp].dir.clone())
                                        } else {
                                            None
                                        }
                                    }),
                                Some(UiHit::PaneArea(dp)) if dp != src_pane => {
                                    Some(self.tab().panes[dp].dir.clone())
                                }
                                _ => None,
                            };
                            if let Some(dst_dir) = target_dir {
                                let is_copy = self.modifiers.ctrl;
                                self.complete_drag_drop(src_pane, src_path, dst_dir, is_copy);
                            }
                        }
                    }
                }
                PointerEventKind::Axis { vertical, .. } => {
                    if self.net_dialog.is_some() {
                        continue;
                    }
                    if self.context_menu.is_some() {
                        self.close_context_menu();
                    }
                    let p_idx = self
                        .renderer
                        .pane_under(self.last_pointer_pos.0, self.last_pointer_pos.1)
                        .unwrap_or(self.tab().active_pane);

                    // Ctrl + Mouse Wheel: smooth zoom (and seamless List <-> Icons switch!)
                    if self.modifiers.ctrl {
                        let zoom_dir = if vertical.discrete != 0 {
                            if vertical.discrete < 0 { 1 } else { -1 }
                        } else if vertical.absolute.abs() > 0.1 {
                            if vertical.absolute < 0.0 { 1 } else { -1 }
                        } else {
                            0
                        };
                        if zoom_dir != 0 {
                            self.adjust_zoom(p_idx, zoom_dir);
                        }
                        continue;
                    }

                    let is_icons = self.tab().panes[p_idx].view_mode == ViewMode::Icons;
                    let step_mag = if is_icons { 1 } else { 3 };
                    let step = if vertical.discrete != 0 {
                        vertical.discrete * step_mag
                    } else if vertical.absolute.abs() > 0.1 {
                        if vertical.absolute > 0.0 {
                            step_mag
                        } else {
                            -step_mag
                        }
                    } else {
                        0
                    };
                    if step != 0 {
                        let vis = self.renderer.visible_rows_per_pane[p_idx].max(1);
                        let cols = if is_icons {
                            self.renderer.grid_cols_per_pane[p_idx].max(1)
                        } else {
                            1
                        };
                        let pane = &mut self.tab_mut().panes[p_idx];
                        let total_rows = pane.entries.len().div_ceil(cols);
                        let max_scroll = total_rows.saturating_sub(vis);
                        let next =
                            (pane.scroll as isize + step as isize).clamp(0, max_scroll as isize);
                        if next as usize != pane.scroll {
                            pane.scroll = next as usize;
                            self.dirty = true;
                        }
                    }
                }
                _ => {}
            }
        }
    }
}

impl ShmHandler for FilesApp {
    fn shm_state(&mut self) -> &mut Shm {
        &mut self.shm
    }
}

delegate_compositor!(FilesApp);
delegate_output!(FilesApp);
delegate_shm!(FilesApp);
delegate_seat!(FilesApp);
delegate_pointer!(FilesApp);
delegate_keyboard!(FilesApp);
delegate_xdg_shell!(FilesApp);
delegate_xdg_window!(FilesApp);
delegate_registry!(FilesApp);

impl ProvidesRegistryState for FilesApp {
    fn registry(&mut self) -> &mut RegistryState {
        &mut self.registry_state
    }
    registry_handlers![OutputState, SeatState];
}

fn set_wm_clipboard_text(text: &str) -> bool {
    let socket = default_socket_path();
    let Ok(mut stream) = UnixStream::connect(socket) else {
        return false;
    };
    let _ = stream.set_read_timeout(Some(Duration::from_millis(200)));
    let _ = stream.set_write_timeout(Some(Duration::from_millis(200)));
    let req = IpcRequest::new(
        1,
        IpcMethod::SetClipboard {
            text: Some(text.to_string()),
            png_path: None,
        },
    );
    let Ok(payload) = serde_json::to_string(&req) else {
        return false;
    };
    if writeln!(stream, "{payload}").is_err() || stream.flush().is_err() {
        return false;
    }
    let mut line = String::new();
    let _ = BufReader::new(stream).read_line(&mut line);
    true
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

fn load_initial_theme() -> Theme {
    if let Some(t) = fetch_theme_from_wm() {
        return t;
    }
    Theme::from_file("themes/slate-carbon.toml").unwrap_or_else(|_| {
        if let Ok(dir) = std::env::var("VEXEL_THEMES_DIR") {
            if let Ok(t) = Theme::from_file(format!("{dir}/slate-carbon.toml")) {
                return t;
            }
        }
        toml::from_str(include_str!("../../../themes/slate-carbon.toml"))
            .expect("embedded fallback theme")
    })
}

fn main() {
    tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info")),
        )
        .init();

    vexel_i18n::init();

    let cli = Cli::parse();
    let start_dir = if !cli.path.trim().is_empty() && PathBuf::from(&cli.path).is_dir() {
        PathBuf::from(&cli.path)
    } else {
        home_dir()
    };

    let conn = Connection::connect_to_env().unwrap_or_else(|e| {
        error!(error = %e, "failed to connect to WAYLAND_DISPLAY");
        std::process::exit(1);
    });
    let (globals, mut event_queue) = registry_queue_init(&conn).unwrap_or_else(|e| {
        error!(error = %e, "failed to initialize Wayland registry");
        std::process::exit(1);
    });
    let qh = event_queue.handle();

    let compositor_state =
        CompositorState::bind(&globals, &qh).expect("wl_compositor unavailable");
    let xdg_shell = XdgShell::bind(&globals, &qh).expect("xdg_wm_base unavailable");
    let shm = Shm::bind(&globals, &qh).expect("wl_shm unavailable");

    let theme = load_initial_theme();
    let places = discover_sidebar_places();
    let net_mounts = discover_network_mounts();
    let net_bookmarks = load_bookmarks();
    let (net_tx, net_rx) = mpsc::channel::<NetworkEvent>();
    let (archive_tx, archive_rx) = mpsc::channel::<ArchiveEvent>();

    let init_w: u32 = 1080;
    let init_h: u32 = 660;
    let surface = compositor_state.create_surface(&qh);
    let window = xdg_shell.create_window(surface, WindowDecorations::RequestServer, &qh);
    window.set_title("VEXEL Files");
    window.set_app_id("vexel-files");
    window.set_min_size(Some((540, 320)));
    window.commit();

    let pool = SlotPool::new((init_w * init_h * 4 * 4) as usize, &shm)
        .expect("failed to allocate initial wl_shm pool");

    let mut app = FilesApp {
        registry_state: RegistryState::new(&globals),
        compositor_state,
        output_state: OutputState::new(&globals, &qh),
        seat_state: SeatState::new(&globals, &qh),
        shm,
        xdg_shell,
        window,
        pool,
        width: init_w,
        height: init_h,
        configured: false,
        dirty: true,
        frame_pending_since: None,
        exit: false,
        theme,
        places,
        net_mounts,
        net_bookmarks,
        tabs: vec![TabData::new(start_dir, false, ViewMode::List)],
        active_tab: 0,
        show_hidden: false,
        thumbnails_enabled: true,
        icon_scale: 1.0,
        thumbs: ThumbnailCache::spawn(320, 2),
        net_tx,
        net_rx,
        net_busy: false,
        archive_tx,
        archive_rx,
        archive_in_flight: 0,
        input_mode: InputMode::None,
        input_buf: String::new(),
        clipboard: None,
        context_menu: None,
        context_target: None,
        net_dialog: None,
        status_msg: String::new(),
        status_msg_until: None,
        free_space_str: "—".to_string(),
        last_title: "VEXEL Files".to_string(),
        last_theme_poll: Instant::now(),
        last_mounts_poll: Instant::now(),
        text_engine: TextEngine::new(),
        renderer: FilesRenderer::new(),
        canvas: None,
        pointer: None,
        keyboard: None,
        modifiers: Modifiers::default(),
        key_repeater: KeyRepeater::desktop_default(),
        last_pointer_pos: (0.0, 0.0),
        last_click: None,
        drag_source: None,
    };
    app.refresh_free_space();

    if let Err(err) = event_queue.roundtrip(&mut app) {
        error!(error = %err, "initial Wayland roundtrip failed");
        std::process::exit(1);
    }

    info!("vexel-files ready (list + icon grid + async thumbnails + SMB/NFS + dual-pane)");

    while !app.exit {
        if let Err(err) = event_queue.dispatch_pending(&mut app) {
            error!(error = %err, "Wayland dispatch error");
            break;
        }
        if app.exit {
            break;
        }

        if app.thumbs.drain_ready() {
            app.dirty = true;
        }
        app.drain_network_events();
        app.drain_archive_events();

        if let Some((_, sym, utf8)) = app.key_repeater.poll() {
            if app.net_dialog.is_some() {
                app.apply_net_dialog_key(sym, utf8.as_deref());
            } else if app.input_mode != InputMode::None {
                app.apply_input_mode_key(sym, utf8.as_deref());
            } else {
                app.apply_navigation_key(sym);
            }
        }

        if let Some(until) = app.status_msg_until {
            if Instant::now() >= until {
                app.status_msg.clear();
                app.status_msg_until = None;
                app.dirty = true;
            }
        }

        app.update_title();

        if app.last_theme_poll.elapsed() >= Duration::from_millis(800) {
            app.last_theme_poll = Instant::now();
            app.sync_theme_from_wm();
        }

        if app.last_mounts_poll.elapsed() >= Duration::from_secs(3) {
            app.last_mounts_poll = Instant::now();
            app.refresh_mounts();
        }

        if app.dirty && app.can_draw_now() {
            app.draw(&qh);
        }

        if conn.flush().is_err() || app.exit {
            break;
        }

        if let Some(guard) = event_queue.prepare_read() {
            let mut pfd = libc::pollfd {
                fd: guard.connection_fd().as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            };
            let base_timeout = if app.dirty {
                16
            } else if app.thumbs.has_in_flight() || app.net_busy || app.archive_in_flight > 0 {
                25
            } else {
                150
            };
            let poll_ms = app.key_repeater.poll_timeout_ms(base_timeout);
            let ret = unsafe { libc::poll(&mut pfd, 1, poll_ms) };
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
