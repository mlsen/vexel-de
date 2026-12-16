//! Dialog state of the file manager window and its keyboard / pointer handling.
//!
//! Each dialog kind builds a [`DialogView`] per frame; the text inputs live in
//! [`DialogState::inputs`] so the view can borrow the kind while the renderer
//! mutably borrows the inputs.

use smithay_client_toolkit::seat::keyboard::Keysym;
use vexel_ui::{TextInput, TextInputEvent};

use crate::dialogs::{BtnKind, DialogView, DlgButton, DlgHit, DlgRow, Tone};
use crate::fileops::{ConflictChoice, ConflictQuestion, EntryInfo};
use crate::fs_ops::{format_size, format_timestamp};
use crate::{keysym_to_input_key, FilesApp};

pub const BTN_CANCEL: u32 = 0;
pub const BTN_OK: u32 = 1;
pub const BTN_SKIP: u32 = 2;
pub const BTN_KEEP_BOTH: u32 = 3;
pub const BTN_REPLACE: u32 = 4;

pub const TOGGLE_APPLY_ALL: u32 = 1;

pub enum DialogKind {
    Conflict {
        q: ConflictQuestion,
        apply_all: bool,
    },
}

pub struct DialogState {
    pub kind: DialogKind,
    pub inputs: Vec<TextInput>,
    pub focus: Option<usize>,
}

impl DialogState {
    pub fn new(kind: DialogKind) -> Self {
        Self {
            kind,
            inputs: Vec::new(),
            focus: None,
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

fn file_name(p: &std::path::Path) -> String {
    p.file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| p.display().to_string())
}

impl DialogKind {
    pub fn view(&self) -> DialogView<'_> {
        match self {
            DialogKind::Conflict { q, apply_all } => {
                let both_dirs = q.src_info.as_ref().is_some_and(|i| i.is_dir)
                    && q.dst_info.as_ref().is_some_and(|i| i.is_dir);
                let dir = q
                    .dst
                    .parent()
                    .map(|p| p.display().to_string())
                    .unwrap_or_default();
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
                                &[("name", &file_name(&q.dst)), ("dir", &dir)],
                            ),
                            Tone::Normal,
                        ),
                        DlgRow::Text(
                            vexel_i18n::tf(
                                "files.ops.conflict_from",
                                &[(
                                    "dir",
                                    &q.src
                                        .parent()
                                        .map(|p| p.display().to_string())
                                        .unwrap_or_default(),
                                )],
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
                            value: *apply_all,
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
        }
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

    fn answer_conflict(&mut self, choice: ConflictChoice) {
        let Some(DialogState {
            kind: DialogKind::Conflict { q, apply_all },
            ..
        }) = self.dialog.as_ref()
        else {
            return;
        };
        let (job_id, all) = (q.job_id, *apply_all);
        if let Some(job) = self.jobs.iter().find(|j| j.id == job_id) {
            job.answer(choice, all);
        }
        if choice == ConflictChoice::Cancel || all {
            // Later questions of the same job are answered by the worker itself now.
            self.pending_conflicts.retain(|p| p.job_id != job_id);
        }
        self.close_dialog();
    }

    /// Default action for Enter.
    fn dialog_submit(&mut self) {
        let Some(state) = self.dialog.as_ref() else {
            return;
        };
        match &state.kind {
            DialogKind::Conflict { .. } => self.answer_conflict(ConflictChoice::Replace),
        }
    }

    fn dialog_cancel(&mut self) {
        let Some(state) = self.dialog.as_ref() else {
            return;
        };
        match &state.kind {
            DialogKind::Conflict { .. } => self.answer_conflict(ConflictChoice::Cancel),
        }
    }

    pub(crate) fn dialog_click(&mut self, hit: Option<DlgHit>) {
        let Some(hit) = hit else {
            // Click outside: dialogs stay open (they block on an answer), nothing to do.
            return;
        };
        match hit {
            DlgHit::Input(slot) => {
                if let Some(state) = self.dialog.as_mut() {
                    state.set_focus(Some(slot));
                }
                self.dirty = true;
            }
            DlgHit::Inside => {}
            DlgHit::Toggle(id) => self.dialog_toggle(id),
            DlgHit::Item(list, idx) => self.dialog_item(list, idx, false),
            DlgHit::Button(id) => self.dialog_button(id),
        }
    }

    fn dialog_toggle(&mut self, id: u32) {
        let Some(state) = self.dialog.as_mut() else {
            return;
        };
        if let (DialogKind::Conflict { apply_all, .. }, TOGGLE_APPLY_ALL) = (&mut state.kind, id) {
            *apply_all = !*apply_all;
        }
        self.dirty = true;
    }

    fn dialog_item(&mut self, _list: u32, _idx: usize, _activate: bool) {
        self.dirty = true;
    }

    fn dialog_button(&mut self, id: u32) {
        let Some(state) = self.dialog.as_ref() else {
            return;
        };
        match (&state.kind, id) {
            (DialogKind::Conflict { .. }, BTN_CANCEL) => {
                self.answer_conflict(ConflictChoice::Cancel)
            }
            (DialogKind::Conflict { .. }, BTN_SKIP) => self.answer_conflict(ConflictChoice::Skip),
            (DialogKind::Conflict { .. }, BTN_KEEP_BOTH) => {
                self.answer_conflict(ConflictChoice::KeepBoth)
            }
            (DialogKind::Conflict { .. }, BTN_REPLACE) => {
                self.answer_conflict(ConflictChoice::Replace)
            }
            _ => {}
        }
    }

    /// Returns `true` when the key was consumed (always, while a dialog is open).
    pub(crate) fn dialog_key(&mut self, sym: Keysym, utf8: Option<&str>) -> bool {
        if self.dialog.is_none() {
            return false;
        }
        match sym {
            Keysym::Escape => {
                self.dialog_cancel();
                return true;
            }
            Keysym::Return | Keysym::KP_Enter => {
                self.key_repeater.clear();
                self.dialog_submit();
                return true;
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
                return true;
            }
            Keysym::Up | Keysym::Down | Keysym::Page_Up | Keysym::Page_Down
                if self.dialog_list_nav(sym) =>
            {
                return true;
            }
            _ => {}
        }
        let (ctrl, shift, alt) = (
            self.modifiers.ctrl,
            self.modifiers.shift,
            self.modifiers.alt,
        );
        let changed = {
            let Some(state) = self.dialog.as_mut() else {
                return true;
            };
            let Some(f) = state.focus else {
                return true;
            };
            let Some(input) = state.inputs.get_mut(f) else {
                return true;
            };
            let key = keysym_to_input_key(sym, utf8);
            matches!(
                input.handle_key(key, utf8, ctrl, shift, alt),
                TextInputEvent::Changed | TextInputEvent::Moved
            )
        };
        if changed {
            self.dialog_inputs_changed();
            self.dirty = true;
        }
        true
    }

    fn dialog_list_nav(&mut self, _sym: Keysym) -> bool {
        false
    }

    /// Mouse wheel over an open dialog scrolls its list (if any).
    pub(crate) fn dialog_scroll(&mut self, _steps: i32) {}

    fn dialog_inputs_changed(&mut self) {}
}
