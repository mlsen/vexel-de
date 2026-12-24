//! Dialog state of the file manager window and the routing of keyboard / pointer
//! events into it.
//!
//! Each dialog kind builds a [`DialogView`] per frame; the text inputs live in
//! [`DialogState::inputs`] so the view can borrow the kind while the renderer mutably
//! borrows the inputs. Events are handled by taking the dialog out of the app,
//! letting the kind's handler work with full access to [`FilesApp`], and putting the
//! state back when the handler returns it.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use smithay_client_toolkit::seat::keyboard::Keysym;
use vexel_ui::{ModalFocus, ModalKey, TextInput, TextInputEvent};

use crate::dialogs::{
    clamp_scroll, fitting_list_rows, BtnKind, DialogView, DlgButton, DlgHit, DlgRow, ListItem, Tone,
};
use crate::fileops::{ConflictChoice, ConflictQuestion, EntryInfo};
use crate::fs_ops::{format_size, format_timestamp};
use crate::mime::{self, DesktopApp};
use crate::rename;
use crate::ui::InputMode;
use crate::{keysym_to_input_key, Closing, FilesApp};

pub const BTN_CANCEL: u32 = 0;
pub const BTN_OK: u32 = 1;
pub const BTN_SKIP: u32 = 2;
pub const BTN_KEEP_BOTH: u32 = 3;
pub const BTN_REPLACE: u32 = 4;

pub const TOGGLE_APPLY_ALL: u32 = 1;
pub const TOGGLE_SHOW_ALL: u32 = 2;
pub const TOGGLE_REMEMBER: u32 = 3;
pub const TOGGLE_EXEC: u32 = 4;

pub const BTN_HASH: u32 = 10;
pub const BTN_COPY_HASH: u32 = 11;
pub const BTN_OPEN_WITH: u32 = 12;
pub const BTN_OPEN: u32 = 13;
pub const BTN_VERSIONS: u32 = 16;
pub const BTN_STOP: u32 = 17;

pub const LIST_MAIN: u32 = 1;
pub const TOGGLE_MATCH_CASE: u32 = 5;
pub const TOGGLE_DELETE_ARCHIVES: u32 = 6;
pub const CHIPS_MODE: u32 = 20;
pub const CHIPS_CASE: u32 = 21;
pub const CHIPS_FORMAT: u32 = 22;

/// "Delete archives afterwards" as left last time in the recursive-extract dialog.
static LAST_UNPACK_DELETE: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

/// Format picked last time in the compress dialog (index into `Format::ALL`).
static LAST_FORMAT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// Selection + scroll position of a dialog list.
#[derive(Debug, Clone, Copy)]
pub struct ListState {
    pub selected: usize,
    pub scroll: usize,
    /// Rows drawn at the moment.
    pub rows: usize,
    /// Rows drawn where the window is tall enough.
    max_rows: usize,
}

impl ListState {
    pub fn new(rows: usize) -> Self {
        Self {
            selected: 0,
            scroll: 0,
            rows,
            max_rows: rows,
        }
    }

    /// Back to the top, for another set of items.
    pub fn restart(&mut self) {
        self.selected = 0;
        self.scroll = 0;
    }

    /// Takes over how many rows fit into the window.
    pub fn fit(&mut self, fitting: usize, len: usize) {
        let rows = self.max_rows.min(fitting).max(1);
        if rows != self.rows {
            self.rows = rows;
            self.clamp(len);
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
    /// A key no text field took (dialogs without a focused input).
    Key(Keysym),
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
    /// File picker, save mode: replace an existing file.
    Overwrite(PathBuf),
    ClearRecent,
}

#[derive(Debug, Clone)]
pub enum PromptAction {
    RenameBookmark(PathBuf),
}

/// Properties of one or more files / folders.
pub struct PropsDlg {
    pub paths: Vec<PathBuf>,
    meta: Option<std::fs::Metadata>,
    link_target: Option<PathBuf>,
    mime: String,
    mime_desc: String,
    default_app: Option<String>,
    measure: Option<crate::props::Measure>,
    hash: Option<crate::props::HashJob>,
    pub error: Option<String>,
    /// Snapshots may hold older versions (offers "Previous versions").
    versions: bool,
}

impl PropsDlg {
    pub fn new(paths: Vec<PathBuf>) -> Self {
        let single = (paths.len() == 1).then(|| paths[0].clone());
        let meta = single
            .as_ref()
            .and_then(|p| std::fs::symlink_metadata(p).ok());
        let link_target = single
            .as_ref()
            .filter(|_| meta.as_ref().is_some_and(|m| m.file_type().is_symlink()))
            .and_then(|p| std::fs::read_link(p).ok());
        let db = mime::MimeDb::global();
        let mime = single
            .as_ref()
            .map(|p| db.type_for_path(p))
            .unwrap_or_default();
        let mime_desc = db.describe(&mime).unwrap_or_else(|| mime.clone());
        let is_dir = single.as_ref().is_some_and(|p| p.is_dir());
        let default_app = (single.is_some() && !is_dir)
            .then(|| mime::default_app(&mime).map(|a| a.name.clone()))
            .flatten();
        let needs_measure = single.is_none() || is_dir;
        Self {
            measure: needs_measure.then(|| crate::props::Measure::spawn(paths.clone())),
            paths,
            meta,
            link_target,
            mime,
            mime_desc,
            default_app,
            hash: None,
            error: None,
            versions: single
                .as_ref()
                .is_some_and(|p| crate::snapshot_ui::has_versions(p)),
        }
    }

    /// Whether the dialog still waits for background work (keeps redrawing).
    pub fn busy(&self) -> bool {
        self.measure.as_ref().is_some_and(|m| !m.snapshot().done)
            || self.hash.as_ref().is_some_and(|h| h.result().is_none())
    }

    fn is_file(&self) -> bool {
        self.paths.len() == 1 && self.meta.as_ref().is_some_and(|m| !m.is_dir())
    }

    fn can_chmod(&self) -> bool {
        self.meta.as_ref().is_some_and(|m| {
            use std::os::unix::fs::MetadataExt;
            m.is_file()
                && (m.uid() == crate::props::current_uid() || crate::props::current_uid() == 0)
        })
    }
}

fn size_line(st: &crate::props::DirStats) -> String {
    let mut s = vexel_i18n::tf(
        "files.props.size_tree",
        &[
            ("size", &format_size(st.bytes)),
            ("files", &st.files.to_string()),
            ("dirs", &st.dirs.to_string()),
        ],
    );
    if !st.done {
        s.push_str(" …");
    }
    if st.errors > 0 {
        s.push_str(&vexel_i18n::tf(
            "files.props.unreadable",
            &[("count", &st.errors.to_string())],
        ));
    }
    s
}

fn props_view(d: &PropsDlg) -> DialogView<'static> {
    use std::os::unix::fs::MetadataExt;
    let t = |k: &str| vexel_i18n::t(k);
    let mut rows = Vec::new();
    let mut buttons = Vec::new();
    if d.paths.len() == 1 {
        let p = &d.paths[0];
        rows.push(DlgRow::Text(file_name(p), Tone::Heading));
        if let Some(e) = &d.error {
            rows.push(DlgRow::Text(e.clone(), Tone::Error));
        }
        let Some(meta) = &d.meta else {
            rows.push(DlgRow::Text(t("files.props.unreadable_one"), Tone::Error));
            return DialogView {
                title: t("files.props.title"),
                rows,
                buttons: vec![DlgButton::new(BTN_OK, t("common.close"), BtnKind::Primary)],
                width: 500.0,
            };
        };
        rows.push(DlgRow::Field(
            t("files.props.kind"),
            format!("{} ({})", d.mime_desc, d.mime),
        ));
        rows.push(DlgRow::Field(
            t("files.props.location"),
            p.parent().map(crate::trash::tilde).unwrap_or_default(),
        ));
        if let Some(target) = &d.link_target {
            rows.push(DlgRow::Field(
                t("files.props.link_target"),
                target.display().to_string(),
            ));
        }
        let size = match d.measure.as_ref() {
            Some(m) => size_line(&m.snapshot()),
            None => format!(
                "{} ({} {})",
                format_size(meta.len()),
                group_digits(meta.len()),
                t("files.props.bytes")
            ),
        };
        rows.push(DlgRow::Field(t("files.props.size"), size));
        rows.push(DlgRow::Separator);
        rows.push(DlgRow::Field(
            t("files.props.modified"),
            format_timestamp(meta.mtime()),
        ));
        rows.push(DlgRow::Field(
            t("files.props.accessed"),
            format_timestamp(meta.atime()),
        ));
        rows.push(DlgRow::Field(
            t("files.props.changed"),
            format_timestamp(meta.ctime()),
        ));
        rows.push(DlgRow::Separator);
        rows.push(DlgRow::Field(
            t("files.props.owner"),
            format!(
                "{} · {}",
                crate::props::user_name(meta.uid()),
                crate::props::group_name(meta.gid())
            ),
        ));
        rows.push(DlgRow::Field(
            t("files.props.perms"),
            format!(
                "{} ({:o})",
                crate::props::mode_string(meta.mode()),
                meta.mode() & 0o7777
            ),
        ));
        if d.can_chmod() {
            rows.push(DlgRow::Toggle {
                id: TOGGLE_EXEC,
                label: t("files.props.executable"),
                value: crate::props::is_executable(meta.mode()),
            });
        }
        if d.is_file() {
            rows.push(DlgRow::Field(
                t("files.props.opens_with"),
                d.default_app.clone().unwrap_or_else(|| "—".into()),
            ));
            rows.push(DlgRow::Separator);
            match d.hash.as_ref() {
                None => buttons.push(DlgButton::new(
                    BTN_HASH,
                    t("files.props.hash_btn"),
                    BtnKind::Normal,
                )),
                Some(h) => match h.result() {
                    None => {
                        rows.push(DlgRow::Text(t("files.props.hashing"), Tone::Muted));
                        rows.push(DlgRow::Progress(h.fraction()));
                    }
                    Some(Ok(hex)) => {
                        rows.push(DlgRow::Text("SHA-256".into(), Tone::Muted));
                        rows.push(DlgRow::Text(hex, Tone::Mono));
                        buttons.push(DlgButton::new(
                            BTN_COPY_HASH,
                            t("files.props.copy_hash"),
                            BtnKind::Normal,
                        ));
                    }
                    Some(Err(e)) => rows.push(DlgRow::Text(e, Tone::Error)),
                },
            }
            buttons.push(DlgButton::new(
                BTN_OPEN_WITH,
                t("files.ctx.open_with"),
                BtnKind::Normal,
            ));
        }
    } else {
        rows.push(DlgRow::Text(n_items(d.paths.len()), Tone::Heading));
        let parents: std::collections::HashSet<_> =
            d.paths.iter().filter_map(|p| p.parent()).collect();
        if parents.len() == 1 {
            if let Some(dir) = parents.into_iter().next() {
                rows.push(DlgRow::Field(
                    t("files.props.location"),
                    crate::trash::tilde(dir),
                ));
            }
        }
        if let Some(m) = d.measure.as_ref() {
            rows.push(DlgRow::Field(
                t("files.props.size"),
                size_line(&m.snapshot()),
            ));
        }
    }
    if d.versions {
        buttons.push(DlgButton::new(
            BTN_VERSIONS,
            t("files.snap.menu"),
            BtnKind::Normal,
        ));
    }
    buttons.push(DlgButton::new(BTN_OK, t("common.close"), BtnKind::Primary));
    DialogView {
        title: t("files.props.title"),
        rows,
        // Room for the extra button next to hash / open with.
        width: if d.versions { 660.0 } else { 540.0 },
        buttons,
    }
}

/// `1234567` -> `1.234.567` (German) / `1,234,567`.
pub fn group_digits(n: u64) -> String {
    let sep = if vexel_i18n::t("files.props.bytes") == "Bytes" {
        '.'
    } else {
        ','
    };
    let s = n.to_string();
    let mut out = String::new();
    for (i, c) in s.chars().enumerate() {
        if i > 0 && (s.len() - i).is_multiple_of(3) {
            out.push(sep);
        }
        out.push(c);
    }
    out
}

/// Quick look (Space) at the selected entry; arrows move through the folder.
pub struct PreviewDlg {
    pub pane: usize,
    pub path: PathBuf,
    pub info: String,
    pub preview: crate::preview::Preview,
}

impl PreviewDlg {
    pub fn new(pane: usize, entry: &crate::fs_ops::FileEntry) -> Self {
        let info = if entry.is_dir {
            vexel_i18n::t("files.kind.dir")
        } else {
            let db = mime::MimeDb::global();
            let mime = db.type_for_path(&entry.path);
            format!(
                "{} · {} · {}",
                db.describe(&mime).unwrap_or(mime),
                format_size(entry.size),
                entry.modified_str
            )
        };
        Self {
            pane,
            path: entry.path.clone(),
            info,
            preview: crate::preview::Preview::load(entry.path.clone(), 1200),
        }
    }
}

fn preview_view(d: &PreviewDlg) -> DialogView<'_> {
    use crate::preview::Content;
    let mut rows = vec![DlgRow::Text(d.info.clone(), Tone::Muted)];
    match d.preview.content() {
        None => rows.push(DlgRow::Text(
            vexel_i18n::t("files.preview.loading"),
            Tone::Muted,
        )),
        Some(Content::Image(img)) => rows.push(DlgRow::Image(
            crate::dialogs::DlgImage {
                rgba: &img.rgba,
                width: img.width,
                height: img.height,
            },
            560.0,
        )),
        Some(Content::Text { text, truncated }) => {
            rows.push(DlgRow::Code(text.clone(), 30));
            if *truncated || text.lines().count() > 30 {
                rows.push(DlgRow::Text(
                    vexel_i18n::t("files.preview.more"),
                    Tone::Muted,
                ));
            }
        }
        Some(Content::Dir { files, dirs }) => rows.push(DlgRow::Text(
            vexel_i18n::tf(
                "files.preview.dir",
                &[("files", &files.to_string()), ("dirs", &dirs.to_string())],
            ),
            Tone::Normal,
        )),
        Some(Content::None) => rows.push(DlgRow::Text(
            vexel_i18n::t("files.preview.none"),
            Tone::Muted,
        )),
    }
    rows.push(DlgRow::Text(
        vexel_i18n::t("files.preview.hint"),
        Tone::Muted,
    ));
    DialogView {
        title: file_name(&d.path),
        rows,
        buttons: vec![
            DlgButton::new(BTN_CANCEL, vexel_i18n::t("common.close"), BtnKind::Normal),
            DlgButton::new(BTN_OPEN, vexel_i18n::t("common.open"), BtnKind::Primary),
        ],
        width: 820.0,
    }
}

/// Renaming several selected entries at once.
pub struct BatchRenameDlg {
    pub dir: PathBuf,
    pub olds: Vec<String>,
    pub rules: rename::Rules,
    pub list: ListState,
    news: Vec<String>,
    problems: Vec<Option<rename::Problem>>,
}

impl BatchRenameDlg {
    pub fn new(dir: PathBuf, olds: Vec<String>) -> Self {
        let mut d = Self {
            dir,
            olds,
            rules: rename::Rules {
                mode: rename::Mode::Replace,
                find: String::new(),
                replace: String::new(),
                match_case: false,
                pattern: "{name} {nn}{ext}".into(),
                start: 1,
                case: rename::CaseKind::Lower,
            },
            list: ListState::new(9),
            news: Vec::new(),
            problems: Vec::new(),
        };
        d.recompute();
        d
    }

    fn recompute(&mut self) {
        self.news = rename::new_names(&self.olds, &self.rules);
        self.problems = rename::check(&self.dir, &self.olds, &self.news);
    }

    /// Input texts for the current mode (the case mode has none).
    fn input_texts(&self) -> Vec<String> {
        match self.rules.mode {
            rename::Mode::Replace => vec![self.rules.find.clone(), self.rules.replace.clone()],
            rename::Mode::Pattern => vec![self.rules.pattern.clone(), self.rules.start.to_string()],
            rename::Mode::Case => Vec::new(),
        }
    }

    pub fn changes(&self) -> Vec<(PathBuf, PathBuf)> {
        self.olds
            .iter()
            .zip(&self.news)
            .filter(|(o, n)| o != n)
            .map(|(o, n)| (self.dir.join(o), self.dir.join(n)))
            .collect()
    }

    fn valid(&self) -> bool {
        self.problems.iter().all(Option::is_none) && self.olds != self.news
    }
}

fn batch_rename_view(d: &BatchRenameDlg) -> DialogView<'static> {
    use rename::{CaseKind, Mode, Problem};
    let mut rows = vec![
        DlgRow::Text(
            vexel_i18n::tf(
                "files.batch.intro",
                &[
                    ("count", &d.olds.len().to_string()),
                    ("dir", &crate::trash::tilde(&d.dir)),
                ],
            ),
            Tone::Muted,
        ),
        DlgRow::Chips {
            id: CHIPS_MODE,
            options: vec![
                vexel_i18n::t("files.batch.mode_replace"),
                vexel_i18n::t("files.batch.mode_pattern"),
                vexel_i18n::t("files.batch.mode_case"),
            ],
            active: match d.rules.mode {
                Mode::Replace => 0,
                Mode::Pattern => 1,
                Mode::Case => 2,
            },
        },
    ];
    match d.rules.mode {
        Mode::Replace => {
            rows.push(DlgRow::Input {
                label: vexel_i18n::t("files.batch.find"),
                slot: 0,
                placeholder: vexel_i18n::t("files.batch.find_hint"),
            });
            rows.push(DlgRow::Input {
                label: vexel_i18n::t("files.batch.replace"),
                slot: 1,
                placeholder: String::new(),
            });
            rows.push(DlgRow::Toggle {
                id: TOGGLE_MATCH_CASE,
                label: vexel_i18n::t("files.batch.match_case"),
                value: d.rules.match_case,
            });
        }
        Mode::Pattern => {
            rows.push(DlgRow::Input {
                label: vexel_i18n::t("files.batch.pattern"),
                slot: 0,
                placeholder: "{name} {nn}{ext}".into(),
            });
            rows.push(DlgRow::Text(
                vexel_i18n::t("files.batch.pattern_hint"),
                Tone::Muted,
            ));
            rows.push(DlgRow::Input {
                label: vexel_i18n::t("files.batch.start"),
                slot: 1,
                placeholder: "1".into(),
            });
        }
        Mode::Case => rows.push(DlgRow::Chips {
            id: CHIPS_CASE,
            options: vec![
                vexel_i18n::t("files.batch.case_lower"),
                vexel_i18n::t("files.batch.case_upper"),
                vexel_i18n::t("files.batch.case_title"),
            ],
            active: match d.rules.case {
                CaseKind::Lower => 0,
                CaseKind::Upper => 1,
                CaseKind::Title => 2,
            },
        }),
    }
    rows.push(DlgRow::Separator);
    let changed = d.olds.iter().zip(&d.news).filter(|(o, n)| o != n).count();
    let bad = d.problems.iter().filter(|p| p.is_some()).count();
    rows.push(if bad > 0 {
        DlgRow::Text(vexel_i18n::tn("files.batch.problems", bad), Tone::Error)
    } else {
        DlgRow::Text(
            vexel_i18n::tf(
                "files.batch.summary",
                &[
                    ("changed", &changed.to_string()),
                    ("count", &d.olds.len().to_string()),
                ],
            ),
            if changed > 0 { Tone::Ok } else { Tone::Muted },
        )
    });
    let items = d
        .olds
        .iter()
        .zip(&d.news)
        .zip(&d.problems)
        .map(|((old, new), problem)| {
            let secondary = match problem {
                Some(Problem::Empty) => vexel_i18n::t("files.batch.p_empty"),
                Some(Problem::Invalid) => vexel_i18n::t("files.batch.p_invalid"),
                Some(Problem::Duplicate) => vexel_i18n::t("files.batch.p_duplicate"),
                Some(Problem::Exists) => vexel_i18n::t("files.batch.p_exists"),
                None if old == new => vexel_i18n::t("files.batch.unchanged"),
                None => format!("← {old}"),
            };
            let mut it = ListItem::new(new.clone(), secondary);
            it.warn = problem.is_some();
            it
        })
        .collect();
    rows.push(DlgRow::List {
        id: LIST_MAIN,
        items,
        selected: None,
        scroll: d.list.scroll,
        rows: d.list.rows,
    });
    DialogView {
        title: vexel_i18n::t("files.batch.title"),
        rows,
        buttons: vec![
            DlgButton::new(BTN_CANCEL, vexel_i18n::t("common.cancel"), BtnKind::Normal),
            DlgButton::new(BTN_OK, vexel_i18n::t("files.batch.ok"), BtnKind::Primary)
                .enabled(d.valid()),
        ],
        width: 640.0,
    }
}

pub struct CompressDlg {
    /// Mirrors input 0 (the view has no access to the inputs).
    pub name: String,
    pub sources: Vec<PathBuf>,
    pub formats: Vec<crate::archive::Format>,
    pub active: usize,
}

fn compress_view(d: &CompressDlg) -> DialogView<'static> {
    let what = if d.sources.len() == 1 {
        file_name(&d.sources[0])
    } else {
        vexel_i18n::tf(
            "files.open_with.n_files",
            &[("count", &d.sources.len().to_string())],
        )
    };
    let fmt = d.formats[d.active];
    let name = d.name.trim();
    let valid = !name.is_empty() && !name.contains('/');
    DialogView {
        title: vexel_i18n::t("files.compress.title"),
        rows: vec![
            DlgRow::Text(what, Tone::Normal),
            DlgRow::Input {
                label: vexel_i18n::t("files.compress.name"),
                slot: 0,
                placeholder: String::new(),
            },
            DlgRow::Chips {
                id: CHIPS_FORMAT,
                options: d.formats.iter().map(|f| f.ext().to_string()).collect(),
                active: d.active,
            },
            if valid {
                DlgRow::Text(format!("→ {name}.{}", fmt.ext()), Tone::Mono)
            } else {
                DlgRow::Text(vexel_i18n::t("files.batch.p_invalid"), Tone::Error)
            },
        ],
        buttons: vec![
            DlgButton::new(BTN_CANCEL, vexel_i18n::t("common.cancel"), BtnKind::Normal),
            DlgButton::new(BTN_OK, vexel_i18n::t("files.compress.ok"), BtnKind::Primary)
                .enabled(valid),
        ],
        width: 520.0,
    }
}

pub struct UnpackDlg {
    pub sources: Vec<PathBuf>,
    pub delete: bool,
}

fn unpack_view(d: &UnpackDlg) -> DialogView<'static> {
    let what = if d.sources.len() == 1 {
        file_name(&d.sources[0])
    } else {
        vexel_i18n::tf(
            "files.open_with.n_files",
            &[("count", &d.sources.len().to_string())],
        )
    };
    let mut rows = vec![
        DlgRow::Text(what, Tone::Normal),
        DlgRow::Text(vexel_i18n::t("files.unpack.hint"), Tone::Muted),
        DlgRow::Separator,
        DlgRow::Toggle {
            id: TOGGLE_DELETE_ARCHIVES,
            label: vexel_i18n::t("files.unpack.delete"),
            value: d.delete,
        },
    ];
    if d.delete {
        rows.push(DlgRow::Text(
            vexel_i18n::t("files.unpack.delete_hint"),
            Tone::Muted,
        ));
    }
    DialogView {
        title: vexel_i18n::t("files.unpack.title"),
        rows,
        buttons: vec![
            DlgButton::new(BTN_CANCEL, vexel_i18n::t("common.cancel"), BtnKind::Normal),
            DlgButton::new(
                BTN_OK,
                vexel_i18n::t("files.unpack.ok"),
                if d.delete {
                    BtnKind::Danger
                } else {
                    BtnKind::Primary
                },
            ),
        ],
        width: 520.0,
    }
}

pub enum DialogKind {
    Compress(Box<CompressDlg>),
    Unpack(Box<UnpackDlg>),
    BatchRename(Box<BatchRenameDlg>),
    Preview(Box<PreviewDlg>),
    Props(Box<PropsDlg>),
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
        focus: ModalFocus,
    },
    Conflict {
        q: ConflictQuestion,
        apply_all: bool,
    },
    /// The window should close while jobs are running.
    CloseBusy,
    OpenWith(OpenWithDlg),
    Versions(Box<crate::snapshot_ui::VersionsDlg>),
}

pub struct DialogState {
    pub kind: DialogKind,
    pub inputs: Vec<TextInput>,
    pub focus: Option<usize>,
    last_item_click: Option<(Instant, u32, usize)>,
    quiet_until: Option<Instant>,
}

/// How long a dialog that opened by itself wants no key press before it takes any.
const QUIET: Duration = Duration::from_millis(600);

impl DialogState {
    pub fn new(kind: DialogKind) -> Self {
        Self {
            kind,
            inputs: Vec::new(),
            focus: None,
            last_item_click: None,
            quiet_until: None,
        }
    }

    /// For a dialog the user did not ask for: keys meant for what was there before must
    /// not answer it, so it takes none until the typing has paused.
    fn unexpected(mut self) -> Self {
        self.quiet_until = Some(Instant::now() + QUIET);
        self
    }

    /// Whether a key pressed at `now` belongs to what was typed before.
    fn ignores_key(&mut self, now: Instant) -> bool {
        let ignore = self.quiet_until.is_some_and(|t| now < t);
        self.quiet_until = ignore.then(|| now + QUIET);
        ignore
    }

    pub fn with_inputs(mut self, texts: &[&str]) -> Self {
        self.set_inputs(texts);
        self
    }

    pub fn set_inputs(&mut self, texts: &[&str]) {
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

/// The name of a single file, "n items" for more.
pub fn items_label(paths: &[PathBuf]) -> String {
    match paths {
        [one] => file_name(one),
        _ => n_items(paths.len()),
    }
}

pub fn n_items(count: usize) -> String {
    vexel_i18n::tf("files.props.n_items", &[("count", &count.to_string())])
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
    /// Shows as many rows of the dialog's list as fit into a window of `h` pixels.
    pub fn fit_list(&mut self, h: f32, s: f32) {
        let (fitting, len) = {
            let view = self.view();
            let Some(DlgRow::List { items, .. }) =
                view.rows.iter().find(|r| matches!(r, DlgRow::List { .. }))
            else {
                return;
            };
            (fitting_list_rows(&view, h, s), items.len())
        };
        match self {
            DialogKind::BatchRename(d) => d.list.fit(fitting, len),
            DialogKind::OpenWith(d) => d.list.fit(fitting, len),
            DialogKind::Versions(d) => d.list.fit(fitting, len),
            _ => {}
        }
    }

    pub fn view(&self) -> DialogView<'_> {
        match self {
            DialogKind::Compress(d) => compress_view(d),
            DialogKind::Unpack(d) => unpack_view(d),
            DialogKind::BatchRename(d) => batch_rename_view(d),
            DialogKind::Preview(d) => preview_view(d),
            DialogKind::Props(d) => props_view(d),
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
                title,
                message,
                ok,
                focus,
                ..
            } => DialogView {
                title: title.clone(),
                rows: vec![DlgRow::Text(message.clone(), Tone::Normal)],
                buttons: vec![
                    DlgButton::new(BTN_CANCEL, vexel_i18n::t("common.cancel"), BtnKind::Normal)
                        .focused(*focus == ModalFocus::Cancel),
                    DlgButton::new(BTN_OK, ok.clone(), BtnKind::Danger)
                        .focused(*focus == ModalFocus::Confirm),
                ],
                width: 420.0,
            },
            DialogKind::Conflict { q, apply_all } => conflict_view(q, *apply_all),
            DialogKind::CloseBusy => DialogView {
                title: vexel_i18n::t("files.close.title"),
                rows: vec![DlgRow::Text(vexel_i18n::t("files.close.msg"), Tone::Normal)],
                buttons: vec![
                    DlgButton::new(
                        BTN_CANCEL,
                        vexel_i18n::t("files.close.back"),
                        BtnKind::Normal,
                    ),
                    DlgButton::new(BTN_STOP, vexel_i18n::t("files.close.stop"), BtnKind::Danger),
                    DlgButton::new(BTN_OK, vexel_i18n::t("files.close.wait"), BtnKind::Primary),
                ],
                width: 520.0,
            },
            DialogKind::OpenWith(d) => open_with_view(d),
            DialogKind::Versions(d) => crate::snapshot_ui::versions_view(d),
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
                BtnKind::Primary,
            ),
            DlgButton::new(
                BTN_REPLACE,
                if both_dirs {
                    vexel_i18n::t("files.ops.merge")
                } else {
                    vexel_i18n::t("files.ops.replace")
                },
                BtnKind::Normal,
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

    /// Shows the oldest pending conflict question, once no other dialog is open and no
    /// name or path is being typed (the main loop tries again).
    pub(crate) fn show_next_conflict(&mut self) {
        if self.dialog.is_some()
            || self.net_dialog.is_some()
            || self.pending_delete.is_some()
            || self.input_mode.takes_name()
            || self.input_mode == InputMode::PathEdit
        {
            return;
        }
        if let Some(q) = self.pending_conflicts.pop_front() {
            self.open_dialog(
                DialogState::new(DialogKind::Conflict {
                    q,
                    apply_all: false,
                })
                .unexpected(),
            );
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
            focus: ModalFocus::initial(true),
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

    fn confirm_event(&mut self, mut state: DialogState, ev: DlgEvent) -> Option<DialogState> {
        let DialogKind::Confirm { action, focus, .. } = &mut state.kind else {
            return Some(state);
        };
        let key = match ev {
            DlgEvent::Cancel | DlgEvent::Button(BTN_CANCEL) => ModalKey::Cancel,
            DlgEvent::Button(BTN_OK) => ModalKey::Confirm,
            DlgEvent::Submit => focus.handle_keysym(Keysym::Return.raw()),
            DlgEvent::Key(sym) => focus.handle_keysym(sym.raw()),
            _ => ModalKey::Ignored,
        };
        match key {
            ModalKey::Cancel => None,
            ModalKey::Confirm => {
                let action = action.clone();
                self.dialog_layout = Default::default();
                self.confirmed(action);
                None
            }
            ModalKey::Moved | ModalKey::Ignored => Some(state),
        }
    }

    /// Routes one event into the open dialog.
    fn dialog_event(&mut self, ev: DlgEvent) {
        let Some(state) = self.dialog.take() else {
            return;
        };
        self.dirty = true;
        let next = match &state.kind {
            DialogKind::Compress(_) => self.compress_event(state, ev),
            DialogKind::Unpack(_) => self.unpack_event(state, ev),
            DialogKind::BatchRename(_) => self.batch_rename_event(state, ev),
            DialogKind::Preview(_) => self.preview_event(state, ev),
            DialogKind::Props(_) => self.props_event(state, ev),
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
            DialogKind::Confirm { .. } => self.confirm_event(state, ev),
            DialogKind::Conflict { .. } => self.conflict_event(state, ev),
            DialogKind::CloseBusy => match ev {
                DlgEvent::Cancel | DlgEvent::Button(BTN_CANCEL) => {
                    self.closing = None;
                    None
                }
                DlgEvent::Button(BTN_STOP) => {
                    self.cancel_jobs();
                    self.closing = Some(Closing::Cancelling);
                    None
                }
                DlgEvent::Submit | DlgEvent::Button(BTN_OK) => {
                    self.closing = Some(Closing::WhenDone);
                    None
                }
                _ => Some(state),
            },
            DialogKind::OpenWith(_) => self.open_with_event(state, ev),
            DialogKind::Versions(_) => self.versions_event(state, ev),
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
            // Enter loses nothing; replacing takes a click.
            DlgEvent::Button(BTN_KEEP_BOTH) | DlgEvent::Submit => ConflictChoice::KeepBoth,
            DlgEvent::Button(BTN_REPLACE) => ConflictChoice::Replace,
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

    fn props_event(&mut self, mut state: DialogState, ev: DlgEvent) -> Option<DialogState> {
        let DialogKind::Props(d) = &mut state.kind else {
            return Some(state);
        };
        match ev {
            DlgEvent::Cancel | DlgEvent::Submit | DlgEvent::Button(BTN_OK) => return None,
            DlgEvent::Button(BTN_HASH) => {
                d.hash = Some(crate::props::HashJob::spawn(d.paths[0].clone()));
            }
            DlgEvent::Button(BTN_COPY_HASH) => {
                if let Some(Ok(hex)) = d.hash.as_ref().and_then(|h| h.result()) {
                    self.copy_text(&hex);
                }
            }
            DlgEvent::Button(BTN_OPEN_WITH) => {
                let paths = d.paths.clone();
                self.dialog_layout = Default::default();
                self.open_dialog(
                    DialogState::new(DialogKind::OpenWith(OpenWithDlg::new(paths)))
                        .with_inputs(&[""]),
                );
                return self.dialog.take();
            }
            DlgEvent::Button(BTN_VERSIONS) => {
                let path = d.paths[0].clone();
                self.dialog_layout = Default::default();
                self.versions_dialog(path);
                return self.dialog.take();
            }
            DlgEvent::Toggle(TOGGLE_EXEC) => {
                let exec = d
                    .meta
                    .as_ref()
                    .map(|m| {
                        use std::os::unix::fs::MetadataExt;
                        !crate::props::is_executable(m.mode())
                    })
                    .unwrap_or(false);
                match crate::props::set_executable(&d.paths[0], exec) {
                    Ok(_) => {
                        d.meta = std::fs::symlink_metadata(&d.paths[0]).ok();
                        d.error = None;
                        if let Some(dir) = d.paths[0].parent() {
                            let dir = dir.to_path_buf();
                            self.reload_after_job(&[dir]);
                        }
                    }
                    Err(e) => d.error = Some(e.to_string()),
                }
            }
            _ => {}
        }
        Some(state)
    }

    fn preview_event(&mut self, mut state: DialogState, ev: DlgEvent) -> Option<DialogState> {
        let DialogKind::Preview(d) = &mut state.kind else {
            return Some(state);
        };
        let step: isize = match ev {
            DlgEvent::Cancel | DlgEvent::Button(BTN_CANCEL) | DlgEvent::Key(Keysym::space) => {
                return None
            }
            DlgEvent::Submit | DlgEvent::Button(BTN_OPEN) => {
                self.open_selected_entry();
                return None;
            }
            DlgEvent::Nav(Keysym::Up) | DlgEvent::Key(Keysym::Left) => -1,
            DlgEvent::Nav(Keysym::Down) | DlgEvent::Key(Keysym::Right) => 1,
            DlgEvent::Nav(Keysym::Page_Up) | DlgEvent::Key(Keysym::Home) => -10_000,
            DlgEvent::Nav(Keysym::Page_Down) | DlgEvent::Key(Keysym::End) => 10_000,
            _ => return Some(state),
        };
        let (vis, cols) = self.active_pane_dims();
        let pane = &mut self.tab_mut().panes[d.pane];
        if pane.entries.is_empty() {
            return None;
        }
        let next =
            (pane.selected as isize + step).clamp(0, pane.entries.len() as isize - 1) as usize;
        pane.select_single(next);
        pane.ensure_selected_visible(vis, cols);
        let entry = pane.entries[next].clone();
        **d = PreviewDlg::new(d.pane, &entry);
        Some(state)
    }

    fn batch_rename_event(&mut self, mut state: DialogState, ev: DlgEvent) -> Option<DialogState> {
        use rename::{CaseKind, Mode};
        let (t0, t1) = (
            state.input_text(0).to_string(),
            state.input_text(1).to_string(),
        );
        let DialogKind::BatchRename(d) = &mut state.kind else {
            return Some(state);
        };
        let mut reset_inputs = false;
        match ev {
            DlgEvent::Cancel | DlgEvent::Button(BTN_CANCEL) => return None,
            DlgEvent::Submit | DlgEvent::Button(BTN_OK) => {
                if !d.valid() {
                    return Some(state);
                }
                let pairs = d.changes();
                self.apply_batch_rename(pairs);
                return None;
            }
            DlgEvent::InputChanged => match d.rules.mode {
                Mode::Replace => {
                    d.rules.find = t0;
                    d.rules.replace = t1;
                }
                Mode::Pattern => {
                    d.rules.pattern = t0;
                    d.rules.start = t1.trim().parse().unwrap_or(1);
                }
                Mode::Case => {}
            },
            DlgEvent::Toggle(TOGGLE_MATCH_CASE) => d.rules.match_case = !d.rules.match_case,
            DlgEvent::Item {
                list: CHIPS_MODE,
                idx,
                ..
            } => {
                d.rules.mode = [Mode::Replace, Mode::Pattern, Mode::Case][idx.min(2)];
                reset_inputs = true;
            }
            DlgEvent::Item {
                list: CHIPS_CASE,
                idx,
                ..
            } => d.rules.case = [CaseKind::Lower, CaseKind::Upper, CaseKind::Title][idx.min(2)],
            DlgEvent::Nav(sym) => {
                let len = d.olds.len();
                let rows = d.list.rows;
                let step = match sym {
                    Keysym::Up => -1,
                    Keysym::Down => 1,
                    Keysym::Page_Up => -(rows as i32),
                    _ => rows as i32,
                };
                d.list.scroll = (d.list.scroll as i32 + step)
                    .clamp(0, len.saturating_sub(rows) as i32)
                    as usize;
            }
            DlgEvent::Scroll(steps) => {
                let max = d.olds.len().saturating_sub(d.list.rows) as i32;
                d.list.scroll = (d.list.scroll as i32 + steps).clamp(0, max) as usize;
            }
            _ => return Some(state),
        }
        d.recompute();
        if reset_inputs {
            let texts = d.input_texts();
            let refs: Vec<&str> = texts.iter().map(String::as_str).collect();
            state.set_inputs(&refs);
        }
        Some(state)
    }

    fn compress_event(&mut self, mut state: DialogState, ev: DlgEvent) -> Option<DialogState> {
        let name = state.input_text(0).trim().to_string();
        let DialogKind::Compress(d) = &mut state.kind else {
            return Some(state);
        };
        match ev {
            DlgEvent::Cancel | DlgEvent::Button(BTN_CANCEL) => None,
            DlgEvent::InputChanged => {
                d.name = name;
                Some(state)
            }
            DlgEvent::Item {
                list: CHIPS_FORMAT,
                idx,
                ..
            } => {
                d.active = idx.min(d.formats.len() - 1);
                Some(state)
            }
            DlgEvent::Submit | DlgEvent::Button(BTN_OK) => {
                if name.is_empty() || name.contains('/') {
                    return Some(state);
                }
                let fmt = d.formats[d.active];
                if let Some(i) = crate::archive::Format::ALL.iter().position(|f| *f == fmt) {
                    LAST_FORMAT.store(i, std::sync::atomic::Ordering::Relaxed);
                }
                let sources = std::mem::take(&mut d.sources);
                self.start_compress(sources, name, fmt);
                None
            }
            _ => Some(state),
        }
    }

    fn unpack_event(&mut self, mut state: DialogState, ev: DlgEvent) -> Option<DialogState> {
        let DialogKind::Unpack(d) = &mut state.kind else {
            return Some(state);
        };
        match ev {
            DlgEvent::Cancel | DlgEvent::Button(BTN_CANCEL) => None,
            DlgEvent::Toggle(TOGGLE_DELETE_ARCHIVES) => {
                d.delete = !d.delete;
                Some(state)
            }
            DlgEvent::Submit | DlgEvent::Button(BTN_OK) => {
                LAST_UNPACK_DELETE.store(d.delete, std::sync::atomic::Ordering::Relaxed);
                let (sources, delete) = (std::mem::take(&mut d.sources), d.delete);
                self.start_unpack(sources, delete, true);
                None
            }
            _ => Some(state),
        }
    }

    pub(crate) fn unpack_dialog(&mut self, sources: Vec<PathBuf>) {
        let delete = LAST_UNPACK_DELETE.load(std::sync::atomic::Ordering::Relaxed);
        self.open_dialog(DialogState::new(DialogKind::Unpack(Box::new(UnpackDlg {
            sources,
            delete,
        }))));
    }

    pub(crate) fn compress_dialog(&mut self, sources: Vec<PathBuf>) {
        use crate::archive::Format;
        let formats: Vec<Format> = Format::ALL.into_iter().filter(|f| f.available()).collect();
        let last = Format::ALL[LAST_FORMAT.load(std::sync::atomic::Ordering::Relaxed)];
        let active = formats.iter().position(|f| *f == last).unwrap_or(0);
        let name = if sources.len() == 1 {
            let n = file_name(&sources[0]);
            if sources[0].is_dir() {
                n
            } else {
                crate::rename::split_ext(&n).0.to_string()
            }
        } else {
            sources[0]
                .parent()
                .map(file_name)
                .filter(|n| !n.is_empty() && n != "/")
                .unwrap_or_else(|| vexel_i18n::t("files.compress.default_name"))
        };
        self.open_dialog(
            DialogState::new(DialogKind::Compress(Box::new(CompressDlg {
                name: name.clone(),
                sources,
                formats,
                active,
            })))
            .with_inputs(&[&name]),
        );
    }

    pub(crate) fn batch_rename_dialog(&mut self, entries: Vec<crate::fs_ops::FileEntry>) {
        // The entries' real folder (search results are not in the pane's folder) and
        // their exact names: a lossy name would rename a different file or none.
        let Some(dir) = entries
            .first()
            .and_then(|e| e.path.parent())
            .map(Path::to_path_buf)
        else {
            return;
        };
        let olds: Option<Vec<String>> = entries
            .iter()
            .map(|e| {
                (e.path.parent() == Some(dir.as_path()))
                    .then(|| e.path.file_name()?.to_str().map(str::to_string))
                    .flatten()
            })
            .collect();
        let Some(olds) = olds else {
            self.set_status(vexel_i18n::t("files.batch.one_folder"));
            return;
        };
        self.open_dialog(
            DialogState::new(DialogKind::BatchRename(Box::new(BatchRenameDlg::new(
                dir, olds,
            ))))
            .with_inputs(&["", ""]),
        );
    }

    pub(crate) fn quick_look(&mut self) {
        let pane_idx = self.tab().active_pane;
        let Some(entry) = self
            .tab()
            .active()
            .entries
            .get(self.tab().active().selected)
            .cloned()
        else {
            return;
        };
        self.open_dialog(DialogState::new(DialogKind::Preview(Box::new(
            PreviewDlg::new(pane_idx, &entry),
        ))));
    }

    pub(crate) fn properties_dialog(&mut self, paths: Vec<PathBuf>) {
        if paths.is_empty() {
            return;
        }
        self.open_dialog(DialogState::new(DialogKind::Props(Box::new(
            PropsDlg::new(paths),
        ))));
    }

    /// Whether an open dialog waits for background work.
    pub(crate) fn dialog_busy(&self) -> bool {
        match self.dialog.as_ref().map(|d| &d.kind) {
            Some(DialogKind::Props(p)) => p.busy(),
            Some(DialogKind::Preview(p)) => p.preview.loading_recently(),
            _ => false,
        }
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
                d.list.restart();
            }
            DlgEvent::Toggle(TOGGLE_REMEMBER) => d.remember = !d.remember,
            DlgEvent::InputChanged => {
                d.filter = filter;
                d.list.restart();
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
        if self
            .dialog
            .as_mut()
            .is_some_and(|d| d.ignores_key(Instant::now()))
        {
            return;
        }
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
                        return;
                    }
                }
                return self.dialog_event(DlgEvent::Key(sym));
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
            state
                .focus
                .and_then(|f| state.inputs.get_mut(f))
                .map(|input| {
                    input.handle_key(keysym_to_input_key(sym, utf8), utf8, ctrl, shift, alt)
                })
        };
        let Some(result) = result else {
            return self.dialog_event(DlgEvent::Key(sym));
        };
        match result {
            TextInputEvent::Changed => self.dialog_event(DlgEvent::InputChanged),
            TextInputEvent::Moved => self.dirty = true,
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_list_of_new_names_is_seen_in_a_small_window() {
        let olds: Vec<String> = (0..20).map(|i| format!("{i}.txt")).collect();
        let mut kind = DialogKind::BatchRename(Box::new(BatchRenameDlg::new("/tmp".into(), olds)));
        let rows = |kind: &DialogKind| match kind {
            DialogKind::BatchRename(d) => d.list.rows,
            _ => unreachable!(),
        };
        let theme = vexel_protocol::Theme::from_toml_str(include_str!(
            "../../../themes/catppuccin-mocha.toml"
        ))
        .unwrap();
        for (h, s) in [(1080.0, 1.75), (620.0, 1.0), (900.0, 1.0)] {
            kind.fit_list(h, s);
            let mut canvas = vexel_ui::Canvas::new(1200, h as u32).unwrap();
            let layout = crate::dialogs::render_dialog(
                &mut canvas,
                &mut vexel_ui::TextEngine::new(),
                &theme,
                s,
                &kind.view(),
                &mut [TextInput::new(), TextInput::new()],
                None,
            );
            let shown = layout
                .zones
                .iter()
                .filter(|(_, hit)| matches!(hit, DlgHit::Item(LIST_MAIN, _)))
                .count();
            assert_eq!(shown, rows(&kind));
            assert!(shown >= 3, "{shown} rows at {h}");
        }
        assert_eq!(rows(&kind), 9, "all of them where there is room");
    }

    #[test]
    fn typing_does_not_answer_a_conflict_question() {
        let q = ConflictQuestion {
            job_id: 1,
            src: "/a/x".into(),
            dst: "/b/x".into(),
            src_info: None,
            dst_info: None,
        };
        let view = conflict_view(&q, false);
        let primary: Vec<u32> = view
            .buttons
            .iter()
            .filter(|b| b.kind == BtnKind::Primary)
            .map(|b| b.id)
            .collect();
        assert_eq!(primary, [BTN_KEEP_BOTH]);

        let kind = DialogKind::Conflict {
            q,
            apply_all: false,
        };
        let mut d = DialogState::new(kind).unexpected();
        // Someone types on, a key every 300 ms, then looks up and presses Enter.
        let mut now = Instant::now();
        for _ in 0..5 {
            now += Duration::from_millis(300);
            assert!(d.ignores_key(now));
        }
        now += QUIET;
        assert!(!d.ignores_key(now));
        assert!(!d.ignores_key(now), "awake for good");
        assert!(!DialogState::new(DialogKind::CloseBusy).ignores_key(now));
    }
}
