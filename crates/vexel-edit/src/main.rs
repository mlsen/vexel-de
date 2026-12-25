mod editor;
mod project_search;
mod settings;
mod syntax;
mod tabs;
mod ui;

use std::collections::HashSet;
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
use vexel_protocol::{
    app_config_display_path, EditAppConfig, IpcMethod, IpcRequest, IpcResponse, Theme,
};
use vexel_ui::{
    query_wm_locale, ui_layout_scale, AxisInput, Canvas, KeyRepeater, ModalFocus, ModalKey,
    ScrollAccumulator, ScrollbarHit, SettingRow, SettingsModalHit, SettingsModalState, TextEngine,
    TextInput, TextInputEvent,
};
use wayland_client::{
    globals::registry_queue_init,
    protocol::{wl_keyboard, wl_output, wl_pointer, wl_seat, wl_shm, wl_surface},
    Connection, QueueHandle,
};

use crate::editor::{
    read_wayland_clipboard, scan_project_files, DiskChange, EditorBuffer, Nav, ProjectTree,
    SaveConflict, SearchResult, VimMode,
};
use crate::settings::SettingsFile;
use crate::ui::{DiskChoice, DiskKey, EditHit, EditRenderer, ProjectSearchOverlay, SaveQuestion};

/// Listed at once, on the way to opening the sidebar.
const MAX_SIDEBAR_ENTRIES: usize = 2_000;
const BTN_LEFT: u32 = 0x110;
const FALLBACK_THEME_TOML: &str = include_str!("../../../themes/catppuccin-frappe.toml");

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PendingClose {
    Tab(usize),
    Window,
}

/// A save that waits for the user: it would overwrite something they have not seen.
#[derive(Debug, Clone, PartialEq, Eq)]
struct PendingSave {
    tab: usize,
    conflict: SaveConflict,
    path: Option<PathBuf>,
    then_close: bool,
    /// The button Enter presses.
    focus: DiskChoice,
}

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
    scale: vexel_ui::SurfaceScale,
    configured: bool,
    dirty: bool,
    exit: bool,

    theme: Theme,
    app_cfg: EditAppConfig,
    settings_file: SettingsFile,
    settings_modal: SettingsModalState,
    font_pt: f32,
    tabs: Vec<EditorBuffer>,
    active_tab: usize,
    hovered: Option<EditHit>,

    project_root: PathBuf,
    sidebar_open: bool,
    project: ProjectTree,
    collapsed_dirs: HashSet<PathBuf>,
    sidebar_scroll: usize,
    proj_search_open: bool,
    proj_search_input: TextInput,
    proj_search_result: SearchResult,
    proj_search_sel: usize,
    proj_search_debounce: Option<Instant>,
    /// Runs project searches on a worker thread (was synchronous on every keystroke).
    proj_search: project_search::ProjectSearch,
    cmd_input: TextInput,

    cua_mode: bool,
    pending_close: Option<PendingClose>,
    /// The button Enter presses while `pending_close` asks.
    close_focus: ModalFocus,
    pending_save: Option<PendingSave>,
    selecting: bool,
    dragging_scrollbar: Option<f32>,
    last_pointer_px: (f32, f32),
    scroll: ScrollAccumulator,
    last_doc_click: Option<(Instant, (usize, usize), u8)>,

    status_msg: String,
    status_until: Option<Instant>,
    last_title: String,
    /// inotify watch on the WM appearance stamp (replaces 2-4 s GetTheme/GetLocale IPC polls).
    appearance: vexel_ui::AppearanceWatcher,
    frame_pending_since: Option<Instant>,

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
        self.set_status_for(msg, Duration::from_secs(4));
    }

    fn set_status_for(&mut self, msg: impl Into<String>, time: Duration) {
        self.status_msg = msg.into();
        self.status_until = Some(Instant::now() + time);
        self.dirty = true;
    }

    /// Tells that the file just opened is an old text file and stays one.
    fn note_encoding(&mut self) {
        if let Some(encoding) = self.buf().old_encoding() {
            let name = self.buf().display_name();
            self.set_status_for(
                vexel_i18n::tf(
                    "edit.old_encoding",
                    &[("name", &name), ("encoding", encoding)],
                ),
                Duration::from_secs(10),
            );
        }
    }

    fn sync_visible(&mut self) {
        let vr = self.renderer.visible_rows;
        let vc = self.renderer.visible_cols;
        self.buf_mut().ensure_visible(vr, vc);
    }

    fn refresh_project_entries(&mut self) {
        self.project = scan_project_files(&self.project_root, MAX_SIDEBAR_ENTRIES, &|| false);
    }

    /// `cua` is not taken from `cfg`: the button in the status line changes it for the session.
    fn apply_cfg_to_buffer(buf: &mut EditorBuffer, cfg: &EditAppConfig, cua: bool) {
        buf.show_numbers = cfg.show_numbers;
        buf.relative_numbers = cfg.relative_numbers;
        buf.tab_width = cfg.tab_width.clamp(1, 8);
        buf.trim_trailing_whitespace = cfg.trim_trailing_whitespace;
        buf.set_cua(cua);
    }

    /// Puts `self.app_cfg` into effect.
    fn apply_app_cfg(&mut self) {
        for tab in &mut self.tabs {
            Self::apply_cfg_to_buffer(tab, &self.app_cfg, self.cua_mode);
        }
        self.dirty = true;
    }

    /// The user changed `self.app_cfg` in the settings.
    fn app_cfg_changed(&mut self) {
        self.apply_app_cfg();
        if let Err(err) = self.settings_file.save(&self.app_cfg) {
            warn!(error = %err, "failed to save edit.kdl");
        }
    }

    /// Takes over what another window changed in the settings. What this window changed for
    /// itself (Ctrl and plus, the button in the status line) stays.
    fn reload_app_cfg(&mut self) {
        let Some(new) = self.settings_file.refresh(&self.app_cfg) else {
            return;
        };
        let old = std::mem::replace(&mut self.app_cfg, new);
        if self.font_pt == old.font_size {
            self.font_pt = self.app_cfg.font_size;
        }
        if self.cua_mode == old.cua_mode {
            self.cua_mode = self.app_cfg.cua_mode;
        }
        self.apply_app_cfg();
    }

    fn build_settings_rows(app_cfg: &EditAppConfig) -> Vec<SettingRow> {
        vec![
            SettingRow::Section {
                title: vexel_i18n::t("ux.app_set_sec_editor"),
            },
            SettingRow::Stepper {
                id: 1,
                label: vexel_i18n::t("ux.app_set_font_size"),
                desc: None,
                display: format!("{:.1} pt", app_cfg.font_size),
                can_dec: app_cfg.font_size > 8.1,
                can_inc: app_cfg.font_size < 25.9,
            },
            SettingRow::Choice {
                id: 2,
                label: vexel_i18n::t("ux.edit_set_tab_width"),
                desc: None,
                options: vec![
                    ("2".into(), "2".into()),
                    ("4".into(), "4".into()),
                    ("8".into(), "8".into()),
                ],
                selected: app_cfg.tab_width.to_string(),
            },
            SettingRow::Choice {
                id: 3,
                label: vexel_i18n::t("ux.edit_set_mode"),
                desc: Some(vexel_i18n::t("ux.edit_set_mode_desc")),
                options: vec![
                    ("vim".into(), "Vim (Modal)".into()),
                    ("cua".into(), vexel_i18n::t("ux.edit_set_mode_cua")),
                ],
                selected: if app_cfg.cua_mode { "cua" } else { "vim" }.to_string(),
            },
            SettingRow::Section {
                title: vexel_i18n::t("ux.app_set_sec_view"),
            },
            SettingRow::Toggle {
                id: 4,
                label: vexel_i18n::t("ux.edit_set_line_numbers"),
                desc: None,
                value: app_cfg.show_numbers,
            },
            SettingRow::Toggle {
                id: 5,
                label: vexel_i18n::t("ux.edit_set_rel_numbers"),
                desc: None,
                value: app_cfg.relative_numbers,
            },
            SettingRow::Toggle {
                id: 6,
                label: vexel_i18n::t("ux.edit_set_sidebar_startup"),
                desc: None,
                value: app_cfg.sidebar_open,
            },
            SettingRow::Toggle {
                id: 7,
                label: vexel_i18n::t("ux.edit_set_trim_ws"),
                desc: None,
                value: app_cfg.trim_trailing_whitespace,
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
                self.app_cfg = EditAppConfig::default();
                self.font_pt = self.app_cfg.font_size;
                self.cua_mode = self.app_cfg.cua_mode;
                self.app_cfg_changed();
            }
            SettingsModalHit::Step(1, dir) => {
                let next = (self.app_cfg.font_size + (dir as f32) * 0.5).clamp(8.0, 26.0);
                self.app_cfg.font_size = (next * 2.0).round() / 2.0;
                self.font_pt = self.app_cfg.font_size;
                self.app_cfg_changed();
            }
            SettingsModalHit::Choice(2, val) => {
                if let Ok(tw) = val.parse::<usize>() {
                    self.app_cfg.tab_width = tw.clamp(1, 8);
                    self.app_cfg_changed();
                }
            }
            SettingsModalHit::Choice(3, val) => {
                self.app_cfg.cua_mode = val == "cua";
                self.cua_mode = self.app_cfg.cua_mode;
                self.app_cfg_changed();
            }
            SettingsModalHit::Toggle(4) => {
                self.app_cfg.show_numbers = !self.app_cfg.show_numbers;
                self.app_cfg_changed();
            }
            SettingsModalHit::Toggle(5) => {
                self.app_cfg.relative_numbers = !self.app_cfg.relative_numbers;
                self.app_cfg_changed();
            }
            SettingsModalHit::Toggle(6) => {
                self.app_cfg.sidebar_open = !self.app_cfg.sidebar_open;
                self.sidebar_open = self.app_cfg.sidebar_open;
                if self.sidebar_open {
                    self.refresh_project_entries();
                }
                self.app_cfg_changed();
            }
            SettingsModalHit::Toggle(7) => {
                self.app_cfg.trim_trailing_whitespace = !self.app_cfg.trim_trailing_whitespace;
                self.app_cfg_changed();
            }
            _ => {}
        }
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
                Ok(mut buf) => {
                    Self::apply_cfg_to_buffer(&mut buf, &self.app_cfg, self.cua_mode);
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
                    self.note_encoding();
                }
                Err(e) => {
                    self.set_status(e);
                    return;
                }
            }
        }
        if let Some(ln) = jump_line {
            let max_r = self.buf().lines.len().saturating_sub(1);
            self.buf_mut().clear_selection();
            self.buf_mut().row = ln.min(max_r);
            self.buf_mut().col = 0;
            self.buf_mut().move_first_non_blank();
            self.sync_visible();
        }
        self.dirty = true;
    }

    fn open_selected_search_hit(&mut self) {
        if let Some(hit) = self
            .proj_search_result
            .hits
            .get(self.proj_search_sel)
            .cloned()
        {
            self.proj_search_open = false;
            self.open_or_focus_file(hit.path, Some(hit.line_idx));
        }
    }

    fn close_tab(&mut self, idx: usize, force: bool) {
        if idx >= self.tabs.len() {
            return;
        }
        if !force && self.tabs[idx].has_unsaved_text() {
            self.ask_to_discard(PendingClose::Tab(idx));
            return;
        }
        self.tabs.remove(idx);
        if self.tabs.is_empty() {
            self.exit = true;
            return;
        }
        self.active_tab = active_after_close(self.active_tab, idx, self.tabs.len());
        self.dirty = true;
    }

    fn request_close_window(&mut self) {
        if self.tabs.iter().any(EditorBuffer::has_unsaved_text) {
            self.ask_to_discard(PendingClose::Window);
        } else {
            self.exit = true;
        }
    }

    /// Closing `target` loses text for good, so the question starts on Cancel.
    fn ask_to_discard(&mut self, target: PendingClose) {
        self.pending_close = Some(target);
        self.close_focus = ModalFocus::initial(true);
        self.renderer.hovered_confirm = None;
        self.dirty = true;
    }

    fn execute_pending_close(&mut self) {
        let Some(target) = self.pending_close.take() else {
            return;
        };
        match target {
            PendingClose::Tab(i) => self.close_tab(i, true),
            PendingClose::Window => self.exit = true,
        }
    }

    /// Saves the active tab (`path`: under this name). If another program changed the
    /// file since the buffer read or wrote it, or the new name belongs to another file,
    /// the user decides first, unless `force`.
    fn save_active(&mut self, path: Option<PathBuf>, then_close: bool, force: bool) {
        let conflict = if force {
            None
        } else {
            self.buf().save_conflict(path.as_deref())
        };
        if let Some(conflict) = conflict {
            self.pending_save = Some(PendingSave {
                tab: self.active_tab,
                conflict,
                path,
                then_close,
                // Often asked right after an Enter that confirmed the name or `:w`: a second
                // one must not overwrite a file for good.
                focus: DiskChoice::Cancel,
            });
            self.renderer.hovered_disk_choice = None;
            self.dirty = true;
            return;
        }
        match self.buf_mut().save(path) {
            Ok(_) if then_close => self.close_tab(self.active_tab, true),
            Ok(m) => self.set_status(m),
            Err(e) => self.set_status(e),
        }
    }

    /// The answer to the question of [`Self::save_active`].
    fn resolve_pending_save(&mut self, choice: DiskChoice) {
        let Some(pending) = self.pending_save.take() else {
            return;
        };
        self.renderer.hovered_disk_choice = None;
        self.dirty = true;
        if pending.tab != self.active_tab {
            return;
        }
        match choice {
            DiskChoice::Overwrite => self.save_active(pending.path, pending.then_close, true),
            DiskChoice::Reload => self.reload_active(),
            // Not saved: the bar keeps the change in view.
            DiskChoice::Cancel => {
                self.buf_mut().check_disk();
            }
        }
    }

    /// Replaces the text of the active tab with its file's.
    fn reload_active(&mut self) {
        if self.buf().path.is_none() {
            return;
        }
        match self.buf_mut().reload() {
            Ok(msg) => {
                self.after_reload(self.active_tab);
                self.set_status(msg);
            }
            Err(e) => self.set_status(e),
        }
    }

    fn after_reload(&mut self, tab: usize) {
        if tab == self.active_tab {
            self.sync_visible();
        }
        self.dirty = true;
    }

    /// Looks whether other programs changed, replaced or deleted the open files. Called
    /// when the window gets the keyboard focus back.
    ///
    /// A buffer without edits follows its file (undo brings the old text back); one with
    /// edits, or whose file is gone, gets the notice bar.
    fn check_disk_changes(&mut self) {
        let mut reloaded = None;
        for idx in 0..self.tabs.len() {
            let tab = &mut self.tabs[idx];
            let before = tab.disk_notice;
            let change = tab.check_disk();
            if change == Some(DiskChange::Modified) && !tab.modified {
                // An unreadable file leaves the bar; its Reload button tells why.
                if tab.reload().is_ok() {
                    reloaded = tab.path.as_ref().map(|p| p.display().to_string());
                    self.after_reload(idx);
                    continue;
                }
            }
            if self.tabs[idx].disk_notice != before {
                self.dirty = true;
            }
        }
        if let Some(path) = reloaded {
            self.set_status(vexel_i18n::tf("edit.reloaded_changed", &[("path", &path)]));
        }
    }

    fn toggle_key_mode(&mut self) {
        self.cua_mode = !self.cua_mode;
        for t in &mut self.tabs {
            t.set_cua(self.cua_mode);
        }
        self.dirty = true;
    }

    fn enter_command_bar(&mut self, mode: VimMode, initial: &str) {
        self.buf_mut().clear_selection();
        self.buf_mut().mode = mode;
        self.cmd_input.set_text(initial);
        self.cmd_input.focused = true;
        self.dirty = true;
    }

    fn execute_command(&mut self) {
        let raw = self.cmd_input.text().to_string();
        self.cmd_input.clear();
        self.buf_mut().command_buf.clear();
        self.buf_mut().mode = if self.cua_mode {
            VimMode::Insert
        } else {
            VimMode::Normal
        };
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
            "w" | "write" | "w!" | "write!" => {
                self.save_active(arg.map(expand_path), false, head.ends_with('!'));
            }
            "q" | "quit" => self.close_tab(self.active_tab, false),
            "q!" | "quit!" => self.close_tab(self.active_tab, true),
            "wq" | "x" | "wq!" | "x!" => {
                self.save_active(arg.map(expand_path), true, head.ends_with('!'));
            }
            "e" | "edit" | "e!" | "edit!" => {
                let force = head.ends_with('!');
                if !force && self.buf().modified {
                    self.set_status(vexel_i18n::t("edit.unsaved_warning"));
                } else if arg.is_none() {
                    // `:e` / `:e!` without a name: read the file again.
                    self.reload_active();
                } else if let Some(p) = arg {
                    match EditorBuffer::from_file(expand_path(p)) {
                        Ok(mut b) => {
                            Self::apply_cfg_to_buffer(&mut b, &self.app_cfg, self.cua_mode);
                            self.tabs[self.active_tab] = b;
                            self.set_status(vexel_i18n::tf("edit.opened", &[("path", p)]));
                            self.note_encoding();
                        }
                        Err(e) => self.set_status(e),
                    }
                }
            }
            "tabnew" | "tabe" => {
                let mut b = if let Some(p) = arg {
                    match EditorBuffer::from_file(expand_path(p)) {
                        Ok(b) => b,
                        Err(e) => {
                            self.set_status(e);
                            return;
                        }
                    }
                } else {
                    EditorBuffer::new_empty()
                };
                Self::apply_cfg_to_buffer(&mut b, &self.app_cfg, self.cua_mode);
                self.tabs.push(b);
                self.active_tab = self.tabs.len() - 1;
                self.note_encoding();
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
        let alt = self.modifiers.alt;

        // 0. Unsaved Changes Confirmation Modal
        if self.pending_close.is_some() {
            match self.close_focus.handle_keysym(sym.raw()) {
                ModalKey::Confirm => self.execute_pending_close(),
                ModalKey::Cancel => {
                    self.pending_close = None;
                    self.dirty = true;
                }
                ModalKey::Moved => self.dirty = true,
                ModalKey::Ignored => {}
            }
            return false;
        }

        // 0a. Question before saving over something
        if let Some(pending) = self.pending_save.as_mut() {
            let can_reload = pending.conflict == SaveConflict::Changed;
            match pending.focus.handle_key(can_reload, sym) {
                Some(DiskKey::Answer(choice)) => self.resolve_pending_save(choice),
                Some(DiskKey::Focus(button)) => {
                    pending.focus = button;
                    self.dirty = true;
                }
                None => {}
            }
            return false;
        }

        // 0b. App Settings Modal (`Ctrl+,` toggles, `Esc` closes)
        if ctrl && !alt && !shift && sym == Keysym::comma {
            self.reload_app_cfg();
            self.settings_modal.toggle();
            self.dirty = true;
            return false;
        }
        if self.settings_modal.open {
            if sym == Keysym::Escape {
                self.settings_modal.close();
                self.dirty = true;
            }
            return false;
        }

        let mode = self.buf().mode;

        // Project-Wide Search Overlay (Ctrl+Shift+F)
        if self.proj_search_open {
            match sym {
                Keysym::Escape => {
                    self.proj_search_open = false;
                    self.proj_search_debounce = None;
                    self.proj_search.cancel();
                    self.dirty = true;
                    return false;
                }
                Keysym::Return | Keysym::KP_Enter => {
                    self.open_selected_search_hit();
                    return false;
                }
                Keysym::Up | Keysym::KP_Up => {
                    self.proj_search_sel = self.proj_search_sel.saturating_sub(1);
                    self.dirty = true;
                    return true;
                }
                Keysym::Down | Keysym::KP_Down => {
                    if !self.proj_search_result.hits.is_empty() {
                        self.proj_search_sel =
                            (self.proj_search_sel + 1).min(self.proj_search_result.hits.len() - 1);
                        self.dirty = true;
                    }
                    return true;
                }
                _ => {
                    match self
                        .proj_search_input
                        .handle_keysym(sym.raw(), utf8, ctrl, shift, alt)
                    {
                        TextInputEvent::Changed => {
                            self.proj_search_debounce =
                                Some(Instant::now() + Duration::from_millis(120));
                            self.proj_search_sel = 0;
                            self.dirty = true;
                            return true;
                        }
                        TextInputEvent::Moved => {
                            self.dirty = true;
                            return true;
                        }
                        _ => return false,
                    }
                }
            }
        }

        // Arrow and page keys move through the text unless a bar has the keyboard
        if !matches!(mode, VimMode::Command | VimMode::Search) {
            if let Some(nav) = nav_for_key(sym, ctrl) {
                let page = self.renderer.visible_rows.saturating_sub(2).max(6);
                self.buf_mut().navigate(nav, shift, page);
                self.sync_visible();
                self.dirty = true;
                return !matches!(
                    nav,
                    Nav::LineStart | Nav::LineEnd | Nav::DocStart | Nav::DocEnd
                );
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
                Keysym::Tab | Keysym::ISO_Left_Tab => {
                    if self.tabs.len() > 1 {
                        if shift || sym == Keysym::ISO_Left_Tab {
                            self.active_tab =
                                (self.active_tab + self.tabs.len() - 1) % self.tabs.len();
                        } else {
                            self.active_tab = (self.active_tab + 1) % self.tabs.len();
                        }
                        self.dirty = true;
                    }
                    return false;
                }
                Keysym::f | Keysym::F if shift => {
                    self.proj_search_open = true;
                    self.proj_search_input.focused = true;
                    self.proj_search_input.select_all();
                    let q = self.proj_search_input.text().to_string();
                    self.proj_search_debounce = None;
                    self.proj_search.start(self.project_root.clone(), q);
                    self.proj_search_sel = 0;
                    self.dirty = true;
                    return false;
                }
                Keysym::s | Keysym::S => {
                    if self.buf().path.is_none() {
                        self.enter_command_bar(VimMode::Command, "w ");
                    } else {
                        self.save_active(None, false, false);
                    }
                    return false;
                }
                Keysym::t | Keysym::T => {
                    let mut b = EditorBuffer::new_empty();
                    Self::apply_cfg_to_buffer(&mut b, &self.app_cfg, self.cua_mode);
                    self.tabs.push(b);
                    self.active_tab = self.tabs.len() - 1;
                    self.dirty = true;
                    return false;
                }
                Keysym::w | Keysym::W => {
                    self.close_tab(self.active_tab, false);
                    return false;
                }
                Keysym::q | Keysym::Q => {
                    self.request_close_window();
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
                Keysym::z | Keysym::Z if !matches!(mode, VimMode::Command | VimMode::Search) => {
                    if shift {
                        if self.buf_mut().redo() {
                            self.set_status("Redo");
                        }
                    } else if self.buf_mut().undo() {
                        self.set_status("Undo");
                    }
                    self.sync_visible();
                    self.dirty = true;
                    return true;
                }
                Keysym::y | Keysym::Y if !matches!(mode, VimMode::Command | VimMode::Search) => {
                    if self.buf_mut().redo() {
                        self.set_status("Redo");
                    }
                    self.sync_visible();
                    self.dirty = true;
                    return true;
                }
                Keysym::a | Keysym::A if !matches!(mode, VimMode::Command | VimMode::Search) => {
                    self.buf_mut().select_all();
                    self.dirty = true;
                    return false;
                }
                Keysym::c | Keysym::C if self.buf().selection().is_some() => {
                    let copied = self.buf_mut().copy_selection(false);
                    self.set_status(vexel_i18n::t(if copied {
                        "edit.yank_selection"
                    } else {
                        "ux.copy_failed"
                    }));
                    return false;
                }
                Keysym::x | Keysym::X if self.buf().selection().is_some() => {
                    if !self.buf_mut().copy_selection(true) {
                        self.set_status(vexel_i18n::t("ux.copy_failed"));
                        return false;
                    }
                    self.sync_visible();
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
                Keysym::d | Keysym::D
                    if matches!(
                        mode,
                        VimMode::Normal | VimMode::Visual | VimMode::VisualLine
                    ) =>
                {
                    let half = (self.renderer.visible_rows / 2).max(6);
                    self.buf_mut().move_down(half);
                    self.sync_visible();
                    self.dirty = true;
                    return true;
                }
                Keysym::u | Keysym::U
                    if matches!(
                        mode,
                        VimMode::Normal | VimMode::Visual | VimMode::VisualLine
                    ) =>
                {
                    let half = (self.renderer.visible_rows / 2).max(6);
                    self.buf_mut().move_up(half);
                    self.sync_visible();
                    self.dirty = true;
                    return true;
                }
                Keysym::v | Keysym::V if pastes_into_text(mode, self.cua_mode) => {
                    if let Some(clip) = read_wayland_clipboard() {
                        self.buf_mut().paste_text(&clip);
                        self.sync_visible();
                        self.dirty = true;
                    }
                    return false;
                }
                Keysym::f | Keysym::F => {
                    let prev = self.buf().search_query.clone();
                    self.enter_command_bar(VimMode::Search, &prev);
                    self.cmd_input.select_all();
                    return false;
                }
                _ => {}
            }
        }

        // Command & Search bar input (powered by TextInput)
        if matches!(mode, VimMode::Command | VimMode::Search) {
            match self
                .cmd_input
                .handle_keysym(sym.raw(), utf8, ctrl, shift, alt)
            {
                TextInputEvent::Cancelled => {
                    self.cmd_input.clear();
                    self.buf_mut().mode = if self.cua_mode {
                        VimMode::Insert
                    } else {
                        VimMode::Normal
                    };
                    self.dirty = true;
                    return false;
                }
                TextInputEvent::Submitted => {
                    if mode == VimMode::Command {
                        self.execute_command();
                    } else {
                        let q = self.cmd_input.text().to_string();
                        self.cmd_input.clear();
                        self.buf_mut().search_query = q;
                        self.buf_mut().mode = if self.cua_mode {
                            VimMode::Insert
                        } else {
                            VimMode::Normal
                        };
                        if !self.buf_mut().search_next(true) {
                            self.set_status(vexel_i18n::t("edit.no_match"));
                        }
                        self.sync_visible();
                        self.dirty = true;
                    }
                    return false;
                }
                TextInputEvent::Changed | TextInputEvent::Moved => {
                    self.dirty = true;
                    return true;
                }
                TextInputEvent::Ignored => return false,
            }
        }

        // INSERT mode (and CUA Standard mode editing + Shift-selection)
        if mode == VimMode::Insert
            || (self.cua_mode && matches!(mode, VimMode::Visual | VimMode::VisualLine))
        {
            match sym {
                Keysym::Escape => {
                    self.buf_mut().clear_selection();
                    if !self.cua_mode {
                        self.buf_mut().mode = VimMode::Normal;
                        self.buf_mut().move_left();
                        self.buf_mut().clamp_cursor();
                    }
                    self.dirty = true;
                    return false;
                }
                Keysym::Return | Keysym::KP_Enter => {
                    self.buf_mut().delete_selection();
                    self.buf_mut().insert_newline_autoindent();
                    self.sync_visible();
                    self.dirty = true;
                    return true;
                }
                Keysym::BackSpace => {
                    if !self.buf_mut().delete_selection() {
                        self.buf_mut().backspace();
                    }
                    self.sync_visible();
                    self.dirty = true;
                    return true;
                }
                Keysym::Delete | Keysym::KP_Delete => {
                    if !self.buf_mut().delete_selection() {
                        self.buf_mut().delete_char_under_cursor();
                    }
                    self.sync_visible();
                    self.dirty = true;
                    return true;
                }
                Keysym::Tab => {
                    self.buf_mut().type_tab();
                    self.sync_visible();
                    self.dirty = true;
                    return true;
                }
                Keysym::F3 => {
                    self.buf_mut().clear_selection();
                    if !self.buf_mut().search_next(!shift) {
                        self.set_status(vexel_i18n::t("edit.no_next_match"));
                    }
                    self.sync_visible();
                    self.dirty = true;
                    return false;
                }
                _ => {
                    if !ctrl && !alt {
                        if let Some(txt) = utf8 {
                            let clean: String = txt.chars().filter(|c| !c.is_control()).collect();
                            if !clean.is_empty() {
                                self.buf_mut().type_text(&clean);
                                self.sync_visible();
                                self.dirty = true;
                                return true;
                            }
                        }
                    }
                    return false;
                }
            }
        }

        // NORMAL / VISUAL / VISUAL-LINE modes
        if sym == Keysym::Escape {
            self.buf_mut().clear_selection();
            self.buf_mut().pending_op = None;
            self.dirty = true;
            return false;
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
                    let copied = self.buf_mut().yank_current_line();
                    self.set_status(vexel_i18n::t(if copied {
                        "edit.yank_line"
                    } else {
                        "ux.copy_failed"
                    }));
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
                    let copied = self.buf_mut().yank_or_delete_visual(false);
                    self.set_status(vexel_i18n::t(if copied {
                        "edit.yank_selection"
                    } else {
                        "ux.copy_failed"
                    }));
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
                self.buf_mut().enter_insert();
                self.dirty = true;
                false
            }
            'I' => {
                self.buf_mut().push_undo();
                self.buf_mut().move_first_non_blank();
                self.buf_mut().enter_insert();
                self.dirty = true;
                false
            }
            'a' => {
                self.buf_mut().push_undo();
                self.buf_mut().enter_insert();
                self.buf_mut().move_right();
                self.dirty = true;
                false
            }
            'A' => {
                self.buf_mut().push_undo();
                self.buf_mut().enter_insert();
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
                self.enter_command_bar(VimMode::Command, "");
                false
            }
            '/' => {
                self.enter_command_bar(VimMode::Search, "");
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

    fn can_draw_now(&self) -> bool {
        self.frame_pending_since
            .map(|t| t.elapsed() >= Duration::from_millis(33))
            .unwrap_or(true)
    }

    fn render(&mut self, qh: &QueueHandle<Self>) {
        if !self.configured || self.width < 16 || self.height < 16 {
            return;
        }
        let (phys_w, phys_h) = self.scale.buffer_size(self.width, self.height);
        let factor = self.scale.factor() as f32;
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
                input: &mut self.proj_search_input,
                result: &self.proj_search_result,
                searching: self.proj_search.pending || self.proj_search_debounce.is_some(),
                selected: self.proj_search_sel,
            })
        } else {
            None
        };

        let modal_rows = if self.settings_modal.open {
            Self::build_settings_rows(&self.app_cfg)
        } else {
            Vec::new()
        };

        let save_question = self.pending_save.as_ref().map(|p| match p.conflict {
            SaveConflict::Changed => SaveQuestion::Changed { focus: p.focus },
            SaveConflict::Exists => SaveQuestion::Exists {
                path: p.path.as_deref().unwrap_or(std::path::Path::new("")),
                focus: p.focus,
            },
        });

        self.renderer.render(
            canvas,
            &mut self.text_engine,
            &self.theme,
            factor,
            self.font_pt,
            &self.tabs,
            self.active_tab,
            self.sidebar_open,
            &self.project,
            &self.collapsed_dirs,
            self.sidebar_scroll,
            proj_search,
            &mut self.cmd_input,
            self.cua_mode,
            self.dragging_scrollbar.is_some(),
            self.pending_close.map(|_| self.close_focus),
            save_question,
            self.hovered,
            status_now,
        );

        if self.settings_modal.open {
            let title = vexel_i18n::t("ux.edit_set_title");
            let subtitle = app_config_display_path("edit");
            let reset_lbl = vexel_i18n::t("ux.app_set_reset");
            let done_lbl = vexel_i18n::t("ux.app_set_done");
            self.settings_modal.render(
                canvas,
                &mut self.text_engine,
                phys_w as f32,
                phys_h as f32,
                ui_layout_scale(factor),
                &self.theme,
                &title,
                &subtitle,
                &reset_lbl,
                &done_lbl,
                &modal_rows,
            );
        }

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
        self.scale.apply(surf, self.width, self.height);
        let _ = buffer.attach_to(surf);
        surf.damage_buffer(0, 0, phys_w as i32, phys_h as i32);
        surf.frame(qh, surf.clone());
        surf.commit();
        self.frame_pending_since = Some(Instant::now());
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

impl OutputHandler for EditApp {
    fn output_state(&mut self) -> &mut OutputState {
        &mut self.output_state
    }
    fn new_output(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_output::WlOutput) {}
    fn update_output(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_output::WlOutput) {}
    fn output_destroyed(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_output::WlOutput) {}
}

impl WindowHandler for EditApp {
    fn request_close(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &Window) {
        self.request_close_window();
    }
    fn configure(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &Window,
        configure: WindowConfigure,
        _: u32,
    ) {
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
        _: &Connection,
        _: &QueueHandle<Self>,
        _: wl_seat::WlSeat,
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

impl KeyboardHandler for EditApp {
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
        // Back from another window: that is when other programs had their chance.
        self.check_disk_changes();
        // Perhaps from another editor window with its settings open.
        self.reload_app_cfg();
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
        _: &QueueHandle<Self>,
        _: &wl_keyboard::WlKeyboard,
        _: u32,
        event: KeyEvent,
    ) {
        let repeatable = self.process_key(event.keysym, event.utf8.as_deref());
        if repeatable {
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

impl PointerHandler for EditApp {
    fn pointer_frame(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &wl_pointer::WlPointer,
        events: &[PointerEvent],
    ) {
        let bs = self.scale.factor();
        for ev in events {
            let px = (ev.position.0 * bs) as f32;
            let py = (ev.position.1 * bs) as f32;
            match ev.kind {
                PointerEventKind::Enter { .. } | PointerEventKind::Motion { .. } => {
                    self.last_pointer_px = (px, py);
                    if self.pending_save.is_some() {
                        let next_hov = self.renderer.disk_choice_at(px, py);
                        if next_hov != self.renderer.hovered_disk_choice {
                            self.renderer.hovered_disk_choice = next_hov;
                            self.dirty = true;
                        }
                        continue;
                    }
                    if self.pending_close.is_some() {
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
                    if self.settings_modal.open {
                        let ui_s = ui_layout_scale(bs as f32);
                        if self.settings_modal.on_pointer_motion(px, py, ui_s) {
                            self.dirty = true;
                        }
                        continue;
                    }
                    if let Some(grab_off) = self.dragging_scrollbar {
                        if let Some(sb) = self.renderer.editor_scrollbar {
                            let next_sr = sb.offset_for_pointer(py, grab_off);
                            if next_sr != self.buf().scroll_row {
                                self.buf_mut().scroll_row = next_sr;
                                self.dirty = true;
                            }
                        }
                        continue;
                    }
                    if self.selecting {
                        if let Some((r, c)) = self.renderer.pixel_to_doc(px, py, self.buf()) {
                            let b = self.buf_mut();
                            if b.visual_anchor.is_none() {
                                b.visual_anchor = Some((b.row, b.col));
                            }
                            b.row = r;
                            b.col = c;
                            b.clamp_cursor();
                            if b.visual_anchor != Some((b.row, b.col)) {
                                b.mode = VimMode::Visual;
                            }
                            self.dirty = true;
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
                    let h = self.renderer.hit_test(px, py);
                    if h != self.hovered {
                        self.hovered = h;
                        self.dirty = true;
                    }
                }
                PointerEventKind::Leave { .. } => {
                    if self.settings_modal.open && self.settings_modal.clear_hover() {
                        self.dirty = true;
                    }
                    if self.hovered.is_some()
                        || self.renderer.hovered_scrollbar
                        || self.renderer.hovered_confirm.is_some()
                        || self.renderer.hovered_disk_choice.is_some()
                    {
                        self.hovered = None;
                        self.renderer.hovered_scrollbar = false;
                        self.renderer.hovered_confirm = None;
                        self.renderer.hovered_disk_choice = None;
                        self.dirty = true;
                    }
                }
                PointerEventKind::Press { button, .. } if button == BTN_LEFT => {
                    self.last_pointer_px = (px, py);
                    if self.pending_save.is_some() {
                        if let Some(choice) = self.renderer.disk_choice_at(px, py) {
                            self.resolve_pending_save(choice);
                        }
                        continue;
                    }
                    if self.pending_close.is_some() {
                        if let Some((ok, cancel)) = self.renderer.confirm_rects {
                            if ok.contains(px, py) {
                                self.execute_pending_close();
                            } else if cancel.contains(px, py) {
                                self.pending_close = None;
                                self.dirty = true;
                            }
                        }
                        continue;
                    }
                    if self.settings_modal.open {
                        let ui_s = ui_layout_scale(bs as f32);
                        let (redraw, action) = self.settings_modal.on_pointer_press(px, py, ui_s);
                        if let Some(act) = action {
                            self.handle_settings_action(act);
                        } else if redraw {
                            self.dirty = true;
                        }
                        continue;
                    }
                    if self.proj_search_open {
                        if let Some(draw_res) = self.renderer.proj_search_input_draw {
                            if draw_res.action_rect.is_some_and(|r| r.contains(px, py)) {
                                self.proj_search_input.clear();
                                self.proj_search_debounce = None;
                                self.proj_search.cancel();
                                self.proj_search_result = SearchResult::default();
                                self.proj_search_sel = 0;
                                self.dirty = true;
                                continue;
                            }
                        }
                    }
                    if let Some((sb, sb_hit)) = self.renderer.hit_test_scrollbar(px, py, bs as f32)
                    {
                        match sb_hit {
                            ScrollbarHit::Thumb => {
                                self.dragging_scrollbar = Some(py - sb.thumb.y);
                                self.dirty = true;
                            }
                            ScrollbarHit::TrackAbove => {
                                let step = self.renderer.visible_rows.max(1);
                                self.buf_mut().scroll_row =
                                    self.buf().scroll_row.saturating_sub(step);
                                self.dirty = true;
                            }
                            ScrollbarHit::TrackBelow => {
                                let step = self.renderer.visible_rows.max(1);
                                let max_sr = self.buf().lines.len().saturating_sub(step);
                                self.buf_mut().scroll_row =
                                    (self.buf().scroll_row + step).min(max_sr);
                                self.dirty = true;
                            }
                            ScrollbarHit::None => {}
                        }
                        continue;
                    }
                    if let Some(hit) = self.renderer.hit_test(px, py) {
                        match hit {
                            EditHit::ToggleSidebar => {
                                self.sidebar_open = !self.sidebar_open;
                                if self.sidebar_open {
                                    self.refresh_project_entries();
                                }
                                self.dirty = true;
                            }
                            EditHit::ToggleKeyMode => {
                                self.toggle_key_mode();
                            }
                            EditHit::SelectTab(i) if i < self.tabs.len() => {
                                self.active_tab = i;
                                self.dirty = true;
                            }
                            EditHit::CloseTab(i) => self.close_tab(i, false),
                            EditHit::ScrollTabsLeft => {
                                self.dirty |= self.renderer.page_tabs(false);
                            }
                            EditHit::ScrollTabsRight => {
                                self.dirty |= self.renderer.page_tabs(true);
                            }
                            EditHit::NewTab => {
                                let mut b = EditorBuffer::new_empty();
                                Self::apply_cfg_to_buffer(&mut b, &self.app_cfg, self.cua_mode);
                                self.tabs.push(b);
                                self.active_tab = self.tabs.len() - 1;
                                self.dirty = true;
                            }
                            EditHit::OpenProjectFile(i) => {
                                if let Some(entry) = self.project.entries.get(i).cloned() {
                                    if !entry.is_dir {
                                        self.open_or_focus_file(entry.path, None);
                                    }
                                }
                            }
                            EditHit::ToggleProjectDir(i) => {
                                if let Some(entry) = self.project.entries.get(i).cloned() {
                                    if entry.is_dir {
                                        if !self.collapsed_dirs.remove(&entry.path) {
                                            self.collapsed_dirs.insert(entry.path);
                                        }
                                        self.dirty = true;
                                    }
                                }
                            }
                            EditHit::SelectSearchHit(i) => {
                                self.proj_search_sel = i;
                                self.open_selected_search_hit();
                            }
                            EditHit::ReloadFromDisk => self.reload_active(),
                            EditHit::DismissDiskNotice => {
                                self.buf_mut().dismiss_disk_notice();
                                self.dirty = true;
                            }
                            _ => {}
                        }
                        continue;
                    }
                    if let Some((r, c)) = self.renderer.pixel_to_doc(px, py, self.buf()) {
                        let click_count = match self.last_doc_click {
                            Some((t, pos, n))
                                if t.elapsed() < Duration::from_millis(380) && pos == (r, c) =>
                            {
                                (n % 3) + 1
                            }
                            _ => 1,
                        };
                        self.last_doc_click = Some((Instant::now(), (r, c), click_count));
                        if click_count == 3 {
                            self.buf_mut().select_line(r);
                            self.selecting = false;
                        } else if click_count == 2 {
                            self.buf_mut().select_word(r, c);
                            self.selecting = false;
                        } else {
                            let b = self.buf_mut();
                            b.row = r;
                            b.col = c;
                            b.clear_selection();
                            self.selecting = true;
                        }
                        self.dirty = true;
                    }
                }
                PointerEventKind::Release { button, .. } if button == BTN_LEFT => {
                    if self.settings_modal.on_pointer_release() {
                        self.dirty = true;
                    }
                    if self.dragging_scrollbar.take().is_some() {
                        self.dirty = true;
                    }
                    if self.selecting {
                        self.selecting = false;
                        let b = self.buf_mut();
                        if b.visual_anchor == Some((b.row, b.col)) {
                            b.clear_selection();
                            self.dirty = true;
                        }
                    }
                }
                PointerEventKind::Axis {
                    horizontal,
                    vertical,
                    source,
                    ..
                } => {
                    if self.pending_close.is_some() || self.pending_save.is_some() {
                        continue;
                    }
                    let axis =
                        AxisInput::new(vertical.absolute, vertical.discrete, vertical.stop, source);
                    if self.settings_modal.open {
                        let px_delta = (self.scroll.pixels(axis, 36.0) * bs) as f32;
                        if self.settings_modal.scroll_by(px_delta) {
                            self.dirty = true;
                        }
                        continue;
                    }
                    if self
                        .renderer
                        .over_scrollable_tabs(self.last_pointer_px.1, bs as f32)
                    {
                        let along = if vertical.absolute != 0.0 || vertical.discrete != 0 {
                            axis
                        } else {
                            AxisInput::new(
                                horizontal.absolute,
                                horizontal.discrete,
                                horizontal.stop,
                                source,
                            )
                        };
                        let by = self.scroll.steps(along);
                        self.dirty |= self.renderer.scroll_tabs(by as isize);
                        continue;
                    }
                    let over_sidebar = self.sidebar_open
                        && (self.last_pointer_px.0 as i32) < self.renderer.sidebar_w;
                    let row_h = if over_sidebar {
                        self.renderer.sidebar_row_h
                    } else {
                        self.renderer.cell_h
                    };
                    let delta = self.scroll.rows(axis, row_h as f64 / bs, 3.0);
                    if delta != 0 {
                        if over_sidebar {
                            let vis_count = self
                                .project
                                .entries
                                .iter()
                                .filter(|e| {
                                    !self
                                        .collapsed_dirs
                                        .iter()
                                        .any(|d| e.path != *d && e.path.starts_with(d))
                                })
                                .count()
                                + usize::from(self.project.cut);
                            let max_sb =
                                vis_count.saturating_sub(self.renderer.sidebar_visible_rows.max(1));
                            let next = (self.sidebar_scroll as isize + delta as isize)
                                .clamp(0, max_sb as isize)
                                as usize;
                            if next != self.sidebar_scroll {
                                self.sidebar_scroll = next;
                                self.dirty = true;
                            }
                        } else {
                            let max_sr = self
                                .buf()
                                .lines
                                .len()
                                .saturating_sub(self.renderer.visible_rows.max(1));
                            let cur = self.buf().scroll_row as isize;
                            self.buf_mut().scroll_row =
                                (cur + delta as isize).clamp(0, max_sr as isize) as usize;
                            self.dirty = true;
                        }
                    }
                }
                _ => {}
            }
        }
    }
}

impl ShmHandler for EditApp {
    fn shm_state(&mut self) -> &mut Shm {
        &mut self.shm
    }
}

delegate_compositor!(EditApp);
vexel_ui::delegate_fractional_scale!(EditApp);

impl vexel_ui::FractionalScaleHandler for EditApp {
    fn fractional_scale_changed(&mut self, _surface: &wl_surface::WlSurface, _factor: f64) {
        self.dirty = true;
    }
}
delegate_output!(EditApp);
delegate_shm!(EditApp);
delegate_seat!(EditApp);
delegate_keyboard!(EditApp);
delegate_pointer!(EditApp);
delegate_xdg_shell!(EditApp);
delegate_xdg_window!(EditApp);
delegate_registry!(EditApp);

impl ProvidesRegistryState for EditApp {
    fn registry(&mut self) -> &mut RegistryState {
        &mut self.registry_state
    }
    registry_handlers![OutputState, SeatState];
}

/// The tab to show after tab `closed` is gone and `left` are left: the same one as before,
/// or the next one if it was the one that closed.
fn active_after_close(active: usize, closed: usize, left: usize) -> usize {
    let active = if closed < active { active - 1 } else { active };
    active.min(left.saturating_sub(1))
}

/// The movement of an arrow or page key. With Num Lock off the number pad has them as well.
fn nav_for_key(sym: Keysym, ctrl: bool) -> Option<Nav> {
    Some(match sym {
        Keysym::Left | Keysym::KP_Left if ctrl => Nav::WordPrev,
        Keysym::Left | Keysym::KP_Left => Nav::Left,
        Keysym::Right | Keysym::KP_Right if ctrl => Nav::WordNext,
        Keysym::Right | Keysym::KP_Right => Nav::Right,
        Keysym::Up | Keysym::KP_Up => Nav::Up,
        Keysym::Down | Keysym::KP_Down => Nav::Down,
        Keysym::Page_Up | Keysym::KP_Page_Up => Nav::PageUp,
        Keysym::Page_Down | Keysym::KP_Page_Down => Nav::PageDown,
        Keysym::Home | Keysym::KP_Home if ctrl => Nav::DocStart,
        Keysym::Home | Keysym::KP_Home => Nav::LineStart,
        Keysym::End | Keysym::KP_End if ctrl => Nav::DocEnd,
        Keysym::End | Keysym::KP_End => Nav::LineEnd,
        _ => return None,
    })
}

/// Whether Ctrl+V goes into the text: not while the command or search bar has the keyboard.
fn pastes_into_text(mode: VimMode, cua: bool) -> bool {
    match mode {
        VimMode::Insert => true,
        VimMode::Command | VimMode::Search => false,
        _ => cua,
    }
}

/// Expand a leading `~` / `~/` in an ex-command path to `$HOME`, as a shell
/// would; without it `:w ~/x` created a directory literally named `~`.
fn expand_path(arg: &str) -> PathBuf {
    let home = || std::env::var_os("HOME").map(PathBuf::from);
    if arg == "~" {
        if let Some(h) = home() {
            return h;
        }
    } else if let Some(rest) = arg.strip_prefix("~/") {
        if let Some(h) = home() {
            return h.join(rest);
        }
    }
    PathBuf::from(arg)
}

fn main() {
    vexel_ui::mem::tune_allocator();
    tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info")),
        )
        .init();

    vexel_i18n::init();

    let mut tabs: Vec<EditorBuffer> = Vec::new();
    let mut open_errors: Vec<String> = Vec::new();
    for arg in std::env::args().skip(1) {
        if arg.starts_with('-') {
            continue;
        }
        let path = PathBuf::from(&arg);
        match EditorBuffer::from_file(path) {
            Ok(b) => tabs.push(b),
            Err(e) => {
                warn!("{e}");
                open_errors.push(e);
            }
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
    let scale = vexel_ui::FractionalScaling::bind(&globals, &qh).surface(&surface, &qh);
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

    let (settings_file, app_cfg) = SettingsFile::load();
    for tab in &mut tabs {
        EditApp::apply_cfg_to_buffer(tab, &app_cfg, app_cfg.cua_mode);
    }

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
        scale,
        configured: false,
        dirty: true,
        exit: false,
        theme,
        font_pt: app_cfg.font_size.clamp(8.0, 26.0),
        tabs,
        active_tab: 0,
        hovered: None,
        project_root,
        sidebar_open: app_cfg.sidebar_open,
        project: ProjectTree::default(),
        collapsed_dirs: HashSet::new(),
        sidebar_scroll: 0,
        proj_search_open: false,
        proj_search_input: TextInput::new(),
        proj_search_result: SearchResult::default(),
        proj_search_sel: 0,
        proj_search_debounce: None,
        proj_search: project_search::ProjectSearch::new(),
        cmd_input: TextInput::new(),
        cua_mode: app_cfg.cua_mode,
        app_cfg,
        settings_file,
        settings_modal: SettingsModalState::new(),
        pending_close: None,
        close_focus: ModalFocus::Cancel,
        pending_save: None,
        selecting: false,
        dragging_scrollbar: None,
        last_pointer_px: (0.0, 0.0),
        scroll: ScrollAccumulator::default(),
        last_doc_click: None,
        status_msg: String::new(),
        status_until: None,
        last_title: String::new(),
        appearance: vexel_ui::AppearanceWatcher::new(),
        frame_pending_since: None,
        text_engine: TextEngine::new(),
        renderer: EditRenderer::new(),
        canvas: None,
        pointer: None,
        keyboard: None,
        modifiers: Modifiers::default(),
        key_repeater: KeyRepeater::desktop_default(),
    };

    if app.sidebar_open {
        app.refresh_project_entries();
    }
    app.note_encoding();
    if !open_errors.is_empty() {
        // An empty window alone would look as if the file were empty.
        app.set_status_for(open_errors.join("  ·  "), Duration::from_secs(30));
    }

    info!(
        "vexel-edit started ({} tab(s), Vim modal engine active)",
        app.tabs.len()
    );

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

        if let Some(at) = app.proj_search_debounce {
            if Instant::now() >= at {
                app.proj_search_debounce = None;
                let q = app.proj_search_input.text().to_string();
                app.proj_search.start(app.project_root.clone(), q);
            }
        }
        if let Some(result) = app.proj_search.poll() {
            app.proj_search_result = result;
            app.proj_search_sel = 0;
            app.dirty = true;
        }

        if let Some(until) = app.status_until {
            if Instant::now() >= until {
                app.status_until = None;
                app.status_msg.clear();
                app.dirty = true;
            }
        }

        if app.appearance.changed() {
            if let Some(t) = query_wm_theme() {
                if t.meta.id != app.theme.meta.id
                    || (t.typography.ui_scale - app.theme.typography.ui_scale).abs() > 0.01
                {
                    app.theme = t;
                    app.dirty = true;
                }
            }
            if let Some(locale_info) = query_wm_locale() {
                if locale_info.active != vexel_i18n::current_locale() {
                    vexel_i18n::set_locale(&locale_info.active);
                    app.dirty = true;
                }
            }
        }

        app.update_title();

        if app.dirty && app.configured && app.can_draw_now() {
            app.render(&qh);
        }

        let _ = conn.flush();
        if app.exit {
            break;
        }

        if let Some(guard) = event_queue.prepare_read() {
            let mut pfds = [
                libc::pollfd {
                    fd: guard.connection_fd().as_raw_fd(),
                    events: libc::POLLIN,
                    revents: 0,
                },
                libc::pollfd {
                    fd: app.proj_search.wake_fd().unwrap_or(-1),
                    events: libc::POLLIN,
                    revents: 0,
                },
                libc::pollfd {
                    fd: app.appearance.fd().unwrap_or(-1),
                    events: libc::POLLIN,
                    revents: 0,
                },
            ];
            // Sleep until the next real deadline; the fds above wake us for everything else.
            let now = Instant::now();
            let mut deadlines: Vec<Instant> = Vec::with_capacity(3);
            if let Some(since) = app
                .frame_pending_since
                .filter(|_| app.dirty && app.configured)
            {
                // Fallback re-render when the frame callback does not come back.
                deadlines.push(since + Duration::from_millis(33));
            }
            deadlines.extend(app.proj_search_debounce);
            deadlines.extend(app.status_until);
            let mut base_ms = if app.appearance.fd().is_none() {
                4_000
            } else {
                60_000
            };
            if app.proj_search.pending && app.proj_search.wake_fd().is_none() {
                base_ms = 40;
            }
            if let Some(next) = deadlines.into_iter().min() {
                let ms = next.saturating_duration_since(now).as_millis() as i32 + 1;
                base_ms = base_ms.min(ms);
            }
            let poll_ms = app.key_repeater.poll_timeout_ms(base_ms);
            let ret = unsafe { libc::poll(pfds.as_mut_ptr(), pfds.len() as libc::nfds_t, poll_ms) };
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
    use super::{
        active_after_close, expand_path, nav_for_key, pastes_into_text, Keysym, Nav, VimMode,
    };
    use std::path::PathBuf;

    #[test]
    fn closing_a_tab_keeps_the_active_one() {
        // Three tabs, the second is active.
        assert_eq!(active_after_close(1, 0, 2), 0, "left of it");
        assert_eq!(active_after_close(1, 2, 2), 1, "right of it");
        assert_eq!(active_after_close(1, 1, 2), 1, "itself: the next one");
        assert_eq!(active_after_close(2, 2, 2), 1, "the last one");
        assert_eq!(active_after_close(2, 0, 2), 1);
    }

    #[test]
    fn the_search_bar_gets_its_own_paste() {
        for bar in [VimMode::Search, VimMode::Command] {
            assert!(!pastes_into_text(bar, true));
            assert!(!pastes_into_text(bar, false));
        }
        assert!(pastes_into_text(VimMode::Insert, false));
        assert!(pastes_into_text(VimMode::Visual, true));
        assert!(!pastes_into_text(VimMode::Normal, false));
    }

    #[test]
    fn number_pad_without_num_lock_moves_the_cursor() {
        for (pad, key) in [
            (Keysym::KP_Left, Keysym::Left),
            (Keysym::KP_Right, Keysym::Right),
            (Keysym::KP_Up, Keysym::Up),
            (Keysym::KP_Down, Keysym::Down),
            (Keysym::KP_Page_Up, Keysym::Page_Up),
            (Keysym::KP_Page_Down, Keysym::Page_Down),
            (Keysym::KP_Home, Keysym::Home),
            (Keysym::KP_End, Keysym::End),
        ] {
            for ctrl in [false, true] {
                assert!(nav_for_key(pad, ctrl).is_some());
                assert_eq!(nav_for_key(pad, ctrl), nav_for_key(key, ctrl));
            }
        }
        assert_eq!(nav_for_key(Keysym::KP_End, true), Some(Nav::DocEnd));
        // With Num Lock on they are digits.
        assert_eq!(nav_for_key(Keysym::KP_7, false), None);
    }

    #[test]
    fn expands_leading_tilde_only() {
        let home = PathBuf::from(std::env::var_os("HOME").expect("HOME"));
        assert_eq!(expand_path("~"), home);
        assert_eq!(
            expand_path("~/Documents/a.txt"),
            home.join("Documents/a.txt")
        );
        assert_eq!(expand_path("notes/~/a"), PathBuf::from("notes/~/a"));
        assert_eq!(expand_path("~other/a"), PathBuf::from("~other/a"));
        assert_eq!(expand_path("/tmp/a"), PathBuf::from("/tmp/a"));
    }
}
