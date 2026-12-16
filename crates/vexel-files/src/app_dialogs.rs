//! Dialog state of the file manager window and the routing of keyboard / pointer
//! events into it.
//!
//! Each dialog kind builds a [`DialogView`] per frame; the text inputs live in
//! [`DialogState::inputs`] so the view can borrow the kind while the renderer mutably
//! borrows the inputs. Events are handled by taking the dialog out of the app,
//! letting the kind's handler work with full access to [`FilesApp`], and putting the
//! state back when the handler returns it.

use std::path::PathBuf;
use std::time::{Duration, Instant};

use smithay_client_toolkit::seat::keyboard::Keysym;
use vexel_ui::{TextInput, TextInputEvent};

use crate::dialogs::{
    clamp_scroll, BtnKind, DialogView, DlgButton, DlgHit, DlgRow, ListItem, Tone,
};
use crate::fileops::{ConflictChoice, ConflictQuestion, EntryInfo};
use crate::fs_ops::{format_size, format_timestamp};
use crate::mime::{self, DesktopApp};
use crate::{keysym_to_input_key, FilesApp};

pub const BTN_CANCEL: u32 = 0;
pub const BTN_OK: u32 = 1;
pub const BTN_SKIP: u32 = 2;
pub const BTN_KEEP_BOTH: u32 = 3;
pub const BTN_REPLACE: u32 = 4;

pub const TOGGLE_APPLY_ALL: u32 = 1;
pub const TOGGLE_SHOW_ALL: u32 = 2;
pub const TOGGLE_REMEMBER: u32 = 3;

pub const LIST_MAIN: u32 = 1;

/// Selection + scroll position of a dialog list.
#[derive(Debug, Clone, Copy)]
pub struct ListState {
    pub selected: usize,
    pub scroll: usize,
    pub rows: usize,
}

impl ListState {
    pub fn new(rows: usize) -> Self {
        Self {
            selected: 0,
            scroll: 0,
            rows,
        }
    }

    pub fn nav(&mut self, sym: Keysym, len: usize) -> bool {
        if len == 0 {
            return false;
        }
        let page = self.rows.max(1);
        self.selected = match sym {
            Keysym::Up => self.selected.saturating_sub(1),
            Keysym::Down => (self.selected + 1).min(len - 1),
            Keysym::Page_Up => self.selected.saturating_sub(page),
            Keysym::Page_Down => (self.selected + page).min(len - 1),
            _ => return false,
        };
        self.scroll = clamp_scroll(self.selected, self.scroll, self.rows, len);
        true
    }

    pub fn scroll_by(&mut self, steps: i32, len: usize) {
        let max = len.saturating_sub(self.rows);
        self.scroll = (self.scroll as i64 + steps as i64).clamp(0, max as i64) as usize;
    }

    pub fn clamp(&mut self, len: usize) {
        self.selected = self.selected.min(len.saturating_sub(1));
        self.scroll = clamp_scroll(self.selected, self.scroll, self.rows, len);
    }
}

pub enum DlgEvent {
    Button(u32),
    Toggle(u32),
    Item {
        list: u32,
        idx: usize,
        activate: bool,
    },
    Submit,
    Cancel,
    InputChanged,
    Nav(Keysym),
    Scroll(i32),
}

pub struct OpenWithDlg {
    pub paths: Vec<PathBuf>,
    pub mime: String,
    pub mime_desc: String,
    recommended: Vec<&'static DesktopApp>,
    pub show_all: bool,
    pub remember: bool,
    filter: String,
    pub list: ListState,
}

impl OpenWithDlg {
    pub fn new(paths: Vec<PathBuf>) -> Self {
        let db = mime::MimeDb::global();
        let mime = paths
            .first()
            .map(|p| db.type_for_path(p))
            .unwrap_or_else(|| mime::OCTET_STREAM.into());
        let assoc = mime::Associations::load();
        let mut recommended = mime::apps_for(&mime, &assoc);
        if let Some(def) = mime::default_app(&mime) {
            recommended.retain(|a| a.id != def.id);
            recommended.insert(0, def);
        }
        let mime_desc = db.describe(&mime).unwrap_or_else(|| mime.clone());
        Self {
            paths,
            show_all: recommended.is_empty(),
            mime,
            mime_desc,
            recommended,
            remember: false,
            filter: String::new(),
            list: ListState::new(8),
        }
    }

    fn apps(&self) -> Vec<&'static DesktopApp> {
        let base = if self.show_all {
            mime::visible_apps()
        } else {
            self.recommended.clone()
        };
        let f = self.filter.trim().to_lowercase();
        if f.is_empty() {
            return base;
        }
        base.into_iter()
            .filter(|a| a.name.to_lowercase().contains(&f) || a.id.to_lowercase().contains(&f))
            .collect()
    }
}

#[derive(Debug, Clone)]
pub enum ConfirmAction {
    EmptyTrash,
}

#[derive(Debug, Clone)]
pub enum PromptAction {
    RenameBookmark(PathBuf),
}

pub enum DialogKind {
    /// One text field + OK.
    Prompt {
        title: String,
        label: String,
        ok: String,
        action: PromptAction,
    },
    Confirm {
        title: String,
        message: String,
        ok: String,
        action: ConfirmAction,
    },
    Conflict {
        q: ConflictQuestion,
        apply_all: bool,
    },
    OpenWith(OpenWithDlg),
}

pub struct DialogState {
    pub kind: DialogKind,
    pub inputs: Vec<TextInput>,
    pub focus: Option<usize>,
    last_item_click: Option<(Instant, u32, usize)>,
}

impl DialogState {
    pub fn new(kind: DialogKind) -> Self {
        Self {
            kind,
            inputs: Vec::new(),
            focus: None,
            last_item_click: None,
        }
    }

    pub fn with_inputs(mut self, texts: &[&str]) -> Self {
        self.inputs = texts
            .iter()
            .map(|t| {
                let mut i = TextInput::new();
                i.set_text(*t);
                i
            })
            .collect();
        self.set_focus(if self.inputs.is_empty() {
            None
        } else {
            Some(0)
        });
        self
    }

    pub fn set_focus(&mut self, focus: Option<usize>) {
        self.focus = focus;
        for (i, input) in self.inputs.iter_mut().enumerate() {
            input.focused = Some(i) == focus;
        }
    }

    pub fn input_text(&self, slot: usize) -> &str {
        self.inputs.get(slot).map(|i| i.text()).unwrap_or("")
    }
}

fn info_line(info: &Option<EntryInfo>) -> String {
    match info {
        Some(i) if i.is_dir => format!(
            "{} · {}",
            vexel_i18n::t("files.kind.dir"),
            format_timestamp(i.modified_secs)
        ),
        Some(i) => format!(
            "{} · {}",
            format_size(i.size),
            format_timestamp(i.modified_secs)
        ),
        None => "—".into(),
    }
}

pub fn file_name(p: &std::path::Path) -> String {
    p.file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| p.display().to_string())
}

fn parent_display(p: &std::path::Path) -> String {
    p.parent()
        .map(|p| p.display().to_string())
        .unwrap_or_default()
}

impl DialogKind {
    pub fn view(&self) -> DialogView<'_> {
        match self {
            DialogKind::Prompt {
                title, label, ok, ..
            } => DialogView {
                title: title.clone(),
                rows: vec![DlgRow::Input {
                    label: label.clone(),
                    slot: 0,
                    placeholder: String::new(),
                }],
                buttons: vec![
                    DlgButton::new(BTN_CANCEL, vexel_i18n::t("common.cancel"), BtnKind::Normal),
                    DlgButton::new(BTN_OK, ok.clone(), BtnKind::Primary),
                ],
                width: 420.0,
            },
            DialogKind::Confirm {
                title, message, ok, ..
            } => DialogView {
                title: title.clone(),
                rows: vec![DlgRow::Text(message.clone(), Tone::Normal)],
                buttons: vec![
                    DlgButton::new(BTN_CANCEL, vexel_i18n::t("common.cancel"), BtnKind::Normal),
                    DlgButton::new(BTN_OK, ok.clone(), BtnKind::Danger),
                ],
                width: 420.0,
            },
            DialogKind::Conflict { q, apply_all } => conflict_view(q, *apply_all),
            DialogKind::OpenWith(d) => open_with_view(d),
        }
    }
}

fn conflict_view(q: &ConflictQuestion, apply_all: bool) -> DialogView<'static> {
    let both_dirs = q.src_info.as_ref().is_some_and(|i| i.is_dir)
        && q.dst_info.as_ref().is_some_and(|i| i.is_dir);
    DialogView {
        title: if both_dirs {
            vexel_i18n::t("files.ops.conflict_dir_title")
        } else {
            vexel_i18n::t("files.ops.conflict_title")
        },
        rows: vec![
            DlgRow::Text(
                vexel_i18n::tf(
                    "files.ops.conflict_msg",
                    &[
                        ("name", &file_name(&q.dst)),
                        ("dir", &parent_display(&q.dst)),
                    ],
                ),
                Tone::Normal,
            ),
            DlgRow::Text(
                vexel_i18n::tf(
                    "files.ops.conflict_from",
                    &[("dir", &parent_display(&q.src))],
                ),
                Tone::Muted,
            ),
            DlgRow::Separator,
            DlgRow::Field(vexel_i18n::t("files.ops.existing"), info_line(&q.dst_info)),
            DlgRow::Field(vexel_i18n::t("files.ops.incoming"), info_line(&q.src_info)),
            DlgRow::Separator,
            DlgRow::Toggle {
                id: TOGGLE_APPLY_ALL,
                label: vexel_i18n::t("files.ops.apply_all"),
                value: apply_all,
            },
        ],
        buttons: vec![
            DlgButton::new(BTN_CANCEL, vexel_i18n::t("common.cancel"), BtnKind::Normal),
            DlgButton::new(BTN_SKIP, vexel_i18n::t("files.ops.skip"), BtnKind::Normal),
            DlgButton::new(
                BTN_KEEP_BOTH,
                vexel_i18n::t("files.ops.keep_both"),
                BtnKind::Normal,
            ),
            DlgButton::new(
                BTN_REPLACE,
                if both_dirs {
                    vexel_i18n::t("files.ops.merge")
                } else {
                    vexel_i18n::t("files.ops.replace")
                },
                BtnKind::Primary,
            ),
        ],
        width: 470.0,
    }
}

fn open_with_view(d: &OpenWithDlg) -> DialogView<'static> {
    let apps = d.apps();
    let target = if d.paths.len() == 1 {
        file_name(&d.paths[0])
    } else {
        vexel_i18n::tf(
            "files.open_with.n_files",
            &[("count", &d.paths.len().to_string())],
        )
    };
    let items: Vec<ListItem> = apps
        .iter()
        .map(|a| {
            let mut it = ListItem::new(
                a.name.clone(),
                a.id.trim_end_matches(".desktop").to_string(),
            );
            it.badge = Some(
                a.name
                    .chars()
                    .filter(|c| c.is_alphanumeric())
                    .take(2)
                    .collect::<String>()
                    .to_uppercase(),
            );
            it
        })
        .collect();
    let mut rows = vec![
        DlgRow::Text(target, Tone::Normal),
        DlgRow::Text(format!("{} · {}", d.mime_desc, d.mime), Tone::Muted),
        DlgRow::Input {
            label: vexel_i18n::t("files.open_with.filter"),
            slot: 0,
            placeholder: vexel_i18n::t("files.open_with.filter_hint"),
        },
    ];
    if items.is_empty() {
        rows.push(DlgRow::Text(
            vexel_i18n::t("files.open_with.none"),
            Tone::Muted,
        ));
    }
    rows.push(DlgRow::List {
        id: LIST_MAIN,
        items,
        selected: Some(d.list.selected),
        scroll: d.list.scroll,
        rows: d.list.rows,
    });
    rows.push(DlgRow::Toggle {
        id: TOGGLE_SHOW_ALL,
        label: vexel_i18n::t("files.open_with.show_all"),
        value: d.show_all,
    });
    rows.push(DlgRow::Toggle {
        id: TOGGLE_REMEMBER,
        label: vexel_i18n::tf("files.open_with.remember", &[("type", &d.mime_desc)]),
        value: d.remember,
    });
    DialogView {
        title: vexel_i18n::t("files.open_with.title"),
        rows,
        buttons: vec![
            DlgButton::new(BTN_CANCEL, vexel_i18n::t("common.cancel"), BtnKind::Normal),
            DlgButton::new(BTN_OK, vexel_i18n::t("common.open"), BtnKind::Primary)
                .enabled(!apps.is_empty()),
        ],
        width: 520.0,
    }
}

impl FilesApp {
    pub(crate) fn open_dialog(&mut self, state: DialogState) {
        self.close_context_menu();
        self.key_repeater.clear();
        self.dialog = Some(state);
        self.dialog_hover = None;
        self.dirty = true;
    }

    pub(crate) fn close_dialog(&mut self) {
        if self.dialog.take().is_some() {
            self.dialog_layout = Default::default();
            self.dialog_hover = None;
            self.key_repeater.clear();
            self.dirty = true;
        }
        self.show_next_conflict();
    }

    /// Shows the oldest pending conflict question if no other dialog is open.
    pub(crate) fn show_next_conflict(&mut self) {
        if self.dialog.is_some() {
            return;
        }
        if let Some(q) = self.pending_conflicts.pop_front() {
            self.open_dialog(DialogState::new(DialogKind::Conflict {
                q,
                apply_all: false,
            }));
        }
    }

    pub(crate) fn confirm_dialog(
        &mut self,
        title: String,
        message: String,
        ok: String,
        action: ConfirmAction,
    ) {
        self.open_dialog(DialogState::new(DialogKind::Confirm {
            title,
            message,
            ok,
            action,
        }));
    }

    pub(crate) fn prompt_dialog(
        &mut self,
        title: String,
        label: String,
        initial: &str,
        ok: String,
        action: PromptAction,
    ) {
        self.open_dialog(
            DialogState::new(DialogKind::Prompt {
                title,
                label,
                ok,
                action,
            })
            .with_inputs(&[initial]),
        );
    }

    pub(crate) fn open_with_dialog(&mut self, paths: Vec<PathBuf>) {
        if paths.is_empty() {
            return;
        }
        self.open_dialog(
            DialogState::new(DialogKind::OpenWith(OpenWithDlg::new(paths))).with_inputs(&[""]),
        );
    }

    /// Routes one event into the open dialog.
    fn dialog_event(&mut self, ev: DlgEvent) {
        let Some(state) = self.dialog.take() else {
            return;
        };
        self.dirty = true;
        let next = match &state.kind {
            DialogKind::Prompt { action, .. } => match ev {
                DlgEvent::Cancel | DlgEvent::Button(BTN_CANCEL) => None,
                DlgEvent::Submit | DlgEvent::Button(BTN_OK) => {
                    let (action, text) = (action.clone(), state.input_text(0).to_string());
                    self.dialog_layout = Default::default();
                    self.prompted(action, text);
                    None
                }
                _ => Some(state),
            },
            DialogKind::Confirm { action, .. } => match ev {
                DlgEvent::Cancel | DlgEvent::Button(BTN_CANCEL) => None,
                DlgEvent::Submit | DlgEvent::Button(BTN_OK) => {
                    let action = action.clone();
                    self.dialog_layout = Default::default();
                    self.confirmed(action);
                    None
                }
                _ => Some(state),
            },
            DialogKind::Conflict { .. } => self.conflict_event(state, ev),
            DialogKind::OpenWith(_) => self.open_with_event(state, ev),
        };
        match next {
            Some(st) => self.dialog = Some(st),
            None => {
                self.dialog_layout = Default::default();
                self.dialog_hover = None;
                self.key_repeater.clear();
                self.show_next_conflict();
            }
        }
    }

    fn conflict_event(&mut self, mut state: DialogState, ev: DlgEvent) -> Option<DialogState> {
        let DialogKind::Conflict { q, apply_all } = &mut state.kind else {
            return Some(state);
        };
        let choice = match ev {
            DlgEvent::Toggle(TOGGLE_APPLY_ALL) => {
                *apply_all = !*apply_all;
                return Some(state);
            }
            DlgEvent::Button(BTN_CANCEL) | DlgEvent::Cancel => ConflictChoice::Cancel,
            DlgEvent::Button(BTN_SKIP) => ConflictChoice::Skip,
            DlgEvent::Button(BTN_KEEP_BOTH) => ConflictChoice::KeepBoth,
            DlgEvent::Button(BTN_REPLACE) | DlgEvent::Submit => ConflictChoice::Replace,
            _ => return Some(state),
        };
        let (job_id, all) = (q.job_id, *apply_all);
        if let Some(job) = self.jobs.iter().find(|j| j.id == job_id) {
            job.answer(choice, all);
        }
        if choice == ConflictChoice::Cancel || all {
            // Later questions of this job are answered by the worker itself now.
            self.pending_conflicts.retain(|p| p.job_id != job_id);
        }
        None
    }

    fn open_with_event(&mut self, mut state: DialogState, ev: DlgEvent) -> Option<DialogState> {
        let filter = state.input_text(0).to_string();
        let DialogKind::OpenWith(d) = &mut state.kind else {
            return Some(state);
        };
        let len = d.apps().len();
        match ev {
            DlgEvent::Cancel | DlgEvent::Button(BTN_CANCEL) => return None,
            DlgEvent::Toggle(TOGGLE_SHOW_ALL) => {
                d.show_all = !d.show_all;
                d.list = ListState::new(d.list.rows);
            }
            DlgEvent::Toggle(TOGGLE_REMEMBER) => d.remember = !d.remember,
            DlgEvent::InputChanged => {
                d.filter = filter;
                d.list = ListState::new(d.list.rows);
            }
            DlgEvent::Nav(sym) => {
                d.list.nav(sym, len);
            }
            DlgEvent::Scroll(steps) => d.list.scroll_by(steps, len),
            DlgEvent::Item { idx, activate, .. } => {
                d.list.selected = idx;
                d.list.clamp(len);
                if activate {
                    return self.open_with_launch(state);
                }
            }
            DlgEvent::Submit | DlgEvent::Button(BTN_OK) => return self.open_with_launch(state),
            _ => {}
        }
        Some(state)
    }

    fn open_with_launch(&mut self, state: DialogState) -> Option<DialogState> {
        let DialogKind::OpenWith(d) = &state.kind else {
            return None;
        };
        let Some(app) = d.apps().get(d.list.selected).copied() else {
            return Some(state);
        };
        if d.remember {
            if let Err(e) = mime::set_default(&d.mime, &app.id) {
                self.set_status(vexel_i18n::tf(
                    "files.status.error",
                    &[("error", &e.to_string())],
                ));
            }
        }
        match mime::launch(app, &d.paths) {
            Ok(()) => self.set_status(vexel_i18n::tf(
                "files.open_with.opened",
                &[("app", &app.name)],
            )),
            Err(e) => self.set_status(vexel_i18n::tf("files.status.error", &[("error", &e)])),
        }
        None
    }

    pub(crate) fn dialog_click(&mut self, hit: Option<DlgHit>) {
        match hit {
            // Clicks outside keep the dialog: several of them block a job on an answer.
            None | Some(DlgHit::Inside) => {}
            Some(DlgHit::Input(slot)) => {
                if let Some(state) = self.dialog.as_mut() {
                    state.set_focus(Some(slot));
                }
                self.dirty = true;
            }
            Some(DlgHit::Toggle(id)) => self.dialog_event(DlgEvent::Toggle(id)),
            Some(DlgHit::Button(id)) => self.dialog_event(DlgEvent::Button(id)),
            Some(DlgHit::Item(list, idx)) => {
                let activate = self.dialog.as_mut().is_some_and(|st| {
                    let dbl = st.last_item_click.is_some_and(|(t, l, i)| {
                        l == list && i == idx && t.elapsed() < Duration::from_millis(400)
                    });
                    st.last_item_click = if dbl {
                        None
                    } else {
                        Some((Instant::now(), list, idx))
                    };
                    dbl
                });
                self.dialog_event(DlgEvent::Item {
                    list,
                    idx,
                    activate,
                });
            }
        }
    }

    /// Mouse wheel over an open dialog scrolls its list (if any).
    pub(crate) fn dialog_scroll(&mut self, steps: i32) {
        self.dialog_event(DlgEvent::Scroll(steps));
    }

    /// Handles a key while a dialog is open (all keys are consumed).
    pub(crate) fn dialog_key(&mut self, sym: Keysym, utf8: Option<&str>) {
        match sym {
            Keysym::Escape => return self.dialog_event(DlgEvent::Cancel),
            Keysym::Return | Keysym::KP_Enter => {
                self.key_repeater.clear();
                return self.dialog_event(DlgEvent::Submit);
            }
            Keysym::Tab | Keysym::ISO_Left_Tab => {
                if let Some(state) = self.dialog.as_mut() {
                    let n = state.inputs.len();
                    if n > 0 {
                        let back = sym == Keysym::ISO_Left_Tab || self.modifiers.shift;
                        let next = match state.focus {
                            Some(f) if back => (f + n - 1) % n,
                            Some(f) => (f + 1) % n,
                            None => 0,
                        };
                        state.set_focus(Some(next));
                        self.dirty = true;
                    }
                }
                return;
            }
            Keysym::Up | Keysym::Down | Keysym::Page_Up | Keysym::Page_Down => {
                return self.dialog_event(DlgEvent::Nav(sym));
            }
            _ => {}
        }
        let (ctrl, shift, alt) = (
            self.modifiers.ctrl,
            self.modifiers.shift,
            self.modifiers.alt,
        );
        let result = {
            let Some(state) = self.dialog.as_mut() else {
                return;
            };
            let Some(input) = state.focus.and_then(|f| state.inputs.get_mut(f)) else {
                return;
            };
            input.handle_key(keysym_to_input_key(sym, utf8), utf8, ctrl, shift, alt)
        };
        match result {
            TextInputEvent::Changed => self.dialog_event(DlgEvent::InputChanged),
            TextInputEvent::Moved => self.dirty = true,
            _ => {}
        }
    }
}
