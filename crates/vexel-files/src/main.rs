mod app_dialogs;
mod archive;
mod bookmarks;
mod chooser;
mod dialogs;
mod dir_watch;
mod dnd;
mod drives;
mod fileops;
mod foreign;
mod fs_ops;
mod git;
mod guard;
mod mime;
mod names;
mod network;
mod places_watch;
mod preview;
mod props;
mod recent;
mod rename;
mod scan_worker;
mod search;
mod sidebar;
mod snapshot_ui;
mod snapshots;
mod tasks;
mod thumbs;
mod trash;
mod ui;
mod unpack;
mod waker;
mod xdg_thumbs;

use std::collections::{HashMap, HashSet, VecDeque};
use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::os::fd::AsRawFd;
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering as AtomicOrdering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::Arc;
use std::time::{Duration, Instant};

use clap::Parser;
use smithay_client_toolkit::{
    compositor::{CompositorHandler, CompositorState},
    data_device_manager::{
        data_device::DataDevice, data_offer::DragOffer, data_source::CopyPasteSource,
        data_source::DragSource, DataDeviceManagerState,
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
    shm::{slot::SlotPool, Shm, ShmHandler},
};
use tracing::{error, info, warn};
use tracing_subscriber::EnvFilter;
use vexel_protocol::ipc::default_socket_path;
use vexel_protocol::{
    app_config_display_path, FilesAppConfig, IpcMethod, IpcRequest, IpcResponse, Theme,
};
use vexel_ui::{
    query_wm_locale, ui_layout_scale, AxisInput, Canvas, InputKey, KeyRepeater, ModalFocus,
    ModalKey, ScrollAccumulator, ScrollbarHit, SettingRow, SettingsModalHit, SettingsModalState,
    TextEngine, TextInput, TextInputEvent,
};
use wayland_client::{
    globals::registry_queue_init,
    protocol::{wl_keyboard, wl_output, wl_pointer, wl_seat, wl_shm, wl_surface},
    Connection, QueueHandle,
};

use crate::fs_ops::{
    discover_sidebar_places, filter_and_sort_entries, format_size, free_space_bytes, home_dir,
    is_archive_path, open_in_editor, open_terminal_in, open_with_default_app, search_recursive,
    FileEntry, PlaceKind, SearchHits, SidebarPlace, SortColumn,
};
use crate::network::{
    discover_network_mounts, find_network_mount_for_path, load_bookmarks, parse_network_uri,
    save_bookmarks, spawn_discover_shares_task, spawn_mount_task, spawn_unmount_task,
    ConnectRequest, NetworkBookmark, NetworkEvent, NetworkMount, NetworkProtocol,
};
use crate::thumbs::ThumbnailCache;
use crate::ui::{
    ConfirmModalView, ContextAction, ContextMenuEntry, ContextMenuState, DragVisual, FilesRenderer,
    InputMode, NetField, NetworkDialogState, PaneBanner, PaneView, UiHit, ViewMode,
    SIDEBAR_SCROLLBAR,
};

const MAX_SEARCH_HITS: usize = 300;

const BANNER_RESTORE: u32 = 1;
const BANNER_EMPTY_TRASH: u32 = 2;

const BTN_LEFT: u32 = 0x110;
const BTN_RIGHT: u32 = 0x111;
const BTN_MIDDLE: u32 = 0x112;
const BTN_SIDE: u32 = 0x113;
const BTN_EXTRA: u32 = 0x114;

#[derive(Debug, Parser)]
#[command(
    name = "vexel-files",
    about = "VEXEL DE Native High-Performance Wayland File Manager"
)]
struct Cli {
    /// Initial directory to open
    #[arg(default_value = "")]
    path: String,
    /// Run as a file picker for xdg-desktop-portal-vexel: `open` or `save`.
    /// Prints the chosen file:// URIs on stdout; exit code 1 = cancelled.
    #[arg(long, value_name = "MODE")]
    choose: Option<String>,
    #[arg(long, requires = "choose")]
    multiple: bool,
    #[arg(long, requires = "choose")]
    directory: bool,
    #[arg(long, requires = "choose")]
    title: Option<String>,
    #[arg(long, requires = "choose")]
    accept_label: Option<String>,
    #[arg(long, requires = "choose")]
    current_name: Option<String>,
    #[arg(long, requires = "choose")]
    current_folder: Option<PathBuf>,
    #[arg(long, requires = "choose")]
    current_file: Option<PathBuf>,
    /// `LABEL|glob:*.png;mime:image/png` (repeatable)
    #[arg(long, requires = "choose")]
    filter: Vec<String>,
    #[arg(long, requires = "choose")]
    current_filter: Option<usize>,
    /// `ID|LABEL|DEFAULT|optid=optlabel;...` (repeatable)
    #[arg(long, requires = "choose")]
    choice: Vec<String>,
    /// Portal parent window (`wayland:HANDLE` from xdg-foreign): the picker
    /// becomes a dialog of that window.
    #[arg(long, requires = "choose")]
    parent_window: Option<String>,
}

impl Cli {
    fn choose_opts(&self) -> Option<chooser::ChooseOpts> {
        let mode = self.choose.as_deref()?;
        let filters: Vec<chooser::Filter> = self
            .filter
            .iter()
            .filter_map(|f| chooser::parse_filter(f))
            .collect();
        Some(chooser::ChooseOpts {
            save: mode == "save",
            multiple: self.multiple && mode != "save",
            directory: self.directory && mode != "save",
            title: self.title.clone(),
            accept_label: self.accept_label.clone(),
            current_name: self.current_name.clone(),
            current_folder: self.current_folder.clone(),
            current_file: self.current_file.clone(),
            current_filter: self
                .current_filter
                .filter(|i| *i < filters.len())
                .unwrap_or(0),
            filters,
            choices: self
                .choice
                .iter()
                .filter_map(|c| chooser::parse_choice(c))
                .collect(),
        })
    }
}

#[derive(Debug, Clone)]
enum FileClipOp {
    Copy(Vec<PathBuf>),
    Cut(Vec<PathBuf>),
}

#[derive(Debug, Clone)]
enum UndoOp {
    Rename {
        from: PathBuf,
        to: PathBuf,
    },
    /// `(current_path, original_path)`
    Move(Vec<(PathBuf, PathBuf)>),
    /// `(trash_path, original_path)`
    Trash(Vec<(PathBuf, PathBuf)>),
    /// Batch rename, `(from, to)`.
    Renames(Vec<(PathBuf, PathBuf)>),
}

enum FileOpEvent {
    SearchDone {
        gen: u64,
        root: PathBuf,
        query: String,
        hits: SearchHits,
    },
    /// Version list for the "previous versions" dialog.
    Versions {
        gen: u64,
        result: Result<snapshots::VersionList, String>,
    },
}

/// How long navigation waits on the UI thread for a folder's listing before it
/// leaves the old listing up and lets the read finish in the background.
const LOAD_WAIT: Duration = Duration::from_millis(40);
/// A navigation still loading after this shows a spinner and "Opening …".
const LOADING_HINT_AFTER: Duration = Duration::from_millis(150);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum LoadKind {
    /// A new folder (pushed onto the history), or the same one again.
    Open,
    Back,
    Forward,
    /// Re-read the shown folder (first listing, error state).
    Refresh,
}

/// A navigation whose listing is still being read ([`scan_worker::ListingJob`]).
/// The pane keeps showing its old folder until it is in.
#[derive(Clone)]
struct PendingLoad {
    job: Arc<scan_worker::ListingJob>,
    kind: LoadKind,
    /// Entry to select once the listing is in (the folder one came up from, a
    /// search hit's file, a typed file path).
    select: Option<PathBuf>,
    /// File dialog: pick `select` once it is shown selected.
    accept: bool,
}

/// A navigation that finished (see [`PaneState::poll_load`]).
struct LoadDone {
    /// False if it was dropped (the target is no folder).
    applied: bool,
    /// The dialog should pick this file if it is the selected entry now.
    accept: Option<PathBuf>,
}

#[derive(Clone)]
struct PaneState {
    dir: PathBuf,
    history_back: Vec<PathBuf>,
    history_fwd: Vec<PathBuf>,
    entries: Vec<FileEntry>,
    /// `entries` are the hits of a recursive search below `dir`, not its listing.
    /// They stay until the search is closed or a folder is opened.
    hits: bool,
    /// Raw (unfiltered, unsorted) listing of `scanned_dir`: filter / sort / hidden toggles
    /// are applied in memory from here instead of re-reading + re-stat'ing the directory.
    scanned: Vec<FileEntry>,
    scanned_dir: Option<PathBuf>,
    /// Entry with the keyboard focus. It need not be selected (Ctrl+click takes an
    /// entry out of the selection but keeps the focus on it).
    selected: usize,
    /// What delete, copy, rename, ... act on; empty means nothing.
    selected_set: HashSet<usize>,
    selection_anchor: Option<usize>,
    /// First visible row index (1 item per row in List mode; `grid_cols` items per row in Icons mode).
    scroll: usize,
    sort_col: SortColumn,
    sort_asc: bool,
    filter: String,
    error: Option<String>,
    view_mode: ViewMode,
    /// `git status` of `dir` when it is inside a work tree.
    git: Option<Arc<git::GitJob>>,
    /// [`scan_worker::next_seq`] stamp of the listing shown; a background rescan only
    /// replaces an older one.
    loaded_seq: u64,
    /// Navigation in progress; latest wins.
    loading: Option<PendingLoad>,
}

impl PaneState {
    fn new_with_sort(
        dir: PathBuf,
        show_hidden: bool,
        view_mode: ViewMode,
        sort_col: SortColumn,
        sort_asc: bool,
    ) -> Self {
        let mut p = Self {
            dir,
            history_back: Vec::new(),
            history_fwd: Vec::new(),
            entries: Vec::new(),
            hits: false,
            scanned: Vec::new(),
            scanned_dir: None,
            selected: 0,
            selected_set: HashSet::new(),
            selection_anchor: None,
            scroll: 0,
            sort_col,
            sort_asc,
            filter: String::new(),
            error: None,
            view_mode,
            git: None,
            loaded_seq: 0,
            loading: None,
        };
        let dir = p.dir.clone();
        p.begin_load(dir, LoadKind::Refresh, None, false, show_hidden);
        p
    }

    fn select_single(&mut self, idx: usize) {
        self.selected_set.clear();
        if !self.entries.is_empty() {
            let clamped = idx.min(self.entries.len() - 1);
            self.selected = clamped;
            self.selected_set.insert(clamped);
            self.selection_anchor = Some(clamped);
        } else {
            self.selected = 0;
            self.selection_anchor = None;
        }
    }

    fn toggle_select(&mut self, idx: usize) {
        if idx >= self.entries.len() {
            return;
        }
        if !self.selected_set.remove(&idx) {
            self.selected_set.insert(idx);
        }
        self.selected = idx;
        self.selection_anchor = Some(idx);
    }

    fn select_range_to(&mut self, idx: usize) {
        if self.entries.is_empty() {
            return;
        }
        let target = idx.min(self.entries.len() - 1);
        let anchor = self
            .selection_anchor
            .unwrap_or(self.selected)
            .min(self.entries.len() - 1);
        let (lo, hi) = if anchor <= target {
            (anchor, target)
        } else {
            (target, anchor)
        };
        self.selected_set.clear();
        for i in lo..=hi {
            self.selected_set.insert(i);
        }
        self.selected = target;
        self.selection_anchor = Some(anchor);
    }

    fn select_all(&mut self) {
        self.selected_set.clear();
        for i in 0..self.entries.len() {
            self.selected_set.insert(i);
        }
    }

    fn selected_entries(&self) -> Vec<FileEntry> {
        let mut idxs: Vec<usize> = self.selected_set.iter().copied().collect();
        idxs.sort_unstable();
        idxs.into_iter()
            .filter_map(|i| self.entries.get(i).cloned())
            .collect()
    }

    fn selected_paths(&self) -> HashSet<PathBuf> {
        self.selected_set
            .iter()
            .filter_map(|&i| self.entries.get(i).map(|e| e.path.clone()))
            .collect()
    }

    fn selected_paths_in_order(&self) -> Vec<PathBuf> {
        self.selected_entries()
            .into_iter()
            .map(|e| e.path)
            .collect()
    }

    /// After a job that started with `before` selected: selects its `result`, or the
    /// next entry if the job took the selected ones away. Leaves everything as it is
    /// (and returns false) if the selection was changed in the meantime.
    fn select_result(&mut self, before: &HashSet<PathBuf>, result: Option<&Path>) -> bool {
        let now = self.selected_paths();
        let gone = now.is_empty()
            && !before.is_empty()
            && !self.entries.iter().any(|e| before.contains(&e.path));
        if !gone && now != *before {
            return false;
        }
        match result.and_then(|r| self.entries.iter().position(|e| e.path == r)) {
            Some(i) => self.select_single(i),
            None if gone => self.select_single(self.selected),
            None => return false,
        }
        true
    }

    fn restart_git(&mut self) {
        self.git = if recent::is_recent(&self.dir) || trash::is_trash_files_dir(&self.dir) {
            None
        } else {
            git::GitJob::start(&self.dir, self.git.as_ref())
        };
    }

    /// Re-reads the directory from disk, synchronously (refresh, after file
    /// operations). Navigation goes through [`Self::begin_load`].
    fn reload(&mut self, show_hidden: bool) {
        if self
            .loading
            .as_ref()
            .is_some_and(|l| l.kind == LoadKind::Refresh)
        {
            self.loading = None;
        }
        self.restart_git();
        self.loaded_seq = scan_worker::next_seq();
        if recent::is_recent(&self.dir) {
            self.scanned = recent::entries(true);
            self.scanned_dir = Some(self.dir.clone());
            self.apply_view(show_hidden);
            return;
        }
        let listing = scan_worker::scan_listing(&self.dir);
        self.apply_listing(listing, show_hidden);
        if self.hits {
            // After an operation of ours: hits in subfolders may be gone as well.
            self.keep_selection(|p| p.entries.retain(|e| fs::symlink_metadata(&e.path).is_ok()));
        }
    }

    fn show_hits(&mut self, hits: Vec<FileEntry>) {
        self.entries = hits;
        self.hits = true;
        self.error = None;
        self.select_single(0);
        self.scroll = 0;
    }

    /// Back from search hits to the listing of the folder.
    fn leave_hits(&mut self, show_hidden: bool) {
        self.hits = false;
        self.refilter(show_hidden);
    }

    /// Follows renamed files (and folders above them) in the search hits.
    fn rename_hits(&mut self, renamed: &HashMap<&Path, &Path>) {
        if !self.hits {
            return;
        }
        for e in &mut self.entries {
            let Some((from, to)) = e
                .path
                .ancestors()
                .find_map(|a| renamed.get(a).map(|to| (a, *to)))
            else {
                continue;
            };
            let path = match e.path.strip_prefix(from) {
                Ok(rest) if !rest.as_os_str().is_empty() => to.join(rest),
                _ => to.to_path_buf(),
            };
            let name = path
                .strip_prefix(&self.dir)
                .unwrap_or(&path)
                .to_string_lossy()
                .into_owned();
            if let Some(new) = fs_ops::entry_for_path(&path, name) {
                *e = FileEntry {
                    note: e.note.take(),
                    ..new
                };
            }
        }
    }

    /// Takes over a background rescan of `dir` (see [`scan_worker`]) unless the pane
    /// was reloaded since it was requested. Keeps the selection like
    /// [`Self::reload_keep_selection`]. Returns whether the listing changed.
    fn apply_rescan(
        &mut self,
        listing: Result<Vec<FileEntry>, String>,
        seq: u64,
        show_hidden: bool,
    ) -> bool {
        if seq <= self.loaded_seq {
            return false;
        }
        self.restart_git();
        self.loaded_seq = seq;
        self.keep_selection(|p| p.apply_listing(listing, show_hidden));
        true
    }

    fn apply_listing(&mut self, listing: Result<Vec<FileEntry>, String>, show_hidden: bool) {
        match listing {
            Ok(all) => {
                self.scanned = all;
                self.scanned_dir = Some(self.dir.clone());
                if self.hits {
                    // Only what the listing itself shows to be gone (no disk access
                    // here: a rescan must not block).
                    let listed: HashSet<PathBuf> =
                        self.scanned.iter().map(|e| e.path.clone()).collect();
                    self.keep_selection(|p| {
                        let dir = &p.dir;
                        p.entries.retain(|e| {
                            e.path.parent() != Some(dir.as_path()) || listed.contains(&e.path)
                        })
                    });
                } else {
                    self.apply_view(show_hidden);
                }
            }
            Err(e) => {
                self.hits = false;
                self.scanned.clear();
                self.scanned_dir = None;
                self.entries.clear();
                self.selected = 0;
                self.selected_set.clear();
                self.selection_anchor = None;
                self.scroll = 0;
                self.error = Some(e);
            }
        }
    }

    /// Re-reads the directory after an outside change, keeping the selected
    /// entries (by path: the merged trash view can hold two entries of one name)
    /// so a refresh does not drop a multi-selection.
    fn reload_keep_selection(&mut self, show_hidden: bool) {
        self.keep_selection(|p| p.reload(show_hidden));
    }

    /// Runs `update` (which replaces the listing) and restores the selection. Entries
    /// that are gone leave it; nothing else ever joins it, so a delete right after a
    /// change in the folder only hits what was selected before.
    fn keep_selection(&mut self, update: impl FnOnce(&mut Self)) {
        if self.entries.is_empty() {
            return update(self);
        }
        let path_of = |p: &Self, i: usize| p.entries.get(i).map(|e| e.path.clone());
        let selected = self.selected_paths();
        let anchor = self.selection_anchor.and_then(|i| path_of(self, i));
        let focus = path_of(self, self.selected);
        update(self);
        self.selected_set = self
            .entries
            .iter()
            .enumerate()
            .filter(|(_, e)| selected.contains(&e.path))
            .map(|(i, _)| i)
            .collect();
        if path_of(self, self.selected) != focus {
            if let Some(i) = focus.and_then(|path| self.entries.iter().position(|e| e.path == path))
            {
                self.selected = i;
            } else {
                // The focused entry is gone: on to the nearest one still selected.
                let at = self.selected.min(self.entries.len().saturating_sub(1));
                self.selected = self
                    .selected_set
                    .iter()
                    .copied()
                    .min_by_key(|i| i.abs_diff(at))
                    .unwrap_or(at);
            }
        }
        if let Some(i) = anchor.and_then(|path| self.entries.iter().position(|e| e.path == path)) {
            self.selection_anchor = Some(i);
        }
    }

    /// Re-applies filter / sort / hidden visibility to the cached listing (no filesystem I/O).
    /// Falls back to [`Self::reload`] if the cache does not belong to the current directory.
    fn refilter(&mut self, show_hidden: bool) {
        if self.hits {
            // Hidden files and the filter do not apply to hits, the sorting does.
            let (col, asc) = (self.sort_col, self.sort_asc);
            return self.keep_selection(|p| {
                p.entries = filter_and_sort_entries(&p.entries, true, "", col, asc);
            });
        }
        if self.scanned_dir.as_deref() != Some(self.dir.as_path()) {
            // Nothing cached (error, not read yet): read again, off the UI thread.
            if self.loading.is_none() {
                let dir = self.dir.clone();
                self.begin_load(dir, LoadKind::Refresh, None, false, show_hidden);
            }
            return;
        }
        self.apply_view(show_hidden);
    }

    fn apply_view(&mut self, show_hidden: bool) {
        // By path: the merged trash view can hold two entries of one name.
        let prev_path = self.entries.get(self.selected).map(|e| e.path.clone());
        // A focused entry that was taken out of the selection stays out of it.
        let select = prev_path.is_none() || self.selected_set.contains(&self.selected);
        let list = filter_and_sort_entries(
            &self.scanned,
            show_hidden,
            &self.filter,
            self.sort_col,
            self.sort_asc,
        );
        self.entries = list;
        self.entries.retain(|e| chooser::shows(&e.name, e.is_dir));
        if recent::is_recent(&self.dir) {
            // Most recently used first, whatever the column sort says.
            self.entries
                .sort_by_key(|e| std::cmp::Reverse(e.modified_secs));
        }
        self.error = None;
        self.selected_set.clear();
        if let Some(path) = prev_path {
            if let Some(idx) = self.entries.iter().position(|e| e.path == path) {
                self.selected = idx;
            } else {
                self.selected = self.selected.min(self.entries.len().saturating_sub(1));
            }
        } else {
            self.selected = self.selected.min(self.entries.len().saturating_sub(1));
        }
        self.selection_anchor = None;
        if !self.entries.is_empty() {
            if select {
                self.selected_set.insert(self.selected);
            }
            self.selection_anchor = Some(self.selected);
        }
    }

    /// Starts reading `target` for navigation. A normal folder is in within
    /// [`LOAD_WAIT`] and shown right away; otherwise the pane keeps its old listing
    /// and [`Self::poll_load`] shows the new one when it arrives. A newer navigation
    /// replaces this one. Returns true if it finished here.
    fn begin_load(
        &mut self,
        target: PathBuf,
        kind: LoadKind,
        select: Option<PathBuf>,
        accept: bool,
        show_hidden: bool,
    ) -> bool {
        if recent::is_recent(&target) {
            // Not a folder on disk: the list comes from recently-used.xbel.
            self.loading = None;
            self.hits = false;
            self.commit_nav(target, kind);
            self.reload(show_hidden);
            if let Some(path) = &select {
                self.select_path(path);
            }
            return true;
        }
        let job = scan_worker::ListingJob::start(target);
        let loaded = job.wait(LOAD_WAIT);
        let load = PendingLoad {
            job,
            kind,
            select,
            accept,
        };
        match loaded {
            Some(loaded) => {
                self.loading = None;
                self.finish_load(load, loaded, show_hidden);
                true
            }
            None => {
                self.loading = Some(load);
                false
            }
        }
    }

    /// Shows the pending navigation once its listing is in.
    fn poll_load(&mut self, show_hidden: bool) -> Option<LoadDone> {
        let loaded = self.loading.as_ref()?.job.result()?;
        let load = self.loading.take()?;
        let accept = load.select.clone().filter(|_| load.accept);
        let applied = self.finish_load(load, loaded, show_hidden);
        Some(LoadDone {
            applied,
            accept: accept.filter(|_| applied),
        })
    }

    /// The folder being loaded, once it has taken long enough to say so.
    fn loading_hint(&self) -> Option<&Path> {
        self.loading
            .as_ref()
            .filter(|l| l.job.started.elapsed() >= LOADING_HINT_AFTER)
            .map(|l| l.job.dir.as_path())
    }

    /// When the "Opening …" hint of a pending navigation is due.
    fn loading_hint_due(&self) -> Option<Instant> {
        let due = self.loading.as_ref()?.job.started + LOADING_HINT_AFTER;
        (due > Instant::now()).then_some(due)
    }

    fn finish_load(
        &mut self,
        load: PendingLoad,
        loaded: scan_worker::Loaded,
        show_hidden: bool,
    ) -> bool {
        let target = load.job.dir.clone();
        match load.kind {
            // As before the move off the UI thread: opening a non-folder is a no-op.
            LoadKind::Open if !loaded.is_dir => return false,
            // A synchronous reload came in after this read started.
            LoadKind::Refresh if target != self.dir || load.job.seq <= self.loaded_seq => {
                return false
            }
            _ => {}
        }
        self.commit_nav(target, load.kind);
        self.loaded_seq = load.job.seq;
        self.hits = false;
        self.restart_git();
        self.apply_listing(loaded.result, show_hidden);
        if let Some(path) = &load.select {
            self.select_path(path);
        }
        true
    }

    /// Moves the pane to `target` (history, reset view); the listing follows.
    fn commit_nav(&mut self, target: PathBuf, kind: LoadKind) {
        match kind {
            LoadKind::Open => {
                if target == self.dir {
                    return;
                }
                self.history_back.push(self.dir.clone());
                self.history_fwd.clear();
            }
            LoadKind::Back => {
                if self.history_back.last() == Some(&target) {
                    self.history_back.pop();
                }
                self.history_fwd.push(self.dir.clone());
            }
            LoadKind::Forward => {
                if self.history_fwd.last() == Some(&target) {
                    self.history_fwd.pop();
                }
                self.history_back.push(self.dir.clone());
            }
            LoadKind::Refresh => return,
        }
        self.dir = target;
        self.entries.clear();
        self.selected_set.clear();
        self.selected = 0;
        self.scroll = 0;
        self.filter.clear();
    }

    fn select_paths(&mut self, paths: &HashSet<&Path>) {
        self.selected_set = self
            .entries
            .iter()
            .enumerate()
            .filter(|(_, e)| paths.contains(e.path.as_path()))
            .map(|(i, _)| i)
            .collect();
        if let Some(&first) = self.selected_set.iter().min() {
            self.selected = first;
        }
    }

    fn select_path(&mut self, path: &Path) {
        if let Some(idx) = self.entries.iter().position(|e| e.path == path) {
            self.select_single(idx);
        }
    }

    /// `mount` is about to go away: a pane in it goes home, a navigation into it
    /// is dropped.
    fn leave_mount(&mut self, mount: &Path, home: &Path, show_hidden: bool) {
        if self
            .loading
            .as_ref()
            .is_some_and(|l| l.job.dir.starts_with(mount))
        {
            self.loading = None;
        }
        if self.dir.starts_with(mount) {
            self.navigate(home.to_path_buf(), show_hidden);
        }
    }

    /// Back / Forward while a folder is still loading just stay where one is.
    fn cancel_open_load(&mut self) -> bool {
        if self
            .loading
            .as_ref()
            .is_some_and(|l| l.kind != LoadKind::Refresh)
        {
            self.loading = None;
            return true;
        }
        false
    }

    fn navigate(&mut self, target: PathBuf, show_hidden: bool) {
        self.begin_load(target, LoadKind::Open, None, false, show_hidden);
    }

    fn go_back(&mut self, show_hidden: bool) {
        if self.cancel_open_load() {
            return;
        }
        if let Some(prev) = self.history_back.last().cloned() {
            self.begin_load(prev, LoadKind::Back, None, false, show_hidden);
        }
    }

    fn go_forward(&mut self, show_hidden: bool) {
        if self.cancel_open_load() {
            return;
        }
        if let Some(next) = self.history_fwd.last().cloned() {
            self.begin_load(next, LoadKind::Forward, None, false, show_hidden);
        }
    }

    /// To the parent folder, with the folder one came from selected.
    fn go_up(&mut self, show_hidden: bool) {
        if let Some(parent) = self.dir.parent().map(PathBuf::from) {
            let child = self.dir.clone();
            self.begin_load(parent, LoadKind::Open, Some(child), false, show_hidden);
        }
    }

    /// Scrolls by whole rows; false if the list already is at its end.
    fn scroll_by(&mut self, rows: i32, vis_rows: usize, cols: usize) -> bool {
        let max = self
            .entries
            .len()
            .div_ceil(cols.max(1))
            .saturating_sub(vis_rows);
        let next = self.scroll.saturating_add_signed(rows as isize).min(max);
        let moved = next != self.scroll;
        self.scroll = next;
        moved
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
        if recent::is_recent(&self.dir) {
            return vexel_i18n::t("files.place_recent");
        }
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
        Self::new_with_sort(dir, show_hidden, view_mode, SortColumn::Name, true)
    }

    fn new_with_sort(
        dir: PathBuf,
        show_hidden: bool,
        view_mode: ViewMode,
        sort_col: SortColumn,
        sort_asc: bool,
    ) -> Self {
        let p0 = PaneState::new_with_sort(dir, show_hidden, view_mode, sort_col, sort_asc);
        let p1 = p0.clone();
        Self {
            panes: [p0, p1],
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

/// How the window closes while jobs are still running.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Closing {
    /// Once they are done; stays open if one fails, so the error is seen.
    WhenDone,
    /// Once they have cleaned up after being cancelled.
    Cancelling,
}

/// Whether the window closes now that the last job has ended. `asked`: the question
/// what to do about the running jobs is still open.
fn closes_after_jobs(closing: Option<Closing>, asked: bool, failed: bool) -> bool {
    match closing {
        Some(Closing::Cancelling) => true,
        Some(Closing::WhenDone) => !failed,
        None => asked && !failed,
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
    scale: vexel_ui::SurfaceScale,
    configured: bool,
    dirty: bool,
    frame_pending_since: Option<Instant>,
    exit: bool,

    theme: Theme,
    app_cfg: FilesAppConfig,
    settings_modal: SettingsModalState,
    places: Vec<SidebarPlace>,
    /// Places from the background worker (everything but drives); see `compose_places`.
    places_base: Vec<SidebarPlace>,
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
    fileop_tx: Sender<FileOpEvent>,
    fileop_rx: Receiver<FileOpEvent>,
    job_tx: Sender<fileops::JobEvent>,
    job_rx: Receiver<fileops::JobEvent>,
    jobs: Vec<fileops::JobHandle>,
    closing: Option<Closing>,
    next_job_id: u64,
    pending_conflicts: VecDeque<fileops::ConflictQuestion>,
    dialog: Option<app_dialogs::DialogState>,
    dialog_layout: dialogs::DialogLayout,
    dialog_hover: Option<dialogs::DlgHit>,
    qh: QueueHandle<FilesApp>,
    data_device_manager: Option<DataDeviceManagerState>,
    data_device: Option<DataDevice>,
    drag_out: Option<DragSource>,
    copy_source: Option<(CopyPasteSource, Vec<PathBuf>, bool)>,
    dnd_in: Option<dnd::DndIn>,
    dnd_tx: Sender<dnd::DndEvent>,
    dnd_rx: Receiver<dnd::DndEvent>,
    pending_drop_offer: Option<DragOffer>,
    last_pointer_serial: u32,
    last_key_serial: u32,
    drives: Vec<drives::Volume>,
    drive_tx: Sender<drives::DriveEvent>,
    drive_rx: Receiver<drives::DriveEvent>,
    /// Block object whose mount was started by a click (open it when mounted).
    open_after_mount: Option<String>,
    /// Preview panel cache: entry path, its preview and type description.
    panel_preview: Option<PanelCache>,
    search_gen: u64,
    search_in_flight: bool,
    /// Running as a file picker (`--choose`).
    chooser: Option<chooser::ChooseOpts>,
    chooser_name: TextInput,
    chooser_name_focus: bool,
    chooser_accepted: bool,
    /// xdg-foreign link to the portal caller's window (kept alive).
    _parent_import:
        Option<wayland_protocols::xdg::foreign::zv2::client::zxdg_imported_v2::ZxdgImportedV2>,
    /// Recursive search looks into file contents instead of names (Tab toggles).
    search_content: bool,
    /// Content search runs after typing pauses.
    content_due: Option<Instant>,
    content_cancel: Option<Arc<AtomicBool>>,
    /// Cancels the running recursive name search (new input, Esc, leaving the folder).
    name_search_cancel: Option<Arc<AtomicBool>>,
    busy_since: Instant,

    input_mode: InputMode,
    /// What the inline field is about, fixed when it opened (the selection and the
    /// active pane can change before Enter): the file to rename, or the folder to
    /// create something in.
    input_path: PathBuf,
    input: TextInput,
    clipboard: Option<FileClipOp>,
    undo_stack: Vec<UndoOp>,
    pending_delete: Option<Vec<PathBuf>>,
    /// The button Enter presses in the question about `pending_delete`.
    delete_focus: ModalFocus,
    context_menu: Option<ContextMenuState>,
    context_target: Option<PathBuf>,
    net_dialog: Option<NetworkDialogState>,
    status_msg: String,
    status_msg_until: Option<Instant>,
    free_space_str: String,
    last_title: String,
    /// inotify watch on the WM appearance stamp (replaces 2-4 s GetTheme/GetLocale IPC polls).
    appearance: vexel_ui::AppearanceWatcher,
    /// Recomputes sidebar places / network mounts off the UI thread on change.
    places_watch: places_watch::PlacesWatcher,
    /// inotify on the directories shown in the panes.
    dir_watch: dir_watch::DirWatcher,
    /// Re-reads directories changed on disk off the UI thread.
    rescan: scan_worker::ScanWorker,

    text_engine: TextEngine,
    renderer: FilesRenderer,
    canvas: Option<Canvas>,

    pointer: Option<wl_pointer::WlPointer>,
    keyboard: Option<wl_keyboard::WlKeyboard>,
    modifiers: Modifiers,
    key_repeater: KeyRepeater<(u32, Keysym, Option<String>)>,
    last_pointer_pos: (f64, f64),
    scroll: ScrollAccumulator,
    last_click: Option<(Instant, usize, usize)>,
    /// Active mouse drag-and-drop source: `(source_pane_idx, source_paths, press_logical_pos)`
    drag_source: Option<(usize, Vec<PathBuf>, (f64, f64))>,
    dragging_scrollbar: Option<(usize, f32)>,
    type_ahead: (String, Instant),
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
        let key = keysym_to_input_key(sym, utf8);
        match self.input.handle_key(
            key,
            utf8,
            self.modifiers.ctrl,
            self.modifiers.shift,
            self.modifiers.alt,
        ) {
            TextInputEvent::Changed => {
                if self.input_mode == InputMode::Filter {
                    let q = self.input.text().to_string();
                    let show = self.show_hidden;
                    let p = self.tab_mut().active_mut();
                    p.filter = q;
                    p.select_single(0);
                    p.scroll = 0;
                    p.leave_hits(show);
                } else if self.input_mode == InputMode::RecursiveSearch {
                    self.run_recursive_search();
                }
                self.dirty = true;
                true
            }
            TextInputEvent::Moved => {
                self.dirty = true;
                true
            }
            _ => false,
        }
    }

    fn start_input_mode(&mut self, mode: InputMode, initial: impl Into<String>) {
        self.input_mode = mode;
        self.input_path = self.tab().active().dir.clone();
        self.input.set_text(initial);
        self.input.focused = true;
        if matches!(mode, InputMode::PathEdit | InputMode::Rename) {
            self.input.select_all();
        }
        self.dirty = true;
    }

    fn is_busy(&self) -> bool {
        self.net_busy
            || !self.jobs.is_empty()
            || self.search_in_flight
            || self.loading_hint().is_some()
            || self.dialog_busy()
            || self
                .panel_preview
                .as_ref()
                .is_some_and(|c| c.preview.loading_recently())
    }

    /// Keys for the file picker; true when the key should auto-repeat.
    fn chooser_key(&mut self, sym: Keysym, utf8: Option<&str>) -> bool {
        let save = self.chooser.as_ref().is_some_and(|o| o.save);
        match sym {
            Keysym::Escape if self.leave_hits() => false,
            Keysym::Escape => {
                self.request_exit();
                false
            }
            Keysym::Tab if save => {
                self.chooser_name_focus = !self.chooser_name_focus;
                self.dirty = true;
                false
            }
            _ if !self.chooser_name_focus => false,
            Keysym::Return | Keysym::KP_Enter => {
                self.chooser_accept();
                false
            }
            Keysym::Up | Keysym::Down | Keysym::Page_Up | Keysym::Page_Down => {
                self.apply_navigation_key(sym, false);
                true
            }
            _ => {
                let key = keysym_to_input_key(sym, utf8);
                let (c, s, a) = (
                    self.modifiers.ctrl,
                    self.modifiers.shift,
                    self.modifiers.alt,
                );
                match self.chooser_name.handle_key(key, utf8, c, s, a) {
                    TextInputEvent::Changed | TextInputEvent::Moved => {
                        self.dirty = true;
                        true
                    }
                    _ => false,
                }
            }
        }
    }

    /// Save mode: clicking a file takes over its name (stem selected).
    fn chooser_pick_name(&mut self, pane: usize, row: usize) {
        let Some(e) = self.tab().panes[pane].entries.get(row).cloned() else {
            return;
        };
        if e.is_dir {
            return;
        }
        let name = e
            .path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or(e.name);
        self.set_chooser_name(&name);
    }

    fn set_chooser_name(&mut self, name: &str) {
        self.chooser_name.set_text(name);
        select_stem(&mut self.chooser_name);
        self.chooser_name_focus = true;
        self.dirty = true;
    }

    fn chooser_next_filter(&mut self) {
        let Some(o) = self.chooser.as_mut() else {
            return;
        };
        if o.filters.is_empty() {
            return;
        }
        o.current_filter = (o.current_filter + 1) % o.filters.len();
        chooser::set_view(o.filters.get(o.current_filter).cloned(), o.directory);
        let show = self.show_hidden;
        for tab in &mut self.tabs {
            for pane in &mut tab.panes {
                pane.refilter(show);
            }
        }
        self.dirty = true;
    }

    /// What Accept would return (open mode) or the target (save mode).
    fn chooser_selection(&self) -> Vec<PathBuf> {
        let Some(o) = self.chooser.as_ref() else {
            return Vec::new();
        };
        let pane = self.tab().active();
        if o.save {
            let name = self.chooser_name.text().trim();
            if name.is_empty() || name.contains('/') || recent::is_recent(&pane.dir) {
                return Vec::new();
            }
            return vec![pane.dir.join(name)];
        }
        if o.directory {
            // The folder shown, unless several folders are selected (multiple mode).
            let dirs: Vec<PathBuf> = pane
                .selected_entries()
                .into_iter()
                .filter(|e| e.is_dir)
                .map(|e| e.path)
                .collect();
            if o.multiple && dirs.len() > 1 {
                return dirs;
            }
            if recent::is_recent(&pane.dir) {
                return Vec::new();
            }
            return vec![pane.dir.clone()];
        }
        let mut files: Vec<PathBuf> = pane
            .selected_entries()
            .into_iter()
            .filter(|e| !e.is_dir)
            .map(|e| e.path)
            .collect();
        if !o.multiple {
            files.truncate(1);
        }
        files
    }

    fn chooser_accept(&mut self) {
        if self.chooser_accepted {
            return; // answered already, only waiting for a job to finish
        }
        let Some(save) = self.chooser.as_ref().map(|o| o.save) else {
            return;
        };
        let paths = self.chooser_selection();
        let Some(first) = paths.first().cloned() else {
            return;
        };
        if save {
            if first.is_dir() {
                self.navigate_active(first);
                self.chooser_name.clear();
                return;
            }
            if first.exists() {
                self.confirm_dialog(
                    vexel_i18n::t("files.choose.overwrite_title"),
                    vexel_i18n::tf(
                        "files.choose.overwrite_msg",
                        &[("name", &app_dialogs::file_name(&first))],
                    ),
                    vexel_i18n::t("files.choose.overwrite_ok"),
                    app_dialogs::ConfirmAction::Overwrite(first),
                );
                return;
            }
        }
        self.chooser_finish(paths);
    }

    fn chooser_finish(&mut self, paths: Vec<PathBuf>) {
        let Some(o) = self.chooser.as_ref() else {
            return;
        };
        let out = chooser::output(&paths, o);
        let mut stdout = std::io::stdout().lock();
        if stdout
            .write_all(out.as_bytes())
            .and_then(|_| stdout.flush())
            .is_ok()
        {
            self.chooser_accepted = true;
        }
        if self.jobs.is_empty() {
            self.exit = true;
        } else {
            self.closing = Some(Closing::WhenDone);
            self.dirty = true;
        }
    }

    /// Texts of the picker bar (the name field is passed separately).
    fn chooser_bar(&self) -> Option<ui::ChooserView<'static>> {
        let o = self.chooser.as_ref()?;
        let sel = self.chooser_selection();
        let summary = if o.directory {
            vexel_i18n::tf(
                "files.choose.folder",
                &[(
                    "dir",
                    &sel.first().map(|d| trash::tilde(d)).unwrap_or_default(),
                )],
            )
        } else if sel.is_empty() {
            vexel_i18n::t("files.choose.pick_hint")
        } else if sel.len() == 1 {
            app_dialogs::file_name(&sel[0])
        } else {
            vexel_i18n::tf(
                "files.choose.n_selected",
                &[("count", &sel.len().to_string())],
            )
        };
        let accept_label = o.accept_label.clone().unwrap_or_else(|| {
            vexel_i18n::t(if o.save {
                "files.choose.save"
            } else if o.directory {
                "files.choose.select"
            } else {
                "common.open"
            })
        });
        let filter_label = o.filters.get(o.current_filter).map(|f| f.label.clone());
        let choices = o.choices.iter().map(chooser::Choice::display).collect();
        Some(ui::ChooserView {
            name: None,
            name_focused: self.chooser_name_focus,
            summary,
            filter_label,
            choices,
            accept_label,
            accept_enabled: !sel.is_empty(),
        })
    }

    fn toggle_preview_panel(&mut self) {
        self.app_cfg.preview_panel = !self.app_cfg.preview_panel;
        if !self.app_cfg.preview_panel {
            self.panel_preview = None;
        }
        self.save_app_cfg();
        self.dirty = true;
    }

    /// Fills the renderer's preview panel for the selected entry (loads on change).
    fn update_preview_panel(&mut self) {
        if !self.app_cfg.preview_panel {
            self.renderer.preview_panel = None;
            return;
        }
        let pane = self.tab().active();
        let Some(entry) = pane.entries.get(pane.selected).cloned() else {
            self.renderer.preview_panel = Some(ui::PreviewPanelData {
                preview: None,
                name: pane.tab_title(),
                badge: "DIR".into(),
                is_dir: true,
                fields: Vec::new(),
            });
            return;
        };
        if self.panel_preview.as_ref().map(|c| &c.preview.path) != Some(&entry.path) {
            let desc = if entry.is_dir {
                vexel_i18n::t("files.kind.dir")
            } else {
                let db = mime::MimeDb::global();
                let m = db.type_for_path(&entry.path);
                db.describe(&m).unwrap_or(m)
            };
            let dims = (!entry.is_dir && thumbs::is_thumbnailable_name(&entry.name))
                .then(|| image_dims(&entry.path))
                .flatten();
            self.panel_preview = Some(PanelCache {
                preview: preview::Preview::load(entry.path.clone(), 600),
                desc,
                dims,
            });
        }
        let Some(PanelCache {
            preview: prev,
            desc,
            dims,
        }) = self.panel_preview.as_ref()
        else {
            return;
        };
        let mut fields = vec![(vexel_i18n::t("files.props.kind"), desc.clone())];
        match prev.content() {
            Some(preview::Content::Dir { files, dirs }) => fields.push((
                vexel_i18n::t("files.preview.contents"),
                vexel_i18n::tf(
                    "files.preview.dir",
                    &[("files", &files.to_string()), ("dirs", &dirs.to_string())],
                ),
            )),
            _ if !entry.is_dir => {
                fields.push((vexel_i18n::t("files.props.size"), format_size(entry.size)));
                if let Some((w, h)) = dims {
                    fields.push((vexel_i18n::t("files.preview.dims"), format!("{w} × {h}")));
                }
            }
            _ => {}
        }
        fields.push((
            vexel_i18n::t("files.props.modified"),
            entry.modified_str.clone(),
        ));
        if let Some(note) = &entry.note {
            fields.push((String::new(), note.clone()));
        }
        self.renderer.preview_panel = Some(ui::PreviewPanelData {
            preview: Some(prev.clone()),
            name: entry.name.clone(),
            badge: entry.ext_badge.clone(),
            is_dir: entry.is_dir,
            fields,
        });
    }

    /// Copies text to the clipboard and says so in the status bar.
    pub(crate) fn copy_text(&mut self, text: &str) {
        if set_wm_clipboard_text(text) {
            self.set_status(vexel_i18n::t("files.props.copied"));
        } else {
            self.set_status(vexel_i18n::tf(
                "files.status.clipboard_unavailable",
                &[("path", text)],
            ));
        }
    }

    fn push_undo(&mut self, op: UndoOp) {
        self.undo_stack.push(op);
        if self.undo_stack.len() > 32 {
            self.undo_stack.remove(0);
        }
    }

    fn perform_undo(&mut self) {
        let Some(op) = self.undo_stack.pop() else {
            return;
        };
        let renamed: Vec<(PathBuf, PathBuf)>;
        let err = match op {
            UndoOp::Move(pairs) => {
                return self.start_task(vexel_i18n::t("ux.btn_undo"), move |ctx| {
                    tasks::undo(pairs, false, ctx)
                })
            }
            UndoOp::Trash(pairs) => {
                return self.start_task(vexel_i18n::t("ux.btn_undo"), move |ctx| {
                    tasks::undo(pairs, true, ctx)
                })
            }
            // Never replace whatever has appeared under the old name since.
            UndoOp::Rename { from, to } => {
                let res = fs_ops::rename_noreplace(&to, &from);
                renamed = vec![(to, from)];
                res.err().map(|e| e.to_string())
            }
            UndoOp::Renames(pairs) => {
                renamed = pairs.into_iter().map(|(from, to)| (to, from)).collect();
                rename::apply(&renamed).err()
            }
        };
        if err.is_none() {
            self.follow_renames(&renamed);
        }
        self.reload_active_tab();
        // Not whatever moved up to the place of the renamed files.
        if err.is_none() {
            let names: HashSet<&Path> = renamed.iter().map(|(_, to)| to.as_path()).collect();
            self.tab_mut().active_mut().select_paths(&names);
        }
        match err {
            None => self.set_status(vexel_i18n::t("ux.btn_undo")),
            Some(e) => self.set_status(vexel_i18n::tf("files.status.error", &[("error", &e)])),
        }
    }

    /// Search hits stay in the list under their new names.
    fn follow_renames(&mut self, pairs: &[(PathBuf, PathBuf)]) {
        let map: HashMap<&Path, &Path> = pairs
            .iter()
            .map(|(from, to)| (from.as_path(), to.as_path()))
            .collect();
        for pane in self.tabs.iter_mut().flat_map(|t| &mut t.panes) {
            pane.rename_hits(&map);
        }
    }

    fn apply_batch_rename(&mut self, pairs: Vec<(PathBuf, PathBuf)>) {
        match rename::apply(&pairs) {
            Ok(()) => {
                self.follow_renames(&pairs);
                self.reload_active_tab();
                let targets: HashSet<&Path> = pairs.iter().map(|(_, to)| to.as_path()).collect();
                self.tab_mut().active_mut().select_paths(&targets);
                self.set_status(vexel_i18n::tn("files.batch.done", pairs.len()));
                self.push_undo(UndoOp::Renames(pairs));
            }
            Err(e) => {
                self.reload_active_tab();
                self.set_status(vexel_i18n::tf("files.status.error", &[("error", &e)]));
            }
        }
    }

    /// F2: inline rename for one entry, the batch dialog for several.
    fn rename_selected(&mut self) {
        let entries = self.tab().active().selected_entries();
        if entries.len() > 1 {
            self.batch_rename_dialog(entries);
        } else if let Some(e) = entries.into_iter().next() {
            // Search hits show their path from the search folder as name.
            self.start_input_mode(InputMode::Rename, app_dialogs::file_name(&e.path));
            if !e.is_dir {
                select_stem(&mut self.input);
            }
            self.input_path = e.path;
        }
    }

    fn open_dir_in_new_tab(&mut self, dir: PathBuf) {
        if !dir.is_dir() {
            return;
        }
        let mode = self.tab().active().view_mode;
        self.tabs.push(TabData::new(dir, self.show_hidden, mode));
        self.active_tab = self.tabs.len() - 1;
        self.refresh_free_space();
        self.dirty = true;
    }

    fn spawn_file_batch(
        &mut self,
        sources: Vec<PathBuf>,
        dst_dir: PathBuf,
        is_move: bool,
        verb: String,
    ) {
        self.spawn_spec(
            fileops::JobSpec {
                sources,
                dst_dir,
                is_move,
                dst_name: None,
            },
            verb,
        );
    }

    fn spawn_spec(&mut self, mut spec: fileops::JobSpec, verb: String) {
        if spec.sources.is_empty() {
            return;
        }
        // Snapshots are read-only: moving out of one copies (a move would copy
        // and then fail to delete the source).
        if spec.is_move
            && spec
                .sources
                .iter()
                .any(|p| snapshot_ui::snapshot_of(p).is_some())
        {
            spec.is_move = false;
        }
        self.add_job(|id, tx| fileops::spawn_job(id, spec, verb, tx));
    }

    /// Runs `task` in the background; it shows in the status bar and can be cancelled.
    pub(crate) fn start_task(
        &mut self,
        verb: String,
        task: impl FnOnce(&mut fileops::TaskCtx) -> fileops::JobResult + Send + 'static,
    ) {
        self.add_job(|id, tx| fileops::spawn_task(id, verb, tx, task));
    }

    fn add_job(
        &mut self,
        spawn: impl FnOnce(u64, Sender<fileops::JobEvent>) -> fileops::JobHandle,
    ) {
        self.next_job_id += 1;
        if self.jobs.is_empty() {
            self.busy_since = Instant::now();
        }
        let mut job = spawn(self.next_job_id, self.job_tx.clone());
        let pane = self.tab().active();
        job.started_in = pane.dir.clone();
        job.selection = pane.selected_paths();
        self.jobs.push(job);
        self.status_msg.clear();
        self.status_msg_until = None;
        self.dirty = true;
    }

    /// Closes the window, or asks first while jobs are running: they would end with it
    /// and leave half of their work behind.
    fn request_exit(&mut self) {
        // Asked to close again while cancelled jobs hang (a dead share): just go.
        if self.jobs.is_empty() || self.closing == Some(Closing::Cancelling) {
            self.exit = true;
            return;
        }
        // A question a job is waiting on comes back afterwards.
        if let Some(app_dialogs::DialogKind::Conflict { q, .. }) =
            self.dialog.take().map(|d| d.kind)
        {
            self.pending_conflicts.push_front(q);
        }
        self.pending_delete = None;
        self.open_dialog(app_dialogs::DialogState::new(
            app_dialogs::DialogKind::CloseBusy,
        ));
    }

    /// The last job has ended (see [`closes_after_jobs`]).
    fn jobs_ended(&mut self, failed: bool) {
        let asked = matches!(
            self.dialog.as_ref().map(|d| &d.kind),
            Some(app_dialogs::DialogKind::CloseBusy)
        );
        if asked {
            self.dialog = None;
            self.dialog_layout = Default::default();
        }
        let waited = asked || self.closing.is_some();
        self.exit |= closes_after_jobs(self.closing.take(), asked, failed)
            || (waited && self.chooser_accepted);
        if waited && failed {
            // The window stayed open for this message: it does not fade out.
            self.status_msg_until = None;
        }
    }

    fn cancel_jobs(&mut self) {
        for job in &self.jobs {
            job.cancel();
        }
        self.pending_conflicts.clear();
        if matches!(
            self.dialog.as_ref().map(|d| &d.kind),
            Some(app_dialogs::DialogKind::Conflict { .. })
        ) {
            self.dialog = None;
            self.dialog_layout = Default::default();
        }
        self.dirty = true;
    }

    fn drain_job_events(&mut self) {
        while let Ok(ev) = self.job_rx.try_recv() {
            match ev {
                fileops::JobEvent::Progress { job_id, progress } => {
                    // No redraw here: the main loop repaints busy state every
                    // `BUSY_FRAME`, which is all a progress bar needs.
                    if let Some(job) = self.jobs.iter_mut().find(|j| j.id == job_id) {
                        job.progress = progress;
                    }
                }
                fileops::JobEvent::Conflict(q) => {
                    self.pending_conflicts.push_back(q);
                }
                fileops::JobEvent::Done(res) => {
                    let Some(pos) = self.jobs.iter().position(|j| j.id == res.job_id) else {
                        continue;
                    };
                    let job = self.jobs.remove(pos);
                    let failed = !res.cancelled && !res.errors.is_empty();
                    if failed && self.closing == Some(Closing::WhenDone) {
                        self.closing = None;
                    }
                    self.pending_conflicts.retain(|q| q.job_id != res.job_id);
                    if !res.moved.is_empty() {
                        self.push_undo(UndoOp::Move(res.moved));
                    }
                    if !res.trashed.is_empty() {
                        self.push_undo(UndoOp::Trash(res.trashed));
                    }
                    self.reload_after_job(&res.dirs);
                    self.select_after_job(&job, res.first.as_deref().filter(|_| res.count == 1));
                    if res.cancelled {
                        self.set_status(vexel_i18n::tf(
                            "files.ops.cancelled",
                            &[("count", &res.count.to_string())],
                        ));
                    } else if let Some(line) = res.summary {
                        self.set_status(line);
                    } else if let Some(err) = res.errors.first() {
                        self.set_status(vexel_i18n::tf("files.status.error", &[("error", err)]));
                    } else if let Some(path) = res.first.filter(|_| res.count == 1) {
                        let name = app_dialogs::file_name(&path);
                        self.set_status(format!("{}: {name}", job.verb));
                    } else if res.count > 0 {
                        self.set_status(format!("{}: {}", job.verb, res.count));
                    }
                    if self.jobs.is_empty() {
                        self.jobs_ended(failed);
                    }
                }
            }
        }
    }

    /// Moves the selection to the result of a finished job, but only if the user is
    /// still where they started it with the same files selected: a selection made
    /// meanwhile must not change under their hands.
    fn select_after_job(&mut self, job: &fileops::JobHandle, result: Option<&Path>) {
        let (vis, cols) = self.active_pane_dims();
        let pane = self.tab_mut().active_mut();
        if pane.dir == job.started_in && pane.select_result(&job.selection, result) {
            pane.ensure_selected_visible(vis, cols);
        }
    }

    /// Progress line + fraction for the status bar while copy / move jobs run.
    fn job_status(&self) -> Option<(String, f32)> {
        let job = self.jobs.first()?;
        let p = &job.progress;
        let mut label = match self.closing {
            Some(Closing::Cancelling) => {
                return Some((vexel_i18n::t("files.ops.cancelling"), p.fraction()))
            }
            Some(Closing::WhenDone) => {
                format!("{} · ", vexel_i18n::t("files.ops.closes_when_done"))
            }
            None => String::new(),
        };
        label.push_str(&format!(
            "{} {}/{}",
            job.verb,
            p.done_items.min(p.total_items),
            p.total_items
        ));
        if p.total_bytes > 0 {
            label.push_str(&format!(
                " · {} / {}",
                format_size(p.done_bytes),
                format_size(p.total_bytes)
            ));
            let rate = job.rate();
            if rate > 0.0 {
                label.push_str(&format!(" · {}/s", format_size(rate as u64)));
            }
            if let Some(eta) = job.eta() {
                label.push_str(&format!(
                    " · {}",
                    vexel_i18n::tf("files.ops.eta", &[("time", &format_eta(eta))])
                ));
            }
        }
        if !p.current.is_empty() {
            label.push_str(&format!(" · {}", p.current));
        }
        if self.jobs.len() > 1 {
            label.push_str(&format!(" (+{})", self.jobs.len() - 1));
        }
        Some((label, p.fraction()))
    }

    fn drain_fileop_events(&mut self) {
        while let Ok(ev) = self.fileop_rx.try_recv() {
            match ev {
                FileOpEvent::SearchDone {
                    gen,
                    root,
                    query,
                    hits,
                } => {
                    if gen != self.search_gen {
                        continue;
                    }
                    self.search_in_flight = false;
                    if self.input_mode == InputMode::RecursiveSearch
                        && self.tab().active().dir == root
                    {
                        let count = hits.entries.len();
                        let mut msg = if hits.more {
                            vexel_i18n::tf(
                                "files.status.search_more",
                                &[("query", &query), ("count", &count.to_string())],
                            )
                        } else {
                            vexel_i18n::tnf(
                                "files.status.search_results",
                                count,
                                &[("query", &query)],
                            )
                        };
                        if hits.skipped {
                            msg.push_str("  ·  ");
                            msg.push_str(&vexel_i18n::t("files.status.search_skipped"));
                        }
                        self.tab_mut().active_mut().show_hits(hits.entries);
                        self.set_status(msg);
                    }
                }
                FileOpEvent::Versions { gen, result } => self.versions_loaded(gen, result),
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

    /// Asks the places worker for a fresh sidebar / mount list. Never blocks: a
    /// bookmark on a dead network share must not freeze the window.
    fn refresh_mounts(&mut self) {
        self.places_watch.request();
    }

    /// Applies finished background rescans (directories changed on disk).
    fn drain_rescans(&mut self) {
        let show = self.show_hidden;
        for r in self.rescan.take_ready() {
            let mut changed = false;
            for tab in &mut self.tabs {
                for pane in tab.panes.iter_mut().filter(|p| p.dir == r.dir) {
                    changed |= pane.apply_rescan(r.result.clone(), r.seq, show);
                }
            }
            if changed {
                self.dirty = true;
            }
        }
    }

    /// Takes over a new snapshot from the places worker, if one arrived.
    fn drain_places(&mut self) {
        let Some(snap) = self.places_watch.take_latest() else {
            return;
        };
        if snap.net_mounts != self.net_mounts {
            self.net_mounts = snap.net_mounts;
            self.dirty = true;
        }
        self.places_base = snap.base;
        let next_places = self.compose_places();
        if next_places != self.places {
            self.places = next_places;
            self.dirty = true;
        }
    }

    fn navigate_active(&mut self, target: PathBuf) {
        self.navigate_active_select(target, None, false);
    }

    /// Opens `target` in the active pane and selects `select` in it once its
    /// listing is in; with `accept` a file dialog then picks it.
    fn navigate_active_select(&mut self, target: PathBuf, select: Option<PathBuf>, accept: bool) {
        // A name search belongs to the folder it started in. The cancelled thread
        // sends no SearchDone, so the busy state ends here.
        if let Some(c) = self.name_search_cancel.take() {
            c.store(true, AtomicOrdering::Relaxed);
            self.search_in_flight = false;
        }
        let show = self.show_hidden;
        let (vis, cols) = self.active_pane_dims();
        self.thumbs.bump_generation();
        let accept_path = select.clone().filter(|_| accept);
        let p = self.tab_mut().active_mut();
        let done = p.begin_load(target, LoadKind::Open, select, accept, show);
        p.ensure_selected_visible(vis, cols);
        // Still loading: `drain_loads` finishes the rest (free space would stat a
        // folder that may hang).
        if done {
            self.refresh_free_space();
            if let Some(path) = accept_path {
                self.accept_if_selected(&path);
            }
        }
        self.dirty = true;
    }

    /// Shows navigation listings that came in since the last turn.
    fn drain_loads(&mut self) {
        let show = self.show_hidden;
        let mut active_changed = false;
        let mut accept = None;
        for (t_idx, tab) in self.tabs.iter_mut().enumerate() {
            let active_pane = tab.active_pane;
            for (p_idx, pane) in tab.panes.iter_mut().enumerate() {
                let Some(done) = pane.poll_load(show) else {
                    continue;
                };
                self.dirty = true;
                if !done.applied || t_idx != self.active_tab {
                    continue;
                }
                let vis = self.renderer.visible_rows_per_pane[p_idx].max(1);
                let cols = if pane.view_mode == ViewMode::Icons {
                    self.renderer.grid_cols_per_pane[p_idx].max(1)
                } else {
                    1
                };
                pane.ensure_selected_visible(vis, cols);
                if p_idx == active_pane {
                    active_changed = true;
                    accept = done.accept;
                }
            }
        }
        if active_changed {
            // Thumbnails queued for the old listing are not wanted any more.
            self.thumbs.bump_generation();
            self.refresh_free_space();
        }
        if let Some(path) = accept {
            self.accept_if_selected(&path);
        }
    }

    /// File dialog (open mode): picks `path` (typed into the address bar) once its
    /// folder is shown and it really is the selected entry (a filter may hide it).
    fn accept_if_selected(&mut self, path: &Path) {
        let selected = {
            let p = self.tab().active();
            p.entries.get(p.selected).is_some_and(|e| e.path == path)
        };
        if self.chooser.as_ref().is_some_and(|o| !o.directory) && selected {
            self.chooser_accept();
        }
    }

    /// The folder the active pane is loading, once that takes noticeably long.
    fn loading_hint(&self) -> Option<&Path> {
        self.tab().active().loading_hint()
    }

    fn save_app_cfg(&mut self) {
        self.app_cfg.show_hidden = self.show_hidden;
        if let Err(err) = self.app_cfg.save() {
            warn!(error = %err, "failed to save files.kdl");
        }
    }

    fn sort_col_from_str(s: &str) -> SortColumn {
        match s {
            "size" => SortColumn::Size,
            "modified" => SortColumn::Modified,
            "kind" => SortColumn::Kind,
            _ => SortColumn::Name,
        }
    }

    fn view_mode_from_str(s: &str) -> ViewMode {
        if s == "icons" {
            ViewMode::Icons
        } else {
            ViewMode::List
        }
    }

    fn apply_app_cfg_live(&mut self, save: bool) {
        self.show_hidden = self.app_cfg.show_hidden;
        let vm = Self::view_mode_from_str(&self.app_cfg.view_mode);
        let sc = Self::sort_col_from_str(&self.app_cfg.sort_col);
        let sa = self.app_cfg.sort_asc;
        let show = self.show_hidden;
        for tab in &mut self.tabs {
            for pane in &mut tab.panes {
                pane.view_mode = vm;
                pane.sort_col = sc;
                pane.sort_asc = sa;
                pane.refilter(show);
            }
        }
        if save {
            self.save_app_cfg();
        }
        self.dirty = true;
    }

    fn build_settings_rows(app_cfg: &FilesAppConfig) -> Vec<SettingRow> {
        vec![
            SettingRow::Section {
                title: vexel_i18n::t("ux.app_set_sec_view"),
            },
            SettingRow::Toggle {
                id: 1,
                label: vexel_i18n::t("ux.files_set_show_hidden"),
                desc: None,
                value: app_cfg.show_hidden,
            },
            SettingRow::Choice {
                id: 2,
                label: vexel_i18n::t("ux.files_set_view_mode"),
                desc: None,
                options: vec![
                    ("list".into(), vexel_i18n::t("ux.files_set_view_list")),
                    ("icons".into(), vexel_i18n::t("ux.files_set_view_icons")),
                ],
                selected: app_cfg.view_mode.clone(),
            },
            SettingRow::Choice {
                id: 3,
                label: vexel_i18n::t("ux.files_set_sort_col"),
                desc: None,
                options: vec![
                    ("name".into(), vexel_i18n::t("ux.files_set_sort_name")),
                    ("size".into(), vexel_i18n::t("ux.files_set_sort_size")),
                    (
                        "modified".into(),
                        vexel_i18n::t("ux.files_set_sort_modified"),
                    ),
                    ("kind".into(), vexel_i18n::t("ux.files_set_sort_kind")),
                ],
                selected: app_cfg.sort_col.clone(),
            },
            SettingRow::Choice {
                id: 4,
                label: vexel_i18n::t("ux.files_set_sort_dir"),
                desc: None,
                options: vec![
                    ("asc".into(), vexel_i18n::t("ux.files_set_sort_asc")),
                    ("desc".into(), vexel_i18n::t("ux.files_set_sort_desc")),
                ],
                selected: if app_cfg.sort_asc { "asc" } else { "desc" }.to_string(),
            },
            SettingRow::Section {
                title: vexel_i18n::t("ux.app_set_sec_behavior"),
            },
            SettingRow::Toggle {
                id: 5,
                label: vexel_i18n::t("ux.files_set_confirm_delete"),
                desc: Some(vexel_i18n::t("ux.files_set_confirm_delete_desc")),
                value: app_cfg.confirm_delete,
            },
        ]
    }

    fn handle_settings_action(&mut self, action: SettingsModalHit) {
        match action {
            SettingsModalHit::Close => {
                self.settings_modal.close();
                self.dirty = true;
            }
            SettingsModalHit::Reset => {
                self.app_cfg = FilesAppConfig::default();
                self.apply_app_cfg_live(true);
            }
            SettingsModalHit::Toggle(1) => {
                self.app_cfg.show_hidden = !self.app_cfg.show_hidden;
                self.apply_app_cfg_live(true);
            }
            SettingsModalHit::Choice(2, val) => {
                self.app_cfg.view_mode = val;
                self.apply_app_cfg_live(true);
            }
            SettingsModalHit::Choice(3, val) => {
                self.app_cfg.sort_col = val;
                self.apply_app_cfg_live(true);
            }
            SettingsModalHit::Choice(4, val) => {
                self.app_cfg.sort_asc = val != "desc";
                self.apply_app_cfg_live(true);
            }
            SettingsModalHit::Toggle(5) => {
                self.app_cfg.confirm_delete = !self.app_cfg.confirm_delete;
                self.save_app_cfg();
                self.dirty = true;
            }
            _ => {}
        }
    }

    fn set_active_view_mode(&mut self, mode: ViewMode) {
        if self.tab().active().view_mode == mode {
            return;
        }
        self.tab_mut().active_mut().view_mode = mode;
        self.app_cfg.view_mode = match mode {
            ViewMode::Icons => "icons".to_string(),
            ViewMode::List => "list".to_string(),
        };
        self.save_app_cfg();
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
        self.update_active_tab(true);
    }

    /// Re-applies the hidden-files toggle etc. to the active tab from the cached listings.
    fn refilter_active_tab(&mut self) {
        self.update_active_tab(false);
        if self.input_mode == InputMode::RecursiveSearch {
            self.run_recursive_search();
        }
    }

    /// Ctrl+R / Refresh: from disk, and back from search hits to the folder.
    fn refresh(&mut self) {
        self.thumbs.clear();
        self.tab_mut().active_mut().hits = false;
        self.reload_active_tab();
    }

    /// Esc with the search field already closed: back to the folder. False if no hits
    /// are shown.
    fn leave_hits(&mut self) -> bool {
        let show = self.show_hidden;
        let pane = self.tab_mut().active_mut();
        if !pane.hits {
            return false;
        }
        pane.leave_hits(show);
        self.dirty = true;
        true
    }

    fn update_active_tab(&mut self, rescan: bool) {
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
        if rescan {
            tab.panes[0].reload(show);
        } else {
            tab.panes[0].refilter(show);
        }
        tab.panes[0].ensure_selected_visible(vis0, cols0);
        if tab.dual_pane {
            if rescan {
                tab.panes[1].reload(show);
            } else {
                tab.panes[1].refilter(show);
            }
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
        } else if self.chooser.is_some() {
            // Save mode, Enter in the list: save under the highlighted file's name
            // (arrow keys do not fill the name field, so it may hold another one).
            if self.chooser.as_ref().is_some_and(|o| o.save) && !self.chooser_name_focus {
                let (pane, row) = {
                    let t = self.tab();
                    (t.active_pane, t.active().selected)
                };
                self.chooser_pick_name(pane, row);
            }
            self.chooser_accept();
        } else {
            match open_with_default_app(&entry.path) {
                Ok(app) => {
                    recent::add(&entry.path);
                    if recent::is_recent(&self.tab().active().dir) {
                        self.reload_active_tab();
                    }
                    self.set_status(vexel_i18n::tf(
                        "files.open_with.opened_name",
                        &[("name", &entry.name), ("app", &app)],
                    ))
                }
                Err(e) => self.set_status(vexel_i18n::tf("files.status.error", &[("error", &e)])),
            }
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
        if self.tabs.len() == 1 {
            return self.request_exit();
        }
        self.tabs.remove(idx);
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
        let sources: Vec<PathBuf> = self.tab().panes[src_pane]
            .selected_entries()
            .into_iter()
            .map(|e| e.path)
            .collect();
        if sources.is_empty() {
            return;
        }
        let dst_dir = self.tab().panes[dst_pane].dir.clone();
        let verb = if is_move {
            vexel_i18n::t("files.status.moved")
        } else {
            vexel_i18n::t("files.status.copied_verb")
        };
        self.spawn_file_batch(sources, dst_dir, is_move, verb);
    }

    fn paste_clipboard(&mut self) {
        let dst_dir = self.tab().active().dir.clone();
        if recent::is_recent(&dst_dir) {
            self.set_status(vexel_i18n::t("files.recent.readonly"));
            return;
        }
        let Some(op) = self.clipboard.clone() else {
            if !self.paste_from_wayland(dst_dir) {
                self.set_status(vexel_i18n::t("files.status.clipboard_empty"));
            }
            return;
        };
        let (sources, is_cut) = match op {
            FileClipOp::Copy(paths) => (paths, false),
            FileClipOp::Cut(paths) => (paths, true),
        };
        if is_cut {
            self.clipboard = None;
            self.drop_cut_selection();
        }
        let verb = if is_cut {
            vexel_i18n::t("files.status.moved")
        } else {
            vexel_i18n::t("files.status.pasted_verb")
        };
        self.spawn_file_batch(sources, dst_dir, is_cut, verb);
    }

    /// A file path typed into the address bar: opens its folder with the file
    /// selected. In a file dialog it picks the file (open mode) or takes its name
    /// (save mode, also for a file that does not exist yet). False if there is
    /// nothing to go to.
    fn open_path_to_file(&mut self, path: &Path) -> bool {
        let (Some(parent), Some(name)) = (path.parent(), path.file_name()) else {
            return false;
        };
        let save = self.chooser.as_ref().is_some_and(|o| o.save);
        if !parent.is_dir() || !(path.exists() || save) {
            return false;
        }
        let name = name.to_string_lossy().into_owned();
        // Accept only once the file really is the selected entry (a filter may hide it).
        let accept = !save && self.chooser.as_ref().is_some_and(|o| !o.directory);
        self.navigate_active_select(parent.to_path_buf(), Some(path.to_path_buf()), accept);
        if save {
            self.set_chooser_name(&name);
        }
        true
    }

    fn select_entry(&mut self, path: &Path) {
        let (vis, cols) = self.active_pane_dims();
        let pane = self.tab_mut().active_mut();
        pane.select_path(path);
        pane.ensure_selected_visible(vis, cols);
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
        self.input.clear();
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
            dlg.error_msg = Some(vexel_i18n::t("ux.files_net_enter_host"));
            self.dirty = true;
            return;
        }
        dlg.error_msg = None;
        dlg.busy_msg = Some(vexel_i18n::t("ux.files_net_scanning"));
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
            dlg.error_msg = Some(vexel_i18n::t("ux.files_net_enter_host"));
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
        dlg.busy_msg = Some(vexel_i18n::tf(
            "ux.files_net_connecting",
            &[("host", &format!("{host}/{share}"))],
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
                pane.leave_mount(&mnt.mount_point, &home, show);
            }
        }
        self.set_status(vexel_i18n::tf(
            "files.status.unmounting",
            &[("label", &mnt.label)],
        ));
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
            self.set_status(vexel_i18n::tf(
                "files.status.connecting",
                &[("uri", &bm.display_uri())],
            ));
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
                    self.set_status(vexel_i18n::tf(
                        "files.status.connected",
                        &[("label", &label)],
                    ));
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
                            pane.leave_mount(&mount_point, &home, show);
                        }
                    }
                    self.refresh_free_space();
                    self.set_status(vexel_i18n::tf(
                        "files.status.unmounted",
                        &[("label", &label)],
                    ));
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
            self.input.clear();
        }

        let target_entry = {
            let tab = self.tab_mut();
            if pane_idx < 2 && (pane_idx == 0 || tab.dual_pane) {
                tab.active_pane = pane_idx;
            }
            if let Some(r) = row_idx {
                let pane = tab.active_mut();
                if r < pane.entries.len() {
                    if !pane.selected_set.contains(&r) {
                        pane.select_single(r);
                    } else {
                        pane.selected = r;
                    }
                    pane.entries.get(r).cloned()
                } else {
                    None
                }
            } else {
                None
            }
        };

        let has_clip = self.clipboard.is_some() || self.wayland_clipboard_has_files();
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

        let in_trash = self.in_trash();
        let entries = if in_trash {
            self.context_target = target_entry.as_ref().map(|e| e.path.clone());
            let mut v = Vec::new();
            if target_entry.is_some() {
                v.push(item(
                    ContextAction::Restore,
                    &vexel_i18n::t("files.trash.restore"),
                    "",
                    true,
                    false,
                ));
                v.push(item(
                    ContextAction::PermanentDelete,
                    &vexel_i18n::t("files.ctx.delete_permanent"),
                    "Del",
                    true,
                    true,
                ));
                v.push(item(
                    ContextAction::CopyPath,
                    &vexel_i18n::t("files.ctx.copy_path"),
                    "",
                    true,
                    false,
                ));
                v.push(ContextMenuEntry::Separator);
            }
            v.push(item(
                ContextAction::EmptyTrash,
                &vexel_i18n::t("files.trash.empty"),
                "",
                !self.tab().active().scanned.is_empty(),
                true,
            ));
            v.push(item(
                ContextAction::Refresh,
                &vexel_i18n::t("files.ctx.refresh"),
                "Ctrl+R",
                true,
                false,
            ));
            v
        } else if let Some(ref entry) = target_entry {
            self.context_target = Some(entry.path.clone());
            let mut v = Vec::with_capacity(18);
            v.push(item(
                ContextAction::Open,
                &vexel_i18n::t("files.ctx.open"),
                "Enter",
                true,
                false,
            ));
            if snapshot_ui::snapshot_of(&entry.path).is_some() {
                v.push(item(
                    ContextAction::SnapshotRestore,
                    &vexel_i18n::t("files.snap.restore"),
                    "",
                    true,
                    false,
                ));
            }
            if entry.is_dir {
                v.push(item(
                    ContextAction::OpenInNewTab,
                    &vexel_i18n::t("files.ctx.open_new_tab"),
                    "",
                    true,
                    false,
                ));
                v.push(item(
                    ContextAction::AddBookmark,
                    &vexel_i18n::t("files.bookmarks.add"),
                    "",
                    true,
                    false,
                ));
                v.push(item(
                    ContextAction::ExtractRecursive,
                    &vexel_i18n::t("files.ctx.extract_in_folder"),
                    "Ctrl+Shift+E",
                    true,
                    false,
                ));
            } else {
                v.push(item(
                    ContextAction::OpenWith,
                    &vexel_i18n::t("files.ctx.open_with"),
                    "",
                    true,
                    false,
                ));
                if is_archive_path(&entry.path) {
                    v.push(item(
                        ContextAction::ExtractArchive,
                        &vexel_i18n::t("files.ctx.extract_here"),
                        "Ctrl+E",
                        true,
                        false,
                    ));
                    v.push(item(
                        ContextAction::ExtractRecursive,
                        &vexel_i18n::t("files.ctx.extract_recursive"),
                        "Ctrl+Shift+E",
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
            v.push(item(
                ContextAction::Copy,
                &vexel_i18n::t("files.ctx.copy"),
                "Ctrl+C",
                true,
                false,
            ));
            v.push(item(
                ContextAction::Cut,
                &vexel_i18n::t("files.ctx.cut"),
                "Ctrl+X",
                true,
                false,
            ));
            v.push(item(
                ContextAction::Paste,
                &vexel_i18n::t("files.ctx.paste"),
                "Ctrl+V",
                has_clip,
                false,
            ));
            v.push(item(
                ContextAction::Duplicate,
                &vexel_i18n::t("files.ctx.duplicate"),
                "",
                true,
                false,
            ));
            v.push(ContextMenuEntry::Separator);
            let sel_n = self.tab().active().selected_entries().len();
            let rename_label = if sel_n > 1 {
                vexel_i18n::tf("files.batch.ctx", &[("count", &sel_n.to_string())])
            } else {
                vexel_i18n::t("files.ctx.rename")
            };
            v.push(item(
                ContextAction::Rename,
                &rename_label,
                "F2",
                true,
                false,
            ));
            // Search hits and recent files live elsewhere than the shown folder.
            let in_results = entry.path.parent() != Some(self.tab().active().dir.as_path());
            if in_results {
                v.push(item(
                    ContextAction::OpenLocation,
                    &vexel_i18n::t("files.recent.open_location"),
                    "",
                    true,
                    false,
                ));
            }
            if recent::is_recent(&self.tab().active().dir) {
                v.push(item(
                    ContextAction::RemoveRecent,
                    &vexel_i18n::t("files.recent.remove"),
                    "",
                    true,
                    false,
                ));
            }
            v.push(item(
                ContextAction::CopyPath,
                &vexel_i18n::t("files.ctx.copy_path"),
                "",
                true,
                false,
            ));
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
            v.push(item(
                ContextAction::NewFile,
                &vexel_i18n::t("files.ctx.new_file"),
                "",
                true,
                false,
            ));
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
            v.push(ContextMenuEntry::Separator);
            if snapshot_ui::has_versions(&entry.path) {
                v.push(item(
                    ContextAction::PreviousVersions,
                    &vexel_i18n::t("files.snap.menu"),
                    "",
                    true,
                    false,
                ));
            }
            v.push(item(
                ContextAction::Properties,
                &vexel_i18n::t("files.props.menu"),
                "Ctrl+I",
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
            let folder_versions = snapshot_ui::has_versions(&self.tab().active().dir);
            let mut v = vec![
                item(
                    ContextAction::NewFolder,
                    &vexel_i18n::t("files.ctx.new_folder"),
                    "Ctrl+Shift+N",
                    true,
                    false,
                ),
                item(
                    ContextAction::NewFile,
                    &vexel_i18n::t("files.ctx.new_file"),
                    "",
                    true,
                    false,
                ),
                item(
                    ContextAction::RecursiveSearch,
                    &vexel_i18n::t("files.ctx.recursive_search"),
                    "Ctrl+Shift+F",
                    true,
                    false,
                ),
                item(
                    ContextAction::ContentSearch,
                    &vexel_i18n::t("files.search.ctx_content"),
                    "",
                    !recent::is_recent(&self.tab().active().dir),
                    false,
                ),
                item(
                    ContextAction::AddBookmark,
                    &vexel_i18n::t("files.bookmarks.add_current"),
                    "Ctrl+D",
                    true,
                    false,
                ),
                item(
                    ContextAction::Paste,
                    &vexel_i18n::t("files.ctx.paste"),
                    "Ctrl+V",
                    has_clip,
                    false,
                ),
                ContextMenuEntry::Separator,
                item(
                    ContextAction::ToggleViewMode,
                    &view_lbl,
                    view_sc,
                    true,
                    false,
                ),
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
                item(
                    ContextAction::CopyPath,
                    &vexel_i18n::t("files.ctx.copy_folder_path"),
                    "",
                    true,
                    false,
                ),
                item(
                    ContextAction::ToggleHidden,
                    &hidden_lbl,
                    "Ctrl+H",
                    true,
                    false,
                ),
                item(
                    ContextAction::Refresh,
                    &vexel_i18n::t("files.ctx.refresh"),
                    "Ctrl+R",
                    true,
                    false,
                ),
                ContextMenuEntry::Separator,
            ];
            if folder_versions {
                v.push(item(
                    ContextAction::PreviousVersions,
                    &vexel_i18n::t("files.snap.menu_folder"),
                    "",
                    true,
                    false,
                ));
            }
            v.push(item(
                ContextAction::Properties,
                &vexel_i18n::t("files.props.menu_folder"),
                "",
                true,
                false,
            ));
            v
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

    /// Sidebar places plus UDisks2 volumes (which replace the plain mount entries).
    /// No filesystem access: the rest comes from the places worker.
    fn compose_places(&self) -> Vec<SidebarPlace> {
        let mut places = self.places_base.clone();
        places.retain(|p| {
            !self
                .drives
                .iter()
                .any(|d| d.mount_point.as_ref() == Some(&p.path))
        });
        for (idx, d) in self.drives.iter().enumerate() {
            let mounted = d.mount_point.is_some();
            places.push(SidebarPlace {
                kind: PlaceKind::Drive {
                    idx,
                    mounted,
                    can_eject: d.can_eject,
                },
                detail: (!mounted).then(|| format_size(d.size)),
                ..SidebarPlace::new(
                    d.label.clone(),
                    if d.can_eject { "USB" } else { "DR" },
                    d.mount_point.clone().unwrap_or_default(),
                )
            });
        }
        places
    }

    fn mount_drive(&mut self, idx: usize) {
        let Some(vol) = self.drives.get(idx).cloned() else {
            return;
        };
        if let Some(mp) = vol.mount_point {
            self.navigate_active(mp);
            return;
        }
        self.open_after_mount = Some(vol.block.clone());
        self.set_status(vexel_i18n::tf(
            "files.drives.mounting",
            &[("name", &vol.label)],
        ));
        drives::mount(vol, self.drive_tx.clone());
    }

    fn eject_drive(&mut self, idx: usize) {
        let Some(vol) = self.drives.get(idx).cloned() else {
            return;
        };
        // Leave the volume first so nothing of ours keeps it busy.
        let mounts: Vec<PathBuf> = self
            .drives
            .iter()
            .filter(|d| d.drive == vol.drive || d.block == vol.block)
            .filter_map(|d| d.mount_point.clone())
            .collect();
        let home = home_dir();
        let show = self.show_hidden;
        for tab in &mut self.tabs {
            for pane in &mut tab.panes {
                for m in &mounts {
                    pane.leave_mount(m, &home, show);
                }
            }
        }
        self.dirty = true;
        self.set_status(vexel_i18n::tf(
            "files.drives.ejecting",
            &[("name", &vol.label)],
        ));
        let all = self.drives.clone();
        drives::unmount(vol.clone(), vol.can_eject, all, self.drive_tx.clone());
    }

    fn drain_drive_events(&mut self) {
        while let Ok(ev) = self.drive_rx.try_recv() {
            match ev {
                drives::DriveEvent::List(list) => {
                    if let Some(block) = self.open_after_mount.clone() {
                        if let Some(mp) = list
                            .iter()
                            .find(|v| v.block == block)
                            .and_then(|v| v.mount_point.clone())
                        {
                            self.open_after_mount = None;
                            self.navigate_active(mp);
                        }
                    }
                    self.drives = list;
                    self.places = self.compose_places();
                    self.dirty = true;
                }
                drives::DriveEvent::Mounted { label, path } => {
                    if self.open_after_mount.take().is_some() {
                        self.navigate_active(path);
                    }
                    self.set_status(vexel_i18n::tf("files.drives.mounted", &[("name", &label)]));
                }
                drives::DriveEvent::Unmounted { label, ejected } => {
                    let key = if ejected {
                        "files.drives.ejected"
                    } else {
                        "files.drives.unmounted"
                    };
                    self.set_status(vexel_i18n::tf(key, &[("name", &label)]));
                }
                drives::DriveEvent::Failed(e) => {
                    self.open_after_mount = None;
                    self.set_status(vexel_i18n::tf("files.status.error", &[("error", &e)]));
                }
            }
        }
    }

    fn in_trash(&self) -> bool {
        trash::is_trash_files_dir(&self.tab().active().dir)
    }

    fn pane_banner(&self, idx: usize) -> Option<PaneBanner> {
        let pane = self.tab().panes.get(idx)?;
        if trash::is_trash_files_dir(&pane.dir) {
            let n = pane.scanned.len();
            let text = if n == 0 {
                vexel_i18n::t("files.trash.banner_empty")
            } else if n == 1 {
                vexel_i18n::t("files.trash.banner_one")
            } else {
                vexel_i18n::tf("files.trash.banner", &[("count", &n.to_string())])
            };
            let mut buttons = Vec::new();
            if n > 0 {
                buttons.push((BANNER_RESTORE, vexel_i18n::t("files.trash.restore"), false));
                buttons.push((BANNER_EMPTY_TRASH, vexel_i18n::t("files.trash.empty"), true));
            }
            return Some(PaneBanner { text, buttons });
        }
        self.snapshot_banner(&pane.dir)
    }

    fn banner_action(&mut self, pane_idx: usize, id: u32) {
        let tab = self.tab_mut();
        if pane_idx == 0 || tab.dual_pane {
            tab.active_pane = pane_idx;
        }
        match id {
            BANNER_RESTORE => self.restore_selected(),
            BANNER_EMPTY_TRASH => self.request_empty_trash(),
            snapshot_ui::BANNER_SNAP_RESTORE => self.restore_selected_from_snapshot(),
            snapshot_ui::BANNER_SNAP_ORIGINAL => self.goto_snapshot_original(),
            _ => {}
        }
    }

    fn open_sidebar_menu(&mut self, path: PathBuf, x: f64, y: f64) {
        let Some(place) = self.places.iter().find(|p| p.path == path).cloned() else {
            return;
        };
        let item = |action, label: String, enabled, danger| ContextMenuEntry::Item {
            action,
            label,
            shortcut: "",
            enabled,
            danger,
        };
        let mut entries = vec![item(
            ContextAction::OpenInNewTab,
            vexel_i18n::t("files.ctx.open_new_tab"),
            true,
            false,
        )];
        if let PlaceKind::Bookmark { .. } = place.kind {
            entries.push(ContextMenuEntry::Separator);
            entries.push(item(
                ContextAction::RenameBookmark,
                vexel_i18n::t("files.bookmarks.rename"),
                true,
                false,
            ));
            entries.push(item(
                ContextAction::RemoveBookmark,
                vexel_i18n::t("files.bookmarks.remove"),
                true,
                true,
            ));
        } else if recent::is_recent(&place.path) {
            entries.push(ContextMenuEntry::Separator);
            entries.push(item(
                ContextAction::ClearRecent,
                vexel_i18n::t("files.recent.clear"),
                true,
                true,
            ));
        } else if matches!(place.kind, PlaceKind::Standard) && place.path.is_dir() {
            entries.push(item(
                ContextAction::AddBookmark,
                vexel_i18n::t("files.bookmarks.add"),
                true,
                false,
            ));
        }
        if place.kind == PlaceKind::Trash {
            entries.push(ContextMenuEntry::Separator);
            entries.push(item(
                ContextAction::EmptyTrash,
                vexel_i18n::t("files.trash.empty"),
                place.detail.is_some(),
                true,
            ));
        }
        self.context_target = Some(place.path);
        self.context_menu = Some(ContextMenuState {
            anchor_x: x,
            anchor_y: y,
            entries,
            selected: None,
        });
        self.dirty = true;
    }

    fn bookmark_dir(&mut self, dir: PathBuf) {
        let name = app_dialogs::file_name(&dir);
        match bookmarks::add(&dir) {
            Ok(true) => {
                self.set_status(vexel_i18n::tf("files.bookmarks.added", &[("name", &name)]))
            }
            Ok(false) => {
                self.set_status(vexel_i18n::tf("files.bookmarks.exists", &[("name", &name)]))
            }
            Err(e) => self.set_status(vexel_i18n::tf(
                "files.status.error",
                &[("error", &e.to_string())],
            )),
        }
        self.refresh_mounts();
    }

    pub(crate) fn prompted(&mut self, action: app_dialogs::PromptAction, text: String) {
        match action {
            app_dialogs::PromptAction::RenameBookmark(path) => {
                if let Err(e) = bookmarks::rename(&path, &text) {
                    self.set_status(vexel_i18n::tf(
                        "files.status.error",
                        &[("error", &e.to_string())],
                    ));
                }
                self.refresh_mounts();
            }
        }
    }

    fn request_empty_trash(&mut self) {
        let n = trash::count();
        if n == 0 {
            self.set_status(vexel_i18n::t("files.trash.banner_empty"));
            return;
        }
        self.confirm_dialog(
            vexel_i18n::t("files.trash.empty_title"),
            if n == 1 {
                vexel_i18n::t("files.trash.empty_msg_one")
            } else {
                vexel_i18n::tf("files.trash.empty_msg", &[("count", &n.to_string())])
            },
            vexel_i18n::t("files.trash.empty"),
            app_dialogs::ConfirmAction::EmptyTrash,
        );
    }

    pub(crate) fn confirmed(&mut self, action: app_dialogs::ConfirmAction) {
        match action {
            app_dialogs::ConfirmAction::Overwrite(path) => self.chooser_finish(vec![path]),
            app_dialogs::ConfirmAction::ClearRecent => {
                let paths: Vec<PathBuf> = recent::load().into_iter().map(|i| i.path).collect();
                if let Err(e) = recent::remove(&paths) {
                    self.set_status(vexel_i18n::tf(
                        "files.status.error",
                        &[("error", &e.to_string())],
                    ));
                }
                self.reload_all_panes();
            }
            app_dialogs::ConfirmAction::EmptyTrash => {
                self.start_task(vexel_i18n::t("files.ops.deleting"), tasks::empty_trash);
            }
        }
    }

    fn restore_selected(&mut self) {
        let paths = self.tab().active().selected_paths_in_order();
        if self.in_trash() && !paths.is_empty() {
            self.start_task(vexel_i18n::t("files.trash.restore"), move |ctx| {
                tasks::restore(&paths, ctx)
            });
        }
    }

    fn duplicate_selected(&mut self) {
        let sources: Vec<PathBuf> = self
            .tab()
            .active()
            .selected_entries()
            .into_iter()
            .map(|e| e.path)
            .collect();
        if sources.is_empty() {
            return;
        }
        let dst_dir = self.tab().active().dir.clone();
        self.spawn_file_batch(
            sources,
            dst_dir,
            false,
            vexel_i18n::t("files.status.copied_verb"),
        );
    }

    fn copy_selected_to_clipboard(&mut self, is_cut: bool) {
        let entries = self.tab().active().selected_entries();
        if entries.is_empty() {
            return;
        }
        let paths: Vec<PathBuf> = entries.iter().map(|e| e.path.clone()).collect();
        let label = app_dialogs::items_label(&paths);
        let qh = self.qh.clone();
        self.publish_clipboard(&qh, paths.clone(), is_cut);
        if is_cut {
            self.clipboard = Some(FileClipOp::Cut(paths));
            self.set_status(vexel_i18n::tf("files.status.cut", &[("name", &label)]));
        } else {
            self.clipboard = Some(FileClipOp::Copy(paths));
            self.set_status(vexel_i18n::tf("files.status.copied", &[("name", &label)]));
        }
    }

    fn execute_context_action(&mut self, action: ContextAction) {
        let target = self.context_target.clone();
        self.close_context_menu();

        match action {
            ContextAction::Open => self.open_selected_entry(),
            ContextAction::OpenWith => {
                let paths: Vec<PathBuf> = self
                    .tab()
                    .active()
                    .selected_entries()
                    .into_iter()
                    .filter(|e| !e.is_dir)
                    .map(|e| e.path)
                    .collect();
                self.open_with_dialog(paths);
            }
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
                        self.set_status(vexel_i18n::tf(
                            "files.status.opened_in_edit",
                            &[("name", &entry.name)],
                        ));
                    } else {
                        self.set_status(vexel_i18n::t("files.status.edit_not_found"));
                    }
                }
            }
            ContextAction::Copy => self.copy_selected_to_clipboard(false),
            ContextAction::Cut => self.copy_selected_to_clipboard(true),
            ContextAction::Paste => self.paste_clipboard(),
            ContextAction::Duplicate => self.duplicate_selected(),
            ContextAction::Rename => self.rename_selected(),
            ContextAction::CopyPath => {
                let p = target.unwrap_or_else(|| self.tab().active().dir.clone());
                let path_str = p.to_string_lossy().into_owned();
                if set_wm_clipboard_text(&path_str) {
                    self.set_status(vexel_i18n::tf(
                        "files.status.path_copied",
                        &[("path", &path_str)],
                    ));
                } else {
                    self.set_status(vexel_i18n::tf(
                        "files.status.clipboard_unavailable",
                        &[("path", &path_str)],
                    ));
                }
            }
            ContextAction::ExtractArchive => self.extract_selected_archive(),
            ContextAction::ExtractRecursive => self.extract_recursive_selected(),
            ContextAction::CompressTarGz => self.compress_selected(),
            ContextAction::RecursiveSearch => {
                self.search_content = false;
                self.start_input_mode(InputMode::RecursiveSearch, "");
            }
            ContextAction::ContentSearch => {
                self.search_content = true;
                self.start_input_mode(InputMode::RecursiveSearch, "");
                self.set_status(vexel_i18n::t("files.search.content_on"));
            }
            ContextAction::OpenLocation => {
                if let Some(p) = target {
                    let name = p.file_name().map(|n| n.to_string_lossy().into_owned());
                    if let Some(dir) = p.parent() {
                        self.cancel_content_search();
                        self.search_gen = self.search_gen.wrapping_add(1);
                        self.input_mode = InputMode::None;
                        self.input.clear();
                        let select = name.map(|_| p.clone());
                        self.navigate_active_select(dir.to_path_buf(), select, false);
                    }
                }
            }
            ContextAction::RemoveRecent => {
                let paths: Vec<PathBuf> = self
                    .tab()
                    .active()
                    .selected_entries()
                    .into_iter()
                    .map(|e| e.path)
                    .collect();
                if let Err(e) = recent::remove(&paths) {
                    self.set_status(vexel_i18n::tf(
                        "files.status.error",
                        &[("error", &e.to_string())],
                    ));
                }
                self.reload_active_tab();
            }
            ContextAction::ClearRecent => self.confirm_dialog(
                vexel_i18n::t("files.recent.clear"),
                vexel_i18n::t("files.recent.clear_msg"),
                vexel_i18n::t("files.recent.clear_ok"),
                app_dialogs::ConfirmAction::ClearRecent,
            ),
            ContextAction::Trash => self.trash_selected(),
            ContextAction::PermanentDelete => self.request_permanent_delete_selected(),
            ContextAction::NewFolder => {
                self.start_input_mode(InputMode::NewFolder, "");
            }
            ContextAction::NewFile => {
                self.start_input_mode(InputMode::NewFile, "");
            }
            ContextAction::OpenTerminal => {
                let dir = target
                    .filter(|p| p.is_dir())
                    .unwrap_or_else(|| self.tab().active().dir.clone());
                open_terminal_in(&dir);
                self.set_status(vexel_i18n::tf(
                    "files.status.terminal_started",
                    &[("dir", &dir.display().to_string())],
                ));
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
                self.save_app_cfg();
                self.refilter_active_tab();
            }
            ContextAction::Restore => self.restore_selected(),
            ContextAction::SnapshotRestore => self.restore_selected_from_snapshot(),
            ContextAction::PreviousVersions => {
                let path = target.unwrap_or_else(|| self.tab().active().dir.clone());
                self.versions_dialog(path);
            }
            ContextAction::Properties => {
                let paths = match target {
                    Some(p) => {
                        let sel: Vec<PathBuf> = self
                            .tab()
                            .active()
                            .selected_entries()
                            .into_iter()
                            .map(|e| e.path)
                            .collect();
                        if sel.contains(&p) {
                            sel
                        } else {
                            vec![p]
                        }
                    }
                    None => vec![self.tab().active().dir.clone()],
                };
                self.properties_dialog(paths);
            }
            ContextAction::AddBookmark => {
                let dir = target
                    .filter(|p| p.is_dir())
                    .unwrap_or_else(|| self.tab().active().dir.clone());
                self.bookmark_dir(dir);
            }
            ContextAction::RemoveBookmark => {
                if let Some(p) = target {
                    match bookmarks::remove(&p) {
                        Ok(()) => self.set_status(vexel_i18n::tf(
                            "files.bookmarks.removed",
                            &[("name", &app_dialogs::file_name(&p))],
                        )),
                        Err(e) => self.set_status(vexel_i18n::tf(
                            "files.status.error",
                            &[("error", &e.to_string())],
                        )),
                    }
                    self.refresh_mounts();
                }
            }
            ContextAction::RenameBookmark => {
                if let Some(p) = target {
                    let current = bookmarks::load()
                        .into_iter()
                        .find(|b| b.path == p)
                        .map(|b| b.display_name())
                        .unwrap_or_default();
                    self.prompt_dialog(
                        vexel_i18n::t("files.bookmarks.rename_title"),
                        vexel_i18n::t("files.bookmarks.rename_label"),
                        &current,
                        vexel_i18n::t("files.ctx.rename"),
                        app_dialogs::PromptAction::RenameBookmark(p),
                    );
                }
            }
            ContextAction::EmptyTrash => self.request_empty_trash(),
            ContextAction::Refresh => {
                self.refresh();
                self.set_status(vexel_i18n::t("files.status.refreshed"));
            }
        }
    }

    fn trash_selected(&mut self) {
        if self.in_trash() {
            // Inside the trash, "delete" can only mean "delete for good".
            return self.request_permanent_delete_selected();
        }
        let paths = self.tab().active().selected_paths_in_order();
        if paths.is_empty() || self.refuse_in_snapshot(paths.iter()) {
            return;
        }
        // Before anything is moved: search hits and recent files can mix local files
        // with some on a share, and nothing may go half.
        if paths
            .iter()
            .any(|p| find_network_mount_for_path(p, &self.net_mounts).is_some())
        {
            self.set_status(vexel_i18n::t("files.status.remote_delete_hint"));
            return;
        }
        self.start_task(vexel_i18n::t("files.ops.trashing"), move |ctx| {
            tasks::trash(&paths, ctx)
        });
    }

    fn request_permanent_delete_selected(&mut self) {
        let paths: Vec<PathBuf> = self
            .tab()
            .active()
            .selected_entries()
            .into_iter()
            .map(|e| e.path)
            .collect();
        if self.refuse_in_snapshot(paths.iter()) {
            return;
        }
        if !paths.is_empty() {
            self.pending_delete = Some(paths);
            self.delete_focus = ModalFocus::initial(true);
            self.renderer.hovered_confirm = None;
            if !self.app_cfg.confirm_delete {
                self.execute_permanent_delete();
            } else {
                self.dirty = true;
            }
        }
    }

    fn execute_permanent_delete(&mut self) {
        let Some(paths) = self.pending_delete.take() else {
            return;
        };
        self.start_task(vexel_i18n::t("files.ops.deleting"), move |ctx| {
            tasks::delete(&paths, ctx)
        });
        self.dirty = true;
    }

    fn submit_input_mode(&mut self) {
        let text = self.input.text().trim().to_string();
        let mode = self.input_mode;
        if mode.takes_name() && text.contains('/') {
            // The field stays open to correct it.
            self.set_status(vexel_i18n::t("files.err.slash_in_name"));
            return;
        }
        let target = std::mem::take(&mut self.input_path);
        self.input_mode = InputMode::None;
        self.input.clear();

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
                        self.set_status(vexel_i18n::tf(
                            "files.status.connecting",
                            &[("uri", &text)],
                        ));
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
                } else if !self.open_path_to_file(&expanded) {
                    self.set_status(vexel_i18n::tf(
                        "files.status.path_not_found",
                        &[("path", &text)],
                    ));
                }
            }
            InputMode::NewFolder => {
                if !text.is_empty() {
                    let dst = target.join(&text);
                    match fs::create_dir(&dst) {
                        Ok(()) => {
                            self.reload_active_tab();
                            self.select_entry(&dst);
                            self.set_status(vexel_i18n::tf(
                                "files.status.folder_created",
                                &[("name", &text)],
                            ));
                        }
                        Err(e) => self.set_status(vexel_i18n::tf(
                            "files.status.folder_error",
                            &[("error", &e.to_string())],
                        )),
                    }
                }
            }
            InputMode::NewFile => {
                if !text.is_empty() {
                    let dst = target.join(&text);
                    if dst.exists() {
                        self.set_status(vexel_i18n::tf(
                            "files.status.already_exists",
                            &[("name", &text)],
                        ));
                    } else {
                        match fs::File::create(&dst) {
                            Ok(_) => {
                                self.reload_active_tab();
                                self.select_entry(&dst);
                                self.set_status(vexel_i18n::tf(
                                    "files.status.file_created",
                                    &[("name", &text)],
                                ));
                            }
                            Err(e) => self.set_status(vexel_i18n::tf(
                                "files.status.file_error",
                                &[("error", &e.to_string())],
                            )),
                        }
                    }
                }
            }
            InputMode::Rename => {
                let old = app_dialogs::file_name(&target);
                if !text.is_empty() && text != old {
                    let dst = target.with_file_name(&text);
                    // rename(2) would silently replace an existing entry of that name.
                    match fs_ops::rename_noreplace(&target, &dst) {
                        Ok(()) => {
                            let pair = [(target, dst)];
                            self.follow_renames(&pair);
                            self.reload_active_tab();
                            self.select_entry(&pair[0].1);
                            let [(from, to)] = pair;
                            self.push_undo(UndoOp::Rename { from, to });
                            self.set_status(vexel_i18n::tf(
                                "files.status.renamed",
                                &[("old", &old), ("new", &text)],
                            ));
                        }
                        Err(e) => self.set_status(vexel_i18n::tf(
                            "files.status.rename_error",
                            &[("error", &e.to_string())],
                        )),
                    }
                }
            }
            InputMode::Filter | InputMode::RecursiveSearch => {
                self.open_selected_entry();
            }
            InputMode::None => {}
        }
        self.dirty = true;
    }

    /// Stops a running content or name search (both run on background threads).
    fn cancel_content_search(&mut self) {
        if let Some(c) = self.content_cancel.take() {
            c.store(true, AtomicOrdering::Relaxed);
        }
        if let Some(c) = self.name_search_cancel.take() {
            c.store(true, AtomicOrdering::Relaxed);
            // A cancelled name search sends no SearchDone.
            self.search_in_flight = false;
        }
        self.content_due = None;
    }

    /// Redraws when a pane's `git status` has come in.
    fn poll_git(&mut self) {
        let ready = self
            .tabs
            .iter()
            .flat_map(|t| t.panes.iter())
            .filter_map(|p| p.git.as_ref())
            // Not `any`: every finished job must be marked as announced.
            .filter(|g| g.take_ready())
            .count()
            > 0;
        if ready {
            self.dirty = true;
        }
    }

    /// Starts the content search once typing has paused (called from the main loop).
    fn poll_content_search(&mut self) {
        if !self.content_due.is_some_and(|t| Instant::now() >= t) {
            return;
        }
        self.content_due = None;
        let q = self.input.text().trim().to_string();
        if q.is_empty() || self.input_mode != InputMode::RecursiveSearch {
            self.search_in_flight = false;
            return;
        }
        let gen = self.search_gen;
        let root = self.tab().active().dir.clone();
        let show = self.show_hidden;
        let cancel = Arc::new(AtomicBool::new(false));
        self.content_cancel = Some(cancel.clone());
        let tx = self.fileop_tx.clone();
        let _ = std::thread::Builder::new()
            .name("vexel-content-search".into())
            .spawn(move || {
                // One more than shown, to know whether there are more.
                let mut found =
                    search::content_search(&root, &q, show, MAX_SEARCH_HITS + 1, &cancel);
                let more = found.len() > MAX_SEARCH_HITS;
                found.truncate(MAX_SEARCH_HITS);
                let entries = found
                    .into_iter()
                    .filter_map(|h| {
                        let rel = h
                            .path
                            .strip_prefix(&root)
                            .map(|p| p.to_string_lossy().into_owned())
                            .unwrap_or_else(|_| h.path.to_string_lossy().into_owned());
                        let mut e = fs_ops::entry_for_path(&h.path, rel)?;
                        e.note = Some(format!("{}: {}", h.line, h.text));
                        Some(e)
                    })
                    .collect();
                let _ = tx.send(FileOpEvent::SearchDone {
                    gen,
                    root,
                    query: q,
                    hits: SearchHits {
                        entries,
                        more,
                        skipped: false,
                    },
                });
                crate::waker::wake();
            });
    }

    fn toggle_search_content(&mut self) {
        self.search_content = !self.search_content;
        self.set_status(if self.search_content {
            vexel_i18n::t("files.search.content_on")
        } else {
            vexel_i18n::t("files.search.name_on")
        });
        self.run_recursive_search();
    }

    fn run_recursive_search(&mut self) {
        let q = self.input.text().trim().to_string();
        let show = self.show_hidden;
        self.search_gen = self.search_gen.wrapping_add(1);
        let gen = self.search_gen;
        self.cancel_content_search();
        if q.is_empty() {
            self.search_in_flight = false;
            self.tab_mut().active_mut().leave_hits(show);
        } else if self.search_content {
            self.search_in_flight = true;
            self.content_due = Some(Instant::now() + Duration::from_millis(400));
        } else {
            let root = self.tab().active().dir.clone();
            self.search_in_flight = true;
            let tx = self.fileop_tx.clone();
            let cancel = Arc::new(AtomicBool::new(false));
            self.name_search_cancel = Some(cancel.clone());
            let _ = std::thread::Builder::new()
                .name("vexel-search".into())
                .spawn(move || {
                    let hits = search_recursive(&root, &q, show, MAX_SEARCH_HITS, &cancel);
                    if cancel.load(AtomicOrdering::Relaxed) {
                        return;
                    }
                    let _ = tx.send(FileOpEvent::SearchDone {
                        gen,
                        root,
                        query: q,
                        hits,
                    });
                    crate::waker::wake();
                });
        }
    }

    /// Extracts the selected archives, each next to itself (the pane may show recent
    /// files or search hits from other folders).
    fn extract_selected_archive(&mut self) {
        let sources: Vec<PathBuf> = self
            .tab()
            .active()
            .selected_entries()
            .into_iter()
            .filter(|e| !e.is_dir && is_archive_path(&e.path))
            .map(|e| e.path)
            .collect();
        if sources.is_empty() {
            self.set_status(vexel_i18n::t("files.status.no_archive_selected"));
            return;
        }
        self.start_unpack(sources, false, false);
    }

    /// Opens the recursive-extract dialog for the selected archives and folders.
    fn extract_recursive_selected(&mut self) {
        let sources: Vec<PathBuf> = self
            .tab()
            .active()
            .selected_entries()
            .into_iter()
            .map(|e| e.path)
            .filter(|p| unpack::can_start(p))
            .collect();
        if sources.is_empty() {
            self.set_status(vexel_i18n::t("files.status.no_archive_selected"));
            return;
        }
        self.unpack_dialog(sources);
    }

    /// `nested`: also the archives inside the archives; `delete`: archives go afterwards.
    pub(crate) fn start_unpack(&mut self, sources: Vec<PathBuf>, delete: bool, nested: bool) {
        let dirs: Vec<PathBuf> = sources
            .iter()
            .filter_map(|p| p.parent().map(Path::to_path_buf))
            .collect();
        self.start_task(vexel_i18n::t("files.unpack.verb"), move |ctx| {
            let (mut res, sum) = unpack::run(&sources, delete, nested, ctx);
            // The chosen archives' folders change too (deleted archives).
            for d in dirs {
                if !res.dirs.contains(&d) {
                    res.dirs.push(d);
                }
            }
            if !res.cancelled {
                let mut line = if delete {
                    format!(
                        "{}, {}",
                        vexel_i18n::tn("files.unpack.done", sum.extracted),
                        vexel_i18n::tn("files.unpack.deleted", sum.deleted)
                    )
                } else if let Some(out) = res.first.as_ref().filter(|_| sum.extracted == 1) {
                    vexel_i18n::tf(
                        "files.status.extracted_to",
                        &[("name", &app_dialogs::file_name(out))],
                    )
                } else {
                    vexel_i18n::tn("files.unpack.done", sum.extracted)
                };
                if sum.extracted == 0 && !res.errors.is_empty() {
                    return res; // the error is the status line
                }
                if let Some(err) = res.errors.first() {
                    line.push_str(" · ");
                    line.push_str(&vexel_i18n::tnf(
                        "files.unpack.failed",
                        res.errors.len(),
                        &[("error", err)],
                    ));
                }
                res.summary = Some(line);
            }
            res
        });
    }

    fn compress_selected(&mut self) {
        let sources: Vec<PathBuf> = self
            .tab()
            .active()
            .selected_entries()
            .into_iter()
            .map(|e| e.path)
            .collect();
        if !sources.is_empty() {
            self.compress_dialog(sources);
        }
    }

    pub(crate) fn start_compress(
        &mut self,
        sources: Vec<PathBuf>,
        name: String,
        format: archive::Format,
    ) {
        let Some(dest_dir) = sources
            .first()
            .and_then(|p| p.parent())
            .map(Path::to_path_buf)
        else {
            return;
        };
        // Never inside one of the sources (hits from different folders of a search
        // can be selected together): the archive would include itself.
        let mut dest_dir = dest_dir;
        while let Some(parent) = sources
            .iter()
            .find(|s| s.is_dir() && !s.is_symlink() && dest_dir.starts_with(s))
            .and_then(|s| s.parent())
        {
            dest_dir = parent.to_path_buf();
        }
        let out = match archive::reserve(&dest_dir, &format!("{name}.{}", format.ext())) {
            Ok(out) => out,
            Err(e) => {
                self.set_status(e.to_string());
                return;
            }
        };
        self.start_task(vexel_i18n::t("files.compress.verb"), move |ctx| {
            let cancel = ctx.cancel_flag();
            let (bytes, items) = sources.iter().fold((0, 0), |(b, i), s| {
                let (b2, i2) = fileops::measure(s, &cancel);
                (b + b2, i + i2)
            });
            ctx.progress.total_bytes = bytes;
            ctx.progress.total_items = items;
            ctx.report(true);
            let mut res = fileops::JobResult::default();
            match archive::create(&sources, &out, format, ctx) {
                Ok(()) => {
                    res.count = 1;
                    res.first = Some(out);
                }
                Err(_) if ctx.cancelled() => res.cancelled = true,
                Err(e) => res.errors.push(e),
            }
            res.dirs.push(dest_dir);
            res
        });
    }

    /// Re-reads every pane of every tab (after changes in several folders).
    fn reload_all_panes(&mut self) {
        let show = self.show_hidden;
        for tab in &mut self.tabs {
            for pane in &mut tab.panes {
                pane.reload_keep_selection(show);
            }
        }
        self.refresh_mounts();
        self.refresh_free_space();
        self.dirty = true;
    }

    /// Re-reads the panes that show one of `dirs`, which a job has changed, or a list
    /// of files from anywhere.
    fn reload_after_job(&mut self, dirs: &[PathBuf]) {
        let show = self.show_hidden;
        // The trash place also shows the trashes of other drives.
        let trash = dirs
            .iter()
            .any(|d| trash::is_trash_files_dir(d))
            .then(|| trash::home_trash().files);
        for pane in self.tabs.iter_mut().flat_map(|t| &mut t.panes) {
            if pane.hits
                || dirs.contains(&pane.dir)
                || Some(&pane.dir) == trash.as_ref()
                || recent::is_recent(&pane.dir)
            {
                pane.reload_keep_selection(show);
            }
        }
        self.refresh_mounts();
        self.refresh_free_space();
        self.dirty = true;
    }

    /// Folder a drop at `(x, y)` goes to: a folder row, the sidebar / breadcrumbs, or the
    /// pane's own folder. For drags out of a pane (`src_pane`), dropping on empty space
    /// of the same pane does nothing.
    fn drop_target_dir(&self, x: f64, y: f64, src_pane: Option<usize>) -> Option<PathBuf> {
        self.drop_target_inner(x, y, src_pane)
            .filter(|p| !recent::is_recent(p))
    }

    fn drop_target_inner(&self, x: f64, y: f64, src_pane: Option<usize>) -> Option<PathBuf> {
        match self.renderer.hit_test(x, y) {
            Some(UiHit::Sidebar(p)) | Some(UiHit::Breadcrumb(p)) => Some(p),
            Some(UiHit::PaneRow(dp, dr)) => self
                .tab()
                .panes
                .get(dp)
                .and_then(|p| p.entries.get(dr))
                .filter(|e| e.is_dir)
                .map(|e| e.path.clone())
                .or_else(|| (src_pane != Some(dp)).then(|| self.tab().panes[dp].dir.clone())),
            Some(UiHit::PaneArea(dp)) if src_pane != Some(dp) => {
                Some(self.tab().panes[dp].dir.clone())
            }
            _ => self
                .renderer
                .pane_under(x, y)
                .filter(|dp| src_pane != Some(*dp))
                .map(|dp| self.tab().panes[dp].dir.clone()),
        }
    }

    fn complete_drag_drop(
        &mut self,
        _src_pane: usize,
        src_paths: Vec<PathBuf>,
        dst_dir: PathBuf,
        is_copy: bool,
    ) {
        let verb = if is_copy {
            vexel_i18n::t("files.status.copied_verb")
        } else {
            vexel_i18n::t("files.status.moved")
        };
        self.spawn_file_batch(src_paths, dst_dir, !is_copy, verb);
    }

    fn apply_navigation_key(&mut self, sym: Keysym, extend_selection: bool) -> bool {
        let (vis, cols) = self.active_pane_dims();
        let is_icons = self.tab().active().view_mode == ViewMode::Icons;
        let p = self.tab_mut().active_mut();
        let len = p.entries.len();
        if len == 0 {
            return false;
        }
        let prev = p.selected;
        let mut next = prev;
        match sym {
            Keysym::Left if is_icons => {
                next = prev.saturating_sub(1);
            }
            Keysym::Right if is_icons => {
                if prev + 1 < len {
                    next = prev + 1;
                }
            }
            Keysym::Up => {
                next = prev.saturating_sub(cols);
            }
            Keysym::Down => {
                next = (prev + cols).min(len - 1);
            }
            Keysym::Page_Up => {
                next = prev.saturating_sub((vis * cols).max(4));
            }
            Keysym::Page_Down => {
                next = (prev + (vis * cols).max(4)).min(len - 1);
            }
            Keysym::Home => {
                next = 0;
            }
            Keysym::End => {
                next = len - 1;
            }
            _ => return false,
        }
        if next != prev || p.selected_set.is_empty() {
            if extend_selection {
                p.select_range_to(next);
            } else {
                p.select_single(next);
            }
            p.ensure_selected_visible(vis, cols);
            self.dirty = true;
            true
        } else {
            false
        }
    }

    fn try_type_ahead(&mut self, utf8: &str) -> bool {
        let clean: String = utf8.chars().filter(|c| !c.is_control()).collect();
        if clean.is_empty() {
            return false;
        }
        let now = Instant::now();
        if now.duration_since(self.type_ahead.1) > Duration::from_millis(1100) {
            self.type_ahead.0.clear();
        }
        self.type_ahead.0.push_str(&clean);
        self.type_ahead.1 = now;
        let query = names::fold(&self.type_ahead.0);
        if query.is_empty() {
            return false;
        }

        let (vis, cols) = self.active_pane_dims();
        let p = self.tab_mut().active_mut();
        if let Some(idx) = p
            .entries
            .iter()
            .position(|e| names::fold(&e.name).starts_with(&query))
        {
            p.select_single(idx);
            p.ensure_selected_visible(vis, cols);
            self.dirty = true;
            return true;
        }
        false
    }

    fn update_title(&mut self) {
        let dir_name = self.tab().active().tab_title();
        let title = match &self.chooser {
            Some(o) => o.title.clone().unwrap_or_else(|| {
                vexel_i18n::t(if o.save {
                    "files.choose.title_save"
                } else if o.directory {
                    "files.choose.title_dir"
                } else {
                    "files.choose.title_open"
                })
            }),
            None => format!("VEXEL Files — {dir_name}"),
        };
        if title != self.last_title {
            self.last_title = title.clone();
            self.window.set_title(title);
        }
    }

    fn sync_theme_from_wm(&mut self) {
        if let Some(theme) = fetch_theme_from_wm() {
            if theme.meta.id != self.theme.meta.id
                || theme.typography.ui_font != self.theme.typography.ui_font
                || theme.typography.mono_font != self.theme.typography.mono_font
            {
                self.theme = theme;
                self.dirty = true;
            }
        }
        if let Some(locale_info) = query_wm_locale() {
            if locale_info.active != vexel_i18n::current_locale() {
                vexel_i18n::set_locale(&locale_info.active);
                // Labels are translated by the worker; until it answers the old
                // ones stay.
                self.refresh_mounts();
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

    /// `poll()` timeout from the next real deadline; -1 (block) when nothing is due.
    /// Wayland events, worker results ([`waker`]), theme changes and directory
    /// changes wake the loop through their fds. `busy_frame` is when the next
    /// progress / spinner frame is due while background work runs.
    fn poll_timeout_ms(&self, busy_frame: Option<Instant>) -> i32 {
        let now = Instant::now();
        let mut next: Option<Instant> = busy_frame;
        let mut consider = |t: Option<Instant>| {
            if let Some(t) = t {
                next = Some(next.map_or(t, |n| n.min(t)));
            }
        };
        if self.dirty {
            consider(Some(match self.frame_pending_since {
                // Frame-callback fallback in `can_draw_now`.
                Some(since) => since + Duration::from_millis(34),
                // Drawing was not possible (not configured yet, no buffer): retry soon;
                // before the first configure the event itself wakes us.
                None if self.configured => now + Duration::from_millis(16),
                None => now + Duration::from_secs(3600),
            }));
        }
        consider(self.status_msg_until);
        consider(self.content_due);
        consider(self.dir_watch.next_deadline());
        consider(self.tab().active().loading_hint_due());
        let mut ms = match next {
            // Round up so the loop does not wake a millisecond early and spin.
            Some(t) => t
                .saturating_duration_since(now)
                .as_micros()
                .div_ceil(1000)
                .min(i32::MAX as u128) as i32,
            None => -1,
        };
        let mut cap = |c: i32| {
            if ms < 0 || c < ms {
                ms = c;
            }
        };
        let repeat = self.key_repeater.poll_timeout_ms(i32::MAX);
        if repeat < i32::MAX {
            cap(repeat);
        }
        if let Some(c) = self.appearance.max_sleep_ms() {
            cap(c);
        }
        if self.thumbs.has_in_flight() {
            // Results wake us via `waker`; this only bounds the delay should a wake-up
            // ever be missed (or no eventfd exist).
            cap(if waker::fd().is_some() { 500 } else { 60 });
        }
        if waker::fd().is_none() {
            // No eventfd: background results are only seen by polling.
            cap(250);
        }
        ms
    }

    fn draw(&mut self, qh: &QueueHandle<Self>) {
        if !self.configured || self.width == 0 || self.height == 0 {
            return;
        }
        let (phys_w, phys_h) = self.scale.buffer_size(self.width, self.height);
        let factor = self.scale.factor() as f32;
        let stride = phys_w as i32 * 4;

        let loading_msg = self.loading_hint().map(|dir| {
            let name = dir
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_else(|| dir.to_string_lossy().into_owned());
            vexel_i18n::tf("files.status.loading_dir", &[("name", &name)])
        });
        let is_busy = self.is_busy();
        let busy_elapsed = if is_busy {
            Some(self.busy_since.elapsed().as_secs_f32())
        } else {
            None
        };

        self.update_preview_panel();
        let chooser_bar = self.chooser_bar();
        let chooser_save = self.chooser.as_ref().is_some_and(|o| o.save);
        self.renderer.search_content = self.search_content;
        let job_status = self.job_status();
        let banners = [self.pane_banner(0), self.pane_banner(1)];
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
        let proto0 =
            find_network_mount_for_path(&tab.panes[0].dir, &self.net_mounts).map(|m| m.protocol);
        let proto1 =
            find_network_mount_for_path(&tab.panes[1].dir, &self.net_mounts).map(|m| m.protocol);
        let panes = [
            PaneView {
                dir: &tab.panes[0].dir,
                entries: &tab.panes[0].entries,
                selected: tab.panes[0].selected,
                selected_set: &tab.panes[0].selected_set,
                scroll: tab.panes[0].scroll,
                sort_col: tab.panes[0].sort_col,
                sort_asc: tab.panes[0].sort_asc,
                filter: &tab.panes[0].filter,
                error: tab.panes[0].error.as_deref(),
                view_mode: tab.panes[0].view_mode,
                network_proto: proto0,
                banner: banners[0].as_ref(),
                git: tab.panes[0].git.as_ref().and_then(|g| g.view()),
            },
            PaneView {
                dir: &tab.panes[1].dir,
                entries: &tab.panes[1].entries,
                selected: tab.panes[1].selected,
                selected_set: &tab.panes[1].selected_set,
                scroll: tab.panes[1].scroll,
                sort_col: tab.panes[1].sort_col,
                sort_asc: tab.panes[1].sort_asc,
                filter: &tab.panes[1].filter,
                error: tab.panes[1].error.as_deref(),
                view_mode: tab.panes[1].view_mode,
                network_proto: proto1,
                banner: banners[1].as_ref(),
                git: tab.panes[1].git.as_ref().and_then(|g| g.view()),
            },
        ];

        let clip_desc = self.clipboard.as_ref().map(|op| match op {
            FileClipOp::Copy(paths) => {
                let lbl = app_dialogs::items_label(paths);
                vexel_i18n::tf("files.status.copied", &[("name", &lbl)])
            }
            FileClipOp::Cut(paths) => {
                let lbl = app_dialogs::items_label(paths);
                vexel_i18n::tf("files.status.clip_cut_short", &[("name", &lbl)])
            }
        });

        // Back / Forward also cancel a navigation that is still loading.
        let loading = tab
            .active()
            .loading
            .as_ref()
            .is_some_and(|l| l.kind != LoadKind::Refresh);
        let can_back = loading || !tab.active().history_back.is_empty();
        let can_fwd = loading || !tab.active().history_fwd.is_empty();

        let drag_label_owned: Option<(String, usize)> =
            self.drag_source.as_ref().and_then(|(_, paths, press_pos)| {
                let dist = (self.last_pointer_pos.0 - press_pos.0)
                    .hypot(self.last_pointer_pos.1 - press_pos.1);
                if dist >= 10.0 && !paths.is_empty() {
                    let first = paths[0]
                        .file_name()
                        .map(|n| n.to_string_lossy().into_owned())
                        .unwrap_or_default();
                    Some((first, paths.len()))
                } else {
                    None
                }
            });
        let drag_visual = drag_label_owned
            .as_ref()
            .map(|(lbl, count)| DragVisual {
                label: lbl.as_str(),
                count: *count,
                x: self.last_pointer_pos.0,
                y: self.last_pointer_pos.1,
                is_copy: self.modifiers.ctrl,
            })
            .or_else(|| {
                // Drags from other apps: highlight drop targets, no ghost pill.
                self.dnd_in
                    .as_ref()
                    .filter(|d| d.accepts && !d.own)
                    .map(|_| DragVisual {
                        label: "",
                        count: 0,
                        x: self.last_pointer_pos.0,
                        y: self.last_pointer_pos.1,
                        is_copy: !self.modifiers.shift,
                    })
            });

        let confirm_strings: Option<(String, String, String, String)> =
            self.pending_delete.as_ref().map(|paths| {
                let title = vexel_i18n::t("ux.confirm_delete_title");
                let msg = if paths.len() == 1 {
                    let name = paths[0]
                        .file_name()
                        .map(|n| n.to_string_lossy().into_owned())
                        .unwrap_or_default();
                    vexel_i18n::tf("ux.confirm_delete_msg", &[("name", &name)])
                } else {
                    vexel_i18n::tf(
                        "ux.confirm_delete_multi_msg",
                        &[("count", &paths.len().to_string())],
                    )
                };
                (
                    title,
                    msg,
                    vexel_i18n::t("ux.btn_delete"),
                    vexel_i18n::t("ux.btn_cancel"),
                )
            });
        let confirm_view = confirm_strings
            .as_ref()
            .map(|(t, m, ok, ca)| ConfirmModalView {
                title: t.as_str(),
                message: m.as_str(),
                confirm_label: ok.as_str(),
                cancel_label: ca.as_str(),
                focus: self.delete_focus,
            });

        let modal_rows = if self.settings_modal.open {
            Self::build_settings_rows(&self.app_cfg)
        } else {
            Vec::new()
        };

        if let Some(ref mut canvas) = self.canvas {
            let chooser_view = chooser_bar.map(|mut v| {
                if chooser_save {
                    v.name = Some(&mut self.chooser_name);
                }
                v
            });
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
                &mut self.input,
                loading_msg.as_deref().unwrap_or(&self.status_msg),
                &self.free_space_str,
                clip_desc.as_deref(),
                self.context_menu.as_ref(),
                self.net_dialog.as_ref(),
                drag_visual,
                confirm_view,
                self.dragging_scrollbar.map(|(p, _)| p),
                busy_elapsed,
                job_status.as_ref().map(|(l, f)| (l.as_str(), *f)),
                factor,
                chooser_view,
            );
            if let Some(state) = self.dialog.as_mut() {
                state.kind.fit_list(phys_h as f32, ui_layout_scale(factor));
                let view = state.kind.view();
                self.dialog_layout = dialogs::render_dialog(
                    canvas,
                    &mut self.text_engine,
                    &self.theme,
                    ui_layout_scale(factor),
                    &view,
                    &mut state.inputs,
                    self.dialog_hover,
                );
            } else {
                self.dialog_layout = Default::default();
            }
            if self.settings_modal.open {
                let title = vexel_i18n::t("ux.files_set_title");
                let subtitle = app_config_display_path("files");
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
        self.scale.apply(surface, self.width, self.height);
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
        self.request_exit();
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
        if self.data_device.is_none() {
            if let Some(mgr) = self.data_device_manager.as_ref() {
                self.data_device = Some(mgr.get_data_device(qh, &seat));
            }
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
        self.modifiers = Modifiers::default();
        self.key_repeater.clear();
    }

    fn press_key(
        &mut self,
        _: &Connection,
        qh: &QueueHandle<Self>,
        _: &wl_keyboard::WlKeyboard,
        serial: u32,
        event: KeyEvent,
    ) {
        self.last_key_serial = serial;
        let ctrl = self.modifiers.ctrl;
        let shift = self.modifiers.shift;
        let alt = self.modifiers.alt;

        // 0. Generic dialogs (conflicts, properties, ...) take every key.
        if self.dialog.is_some() {
            self.dialog_key(event.keysym, event.utf8.as_deref());
            if self.dialog.is_some()
                && !matches!(
                    event.keysym,
                    Keysym::Escape | Keysym::Return | Keysym::KP_Enter | Keysym::Tab
                )
            {
                self.key_repeater
                    .on_press((event.raw_code, event.keysym, event.utf8));
            }
            if self.dirty {
                self.draw(qh);
            }
            return;
        }

        // 0a. Permanent Delete Confirmation Modal
        if self.pending_delete.is_some() {
            match self.delete_focus.handle_keysym(event.keysym.raw()) {
                ModalKey::Cancel => {
                    self.pending_delete = None;
                    self.dirty = true;
                }
                ModalKey::Confirm => self.execute_permanent_delete(),
                ModalKey::Moved => self.dirty = true,
                ModalKey::Ignored => {}
            }
            if self.dirty {
                self.draw(qh);
            }
            return;
        }

        // 0b. App Settings Modal (`Ctrl+,` toggles, `Esc` closes)
        if ctrl && !alt && !shift && event.keysym == Keysym::comma && self.net_dialog.is_none() {
            self.close_context_menu();
            self.settings_modal.toggle();
            self.dirty = true;
            self.draw(qh);
            return;
        }
        if self.settings_modal.open {
            if event.keysym == Keysym::Escape {
                self.settings_modal.close();
                self.dirty = true;
                self.draw(qh);
            }
            return;
        }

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
                let s = self.renderer.render_scale as f64;
                (
                    (r.x as f64 + r.w as f64 * 0.35) / s,
                    (r.y as f64 + 80.0) / s,
                )
            } else {
                (260.0, 140.0)
            };
            self.open_context_menu(p_idx, row_idx, ax, ay);
            self.draw(qh);
            return;
        }

        // 2b. File picker: Esc cancels, the name field takes the keys while focused.
        if self.chooser.is_some() && self.input_mode == InputMode::None {
            if self.chooser_key(event.keysym, event.utf8.as_deref()) {
                self.key_repeater
                    .on_press((event.raw_code, event.keysym, event.utf8.clone()));
            }
            if self.exit || self.dirty {
                self.draw(qh);
            }
            if self.chooser_name_focus
                || matches!(event.keysym, Keysym::Escape | Keysym::Tab)
                || self.exit
            {
                return;
            }
        }

        // 3. Inline Input Modes (Path / Filter / Rename / NewFolder / NewFile)
        if self.input_mode != InputMode::None {
            if matches!(
                self.input_mode,
                InputMode::Filter | InputMode::RecursiveSearch
            ) && matches!(
                event.keysym,
                Keysym::Up | Keysym::Down | Keysym::Page_Up | Keysym::Page_Down
            ) {
                if self.apply_navigation_key(event.keysym, false) {
                    self.key_repeater
                        .on_press((event.raw_code, event.keysym, None));
                    self.draw(qh);
                }
                return;
            }
            match event.keysym {
                Keysym::Escape => {
                    if matches!(
                        self.input_mode,
                        InputMode::Filter | InputMode::RecursiveSearch
                    ) {
                        let show = self.show_hidden;
                        self.cancel_content_search();
                        self.search_gen = self.search_gen.wrapping_add(1);
                        self.search_in_flight = false;
                        self.tab_mut().active_mut().filter.clear();
                        self.tab_mut().active_mut().leave_hits(show);
                    }
                    self.input_mode = InputMode::None;
                    self.input.clear();
                    self.key_repeater.clear();
                    self.dirty = true;
                }
                Keysym::Return | Keysym::KP_Enter => {
                    self.key_repeater.clear();
                    self.submit_input_mode();
                }
                Keysym::Tab if self.input_mode == InputMode::RecursiveSearch => {
                    self.toggle_search_content();
                    self.dirty = true;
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
            self.start_input_mode(InputMode::NewFolder, "");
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
                Keysym::a | Keysym::A => {
                    self.tab_mut().active_mut().select_all();
                    self.dirty = true;
                }
                Keysym::z | Keysym::Z => {
                    self.perform_undo();
                }
                Keysym::k | Keysym::K => {
                    self.open_network_dialog(NetworkDialogState::new(NetworkProtocol::Smb));
                }
                Keysym::d | Keysym::D => {
                    let dir = self.tab().active().dir.clone();
                    self.bookmark_dir(dir);
                }
                Keysym::i | Keysym::I => {
                    let paths: Vec<PathBuf> = self
                        .tab()
                        .active()
                        .selected_entries()
                        .into_iter()
                        .map(|e| e.path)
                        .collect();
                    self.properties_dialog(paths);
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
                    self.save_app_cfg();
                    self.refilter_active_tab();
                }
                Keysym::l | Keysym::L => {
                    let cur = self.tab().active().dir.to_string_lossy().into_owned();
                    self.start_input_mode(InputMode::PathEdit, cur);
                }
                Keysym::f | Keysym::F => {
                    if shift {
                        self.search_content = false;
                        self.start_input_mode(InputMode::RecursiveSearch, "");
                    } else {
                        let cur_f = self.tab().active().filter.clone();
                        self.start_input_mode(InputMode::Filter, cur_f);
                    }
                }
                Keysym::e | Keysym::E => {
                    if shift {
                        self.extract_recursive_selected();
                    } else {
                        self.extract_selected_archive();
                    }
                }
                Keysym::c | Keysym::C => self.copy_selected_to_clipboard(false),
                Keysym::x | Keysym::X => self.copy_selected_to_clipboard(true),
                Keysym::v | Keysym::V => self.paste_clipboard(),
                Keysym::r | Keysym::R => self.refresh(),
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
        if self.apply_navigation_key(event.keysym, shift) {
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
            Keysym::Escape => {
                self.leave_hits();
            }
            Keysym::F2 => self.rename_selected(),
            Keysym::F9 => self.toggle_preview_panel(),
            Keysym::space if !ctrl => self.quick_look(),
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
                self.set_status(vexel_i18n::tf(
                    "files.status.terminal_started",
                    &[("dir", &dir.display().to_string())],
                ));
            }
            Keysym::F5 => self.copy_or_move_to_other_pane(false),
            Keysym::F6 => self.copy_or_move_to_other_pane(true),
            Keysym::Delete => {
                if shift {
                    self.request_permanent_delete_selected();
                } else {
                    self.trash_selected();
                }
            }
            Keysym::slash => {
                let cur_f = self.tab().active().filter.clone();
                self.start_input_mode(InputMode::Filter, cur_f);
            }
            _ => {
                if let Some(txt) = event.utf8.as_deref() {
                    self.try_type_ahead(txt);
                }
            }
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
        qh: &QueueHandle<Self>,
        _: &wl_pointer::WlPointer,
        events: &[PointerEvent],
    ) {
        for event in events {
            if let PointerEventKind::Press { serial, .. } = event.kind {
                self.last_pointer_serial = serial;
            }
            match event.kind {
                PointerEventKind::Enter { .. } | PointerEventKind::Motion { .. } => {
                    self.last_pointer_pos = event.position;
                    if self.drag_out.is_none() {
                        if let Some((_, _, press)) = self.drag_source.as_ref() {
                            let dist =
                                (event.position.0 - press.0).hypot(event.position.1 - press.1);
                            if dist >= 10.0 && self.start_wayland_drag(qh) {
                                self.dirty = true;
                                continue;
                            }
                        }
                    }
                    let px_f = (event.position.0 * self.renderer.render_scale as f64) as f32;
                    let py_f = (event.position.1 * self.renderer.render_scale as f64) as f32;

                    if self.dialog.is_some() {
                        let hov = self
                            .dialog_layout
                            .hit(px_f as f64, py_f as f64)
                            .filter(|h| *h != dialogs::DlgHit::Inside);
                        if hov != self.dialog_hover {
                            self.dialog_hover = hov;
                            self.dirty = true;
                        }
                        continue;
                    }

                    if self.pending_delete.is_some() {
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

                    if let Some((p_idx, grab_off)) = self.dragging_scrollbar {
                        if let Some(sb) = self.renderer.scrollbars[p_idx] {
                            let next_scroll = sb.offset_for_pointer(py_f, grab_off);
                            if p_idx == SIDEBAR_SCROLLBAR {
                                if self.renderer.sidebar_scroll != next_scroll {
                                    self.renderer.sidebar_scroll = next_scroll;
                                    self.dirty = true;
                                }
                            } else if self.tab().panes[p_idx].scroll != next_scroll {
                                self.tab_mut().panes[p_idx].scroll = next_scroll;
                                self.dirty = true;
                            }
                        }
                        continue;
                    }

                    let next_sb = self
                        .renderer
                        .hit_test_scrollbar(event.position.0, event.position.1)
                        .map(|(p, _, _)| p);
                    if next_sb != self.renderer.hovered_scrollbar {
                        self.renderer.hovered_scrollbar = next_sb;
                        self.dirty = true;
                    }

                    let next = self.renderer.hit_test(event.position.0, event.position.1);
                    if matches!(next, Some(UiHit::ContextItem(_))) {
                        if let Some(ref mut menu) = self.context_menu {
                            if menu.selected.is_some() {
                                menu.selected = None;
                                self.dirty = true;
                            }
                        }
                    }
                    if next != self.renderer.hovered || self.drag_source.is_some() {
                        self.renderer.hovered = next;
                        self.dirty = true;
                    }
                }
                PointerEventKind::Leave { .. } => {
                    if self.renderer.hovered.is_some()
                        || self.renderer.hovered_scrollbar.is_some()
                        || self.renderer.hovered_confirm.is_some()
                    {
                        self.renderer.hovered = None;
                        self.renderer.hovered_scrollbar = None;
                        self.renderer.hovered_confirm = None;
                        self.dirty = true;
                    }
                }
                PointerEventKind::Press {
                    button: BTN_SIDE, ..
                } => {
                    if self.pending_delete.is_none()
                        && self.net_dialog.is_none()
                        && self.dialog.is_none()
                    {
                        let show = self.show_hidden;
                        self.thumbs.bump_generation();
                        self.tab_mut().active_mut().go_back(show);
                        self.refresh_free_space();
                        self.dirty = true;
                    }
                }
                PointerEventKind::Press {
                    button: BTN_EXTRA, ..
                } => {
                    if self.pending_delete.is_none()
                        && self.net_dialog.is_none()
                        && self.dialog.is_none()
                    {
                        let show = self.show_hidden;
                        self.thumbs.bump_generation();
                        self.tab_mut().active_mut().go_forward(show);
                        self.refresh_free_space();
                        self.dirty = true;
                    }
                }
                PointerEventKind::Press {
                    button: BTN_MIDDLE, ..
                } => {
                    if self.pending_delete.is_some()
                        || self.net_dialog.is_some()
                        || self.dialog.is_some()
                    {
                        continue;
                    }
                    self.close_context_menu();
                    match self.renderer.hit_test(event.position.0, event.position.1) {
                        Some(UiHit::SelectTab(i)) | Some(UiHit::CloseTab(i)) => {
                            self.close_tab(i);
                        }
                        Some(UiHit::Sidebar(p)) | Some(UiHit::Breadcrumb(p)) => {
                            self.open_dir_in_new_tab(p);
                        }
                        Some(UiHit::PaneRow(p_idx, row_idx)) => {
                            if let Some(entry) =
                                self.tab().panes[p_idx].entries.get(row_idx).cloned()
                            {
                                if entry.is_dir {
                                    self.open_dir_in_new_tab(entry.path);
                                }
                            }
                        }
                        _ => {}
                    }
                }
                PointerEventKind::Press {
                    button: BTN_RIGHT, ..
                } => {
                    if self.pending_delete.is_some()
                        || self.net_dialog.is_some()
                        || self.dialog.is_some()
                    {
                        continue;
                    }
                    self.close_context_menu();
                    let hit = self.renderer.hit_test(event.position.0, event.position.1);
                    match hit {
                        Some(UiHit::Sidebar(p)) => {
                            self.open_sidebar_menu(p, event.position.0, event.position.1);
                        }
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
                    let px_f = (event.position.0 * self.renderer.render_scale as f64) as f32;
                    let py_f = (event.position.1 * self.renderer.render_scale as f64) as f32;

                    if self.dialog.is_some() {
                        let hit = self.dialog_layout.hit(px_f as f64, py_f as f64);
                        self.dialog_click(hit);
                        continue;
                    }

                    if self.pending_delete.is_some() {
                        if let Some((ok, cancel)) = self.renderer.confirm_rects {
                            if ok.contains(px_f, py_f) {
                                self.execute_permanent_delete();
                            } else if cancel.contains(px_f, py_f) {
                                self.pending_delete = None;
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

                    // Inline TextInput clear `×` button click
                    if self.input_mode != InputMode::None {
                        if let Some(draw_res) = self.renderer.inline_input_draw {
                            if draw_res.action_rect.is_some_and(|r| r.contains(px_f, py_f)) {
                                self.input.clear();
                                if self.input_mode == InputMode::Filter {
                                    let show = self.show_hidden;
                                    let p = self.tab_mut().active_mut();
                                    p.filter.clear();
                                    p.select_single(0);
                                    p.scroll = 0;
                                    p.leave_hits(show);
                                } else if self.input_mode == InputMode::RecursiveSearch {
                                    self.run_recursive_search();
                                }
                                self.dirty = true;
                                continue;
                            }
                        }
                    }

                    // A click next to the name field ends naming.
                    if self.input_mode.takes_name()
                        && !self
                            .renderer
                            .inline_input_draw
                            .is_some_and(|d| d.box_rect.contains(px_f, py_f))
                    {
                        self.input_mode = InputMode::None;
                        self.input.clear();
                        self.key_repeater.clear();
                        self.dirty = true;
                    }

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

                    if let Some((p_idx, sb, sb_hit)) = self
                        .renderer
                        .hit_test_scrollbar(event.position.0, event.position.1)
                    {
                        if p_idx == SIDEBAR_SCROLLBAR {
                            let page = sb.visible_items as i32;
                            match sb_hit {
                                ScrollbarHit::Thumb => {
                                    self.dragging_scrollbar = Some((p_idx, py_f - sb.thumb.y));
                                }
                                ScrollbarHit::TrackAbove => {
                                    self.renderer.scroll_sidebar(-page);
                                }
                                ScrollbarHit::TrackBelow => {
                                    self.renderer.scroll_sidebar(page);
                                }
                                ScrollbarHit::None => {}
                            }
                            self.dirty = true;
                            continue;
                        }
                        let vis = self.renderer.visible_rows_per_pane[p_idx].max(1);
                        let cols = if self.tab().panes[p_idx].view_mode == ViewMode::Icons {
                            self.renderer.grid_cols_per_pane[p_idx].max(1)
                        } else {
                            1
                        };
                        let pane = &mut self.tab_mut().panes[p_idx];
                        let total_rows = pane.entries.len().div_ceil(cols);
                        let max_scroll = total_rows.saturating_sub(vis);
                        match sb_hit {
                            ScrollbarHit::Thumb => {
                                self.dragging_scrollbar = Some((p_idx, py_f - sb.thumb.y));
                                self.dirty = true;
                            }
                            ScrollbarHit::TrackAbove => {
                                pane.scroll = pane.scroll.saturating_sub(vis);
                                self.dirty = true;
                            }
                            ScrollbarHit::TrackBelow => {
                                pane.scroll = (pane.scroll + vis).min(max_scroll);
                                self.dirty = true;
                            }
                            ScrollbarHit::None => {}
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
                            self.save_app_cfg();
                            self.refilter_active_tab();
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
                            self.start_input_mode(InputMode::NewFolder, "");
                        }
                        Some(UiHit::OpenTerminal) => {
                            let dir = self.tab().active().dir.clone();
                            open_terminal_in(&dir);
                            self.set_status(vexel_i18n::tf(
                                "files.status.terminal_started",
                                &[("dir", &dir.display().to_string())],
                            ));
                        }
                        Some(UiHit::FocusPathEdit) => {
                            let cur = self.tab().active().dir.to_string_lossy().into_owned();
                            self.start_input_mode(InputMode::PathEdit, cur);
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
                                self.set_status(vexel_i18n::tf(
                                    "files.status.bookmark_removed",
                                    &[("label", &removed.label)],
                                ));
                            }
                        }
                        Some(UiHit::OpenNetworkDialog) => {
                            self.open_network_dialog(NetworkDialogState::new(NetworkProtocol::Smb));
                        }
                        Some(UiHit::CancelJobs) => self.cancel_jobs(),
                        Some(UiHit::Banner(p_idx, id)) => self.banner_action(p_idx, id),
                        Some(UiHit::TogglePreview) => self.toggle_preview_panel(),
                        Some(UiHit::ChooserAccept) => self.chooser_accept(),
                        Some(UiHit::ChooserCancel) => self.request_exit(),
                        Some(UiHit::ChooserName) => {
                            self.chooser_name_focus = true;
                            self.dirty = true;
                        }
                        Some(UiHit::ChooserFilter) => self.chooser_next_filter(),
                        Some(UiHit::ChooserChoice(i)) => {
                            if let Some(c) =
                                self.chooser.as_mut().and_then(|o| o.choices.get_mut(i))
                            {
                                c.advance();
                            }
                            self.dirty = true;
                        }
                        Some(UiHit::MountDrive(idx)) => self.mount_drive(idx),
                        Some(UiHit::EjectDrive(idx)) => self.eject_drive(idx),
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
                            pane.refilter(show);
                            self.dirty = true;
                        }
                        Some(UiHit::PaneRow(p_idx, row_idx)) => {
                            let is_dbl = !self.modifiers.ctrl
                                && !self.modifiers.shift
                                && self
                                    .last_click
                                    .map(|(t, lp, lr)| {
                                        t.elapsed() < Duration::from_millis(380)
                                            && lp == p_idx
                                            && lr == row_idx
                                    })
                                    .unwrap_or(false);
                            self.last_click = Some((Instant::now(), p_idx, row_idx));
                            self.tab_mut().active_pane = p_idx;
                            if self.modifiers.ctrl {
                                self.tab_mut().panes[p_idx].toggle_select(row_idx);
                                self.drag_source = None;
                            } else if self.modifiers.shift {
                                self.tab_mut().panes[p_idx].select_range_to(row_idx);
                                self.drag_source = None;
                            } else {
                                if !self.tab().panes[p_idx].selected_set.contains(&row_idx)
                                    || is_dbl
                                {
                                    self.tab_mut().panes[p_idx].select_single(row_idx);
                                } else {
                                    self.tab_mut().panes[p_idx].selected = row_idx;
                                }
                                if !is_dbl {
                                    let drag_paths: Vec<PathBuf> = self.tab().panes[p_idx]
                                        .selected_entries()
                                        .into_iter()
                                        .map(|e| e.path)
                                        .collect();
                                    if !drag_paths.is_empty() {
                                        self.drag_source =
                                            Some((p_idx, drag_paths, event.position));
                                    }
                                } else {
                                    self.drag_source = None;
                                }
                            }
                            self.dirty = true;
                            if self.chooser.as_ref().is_some_and(|o| o.save) {
                                self.chooser_pick_name(p_idx, row_idx);
                            }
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
                PointerEventKind::Release {
                    button: BTN_LEFT, ..
                } => {
                    if self.settings_modal.on_pointer_release() {
                        self.dirty = true;
                    }
                    if self.dragging_scrollbar.take().is_some() {
                        self.dirty = true;
                    }
                    if let Some((src_pane, src_paths, press_pos)) = self.drag_source.take() {
                        self.dirty = true;
                        let dist =
                            (event.position.0 - press_pos.0).hypot(event.position.1 - press_pos.1);
                        if dist >= 10.0 {
                            let target_dir = self.drop_target_dir(
                                event.position.0,
                                event.position.1,
                                Some(src_pane),
                            );
                            if let Some(dst_dir) = target_dir {
                                let is_copy = self.modifiers.ctrl;
                                self.complete_drag_drop(src_pane, src_paths, dst_dir, is_copy);
                            }
                        }
                    }
                }
                PointerEventKind::Axis {
                    vertical, source, ..
                } => {
                    let axis =
                        AxisInput::new(vertical.absolute, vertical.discrete, vertical.stop, source);
                    if self.dialog.is_some() {
                        let rows = self.scroll.rows(axis, dialogs::LIST_ROW_PX, 1.0);
                        if rows != 0 {
                            self.dialog_scroll(rows);
                        }
                        continue;
                    }
                    if self.net_dialog.is_some() {
                        self.scroll.reset();
                        continue;
                    }
                    if self.settings_modal.open {
                        let px = self.scroll.pixels(axis, 36.0) as f32 * self.renderer.render_scale;
                        if self.settings_modal.scroll_by(px) {
                            self.dirty = true;
                        }
                        continue;
                    }
                    if self.context_menu.is_some() {
                        self.close_context_menu();
                    }
                    let p_idx = self
                        .renderer
                        .pane_under(self.last_pointer_pos.0, self.last_pointer_pos.1)
                        .unwrap_or(self.tab().active_pane);

                    // Ctrl + wheel: zoom (and a seamless List <-> Icons switch).
                    if self.modifiers.ctrl {
                        let steps = self.scroll.steps(axis);
                        for _ in 0..steps.abs() {
                            self.adjust_zoom(p_idx, -steps.signum());
                        }
                        continue;
                    }

                    if self
                        .renderer
                        .over_scrolling_sidebar(self.last_pointer_pos.0, self.last_pointer_pos.1)
                    {
                        let row_px =
                            self.renderer.sidebar_row_px / self.renderer.render_scale.max(0.1);
                        let rows = self.scroll.rows(axis, row_px as f64, 3.0);
                        if self.renderer.scroll_sidebar(rows) {
                            self.dirty = true;
                        }
                        continue;
                    }

                    let is_icons = self.tab().panes[p_idx].view_mode == ViewMode::Icons;
                    let row_px =
                        self.renderer.row_px_per_pane[p_idx] / self.renderer.render_scale.max(0.1);
                    let per_notch = if is_icons { 1.0 } else { 3.0 };
                    let rows = self.scroll.rows(axis, row_px as f64, per_notch);
                    if rows != 0 {
                        let vis = self.renderer.visible_rows_per_pane[p_idx].max(1);
                        let cols = if is_icons {
                            self.renderer.grid_cols_per_pane[p_idx].max(1)
                        } else {
                            1
                        };
                        if self.tab_mut().panes[p_idx].scroll_by(rows, vis, cols) {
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
vexel_ui::delegate_fractional_scale!(FilesApp);

impl vexel_ui::FractionalScaleHandler for FilesApp {
    fn fractional_scale_changed(&mut self, _surface: &wl_surface::WlSurface, _factor: f64) {
        self.dirty = true;
    }
}
delegate_output!(FilesApp);
delegate_shm!(FilesApp);
delegate_seat!(FilesApp);
delegate_pointer!(FilesApp);
delegate_keyboard!(FilesApp);
delegate_xdg_shell!(FilesApp);
delegate_xdg_window!(FilesApp);
delegate_registry!(FilesApp);
delegate_data_device!(FilesApp);

impl ProvidesRegistryState for FilesApp {
    fn registry(&mut self) -> &mut RegistryState {
        &mut self.registry_state
    }
    registry_handlers![OutputState, SeatState];
}

/// Preview panel cache for the selected entry.
struct PanelCache {
    preview: preview::Preview,
    /// Type description (MIME lookup can sniff the file, so it is done once).
    desc: String,
    dims: Option<(u32, u32)>,
}

/// Pixel size of an image from its header (cheap, no decoding).
fn image_dims(path: &Path) -> Option<(u32, u32)> {
    if !fs::metadata(path).is_ok_and(|m| m.is_file()) {
        return None;
    }
    image::ImageReader::open(path)
        .ok()?
        .with_guessed_format()
        .ok()?
        .into_dimensions()
        .ok()
}

/// Selects a file name without its extension, so that typing keeps the file type.
fn select_stem(input: &mut TextInput) {
    let (stem, ext) = fs_ops::split_for_suffix(input.text());
    if ext.contains(char::is_whitespace) {
        // "Letter No. 5" has no extension.
        return input.select_all();
    }
    input.move_home(false);
    for _ in 0..stem.chars().count() {
        input.move_right(true);
    }
}

fn format_eta(d: Duration) -> String {
    let secs = d.as_secs();
    if secs >= 3600 {
        format!("{}:{:02} h", secs / 3600, (secs / 60) % 60)
    } else if secs >= 60 {
        format!("{}:{:02} min", secs / 60, secs % 60)
    } else {
        format!("{secs} s")
    }
}

pub(crate) fn keysym_to_input_key(sym: Keysym, utf8: Option<&str>) -> InputKey {
    match sym {
        Keysym::Left => InputKey::Left,
        Keysym::Right => InputKey::Right,
        Keysym::Home => InputKey::Home,
        Keysym::End => InputKey::End,
        Keysym::BackSpace => InputKey::BackSpace,
        Keysym::Delete => InputKey::Delete,
        Keysym::Return | Keysym::KP_Enter => InputKey::Return,
        Keysym::Escape => InputKey::Escape,
        Keysym::Tab | Keysym::ISO_Left_Tab => InputKey::Tab,
        _ => {
            if let Some(ch) = utf8.and_then(|s| s.chars().next()) {
                if !ch.is_control() {
                    return InputKey::Char(ch);
                }
            }
            let raw = sym.raw();
            if (0x20..=0x7e).contains(&raw) {
                InputKey::Char(raw as u8 as char)
            } else {
                InputKey::Other
            }
        }
    }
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
    Theme::from_file("themes/catppuccin-frappe.toml").unwrap_or_else(|_| {
        if let Ok(dir) = std::env::var("VEXEL_THEMES_DIR") {
            if let Ok(t) = Theme::from_file(format!("{dir}/catppuccin-frappe.toml")) {
                return t;
            }
        }
        toml::from_str(include_str!("../../../themes/catppuccin-frappe.toml"))
            .expect("embedded fallback theme")
    })
}

/// Spinner / progress frame interval while background work runs (8 fps): the copy
/// progress (sent every 80 ms) and the spinner need no more, and every frame is a
/// full-window repaint.
const BUSY_FRAME: Duration = Duration::from_millis(125);

fn main() {
    vexel_ui::mem::tune_allocator();
    tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info")),
        )
        // stdout belongs to the file picker protocol (`--choose`).
        .with_writer(std::io::stderr)
        .init();

    vexel_i18n::init();

    let cli = Cli::parse();
    let choose = cli.choose_opts();
    let start_dir = if let Some(dir) = choose.as_ref().and_then(chooser::start_dir) {
        dir
    } else if !cli.path.trim().is_empty() && PathBuf::from(&cli.path).is_dir() {
        PathBuf::from(&cli.path)
    } else {
        home_dir()
    };
    if let Some(o) = &choose {
        // Before the first listing, so it is already filtered.
        chooser::set_view(o.filters.get(o.current_filter).cloned(), o.directory);
    }

    let conn = Connection::connect_to_env().unwrap_or_else(|e| {
        error!(error = %e, "failed to connect to WAYLAND_DISPLAY");
        std::process::exit(2);
    });
    let (globals, mut event_queue) = registry_queue_init(&conn).unwrap_or_else(|e| {
        error!(error = %e, "failed to initialize Wayland registry");
        std::process::exit(2);
    });
    let qh = event_queue.handle();

    let compositor_state = CompositorState::bind(&globals, &qh).expect("wl_compositor unavailable");
    let xdg_shell = XdgShell::bind(&globals, &qh).expect("xdg_wm_base unavailable");
    let shm = Shm::bind(&globals, &qh).expect("wl_shm unavailable");

    let theme = load_initial_theme();
    // Bookmarks (whose targets may sit on a dead share) follow from the places worker.
    let mut places = discover_sidebar_places();
    places.insert(
        1.min(places.len()),
        SidebarPlace::new(
            vexel_i18n::t("files.place_recent"),
            "RC",
            recent::recent_dir(),
        ),
    );
    let net_mounts = discover_network_mounts();
    let net_bookmarks = load_bookmarks();
    let (net_tx, net_rx) = mpsc::channel::<NetworkEvent>();
    let (fileop_tx, fileop_rx) = mpsc::channel::<FileOpEvent>();
    let (job_tx, job_rx) = mpsc::channel::<fileops::JobEvent>();
    let (dnd_tx, dnd_rx) = mpsc::channel::<dnd::DndEvent>();
    let (drive_tx, drive_rx) = mpsc::channel::<drives::DriveEvent>();
    drives::spawn_watcher(drive_tx.clone());

    let init_w: u32 = 1080;
    let init_h: u32 = 660;
    let surface = compositor_state.create_surface(&qh);
    let scale = vexel_ui::FractionalScaling::bind(&globals, &qh).surface(&surface, &qh);
    let window = xdg_shell.create_window(surface, WindowDecorations::RequestServer, &qh);
    window.set_title("VEXEL Files");
    window.set_app_id("vexel-files");
    window.set_min_size(Some((540, 320)));
    // Before the first commit, so the compositor places the picker over the app.
    let parent_import = cli
        .parent_window
        .as_deref()
        .and_then(foreign::wayland_handle)
        .and_then(|h| foreign::set_parent(&globals, &qh, window.wl_surface(), h));
    window.commit();

    let pool = SlotPool::new((init_w * init_h * 4 * 4) as usize, &shm)
        .expect("failed to allocate initial wl_shm pool");

    let app_cfg = FilesAppConfig::load();
    let initial_view = FilesApp::view_mode_from_str(&app_cfg.view_mode);
    let initial_sort_col = FilesApp::sort_col_from_str(&app_cfg.sort_col);
    let initial_sort_asc = app_cfg.sort_asc;
    let initial_hidden = app_cfg.show_hidden;
    let initial_tab = TabData::new_with_sort(
        start_dir,
        initial_hidden,
        initial_view,
        initial_sort_col,
        initial_sort_asc,
    );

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
        scale,
        configured: false,
        dirty: true,
        frame_pending_since: None,
        exit: false,
        theme,
        app_cfg,
        settings_modal: SettingsModalState::new(),
        places_base: places.clone(),
        places,
        net_mounts,
        net_bookmarks,
        tabs: vec![initial_tab],
        active_tab: 0,
        show_hidden: initial_hidden,
        thumbnails_enabled: true,
        icon_scale: 1.0,
        thumbs: ThumbnailCache::spawn(320, 2),
        net_tx,
        net_rx,
        net_busy: false,
        fileop_tx,
        fileop_rx,
        job_tx,
        job_rx,
        jobs: Vec::new(),
        closing: None,
        next_job_id: 0,
        pending_conflicts: VecDeque::new(),
        dialog: None,
        dialog_layout: Default::default(),
        dialog_hover: None,
        qh: qh.clone(),
        data_device_manager: DataDeviceManagerState::bind(&globals, &qh).ok(),
        data_device: None,
        drag_out: None,
        copy_source: None,
        dnd_in: None,
        dnd_tx,
        dnd_rx,
        pending_drop_offer: None,
        last_pointer_serial: 0,
        last_key_serial: 0,
        drives: Vec::new(),
        drive_tx,
        drive_rx,
        open_after_mount: None,
        panel_preview: None,
        search_gen: 0,
        search_in_flight: false,
        chooser: None,
        chooser_name: TextInput::new(),
        chooser_name_focus: false,
        chooser_accepted: false,
        _parent_import: None,
        search_content: false,
        content_due: None,
        content_cancel: None,
        name_search_cancel: None,
        busy_since: Instant::now(),
        input_mode: InputMode::None,
        input_path: PathBuf::new(),
        input: TextInput::new(),
        clipboard: None,
        undo_stack: Vec::new(),
        pending_delete: None,
        delete_focus: ModalFocus::initial(true),
        context_menu: None,
        context_target: None,
        net_dialog: None,
        status_msg: String::new(),
        status_msg_until: None,
        free_space_str: "—".to_string(),
        last_title: "VEXEL Files".to_string(),
        appearance: vexel_ui::AppearanceWatcher::new(),
        places_watch: places_watch::PlacesWatcher::spawn(),
        dir_watch: dir_watch::DirWatcher::new(),
        rescan: scan_worker::ScanWorker::spawn(),
        text_engine: TextEngine::new(),
        renderer: FilesRenderer::new(),
        canvas: None,
        pointer: None,
        keyboard: None,
        modifiers: Modifiers::default(),
        key_repeater: KeyRepeater::desktop_default(),
        last_pointer_pos: (0.0, 0.0),
        scroll: ScrollAccumulator::default(),
        last_click: None,
        drag_source: None,
        dragging_scrollbar: None,
        type_ahead: (String::new(), Instant::now()),
    };
    app.refresh_free_space();

    if let Err(err) = event_queue.roundtrip(&mut app) {
        error!(error = %err, "initial Wayland roundtrip failed");
        std::process::exit(2);
    }

    info!("vexel-files ready (list + icon grid + async thumbnails + SMB/NFS + dual-pane)");

    let mut last_busy_redraw = Instant::now();
    let mut was_busy = false;
    if let Some(o) = choose {
        let name = o.current_name.clone().or_else(|| {
            o.current_file
                .as_ref()
                .and_then(|f| f.file_name())
                .map(|n| n.to_string_lossy().into_owned())
        });
        let save = o.save;
        app._parent_import = parent_import;
        app.chooser = Some(o);
        if save {
            app.set_chooser_name(&name.unwrap_or_default());
        }
        app.update_title();
    }

    while !app.exit {
        if let Err(err) = event_queue.dispatch_pending(&mut app) {
            error!(error = %err, "Wayland dispatch error");
            break;
        }
        if app.exit {
            break;
        }

        // Reset before draining, so a result sent meanwhile wakes the next poll.
        waker::drain();
        if app.thumbs.drain_ready() {
            app.dirty = true;
        }
        app.drain_network_events();
        app.drain_fileop_events();
        app.drain_job_events();
        app.show_next_conflict(); // one may have waited for a name to be typed
        app.drain_dnd_events();
        app.drain_drive_events();
        app.drain_places();
        app.drain_rescans();
        app.drain_loads();

        let busy = app.is_busy();
        if (busy && last_busy_redraw.elapsed() >= BUSY_FRAME) || (was_busy && !busy) {
            // One more frame when background work ends, so its final state shows.
            last_busy_redraw = Instant::now();
            app.dirty = true;
        }
        was_busy = busy;

        if let Some((_, sym, utf8)) = app.key_repeater.poll() {
            if app.dialog.is_some() {
                app.dialog_key(sym, utf8.as_deref());
            } else if app.net_dialog.is_some() {
                app.apply_net_dialog_key(sym, utf8.as_deref());
            } else if app.chooser_name_focus && app.input_mode == InputMode::None {
                app.chooser_key(sym, utf8.as_deref());
            } else if app.input_mode != InputMode::None {
                if matches!(
                    app.input_mode,
                    InputMode::Filter | InputMode::RecursiveSearch
                ) && matches!(
                    sym,
                    Keysym::Up | Keysym::Down | Keysym::Page_Up | Keysym::Page_Down
                ) {
                    app.apply_navigation_key(sym, false);
                } else {
                    app.apply_input_mode_key(sym, utf8.as_deref());
                }
            } else {
                app.apply_navigation_key(sym, app.modifiers.shift);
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

        if app.appearance.changed() {
            app.sync_theme_from_wm();
        }

        app.poll_content_search();
        app.poll_git();
        app.dir_watch.set_dirs(app.tabs.iter().flat_map(|t| {
            t.panes.iter().flat_map(|p| {
                let git_dir = p.git.as_ref().and_then(|g| g.git_dir.as_deref());
                std::iter::once(p.dir.as_path()).chain(git_dir)
            })
        }));
        for dir in app.dir_watch.take_changed() {
            let show = app.show_hidden;
            // Re-read in the background; the old listing stays until it arrives.
            let shown = app
                .tabs
                .iter()
                .any(|t| t.panes.iter().any(|p| p.dir == dir));
            let async_ok = shown && app.rescan.request(dir.clone());
            for tab in &mut app.tabs {
                for pane in tab.panes.iter_mut() {
                    if pane.dir == dir {
                        if !async_ok {
                            pane.reload_keep_selection(show);
                        }
                    } else if pane.git.as_ref().and_then(|g| g.git_dir.as_deref())
                        == Some(dir.as_path())
                    {
                        // Index or HEAD changed (git add / commit / checkout).
                        pane.git = git::GitJob::start(&pane.dir, pane.git.as_ref());
                    }
                }
            }
            if app.tab().active().dir == dir {
                app.refresh_free_space();
            }
            app.dirty = true;
        }

        if app.dirty && app.can_draw_now() {
            app.draw(&qh);
        }

        if conn.flush().is_err() || app.exit {
            break;
        }

        if let Some(guard) = event_queue.prepare_read() {
            let wl_fd = guard.connection_fd().as_raw_fd();
            let watch_fd = |fd: Option<i32>| libc::pollfd {
                fd: fd.unwrap_or(-1),
                events: libc::POLLIN,
                revents: 0,
            };
            let mut pfds = [
                watch_fd(Some(wl_fd)),
                watch_fd(waker::fd()),
                watch_fd(app.appearance.fd()),
                watch_fd(app.dir_watch.fd()),
            ];
            // Fresh `is_busy`: a job started by this turn's input needs its frames too
            // (progress events do not wake the loop).
            let poll_ms =
                app.poll_timeout_ms(app.is_busy().then_some(last_busy_redraw + BUSY_FRAME));
            let ret = unsafe { libc::poll(pfds.as_mut_ptr(), pfds.len() as libc::nfds_t, poll_ms) };
            let wl = pfds[0].revents;
            if ret > 0 {
                if (wl & (libc::POLLHUP | libc::POLLERR | libc::POLLNVAL)) != 0 {
                    drop(guard);
                    break;
                }
                if (wl & libc::POLLIN) != 0 {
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

    // Only if the compositor is gone or the user did not want to wait: let the jobs
    // remove their half-written files.
    fileops::stop_jobs(&mut app.jobs, &app.job_rx, Duration::from_secs(3));

    if app.chooser.is_some() {
        // 0 = accepted, 1 = cancelled by the user, 2 = failed (the portal reports
        // it as an error, not as a cancel): startup errors above exit with 2, and
        // leaving the loop without `exit` means the compositor went away.
        std::process::exit(if app.chooser_accepted {
            0
        } else if app.exit {
            1
        } else {
            2
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_tree(tag: &str) -> PathBuf {
        let root = std::env::temp_dir().join(format!("vexel-nav-{tag}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(root.join("a/inner")).unwrap();
        fs::create_dir_all(root.join("b")).unwrap();
        fs::write(root.join("b/file.txt"), "x").unwrap();
        root
    }

    fn names(p: &PaneState) -> Vec<String> {
        p.entries.iter().map(|e| e.name.clone()).collect()
    }

    #[test]
    fn navigation_history_and_up_selection() {
        let root = temp_tree("hist");
        let mut p =
            PaneState::new_with_sort(root.clone(), false, ViewMode::List, SortColumn::Name, true);
        assert_eq!(names(&p), ["a", "b"]);
        p.navigate(root.join("b"), false);
        assert_eq!(p.dir, root.join("b"));
        assert_eq!(names(&p), ["file.txt"]);
        assert_eq!(p.history_back, std::slice::from_ref(&root));
        // A file is no folder: no-op, as before.
        p.navigate(root.join("b/file.txt"), false);
        assert_eq!(p.dir, root.join("b"));
        assert_eq!(p.history_back.len(), 1);
        p.go_up(false);
        assert_eq!(p.dir, root);
        assert_eq!(p.entries[p.selected].name, "b");
        p.go_back(false);
        assert_eq!(p.dir, root.join("b"));
        p.go_forward(false);
        assert_eq!(p.dir, root);
        assert!(p.loading.is_none());
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn pending_load_applies_later_and_latest_wins() {
        let root = temp_tree("pending");
        let mut p =
            PaneState::new_with_sort(root.clone(), false, ViewMode::List, SortColumn::Name, true);
        // A slow folder: the pane keeps its listing while the read is pending.
        let slow = scan_worker::ListingJob::start(root.join("a"));
        p.loading = Some(PendingLoad {
            job: slow.clone(),
            kind: LoadKind::Open,
            select: Some(root.join("a/inner")),
            accept: false,
        });
        assert!(slow.wait(Duration::from_secs(10)).is_some());
        assert_eq!(p.dir, root);
        let done = p.poll_load(false).expect("finished");
        assert!(done.applied);
        assert_eq!(p.dir, root.join("a"));
        assert_eq!(p.entries[p.selected].name, "inner");
        assert_eq!(p.history_back, std::slice::from_ref(&root));

        // Superseded: a newer navigation replaces the pending one, the old
        // result is never applied.
        let stale = scan_worker::ListingJob::start(root.join("b"));
        p.loading = Some(PendingLoad {
            job: stale.clone(),
            kind: LoadKind::Open,
            select: None,
            accept: false,
        });
        p.navigate(root.clone(), false);
        assert!(stale.wait(Duration::from_secs(10)).is_some());
        assert!(p.poll_load(false).is_none());
        assert_eq!(p.dir, root);

        // Back while a folder is loading cancels it and stays.
        p.loading = Some(PendingLoad {
            job: scan_worker::ListingJob::start(root.join("b")),
            kind: LoadKind::Open,
            select: None,
            accept: false,
        });
        let back_len = p.history_back.len();
        p.go_back(false);
        assert!(p.loading.is_none());
        assert_eq!(p.dir, root);
        assert_eq!(p.history_back.len(), back_len);
        let _ = fs::remove_dir_all(&root);
    }

    fn pane_with(tag: &str, files: &[&str]) -> (PathBuf, PaneState) {
        let root = std::env::temp_dir().join(format!("vexel-sel-{tag}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();
        for f in files {
            fs::write(root.join(f), "x").unwrap();
        }
        let p =
            PaneState::new_with_sort(root.clone(), false, ViewMode::List, SortColumn::Name, true);
        (root, p)
    }

    fn selected(p: &PaneState) -> Vec<String> {
        p.selected_entries().into_iter().map(|e| e.name).collect()
    }

    #[test]
    fn every_text_is_in_the_catalogue() {
        let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
        let mut keys = 0;
        for file in fs::read_dir(src).unwrap().flatten() {
            let code = fs::read_to_string(file.path()).unwrap();
            for key in code.split('"').filter(|t| {
                t.starts_with("files.")
                    && !["files.", "files.kdl"].contains(t)
                    && t.bytes()
                        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b"._".contains(&b))
            }) {
                keys += 1;
                assert!(
                    vexel_i18n::t(key) != key || vexel_i18n::tn(key, 2) != key,
                    "{key} in {:?}",
                    file.path()
                );
            }
        }
        assert!(keys > 100, "{keys}");
    }

    #[test]
    fn renaming_keeps_the_extension() {
        let selected = |name: &str| {
            let mut input = TextInput::new();
            input.set_text(name);
            input.select_all();
            select_stem(&mut input);
            input.selected_text().map(str::to_string)
        };
        assert_eq!(selected("urlaub.jpg").as_deref(), Some("urlaub"));
        assert_eq!(selected("Übersicht 2.pdf").as_deref(), Some("Übersicht 2"));
        assert_eq!(selected("backup.tar.gz").as_deref(), Some("backup"));
        assert_eq!(selected("README").as_deref(), Some("README"));
        assert_eq!(selected(".bashrc").as_deref(), Some(".bashrc"));
        assert_eq!(selected("Brief Nr. 5").as_deref(), Some("Brief Nr. 5"));
    }

    #[test]
    fn scrolling_stops_at_both_ends() {
        let names: Vec<String> = (0..20).map(|i| format!("f{i:02}")).collect();
        let names: Vec<&str> = names.iter().map(String::as_str).collect();
        let (dir, mut p) = pane_with("scroll", &names);
        assert!(p.scroll_by(3, 8, 1));
        assert_eq!(p.scroll, 3);
        assert!(p.scroll_by(100, 8, 1));
        assert_eq!(p.scroll, 12);
        assert!(!p.scroll_by(1, 8, 1));
        assert!(p.scroll_by(-100, 8, 1));
        assert_eq!(p.scroll, 0);
        assert!(!p.scroll_by(-1, 8, 1));
        // Icons: four in a row make five rows.
        assert!(p.scroll_by(9, 2, 4));
        assert_eq!(p.scroll, 3);
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn a_deselected_file_is_not_acted_on() {
        let (root, mut p) = pane_with("toggle", &["a", "b", "c"]);
        p.select_single(0);
        p.toggle_select(1);
        assert_eq!(selected(&p), ["a", "b"]);
        p.toggle_select(1);
        assert_eq!(selected(&p), ["a"]);
        // The last one too: nothing is selected then.
        p.toggle_select(0);
        assert!(selected(&p).is_empty());
        // Reading the folder again does not select it either.
        p.reload(false);
        assert!(selected(&p).is_empty());
        // Ctrl+click from there selects just that file.
        p.toggle_select(2);
        assert_eq!(selected(&p), ["c"]);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn a_change_in_the_folder_does_not_widen_the_selection() {
        let (root, mut p) = pane_with("rescan", &["f1", "f2", "f3"]);
        p.select_all();
        p.toggle_select(1);
        fs::write(root.join("f0"), "x").unwrap();
        p.reload_keep_selection(false);
        assert_eq!(selected(&p), ["f1", "f3"]);

        // The focused file goes away: its neighbour does not take its place.
        p.select_single(0);
        p.toggle_select(3);
        p.toggle_select(1);
        assert_eq!(selected(&p), ["f0", "f1", "f3"]);
        fs::remove_file(root.join("f1")).unwrap();
        p.reload_keep_selection(false);
        assert_eq!(selected(&p), ["f0", "f3"]);
        assert!(p.selected_set.contains(&p.selected));

        // The same for the only selected file, and for nothing selected.
        p.select_single(0);
        fs::remove_file(root.join("f0")).unwrap();
        p.reload_keep_selection(false);
        assert!(selected(&p).is_empty());
        p.reload_keep_selection(false);
        assert!(selected(&p).is_empty());
        // A folder one opens starts with its first entry selected.
        fs::create_dir(root.join("sub")).unwrap();
        fs::write(root.join("sub/s"), "x").unwrap();
        p.navigate(root.join("sub"), false);
        assert_eq!(selected(&p), ["s"]);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn a_finished_job_leaves_a_changed_selection_alone() {
        let (root, mut p) = pane_with("jobsel", &["a", "b", "c", "new"]);
        let path = |n: &str| root.join(n);
        // Still as at the start: the result gets selected.
        p.select_single(0);
        let before = p.selected_paths();
        assert!(p.select_result(&before, Some(&path("new"))));
        assert_eq!(selected(&p), ["new"]);
        // Something else was selected meanwhile.
        p.select_single(1);
        p.toggle_select(2);
        assert!(!p.select_result(&before, Some(&path("new"))));
        assert_eq!(selected(&p), ["b", "c"]);
        // A result in another folder.
        let before = p.selected_paths();
        assert!(!p.select_result(&before, Some(Path::new("/elsewhere/new"))));
        assert_eq!(selected(&p), ["b", "c"]);
        // The selected files were trashed: on to the next one.
        fs::remove_file(path("b")).unwrap();
        fs::remove_file(path("c")).unwrap();
        p.reload_keep_selection(false);
        assert!(p.select_result(&before, None));
        assert_eq!(selected(&p), ["new"]);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn closes_after_jobs_unless_one_failed() {
        use Closing::*;
        assert!(closes_after_jobs(Some(WhenDone), false, false));
        assert!(!closes_after_jobs(Some(WhenDone), false, true));
        assert!(closes_after_jobs(Some(Cancelling), false, true));
        // Done while the question was open: closing is what was wanted.
        assert!(closes_after_jobs(None, true, false));
        assert!(!closes_after_jobs(None, true, true));
        assert!(!closes_after_jobs(None, false, false));
    }

    #[test]
    fn search_hits_survive_changes_in_the_folder() {
        let (root, mut p) = pane_with("hits", &["other", "x1", "x2"]);
        fs::create_dir(root.join("sub")).unwrap();
        for f in ["sub/x3", "sub/x4"] {
            fs::write(root.join(f), "x").unwrap();
        }
        let hits = ["sub/x3", "x1", "x2", "sub/x4"]
            .map(|n| fs_ops::entry_for_path(&root.join(n), n.to_string()).unwrap());
        p.show_hits(hits.to_vec());
        p.select_single(1);

        // A download in the folder, and x2 deleted by someone.
        fs::write(root.join("x9"), "x").unwrap();
        fs::remove_file(root.join("x2")).unwrap();
        let listing = scan_worker::scan_listing(&root);
        assert!(p.apply_rescan(listing, scan_worker::next_seq(), false));
        assert_eq!(names(&p), ["sub/x3", "x1", "sub/x4"]);
        assert_eq!(selected(&p), ["x1"]);

        // Our own rename and delete: the list follows.
        let (from, to) = (root.join("sub"), root.join("dir"));
        fs::rename(&from, &to).unwrap();
        p.rename_hits(&HashMap::from([(from.as_path(), to.as_path())]));
        fs::remove_file(root.join("dir/x4")).unwrap();
        p.reload(false);
        assert_eq!(names(&p), ["dir/x3", "x1"]);
        assert_eq!(p.entries[0].path, root.join("dir/x3"));
        assert_eq!(selected(&p), ["x1"]);
        p.sort_asc = false;
        p.refilter(false);
        assert_eq!(names(&p), ["x1", "dir/x3"]);
        assert_eq!(selected(&p), ["x1"]);

        // Closing the search or opening a folder ends it.
        p.sort_asc = true;
        p.leave_hits(false);
        assert_eq!(names(&p), ["dir", "other", "x1", "x9"]);
        p.show_hits(vec![hits[1].clone()]);
        p.navigate(root.clone(), false);
        assert_eq!(names(&p), ["dir", "other", "x1", "x9"]);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn many_renamed_files_are_selected_at_once() {
        let (root, mut p) = pane_with("batchsel", &["a", "b", "c"]);
        let (b, c) = (root.join("b"), root.join("c"));
        p.select_paths(&HashSet::from([c.as_path(), b.as_path()]));
        assert_eq!(selected(&p), ["b", "c"]);
        assert_eq!(p.selected, 1);
        let _ = fs::remove_dir_all(&root);
    }
}
