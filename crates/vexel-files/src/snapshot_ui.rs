//! "Previous versions" dialog and the snapshot banner: the UI side of
//! [`crate::snapshots`]. Version lists are read on a worker thread; restoring is
//! always a copy job (snapshots are read-only), with the usual conflict dialog.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use crate::app_dialogs::{file_name, DialogKind, DialogState, DlgEvent, ListState};
use crate::app_dialogs::{BTN_CANCEL, BTN_OPEN, LIST_MAIN};
use crate::dialogs::{BtnKind, DialogView, DlgButton, DlgRow, ListItem, Tone};
use crate::fs_ops::{format_size, format_timestamp};
use crate::snapshots::{self, EntryState, Version, VersionList};
use crate::{FileOpEvent, FilesApp};

pub const BTN_RESTORE: u32 = 14;
pub const BTN_RESTORE_COPY: u32 = 15;

pub const BANNER_SNAP_RESTORE: u32 = 10;
pub const BANNER_SNAP_ORIGINAL: u32 = 11;

static GEN: AtomicU64 = AtomicU64::new(0);

pub enum VersionsState {
    Loading,
    Ready(VersionList),
    Failed(String),
}

pub struct VersionsDlg {
    pub live: PathBuf,
    pub gen: u64,
    pub state: VersionsState,
    pub list: ListState,
}

impl VersionsDlg {
    fn versions(&self) -> &[Version] {
        match &self.state {
            VersionsState::Ready(l) => &l.versions,
            _ => &[],
        }
    }

    fn selected(&self) -> Option<&Version> {
        self.versions().get(self.list.selected)
    }
}

/// Whether `path` is a live entry under the snapshotted root that may have versions.
pub fn has_versions(path: &Path) -> bool {
    let home = snapshots::home();
    snapshots::live_rel(home, path).is_some_and(|r| !r.as_os_str().is_empty())
        && snapshots::available(home)
}

/// The snapshot a folder shown in a pane belongs to.
pub fn snapshot_of(dir: &Path) -> Option<snapshots::SnapLoc> {
    snapshots::parse_snapshot_path(snapshots::home(), dir)
}

fn state_line(s: &EntryState) -> String {
    if s.is_dir {
        format!(
            "{} · {}",
            vexel_i18n::t("files.kind.dir"),
            format_timestamp(s.mtime)
        )
    } else {
        format!("{} · {}", format_size(s.size), format_timestamp(s.mtime))
    }
}

/// snapper's cleanup algorithm / type in words: `timeline` snapshots are the automatic
/// hourly ones, `number` the manual ones (`vexel-snapshot create`).
fn kind_label(kind: &str) -> String {
    match kind {
        "timeline" => vexel_i18n::t("files.snap.kind_timeline"),
        "number" => vexel_i18n::t("files.snap.kind_number"),
        other => other.to_string(),
    }
}

fn version_item(v: &Version) -> ListItem {
    let mut primary = format_timestamp(v.snap.date);
    let what = if v.snap.description.is_empty() {
        kind_label(&v.snap.kind)
    } else {
        v.snap.description.clone()
    };
    if !what.is_empty() {
        primary.push_str(" · ");
        primary.push_str(&what);
    }
    if v.same_older > 0 {
        primary.push(' ');
        primary.push_str(&vexel_i18n::tf(
            "files.snap.same_older",
            &[("count", &v.same_older.to_string())],
        ));
    }
    let mark = if v.differs {
        vexel_i18n::t("files.snap.changed")
    } else {
        vexel_i18n::t("files.snap.same")
    };
    let secondary = if v.state.is_dir {
        mark
    } else {
        format!("{} · {mark}", format_size(v.state.size))
    };
    let mut item = ListItem::new(primary, secondary);
    item.badge = Some(format!("#{}", v.snap.num));
    item
}

pub fn versions_view(d: &VersionsDlg) -> DialogView<'static> {
    let t = |k: &str| vexel_i18n::t(k);
    let mut rows = vec![
        DlgRow::Text(file_name(&d.live), Tone::Heading),
        DlgRow::Field(
            t("files.props.location"),
            d.live.parent().map(crate::trash::tilde).unwrap_or_default(),
        ),
    ];
    let mut is_dir = false;
    match &d.state {
        VersionsState::Loading => {
            rows.push(DlgRow::Separator);
            rows.push(DlgRow::Text(t("files.snap.loading"), Tone::Muted));
        }
        VersionsState::Failed(e) => {
            rows.push(DlgRow::Separator);
            rows.push(DlgRow::Text(e.clone(), Tone::Error));
        }
        VersionsState::Ready(list) => {
            rows.push(DlgRow::Field(
                t("files.snap.current"),
                list.current
                    .as_ref()
                    .map(state_line)
                    .unwrap_or_else(|| t("files.snap.current_gone")),
            ));
            rows.push(DlgRow::Separator);
            if list.versions.is_empty() {
                rows.push(DlgRow::Text(t("files.snap.none"), Tone::Muted));
            } else {
                rows.push(DlgRow::List {
                    id: LIST_MAIN,
                    items: list.versions.iter().map(version_item).collect(),
                    selected: Some(d.list.selected),
                    scroll: d.list.scroll,
                    rows: d.list.rows,
                });
            }
            if let Some(v) = d.selected() {
                is_dir = v.state.is_dir;
                rows.push(DlgRow::Separator);
                rows.push(DlgRow::Field(
                    t("files.snap.snapshot"),
                    vexel_i18n::tf(
                        "files.snap.snapshot_value",
                        &[
                            ("num", &v.snap.num.to_string()),
                            ("date", &format_timestamp(v.snap.date)),
                        ],
                    ),
                ));
                if !v.snap.description.is_empty() {
                    rows.push(DlgRow::Field(
                        t("files.snap.description"),
                        v.snap.description.clone(),
                    ));
                }
                if !v.state.is_dir {
                    rows.push(DlgRow::Field(
                        t("files.props.size"),
                        format_size(v.state.size),
                    ));
                }
                rows.push(DlgRow::Field(
                    t("files.props.modified"),
                    format_timestamp(v.state.mtime),
                ));
                rows.push(DlgRow::Field(
                    t("files.snap.compare"),
                    if list.current.is_none() {
                        t("files.snap.gone_long")
                    } else if v.differs {
                        t("files.snap.differs_long")
                    } else {
                        t("files.snap.same_long")
                    },
                ));
                if is_dir {
                    rows.push(DlgRow::Text(t("files.snap.dir_hint"), Tone::Muted));
                }
            }
        }
    }
    let sel = d.selected().is_some();
    DialogView {
        title: t("files.snap.title"),
        rows,
        buttons: vec![
            DlgButton::new(BTN_CANCEL, t("common.close"), BtnKind::Normal),
            DlgButton::new(
                BTN_RESTORE_COPY,
                t("files.snap.restore_copy"),
                BtnKind::Normal,
            )
            .enabled(sel),
            DlgButton::new(BTN_RESTORE, t("files.snap.restore"), BtnKind::Normal).enabled(sel),
            DlgButton::new(BTN_OPEN, t("common.open"), BtnKind::Primary).enabled(sel),
        ],
        width: if is_dir { 660.0 } else { 640.0 },
    }
}

impl FilesApp {
    /// Opens the dialog for `live` and lists its versions on a worker thread.
    pub(crate) fn versions_dialog(&mut self, live: PathBuf) {
        let gen = GEN.fetch_add(1, Ordering::Relaxed) + 1;
        let tx = self.fileop_tx.clone();
        let path = live.clone();
        let spawned = std::thread::Builder::new()
            .name("vexel-versions".into())
            .spawn(move || {
                let result = snapshots::list_versions(snapshots::home(), &path);
                let _ = tx.send(FileOpEvent::Versions { gen, result });
                crate::waker::wake();
            });
        let state = match spawned {
            Ok(_) => VersionsState::Loading,
            Err(e) => VersionsState::Failed(e.to_string()),
        };
        self.open_dialog(DialogState::new(DialogKind::Versions(Box::new(
            VersionsDlg {
                live,
                gen,
                state,
                list: ListState::new(3),
            },
        ))));
    }

    /// A version list came in; dropped if its dialog is gone.
    pub(crate) fn versions_loaded(&mut self, gen: u64, result: Result<VersionList, String>) {
        let Some(DialogKind::Versions(d)) = self.dialog.as_mut().map(|s| &mut s.kind) else {
            return;
        };
        if d.gen != gen {
            return;
        }
        d.state = match result {
            Ok(list) => {
                d.list = ListState::new(list.versions.len().clamp(3, 8));
                VersionsState::Ready(list)
            }
            Err(e) => VersionsState::Failed(e),
        };
        self.dialog_layout = Default::default();
        self.dirty = true;
    }

    pub(crate) fn versions_event(
        &mut self,
        mut state: DialogState,
        ev: DlgEvent,
    ) -> Option<DialogState> {
        let DialogKind::Versions(d) = &mut state.kind else {
            return Some(state);
        };
        let len = d.versions().len();
        match ev {
            DlgEvent::Cancel | DlgEvent::Button(BTN_CANCEL) => return None,
            DlgEvent::Nav(sym) => {
                d.list.nav(sym, len);
            }
            DlgEvent::Scroll(steps) => d.list.scroll_by(steps, len),
            DlgEvent::Item { idx, activate, .. } => {
                d.list.selected = idx;
                d.list.clamp(len);
                if activate {
                    return self.open_version(state);
                }
            }
            DlgEvent::Submit | DlgEvent::Button(BTN_OPEN) => return self.open_version(state),
            DlgEvent::Button(BTN_RESTORE) => {
                if let Some(v) = d.selected() {
                    let (live, src) = (d.live.clone(), v.path.clone());
                    self.restore_version(&live, src, None);
                    return None;
                }
            }
            DlgEvent::Button(BTN_RESTORE_COPY) => {
                if let Some(v) = d.selected() {
                    let name =
                        snapshots::copy_name(&file_name(&d.live), v.state.is_dir, v.snap.date);
                    let (live, src) = (d.live.clone(), v.path.clone());
                    self.restore_version(&live, src, Some(name));
                    return None;
                }
            }
            _ => {}
        }
        Some(state)
    }

    /// Folder: shows it inside the snapshot (closes the dialog). File: opens the
    /// snapshot's copy with its default app; the dialog stays for a restore.
    fn open_version(&mut self, state: DialogState) -> Option<DialogState> {
        let DialogKind::Versions(d) = &state.kind else {
            return Some(state);
        };
        let Some(v) = d.selected() else {
            return Some(state);
        };
        let path = v.path.clone();
        if v.state.is_dir {
            self.navigate_active(path);
            return None;
        }
        match crate::fs_ops::open_with_default_app(&path) {
            Ok(app) => self.set_status(vexel_i18n::tf(
                "files.open_with.opened_name",
                &[("name", &file_name(&path)), ("app", &app)],
            )),
            Err(e) => self.set_status(vexel_i18n::tf("files.status.error", &[("error", &e)])),
        }
        Some(state)
    }

    /// Copies `src` (inside a snapshot) back next to `live`, under `live`'s name
    /// or `name`. An existing entry goes through the conflict dialog.
    fn restore_version(&mut self, live: &Path, src: PathBuf, name: Option<String>) {
        let Some(dir) = live.parent().map(Path::to_path_buf) else {
            return;
        };
        if let Err(e) = snapshots::prepare_restore_dir(snapshots::home(), &dir) {
            self.set_status(vexel_i18n::tf("files.status.error", &[("error", &e)]));
            return;
        }
        self.spawn_spec(
            crate::fileops::JobSpec {
                sources: vec![src],
                dst_dir: dir,
                is_move: false,
                dst_name: name.map(Into::into),
            },
            vexel_i18n::t("files.snap.restored_verb"),
        );
    }

    /// Trash and delete do not touch snapshots (read-only; the trash would get a
    /// copy before the delete fails). True, with a status message, if refused.
    pub(crate) fn refuse_in_snapshot<'a>(
        &mut self,
        mut paths: impl Iterator<Item = &'a PathBuf>,
    ) -> bool {
        if paths.any(|p| snapshot_of(p).is_some()) {
            self.set_status(vexel_i18n::t("files.snap.read_only"));
            return true;
        }
        false
    }

    /// Banner text + buttons for a folder inside a snapshot.
    pub(crate) fn snapshot_banner(&self, dir: &Path) -> Option<crate::ui::PaneBanner> {
        let loc = snapshot_of(dir)?;
        let date = snapshots::snapshot_cached(snapshots::home(), loc.num)
            .map(|s| format_timestamp(s.date))
            .unwrap_or_else(|| "—".into());
        Some(crate::ui::PaneBanner {
            text: vexel_i18n::tf(
                "files.snap.banner",
                &[("num", &loc.num.to_string()), ("date", &date)],
            ),
            buttons: vec![
                (
                    BANNER_SNAP_RESTORE,
                    vexel_i18n::t("files.snap.banner_restore"),
                    false,
                ),
                (
                    BANNER_SNAP_ORIGINAL,
                    vexel_i18n::t("files.snap.banner_original"),
                    false,
                ),
            ],
        })
    }

    /// Copies the selected entries of a snapshot folder back to their live places.
    pub(crate) fn restore_selected_from_snapshot(&mut self) {
        let home = snapshots::home();
        let entries = self.tab().active().selected_entries();
        let mut by_dir: BTreeMap<PathBuf, Vec<PathBuf>> = BTreeMap::new();
        for e in entries {
            let Some(loc) = snapshots::parse_snapshot_path(home, &e.path) else {
                continue;
            };
            let live = snapshots::live_path(home, &loc.rel);
            if let Some(dir) = live.parent().filter(|_| !loc.rel.as_os_str().is_empty()) {
                by_dir.entry(dir.to_path_buf()).or_default().push(e.path);
            }
        }
        if by_dir.is_empty() {
            self.set_status(vexel_i18n::t("files.snap.nothing_selected"));
            return;
        }
        for (dir, sources) in by_dir {
            if let Err(e) = snapshots::prepare_restore_dir(home, &dir) {
                self.set_status(vexel_i18n::tf("files.status.error", &[("error", &e)]));
                continue;
            }
            self.spawn_spec(
                crate::fileops::JobSpec {
                    sources,
                    dst_dir: dir,
                    is_move: false,
                    dst_name: None,
                },
                vexel_i18n::t("files.snap.restored_verb"),
            );
        }
    }

    /// Leaves the snapshot for the live folder it mirrors (or its nearest existing
    /// parent), selecting the entry that was selected in the snapshot.
    pub(crate) fn goto_snapshot_original(&mut self) {
        let home = snapshots::home();
        let pane = self.tab().active();
        let Some(loc) = snapshot_of(&pane.dir) else {
            return;
        };
        let select = pane
            .entries
            .get(pane.selected)
            .and_then(|e| snapshots::parse_snapshot_path(home, &e.path))
            .map(|l| snapshots::live_path(home, &l.rel));
        let mut dir = snapshots::live_path(home, &loc.rel);
        while !dir.is_dir() && dir.as_path() != home {
            match dir.parent() {
                Some(p) => dir = p.to_path_buf(),
                None => break,
            }
        }
        let select = select.filter(|s| s.parent() == Some(dir.as_path()) && s.exists());
        self.navigate_active_select(dir, select, false);
    }
}
