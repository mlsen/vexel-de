mod fs_ops;
mod ui;

use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::os::fd::AsRawFd;
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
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
    copy_recursive, discover_sidebar_places, format_size, free_space_bytes, home_dir, move_entry,
    move_to_trash, open_in_editor, open_terminal_in, open_with_default_app, read_directory,
    unique_dest_path, FileEntry, SidebarPlace, SortColumn,
};
use crate::ui::{
    ContextAction, ContextMenuEntry, ContextMenuState, FilesRenderer, InputMode, PaneView, UiHit,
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
    scroll: usize,
    sort_col: SortColumn,
    sort_asc: bool,
    filter: String,
    error: Option<String>,
}

impl PaneState {
    fn new(dir: PathBuf, show_hidden: bool) -> Self {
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
        };
        p.reload(show_hidden);
        p
    }

    fn reload(&mut self, show_hidden: bool) {
        let prev_name = self.entries.get(self.selected).map(|e| e.name.clone());
        match read_directory(&self.dir, show_hidden, &self.filter, self.sort_col, self.sort_asc) {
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

    fn ensure_selected_visible(&mut self, vis_rows: usize) {
        if vis_rows == 0 || self.entries.is_empty() {
            self.scroll = 0;
            return;
        }
        if self.selected < self.scroll {
            self.scroll = self.selected;
        } else if self.selected >= self.scroll + vis_rows {
            self.scroll = self.selected + 1 - vis_rows;
        }
        let max_scroll = self.entries.len().saturating_sub(vis_rows);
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
    fn new(dir: PathBuf, show_hidden: bool) -> Self {
        Self {
            panes: [
                PaneState::new(dir.clone(), show_hidden),
                PaneState::new(dir, show_hidden),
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
    tabs: Vec<TabData>,
    active_tab: usize,
    show_hidden: bool,

    input_mode: InputMode,
    input_buf: String,
    clipboard: Option<FileClipOp>,
    context_menu: Option<ContextMenuState>,
    context_target: Option<PathBuf>,
    status_msg: String,
    status_msg_until: Option<Instant>,
    free_space_str: String,
    last_title: String,
    last_theme_poll: Instant,

    text_engine: TextEngine,
    renderer: FilesRenderer,
    canvas: Option<Canvas>,

    pointer: Option<wl_pointer::WlPointer>,
    keyboard: Option<wl_keyboard::WlKeyboard>,
    modifiers: Modifiers,
    key_repeater: KeyRepeater<(u32, Keysym, Option<String>)>,
    last_pointer_pos: (f64, f64),
    last_click: Option<(Instant, usize, usize)>,
}

impl FilesApp {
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
        self.status_msg_until = Some(Instant::now() + Duration::from_secs(4));
        self.dirty = true;
    }

    fn refresh_free_space(&mut self) {
        let dir = self.tab().active().dir.clone();
        self.free_space_str = free_space_bytes(&dir)
            .map(format_size)
            .unwrap_or_else(|| "—".to_string());
    }

    fn reload_active_tab(&mut self) {
        let show = self.show_hidden;
        let vis = self.renderer.visible_rows_per_pane;
        let tab = &mut self.tabs[self.active_tab];
        tab.panes[0].reload(show);
        tab.panes[0].ensure_selected_visible(vis);
        if tab.dual_pane {
            tab.panes[1].reload(show);
            tab.panes[1].ensure_selected_visible(vis);
        }
        self.refresh_free_space();
        self.dirty = true;
    }

    fn open_selected_entry(&mut self) {
        let show = self.show_hidden;
        let vis = self.renderer.visible_rows_per_pane;
        let entry = {
            let p = self.tab().active();
            p.entries.get(p.selected).cloned()
        };
        let Some(entry) = entry else {
            return;
        };
        if entry.is_dir {
            self.tab_mut().active_mut().navigate(entry.path, show);
            self.tab_mut().active_mut().ensure_selected_visible(vis);
            self.refresh_free_space();
            self.dirty = true;
        } else {
            open_with_default_app(&entry.path);
            self.set_status(format!("Geöffnet: {}", entry.name));
        }
    }

    fn new_tab(&mut self) {
        let dir = self.tab().active().dir.clone();
        self.tabs.push(TabData::new(dir, self.show_hidden));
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
                let verb = if is_move { "Verschoben" } else { "Kopiert" };
                self.set_status(format!("{verb}: {} → {}", entry.name, dst_dir.display()));
            }
            Err(e) => self.set_status(format!("Fehler: {e}")),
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
                let verb = if is_cut { "Verschoben" } else { "Eingefügt" };
                self.set_status(format!("{verb}: {name}"));
            }
            Err(e) => self.set_status(format!("Einfügen fehlgeschlagen: {e}")),
        }
    }

    fn select_entry_by_name(&mut self, name: &str) {
        let vis = self.renderer.visible_rows_per_pane;
        let pane = self.tab_mut().active_mut();
        if let Some(idx) = pane.entries.iter().position(|e| e.name == name) {
            pane.selected = idx;
            pane.ensure_selected_visible(vis);
        }
    }

    fn close_context_menu(&mut self) {
        if self.context_menu.take().is_some() {
            self.context_target = None;
            self.renderer.clear_context_menu();
            self.dirty = true;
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
            let mut v = Vec::with_capacity(16);
            v.push(item(ContextAction::Open, "Öffnen", "Enter", true, false));
            if entry.is_dir {
                v.push(item(
                    ContextAction::OpenInNewTab,
                    "In neuem Tab öffnen",
                    "",
                    true,
                    false,
                ));
            } else {
                v.push(item(
                    ContextAction::OpenInEditor,
                    "In VEXEL Edit öffnen",
                    "",
                    true,
                    false,
                ));
            }
            v.push(ContextMenuEntry::Separator);
            v.push(item(ContextAction::Copy, "Kopieren", "Ctrl+C", true, false));
            v.push(item(ContextAction::Cut, "Ausschneiden", "Ctrl+X", true, false));
            v.push(item(ContextAction::Paste, "Einfügen", "Ctrl+V", has_clip, false));
            v.push(item(ContextAction::Duplicate, "Duplizieren", "", true, false));
            v.push(ContextMenuEntry::Separator);
            v.push(item(ContextAction::Rename, "Umbenennen", "F2", true, false));
            v.push(item(ContextAction::CopyPath, "Pfad kopieren", "", true, false));
            v.push(item(
                ContextAction::Trash,
                "In den Papierkorb",
                "Entf",
                true,
                true,
            ));
            v.push(ContextMenuEntry::Separator);
            v.push(item(
                ContextAction::NewFolder,
                "Neuer Ordner...",
                "Ctrl+Shift+N",
                true,
                false,
            ));
            v.push(item(ContextAction::NewFile, "Neue Datei...", "", true, false));
            v.push(item(
                ContextAction::OpenTerminal,
                if entry.is_dir {
                    "Terminal in Ordner öffnen"
                } else {
                    "Terminal hier öffnen"
                },
                "F4",
                true,
                false,
            ));
            v
        } else {
            self.context_target = None;
            let hidden_lbl = if self.show_hidden {
                "✓ Versteckte Dateien"
            } else {
                "Versteckte Dateien"
            };
            vec![
                item(
                    ContextAction::NewFolder,
                    "Neuer Ordner...",
                    "Ctrl+Shift+N",
                    true,
                    false,
                ),
                item(ContextAction::NewFile, "Neue Datei...", "", true, false),
                item(ContextAction::Paste, "Einfügen", "Ctrl+V", has_clip, false),
                ContextMenuEntry::Separator,
                item(
                    ContextAction::OpenTerminal,
                    "Terminal hier öffnen",
                    "F4",
                    true,
                    false,
                ),
                item(ContextAction::CopyPath, "Ordnerpfad kopieren", "", true, false),
                item(ContextAction::ToggleHidden, hidden_lbl, "Ctrl+H", true, false),
                item(ContextAction::Refresh, "Aktualisieren", "Ctrl+R", true, false),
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
                self.set_status(format!("Dupliziert: {new_name}"));
            }
            Err(e) => self.set_status(format!("Duplizieren fehlgeschlagen: {e}")),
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
                self.tabs.push(TabData::new(dir, self.show_hidden));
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
                        self.set_status(format!("In VEXEL Edit geöffnet: {}", entry.name));
                    } else {
                        self.set_status("vexel-edit nicht gefunden");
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
                    self.set_status(format!("Kopiert: {}", e.name));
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
                    self.set_status(format!("Ausgeschnitten: {}", e.name));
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
                    self.set_status(format!("Pfad kopiert: {path_str}"));
                } else {
                    self.set_status(format!("Zwischenablage nicht erreichbar: {path_str}"));
                }
            }
            ContextAction::Trash => self.trash_selected(),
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
                self.set_status(format!("Terminal gestartet in {}", dir.display()));
            }
            ContextAction::ToggleHidden => {
                self.show_hidden = !self.show_hidden;
                self.reload_active_tab();
            }
            ContextAction::Refresh => {
                self.reload_active_tab();
                self.set_status("Ansicht aktualisiert");
            }
        }
    }

    fn trash_selected(&mut self) {
        let Some(entry) = self.tab().active().entries.get(self.tab().active().selected).cloned() else {
            return;
        };
        match move_to_trash(&entry.path) {
            Ok(_) => {
                self.reload_active_tab();
                self.set_status(format!("In Papierkorb verschoben: {}", entry.name));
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
                let expanded = if text == "~" {
                    home_dir()
                } else if let Some(rest) = text.strip_prefix("~/") {
                    home_dir().join(rest)
                } else {
                    PathBuf::from(&text)
                };
                if expanded.is_dir() {
                    let show = self.show_hidden;
                    self.tab_mut().active_mut().navigate(expanded, show);
                    self.refresh_free_space();
                } else {
                    self.set_status(format!("Pfad nicht gefunden: {text}"));
                }
            }
            InputMode::NewFolder => {
                if !text.is_empty() && !text.contains('/') {
                    let dst = self.tab().active().dir.join(&text);
                    match fs::create_dir(&dst) {
                        Ok(()) => {
                            self.reload_active_tab();
                            self.select_entry_by_name(&text);
                            self.set_status(format!("Ordner erstellt: {text}"));
                        }
                        Err(e) => self.set_status(format!("Ordner-Fehler: {e}")),
                    }
                }
            }
            InputMode::NewFile => {
                if !text.is_empty() && !text.contains('/') {
                    let dst = self.tab().active().dir.join(&text);
                    if dst.exists() {
                        self.set_status(format!("Existiert bereits: {text}"));
                    } else {
                        match fs::File::create(&dst) {
                            Ok(_) => {
                                self.reload_active_tab();
                                self.select_entry_by_name(&text);
                                self.set_status(format!("Datei erstellt: {text}"));
                            }
                            Err(e) => self.set_status(format!("Datei-Fehler: {e}")),
                        }
                    }
                }
            }
            InputMode::Rename => {
                if !text.is_empty() && !text.contains('/') {
                    if let Some(entry) = self.tab().active().entries.get(self.tab().active().selected).cloned() {
                        let dst = self.tab().active().dir.join(&text);
                        match fs::rename(&entry.path, &dst) {
                            Ok(()) => {
                                self.reload_active_tab();
                                self.select_entry_by_name(&text);
                                self.set_status(format!("Umbenannt: {} → {text}", entry.name));
                            }
                            Err(e) => self.set_status(format!("Umbenennen-Fehler: {e}")),
                        }
                    }
                }
            }
            InputMode::Filter | InputMode::None => {}
        }
        self.dirty = true;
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
            wl_shm::Format::Argb8888,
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
            },
        ];

        let clip_desc = self.clipboard.as_ref().map(|op| match op {
            FileClipOp::Copy(p) => format!(
                "Kopiert: {}",
                p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()
            ),
            FileClipOp::Cut(p) => format!(
                "Ausgeschn.: {}",
                p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()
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
                &panes,
                tab.active_pane,
                tab.dual_pane,
                self.show_hidden,
                can_back,
                can_fwd,
                self.input_mode,
                &self.input_buf,
                &self.status_msg,
                &self.free_space_str,
                clip_desc.as_deref(),
                self.context_menu.as_ref(),
                buf_scale as f32,
            );
            canvas.write_wl_shm_argb8888(shm_canvas);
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
    fn scale_factor_changed(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_surface::WlSurface, _: i32) {}
    fn transform_changed(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_surface::WlSurface, _: wl_output::Transform) {}
    fn frame(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_surface::WlSurface, _: u32) {
        self.frame_pending_since = None;
    }
    fn surface_enter(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_surface::WlSurface, _: &wl_output::WlOutput) {}
    fn surface_leave(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_surface::WlSurface, _: &wl_output::WlOutput) {}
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
        self.width = configure.new_size.0.map(|v| v.get()).unwrap_or(self.width).max(480);
        self.height = configure.new_size.1.map(|v| v.get()).unwrap_or(self.height).max(300);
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
    fn new_capability(&mut self, _: &Connection, qh: &QueueHandle<Self>, seat: wl_seat::WlSeat, cap: Capability) {
        if cap == Capability::Pointer && self.pointer.is_none() {
            self.pointer = self.seat_state.get_pointer(qh, &seat).ok();
        }
        if cap == Capability::Keyboard && self.keyboard.is_none() {
            self.keyboard = self.seat_state.get_keyboard(qh, &seat, None).ok();
        }
    }
    fn remove_capability(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_seat::WlSeat, cap: Capability) {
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
    fn enter(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_keyboard::WlKeyboard, _: &wl_surface::WlSurface, _: u32, _: &[u32], _: &[Keysym]) {}
    fn leave(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_keyboard::WlKeyboard, _: &wl_surface::WlSurface, _: u32) {
        self.modifiers = Modifiers::default();
        self.key_repeater.clear();
    }

    fn press_key(&mut self, _: &Connection, qh: &QueueHandle<Self>, _: &wl_keyboard::WlKeyboard, _: u32, event: KeyEvent) {
        let ctrl = self.modifiers.ctrl;
        let shift = self.modifiers.shift;
        let alt = self.modifiers.alt;

        // Context menu keyboard navigation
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
                    let action = self.context_menu.as_ref().and_then(|m| m.selected_action());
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

        // Inline input modes (Path / Filter / Rename / NewFolder / NewFile)
        if self.input_mode != InputMode::None {
            match event.keysym {
                Keysym::Escape => {
                    if self.input_mode == InputMode::Filter {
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
                        self.key_repeater.on_press((event.raw_code, event.keysym, event.utf8));
                    }
                }
            }
            if self.dirty {
                self.draw(qh);
            }
            return;
        }

        // Ctrl / Shift / Alt shortcuts
        if ctrl && shift && matches!(event.keysym, Keysym::N | Keysym::n) {
            self.input_mode = InputMode::NewFolder;
            self.input_buf.clear();
            self.dirty = true;
            self.draw(qh);
            return;
        }
        if ctrl {
            match event.keysym {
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
                    self.input_mode = InputMode::Filter;
                    self.input_buf = self.tab().active().filter.clone();
                    self.dirty = true;
                }
                Keysym::c | Keysym::C => {
                    if let Some(e) = self.tab().active().entries.get(self.tab().active().selected).cloned() {
                        self.clipboard = Some(FileClipOp::Copy(e.path));
                        self.set_status(format!("Kopiert: {}", e.name));
                    }
                }
                Keysym::x | Keysym::X => {
                    if let Some(e) = self.tab().active().entries.get(self.tab().active().selected).cloned() {
                        self.clipboard = Some(FileClipOp::Cut(e.path));
                        self.set_status(format!("Ausgeschnitten: {}", e.name));
                    }
                }
                Keysym::v | Keysym::V => self.paste_clipboard(),
                Keysym::r | Keysym::R => self.reload_active_tab(),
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
                    self.tab_mut().active_mut().go_back(show);
                    self.refresh_free_space();
                    self.dirty = true;
                }
                Keysym::Right => {
                    self.tab_mut().active_mut().go_forward(show);
                    self.refresh_free_space();
                    self.dirty = true;
                }
                Keysym::Up => {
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

        let vis = self.renderer.visible_rows_per_pane;
        let show = self.show_hidden;
        match event.keysym {
            Keysym::Up => {
                let p = self.tab_mut().active_mut();
                p.selected = p.selected.saturating_sub(1);
                p.ensure_selected_visible(vis);
                self.dirty = true;
            }
            Keysym::Down => {
                let p = self.tab_mut().active_mut();
                if p.selected + 1 < p.entries.len() {
                    p.selected += 1;
                }
                p.ensure_selected_visible(vis);
                self.dirty = true;
            }
            Keysym::Page_Up => {
                let p = self.tab_mut().active_mut();
                p.selected = p.selected.saturating_sub(vis.max(4));
                p.ensure_selected_visible(vis);
                self.dirty = true;
            }
            Keysym::Page_Down => {
                let p = self.tab_mut().active_mut();
                p.selected = (p.selected + vis.max(4)).min(p.entries.len().saturating_sub(1));
                p.ensure_selected_visible(vis);
                self.dirty = true;
            }
            Keysym::Home => {
                let p = self.tab_mut().active_mut();
                p.selected = 0;
                p.ensure_selected_visible(vis);
                self.dirty = true;
            }
            Keysym::End => {
                let p = self.tab_mut().active_mut();
                p.selected = p.entries.len().saturating_sub(1);
                p.ensure_selected_visible(vis);
                self.dirty = true;
            }
            Keysym::Return | Keysym::KP_Enter => self.open_selected_entry(),
            Keysym::BackSpace => {
                self.tab_mut().active_mut().go_up(show);
                self.tab_mut().active_mut().ensure_selected_visible(vis);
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
                let tab = self.tab_mut();
                tab.dual_pane = !tab.dual_pane;
                if tab.dual_pane {
                    tab.panes[1].navigate(cur_dir, show);
                } else {
                    tab.active_pane = 0;
                }
                self.dirty = true;
            }
            Keysym::F4 => {
                let dir = self.tab().active().dir.clone();
                open_terminal_in(&dir);
                self.set_status(format!("Terminal gestartet in {}", dir.display()));
            }
            Keysym::F5 => self.copy_or_move_to_other_pane(false),
            Keysym::F6 => self.copy_or_move_to_other_pane(true),
            Keysym::Delete => self.trash_selected(),
            Keysym::slash => {
                self.input_mode = InputMode::Filter;
                self.input_buf = self.tab().active().filter.clone();
                self.dirty = true;
            }
            _ => {}
        }

        if matches!(
            event.keysym,
            Keysym::Up | Keysym::Down | Keysym::Page_Up | Keysym::Page_Down
        ) && !ctrl && !alt
        {
            self.key_repeater.on_press((event.raw_code, event.keysym, None));
        }

        if self.dirty {
            self.draw(qh);
        }
    }

    fn release_key(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_keyboard::WlKeyboard, _: u32, event: KeyEvent) {
        self.key_repeater.on_release_if(|(code, _, _)| *code == event.raw_code);
    }

    fn update_modifiers(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_keyboard::WlKeyboard, _: u32, modifiers: Modifiers, _: u32) {
        self.modifiers = modifiers;
    }
}

impl PointerHandler for FilesApp {
    fn pointer_frame(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_pointer::WlPointer, events: &[PointerEvent]) {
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
                PointerEventKind::Press { button: BTN_RIGHT, .. } => {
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
                PointerEventKind::Press { button: BTN_LEFT, .. } => {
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
                            self.tab_mut().active_mut().go_back(show);
                            self.refresh_free_space();
                            self.dirty = true;
                        }
                        Some(UiHit::Forward) => {
                            self.tab_mut().active_mut().go_forward(show);
                            self.refresh_free_space();
                            self.dirty = true;
                        }
                        Some(UiHit::Up) => {
                            self.tab_mut().active_mut().go_up(show);
                            self.refresh_free_space();
                            self.dirty = true;
                        }
                        Some(UiHit::ToggleHidden) => {
                            self.show_hidden = !self.show_hidden;
                            self.reload_active_tab();
                        }
                        Some(UiHit::ToggleDualPane) => {
                            let cur_dir = self.tab().active().dir.clone();
                            let tab = self.tab_mut();
                            tab.dual_pane = !tab.dual_pane;
                            if tab.dual_pane {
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
                            self.set_status(format!("Terminal gestartet in {}", dir.display()));
                        }
                        Some(UiHit::FocusPathEdit) => {
                            self.input_mode = InputMode::PathEdit;
                            self.input_buf = self.tab().active().dir.to_string_lossy().into_owned();
                            self.dirty = true;
                        }
                        Some(UiHit::Breadcrumb(p)) | Some(UiHit::Sidebar(p)) => {
                            self.tab_mut().active_mut().navigate(p, show);
                            self.refresh_free_space();
                            self.dirty = true;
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
                            self.dirty = true;
                            if is_dbl {
                                self.open_selected_entry();
                            }
                        }
                        Some(UiHit::PaneArea(p_idx)) => {
                            if self.tab().active_pane != p_idx {
                                self.tab_mut().active_pane = p_idx;
                                self.refresh_free_space();
                                self.dirty = true;
                            }
                        }
                        Some(UiHit::ContextItem(_)) | None => {}
                    }
                }
                PointerEventKind::Axis { vertical, .. } => {
                    if self.context_menu.is_some() {
                        self.close_context_menu();
                    }
                    let step = if vertical.discrete != 0 {
                        vertical.discrete * 3
                    } else if vertical.absolute.abs() > 0.1 {
                        if vertical.absolute > 0.0 { 3 } else { -3 }
                    } else {
                        0
                    };
                    if step != 0 {
                        let p_idx = self
                            .renderer
                            .pane_under(self.last_pointer_pos.0, self.last_pointer_pos.1)
                            .unwrap_or(self.tab().active_pane);
                        let vis = self.renderer.visible_rows_per_pane;
                        let pane = &mut self.tab_mut().panes[p_idx];
                        let max_scroll = pane.entries.len().saturating_sub(vis);
                        let next = (pane.scroll as isize + step as isize).clamp(0, max_scroll as isize);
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

    let compositor_state = CompositorState::bind(&globals, &qh).expect("wl_compositor unavailable");
    let xdg_shell = XdgShell::bind(&globals, &qh).expect("xdg_wm_base unavailable");
    let shm = Shm::bind(&globals, &qh).expect("wl_shm unavailable");

    let theme = load_initial_theme();
    let places = discover_sidebar_places();

    let init_w: u32 = 1040;
    let init_h: u32 = 640;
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
        tabs: vec![TabData::new(start_dir, false)],
        active_tab: 0,
        show_hidden: false,
        input_mode: InputMode::None,
        input_buf: String::new(),
        clipboard: None,
        context_menu: None,
        context_target: None,
        status_msg: String::new(),
        status_msg_until: None,
        free_space_str: "—".to_string(),
        last_title: "VEXEL Files".to_string(),
        last_theme_poll: Instant::now(),
        text_engine: TextEngine::new(),
        renderer: FilesRenderer::new(),
        canvas: None,
        pointer: None,
        keyboard: None,
        modifiers: Modifiers::default(),
        key_repeater: KeyRepeater::desktop_default(),
        last_pointer_pos: (0.0, 0.0),
        last_click: None,
    };
    app.refresh_free_space();

    if let Err(err) = event_queue.roundtrip(&mut app) {
        error!(error = %err, "initial Wayland roundtrip failed");
        std::process::exit(1);
    }

    info!("vexel-files ready (tabs + dual-pane + breadcrumbs + live filter + trash)");

    while !app.exit {
        if let Err(err) = event_queue.dispatch_pending(&mut app) {
            error!(error = %err, "Wayland dispatch error");
            break;
        }

        if let Some((_, sym, utf8)) = app.key_repeater.poll() {
            if app.input_mode != InputMode::None {
                app.apply_input_mode_key(sym, utf8.as_deref());
            } else {
                let vis = app.renderer.visible_rows_per_pane;
                let p = app.tab_mut().active_mut();
                match sym {
                    Keysym::Up => p.selected = p.selected.saturating_sub(1),
                    Keysym::Down => {
                        if p.selected + 1 < p.entries.len() {
                            p.selected += 1;
                        }
                    }
                    Keysym::Page_Up => p.selected = p.selected.saturating_sub(vis.max(4)),
                    Keysym::Page_Down => {
                        p.selected = (p.selected + vis.max(4)).min(p.entries.len().saturating_sub(1));
                    }
                    _ => {}
                }
                p.ensure_selected_visible(vis);
                app.dirty = true;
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

        if app.dirty && app.can_draw_now() {
            app.draw(&qh);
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
            let base_timeout = if app.dirty { 16 } else { 150 };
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
