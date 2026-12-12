mod editor;
mod syntax;
mod ui;

use std::io::{BufRead, BufReader, Write};
use std::os::fd::AsRawFd;
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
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

use crate::editor::{
    read_wayland_clipboard, scan_project_files, search_project, EditorBuffer, ProjectEntry,
    ProjectHit, VimMode,
};
use crate::ui::{EditHit, EditRenderer, ProjectSearchOverlay};

const BTN_LEFT: u32 = 0x110;
const BUF_SCALE: u32 = 2;
const FALLBACK_THEME_TOML: &str = include_str!("../../../themes/slate-carbon.toml");

struct EditApp {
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
    font_pt: f32,
    tabs: Vec<EditorBuffer>,
    active_tab: usize,
    hovered: Option<EditHit>,

    project_root: PathBuf,
    sidebar_open: bool,
    project_entries: Vec<ProjectEntry>,
    sidebar_scroll: usize,
    proj_search_open: bool,
    proj_search_query: String,
    proj_search_hits: Vec<ProjectHit>,
    proj_search_sel: usize,

    status_msg: String,
    status_until: Option<Instant>,
    last_title: String,
    last_theme_poll: Instant,

    text_engine: TextEngine,
    renderer: EditRenderer,
    canvas: Option<Canvas>,

    pointer: Option<wl_pointer::WlPointer>,
    keyboard: Option<wl_keyboard::WlKeyboard>,
    modifiers: Modifiers,
    key_repeater: KeyRepeater<(u32, Keysym, Option<String>)>,
}

impl EditApp {
    fn buf(&self) -> &EditorBuffer {
        &self.tabs[self.active_tab]
    }

    fn buf_mut(&mut self) -> &mut EditorBuffer {
        &mut self.tabs[self.active_tab]
    }

    fn set_status(&mut self, msg: impl Into<String>) {
        self.status_msg = msg.into();
        self.status_until = Some(Instant::now() + Duration::from_secs(4));
        self.dirty = true;
    }

    fn sync_visible(&mut self) {
        let vr = self.renderer.visible_rows;
        let vc = self.renderer.visible_cols;
        self.buf_mut().ensure_visible(vr, vc);
    }

    fn refresh_project_entries(&mut self) {
        self.project_entries = scan_project_files(&self.project_root, 200);
    }

    fn open_or_focus_file(&mut self, path: PathBuf, jump_line: Option<usize>) {
        if let Some(idx) = self
            .tabs
            .iter()
            .position(|b| b.path.as_ref() == Some(&path))
        {
            self.active_tab = idx;
        } else {
            match EditorBuffer::from_file(path.clone()) {
                Ok(buf) => {
                    // Replace a single pristine untitled tab instead of cluttering tabbar
                    if self.tabs.len() == 1
                        && self.tabs[0].path.is_none()
                        && !self.tabs[0].modified
                        && self.tabs[0].lines.len() == 1
                        && self.tabs[0].lines[0].is_empty()
                    {
                        self.tabs[0] = buf;
                        self.active_tab = 0;
                    } else {
                        self.tabs.push(buf);
                        self.active_tab = self.tabs.len() - 1;
                    }
                }
                Err(e) => {
                    self.set_status(e);
                    return;
                }
            }
        }
        if let Some(ln) = jump_line {
            let max_r = self.buf().lines.len().saturating_sub(1);
            self.buf_mut().row = ln.min(max_r);
            self.buf_mut().col = 0;
            self.buf_mut().move_first_non_blank();
            self.sync_visible();
        }
        self.dirty = true;
    }

    fn open_selected_search_hit(&mut self) {
        if let Some(hit) = self.proj_search_hits.get(self.proj_search_sel).cloned() {
            self.proj_search_open = false;
            self.open_or_focus_file(hit.path, Some(hit.line_idx));
        }
    }

    fn close_tab(&mut self, idx: usize, force: bool) {
        if idx >= self.tabs.len() {
            return;
        }
        if !force && self.tabs[idx].modified {
            self.set_status(vexel_i18n::t("edit.unsaved_warning"));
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
        self.dirty = true;
    }

    fn execute_command(&mut self) {
        let raw = std::mem::take(&mut self.buf_mut().command_buf);
        self.buf_mut().mode = VimMode::Normal;
        let cmd = raw.trim();
        if cmd.is_empty() {
            self.dirty = true;
            return;
        }

        // Jump to line number: `:42`
        if let Ok(line_no) = cmd.parse::<usize>() {
            let target = line_no.saturating_sub(1);
            let max_r = self.buf().lines.len().saturating_sub(1);
            self.buf_mut().row = target.min(max_r);
            self.buf_mut().clamp_cursor();
            self.sync_visible();
            self.dirty = true;
            return;
        }

        let mut parts = cmd.splitn(2, char::is_whitespace);
        let head = parts.next().unwrap_or("");
        let arg = parts.next().map(str::trim).filter(|s| !s.is_empty());

        match head {
            "w" | "write" => {
                let p = arg.map(PathBuf::from);
                match self.buf_mut().save(p) {
                    Ok(m) => self.set_status(m),
                    Err(e) => self.set_status(e),
                }
            }
            "q" | "quit" => self.close_tab(self.active_tab, false),
            "q!" | "quit!" => self.close_tab(self.active_tab, true),
            "wq" | "x" => {
                let p = arg.map(PathBuf::from);
                match self.buf_mut().save(p) {
                    Ok(_) => self.close_tab(self.active_tab, true),
                    Err(e) => self.set_status(e),
                }
            }
            "e" | "edit" => {
                if let Some(p) = arg {
                    match EditorBuffer::from_file(PathBuf::from(p)) {
                        Ok(b) => {
                            self.tabs[self.active_tab] = b;
                            self.set_status(vexel_i18n::tf("edit.opened", &[("path", p)]));
                        }
                        Err(e) => self.set_status(e),
                    }
                }
            }
            "tabnew" | "tabe" => {
                let b = if let Some(p) = arg {
                    EditorBuffer::from_file(PathBuf::from(p)).unwrap_or_else(|_| EditorBuffer::new_empty())
                } else {
                    EditorBuffer::new_empty()
                };
                self.tabs.push(b);
                self.active_tab = self.tabs.len() - 1;
                self.dirty = true;
            }
            "set" => match arg.unwrap_or("") {
                "rnu" | "relativenumber" => {
                    self.buf_mut().relative_numbers = true;
                    self.buf_mut().show_numbers = true;
                    self.set_status(vexel_i18n::t("edit.relnum_on"));
                }
                "nornu" | "norelativenumber" => {
                    self.buf_mut().relative_numbers = false;
                    self.set_status(vexel_i18n::t("edit.relnum_off"));
                }
                "nu" | "number" => {
                    self.buf_mut().show_numbers = true;
                    self.set_status(vexel_i18n::t("edit.num_on"));
                }
                "nonu" | "nonumber" => {
                    self.buf_mut().show_numbers = false;
                    self.set_status(vexel_i18n::t("edit.num_off"));
                }
                other => self.set_status(vexel_i18n::tf("edit.unknown_option", &[("opt", other)])),
            },
            "noh" | "nohlsearch" => {
                self.buf_mut().search_query.clear();
                self.dirty = true;
            }
            _ => self.set_status(vexel_i18n::tf("edit.unknown_command", &[("cmd", cmd)])),
        }
    }

    fn process_key(&mut self, sym: Keysym, utf8: Option<&str>) -> bool {
        let ctrl = self.modifiers.ctrl;
        let shift = self.modifiers.shift;
        let mode = self.buf().mode;

        // Project-Wide Search Overlay (Ctrl+Shift+F)
        if self.proj_search_open {
            match sym {
                Keysym::Escape => {
                    self.proj_search_open = false;
                    self.dirty = true;
                    return false;
                }
                Keysym::Return | Keysym::KP_Enter => {
                    self.open_selected_search_hit();
                    return false;
                }
                Keysym::Up => {
                    self.proj_search_sel = self.proj_search_sel.saturating_sub(1);
                    self.dirty = true;
                    return true;
                }
                Keysym::Down => {
                    if !self.proj_search_hits.is_empty() {
                        self.proj_search_sel = (self.proj_search_sel + 1).min(self.proj_search_hits.len() - 1);
                        self.dirty = true;
                    }
                    return true;
                }
                Keysym::BackSpace => {
                    self.proj_search_query.pop();
                    self.proj_search_hits = search_project(&self.project_root, &self.proj_search_query, 60);
                    self.proj_search_sel = 0;
                    self.dirty = true;
                    return true;
                }
                _ => {
                    if !ctrl {
                        if let Some(t) = utf8 {
                            let clean: String = t.chars().filter(|c| !c.is_control()).collect();
                            if !clean.is_empty() {
                                self.proj_search_query.push_str(&clean);
                                self.proj_search_hits = search_project(&self.project_root, &self.proj_search_query, 60);
                                self.proj_search_sel = 0;
                                self.dirty = true;
                                return false;
                            }
                        }
                    }
                    return false;
                }
            }
        }

        // Global shortcuts (work in any mode)
        if ctrl {
            match sym {
                Keysym::b | Keysym::B => {
                    self.sidebar_open = !self.sidebar_open;
                    if self.sidebar_open {
                        self.refresh_project_entries();
                    }
                    self.dirty = true;
                    return false;
                }
                Keysym::f | Keysym::F if shift => {
                    self.proj_search_open = true;
                    self.proj_search_hits = search_project(&self.project_root, &self.proj_search_query, 60);
                    self.proj_search_sel = 0;
                    self.dirty = true;
                    return false;
                }
                Keysym::s | Keysym::S => {
                    match self.buf_mut().save(None) {
                        Ok(m) => self.set_status(m),
                        Err(e) => self.set_status(e),
                    }
                    return false;
                }
                Keysym::t | Keysym::T => {
                    self.tabs.push(EditorBuffer::new_empty());
                    self.active_tab = self.tabs.len() - 1;
                    self.dirty = true;
                    return false;
                }
                Keysym::w | Keysym::W => {
                    self.close_tab(self.active_tab, false);
                    return false;
                }
                Keysym::plus | Keysym::equal | Keysym::KP_Add => {
                    self.font_pt = (self.font_pt + 1.0).min(26.0);
                    self.dirty = true;
                    return false;
                }
                Keysym::minus | Keysym::KP_Subtract => {
                    self.font_pt = (self.font_pt - 1.0).max(8.0);
                    self.dirty = true;
                    return false;
                }
                Keysym::r | Keysym::R if mode == VimMode::Normal => {
                    if self.buf_mut().redo() {
                        self.set_status("Redo");
                    }
                    self.sync_visible();
                    self.dirty = true;
                    return true;
                }
                Keysym::d | Keysym::D if matches!(mode, VimMode::Normal | VimMode::Visual | VimMode::VisualLine) => {
                    let half = (self.renderer.visible_rows / 2).max(6);
                    self.buf_mut().move_down(half);
                    self.sync_visible();
                    self.dirty = true;
                    return true;
                }
                Keysym::u | Keysym::U if matches!(mode, VimMode::Normal | VimMode::Visual | VimMode::VisualLine) => {
                    let half = (self.renderer.visible_rows / 2).max(6);
                    self.buf_mut().move_up(half);
                    self.sync_visible();
                    self.dirty = true;
                    return true;
                }
                Keysym::v | Keysym::V if mode == VimMode::Insert => {
                    if let Some(clip) = read_wayland_clipboard() {
                        self.buf_mut().push_undo();
                        for (i, part) in clip.split('\n').enumerate() {
                            if i > 0 {
                                self.buf_mut().insert_newline_autoindent();
                            }
                            self.buf_mut().insert_str(part);
                        }
                        self.sync_visible();
                        self.dirty = true;
                    }
                    return false;
                }
                Keysym::f | Keysym::F => {
                    self.buf_mut().mode = VimMode::Search;
                    self.buf_mut().command_buf.clear();
                    self.dirty = true;
                    return false;
                }
                _ => {}
            }
        }

        // Command & Search bar input
        if matches!(mode, VimMode::Command | VimMode::Search) {
            match sym {
                Keysym::Escape => {
                    self.buf_mut().command_buf.clear();
                    self.buf_mut().mode = VimMode::Normal;
                    self.dirty = true;
                    return false;
                }
                Keysym::Return | Keysym::KP_Enter => {
                    if mode == VimMode::Command {
                        self.execute_command();
                    } else {
                        let q = std::mem::take(&mut self.buf_mut().command_buf);
                        self.buf_mut().search_query = q;
                        self.buf_mut().mode = VimMode::Normal;
                        if !self.buf_mut().search_next(true) {
                            self.set_status(vexel_i18n::t("edit.no_match"));
                        }
                        self.sync_visible();
                        self.dirty = true;
                    }
                    return false;
                }
                Keysym::BackSpace => {
                    if self.buf_mut().command_buf.pop().is_none() {
                        self.buf_mut().mode = VimMode::Normal;
                    }
                    self.dirty = true;
                    return true;
                }
                _ => {
                    if let Some(txt) = utf8 {
                        let clean: String = txt.chars().filter(|c| !c.is_control()).collect();
                        if !clean.is_empty() {
                            self.buf_mut().command_buf.push_str(&clean);
                            self.dirty = true;
                            return true;
                        }
                    }
                    return false;
                }
            }
        }

        // INSERT mode
        if mode == VimMode::Insert {
            match sym {
                Keysym::Escape => {
                    self.buf_mut().mode = VimMode::Normal;
                    self.buf_mut().move_left();
                    self.buf_mut().clamp_cursor();
                    self.dirty = true;
                    return false;
                }
                Keysym::Return | Keysym::KP_Enter => {
                    self.buf_mut().insert_newline_autoindent();
                    self.sync_visible();
                    self.dirty = true;
                    return true;
                }
                Keysym::BackSpace => {
                    self.buf_mut().backspace();
                    self.sync_visible();
                    self.dirty = true;
                    return true;
                }
                Keysym::Delete => {
                    self.buf_mut().delete_char_under_cursor();
                    self.dirty = true;
                    return true;
                }
                Keysym::Tab => {
                    self.buf_mut().insert_str("    ");
                    self.sync_visible();
                    self.dirty = true;
                    return true;
                }
                Keysym::Left => {
                    self.buf_mut().move_left();
                    self.sync_visible();
                    self.dirty = true;
                    return true;
                }
                Keysym::Right => {
                    self.buf_mut().move_right();
                    self.sync_visible();
                    self.dirty = true;
                    return true;
                }
                Keysym::Up => {
                    self.buf_mut().move_up(1);
                    self.sync_visible();
                    self.dirty = true;
                    return true;
                }
                Keysym::Down => {
                    self.buf_mut().move_down(1);
                    self.sync_visible();
                    self.dirty = true;
                    return true;
                }
                Keysym::Home => {
                    self.buf_mut().move_line_start();
                    self.sync_visible();
                    self.dirty = true;
                    return false;
                }
                Keysym::End => {
                    self.buf_mut().move_line_end();
                    self.sync_visible();
                    self.dirty = true;
                    return false;
                }
                _ => {
                    if let Some(txt) = utf8 {
                        let clean: String = txt.chars().filter(|c| !c.is_control()).collect();
                        if !clean.is_empty() {
                            self.buf_mut().insert_str(&clean);
                            self.sync_visible();
                            self.dirty = true;
                            return true;
                        }
                    }
                    return false;
                }
            }
        }

        // NORMAL / VISUAL / VISUAL-LINE modes
        let page = self.renderer.visible_rows.saturating_sub(2).max(6);
        match sym {
            Keysym::Escape => {
                self.buf_mut().mode = VimMode::Normal;
                self.buf_mut().pending_op = None;
                self.buf_mut().visual_anchor = None;
                self.dirty = true;
                return false;
            }
            Keysym::Left => {
                self.buf_mut().move_left();
                self.sync_visible();
                self.dirty = true;
                return true;
            }
            Keysym::Right => {
                self.buf_mut().move_right();
                self.sync_visible();
                self.dirty = true;
                return true;
            }
            Keysym::Up => {
                self.buf_mut().move_up(1);
                self.sync_visible();
                self.dirty = true;
                return true;
            }
            Keysym::Down => {
                self.buf_mut().move_down(1);
                self.sync_visible();
                self.dirty = true;
                return true;
            }
            Keysym::Page_Up => {
                self.buf_mut().move_up(page);
                self.sync_visible();
                self.dirty = true;
                return true;
            }
            Keysym::Page_Down => {
                self.buf_mut().move_down(page);
                self.sync_visible();
                self.dirty = true;
                return true;
            }
            Keysym::Home => {
                self.buf_mut().move_line_start();
                self.sync_visible();
                self.dirty = true;
                return false;
            }
            Keysym::End => {
                self.buf_mut().move_line_end();
                self.sync_visible();
                self.dirty = true;
                return false;
            }
            _ => {}
        }

        let Some(ch) = utf8.and_then(|s| s.chars().next()) else {
            return false;
        };

        // Handle multi-key Vim sequences: `dd`, `yy`, `gg`, `gt`, `gT`
        if let Some(op) = self.buf_mut().pending_op.take() {
            match (op, ch) {
                ('d', 'd') => {
                    self.buf_mut().delete_current_line();
                    self.sync_visible();
                    self.dirty = true;
                    return true;
                }
                ('y', 'y') => {
                    self.buf_mut().yank_current_line();
                    self.set_status(vexel_i18n::t("edit.yank_line"));
                    return false;
                }
                ('g', 'g') => {
                    self.buf_mut().row = 0;
                    self.buf_mut().move_first_non_blank();
                    self.sync_visible();
                    self.dirty = true;
                    return false;
                }
                ('g', 't') => {
                    if self.tabs.len() > 1 {
                        self.active_tab = (self.active_tab + 1) % self.tabs.len();
                        self.dirty = true;
                    }
                    return false;
                }
                ('g', 'T') => {
                    if self.tabs.len() > 1 {
                        self.active_tab = (self.active_tab + self.tabs.len() - 1) % self.tabs.len();
                        self.dirty = true;
                    }
                    return false;
                }
                _ => {
                    self.dirty = true;
                    return false;
                }
            }
        }

        // Visual-specific actions
        if matches!(mode, VimMode::Visual | VimMode::VisualLine) {
            match ch {
                'y' => {
                    self.buf_mut().yank_or_delete_visual(false);
                    self.set_status(vexel_i18n::t("edit.yank_selection"));
                    return false;
                }
                'd' | 'x' => {
                    self.buf_mut().yank_or_delete_visual(true);
                    self.sync_visible();
                    self.dirty = true;
                    return false;
                }
                _ => {}
            }
        }

        match ch {
            '%' => {
                if self.buf_mut().jump_matching_bracket() {
                    self.sync_visible();
                    self.dirty = true;
                }
                false
            }
            'h' => {
                self.buf_mut().move_left();
                self.sync_visible();
                self.dirty = true;
                true
            }
            'j' => {
                self.buf_mut().move_down(1);
                self.sync_visible();
                self.dirty = true;
                true
            }
            'k' => {
                self.buf_mut().move_up(1);
                self.sync_visible();
                self.dirty = true;
                true
            }
            'l' => {
                self.buf_mut().move_right();
                self.sync_visible();
                self.dirty = true;
                true
            }
            'w' => {
                self.buf_mut().move_word_next();
                self.sync_visible();
                self.dirty = true;
                true
            }
            'b' => {
                self.buf_mut().move_word_prev();
                self.sync_visible();
                self.dirty = true;
                true
            }
            'e' => {
                self.buf_mut().move_word_end();
                self.sync_visible();
                self.dirty = true;
                true
            }
            '0' => {
                self.buf_mut().move_line_start();
                self.sync_visible();
                self.dirty = true;
                false
            }
            '^' => {
                self.buf_mut().move_first_non_blank();
                self.sync_visible();
                self.dirty = true;
                false
            }
            '$' => {
                self.buf_mut().move_line_end();
                self.sync_visible();
                self.dirty = true;
                false
            }
            'G' => {
                let last = self.buf().lines.len().saturating_sub(1);
                self.buf_mut().row = last;
                self.buf_mut().move_first_non_blank();
                self.sync_visible();
                self.dirty = true;
                false
            }
            'g' | 'd' | 'y' => {
                self.buf_mut().pending_op = Some(ch);
                self.dirty = true;
                false
            }
            'i' => {
                self.buf_mut().push_undo();
                self.buf_mut().mode = VimMode::Insert;
                self.dirty = true;
                false
            }
            'I' => {
                self.buf_mut().push_undo();
                self.buf_mut().move_first_non_blank();
                self.buf_mut().mode = VimMode::Insert;
                self.dirty = true;
                false
            }
            'a' => {
                self.buf_mut().push_undo();
                self.buf_mut().mode = VimMode::Insert;
                self.buf_mut().move_right();
                self.dirty = true;
                false
            }
            'A' => {
                self.buf_mut().push_undo();
                self.buf_mut().mode = VimMode::Insert;
                self.buf_mut().move_line_end();
                self.sync_visible();
                self.dirty = true;
                false
            }
            'o' => {
                self.buf_mut().open_line_below();
                self.sync_visible();
                self.dirty = true;
                false
            }
            'O' => {
                self.buf_mut().open_line_above();
                self.sync_visible();
                self.dirty = true;
                false
            }
            'x' => {
                self.buf_mut().delete_char_under_cursor();
                self.dirty = true;
                true
            }
            'p' => {
                self.buf_mut().paste_register(false);
                self.sync_visible();
                self.dirty = true;
                false
            }
            'P' => {
                self.buf_mut().paste_register(true);
                self.sync_visible();
                self.dirty = true;
                false
            }
            'J' => {
                self.buf_mut().join_lines();
                self.dirty = true;
                false
            }
            'u' => {
                if self.buf_mut().undo() {
                    self.set_status("Undo");
                }
                self.sync_visible();
                self.dirty = true;
                true
            }
            'v' => {
                let pos = (self.buf().row, self.buf().col);
                self.buf_mut().mode = VimMode::Visual;
                self.buf_mut().visual_anchor = Some(pos);
                self.dirty = true;
                false
            }
            'V' => {
                let pos = (self.buf().row, self.buf().col);
                self.buf_mut().mode = VimMode::VisualLine;
                self.buf_mut().visual_anchor = Some(pos);
                self.dirty = true;
                false
            }
            ':' => {
                self.buf_mut().mode = VimMode::Command;
                self.buf_mut().command_buf.clear();
                self.dirty = true;
                false
            }
            '/' => {
                self.buf_mut().mode = VimMode::Search;
                self.buf_mut().command_buf.clear();
                self.dirty = true;
                false
            }
            'n' => {
                if !self.buf_mut().search_next(!shift) {
                    self.set_status(vexel_i18n::t("edit.no_next_match"));
                }
                self.sync_visible();
                self.dirty = true;
                false
            }
            'N' => {
                if !self.buf_mut().search_next(false) {
                    self.set_status(vexel_i18n::t("edit.no_prev_match"));
                }
                self.sync_visible();
                self.dirty = true;
                false
            }
            _ => false,
        }
    }

    fn update_title(&mut self) {
        let t = format!("{} — VEXEL Edit", self.buf().display_name());
        if t != self.last_title {
            self.window.set_title(&t);
            self.last_title = t;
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

        let proj_search = if self.proj_search_open {
            Some(ProjectSearchOverlay {
                query: &self.proj_search_query,
                hits: &self.proj_search_hits,
                selected: self.proj_search_sel,
            })
        } else {
            None
        };

        self.renderer.render(
            canvas,
            &mut self.text_engine,
            &self.theme,
            BUF_SCALE as f32,
            self.font_pt,
            &self.tabs,
            self.active_tab,
            self.sidebar_open,
            &self.project_entries,
            self.sidebar_scroll,
            proj_search,
            self.hovered,
            status_now,
        );

        let stride = (phys_w * 4) as i32;
        let Ok((buffer, shm_slice)) = self.pool.create_buffer(
            phys_w as i32,
            phys_h as i32,
            stride,
            wl_shm::Format::Xrgb8888,
        ) else {
            warn!("failed to allocate shm buffer for vexel-edit");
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

impl CompositorHandler for EditApp {
    fn scale_factor_changed(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_surface::WlSurface, _: i32) {
        self.dirty = true;
    }
    fn transform_changed(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_surface::WlSurface, _: wl_output::Transform) {}
    fn frame(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_surface::WlSurface, _: u32) {}
    fn surface_enter(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_surface::WlSurface, _: &wl_output::WlOutput) {}
    fn surface_leave(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_surface::WlSurface, _: &wl_output::WlOutput) {}
}

impl OutputHandler for EditApp {
    fn output_state(&mut self) -> &mut OutputState { &mut self.output_state }
    fn new_output(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_output::WlOutput) {}
    fn update_output(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_output::WlOutput) {}
    fn output_destroyed(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_output::WlOutput) {}
}

impl WindowHandler for EditApp {
    fn request_close(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &Window) {
        self.exit = true;
    }
    fn configure(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &Window, configure: WindowConfigure, _: u32) {
        let (nw, nh) = configure.new_size;
        if let Some(w) = nw {
            self.width = w.get().max(480);
        }
        if let Some(h) = nh {
            self.height = h.get().max(320);
        }
        self.configured = true;
        self.dirty = true;
    }
}

impl SeatHandler for EditApp {
    fn seat_state(&mut self) -> &mut SeatState { &mut self.seat_state }
    fn new_seat(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_seat::WlSeat) {}
    fn new_capability(&mut self, _: &Connection, qh: &QueueHandle<Self>, seat: wl_seat::WlSeat, capability: Capability) {
        if capability == Capability::Keyboard && self.keyboard.is_none() {
            if let Ok(kb) = self.seat_state.get_keyboard(qh, &seat, None) { self.keyboard = Some(kb); }
        }
        if capability == Capability::Pointer && self.pointer.is_none() {
            if let Ok(ptr) = self.seat_state.get_pointer(qh, &seat) { self.pointer = Some(ptr); }
        }
    }
    fn remove_capability(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_seat::WlSeat, capability: Capability) {
        if capability == Capability::Keyboard { if let Some(kb) = self.keyboard.take() { kb.release(); } }
        if capability == Capability::Pointer { if let Some(ptr) = self.pointer.take() { ptr.release(); } }
    }
    fn remove_seat(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_seat::WlSeat) {}
}

impl KeyboardHandler for EditApp {
    fn enter(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_keyboard::WlKeyboard, _: &wl_surface::WlSurface, _: u32, _: &[u32], _: &[Keysym]) {}
    fn leave(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_keyboard::WlKeyboard, _: &wl_surface::WlSurface, _: u32) {
        self.modifiers = Modifiers::default();
        self.key_repeater.clear();
    }
    fn press_key(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_keyboard::WlKeyboard, _: u32, event: KeyEvent) {
        let repeatable = self.process_key(event.keysym, event.utf8.as_deref());
        if repeatable {
            self.key_repeater.on_press((event.raw_code, event.keysym, event.utf8));
        }
    }
    fn release_key(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_keyboard::WlKeyboard, _: u32, event: KeyEvent) {
        self.key_repeater.on_release_if(|(code, _, _)| *code == event.raw_code);
    }
    fn update_modifiers(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_keyboard::WlKeyboard, _: u32, modifiers: Modifiers, _: u32) {
        self.modifiers = modifiers;
    }
}

impl PointerHandler for EditApp {
    fn pointer_frame(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_pointer::WlPointer, events: &[PointerEvent]) {
        for ev in events {
            let px = (ev.position.0 * BUF_SCALE as f64) as f32;
            let py = (ev.position.1 * BUF_SCALE as f64) as f32;
            match ev.kind {
                PointerEventKind::Enter { .. } | PointerEventKind::Motion { .. } => {
                    let h = self.renderer.hit_test(px, py);
                    if h != self.hovered {
                        self.hovered = h;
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
                        match hit {
                            EditHit::ToggleSidebar => {
                                self.sidebar_open = !self.sidebar_open;
                                if self.sidebar_open {
                                    self.refresh_project_entries();
                                }
                                self.dirty = true;
                            }
                            EditHit::SelectTab(i) if i < self.tabs.len() => {
                                self.active_tab = i;
                                self.dirty = true;
                            }
                            EditHit::CloseTab(i) => self.close_tab(i, false),
                            EditHit::NewTab => {
                                self.tabs.push(EditorBuffer::new_empty());
                                self.active_tab = self.tabs.len() - 1;
                                self.dirty = true;
                            }
                            EditHit::OpenProjectFile(i) => {
                                if let Some(entry) = self.project_entries.get(i).cloned() {
                                    if !entry.is_dir {
                                        self.open_or_focus_file(entry.path, None);
                                    }
                                }
                            }
                            EditHit::SelectSearchHit(i) => {
                                self.proj_search_sel = i;
                                self.open_selected_search_hit();
                            }
                            _ => {}
                        }
                        continue;
                    }
                    let sr = self.buf().scroll_row;
                    let sc = self.buf().scroll_col;
                    if let Some((r, c)) = self.renderer.pixel_to_doc(px, py, sr, sc) {
                        self.buf_mut().row = r;
                        self.buf_mut().col = c;
                        self.buf_mut().clamp_cursor();
                        self.dirty = true;
                    }
                }
                PointerEventKind::Axis { vertical, .. } => {
                    let delta = if vertical.discrete != 0 {
                        vertical.discrete * 3
                    } else if vertical.absolute.abs() > 0.1 {
                        if vertical.absolute > 0.0 { 3 } else { -3 }
                    } else {
                        0
                    };
                    if delta != 0 {
                        let max_sr = self.buf().lines.len().saturating_sub(self.renderer.visible_rows.max(1));
                        let cur = self.buf().scroll_row as isize;
                        self.buf_mut().scroll_row = (cur + delta as isize).clamp(0, max_sr as isize) as usize;
                        self.dirty = true;
                    }
                }
                _ => {}
            }
        }
    }
}

impl ShmHandler for EditApp {
    fn shm_state(&mut self) -> &mut Shm { &mut self.shm }
}

delegate_compositor!(EditApp);
delegate_output!(EditApp);
delegate_shm!(EditApp);
delegate_seat!(EditApp);
delegate_keyboard!(EditApp);
delegate_pointer!(EditApp);
delegate_xdg_shell!(EditApp);
delegate_xdg_window!(EditApp);
delegate_registry!(EditApp);

impl ProvidesRegistryState for EditApp {
    fn registry(&mut self) -> &mut RegistryState { &mut self.registry_state }
    registry_handlers![OutputState, SeatState];
}

fn main() {
    tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info")),
        )
        .init();

    vexel_i18n::init();

    let mut tabs: Vec<EditorBuffer> = Vec::new();
    for arg in std::env::args().skip(1) {
        if arg.starts_with('-') {
            continue;
        }
        let path = PathBuf::from(&arg);
        match EditorBuffer::from_file(path) {
            Ok(b) => tabs.push(b),
            Err(e) => warn!("Konnte {arg} nicht öffnen: {e}"),
        }
    }
    if tabs.is_empty() {
        tabs.push(EditorBuffer::new_empty());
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

    let compositor_state = CompositorState::bind(&globals, &qh).expect("wl_compositor unavailable");
    let xdg_shell = XdgShell::bind(&globals, &qh).expect("xdg_shell unavailable");
    let shm = Shm::bind(&globals, &qh).expect("wl_shm unavailable");
    let pool = SlotPool::new(1100 * 700 * 4 * 4, &shm).expect("shm pool");

    let surface = compositor_state.create_surface(&qh);
    let window = xdg_shell.create_window(surface, WindowDecorations::RequestServer, &qh);
    window.set_title(vexel_i18n::t("edit.window_title"));
    window.set_app_id("vexel-edit");
    window.set_min_size(Some((520, 340)));
    window.commit();

    let theme = query_wm_theme().unwrap_or_else(|| {
        Theme::from_toml_str(FALLBACK_THEME_TOML).expect("valid embedded theme")
    });

    let project_root = tabs
        .first()
        .and_then(|b| b.path.as_ref())
        .and_then(|p| p.parent())
        .filter(|p| !p.as_os_str().is_empty())
        .map(PathBuf::from)
        .or_else(|| std::env::current_dir().ok())
        .unwrap_or_else(|| PathBuf::from("."));

    let mut app = EditApp {
        registry_state: RegistryState::new(&globals),
        compositor_state,
        output_state: OutputState::new(&globals, &qh),
        seat_state: SeatState::new(&globals, &qh),
        shm,
        xdg_shell,
        window,
        pool,
        width: 980,
        height: 660,
        configured: false,
        dirty: true,
        exit: false,
        theme,
        font_pt: 12.5,
        tabs,
        active_tab: 0,
        hovered: None,
        project_root,
        sidebar_open: false,
        project_entries: Vec::new(),
        sidebar_scroll: 0,
        proj_search_open: false,
        proj_search_query: String::new(),
        proj_search_hits: Vec::new(),
        proj_search_sel: 0,
        status_msg: String::new(),
        status_until: None,
        last_title: String::new(),
        last_theme_poll: Instant::now(),
        text_engine: TextEngine::new(),
        renderer: EditRenderer::new(),
        canvas: None,
        pointer: None,
        keyboard: None,
        modifiers: Modifiers::default(),
        key_repeater: KeyRepeater::desktop_default(),
    };

    info!("vexel-edit started ({} tab(s), Vim modal engine active)", app.tabs.len());

    while !app.exit {
        if let Err(e) = event_queue.dispatch_pending(&mut app) {
            error!("Wayland dispatch error: {e}");
            break;
        }
        if app.exit {
            break;
        }

        if let Some((_, sym, utf8)) = app.key_repeater.poll() {
            app.process_key(sym, utf8.as_deref());
        }

        if let Some(until) = app.status_until {
            if Instant::now() >= until {
                app.status_until = None;
                app.status_msg.clear();
                app.dirty = true;
            }
        }

        if app.last_theme_poll.elapsed() >= Duration::from_millis(1200) {
            app.last_theme_poll = Instant::now();
            if let Some(t) = query_wm_theme() {
                if t.meta.id != app.theme.meta.id
                    || (t.typography.ui_scale - app.theme.typography.ui_scale).abs() > 0.01
                {
                    app.theme = t;
                    app.dirty = true;
                }
            }
        }

        app.update_title();

        if app.dirty && app.configured {
            app.render();
        }

        let _ = conn.flush();
        if app.exit {
            break;
        }

        if let Some(guard) = event_queue.prepare_read() {
            let mut pfd = libc::pollfd {
                fd: guard.connection_fd().as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            };
            let poll_ms = app.key_repeater.poll_timeout_ms(120);
            let ret = unsafe { libc::poll(&mut pfd, 1, poll_ms) };
            if ret > 0 && (pfd.revents & libc::POLLIN) != 0 {
                let _ = guard.read();
            } else {
                drop(guard);
            }
        }
    }
}
